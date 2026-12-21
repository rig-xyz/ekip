//! 0.2.1 reliability fixes:
//! 1. A wake that fails before taking up its digest (`How::Failed`, 0 turns, 0 tool calls, 0 writes)
//!    does not spend a one-shot subscription, and retries with exponential backoff instead of
//!    tight-looping or leaving the agent unarmed. A wake that ends cleanly, is capped, or does any
//!    work before failing still spends the one-shot subscription.
//! 2. Zero-token script bodies are exempt from daily token-budget blocks (they remain bounded by
//!    `scripts/day` and `SCRIPT_MS`), while model agents remain blocked past the token budget.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::How;
use kernel::body::Ended;
use kernel::node::{Note, BACKOFF_FIRST_MS};
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

fn empty_fail(detail: &str) -> Ended {
    let mut e = Ended::new(false, detail);
    e.usage = BTreeMap::from([("turns".into(), 0), ("tool_calls".into(), 0)]);
    e
}

fn worked_fail(detail: &str) -> Ended {
    let mut e = Ended::new(false, detail);
    e.usage = BTreeMap::from([("turns".into(), 1), ("tool_calls".into(), 0)]);
    e
}

#[test]
fn untaken_failed_wake_preserves_one_shot_timer_and_backs_off() {
    let mut w = world("021-untaken-oneshot-timer");
    let lead = w.spawn("lead", "");
    w.first_wake(&lead, Some(json!({ "timer": 500 })));
    assert_eq!(w.node.k.live_subs(&lead.key).unwrap().len(), 1);
    let sub_id = w.node.k.live_subs(&lead.key).unwrap()[0].id.clone();

    // Timer fires -> harness fails immediately on transient TLS error (0 turns, 0 tool calls, 0 writes).
    w.advance(500 + SETTLE);
    assert_eq!(w.shots(&lead).len(), 2);
    let s2 = w.last(&lead);
    *s2.over.lock().unwrap() = Some(empty_fail("DEPTH_ZERO_SELF_SIGNED_CERT"));
    w.tick();

    // The one-shot subscription is NOT spent, NOT stopped, and no Unarmed note was emitted.
    assert_eq!(w.node.k.live_subs(&lead.key).unwrap().len(), 1, "one-shot sub must stay live after untaken Failed close");
    assert!(!w.node.k.stopped(&sub_id).unwrap(), "one-shot sub must not report stopped");
    assert!(!w.node.notes.iter().any(|n| matches!(n, Note::Unarmed { .. })), "agent must not be marked unarmed: {:?}", w.node.notes);

    // Must NOT tight-loop before BACKOFF_FIRST_MS (1s).
    w.advance(200);
    assert_eq!(w.shots(&lead).len(), 2, "exponential backoff must hold off immediate retry");

    // After first backoff window, retries automatically.
    w.advance(BACKOFF_FIRST_MS);
    assert_eq!(w.shots(&lead).len(), 3, "agent must retry once backoff expires");
    let s3 = w.last(&lead);
    // Second consecutive untaken failure doubles backoff to 2 * BACKOFF_FIRST_MS.
    *s3.over.lock().unwrap() = Some(empty_fail("DEPTH_ZERO_SELF_SIGNED_CERT"));
    w.tick();
    assert_eq!(w.node.k.live_subs(&lead.key).unwrap().len(), 1);

    w.advance(BACKOFF_FIRST_MS + 200);
    assert_eq!(w.shots(&lead).len(), 3, "second backoff must be 2x BACKOFF_FIRST_MS");

    w.advance(BACKOFF_FIRST_MS);
    assert_eq!(w.shots(&lead).len(), 4, "agent retries after 2x backoff");

    // Once the wake actually ends cleanly, the one-shot subscription IS spent.
    let s4 = w.last(&lead);
    w.end(&s4);
    assert!(w.node.k.live_subs(&lead.key).unwrap().is_empty(), "clean close must spend the one-shot sub");
    assert!(w.node.k.stopped(&sub_id).unwrap());
}

