//! Step 2b without a model: everything the kernel does with a harness over the Agent Client
//! Protocol, against a stand-in that speaks the protocol with a fixed script (`fake-acp`).
//! The stand-in is a separate process in a sealed habitat, and calls the kernel's tools over
//! MCP with the token it was given at `session/new`, as a harness does.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::agent::How;
use kernel::body::{Harness, Limits, Profile, Spec};
use kernel::lens::mention;
use kernel::node::Note;
use kernel::Body;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn fake(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string()], ..Spec::default() }
}

fn one(name: &str, spec: Spec) -> Bench {
    bench(name, Profile::Sealed, &BTreeMap::from([("fake".to_string(), spec)]))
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

#[test]
fn a_harness_is_opened_with_the_digest_and_the_kernels_server_and_leaves_usage_and_a_trace() {
    let b = one("acp-worker", Spec { model: Some("small".to_string()), ..fake("worker") });
    let agent = b.spawn("wren", "fake", "acknowledge whoever mentions you");
    b.run(1);
    let habitat = b.habitat(&agent);

    // what it was told at session/new: one server, the kernel's, and its habitat to work in
    let new: Value = serde_json::from_str(&std::fs::read_to_string(habitat.join("session-new.json")).unwrap()).unwrap();
    assert_eq!((new["servers"].clone(), new["name"].clone(), new["meta"].clone()), (json!(1), json!("ekip"), Value::Null));
    assert_eq!(std::path::PathBuf::from(new["cwd"].as_str().unwrap()), habitat.canonicalize().unwrap());
    // the prompt is the kernel's words and then the digest, as text
    let prompt = std::fs::read_to_string(habitat.join("prompt.txt")).unwrap();
    assert!(prompt.starts_with("You are an agent in a swarm") && prompt.contains(&format!("\nYou are agent {}.", agent.key)) && prompt.contains("## Your seed\n"), "{prompt}");
    assert!(habitat.join("closed").exists(), "the session was closed, not only abandoned");

    // it reached the kernel with the token of this wake: its emit is on the board, as the agent's
    let ready = b.events("ready");
    assert_eq!(ready.len(), 1);
    let said: Value = serde_json::from_str(&text(&ready[0])).unwrap();
    assert_eq!(ready[0].event.by, agent.key);
    assert_eq!(said["model"], "small", "the model its entry names was chosen");
    assert_eq!(said["seed"], "acknowledge whoever mentions you", "the seed reached it through the prompt");
    assert_eq!(said["tools"], json!(["emit", "query", "fetch", "subscribe", "spawn", "grant", "undo", "create_space", "set_lens", "inspect"]));
    assert_eq!(std::path::PathBuf::from(said["home"].as_str().unwrap()), habitat.canonicalize().unwrap());

    // the close record: how it ended, what it used, and where its trace is
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Ended));
    let usage = &session.usage;
    assert_eq!((usage["turns"], usage["tool_calls"], usage["reported_tokens"], usage["reported_input"], usage["reported_output"], usage["context_end"], usage["context_sum"], usage["reported_cost"]), (2, 1, 1700, 1500, 200, 1500, 1500, 2000));
    assert!(usage["ms"] < 60_000);
    let trace = b.trace(&session);
    // two parts: what the harness reported, and what the kernel saw itself
    let (reported, observed) = (&trace["reported"], &trace["observed"]);
    let kinds: Vec<&str> = reported["updates"].as_array().unwrap().iter().map(|u| u["sessionUpdate"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["agent_message_chunk", "tool_call", "tool_call_update", "agent_message_chunk"]);
    assert_eq!(reported["updates"][0]["content"]["text"], "I am awake. I will do my part.");
    assert_eq!((reported["stop"].clone(), reported["model"].clone()), (json!("end_turn"), json!("small")));
    assert_eq!((observed["how"].clone(), observed["body"].clone(), observed["egress"].clone(), observed["permissions"].clone()), (json!("ended"), json!("fake"), json!([]), json!([])));
    assert!(observed["ms"].is_u64() && trace.as_object().unwrap().len() == 2);
    // the trace is an item the close record names, and no token is in it
    assert!(!trace.to_string().contains("Bearer"));

    // a person mentions it: it wakes, starts from its journal, acknowledges, and arms again
    let asked = b.ada().emit(&b.board, kernel::Content::Text("are you there?".into()), &[], &[mention(&agent.key)], None, None).unwrap();
    b.run(2);
    let acks = b.events("ack");
    assert_eq!(acks.len(), 1);
    assert_eq!((acks[0].event.refs.clone(), text(&acks[0])), (vec![asked.id], "acknowledged, with a journal of 1".to_string()));
    assert!(b.notes().iter().all(|n| !matches!(n, Note::Unarmed { .. })), "it subscribed before each end");
}

