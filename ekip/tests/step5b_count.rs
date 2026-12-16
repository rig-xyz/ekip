//! Step 5b, change 2: a count on a subscription, so that an agent waiting for several others is
//! woken once, when the last of them arrives, or by its timer, saying how many had.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::event::Draft;
use kernel::lens::Why;
use kernel::store::{self, Store};
use kernel::{At, Body, Event, Identity, Kernel, Line, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

// ---------------------------------------------------------------- counts

/// An orchestrator that subscribes, on its first wake, to the board with a count; and three
/// workers it waits for, made by a person.
fn waiting(name: &str, count: u64, timer: Option<u64>) -> (World, kernel::agent::Agent, Vec<kernel::agent::Agent>) {
    let mut w = world(name);
    let o = w.spawn("orch", "");
    let board = w.board.clone();
    let mut args = json!({ "filter": { "in": [board], "tags": ["done"] }, "count": count });
    if let Some(t) = timer {
        args["timer"] = json!(t);
    }
    let workers: Vec<_> = (0..3).map(|i| w.spawn(&format!("w{i}"), "")).collect();
    w.advance(SETTLE);
    let shot = w.last(&o);
    w.ok(&shot, "subscribe", args);
    w.end(&shot);
    for worker in &workers {
        let s = w.last(worker);
        w.end(&s);
    }
    (w, o, workers)
}

fn report(w: &mut World, worker: &kernel::agent::Agent, text: &str) -> String {
    w.as_agent(&format!("w{}", worker_index(w, worker))).emit(&w.board, text, &[], &["done".to_string()], None, None).unwrap().id
}

fn worker_index(w: &World, worker: &kernel::agent::Agent) -> usize {
    (0..3).find(|i| w.node.k.store.agent_keys().unwrap().into_iter().any(|(name, key)| name == format!("w{i}") && key == worker.key)).unwrap()
}

#[test]
fn a_count_wakes_once_when_the_nth_event_arrives() {
    let (mut w, o, workers) = waiting("5b-count", 3, None);
    let opened = w.shots(&o).len();
    report(&mut w, &workers[0], "one done");
    w.advance(SETTLE);
    report(&mut w, &workers[1], "two done");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened, "woken before the count");
    report(&mut w, &workers[2], "three done");
    w.advance(SETTLE);
    let shots = w.shots(&o);
    assert_eq!(shots.len(), opened + 1);
    let digest = &shots.last().unwrap().digest;
    assert!(matches!(&digest.why[..], [Why::Count { n: 3, .. }]), "{:?}", digest.why);
    assert!(kernel::prompt::digest(digest).contains("3 events matched subscription"), "{}", kernel::prompt::digest(digest));
    assert_eq!(digest.items.len(), 3);
}

#[test]
fn a_count_reached_while_the_session_is_open_wakes_once_after_it() {
    let mut w = world("5b-count-open");
    let o = w.spawn("orch", "");
    let workers: Vec<_> = (0..3).map(|i| w.spawn(&format!("w{i}"), "")).collect();
    w.advance(SETTLE);
    let shot = w.last(&o);
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "count": 3 }));
    for worker in &workers {
        let s = w.last(worker);
        w.ok(&s, "emit", json!({ "space": w.board.clone(), "body": "done" }));
        w.end(&s);
    }
    let opened = w.shots(&o).len();
    w.end(&shot);
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
    assert!(matches!(&w.last(&o).digest.why[..], [Why::Count { n: 3, .. }]));
}

#[test]
fn a_count_survives_a_restart_of_the_node() {
    let (mut w, o, workers) = waiting("5b-count-restart", 3, None);
    let opened = w.shots(&o).len();
    report(&mut w, &workers[0], "one");
    report(&mut w, &workers[1], "two");
    w.advance(SETTLE);
    let World { dir, node, time, stage, board } = w;
    drop(node);
    let node = node_on(&dir, &time, &stage, Kernel::open_with(&dir, setup(&time)).unwrap());
    let mut w = World { dir, node, time, stage, board };
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened);
    // the index rebuilt from the files counts the same
    w.node.k.rebuild().unwrap();
    report(&mut w, &workers[2], "three");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
    assert!(matches!(&w.last(&o).digest.why[..], [Why::Count { n: 3, .. }]));
}

