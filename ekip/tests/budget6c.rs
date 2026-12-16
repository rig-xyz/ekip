//! Step 6c: a daily budget in tokens. What each session's harness reported when it closed is
//! summed over the day, from the log; once the sum reaches the budget, no new session opens but
//! one a person caused. A guard against a blowup, not accounting.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::tokens_of;
use kernel::node::Note;
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

#[test]
fn what_a_session_counts_is_what_it_reported_or_a_floor() {
    let used = |pairs: &[(&str, u64)]| tokens_of(&pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>());
    assert_eq!(used(&[("reported_tokens", 1_234), ("context_sum", 9_999)]), 1_234);
    assert_eq!(used(&[("context_sum", 9_999)]), 9_999);
    // a session that reported nothing, a lost one included, counts something
    assert_eq!(used(&[]), kernel::agent::UNREPORTED_TOKENS);
    assert_eq!(used(&[("ms", 10)]), kernel::agent::UNREPORTED_TOKENS);
}

#[test]
fn past_the_days_budget_only_a_person_opens_a_session() {
    let mut w = world("6c-budget");
    let a = w.spawn("a", "");
    // two sessions that report nothing: 2 x the floor, over a budget of 1.5 x it
    w.ada().set_budget(kernel::agent::UNREPORTED_TOKENS * 3 / 2).unwrap();
    w.first_wake(&a, Some(json!({ "timer": 1 })));
    w.advance(SETTLE);
    let s = w.last(&a);
    w.ok(&s, "subscribe", json!({ "timer": 1 }));
    w.end(&s);
    assert_eq!(w.shots(&a).len(), 2);
    assert_eq!(w.node.k.tokens_today(w.now()).unwrap(), 2 * kernel::agent::UNREPORTED_TOKENS);
    // its timer runs out, and nothing opens
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), 2, "over the budget, a timer opens nothing");
    let said: Vec<String> = w.node.notes.iter().filter(|n| matches!(n, Note::Budget { .. })).map(|n| n.to_string()).collect();
    assert_eq!(said.len(), 1, "said once: {said:?}");
    assert!(said[0].contains("ekip budget"), "{}", said[0]);
    // the pulse says so too
    let pulse = kernel::views::pulse_at(&w.node.k, 10, w.now()).unwrap();
    assert_eq!(pulse["day"]["budget"]["reached"], true, "{}", pulse["day"]);
    // a person's mention opens one
    let board = w.board.clone();
    w.ada().emit(&board, "go on", &[], &[kernel::lens::mention(&a.key)], None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), 3, "a person's own line opens a session");
    let s = w.last(&a);
    w.ok(&s, "subscribe", json!({ "timer": 1 }));
    w.end(&s);
    // raised, it opens again
    w.ada().set_budget(kernel::agent::UNREPORTED_TOKENS * 10).unwrap();
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), 4);
    // only a person sets it
    assert!(w.as_agent("a").set_budget(1).is_err());
}

#[test]
fn node_uses_the_selected_basis_for_reopening_and_reports_partial_costs() {
    use kernel::usage::Basis;
    for (basis, expected, allowed) in [(Basis::Total, 1100, false), (Basis::Uncached, 100, true), (Basis::CacheRead, 1000, false)] {
        let mut w = world(&format!("budget-{}", basis.label()));
        w.node.k.budget_basis = basis;
        let a = w.spawn("a", "");
        w.ada().set_budget(500).unwrap();
        w.advance(SETTLE);
        let s = w.last(&a);
        w.ok(&s, "subscribe", json!({ "timer": 1 }));
        let mut end = kernel::body::Ended::new(true, "exit 0");
        end.usage = serde_json::from_value(json!({"reported_tokens":1100,"reported_cached_read":1000,"reported_input":90,"reported_output":10})).unwrap();
        *s.over.lock().unwrap() = Some(end);
        w.tick();
        assert_eq!(w.node.k.tokens_today(w.now()).unwrap(), expected);
        let pulse = kernel::views::pulse_at(&w.node.k, 10, w.now()).unwrap();
        assert_eq!(pulse["day"]["budget"]["basis"], basis.label());
        assert_eq!(pulse["day"]["budget"]["closed_usage"]["cache_read"], 1000);
        w.advance(SETTLE);
        w.advance(SETTLE);
        assert_eq!(w.shots(&a).len(), if allowed { 2 } else { 1 });
    }
}