#[test]
fn a_harness_that_prints_what_is_not_the_protocol_is_still_driven() {
    let b = one("acp-noisy", fake("noisy"));
    b.spawn("nell", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!((session.how, b.tagged("ready")), (Some(How::Ended), 1));
    // an update of a kind this build has never heard of is kept as it came
    assert!(b.trace(&session)["reported"]["updates"].as_array().unwrap().iter().any(|u| u["sessionUpdate"] == "a_kind_from_next_year" && u["what"] == "ever"));
}

#[test]
fn a_permission_is_allowed_once_never_always_and_each_request_is_recorded() {
    let b = one("acp-asks", fake("asks"));
    b.spawn("ash", "fake", "");
    b.run(1);
    let said: Value = serde_json::from_str(&text(&b.events("answered")[0])).unwrap();
    assert_eq!(said["first"], json!({ "outcome": "selected", "optionId": "option-allow_once" }));
    assert_eq!(said["second"], json!({ "outcome": "cancelled" }), "with nothing but always on offer, nothing is chosen");
    assert_eq!(said["file"], -32601, "the client offers no files of its own");
    let trace = b.trace(&b.sessions().pop().unwrap())["observed"].clone();
    let asked: Vec<(String, String)> = trace["permissions"].as_array().unwrap().iter().map(|p| (p["toolCall"]["title"].as_str().unwrap().to_string(), p["answered"].as_str().unwrap().to_string())).collect();
    assert_eq!(asked, [("rm -rf build".to_string(), "allow_once".to_string()), ("curl example.com".to_string(), "cancelled".to_string())]);
    assert_eq!(trace["permissions"][0]["offered"], json!(["allow_always", "allow_once", "reject_once"]));
}

#[test]
fn a_harness_that_does_not_answer_is_not_waited_for() {
    // at initialize
    let b = one("acp-mute", Spec { caps: Limits { start_ms: Some(300), ..Limits::default() }, ..fake("mute") });
    b.spawn("moe", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed);
    assert!(ended[0].1.contains("initialize") && ended[0].1.contains("did not answer in time"), "{ended:?}");

    // at the prompt: it is asked to stop, does, and the session closes as capped with what it used
    let b = one("acp-hang", Spec { caps: Limits { ms: Some(300), ..Limits::default() }, ..fake("hang") });
    let agent = b.spawn("hal", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Capped));
    assert!(session.usage["ms"] >= 300);
    assert!(b.habitat(&agent).join("cancelled").exists(), "it was sent session/cancel and had time to end its turn");
    assert_eq!(b.trace(&session)["reported"]["stop"], "cancelled");

    // the same at the node's own cap, for an entry that has none
    let b = bench_tuned("acp-hang-node", Profile::Sealed, &BTreeMap::from([("fake".to_string(), fake("hang"))]), |_| None, |_| (), |options| options.wake.session_cap_ms = 300);
    let agent = b.spawn("hob", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Capped));
    assert!(b.habitat(&agent).join("cancelled").exists(), "the node asked it to end before it killed it");
    assert_eq!(b.trace(&session)["reported"]["stop"], "cancelled");

    // and one that ignores that too is killed
    let b = one("acp-deaf", Spec { caps: Limits { ms: Some(200), ..Limits::default() }, ..fake("deaf") });
    b.spawn("dee", "fake", "");
    let started = std::time::Instant::now();
    b.run(1);
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Capped));
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn a_harness_that_is_not_signed_in_or_falls_over_fails_and_says_why() {
    let b = one("acp-unsigned", fake("unsigned"));
    b.spawn("una", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed);
    assert!(ended[0].1.contains("not signed in") && ended[0].1.contains("run the harness's login first"), "{ended:?}");

    let b = one("acp-dies", fake("dies"));
    b.spawn("dag", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed);
    assert!(ended[0].1.contains("the harness ended") && ended[0].1.contains("the harness fell over"), "{ended:?}");

    let b = one("acp-no-http", fake("no-http"));
    b.spawn("nat", "fake", "");
    b.run(1);
    assert!(closed(&b)[0].1.contains("does not take an MCP server over HTTP"));
}