#[test]
fn a_timer_beside_a_count_says_how_many_had_arrived() {
    let (mut w, o, workers) = waiting("5b-count-timer", 3, Some(10_000));
    let opened = w.shots(&o).len();
    report(&mut w, &workers[0], "one");
    report(&mut w, &workers[1], "two");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened);
    w.advance(10_000);
    let shots = w.shots(&o);
    assert_eq!(shots.len(), opened + 1);
    let digest = &shots.last().unwrap().digest;
    assert!(matches!(&digest.why[..], [Why::Timer { count: Some((2, 3)), .. }]), "{:?}", digest.why);
    assert!(kernel::prompt::digest(digest).contains("2 of 3"), "{}", kernel::prompt::digest(digest));
    // the wake spent it: the third arrives and nothing wakes
    let s = w.last(&o);
    w.end(&s);
    report(&mut w, &workers[2], "three");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
}

#[test]
fn a_persons_mention_wakes_at_once_and_the_count_goes_on() {
    let (mut w, o, workers) = waiting("5b-count-mention", 3, None);
    let opened = w.shots(&o).len();
    report(&mut w, &workers[0], "one");
    let board = w.board.clone();
    w.ada().emit(&board, "how is it going?", &[], &[kernel::lens::mention(&o.key)], None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1, "the mention woke it");
    let s = w.last(&o);
    w.end(&s);
    // the count was not spent by a wake it did not cause, and still counts from where it began
    report(&mut w, &workers[1], "two");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
    report(&mut w, &workers[2], "three");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 2);
    assert!(matches!(&w.last(&o).digest.why[..], [Why::Count { n: 3, .. }]), "{:?}", w.last(&o).digest.why);
}

#[test]
fn a_count_of_one_is_todays_subscription() {
    let (mut w, o, workers) = waiting("5b-count-one", 1, None);
    let opened = w.shots(&o).len();
    report(&mut w, &workers[0], "one");
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
}

#[test]
fn a_count_is_bounded_needs_a_filter_and_does_not_repeat() {
    let mut w = world("5b-count-bounds");
    let o = w.spawn("orch", "");
    w.advance(SETTLE);
    let shot = w.last(&o);
    let board = w.board.clone();
    for (args, says) in [
        (json!({ "filter": { "in": [board] }, "count": 0 }), "1 to 256"),
        (json!({ "filter": { "in": [board] }, "count": 257 }), "1 to 256"),
        (json!({ "filter": { "in": [board] }, "count": 1000 }), "1 to 256"),
        (json!({ "timer": 1000, "count": 3 }), "filter"),
        (json!({ "filter": { "in": [board] }, "count": 3, "repeat": true }), "repeat"),
    ] {
        let reply = w.call(&shot, "subscribe", args.clone());
        assert!(!reply.ok, "{args} was taken");
        assert!(reply.value.to_string().contains(says), "{args}: {}", reply.value);
    }
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": 256 }));
    // a record written around the call, by a key that reads the board, is not valid
    let filter = serde_json::to_value(kernel::Filter { spaces: vec![board.clone()], ..Default::default() }).unwrap();
    let forger = Identity::generate();
    let grant = w.ada().grant(&forger.id(), What::Read, Some(&board), false).unwrap().id;
    let ops = [
        json!({ "op": "subscribe", "filter": filter, "count": 0 }),
        json!({ "op": "subscribe", "filter": filter, "count": 257 }),
        json!({ "op": "subscribe", "filter": filter, "count": 2, "repeat": true }),
        json!({ "op": "subscribe", "timer": 5, "count": 2 }),
    ];
    for op in &ops {
        forge(&w.node.k, &forger, KERNEL_SPACE, None, &op.to_string(), &[grant.clone(), board.clone()], None, None);
    }
    w.tick();
    let rejected = w.node.k.rejected().unwrap().into_iter().filter(|(by, _, why)| *by == forger.id() && why.contains("count")).count();
    assert_eq!(rejected, ops.len(), "{:?}", w.node.k.rejected());
    let _ = o;
}

