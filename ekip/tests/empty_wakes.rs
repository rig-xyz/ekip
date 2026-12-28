//! A wake that fails before the model does anything is tried again, later each time, and not for
//! ever: after `EMPTY_WAKES_MAX` in a row the agent waits for a person, and says so where a
//! person looks.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::{Agent, How};
use kernel::body::Ended;
use kernel::node::{Note, BACKOFF_MAX_MS};
use kernel::recovery::EMPTY_WAKES_MAX;
use kernel::Kernel;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{atomic::Ordering, Arc};
use world::*;

const MAX: usize = EMPTY_WAKES_MAX as usize;

fn nothing_done() -> BTreeMap<String, u64> {
    BTreeMap::from([("turns".into(), 0), ("tool_calls".into(), 0)])
}

/// End the open session as one that never reached its model.
fn fail(w: &mut World, a: &Agent) {
    let mut ended = Ended::new(false, "no such model");
    ended.usage = nothing_done();
    *w.last(a).over.lock().unwrap() = Some(ended);
    w.tick();
}

/// Fail `n` wakes in a row, each opened by the node itself.
fn fail_in_a_row(w: &mut World, a: &Agent, n: usize) {
    for i in 0..n {
        let before = w.shots(a).len();
        fail(w, a);
        if i + 1 < n {
            w.advance(BACKOFF_MAX_MS + SETTLE);
            assert_eq!(w.shots(a).len(), before + 1, "after {} failures in a row it is still tried again", i + 1);
        }
    }
}

fn row(w: &World, a: &Agent) -> Value {
    let v = w.node.inspect(Some("agents"));
    v["agents"].as_array().unwrap().iter().find(|r| r["key"] == a.key).unwrap().clone()
}

/// An agent on a schedule, its first timed session open.
fn on_a_schedule(name: &str) -> (World, Agent) {
    let mut w = world(name);
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "timer": 500, "repeat": true })));
    w.advance(500 + SETTLE);
    assert_eq!(w.shots(&a).len(), 2);
    (w, a)
}

fn stays_closed(w: &mut World, a: &Agent) {
    let before = w.shots(a).len();
    for _ in 0..20 {
        w.advance(BACKOFF_MAX_MS + SETTLE);
    }
    assert_eq!(w.shots(a).len(), before, "it waits for a person");
}

#[test]
fn an_agent_that_only_fails_empty_stops_and_says_so_until_a_person_wakes_it() {
    let (mut w, a) = on_a_schedule("empty-cap");
    fail_in_a_row(&mut w, &a, MAX);
    stays_closed(&mut w, &a);

    // where a person looks: the note, `inspect`, the schedules, the pulse
    let said: Vec<String> = w.node.notes.iter().filter(|n| matches!(n, Note::GaveUp { .. })).map(|n| n.to_string()).collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("ekip wake") && said[0].contains("sign-in"), "{}", said[0]);
    assert_eq!(row(&w, &a)["needs_review"], true);
    let schedules = w.node.k.schedules(0).unwrap();
    assert!(schedules[0].needs_review);
    assert_eq!(schedules[0].attention(w.now()), Some("needs_review"), "and not only that it is overdue");
    assert_eq!(w.node.inspect(Some("schedules"))["schedules"][0]["attention"], "needs_review");
    let pulse = kernel::views::pulse_at(&w.node.k, 10, w.now()).unwrap();
    assert_eq!(pulse["schedules"][0]["attention"], "needs_review");
    assert_eq!(pulse["waits"][0]["needs_review"], true);

    // a person's wake opens it once; still failing, it stops at once
    let before = w.shots(&a).len();
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), before + 1);
    assert_eq!(row(&w, &a)["needs_review"], false, "not while it runs");
    fail(&mut w, &a);
    stays_closed(&mut w, &a);

    // and once it works, its schedule runs again, with a new count
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    let good = w.last(&a);
    w.end(&good);
    assert_eq!(row(&w, &a)["needs_review"], false);
    w.advance(500 + SETTLE);
    fail_in_a_row(&mut w, &a, 2);
    assert_eq!(row(&w, &a)["needs_review"], false);
    w.advance(BACKOFF_MAX_MS + SETTLE);
    assert_eq!(w.shots(&a).len(), before + 5, "it is tried again after a short run of failures");
}