#[test]
fn a_session_is_warned_on_a_tool_result_when_most_of_its_cap_is_spent_and_ended_at_the_cap() {
    let b = one("acp-spender", Spec { caps: Limits { turns: Some(20), ..Limits::default() }, ..fake("spender") });
    let agent = b.spawn("sam", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Capped));
    assert!((20..=22).contains(&session.usage["turns"]), "{:?}", session.usage);
    // warned once, at nine tenths, on the result of a call it made
    let warned = b.events("warned");
    assert_eq!(warned.len(), 1);
    let said: Value = serde_json::from_str(&text(&warned[0])).unwrap();
    assert_eq!(said["step"], 18);
    assert!(said["notice"].as_str().unwrap().contains("write your journal"));
    assert!(b.habitat(&agent).join("cancelled").exists());
}

#[test]
fn what_a_harness_is_told_beyond_the_protocol_depends_on_the_harness() {
    let tools = vec!["Bash".to_string(), "Read".to_string(), "Edit".to_string(), "Write".to_string()];
    let b = one("acp-meta", Spec { harness: Some(Harness::Claude), model: Some("small".to_string()), tools, caps: Limits { turns: Some(30), ..Limits::default() }, ..fake("worker") });
    let agent = b.spawn("cal", "fake", "");
    b.run(1);
    let new: Value = serde_json::from_str(&std::fs::read_to_string(b.habitat(&agent).join("session-new.json")).unwrap()).unwrap();
    let options = &new["meta"]["claudeCode"]["options"];
    assert_eq!((options["model"].clone(), options["maxTurns"].clone(), options["settingSources"].clone(), options["strictMcpConfig"].clone()), (json!("small"), json!(30), json!([]), json!(true)));
    assert_eq!(options["tools"], json!(["Bash", "Read", "Edit", "Write"]), "a shell and files, and nothing that reaches out at the model's host");
    // and it is asked to say which tools it has, as each turn starts
    assert_eq!(new["meta"]["claudeCode"]["emitRawSDKMessages"], json!([{ "type": "system", "subtype": "init" }]));
}

#[test]
fn what_a_harness_says_last_goes_to_whoever_spawned_it_when_it_wrote_nothing() {
    let b = one("acp-quiet", fake("quiet"));
    let agent = b.spawn("wren", "fake", "work");
    b.run(1);
    let ada = b.ada().id();
    until("its last words", || !b.ada().query(&kernel::Filter { by: vec![agent.key.clone()], tags: vec![mention(&ada)], ..Default::default() }, &Default::default(), 10).unwrap().0.is_empty());
    let words = b.ada().query(&kernel::Filter { by: vec![agent.key.clone()], tags: vec![mention(&ada)], ..Default::default() }, &Default::default(), 10).unwrap().0;
    assert_eq!((words.len(), words[0].event.space.as_str()), (1, b.board.as_str()));
    assert!(text(&words[0]).ends_with("Which branch do you want?"), "{}", text(&words[0]));
}