#[test]
fn failed_wake_that_acted_or_wrote_still_spends_one_shot_subscription() {
    let mut w = world("021-acted-fail-spends");
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    let s2 = w.last(&a);
    *s2.over.lock().unwrap() = Some(worked_fail("mid-turn crash"));
    w.tick();
    assert!(w.node.k.live_subs(&a.key).unwrap().is_empty(), "a Failed close after >=1 turn must spend one-shot sub");

    // Also: a 0-turn failure where the agent DID write an event still spends the one-shot sub.
    let b = w.spawn("b", "");
    let board = w.board.clone();
    w.first_wake(&b, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    let sb = w.last(&b);
    w.ok(&sb, "emit", json!({ "space": board, "body": "wrote before crash" }));
    *sb.over.lock().unwrap() = Some(empty_fail("crash after emit"));
    w.tick();
    assert!(w.node.k.live_subs(&b.key).unwrap().is_empty(), "a Failed close after writing an event must spend one-shot sub");
}

#[test]
fn capped_and_script_failures_still_spend_one_shot_subscription() {
    let mut w = world("021-capped-spends");
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    let s2 = w.last(&a);
    let mut capped = Ended::new(false, "capped");
    capped.capped = true;
    capped.usage = BTreeMap::from([("turns".into(), 0), ("tool_calls".into(), 0)]);
    *s2.over.lock().unwrap() = Some(capped);
    w.tick();
    assert_eq!(w.node.k.sessions().unwrap().last().unwrap().how, Some(How::Capped));
    assert!(w.node.k.live_subs(&a.key).unwrap().is_empty(), "a Capped close must spend one-shot sub");

    // A body that does not report turns/tool_calls (like a script/command) failing spends one-shot sub.
    let b = w.spawn("b", "");
    w.first_wake(&b, Some(json!({ "timer": 500 })));
    w.advance(500 + SETTLE);
    let sb = w.last(&b);
    *sb.over.lock().unwrap() = Some(Ended::new(false, "exit 1"));
    w.tick();
    assert!(w.node.k.live_subs(&b.key).unwrap().is_empty(), "a failure without model turn counters must spend one-shot sub");
}

#[test]
fn script_bodies_still_wake_past_the_daily_token_budget() {
    if !kernel::seal::available() {
        return;
    }
    let dir = common::folder("021-script-budget");
    let time = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let clock_k = time.clone();
    let setup = kernel::Setup { clock: Box::new(move || clock_k.load(std::sync::atomic::Ordering::SeqCst)), ..kernel::Setup::default() };
    let k = kernel::Kernel::init_with(&dir, "ada", setup).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", kernel::Rule::Open, None).unwrap();

    // Declare /bin/sh as a sealed script interpreter.
    let mut interps = BTreeMap::new();
    interps.insert("sh".to_string(), kernel::body::Interpreter { path: std::path::PathBuf::from("/bin/sh"), read: Vec::new() });
    kernel::body::set_interpreters(&k.store, &interps).unwrap();

    // Store a tiny script item that drains stdin and exits 0 (using full path since sealed env clears PATH).
    let item = k.session_as("ada").unwrap().emit(&board, "/bin/cat >/dev/null\nexit 0\n", &[], &[], None, None).unwrap().id;

    let stage = Stage::default();
    let mut bodies: BTreeMap<String, Box<dyn kernel::body::Body>> = BTreeMap::new();
    bodies.insert("model".to_string(), Box::new(stage.clone()));
    let clock_n = time.clone();
    let options = kernel::node::Options {
        wake: kernel::wake::Config { window_ms: 0, jitter_ms: 0, max_running: 4, session_cap_ms: 60_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 },
        habitats: Some(dir.join("habitats")),
        profile: kernel::body::Profile::Sealed,
        ..kernel::node::Options::default()
    };
    let mut node = kernel::node::Node::new(k, std::sync::Arc::new(move || clock_n.load(std::sync::atomic::Ordering::SeqCst)), options, bodies, "http://127.0.0.1:1/mcp".into(), kernel::node::Tokens::default()).unwrap();

    let gives = [kernel::agent::Give::new(kernel::What::Read, Some(&board), false)];
    let model = node.k.session_as("ada").unwrap().spawn(Some("m"), "", "model", &gives, None).unwrap();
    // Set budget tight and exhaust it with one model session.
    node.k.session_as("ada").unwrap().set_budget(500).unwrap();
    node.tick().unwrap();
    node.tick().unwrap();
    let ms = stage.0.lock().unwrap().iter().find(|s| s.agent == model.key).unwrap().clone();
    node.call(&ms.token, "subscribe", json!({ "timer": 100 }));
    let mut over = Ended::new(true, "done");
    over.usage = BTreeMap::from([("reported_tokens".into(), 1_000), ("reported_input".into(), 1_000), ("turns".into(), 1), ("tool_calls".into(), 0)]);
    *ms.over.lock().unwrap() = Some(over);
    node.tick().unwrap();
    assert!(node.k.tokens_today(time.load(std::sync::atomic::Ordering::SeqCst)).unwrap() >= 500);

    // Spawn a 0-token script agent AFTER the daily token budget is already exhausted.
    let script_agent = node.k.session_as("ada").unwrap().spawn_script(Some("steward"), None, "", "sh", &item, &gives, None).unwrap();
    time.fetch_add(200, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..20 {
        node.tick().unwrap();
        if node.k.wakes().unwrap().iter().any(|w| w.agent == script_agent.id && w.closed.is_some()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Model agent stayed blocked (only its initial 1 wake), while 0-token script agent woke & closed cleanly!
    assert_eq!(stage.0.lock().unwrap().len(), 1, "model agent must remain blocked past the daily token budget");
    let script_wakes: Vec<_> = node.k.wakes().unwrap().into_iter().filter(|w| w.agent == script_agent.id).collect();
    assert_eq!(script_wakes.len(), 1, "0-token script body must still wake past the daily token budget");
    assert_eq!(script_wakes[0].closed.as_deref(), Some("ended"), "notes: {:?}", node.notes);
}
