//! Slice 3 of open by default: `sealed` and `writes` on `spawn`. A spawn may only narrow: a
//! sealed agent runs on a body that runs sealed here, and every agent it spawns is sealed too;
//! `writes: false` gives no worktree. Checked by the tool call, the log's index and the node
//! when a session opens. Against scripted agents: no model runs.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::agent::{Agent, Give, Narrow};
use kernel::body::{Profile, Spec};
use kernel::node::Note;
use kernel::{Body, What};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}
fn open(spec: Spec) -> Spec {
    Spec { habitat: Some(Profile::Open), ..spec }
}
fn sealed(spec: Spec) -> Spec {
    Spec { habitat: Some(Profile::Sealed), ..spec }
}
fn bodies(entries: &[(&str, Spec)]) -> BTreeMap<String, Spec> {
    entries.iter().map(|(n, s)| (n.to_string(), s.clone())).collect()
}

/// A node with both kinds: a sealed and an open caller, a sealed and an open `environment`.
fn mixed(name: &str) -> Bench {
    bench(name, Profile::Open, &bodies(&[("shut", sealed(scripted("caller"))), ("free", open(scripted("caller"))), ("lid", sealed(scripted("environment"))), ("wide", open(scripted("environment")))]))
}

/// A caller on `body`, holding the board with the right to pass it on and a spawn grant.
fn caller(b: &Bench, name: &str, body: &str, calls: Value) -> Agent {
    let gives = [Give::new(What::Read, Some(&b.board), true), Give::new(What::Write, Some(&b.board), true), Give::new(What::Spawn, None, false)];
    b.ada().spawn(Some(name), &json!({ "calls": calls }).to_string(), body, &gives, None).unwrap()
}

/// A spawn call for the caller to make: on `body`, with the board passed on, and `more`.
fn spawn_call(body: &str, more: Value) -> Value {
    let mut args = json!({ "seed": "", "body": body, "grants": [{ "what": "read", "space": "{board}" }, { "what": "write", "space": "{board}" }] });
    for (k, v) in more.as_object().unwrap() {
        args[k] = v.clone();
    }
    json!({ "tool": "spawn", "args": args })
}

/// What a caller's calls answered, in order.
fn answers(b: &Bench, by: &Agent) -> Vec<(bool, Value)> {
    let found = b.events("called").into_iter().find(|f| f.event.by == by.key).unwrap_or_else(|| panic!("{:?}", b.notes()));
    let Body::Text(text) = &found.event.body else { panic!("a blob") };
    serde_json::from_str::<Vec<Value>>(text).unwrap().into_iter().map(|a| (a["ok"].as_bool().unwrap(), a["value"].clone())).collect()
}

/// Move the clock until `n` sessions were opened and are over: a child's first wake comes after
/// the session that spawned it.
fn settle(b: &Bench, n: usize) {
    until(&format!("{n} sessions, all closed"), || {
        b.advance(SETTLE);
        let wakes = b.serving.ask(|node| node.k.wakes().unwrap());
        wakes.len() >= n && wakes.iter().all(|w| w.closed.is_some())
    });
}

fn agent(b: &Bench, key: &str) -> Agent {
    b.cli.agents().unwrap().into_iter().find(|a| a.key == key).unwrap()
}

/// Where an `environment` agent's session worked: its own folder when sealed, the project when open.
fn worked_in(b: &Bench, agent: &Agent) -> PathBuf {
    let found = b.events("environment").into_iter().find(|f| f.event.by == agent.key).unwrap_or_else(|| panic!("{:?}", b.notes()));
    let said: Value = serde_json::from_slice(&b.cli.item_bytes(&found.event.id).unwrap()).unwrap();
    PathBuf::from(said["cwd"].as_str().unwrap()).canonicalize().unwrap()
}

fn ran_sealed(b: &Bench, agent: &Agent) -> bool {
    worked_in(b, agent) == b.habitat(agent).canonicalize().unwrap()
}

#[test]
fn a_sealed_spawn_on_a_sealed_body_is_recorded_and_runs_sealed_and_on_an_open_body_is_refused_with_the_list() {
    let b = mixed("s3-asked");
    let c = caller(&b, "cal", "free", json!([spawn_call("lid", json!({ "sealed": true })), spawn_call("wide", json!({ "sealed": true }))]));
    settle(&b, 2);
    let said = answers(&b, &c);
    assert!(said[0].0, "{said:?}");
    let child = agent(&b, said[0].1["agent"].as_str().unwrap());
    assert!(child.sealed);
    assert!(ran_sealed(&b, &child));
    // asked of an open body: refused, naming the bodies that run sealed here
    assert!(!said[1].0);
    let why = said[1].1["error"].as_str().unwrap();
    assert!(why.contains("runs open on this node") && why.contains("The bodies that run sealed here: lid, shut"), "{why}");
    assert_eq!(b.cli.agents().unwrap().len(), 2, "nothing was made of the refused spawn");
}

