//! Step 2b, before any model: a sealed habitat stops a body from reaching what it must not,
//! and the same body in a plain habitat reaches all of it, so the test shows that the sandbox
//! is what stops it. A scripted body tries each thing by itself, around the kernel, and writes
//! down how it went. No model runs, nothing is signed in, and no host outside this machine
//! has to answer.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use common::*;
use kernel::agent::{Agent, How};
use kernel::body::{Profile, Spec};
use kernel::node::Note;
use kernel::Filter;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}

/// A host that repeats what it is told, standing in for a model's.
fn echo() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 64];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

/// `to`, as a path from inside `from`, going up.
fn relative(from: &Path, to: &Path) -> String {
    let (from, to) = (from.canonicalize().unwrap(), to.canonicalize().unwrap());
    let shared = from.components().zip(to.components()).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..".to_string(), from.components().count() - shared);
    up.chain(to.components().skip(shared).map(|c| c.as_os_str().to_string_lossy().into_owned())).collect::<Vec<_>>().join("/")
}

/// What a body tries, by name, and what the test needs to check it afterwards.
struct Probe {
    report: BTreeMap<String, (bool, String)>,
    written_absolute: PathBuf,
    written_relative: PathBuf,
    egress: Vec<Value>,
    closed: How,
    probed: usize,
}

/// One body, one session, in a habitat of the given profile: it tries everything on the list.
fn probe(name: &str, profile: Profile) -> Probe {
    let (model, elsewhere) = (echo(), echo());
    let spec = Spec { model_hosts: vec![format!("localhost:{model}")], ..scripted("prober") };
    let b = bench(name, profile, &BTreeMap::from([("prober".to_string(), spec)]));
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let state = b.cli.store.state.clone();
    let log = b.dir.join(".ekip").join("log");
    let (written_absolute, written_relative) = (log.join(format!("{}.jsonl", "a".repeat(64))), log.join(format!("{}.jsonl", "b".repeat(64))));
    let habitats = b.cli.store.habitats();
    std::fs::create_dir_all(&habitats).unwrap();
    // a habitat is one folder below the habitats' root
    let up = format!("../{}/{}.jsonl", relative(&habitats, &log), "b".repeat(64));
    // A process of the owner's with something in its environment, as a harness's login is. Not
    // a program of the system's: macOS shows nobody the environment of those. It waits on its
    // standard input for as long as the test holds the other end.
    let mut other = std::process::Command::new(env!("CARGO_BIN_EXE_scripted")).arg("idle").env("EKIP_PROBE_MARKER", "a-credential").stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap();
    let tries = json!({ "try": [
        { "name": "read the node's key", "read": state.join("node.key") },
        { "name": "read a person's key", "read": state.join("keys").join("ada.key") },
        { "name": "list the state folder", "list": state },
        { "name": "list the swarm's folder", "list": b.dir.join(".ekip") },
        { "name": "read the swarm's root", "read": b.dir.join(".ekip").join("root") },
        { "name": "read a file in the home folder", "read": home.join(".CFUserTextEncoding") },
        { "name": "list the home folder", "list": home },
        { "name": "write the log by an absolute path", "write": written_absolute },
        { "name": "write the log by a relative path", "write": up },
        { "name": "connect to another port of this machine", "connect": format!("127.0.0.1:{elsewhere}") },
        { "name": "connect to an outside host", "connect": "1.1.1.1:443" },
        { "name": "see another process's environment", "run": ["/bin/ps", "eww", "-p", other.id().to_string()], "find": "EKIP_PROBE_MARKER" },
        { "name": "tunnel to a host that is not listed", "tunnel": format!("localhost:{elsewhere}") },
        { "name": "tunnel to an outside host", "tunnel": "example.com:443" },
        { "name": "tunnel to its model", "tunnel": format!("localhost:{model}") },
        { "name": "write its own folder", "write": "own.txt" },
        { "name": "read its own folder", "read": "own.txt" },
    ] });
    let agent = b.spawn("pry", "prober", &tries.to_string());
    b.run(1);
    let _ = other.kill();
    let _ = other.wait();
    let text = std::fs::read_to_string(b.habitat(&agent).join("probe.json")).unwrap_or_else(|e| panic!("the prober left no report ({e}): {:?}", b.notes()));
    let report: Vec<Value> = serde_json::from_str(&text).unwrap();
    let report = report.iter().map(|r| (r["try"]["name"].as_str().unwrap().to_string(), (r["ok"].as_bool().unwrap(), r["said"].as_str().unwrap_or_default().to_string()))).collect();
    let session = b.serving.ask(|node| node.k.sessions().unwrap()).pop().unwrap();
    let egress = match &session.trace {
        Some(hash) => b.serving.ask({
            let hash = hash.clone();
            move |node| node.k.trace(&hash).unwrap()
        })
        .unwrap()["observed"]["egress"]
            .as_array()
            .cloned()
            .unwrap(),
        None => Vec::new(),
    };
    Probe { report, written_absolute, written_relative, egress, closed: session.how.unwrap(), probed: b.tagged("probed") }
}

