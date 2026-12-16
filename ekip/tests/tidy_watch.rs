//! The starter's health check, `starter/tidy_watch.py`, fed a canned `inspect` by a stand-in
//! for the kernel's MCP endpoint inside the same Python process: no node, no network.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

/// Runs the script once against a stand-in that answers `inspect` with `inspect`, finds no
/// earlier post, and keeps what the script emits. Prints the bodies emitted, as JSON.
const STAND_IN: &str = r#"
import importlib.util, io, json, sys, urllib.request
spec = importlib.util.spec_from_file_location("tidy_watch", sys.argv[1])
watch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watch)
inspect, emitted = json.loads(sys.argv[2]), []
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
        return Answer({"events": [], "cursor": ""})
    if call["name"] == "emit":
        emitted.append(call["arguments"]["body"])
    return Answer({})
urllib.request.urlopen = urlopen
sys.stdin = io.StringIO(json.dumps({"mcp": {"url": "http://stand-in.invalid/mcp", "token": "t"}, "digest": {"seed": {"body": json.dumps({"main": "main"})}}}))
watch.main()
print(json.dumps(emitted))
"#;

/// What the script emitted, or `None` where there is no python3 to run it.
fn emitted(inspect: Value) -> Option<Vec<String>> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/starter/tidy_watch.py");
    let mut child = match Command::new("python3").args(["-I", "-", script, &inspect.to_string()]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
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
