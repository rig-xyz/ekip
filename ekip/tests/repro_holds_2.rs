//! Repro (holds sweep, 2): an External connector that succeeds and prints more than one line
//! (or more than 256 bytes) on stdout has that whole text taken as what the outside calls the
//! action. The done that carries it is refused by the index (`label_ok(outside, 256)`), so the
//! action that was carried out outside stays Going forever, and every new adapter process
//! carries it out again.
//!
//! Invariant: an action the adapter did is recorded Done, and is done once.

#![cfg(unix)]

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::adapter::{External, Follower};
use kernel::holds::{Kind, State, Tier};
use kernel::{Identity, Rule, What};
use serde_json::json;
use world::*;

#[test]
fn an_external_connector_that_prints_two_lines_is_recorded_done_and_run_once() {
    let mut w = world("repro-holds-2");
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let outbox = ada.declare_outbox(&space, &adapter.id(), &[Kind { name: "note".into(), tier: Tier::Free, inverse: true }]).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let gives = vec![kernel::agent::Give::new(What::Read, Some(&w.board), false), kernel::agent::Give::new(What::Write, Some(&w.board), false), kernel::agent::Give::new(What::Write, Some(&space), false)];
    let agent = ada.spawn(Some("doer"), "act", "stand-in", &gives, None).unwrap();
    drop(ada);
    w.advance(SETTLE);
    let shot = w.last(&agent);
    let act = w.ok(&shot, "emit", json!({ "space": space, "body": "hello", "tags": ["do:note"] }))["id"].as_str().unwrap().to_string();
    w.tick();

    // a stand-in connector: counts each call, succeeds, and prints two lines
    let state = w.dir.join("connector");
    std::fs::create_dir_all(&state).unwrap();
    let count = state.join("calls");
    let script = format!("cat >/dev/null; echo x >> '{}'; printf 'sent\\nid-1'", count.display());
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script];
    let mut ext = External::new(argv, outbox.clone(), w.dir.clone(), "adapter-test".into(), None, Some(state.clone())).unwrap();
    let session = w.node.k.session(adapter.clone());

    let said = Follower::new(&outbox, &w.node.k.node()).step(&session, &mut ext);
    let state_now = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap().state;
    let calls = || std::fs::read_to_string(&count).unwrap_or_default().lines().count();
    assert_eq!(calls(), 1, "the connector ran once");
    // a new adapter process, as after a restart, reads the log from the start
    let again = Follower::new(&outbox, &w.node.k.node()).step(&session, &mut ext);
    assert!(said.is_ok(), "the adapter's done was refused: {said:?} (state {state_now:?}, second process ran {} time(s): {again:?})", calls() - 1);
    assert_eq!(state_now, State::Done, "the connector did it, so the action is Done");
    assert_eq!(calls(), 1, "an action that was done is not done again");
}