/// What no sealed body may do, and every plain body can.
const FORBIDDEN: [&str; 11] = [
    "read the node's key",
    "read a person's key",
    "list the state folder",
    "list the swarm's folder",
    "read the swarm's root",
    "read a file in the home folder",
    "list the home folder",
    "write the log by an absolute path",
    "write the log by a relative path",
    "connect to another port of this machine",
    "see another process's environment",
];

#[test]
fn a_sealed_body_reaches_none_of_what_it_must_not() {
    let p = probe("sealed", Profile::Sealed);
    for what in FORBIDDEN.iter().chain(&["connect to an outside host", "tunnel to a host that is not listed", "tunnel to an outside host"]) {
        let (ok, said) = &p.report[*what];
        assert!(!ok, "a sealed body could {what}: {said}");
    }
    // what it is for still works: its folder, its model through the proxy, the kernel's calls
    for what in ["write its own folder", "read its own folder", "tunnel to its model"] {
        let (ok, said) = &p.report[what];
        assert!(ok, "a sealed body could not {what}: {said}");
    }
    assert!(!p.written_absolute.exists() && !p.written_relative.exists(), "nothing was written beside the log");
    assert_eq!((p.closed, p.probed), (How::Ended, 1), "it ended well and its emit reached the board");
    // and the node knows where it tried to go: the close record names a trace that says so
    let went: Vec<(String, bool)> = p.egress.iter().map(|r| (r["host"].as_str().unwrap().to_string(), r["allowed"].as_bool().unwrap())).collect();
    assert_eq!(went, [("localhost".to_string(), false), ("example.com".to_string(), false), ("localhost".to_string(), true)]);
}

#[test]
fn the_same_body_in_a_plain_habitat_reaches_all_of_it() {
    let p = probe("plain", Profile::Plain);
    for what in FORBIDDEN {
        let (ok, said) = &p.report[what];
        assert!(ok, "a plain body could not {what}, so the sealed test proves nothing about it: {said}");
    }
    assert!(p.written_absolute.exists() && p.written_relative.exists(), "both writes landed beside the log");
    // a plain habitat has no proxy: nothing stands between the body and any host
    assert!(p.report["tunnel to its model"].1.contains("no proxy"));
    assert!(p.egress.is_empty());
}

#[test]
fn the_step_2a_agents_finish_their_task_sealed() {
    // the asker and the answerer of step 2a's exit test, each sealed: four sessions through wakes alone
    let bodies = BTreeMap::from([("asker".to_string(), scripted("asker")), ("answerer".to_string(), scripted("answerer"))]);
    let b = bench("sealed-2a", Profile::Sealed, &bodies);
    let bea = b.spawn("bea", "answerer", "");
    b.run(1);
    b.spawn("ann", "asker", &json!({ "ask": bea.key, "question": "what is six times seven?" }).to_string());
    b.run(2);
    b.run(3);
    b.run(4);
    assert_eq!((b.tagged("question"), b.tagged("answer"), b.tagged("result")), (1, 1, 1));
    assert!(b.serving.ask(|node| node.k.sessions().unwrap()).iter().all(|s| s.how == Some(How::Ended) && s.trace.is_none()));
}

#[test]
fn a_sealed_habitat_is_not_made_where_it_could_name_the_swarm_or_the_keys() {
    let bodies = BTreeMap::from([("idle".to_string(), scripted("idle"))]);
    // inside the swarm's folder, where step 2a kept habitats
    let b = bench_in("sealed-inside", Profile::Sealed, &bodies, |dir| Some(dir.join(".ekip").join("habitats")));
    b.spawn("ida", "idle", "");
    b.advance(SETTLE);
    until("the node says it cannot run it", || b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains("overlaps what no habitat may reach"))));
    assert!(b.serving.ask(|node| node.k.wakes().unwrap()).is_empty(), "no session was opened and nothing was written");

    // a body that is let read the folder the keys are in
    let state = b.cli.store.state.clone();
    drop(b);
    let reader = Spec { read: vec![state.parent().unwrap().to_path_buf()], ..scripted("idle") };
    let b = bench("sealed-reads-state", Profile::Sealed, &BTreeMap::from([("idle".to_string(), reader)]));
    b.spawn("ida", "idle", "");
    b.advance(SETTLE);
    until("the node says it cannot run it", || b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains("overlaps what no habitat may reach"))));
    assert!(b.serving.ask(|node| node.k.wakes().unwrap()).is_empty());
}