/// A person's word to an agent, then the session that was to read it fails before its model
/// read anything. The person says "try again". On its own that wake shows only what is new
/// since the failed one, and the first word is lost.
#[test]
fn a_persons_word_to_a_session_whose_harness_was_signed_out_reaches_the_next_session() {
    let b = one("acp-unsigned-second", fake("unsigned-second"));
    let agent = b.spawn("uma", "fake", "do what the person asks");
    b.run(1);
    b.ada().emit(&b.board, kernel::Content::Text("rename the crate and run the tests".into()), &[], &[mention(&agent.key)], None, None).unwrap();
    b.run(2);
    let failed = b.sessions().pop().unwrap();
    assert_eq!(failed.how, Some(How::Failed), "{:?}", closed(&b));
    assert_eq!((failed.usage.get("turns"), failed.usage.get("tool_calls")), (Some(&0), Some(&0)), "{:?}", failed.usage);
    b.ada().emit(&b.board, kernel::Content::Text("try again".into()), &[], &[mention(&agent.key)], None, None).unwrap();
    b.run(3);
    let prompt = std::fs::read_to_string(b.habitat(&agent).join("prompt.txt")).unwrap();
    let (first, again) = (prompt.find("rename the crate and run the tests"), prompt.find("try again"));
    assert!(first.is_some() && first < again, "the person's first word is not in the next prompt: {prompt}");
    assert!(prompt.contains("before you repeat anything"), "{prompt}");
    // and only the prompt says so: the stored digest is what it always was, a digest
    let after = b.sessions().pop().unwrap();
    assert_eq!(after.how, Some(How::Ended));
}

/// The same, but the session that failed had run a tool: it may have acted, so what it was
/// shown is not shown again, and nothing it did is replayed on the next wake's say-so.
#[test]
fn a_session_that_ran_a_tool_before_it_failed_is_taken_as_having_read_its_digest() {
    let b = one("acp-acts-then-fails", fake("acts-then-fails-second"));
    let agent = b.spawn("ari", "fake", "do what the person asks");
    b.run(1);
    b.ada().emit(&b.board, kernel::Content::Text("publish the report".into()), &[], &[mention(&agent.key)], None, None).unwrap();
    b.run(2);
    let failed = b.sessions().pop().unwrap();
    assert_eq!(failed.how, Some(How::Failed), "{:?}", closed(&b));
    assert_eq!(failed.usage.get("tool_calls"), Some(&1), "{:?}", failed.usage);
    assert!(b.habitat(&agent).join("acted").exists());
    b.ada().emit(&b.board, kernel::Content::Text("try again".into()), &[], &[mention(&agent.key)], None, None).unwrap();
    b.run(3);
    let prompt = std::fs::read_to_string(b.habitat(&agent).join("prompt.txt")).unwrap();
    assert!(prompt.contains("try again") && !prompt.contains("publish the report"), "{prompt}");
    assert!(!prompt.contains("before you repeat anything"), "{prompt}");
}

/// What `inspect` says of one built-in harness's sign-in.
fn harness_row(b: &Bench, id: &'static str) -> Value {
    // after a tick: the node reads `bodies.json` again as it goes
    let all = b.serving.ask(|node| node.tick().map(|_| node.inspect(Some("harnesses"))).unwrap());
    all["harnesses"].as_array().unwrap().iter().find(|h| h["id"] == id).cloned().unwrap_or_else(|| panic!("no {id} in {all}"))
}

