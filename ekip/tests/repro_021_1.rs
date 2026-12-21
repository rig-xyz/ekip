//! Repro for 0.2.1 schedules defect (`ekip/src/agent.rs:744-749, 784-806`):
//! A standing agent that previously stopped an older repeating subscription (e.g. when changing
//! its schedule interval) is permanently flagged as `stopped: true` (`! STOPPED`) even after a
//! person cleanly retires its newer repeating subscription via `unsubscribe`.

mod common;
#[path = "common/world.rs"]
mod world;

use serde_json::json;
use world::*;

#[test]
fn person_retiring_rescheduled_agent_must_not_flag_old_self_stopped_schedule() {
    let mut w = world_with("repro-021-1", Tuning { timer_floor_ms: 10_000, ..Tuning::default() });
    let agent = w
        .ada()
        .spawn_labelled(Some("rescheduler"), Some("rescheduler"), "standing check", "stand-in", &w.on_board(), None)
        .unwrap();

    // Wake 1: arm initial repeating timer `sub1`.
    w.advance(SETTLE);
    let s1 = w.last(&agent);
    let sub1 = w.ok(&s1, "subscribe", json!({ "timer": 10_000, "repeat": true }))["id"]
        .as_str()
        .unwrap()
        .to_string();
    w.end(&s1);

    // Wake 2: agent updates its schedule by stopping `sub1` and arming `sub2`.
    w.advance(10_000);
    let s2 = w.last_shot(&agent, 2);
    w.ok(&s2, "subscribe", json!({ "stop": sub1 }));
    let sub2 = w.ok(&s2, "subscribe", json!({ "timer": 20_000, "repeat": true }))["id"]
        .as_str()
        .unwrap()
        .to_string();
    w.end(&s2);

    let live = w.node.k.schedules(10_000).unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].sub, sub2);
    assert!(!live[0].stopped);

    // Person cleanly retires the agent's active repeating schedule (`sub2`).
    w.ada().unsubscribe(&sub2).unwrap();

    // Invariant (`agent.rs:254-255, 782-783`): when a person stops the agent's repeating
    // schedule, it stays cleanly retired and must NOT resurface an older self-stopped sub.
    let after = w.node.k.schedules(10_000).unwrap();
    assert!(
        !after.iter().any(|s| s.by == agent.key),
        "person-retired agent must leave schedules() instead of resurrecting replaced sub1 as stopped: {after:?}"
    );
}