#[test]
fn a_sealed_session_spawns_sealed_without_asking_and_never_on_an_open_body() {
    let b = mixed("s3-session");
    // its own record does not say sealed: its session runs sealed, and that is enough
    let c = caller(&b, "sel", "shut", json!([spawn_call("lid", json!({})), spawn_call("wide", json!({})), spawn_call("wide", json!({ "sealed": false }))]));
    assert!(!agent(&b, &c.key).sealed);
    settle(&b, 2);
    let said = answers(&b, &c);
    assert!(said[0].0, "{said:?}");
    let child = agent(&b, said[0].1["agent"].as_str().unwrap());
    assert!(child.sealed);
    assert!(ran_sealed(&b, &child));
    for (ok, value) in &said[1..] {
        assert!(!ok);
        assert!(value["error"].as_str().unwrap().contains("this session runs sealed, and so does every agent it spawns"), "{value}");
    }
}

#[test]
fn with_no_sealed_body_a_sealed_spawn_says_how_a_person_makes_one() {
    let b = bench("s3-none", Profile::Open, &bodies(&[("free", open(scripted("caller"))), ("wide", open(scripted("environment")))]));
    let c = caller(&b, "cal", "free", json!([spawn_call("wide", json!({ "sealed": true }))]));
    b.run(1);
    let why = answers(&b, &c)[0].1["error"].as_str().unwrap().to_string();
    assert!(why.contains("No body runs sealed on this node") && why.contains("ekip login") && why.contains("--sealed"), "{why}");
}

#[test]
fn an_agent_spawned_sealed_whose_body_was_made_open_is_held_back_and_never_runs_open() {
    let b = mixed("s3-edited");
    let gives = [Give::new(What::Read, Some(&b.board), false), Give::new(What::Write, Some(&b.board), false)];
    let child = b.ada().spawn_narrowed(Some("kid"), None, "", "lid", None, None, Narrow { sealed: true, writes: None }, &gives, None).unwrap();
    // the person makes its body open by hand, before it ever runs
    let mut all = kernel::body::bodies(&b.cli.store).unwrap();
    all.insert("lid".into(), open(scripted("environment")));
    kernel::body::set_bodies(&b.cli.store, &all).unwrap();
    for _ in 0..10 {
        b.advance(SETTLE);
    }
    let notes = b.notes();
    assert!(notes.iter().any(|n| matches!(n, Note::CannotRun { agent, why } if *agent == child.key && why.contains("spawned sealed") && why.contains("ekip body lid --sealed"))), "{notes:?}");
    assert!(b.serving.ask(|node| node.k.wakes().unwrap()).is_empty(), "no session opened");
    // sealed again: it runs, sealed
    all.insert("lid".into(), sealed(scripted("environment")));
    kernel::body::set_bodies(&b.cli.store, &all).unwrap();
    b.advance(kernel::node::BACKOFF_MAX_MS);
    b.run(1);
    assert!(ran_sealed(&b, &child));
}

#[test]
fn writes_false_gives_no_worktree_and_writes_true_is_only_for_a_body_that_writes() {
    let b = bench_after(
        "s3-writes",
        Profile::Open,
        &bodies(&[("free", open(scripted("caller"))), ("work", Spec { writes: true, ..open(scripted("environment")) }), ("wide", open(scripted("environment")))]),
        |_| None,
        |k| {
            let dir = k.store.dir.parent().unwrap();
            let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).status().unwrap().success());
            git(&["init", "--quiet"]);
            std::fs::write(dir.join("README.md"), "a project\n").unwrap();
            git(&["add", "README.md"]);
            git(&["commit", "--quiet", "-m", "first"]);
        },
    );
    let c = caller(&b, "cal", "free", json!([spawn_call("work", json!({ "writes": false })), spawn_call("wide", json!({ "writes": true })), spawn_call("work", json!({}))]));
    settle(&b, 3);
    let said = answers(&b, &c);
    let reader = agent(&b, said[0].1["agent"].as_str().unwrap());
    assert_eq!(reader.writes, Some(false));
    assert_eq!(worked_in(&b, &reader), b.dir.canonicalize().unwrap(), "it works in the project itself");
    let worktrees = kernel::worktree::Worktrees::read(&b.cli.store.state);
    assert!(!worktrees.contains_key(&reader.id));
    // the same body without it: a worktree
    let writer = agent(&b, said[2].1["agent"].as_str().unwrap());
    assert_eq!(writer.writes, None);
    assert!(worktrees.contains_key(&writer.id), "{worktrees:?}");
    assert!(!said[1].0 && said[1].1["error"].as_str().unwrap().contains("not marked as writing"), "{:?}", said[1]);
}

