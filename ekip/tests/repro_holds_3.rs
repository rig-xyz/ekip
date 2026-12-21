//! Repro (holds sweep, 3): the adapter keeps what it was released and has not answered in a
//! `BTreeMap` keyed by the go record's id, a hash, and carries it out in that order. When more
//! than one action is released between two of its looks (several approvals in one node look,
//! or an adapter that was down and reads the log from the start), it carries them out in an
//! order unrelated to the order the node released them in. Two `configure` actions on the same
//! setting then end with the earlier one's value.
//!
//! Invariant: the adapter carries out released actions in the order of their go records in the
//! log.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::adapter::{Follower, Outside, Sent};
use kernel::holds::{Kind, Tier};
use kernel::{Body, Cursor, Filter, Identity, Op, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

/// A stand-in outside that records the order it was asked to do things in.
#[derive(Default)]
struct Records {
    order: Vec<String>,
}

impl Outside for Records {
    fn apply(&mut self, act: &str, _kind: &str, _body: &[u8], _refs: &[Sent]) -> Result<String, String> {
        self.order.push(act.to_string());
        Ok(act.to_string())
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn released_actions_are_carried_out_in_the_order_they_were_released() {
    let mut w = world("repro-holds-3");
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
    for n in 0..8 {
        w.ok(&shot, "emit", json!({ "space": space, "body": format!("step {n}"), "tags": ["do:note"] }));
    }
    w.tick();

    // the order the node released them in: its go records, in the order of the log
    let session = w.node.k.session(adapter.clone());
    let filter = Filter { spaces: vec![KERNEL_SPACE.to_string()], refs: Some(outbox.clone()), ..Filter::default() };
    let (found, _) = session.query(&filter, &Cursor::default(), 256).unwrap();
    let released: Vec<String> = found
        .iter()
        .filter(|f| f.event.by == w.node.k.node())
        .filter_map(|f| match &f.event.body {
            Body::Text(t) => match serde_json::from_str::<Op>(t) {
                Ok(Op::Go { act, inverse: false, .. }) => Some(act),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(released.len(), 8, "all eight were released in one look");

    let mut outside = Records::default();
    assert_eq!(Follower::new(&outbox, &w.node.k.node()).step(&session, &mut outside).unwrap(), 8);
    assert_eq!(outside.order, released, "the adapter carries them out in the order the node released them");
}