#[test]
fn a_tainted_session_may_count_once_but_not_repeat() {
    let mut w = world("5b-count-taint");
    let o = w.spawn("orch", "");
    let board = w.board.clone();
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "outside", &[], None, None);
    w.advance(SETTLE);
    let shot = w.last(&o);
    w.ok(&shot, "fetch", json!({ "hash": outside.id }));
    // one count, like any one subscription, is allowed while tainted
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": 2 }));
    let reply = w.call(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": 2, "repeat": true }));
    assert!(!reply.ok);
}

#[test]
fn a_session_arms_so_many_counts_at_once_and_no_ladder_beyond() {
    let mut w = world("5b-count-ladder");
    let o = w.spawn("orch", "");
    let board = w.board.clone();
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "outside", &[], None, None);
    w.advance(SETTLE);
    let shot = w.last(&o);
    w.ok(&shot, "fetch", json!({ "hash": outside.id }));
    // a count outlives its session: each would be a later wake, so only so many wait at once
    let max = kernel::kernel::COUNTS_LIVE_MAX;
    let ids: Vec<String> = (1..=max).map(|n| w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": n + 1, "timer": 3_600_000 }))["id"].as_str().unwrap().to_string()).collect();
    let reply = w.call(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": 2 }));
    assert!(!reply.ok, "a count past {max} was taken");
    assert!(reply.value.to_string().contains(&format!("at most {max} counts")) && reply.value.to_string().contains(&ids[0]), "{}", reply.value);
    // an uncounted subscription is not held to it, and stopping one frees a place
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] } }));
    w.ok(&shot, "subscribe", json!({ "stop": ids[0] }));
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] }, "count": 2 }));
}

#[test]
fn a_count_on_a_gated_space_counts_only_what_its_filter_admits() {
    let mut w = world("5b-count-gate");
    let checks = std::collections::BTreeMap::from([("has-pass".to_string(), kernel::gate::Check { argv: vec!["/usr/bin/grep".into(), "-q".into(), "PASS".into(), "claim".into()], read: vec![], ms: None, output: false, project: None, scored: false })]);
    kernel::gate::set_checks(&w.node.k.store, &checks).unwrap();
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    w.ada().gate(&results, "has-pass").unwrap();
    let board = w.board.clone();
    let gives = vec![Give::new(What::Read, Some(&board), false), Give::new(What::Read, Some(&results), false), Give::new(What::Write, Some(&results), false)];
    let o = w.ada().spawn(Some("orch"), "", "stand-in", &gives, None).unwrap();
    let worker = w.ada().spawn(Some("worker"), "", "stand-in", &gives, None).unwrap();
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "outside", &[], None, None);
    w.advance(SETTLE);
    let shot = w.last(&o);
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [results], "tainted": false }, "count": 3 }));
    w.end(&shot);
    let opened = w.shots(&o).len();
    // a tainted worker writes three claims; one fails its check
    let s = w.last(&worker);
    w.ok(&s, "fetch", json!({ "hash": outside.id }));
    let claims: Vec<String> = ["PASS one", "PASS two", "nope"].iter().map(|b| w.ok(&s, "emit", json!({ "space": results, "body": b }))["id"].as_str().unwrap().to_string()).collect();
    w.end(&s);
    settle(&mut w, &claims.iter().map(String::as_str).collect::<Vec<_>>());
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened, "two admitted and one refused is not three");
    let s = w.as_agent("worker");
    let fourth = s.emit(&results, "PASS three", &[], &[], None, None).unwrap().id;
    drop(s);
    settle(&mut w, &[&fourth]);
    w.advance(SETTLE);
    assert_eq!(w.shots(&o).len(), opened + 1);
}

