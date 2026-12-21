//! Repro (holds sweep, 1): `Session::done` cuts an error to 1024 characters, but the index
//! refuses a done whose error is over 1024 bytes. An adapter whose outside fails with a long
//! non-ASCII message (an External connector's stderr, cut to 500 chars) writes a done that is
//! refused: the action never reaches Failed, it stays Going, and the next adapter process runs
//! it again.
//!
//! Invariant: a released action the adapter tried reaches a terminal state, and is tried once.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::adapter::{Follower, Outside, Sent};
use kernel::holds::{Kind, State, Tier};
use kernel::{Identity, Rule, What};
use serde_json::json;
use world::*;

/// A stand-in outside that always fails, with a message of 600 three-byte characters.
struct Fails {
    tries: usize,
}

impl Outside for Fails {
    fn apply(&mut self, _act: &str, _kind: &str, _body: &[u8], _refs: &[Sent]) -> Result<String, String> {
        self.tries += 1;
        Err("€".repeat(600))
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_failed_action_with_a_long_non_ascii_error_is_recorded_failed_and_not_run_again() {
    let mut w = world("repro-holds-1");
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

    let mut outside = Fails { tries: 0 };
    let session = w.node.k.session(adapter.clone());
    let said = Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside);
    let card = w.node.k.cards(w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert!(said.is_ok(), "the adapter's done was refused: {said:?}");
    assert_eq!(card.state, State::Failed, "the adapter tried and failed, so the action is Failed");

    // a new adapter process reads from the start: the action was answered, so it is not run again
    Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside).unwrap();
    assert_eq!(outside.tries, 1, "a failed action is tried once");
}
