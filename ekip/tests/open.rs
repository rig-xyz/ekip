//! Slice 1 of open by default: a body entry chooses its habitat, `open` or `sealed`, and an
//! entry that does not say takes the node's. An open session runs as the person: the node's
//! own environment and home, the swarm's project as its working folder, no credential handed,
//! nothing removed when it closes, and none of what a sealed entry forces on its harness. All
//! of it against the scripted agents and the stand-in ACP harness: no model runs.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::agent::How;
use kernel::body::{Harness, Limits, Profile, Spec};
use kernel::node::Note;
use kernel::Body;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}

fn fake(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string()], ..Spec::default() }
}

fn open(spec: Spec) -> Spec {
    Spec { habitat: Some(Profile::Open), ..spec }
}

fn sealed(spec: Spec) -> Spec {
    Spec { habitat: Some(Profile::Sealed), ..spec }
}

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        Body::Text(text) => text.clone(),
        Body::Blob(_) => panic!("a blob"),
    }
}

fn closed(b: &Bench) -> Vec<(How, String)> {
    b.notes().into_iter().filter_map(|n| if let Note::Closed { how, detail, .. } = n { Some((how, detail)) } else { None }).collect()
}

/// What the scripted `environment` body of an agent wrote: its variables and its folder.
fn environment(b: &Bench, agent: &kernel::agent::Agent) -> (BTreeMap<String, String>, PathBuf, bool) {
    let found = b.events("environment").into_iter().find(|f| f.event.by == agent.key).unwrap_or_else(|| panic!("{:?}", b.notes()));
    // a whole environment is large: its body is a blob, read here by its id
    let bytes = b.cli.item_bytes(&found.event.id).unwrap();
    let said: Value = serde_json::from_slice(&bytes).unwrap();
    let env = said["env"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect();
    (env, PathBuf::from(said["cwd"].as_str().unwrap()), found.tainted)
}

#[test]
fn an_open_session_inherits_the_nodes_environment_and_home_and_works_in_the_project() {
    let b = bench("open-env", Profile::Open, &BTreeMap::from([("me".to_string(), scripted("environment"))]));
    let agent = b.spawn("ora", "me", "");
    b.run(1);
    let (env, cwd, tainted) = environment(&b, &agent);
    // the person's own home and PATH, as the node has them, and not the agent's folder
    let home = std::env::var("HOME").unwrap();
    assert_eq!(env.get("HOME"), Some(&home));
    assert_eq!(env.get("PATH"), std::env::var("PATH").ok().as_ref());
    assert!(env.keys().any(|k| k == "USER" || k == "LOGNAME" || k == "TMPDIR"), "nothing else of the node's environment came: {env:?}");
    // it works in the swarm's project; its own folder is a scratch folder, never the home
    assert_eq!(cwd.canonicalize().unwrap(), b.dir.canonicalize().unwrap());
    let scratch = b.habitat(&agent);
    assert!(scratch.is_dir() && scratch.as_path() != std::path::Path::new(&home));
    // a node whose bodies are all open: an open session starts clean
    assert!(!tainted);
}

#[test]
fn a_sealed_entry_on_an_open_node_and_a_plain_node_keep_their_own_environment() {
    // the node's habitat is the default only: an entry that says sealed runs sealed
    let b = bench("open-node-sealed-entry", Profile::Open, &BTreeMap::from([("shut".to_string(), sealed(scripted("environment")))]));
    let agent = b.spawn("sia", "shut", "");
    b.run(1);
    let (env, cwd, _) = environment(&b, &agent);
    // a sealed session is told its folder by the path with no link in it, as `/private/var` for `/var`
    assert_eq!(PathBuf::from(&env["HOME"]).canonicalize().unwrap(), b.habitat(&agent).canonicalize().unwrap());
    assert_eq!(cwd.canonicalize().unwrap(), b.habitat(&agent).canonicalize().unwrap());
    assert!(!env.contains_key("USER"), "{env:?}");
}

#[test]
fn an_open_session_is_handed_no_secret_and_nothing_is_removed_when_it_closes() {
    // An open entry that also lists a path to forget, as an entry turned open from a sealed
    // one may: an open session forgets nothing. A secret is kept on the node, and not handed.
    let entry = open(Spec { forget: vec![".codex/auth.json".to_string()], ..scripted("environment") });
    let b = bench_after("open-no-secret", Profile::Open, &BTreeMap::from([("me".to_string(), entry)]), |_| None, |k| k.store.save_secret("token", b"never-handed-over").unwrap());
    let agent = b.spawn("ona", "me", "");
    // what is the person's own, where the harness keeps its sign-in: in the project, and in
    // the agent's own folder
    for folder in [b.dir.clone(), b.habitat(&agent)] {
        std::fs::create_dir_all(folder.join(".codex")).unwrap();
        std::fs::write(folder.join(".codex/auth.json"), "mine").unwrap();
    }
    b.run(1);
    let (env, _, _) = environment(&b, &agent);
    assert!(!env.contains_key("HANDED"), "a credential was handed to an open session");
    assert!(!env.values().any(|v| v.contains("never-handed-over")));
    assert!(!b.habitat(&agent).join("given.json").exists() && !b.dir.join("given.json").exists());
    // nothing removed: neither the file it would have forgotten, in either folder
    for folder in [b.dir.clone(), b.habitat(&agent)] {
        assert_eq!(std::fs::read_to_string(folder.join(".codex/auth.json")).unwrap(), "mine", "{}", folder.display());
    }
    // an entry that hands it, with no habitat of its own, on the same open node: written for a
    // sandbox, so it runs sealed, handed and removed as before
    let entry = Spec { secret_env: BTreeMap::from([("HANDED".to_string(), "token".to_string())]), forget: vec![".codex/auth.json".to_string()], ..scripted("environment") };
    let b = bench_after("sealed-secret", Profile::Open, &BTreeMap::from([("me".to_string(), entry)]), |_| None, |k| k.store.save_secret("token", b"handed-when-sealed").unwrap());
    let agent = b.spawn("sea", "me", "");
    std::fs::create_dir_all(b.habitat(&agent).join(".codex")).unwrap();
    std::fs::write(b.habitat(&agent).join(".codex/auth.json"), "left").unwrap();
    b.run(1);
    // it was handed the secret: the guard refused its environment, which holds it, at emit
    let ended = closed(&b);
    assert!(ended[0].1.contains("holds a credential that was handed to this session"), "{ended:?}");
    assert!(!b.habitat(&agent).join(".codex/auth.json").exists(), "a sealed session forgets what its entry says");
}

#[test]
fn an_open_acp_session_is_told_the_project_and_its_own_folder_and_not_that_it_is_confined() {
    let b = bench("open-acp", Profile::Open, &BTreeMap::from([("fake".to_string(), fake("worker"))]));
    let agent = b.spawn("wren", "fake", "say you are ready");
    b.run(1);
    // the stand-in writes what it was told into its working folder: the project
    let new: Value = serde_json::from_str(&std::fs::read_to_string(b.dir.join("session-new.json")).unwrap()).unwrap();
    assert_eq!(PathBuf::from(new["cwd"].as_str().unwrap()).canonicalize().unwrap(), b.dir.canonicalize().unwrap());
    assert_eq!(new["servers"], json!(1), "the kernel's server is given, the harness adds the person's own");
    let prompt = std::fs::read_to_string(b.dir.join("prompt.txt")).unwrap();
    assert!(prompt.contains("You run as the person who started this swarm"), "{prompt}");
    assert!(!prompt.contains("you have no network"), "{prompt}");
    assert!(prompt.contains(&b.habitat(&agent).display().to_string()), "its own folder is named: {prompt}");
    let ready: Value = serde_json::from_str(&text(&b.events("ready")[0])).unwrap();
    assert_eq!(ready["home"], json!(std::env::var("HOME").unwrap()));
}

/// What the stand-in was told at `session/new` beyond the protocol, for an entry of Claude Code.
fn claude_meta(name: &str, spec: Spec) -> Value {
    let b = bench(name, Profile::Open, &BTreeMap::from([("fake".to_string(), spec)]));
    let agent = b.spawn("cia", "fake", "");
    b.run(1);
    let at = if b.dir.join("session-new.json").exists() { b.dir.join("session-new.json") } else { b.habitat(&agent).join("session-new.json") };
    let new: Value = serde_json::from_str(&std::fs::read_to_string(at).unwrap()).unwrap();
    new["meta"]["claudeCode"]["options"].clone()
}

#[test]
fn claude_codes_preset_sends_nothing_that_turns_the_persons_setup_off_when_open() {
    let entry = Spec { harness: Some(Harness::Claude), tools: vec!["Bash".to_string(), "Read".to_string()], ..fake("worker") };
    let opened = claude_meta("open-claude-meta", open(entry.clone()));
    assert_eq!(opened["settingSources"], json!(["user", "project", "local"]), "{opened}");
    assert!(opened.get("strictMcpConfig").is_none() && opened.get("tools").is_none(), "{opened}");
    // sealed, exactly as before
    let shut = claude_meta("sealed-claude-meta", sealed(entry));
    assert_eq!((shut["settingSources"].clone(), shut["strictMcpConfig"].clone(), shut["tools"].clone()), (json!([]), json!(true), json!(["Bash", "Read"])), "{shut}");
}

#[test]
fn an_open_antigravity_session_is_not_told_how_to_sign_in() {
    let entry = Spec { harness: Some(Harness::Agy), ..fake("worker") };
    let b = bench("open-agy", Profile::Open, &BTreeMap::from([("fake".to_string(), open(entry.clone()))]));
    b.spawn("aga", "fake", "");
    b.run(1);
    assert!(b.dir.join("session-new.json").exists(), "{:?}", b.notes());
    assert!(!b.dir.join("authenticated").exists(), "an open session was told to sign in with an API key");
    let b = bench("sealed-agy", Profile::Open, &BTreeMap::from([("fake".to_string(), sealed(entry))]));
    let agent = b.spawn("agb", "fake", "");
    b.run(1);
    assert_eq!(std::fs::read_to_string(b.habitat(&agent).join("authenticated")).unwrap(), "gemini-api-key");
}

#[test]
fn an_open_session_is_not_ended_for_tools_its_entry_does_not_list_and_a_sealed_one_is() {
    // the stand-in says it has WebSearch, which the entry does not list, then works until stopped
    let entry = Spec { harness: Some(Harness::Claude), tools: vec!["Bash".to_string(), "Read".to_string()], caps: Limits { ms: Some(1_500), ..Limits::default() }, ..fake("announces") };
    let b = bench("open-announces", Profile::Open, &BTreeMap::from([("fake".to_string(), open(entry.clone()))]));
    b.spawn("ann", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Capped, "it ran until its cap, not ended for its tools: {ended:?}");
    assert!(!ended[0].1.contains("does not allow"), "{ended:?}");

    let b = bench("sealed-announces", Profile::Open, &BTreeMap::from([("fake".to_string(), sealed(entry))]));
    b.spawn("ann", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed, "{ended:?}");
    assert!(ended[0].1.contains("tools its entry does not allow: WebSearch"), "{ended:?}");
}

#[test]
fn an_open_session_allows_every_permission_once() {
    let entry = open(Spec { tools: vec!["Bash".to_string()], ..fake("asks-tools") });
    let b = bench("open-asks", Profile::Open, &BTreeMap::from([("fake".to_string(), entry)]));
    b.spawn("tia", "fake", "");
    b.run(1);
    let said: Value = serde_json::from_str(&text(&b.events("answered")[0])).unwrap();
    assert_eq!(said, json!(["selected", "selected", "selected", "selected"]));
}

#[test]
fn on_a_node_with_open_and_sealed_bodies_every_open_session_starts_tainted() {
    let bodies = BTreeMap::from([("free".to_string(), open(scripted("environment"))), ("shut".to_string(), sealed(scripted("environment")))]);
    let b = bench("open-mixed", Profile::Open, &bodies);
    let (free, shut) = (b.spawn("free", "free", ""), b.spawn("shut", "shut", ""));
    b.run(2);
    assert!(environment(&b, &free).2, "an open session on a mixed node started clean");
    assert!(!environment(&b, &shut).2, "a sealed session that reaches nothing started tainted");

    // an entry with no habitat of its own counts by the node's: here sealed, so mixed again
    let bodies = BTreeMap::from([("free".to_string(), open(scripted("environment"))), ("node".to_string(), scripted("environment"))]);
    let b = bench("open-mixed-by-node", Profile::Sealed, &bodies);
    let free = b.spawn("free", "free", "");
    b.run(1);
    assert!(environment(&b, &free).2);
}

#[test]
fn a_ceiling_holds_back_an_open_harness_and_says_why() {
    let entry = open(Spec { harness: Some(Harness::Claude), ..fake("worker") });
    let b = bench_after("open-ceiling", Profile::Open, &BTreeMap::from([("fake".to_string(), entry)]), |_| None, |k| {
        k.session_as("ada").unwrap().set_ceiling(&kernel::meter::Ceiling { per_day: 20_000_000, day_starts: 0, reserve: 0 }).unwrap();
    });
    b.spawn("cap", "fake", "");
    b.advance(SETTLE);
    until("it is held back", || b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains("is open"))));
}

#[test]
fn an_open_entry_with_no_model_named_starts_on_the_harness_default() {
    // the stand-in offers models; an entry that names none asks for none, and is not failed
    let entry = open(Spec { harness: Some(Harness::Claude), ..fake("worker") });
    assert!(entry.model.is_none());
    let b = bench("open-no-model", Profile::Open, &BTreeMap::from([("fake".to_string(), entry)]));
    b.spawn("nom", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Ended, "{ended:?}");
    let opts = serde_json::from_str::<Value>(&std::fs::read_to_string(b.dir.join("session-new.json")).unwrap()).unwrap();
    assert!(opts["meta"]["claudeCode"]["options"].get("model").is_none(), "{opts}");
}
