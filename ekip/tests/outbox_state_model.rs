//! State-model checks for the outbox action lifecycle (area: holds-outbox-gates, path: state-model).
//!
//! Companion passing tests for the invariants checked by `ekip/models/outbox_action.qnt`:
//! - `invHoldCondition`: timely `Answer(Yes)` still releases even if the node ticks past `until`;
//!   `Answer(Yes)` followed by `undo` before `step_holds` cancels rather than releasing;
//!   an action whose ref was undone before `step_holds` is never released.
//! - `invUndoneRefNotApplied`: undoing a ref while `Going` refuses `outside.apply` and records `Failed`.
//! - `invAtMostOnce` / `invFailureVisible` / `invRevertRequiresDone`: repeated ticks and follower
//!   restarts apply and revert at most once, and a failed forward action never triggers an inverse go.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::adapter::{Follower, Outside, Sent};
use kernel::holds::{Kind, Say, State, Tier, EXPIRY_MS};
use kernel::{Identity, Rule, What};
use world::*;

#[derive(Default)]
struct ScriptedOutside {
    apply_ok: bool,
    revert_ok: bool,
    applies: usize,
    reverts: usize,
}

impl Outside for ScriptedOutside {
    fn apply(&mut self, act: &str, _kind: &str, _body: &[u8], _refs: &[Sent]) -> Result<String, String> {
        self.applies += 1;
        if self.apply_ok { Ok(format!("ext-{act}")) } else { Err("apply boom".into()) }
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        self.reverts += 1;
        if self.revert_ok { Ok(()) } else { Err("revert boom".into()) }
    }
}

fn setup_rig(name: &str) -> (World, String, String, Identity, Identity) {
    let w = world(name);
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let kinds = vec![
        Kind { name: "note".into(), tier: Tier::Free, inverse: true },
        Kind { name: "post".into(), tier: Tier::Delay, inverse: true },
        Kind { name: "publish".into(), tier: Tier::Approval, inverse: true },
        Kind { name: "burn".into(), tier: Tier::Approval, inverse: false },
    ];
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&w.board), false).unwrap();
    let doer = Identity::generate();
    w.node.k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    ada.grant(&doer.id(), What::Read, Some(&w.board), false).unwrap();
    drop(ada);
    (w, space, outbox, adapter, doer)
}

#[test]
fn timely_yes_still_releases_after_expiry_deadline_and_undo_before_tick_cancels_yes() {
    let (mut w, space, _outbox, _adapter, doer) = setup_rig("sm-yes-edges");

    let approved = w.node.k.session(doer.clone()).emit(&space, "approved in time", &[], &["do:publish".into()], None, None).unwrap().id;
    let cancelled = w.node.k.session(doer).emit(&space, "yes then undone", &[], &["do:publish".into()], None, None).unwrap().id;
    w.tick();

    let c1 = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == approved).unwrap();
    let c2 = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == cancelled).unwrap();
    w.ada().answer(&c1.hold, Say::Yes, &c1.shown).unwrap();
    w.ada().answer(&c2.hold, Say::Yes, &c2.shown).unwrap();
    w.ada().undo(&cancelled).unwrap();

    // Advance past EXPIRY_MS before the node next ticks:
    // - `approved` had a timely Yes (ms <= until), so it still releases (`Going`).
    // - `cancelled` was undone before release, so it is `Cancelled` and never released.
    w.advance(EXPIRY_MS + 1_000);
    let cards = w.node.k.cards(w.now()).unwrap();
    assert_eq!(cards.iter().find(|c| c.act == approved).unwrap().state, State::Going);
    assert_eq!(cards.iter().find(|c| c.act == cancelled).unwrap().state, State::Cancelled);
}

#[test]
fn failed_forward_action_stays_failed_even_if_undone_and_never_reverts() {
    let (mut w, space, outbox, adapter, doer) = setup_rig("sm-fail-no-revert");
    let act = w.node.k.session(doer).emit(&space, "will fail", &[], &["do:note".into()], None, None).unwrap().id;
    w.tick();

    let mut outside = ScriptedOutside { apply_ok: false, revert_ok: true, applies: 0, reverts: 0 };
    {
        let session = w.node.k.session(adapter.clone());
        Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside).unwrap();
    }
    assert_eq!(outside.applies, 1);
    assert_eq!(w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap().state, State::Failed);

    // Undoing a Failed action must not trigger an inverse Go or revert, and restarted follower does not retry apply.
    w.ada().undo(&act).unwrap();
    w.tick();
    {
        let session = w.node.k.session(adapter);
        Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside).unwrap();
    }
    assert_eq!((outside.applies, outside.reverts), (1, 0));
    assert_eq!(w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap().state, State::Failed);
}

#[test]
fn undone_ref_while_going_stops_adapter_apply_and_records_failed() {
    let (mut w, space, outbox, adapter, doer) = setup_rig("sm-undo-ref-going");
    let board = w.board.clone();
    let item = w.ada().emit(&board, "payload", &[], &[], None, None).unwrap().id;
    let act = w.node.k.session(doer).emit(&space, "send item", std::slice::from_ref(&item), &["do:note".into()], None, None).unwrap().id;
    w.tick();
    assert_eq!(w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap().state, State::Going);

    w.ada().undo(&item).unwrap();
    let mut outside = ScriptedOutside { apply_ok: true, revert_ok: true, applies: 0, reverts: 0 };
    let session = w.node.k.session(adapter);
    Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside).unwrap();
    assert_eq!(outside.applies, 0, "undone ref stops apply");
    assert_eq!(w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap().state, State::Failed);
}
