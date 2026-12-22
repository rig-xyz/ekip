//! Rules the node's wake loop must keep, from the history of its failed-wake handling (0.2.1).
//! 1. A good session ends a run of untaken failures: the next one waits the first interval again.
//! 2. The wait after untaken failures never passes `BACKOFF_MAX_MS`.
//! 3. One agent's failures never lengthen another agent's wait.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::body::Ended;
use kernel::node::{BACKOFF_FIRST_MS, BACKOFF_MAX_MS};
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

fn empty_fail() -> Ended {
    let mut e = Ended::new(false, "transport");
    e.usage = BTreeMap::from([("turns".into(), 0), ("tool_calls".into(), 0)]);
    e
}

#[test]
fn a_good_session_ends_a_run_of_untaken_failures() {
    let mut w = world("loop-streak-reset");
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    *w.last(&a).over.lock().unwrap() = Some(empty_fail());
    w.tick();
    w.advance(BACKOFF_FIRST_MS);
    assert_eq!(w.shots(&a).len(), 3);
    // the second failure in a row waits twice as long
    *w.last(&a).over.lock().unwrap() = Some(empty_fail());
    w.tick();
    w.advance(2 * BACKOFF_FIRST_MS + SETTLE);
    assert_eq!(w.shots(&a).len(), 4);
    // a good session: it arms a timer again and ends cleanly
    let good = w.last(&a);
    w.ok(&good, "subscribe", json!({ "timer": 500 }));
    w.end(&good);
    w.advance(500 + SETTLE);
    assert_eq!(w.shots(&a).len(), 5);
    *w.last(&a).over.lock().unwrap() = Some(empty_fail());
    w.tick();
    // the failure after it is the first of a new run: one first interval, not four
    w.advance(BACKOFF_FIRST_MS + SETTLE);
    assert_eq!(w.shots(&a).len(), 6, "the streak must start again after a good session");
}

#[test]
fn the_wait_after_untaken_failures_never_passes_the_ceiling() {
    let mut w = world("loop-backoff-ceiling");
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    let mut n = 2;
    for failure in 1..=12u32 {
        assert_eq!(w.shots(&a).len(), n);
        *w.last(&a).over.lock().unwrap() = Some(empty_fail());
        w.tick();
        let wait = BACKOFF_FIRST_MS.saturating_mul(1u64 << (failure - 1)).min(BACKOFF_MAX_MS);
        assert!(wait <= BACKOFF_MAX_MS);
        w.advance(wait + SETTLE);
        n += 1;
        assert_eq!(w.shots(&a).len(), n, "failure {failure}: a retry is due after {wait} ms and not later");
    }
}

#[test]
fn one_agents_failures_do_not_lengthen_anothers_wait() {
    let mut w = world("loop-backoff-per-agent");
    let a = w.spawn("a", "");
    let b = w.spawn("b", "");
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.first_wake(&b, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    // a fails twice in a row
    for wait in [BACKOFF_FIRST_MS, 2 * BACKOFF_FIRST_MS] {
        *w.last(&a).over.lock().unwrap() = Some(empty_fail());
        w.tick();
        w.advance(wait + SETTLE);
    }
    // b's first failure waits the first interval only
    let before = w.shots(&b).len();
    *w.last(&b).over.lock().unwrap() = Some(empty_fail());
    w.tick();
    w.advance(BACKOFF_FIRST_MS + SETTLE);
    assert_eq!(w.shots(&b).len(), before + 1, "b's first failure must wait one first interval");
}
