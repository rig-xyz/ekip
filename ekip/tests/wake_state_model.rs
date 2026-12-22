//! Replay of a trace of `ekip/models/wake.qnt`: arm, open, close with nothing taken (held),
//! wait out the hold, open again, act and subscribe again, close taken. The model's rules:
//! no session opens while the agent is held; an untaken failure leaves the agent armed; one
//! live session per agent.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::body::Ended;
use kernel::node::BACKOFF_FIRST_MS;
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

#[test]
fn a_held_agent_opens_once_after_its_hold_and_a_resubscribe_keeps_it_armed() {
    let mut w = world("wake-state-model");
    let a = w.spawn("a", "");
    let board = w.board.clone();
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    assert_eq!(w.shots(&a).len(), 2);
    // closeUntaken: nothing taken, so the sub is still armed and the agent is held
    let mut failed = Ended::new(false, "transport");
    failed.usage = BTreeMap::from([("turns".into(), 0), ("tool_calls".into(), 0)]);
    *w.last(&a).over.lock().unwrap() = Some(failed);
    w.tick();
    assert_eq!(w.node.k.live_subs(&a.key).unwrap().len(), 1);
    // notOpenWhileHeld, however often the node looks
    for _ in 0..3 {
        w.advance(BACKOFF_FIRST_MS / 4);
        assert_eq!(w.shots(&a).len(), 2, "no session opens while held");
    }
    // release, open: exactly one live session
    w.advance(BACKOFF_FIRST_MS);
    assert_eq!(w.shots(&a).len(), 3);
    assert_eq!(w.node.running(), 1);
    w.advance(BACKOFF_FIRST_MS);
    assert_eq!(w.shots(&a).len(), 3, "one live session per agent");
    // act, subscribe again, close taken: spent, and the new one armed
    let s = w.last(&a);
    w.ok(&s, "emit", json!({ "space": board, "body": "did something" }));
    w.ok(&s, "subscribe", json!({ "timer": 500 }));
    w.end(&s);
    assert_eq!(w.node.k.live_subs(&a.key).unwrap().len(), 1, "the new subscription stays armed");
    w.advance(500 + SETTLE);
    assert_eq!(w.shots(&a).len(), 4, "and it wakes the agent");
}
