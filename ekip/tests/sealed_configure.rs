//! Slice 3, round 2, through the binary: what a configure request writes never runs open on a
//! later start of the node, and a body that runs open stays open, and usable, through a
//! harness switch. A sealed node, stub harnesses, a stub ACP Registry install; a person
//! approves each request.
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
fn what_configure_writes_never_runs_open_later_and_an_open_body_stays_open() {
    let base = common::folder("s3-configure");
    let (dir, state) = (base.join("repo"), base.join("state"));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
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
    // an ACP Registry harness, as `ekip harness install` leaves it: nothing marks it for a sandbox
    let installed = tools.join("registry").join("fake-agent");
    std::fs::create_dir_all(&installed).unwrap();
    let receipt = json!({ "id": "fake-agent", "name": "Fake", "version": "1.0.0", "distribution": "binary", "executable": bin.join("fake-agent"), "root": installed });
    std::fs::write(installed.join("installed.json"), receipt.to_string()).unwrap();
    let env = vec![("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())), ("EKIP_TOOLS".to_string(), tools.display().to_string())];
    let b = Bench { base, dir, state, env };
    b.fed(&["secret", "set", "claude"], b"sk-ant-oat01-x");
    b.fed(&["secret", "set", "openai"], b"sk-openai-x");
    b.ok(&["up", "--sealed", "--make", "--as", "ada", "--orchestrator", "codex"]);
    b.ok(&["body", "wide", "--open", "--", bin.join("fake-agent").to_str().unwrap()]);
    let _node = Running(b.cmd(&["serve", "--sealed"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());

    // a new body on a registry harness: written sealed in so many words
    let said = b.approve(json!({ "op": "add_body", "body": "reg", "harness": "fake-agent" }));
    assert_eq!(b.body("reg")["habitat"], "sealed", "{said}");
    // a sealed body switched to a registry harness: still sealed, in so many words
    let said = b.approve(json!({ "op": "set_body", "body": "codex", "harness": "fake-agent" }));
    assert_eq!(b.body("codex")["habitat"], "sealed", "{said}");
    // an open body switched to a harness that is metered when sealed: open, without the credential
    let said = b.approve(json!({ "op": "set_body", "body": "wide", "harness": "claude" }));
    let wide = b.body("wide");
    assert_eq!(wide["habitat"], "open", "{said} {wide}");
    assert!(wide.get("metered").is_none_or(Value::is_null) && wide.get("secret_env").is_none_or(|v| v.as_object().is_none_or(|o| o.is_empty())), "{wide}");
    let _ = &b.base;
}
