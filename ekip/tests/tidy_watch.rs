//! The starter's health check, `starter/tidy_watch.py`, fed a canned `inspect` by a stand-in
//! for the kernel's MCP endpoint inside the same Python process: no node, no network.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

/// Runs the script once against a stand-in that answers `inspect` with `inspect`, returns
/// `prior` bodies on `query`, and keeps what the script emits. Prints the bodies emitted, as JSON.
const STAND_IN: &str = r#"
import importlib.util, io, json, sys, urllib.request
spec = importlib.util.spec_from_file_location("tidy_watch", sys.argv[1])
watch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watch)
inspect, prior, emitted = json.loads(sys.argv[2]), json.loads(sys.argv[3]), []
class Answer:
    def __init__(self, value):
        self.value = value
    def __enter__(self):
        return io.BytesIO(json.dumps({"result": {"content": [{"type": "text", "text": json.dumps(self.value)}]}}).encode())
    def __exit__(self, *_):
        return False
def urlopen(request):
    call = json.loads(request.data)["params"]
    if call["name"] == "inspect":
        return Answer(inspect)
    if call["name"] == "query":
        return Answer({"events": [{"event": {"body": b}} for b in prior], "cursor": ""})
    if call["name"] == "emit":
        emitted.append(call["arguments"]["body"])
    return Answer({})
urllib.request.urlopen = urlopen
sys.stdin = io.StringIO(json.dumps({"mcp": {"url": "http://stand-in.invalid/mcp", "token": "t"}, "digest": {"seed": {"body": json.dumps({"main": "main"})}}}))
watch.main()
print(json.dumps(emitted))
"#;

/// What the script emitted given optional prior posts, or `None` where there is no python3 to run it.
fn emitted_with_prior(inspect: Value, prior: &[String]) -> Option<Vec<String>> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/starter/tidy_watch.py");
    let prior_json = serde_json::to_string(prior).unwrap();
    let mut child = match Command::new("python3").args(["-I", "-", script, &inspect.to_string(), &prior_json]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(_) => {
            eprintln!("no python3 here: the health check is not tried");
            return None;
        }
    };
    child.stdin.take().unwrap().write_all(STAND_IN.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

fn emitted(inspect: Value) -> Option<Vec<String>> {
    emitted_with_prior(inspect, &[])
}

fn harnesses(rows: Value) -> Value {
    json!({ "harnesses": rows, "agents": [] })
}

#[test]
fn a_harness_whose_sign_in_is_unknown_is_not_said_to_be_signed_out() {
    let unknown = harnesses(json!([
        { "id": "claude", "kind": "builtin", "installed": true, "logged_in": null, "login": "unknown" },
        { "id": "codex", "kind": "builtin", "installed": true, "auth_mode": "none", "logged_in": null, "login": "unknown" },
    ]));
    let Some(said) = emitted(unknown) else { return };
    assert!(said.is_empty(), "nothing is wrong, and nothing was posted before: {said:?}");
}

#[test]
fn a_harness_seen_signed_out_is_said_so_with_what_to_run() {
    let rows = harnesses(json!([
        { "id": "claude", "kind": "builtin", "installed": true, "logged_in": false, "login": "signed_out", "fix": "a sealed session found claude signed out: keep a fresh credential with `ekip login claude`" },
        { "id": "codex", "kind": "builtin", "installed": false, "auth_mode": "none", "logged_in": false, "login": "missing", "fix": "the sealed body \"codex\" needs the secret \"openai\", and none is kept: `ekip login codex --api-key`" },
        { "id": "agy", "kind": "builtin", "installed": true, "logged_in": null, "login": "unknown" },
    ]));
    let Some(said) = emitted(rows) else { return };
    assert_eq!(said.len(), 1, "{said:?}");
    let post = &said[0];
    assert!(post.contains("harness claude is signed out") && post.contains("`ekip login claude`"), "{post}");
    assert!(post.contains("harness codex lacks a credential a sealed body needs") && post.contains("`ekip login codex --api-key`"), "{post}");
    assert!(!post.contains("agy"), "{post}");
}

#[test]
fn incrementing_failure_counts_do_not_spam_duplicate_alerts_and_recovery_clears() {
    let fail_11 = json!({
        "harnesses": [],
        "agents": [
            { "id": "69ac6b0d", "label": "orchestrator", "armed": true, "unarmed": false, "recent_failures": 11, "stuck_gates": [] }
        ]
    });
    let Some(first) = emitted(fail_11) else { return };
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("agent orchestrator failed its last 11 sessions"), "{}", first[0]);

    // Same failing agent increments to 12 failures: signature is unchanged, so no spam post.
    let fail_12 = json!({
        "harnesses": [],
        "agents": [
            { "id": "69ac6b0d", "label": "orchestrator", "armed": true, "unarmed": false, "recent_failures": 12, "stuck_gates": [] }
        ]
    });
    let second = emitted_with_prior(fail_12, &first).unwrap();
    assert!(second.is_empty(), "incrementing recent_failures must not re-emit: {second:?}");

    // Once the agent recovers, an all-clear post is emitted once.
    let recovered = json!({
        "harnesses": [],
        "agents": [
            { "id": "69ac6b0d", "label": "orchestrator", "armed": true, "unarmed": false, "recent_failures": 0, "stuck_gates": [] }
        ]
    });
    let clear = emitted_with_prior(recovered, &first).unwrap();
    assert_eq!(clear.len(), 1, "{clear:?}");
    assert!(clear[0].contains("all clear again"), "{}", clear[0]);
}

#[test]
fn finished_unarmed_agents_do_not_trigger_stale_stuck_gate_or_failure_alerts() {
    let state = json!({
        "harnesses": [],
        "agents": [
            { "id": "ae576083", "label": null, "armed": false, "unarmed": true, "recent_failures": 0, "stuck_gates": [{"gate": "g1", "refused": 4}] },
            { "id": "64bb9b6a", "label": "sweep-holds", "armed": false, "unarmed": true, "recent_failures": 3, "stuck_gates": [{"gate": "g1", "refused": 4}] },
            { "id": "11f6a251", "label": "active-worker", "armed": true, "unarmed": false, "recent_failures": 0, "stuck_gates": [{"gate": "g1", "refused": 4}] }
        ]
    });
    let Some(said) = emitted(state) else { return };
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("agent active-worker has a stuck gate"), "{}", said[0]);
    assert!(!said[0].contains("ae576083"), "unarmed stuck gate must be ignored: {}", said[0]);
    assert!(!said[0].contains("sweep-holds"), "unarmed agent must be ignored: {}", said[0]);
}