fn settle(w: &mut World, claims: &[&str]) {
    for _ in 0..400 {
        w.tick();
        if claims.iter().all(|c| w.node.k.judgement(c).unwrap().is_some()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("not judged: {:?}", w.node.notes);
}

fn swarm_of_format(format: u64) -> (Kernel, Identity) {
    let dir = folder("5b-format");
    let founder = Identity::generate();
    let body = format!("{{\"op\":\"root\",\"format\":{format}}}");
    let draft = Draft { at: At(1, 0), via: None, space: KERNEL_SPACE.into(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body: Body::Text(body) };
    let root = Event::sign(&founder, draft);
    let store = Store::new(store::dir_in(&dir), &root.id, None).unwrap();
    store.create(&root.id).unwrap();
    store.append(&founder.id(), &[serde_json::to_string(&Line { event: root, stamp: None }).unwrap()]).unwrap();
    let k = Kernel::open(&dir).unwrap();
    k.store.save_key("ada", &founder).unwrap();
    (k, founder)
}

#[test]
fn a_swarm_of_format_2_takes_no_count() {
    let (k, _) = swarm_of_format(2);
    let ada = k.session_as("ada").unwrap();
    let space = ada.create_space("board", Rule::Open, None).unwrap();
    let filter = kernel::Filter { spaces: vec![space], ..Default::default() };
    ada.subscribe(&filter, None).unwrap();
    let counted = ada.subscribe_counted(&filter, None, 2);
    assert!(counted.is_err_and(|e| e.to_string().contains("format 3")));
}

#[test]
fn waits_for_shows_how_many_of_the_count_have_arrived() {
    let (mut w, o, workers) = waiting("5b-progress", 3, None);
    assert!(w.node.k.waits_for(&o).unwrap().ends_with("(0 of 3)"), "{}", w.node.k.waits_for(&o).unwrap());
    report(&mut w, &workers[0], "one done");
    report(&mut w, &workers[1], "two done");
    let said = w.node.k.waits_for(&o).unwrap();
    assert!(said.ends_with("(2 of 3)"), "{said}");
}

#[test]
fn waits_for_shows_the_count_beside_a_timer() {
    let (mut w, o, workers) = waiting("5b-progress-timer", 3, Some(3_600_000));
    report(&mut w, &workers[0], "one done");
    let said = w.node.k.waits_for(&o).unwrap();
    assert!(said.contains("1 of 3"), "{said}");
}

#[test]
fn cli_subscribe_count_requires_a_filter() {
    let dir = folder("5b-cli-count-filter");
    let state = dir.join("state");
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ekip"))
            .args(args)
            .current_dir(&dir)
            .env("EKIP_STATE", &state)
            .output()
            .unwrap()
    };
    assert!(run(&["init", "--as", "ada"]).status.success());
    assert!(run(&["space", "board", "--as", "ada"]).status.success());
    // --count with no filter flags must be refused, matching the MCP tool
    let out = run(&["subscribe", "--count", "2", "--as", "ada"]);
    assert!(!out.status.success(), "expected failure without filter: {}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("filter"), "{err}");
    // --count with --timer alone and no filter must also be refused
    let out = run(&["subscribe", "--count", "2", "--timer", "1000", "--as", "ada"]);
    assert!(!out.status.success(), "expected failure with timer alone: {}", String::from_utf8_lossy(&out.stdout));
    // --count with a filter succeeds
    let out = run(&["subscribe", "--in", "board", "--count", "2", "--as", "ada"]);
    assert!(out.status.success(), "expected success with --in: {}", String::from_utf8_lossy(&out.stderr));
}