#[test]
fn a_configure_request_that_names_a_habitat_never_becomes_a_hold() {
    let b = mixed("s3-configure");
    let request = |op: Value| json!({ "tool": "emit", "args": { "space": "{board}", "tags": ["do:configure"], "body": op.to_string() } });
    let c = caller(
        &b,
        "cal",
        "free",
        json!([
            request(json!({ "op": "set_body", "body": "lid", "habitat": "open" })),
            request(json!({ "op": "batch", "changes": [{ "op": "add_body", "body": "new", "harness": "claude", "habitat": "open" }] })),
            // the same, given as a file
            json!({ "tool": "emit", "args": { "space": "{board}", "tags": ["do:configure"], "file": "request.json" } }),
        ]),
    );
    // the file is in the caller's own folder when its session starts
    let folder = b.habitat(&c);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("request.json"), json!({ "op": "set_body", "body": "lid", "habitat": "open" }).to_string()).unwrap();
    b.run(1);
    for (ok, value) in answers(&b, &c) {
        assert!(!ok && value["error"].as_str().unwrap().contains("cannot name a habitat"), "{value}");
    }
    assert_eq!(b.tagged("do:configure"), 0);
}

#[test]
fn an_all_sealed_swarm_runs_as_before() {
    let b = bench("s3-all-sealed", Profile::Sealed, &bodies(&[("shut", scripted("caller")), ("lid", scripted("environment"))]));
    let c = caller(&b, "cal", "shut", json!([spawn_call("lid", json!({}))]));
    settle(&b, 2);
    let said = answers(&b, &c);
    assert!(said[0].0, "{said:?}");
    let child = agent(&b, said[0].1["agent"].as_str().unwrap());
    assert!(ran_sealed(&b, &child));
    // what changes: its record says sealed, because its parent's session ran sealed
    assert!(child.sealed);
    assert!(!agent(&b, &c.key).sealed, "a person's spawn says nothing it was not asked");
}


#[test]
fn an_open_session_spawning_on_a_grant_from_a_sealed_agent_spawns_sealed_and_never_open() {
    let b = mixed("s3-grant");
    let on_board = [Give::new(What::Read, Some(&b.board), true), Give::new(What::Write, Some(&b.board), true)];
    b.ada().spawn_narrowed(Some("par"), None, "", "lid", None, None, Narrow { sealed: true, writes: None }, &[Give::new(What::Spawn, None, true)], None).unwrap();
    let c = b.ada().spawn(Some("cal"), &json!({ "calls": [spawn_call("wide", json!({})), spawn_call("lid", json!({}))] }).to_string(), "free", &on_board, None).unwrap();
    b.cli.session_as("par").unwrap().give_with(&c.key, &Give::new(What::Spawn, None, false)).unwrap();
    settle(&b, 3);
    let said = answers(&b, &c);
    assert!(!said[0].0 && said[0].1["error"].as_str().unwrap().contains("the spawn grant this uses comes from an agent recorded sealed"), "{said:?}");
    assert!(said[1].0, "{said:?}");
    let child = agent(&b, said[1].1["agent"].as_str().unwrap());
    assert!(child.sealed);
    assert!(!agent(&b, &c.key).sealed);
}

#[test]
fn a_sealed_caller_asking_for_sealed_false_on_a_sealed_body_is_refused() {
    let b = mixed("s3-sealed-false");
    let c = caller(&b, "sel", "shut", json!([spawn_call("lid", json!({ "sealed": false }))]));
    b.run(1);
    let said = answers(&b, &c);
    assert!(!said[0].0, "explicit sealed: false from a sealed session must be refused: {said:?}");
    let why = said[0].1["error"].as_str().unwrap();
    assert!(why.contains("this session runs sealed, and so does every agent it spawns") && why.contains("sealed cannot be false"), "{why}");
    assert_eq!(b.cli.agents().unwrap().len(), 1, "no child spawned on refused sealed: false");
}

#[test]
fn an_open_caller_with_a_grant_from_a_sealed_agent_asking_for_sealed_false_is_refused() {
    let b = mixed("s3-grant-sealed-false");
    let on_board = [Give::new(What::Read, Some(&b.board), true), Give::new(What::Write, Some(&b.board), true)];
    b.ada().spawn_narrowed(Some("par"), None, "", "lid", None, None, Narrow { sealed: true, writes: None }, &[Give::new(What::Spawn, None, true)], None).unwrap();
    let c = b.ada().spawn(Some("cal"), &json!({ "calls": [spawn_call("lid", json!({ "sealed": false }))] }).to_string(), "free", &on_board, None).unwrap();
    b.cli.session_as("par").unwrap().give_with(&c.key, &Give::new(What::Spawn, None, false)).unwrap();
    settle(&b, 2);
    let said = answers(&b, &c);
    assert!(!said[0].0, "explicit sealed: false on a grant from a sealed agent must be refused: {said:?}");
    let why = said[0].1["error"].as_str().unwrap();
    assert!(why.contains("the spawn grant this uses comes from an agent recorded sealed") && why.contains("sealed cannot be false"), "{why}");
    assert_eq!(b.cli.agents().unwrap().len(), 2, "no child spawned on refused sealed: false");
}
