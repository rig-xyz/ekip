//! `add_body` adds a body. Naming one that exists must not replace it, nor hand it another
//! body's extra read folders. A sealed node, stub harnesses; a person approves each request.
#![cfg(target_os = "macos")]

mod common;

use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EKIP: &str = env!("CARGO_BIN_EXE_ekip");

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
    env: Vec<(String, String)>,
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Bench {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(EKIP);
        c.current_dir(&self.dir).env("EKIP_STATE", &self.state).env("EKIP_PLAIN_TUI", "1").args(args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "ekip {args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    fn fed(&self, args: &[&str], input: &[u8]) {
        let mut child = self.cmd(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    }
    fn body(&self, name: &str) -> Value {
        let out = self.cmd(&["body", name]).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }
    /// The orchestrator asks for `op`; the person approves it; the answer is what the hold says
    /// once the request was applied or refused.
    fn approve(&self, op: Value) -> Value {
        let act = self.ok(&["emit", "--in", "config", "--tag", "do:configure", "--body", &op.to_string(), "--as", "orchestrator"]).trim().to_string();
        let hold = || self.ok(&["holds", "--json"]).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["act"] == act);
        until("a hold for the request", || hold().is_some_and(|h| h["state"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("waiting"))));
        self.ok(&["answer", hold().unwrap()["hold"].as_str().unwrap(), "yes", "--as", "ada"]);
        until("the request applied or refused", || hold().is_some_and(|h| !h["state"].as_str().is_some_and(|s| ["waiting", "approved", "going"].iter().any(|w| s.eq_ignore_ascii_case(w)))));
        hold().unwrap()
    }
}

fn until(what: &str, mut pred: impl FnMut() -> bool) {
    let start = Instant::now();
    while !pred() {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn add_body_does_not_replace_a_body_or_widen_what_it_reads() {
    let base = common::folder("add-existing");
    let (dir, state, vendor) = (base.join("repo"), base.join("state"), base.join("vendor"));
    for d in [&dir, &state, &vendor] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(dir.join("Cargo.toml"), "[package]\n").unwrap();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for prog in ["node", "claude", "codex", "fake-agent"] {
        executable(&bin.join(prog));
    }
    let tools = base.join("tools");
    for pkg in ["@agentclientprotocol/claude-agent-acp", "@agentclientprotocol/codex-acp"] {
        let dist = tools.join("node_modules").join(pkg).join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.js"), "// stub\n").unwrap();
    }
    let installed = tools.join("registry").join("fake-agent");
    std::fs::create_dir_all(&installed).unwrap();
    let receipt = json!({ "id": "fake-agent", "name": "Fake", "version": "1.0.0", "distribution": "binary", "executable": bin.join("fake-agent"), "root": installed });
    std::fs::write(installed.join("installed.json"), receipt.to_string()).unwrap();
    let env = vec![("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())), ("EKIP_TOOLS".to_string(), tools.display().to_string())];
    let b = Bench { base, dir, state, env };
    b.fed(&["secret", "set", "claude"], b"sk-ant-oat01-x");
    b.fed(&["secret", "set", "openai"], b"sk-openai-x");
    b.ok(&["up", "--sealed", "--make", "--as", "ada", "--orchestrator", "codex"]);
    let program = bin.join("fake-agent");
    // the first body by name, with a folder of its own to read, and a narrower one
    b.ok(&["body", "aaa", "--sealed", "--read", vendor.to_str().unwrap(), "--", program.to_str().unwrap()]);
    b.ok(&["body", "narrow", "--sealed", "--turns", "5", "--", program.to_str().unwrap()]);
    let _node = Running(b.cmd(&["serve", "--sealed"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());

    // the control: a new name is added
    let said = b.approve(json!({ "op": "add_body", "body": "fresh", "harness": "fake-agent" }));
    assert_eq!(b.body("fresh")["habitat"], "sealed", "{said}");

    // a name that is taken is refused, whatever the body behind it is, and the request says why
    let was: Vec<Value> = ["narrow", "aaa", "orchestrator"].map(|name| b.body(name)).into();
    for name in ["narrow", "aaa", "orchestrator"] {
        let said = b.approve(json!({ "op": "add_body", "body": name, "harness": "fake-agent" }));
        assert_eq!(said["state"], "failed", "{said}");
        assert!(said["error"].as_str().is_some_and(|e| e.contains("exists already")), "{said}");
    }
    // so is one the same request added, and nothing of that request is kept
    let add = |name: &str| json!({ "op": "add_body", "body": name, "harness": "fake-agent" });
    let said = b.approve(json!({ "op": "batch", "changes": [add("twin"), add("twin")] }));
    assert_eq!(said["state"], "failed", "{said}");
    assert_eq!(b.body("twin"), Value::Null);
    let now: Vec<Value> = ["narrow", "aaa", "orchestrator"].map(|name| b.body(name)).into();
    assert_eq!(now, was, "add_body changed a body that was there");
    // the body is still there to change by name, and keeps what it reads and its cap
    let said = b.approve(json!({ "op": "set_body", "body": "narrow", "tokens": 9000 }));
    assert_eq!(said["state"], "done", "{said}");
    let narrow = b.body("narrow");
    assert_eq!((&narrow["caps"]["turns"], &narrow["caps"]["tokens"], narrow.get("read")), (&json!(5), &json!(9000), was[0].get("read")));
    let _ = std::fs::remove_dir_all(&b.base);
}