/// A harness keeps its own sign-in: no credential kept by ekip does not make it signed out.
/// It is unknown until a session finds it signed out; then it is, with what to run, until a
/// session of the same kind gets through.
#[test]
fn a_harness_with_no_credential_kept_is_unknown_until_a_session_finds_it_signed_out() {
    let b = one("acp-sign-in", Spec { harness: Some(Harness::Claude), ..fake("unsigned") });
    let before = harness_row(&b, "claude");
    assert_eq!((before["logged_in"].clone(), before["login"].clone()), (Value::Null, json!("unknown")), "{before}");
    assert!(before.get("fix").is_none(), "{before}");

    b.spawn("una", "fake", "");
    b.run(1);
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Failed));
    let after = harness_row(&b, "claude");
    assert_eq!((after["logged_in"].clone(), after["login"].clone()), (json!(false), json!("signed_out")), "{after}");
    assert!(after["fix"].as_str().unwrap().contains("`ekip login claude`"), "{after}");
    // and only claude: the others are not touched by it
    assert_eq!(harness_row(&b, "codex")["login"], "unknown");

    // the harness is signed in again: a session of the same kind that runs takes it back
    kernel::body::set_bodies(&b.cli.store, &BTreeMap::from([("fake".to_string(), Spec { harness: Some(Harness::Claude), ..fake("worker") })])).unwrap();
    b.spawn("wes", "fake", "");
    b.run(2);
    let again = harness_row(&b, "claude");
    assert_eq!((again["logged_in"].clone(), again["login"].clone()), (Value::Null, json!("unknown")), "{again} {:?}", closed(&b));
}

/// A sealed body whose entry names a secret that is not kept cannot sign in, whatever the
/// harness's own program says: that is said, with the command that keeps one.
#[test]
fn a_sealed_body_that_needs_a_secret_not_kept_says_which_and_what_to_run() {
    let codex = Spec { harness: Some(Harness::Codex), secret_env: BTreeMap::from([("OPENAI_API_KEY".to_string(), "openai".to_string())]), ..fake("worker") };
    let b = one("acp-sign-in-missing", codex);
    let row = harness_row(&b, "codex");
    assert_eq!((row["logged_in"].clone(), row["login"].clone()), (json!(false), json!("missing")), "{row}");
    let fix = row["fix"].as_str().unwrap();
    assert!(fix.contains("\"fake\"") && fix.contains("\"openai\"") && fix.contains("`ekip login codex --api-key`"), "{row}");
    assert_eq!(harness_row(&b, "claude")["logged_in"], Value::Null);
}

/// An open session signs in as the harness's own program: when it is found signed out, what to
/// do is to sign that program in, not to keep a credential with ekip.
#[test]
fn an_open_session_found_signed_out_says_to_sign_the_harness_in_itself() {
    let b = bench("acp-sign-in-open", Profile::Open, &BTreeMap::from([("fake".to_string(), Spec { harness: Some(Harness::Claude), ..fake("unsigned") })]));
    b.spawn("ona", "fake", "");
    b.run(1);
    let row = harness_row(&b, "claude");
    assert_eq!((row["logged_in"].clone(), row["login"].clone()), (json!(false), json!("signed_out")), "{row} {:?}", closed(&b));
    let fix = row["fix"].as_str().unwrap();
    assert!(fix.contains("open session") && fix.contains("the claude program itself") && !fix.contains("ekip login"), "{row}");
}

#[test]
fn shutdown_keeps_cancel_usage_for_each_interrupted_session() {
    let b = one("cancel-usage", fake("cancel-usage"));
    let agents = ["one", "two"].map(|name| b.spawn(name, "fake", ""));
    b.advance(SETTLE);
    until("both prompts in flight", || agents.iter().all(|a| b.habitat(a).join("ready-to-cancel").exists()));
    b.serving.stop();
    let sessions = b.cli.sessions().unwrap();
    assert_eq!(sessions.len(), 2);
    let mut usage = kernel::usage::DailyUsage::default();
    for session in sessions {
        assert_eq!(session.how, Some(How::Lost));
        assert_eq!(session.usage.get("reported_tokens"), Some(&1000));
        usage.add(&session.usage);
    }
    assert_eq!(usage.charged(kernel::usage::Basis::Uncached), 200);
}
