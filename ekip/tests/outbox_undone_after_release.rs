//! State-model replay (area: holds-outbox-gates, path: state-model, model: ekip/models/outbox_action.qnt).
//!
//! Quint invariant `invUndoneActNotApplied` fails with trace:
//!   emitAction -> nodeHold -> [personAnswer(Yes)] -> nodeGoForward (Going) -> personUndoAct -> adapterForward
//!
//! Expectation:
//!   - `ekip/src/adapter.rs:192-203` (`sent_of`, C2) refuses to execute an action whose referred item
//!     was undone after release (`State::Going`) and before the adapter ran: it does not call
//!     `outside.apply` and records `Done { ok: false }` (`State::Failed`). Tested in
//!     `ekip/tests/step6f.rs:884-896`.
//!   - `ekip/src/kernel.rs:1126-1127` (`Session::fetch`) populates `found.undone` when the adapter
//!     fetches the action event in `adapter::body_of` (`ekip/src/adapter.rs:177-186`), yet
//!     `body_of` ignores `found.undone` and passes the undone action straight to `outside.apply`.
//!   - For an irreversible (`inverse: false`) kind, `outside.apply` executes outside after `undo`
//!     and `step_holds` never reverts it, leaving the undone action permanently `State::Done`.
//!   - For a reversible (`inverse: true`) kind, `outside.apply` still fires the external side
//!     effect after `undo` instead of aborting before execution.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::adapter::{Follower, Outside, Sent};
use kernel::holds::{Kind, Say, State, Tier};
use kernel::{Identity, Rule, What};
use world::*;

#[derive(Default)]
struct CountingOutside {
    applies: usize,
    reverts: usize,
}

impl Outside for CountingOutside {
    fn apply(&mut self, act: &str, _kind: &str, _body: &[u8], _refs: &[Sent]) -> Result<String, String> {
        self.applies += 1;
        Ok(format!("ext-{act}"))
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        self.reverts += 1;
        Ok(())
    }
}

fn setup_rig(name: &str, kinds: Vec<Kind>) -> (World, String, String, Identity, Identity, Follower) {
    let w = world(name);
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let doer = Identity::generate();
    w.node.k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    let follower = Follower::new(&outbox, &w.node.k.node());
    drop(ada);
    (w, space, outbox, adapter, doer, follower)
}

#[test]
fn an_irreversible_action_undone_while_going_is_not_applied_outside() {
    let (mut w, space, _outbox, adapter, doer, mut follower) = setup_rig(
        "sm-undo-going-final",
        vec![Kind { name: "burn".into(), tier: Tier::Approval, inverse: false }],
    );

    // 1. Agent emits a final (no-inverse) action.
    let act = w.node.k.session(doer).emit(&space, "irreversible write", &[], &["do:burn".into()], None, None).unwrap().id;
    w.tick();
    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert_eq!((card.tier, card.state), (Tier::Approval, State::Waiting));

    // 2. Person approves; node ticks and releases the action (State::Going).
    w.ada().answer(&card.hold, Say::Yes, &card.shown).unwrap();
    w.tick();
    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert_eq!(card.state, State::Going);

    // 3. Before the adapter executes the action, the person undoes it.
    w.ada().undo(&act).unwrap();

    // 4. Adapter steps: must refuse to apply the undone action, matching C2's undone-ref guard.
    let mut outside = CountingOutside::default();
    let session = w.node.k.session(adapter);
    assert_eq!(follower.step(&session, &mut outside).unwrap(), 1);

    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert_eq!(outside.applies, 0, "an action undone while Going must not be applied outside (state is {:?})", card.state);
    assert_eq!(card.state, State::Failed, "adapter must record Failed when refusing an undone action");
}

#[test]
fn a_reversible_action_undone_while_going_is_not_applied_outside() {
    let (mut w, space, _outbox, adapter, doer, mut follower) = setup_rig(
        "sm-undo-going-free",
        vec![Kind { name: "note".into(), tier: Tier::Free, inverse: true }],
    );

    // 1. Agent emits a free action; node ticks and immediately releases it (State::Going).
    let act = w.node.k.session(doer).emit(&space, "fast write", &[], &["do:note".into()], None, None).unwrap().id;
    w.tick();
    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert_eq!(card.state, State::Going);

    // 2. Before the adapter runs, the person undoes the action.
    w.ada().undo(&act).unwrap();

    // 3. Adapter steps: must not execute outside.apply on an already-undone action.
    let mut outside = CountingOutside::default();
    let session = w.node.k.session(adapter);
    assert_eq!(follower.step(&session, &mut outside).unwrap(), 1);

    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert_eq!(outside.applies, 0, "a reversible action undone while Going must not run apply before revert (state is {:?})", card.state);
    assert_eq!(card.state, State::Failed, "adapter must record Failed when refusing an undone action");
}
