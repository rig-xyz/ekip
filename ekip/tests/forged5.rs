//! Step 5: the records of holds and gates written around the kernel, by a key that may not
//! write them. Each is a line in its writer's file and is not valid: the index's checks are
//! what stands between such a line and a released action, an action said done, or a gate. And
//! the read rules an adapter and the node's look depend on.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::holds::{Kind, Say, State, Tier};
use kernel::{Cursor, Filter, Identity, Op, Rule, What, KERNEL_SPACE};
use world::*;

fn op(o: &Op) -> String {
    serde_json::to_string(o).unwrap()
}

struct R {
    w: World,
    space: String,
    outbox: String,
    adapter: Identity,
    doer: Identity,
}

fn rig(name: &str) -> R {
    let w = world(name);
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let outbox = ada.declare_outbox(&space, &adapter.id(), &[Kind { name: "publish".into(), tier: Tier::Approval, inverse: true }]).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let doer = Identity::generate();
    w.node.k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    drop(ada);
    R { w, space, outbox, adapter, doer }
}

#[test]
fn a_forged_answer_releases_nothing_and_a_forged_done_says_nothing() {
    let mut r = rig("f5-answer");
    let act = r.w.node.k.session(r.doer.clone()).emit(&r.space, "publish this", &[], &["do:publish".into()], None, None).unwrap().id;
    r.w.tick();
    let card = r.w.node.k.cards(r.w.now()).unwrap().remove(0);
    assert_eq!(card.state, State::Waiting);
    // an answer by the agent's key, around the kernel
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, None, &op(&Op::Answer { hold: card.hold.clone(), say: Say::Yes, shown: card.shown.clone() }), std::slice::from_ref(&card.hold), None, None);
    r.w.tick();
    assert_eq!(r.w.node.k.cards(r.w.now()).unwrap().remove(0).state, State::Waiting, "a forged yes releases nothing");
    // released by a person, then a done forged by a key that is not the adapter's
    r.w.ada().answer(&card.hold, Say::Yes, &card.shown).unwrap();
    r.w.tick();
    let go = r.w.node.k.session(r.adapter.clone()).query(&Filter { spaces: vec![KERNEL_SPACE.into()], refs: Some(r.outbox.clone()), ..Filter::default() }, &Cursor::default(), 100).unwrap().0.into_iter().find(|f| matches!(&f.event.body, kernel::Body::Text(t) if t.contains("\"op\":\"go\""))).unwrap().event.id;
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, Some(&r.outbox), &op(&Op::Done { go: go.clone(), ok: true, outside: Some("x".into()), error: None }), &[go.clone(), r.outbox.clone()], None, None);
    assert_eq!(r.w.node.k.cards(r.w.now()).unwrap().remove(0).state, State::Going, "a forged done says nothing");
    assert_eq!(r.w.node.k.cards(r.w.now()).unwrap()[0].act, act);
}

#[test]
fn a_forged_outbox_or_gate_by_an_agent_makes_nothing() {
    let r = rig("f5-outbox");
    let other = r.w.ada().create_space("other", Rule::Open, None).unwrap();
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, None, &op(&Op::Outbox { key: r.doer.id(), space: other.clone(), kinds: vec![Kind { name: "x".into(), tier: Tier::Free, inverse: true }] }), std::slice::from_ref(&other), None, None);
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, None, &op(&Op::Gate { space: other.clone(), check: "c".into() }), std::slice::from_ref(&other), None, None);
    assert_eq!(r.w.node.k.outboxes().unwrap().len(), 1);
    assert!(r.w.node.k.gates().unwrap().is_empty());
    // and a person's outbox must name an open space, and well-formed kinds
    let private = r.w.ada().create_space("mine", Rule::Private, None).unwrap();
    assert!(r.w.ada().declare_outbox(&private, &r.doer.id(), &[Kind { name: "x".into(), tier: Tier::Free, inverse: true }]).is_err());
    assert!(r.w.ada().declare_outbox(&other, &r.doer.id(), &[]).is_err());
    assert!(r.w.ada().declare_outbox(&other, &r.doer.id(), &[Kind { name: "x".into(), tier: Tier::Free, inverse: true }, Kind { name: "x".into(), tier: Tier::Delay, inverse: true }]).is_err());
}

#[test]
fn a_forged_hold_or_go_does_not_count() {
    let mut r = rig("f5-hold");
    let act = r.w.node.k.session(r.doer.clone()).emit(&r.space, "publish", &[], &["do:publish".into()], None, None).unwrap().id;
    // a hold for it, written by another key before the node looks: the node still holds it itself
    let forger = Identity::generate();
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &op(&Op::Hold { act: act.clone(), outbox: r.outbox.clone(), kind: "publish".into(), tier: Tier::Free, until: 0 }), &[act.clone(), r.outbox.clone()], None, None);
    r.w.tick();
    let cards = r.w.node.k.cards(r.w.now()).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!((cards[0].tier, cards[0].state), (Tier::Approval, State::Waiting));
    // a hold that names an event outside the outbox's space is not valid
    let note = r.w.ada().emit(&r.w.board, "a note", &[], &[], None, None).unwrap().id;
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &op(&Op::Hold { act: note.clone(), outbox: r.outbox.clone(), kind: "publish".into(), tier: Tier::Free, until: 0 }), &[note.clone(), r.outbox.clone()], None, None);
    assert!(r.w.node.k.rejected().unwrap().iter().any(|(by, _, why)| *by == forger.id() && why.contains("hold")));
    // a go that names a hold of another action is not valid
    let other = r.w.node.k.session(r.doer.clone()).emit(&r.space, "another", &[], &["do:publish".into()], None, None).unwrap().id;
    r.w.tick();
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &op(&Op::Go { act: other.clone(), hold: cards[0].hold.clone(), kind: "publish".into(), inverse: false }), &[other, cards[0].hold.clone()], None, None);
    assert!(r.w.node.k.rejected().unwrap().iter().any(|(by, _, why)| *by == forger.id() && why.contains("go")));
}

#[test]
fn an_adapter_reads_only_kernel_records_naming_its_outbox() {
    let r = rig("f5-view");
    // an event on the board that names the outbox in refs: the adapter cannot read the board
    let board = r.w.board.clone();
    r.w.ada().emit(&board, "names the outbox", std::slice::from_ref(&r.outbox), &[], None, None).unwrap();
    let s = r.w.node.k.session(r.adapter.clone());
    let f = Filter { spaces: vec![board.clone()], refs: Some(r.outbox.clone()), ..Filter::default() };
    assert!(s.query(&f, &Cursor::default(), 10).is_err());
    let f = Filter { spaces: vec![KERNEL_SPACE.into(), board], refs: Some(r.outbox.clone()), ..Filter::default() };
    assert!(s.query(&f, &Cursor::default(), 10).is_err());
}

#[test]
fn an_action_or_claim_undone_before_the_node_looked_is_never_held_or_checked() {
    let mut r = rig("f5-undone");
    let act = r.w.node.k.session(r.doer.clone()).emit(&r.space, "publish", &[], &["do:publish".into()], None, None).unwrap().id;
    r.w.ada().undo(&act).unwrap();
    let results = r.w.ada().create_space("results", Rule::Open, None).unwrap();
    r.w.ada().gate(&results, "none").unwrap();
    let claim = r.w.ada().emit(&results, "a claim", &[], &[], None, None).unwrap().id;
    r.w.ada().undo(&claim).unwrap();
    r.w.tick();
    assert!(r.w.node.k.cards(r.w.now()).unwrap().is_empty());
    assert!(r.w.node.k.claims().unwrap().is_empty());
}