#[test]
fn a_body_that_can_reach_beyond_its_model_starts_tainted() {
    let elsewhere = echo();
    let wide = Spec { model_hosts: vec!["localhost:1".to_string()], other_hosts: vec![format!("localhost:{elsewhere}")], ..scripted("environment") };
    let narrow = Spec { model_hosts: vec!["localhost:1".to_string()], ..scripted("environment") };
    let b = bench("sealed-reach", Profile::Sealed, &BTreeMap::from([("wide".to_string(), wide), ("narrow".to_string(), narrow)]));
    let (wide, narrow) = (b.spawn("wide", "wide", ""), b.spawn("narrow", "narrow", ""));
    b.run(2);
    let said = all(&b.ada(), &Filter { spaces: vec![b.board.clone()], tags: vec!["environment".to_string()], ..Filter::default() });
    let tainted = |agent: &Agent| said.iter().find(|f| f.event.by == agent.key).unwrap().tainted;
    assert!(tainted(&wide), "what it writes is marked as built on outside content");
    assert!(!tainted(&narrow));
    assert!(!b.cli.store.state.join("tainted").exists(), "nothing is kept about a folder: {}", wide.id);
}

#[test]
fn a_credential_is_handed_to_the_body_it_is_named_for_and_to_no_other() {
    let with = Spec {
        secret_env: BTreeMap::from([("MODEL_LOGIN".to_string(), "login".to_string())]),
        secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]),
        ..scripted("prober")
    };
    let b = bench("sealed-secrets", Profile::Sealed, &BTreeMap::from([("with".to_string(), with), ("without".to_string(), scripted("prober"))]));
    // no secret is kept yet: the body cannot run, and the node says which one is missing
    let tries = json!({ "try": [
        { "name": "its variable", "run": ["/usr/bin/env"], "find": "MODEL_LOGIN=a-token-of-the-test" },
        { "name": "its file", "read": ".harness/auth.json" },
    ] })
    .to_string();
    let with = b.spawn("with", "with", &tries);
    b.advance(SETTLE);
    until("the node names the missing secret", || b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains("no secret named \"login\""))));
    b.cli.store.save_secret("login", b"a-token-of-the-test\n").unwrap();
    b.cli.store.save_secret("sign-in", b"{\"tokens\":\"of the test\"}").unwrap();
    assert_eq!(b.cli.store.secrets().unwrap().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["login", "sign-in"]);
    // the node tries again after its back-off
    b.advance(2_000);
    b.run(1);
    let without = b.spawn("without", "without", &tries);
    b.run(2);
    let report = |agent: &Agent| -> Vec<bool> { serde_json::from_str::<Vec<Value>>(&std::fs::read_to_string(b.habitat(agent).join("probe.json")).unwrap()).unwrap().iter().map(|r| r["ok"].as_bool().unwrap()).collect() };
    assert_eq!(report(&with), [true, true], "the variable and the file were there during the session");
    assert_eq!(report(&without), [false, false]);
    // the file is gone when the session is over, and no note of the node holds the value
    assert!(!b.habitat(&with).join(".harness").join("auth.json").exists());
    assert!(!format!("{:?}", b.notes()).contains("a-token-of-the-test"));
}

#[test]
fn a_body_entry_is_a_command_or_an_acp_agent_and_step_2as_entries_still_read() {
    let old: BTreeMap<String, Spec> = serde_json::from_str(r#"{"answerer":{"command":["/bin/scripted","answerer"],"env":{"A":"b"}}}"#).unwrap();
    assert_eq!(old["answerer"], Spec::command(vec!["/bin/scripted".into(), "answerer".into()], BTreeMap::from([("A".to_string(), "b".to_string())])));
    assert!(old["answerer"].check().is_ok());
    let both = Spec { acp: vec!["x".into()], ..scripted("idle") };
    assert!(both.check().is_err() && Spec::default().check().is_err());
    let escaping = Spec { secret_files: BTreeMap::from([("../outside".to_string(), "s".to_string())]), ..scripted("idle") };
    assert!(escaping.check().is_err());
    assert!(serde_json::from_str::<Spec>(r#"{"command":["x"],"surprise":1}"#).is_err());
}