/// The count is in the log: a node that restarts does not start the retries over.
#[test]
fn the_stop_holds_over_a_restart() {
    let (mut w, a) = on_a_schedule("empty-restart");
    fail_in_a_row(&mut w, &a, MAX);
    let mut w = restart(w);
    assert_eq!(row(&w, &a)["needs_review"], true);
    let before = w.shots(&a).len();
    w.advance(BACKOFF_MAX_MS + SETTLE);
    w.advance(BACKOFF_MAX_MS + SETTLE);
    assert_eq!(w.shots(&a).len(), before);

    // `ekip schedules` reads the same from the log, with no node
    let dir = w.dir.clone();
    drop(w);
    let cli = |args: &[&str]| {
        let state = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("state-{}", std::process::id()));
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ekip")).args(args).current_dir(&dir).env("EKIP_STATE", state).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let line: Value = serde_json::from_str(cli(&["schedules"]).trim()).unwrap();
    assert_eq!((&line["needs_review"], &line["attention"]), (&json!(true), &json!("needs_review")), "{line}");
    let table = cli(&["schedules", "--table"]);
    assert!(table.contains("! NEEDS REVIEW") && table.contains("after a person's wake"), "{table}");
}

/// A person's message the agent was already shown does not open it again and again, when the
/// subscription it matches has a cursor of its own.
#[test]
fn a_persons_old_message_does_not_reopen_an_agent_that_stopped() {
    let mut w = world("empty-cursor");
    let a = w.spawn("a", "");
    w.first_wake(&a, Some(json!({ "filter": { "in": [w.board] }, "cursor": "" })));
    let board = w.board.clone();
    w.ada().emit(&board, "please look", &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), 2);
    fail_in_a_row(&mut w, &a, MAX);
    stays_closed(&mut w, &a);
    w.ada().emit(&board, "and now", &[], &[], None, None).unwrap();
    let before = w.shots(&a).len();
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), before + 1, "a new message from a person does");
}

/// A rate limit that says when it is over is waited out, and tried again then, however many
/// came before it.
#[test]
fn a_rate_limits_own_retry_time_is_kept_and_does_not_count() {
    let (w, a) = on_a_schedule("empty-limit");
    let mut w = w;
    fail(&mut w, &a);
    let k = &w.node.k;
    let key = k.store.load_agent_key("a").unwrap();
    let mut retry = 0;
    for _ in 0..2 * MAX {
        let opened = k.open_wake(&a, &key, &k.triggers(&a, &key).unwrap(), false, &Default::default()).unwrap();
        retry = w.now() + 120_000;
        let trace = json!({"observed":{"outcome":{"reason":"rate_limited","source":"provider","retry_at_ms":retry}}});
        k.close_wake_with(&opened.wake, How::Failed, &nothing_done(), Some(&trace)).unwrap();
    }
    let mut w = restart(w);
    assert_eq!(row(&w, &a)["needs_review"], false);
    let before = w.shots(&a).len();
    let left = retry - w.now();
    w.advance(left - 1);
    assert_eq!(w.shots(&a).len(), before, "not before the provider's time");
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), before + 1, "and then without a person");
}

fn restart(mut w: World) -> World {
    drop(w.node);
    let k = Kernel::open_with(&w.dir, setup(&w.time)).unwrap();
    let bodies: BTreeMap<String, Box<dyn kernel::body::Body>> = BTreeMap::from([("stand-in".to_string(), Box::new(w.stage.clone()) as Box<dyn kernel::body::Body>)]);
    let wake = kernel::wake::Config { window_ms: WINDOW, jitter_ms: JITTER, rest_ms: 0, timer_floor_ms: 0, person_slots: 0, ..Default::default() };
    let options = kernel::node::Options { wake, habitats: Some(w.dir.join("habitats")), profile: kernel::body::Profile::Plain, ..Default::default() };
    let time = w.time.clone();
    w.node = kernel::node::Node::new(k, Arc::new(move || time.load(Ordering::SeqCst)), options, bodies, "http://127.0.0.1:0/mcp".into(), Default::default()).unwrap();
    w
}
