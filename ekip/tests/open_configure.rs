//! On an open swarm the person changes a body's model or effort, its caps, the limits or the
//! budget by asking in main: the orchestrator emits a `do:configure` request, which is applied
//! at once (no approval: a hold binds sealed agents only), and `ekip undo` takes it back. A
//! request that names a habitat is still refused. Stub harnesses; a node started open.
#![cfg(target_os = "macos")]

mod common;

use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EKIP: &str = env!("CARGO_BIN_EXE_ekip");

struct Bench {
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
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_slice(&self.cmd(args).output().unwrap().stdout).unwrap_or(Value::Null)
    }
    fn ask(&self, op: &Value) -> String {
        self.ok(&["emit", "--in", "config", "--tag", "do:configure", "--body", &op.to_string(), "--as", "orchestrator"]).trim().to_string()
    }
}

fn until(what: &str, mut pred: impl FnMut() -> bool) {
    let start = Instant::now();
    while !pred() {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_open_swarm_applies_a_configure_request_at_once_and_undo_takes_it_back() {
    let base = common::folder("open-configure");
    let (dir, state) = (base.join("repo"), base.join("state"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\n").unwrap();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for prog in ["node", "claude", "codex"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join(prog), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(bin.join(prog), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let tools = base.join("tools");
    for pkg in ["@agentclientprotocol/claude-agent-acp", "@agentclientprotocol/codex-acp"] {
        let dist = tools.join("node_modules").join(pkg).join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.js"), "// stub\n").unwrap();
    }
    let env = vec![("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())), ("EKIP_TOOLS".to_string(), tools.display().to_string())];
    let b = Bench { dir, state, env };
    // no credential is kept: open bodies need none
    let made = b.ok(&["up", "--make", "--as", "ada", "--orchestrator", "codex"]);
    assert!(made.contains("live config"), "{made}");
    // the starter's words for an open swarm: the person's ask in main, applies at once, undone with `ekip undo`
    let seed = b.ok(&["digest", "orchestrator"]);
    assert!(seed.contains("just asked in") && !seed.contains("do:configure") && !seed.contains("/approve"), "{seed}");
    let guide = b.ok(&["query", "--in", "work", "--tag", "configure", "--as", "ada"]);
    assert!(guide.contains("applied at once, with no approval") && guide.contains("`ekip undo` takes it back") && guide.contains("do:configure"), "{guide}");
    // the kind is free: nothing waits for a person
    assert!(b.ok(&["holds"]).contains("kind configure free"), "{}", b.ok(&["holds"]));
    let was = b.json(&["body", "codex"]);
    assert_ne!(was["effort"], "high", "{was}");
    let _node = Running(b.cmd(&["serve"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());

    // a body's effort and caps, the limits and the budget: applied with no answer from anyone
    let first = b.ask(&json!({ "op": "set_body", "body": "codex", "effort": "high", "turns": 61 }));
    until("the body changed", || {
        let now = b.json(&["body", "codex"]);
        now["effort"] == "high" && now["caps"]["turns"] == 61
    });
    assert_eq!(b.json(&["body", "codex"])["habitat"], was["habitat"]);
    let second = b.ask(&json!({ "op": "batch", "changes": [{ "op": "set_budget", "tokens_per_day": 77_000_000u64 }, { "op": "set_limits", "max_running": 3 }] }));
    until("the budget changed", || b.json(&["budget"])["budget"] == 77_000_000u64);

    // a dollar ceiling set by the person, changed by a request, comes back with undo
    b.ok(&["ceiling", "20", "--as", "ada"]);
    let third = b.ask(&json!({ "op": "set_ceiling", "usd_per_day": 5.0 }));
    until("the ceiling changed", || b.json(&["ceiling"])["ceiling"]["per_day"] == "5");
    b.ok(&["undo", &third, "--as", "ada"]);
    until("the ceiling restored", || b.json(&["ceiling"])["ceiling"]["per_day"] == "20");

    // undo takes each back
    b.ok(&["undo", &second, "--as", "ada"]);
    until("the budget restored", || b.json(&["budget"])["budget"] != 77_000_000u64);
    b.ok(&["undo", &first, "--as", "ada"]);
    until("the body restored", || {
        let now = b.json(&["body", "codex"]);
        now["effort"] == was["effort"] && now["caps"]["turns"] == was["caps"]["turns"]
    });

    // a request that names a habitat is refused, as on a sealed swarm, before it is ever applied
    let refused = b.ask(&json!({ "op": "set_body", "body": "codex", "habitat": "sealed" }));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(b.json(&["body", "codex"])["habitat"], was["habitat"], "{refused}");

    // a long, many-line summary is the agent's word: the request is still applied, recorded as
    // done, and an undo takes it back
    let wordy = b.ask(&json!({ "op": "set_body", "body": "codex", "effort": "low", "turns": 62, "summary": format!("{}\nsecond line", "a".repeat(400)) }));
    until("the wordy request applied", || b.json(&["body", "codex"])["caps"]["turns"] == 62);
    b.ok(&["undo", &wordy, "--as", "ada"]);
    until("the wordy request undone", || b.json(&["body", "codex"])["caps"]["turns"] == was["caps"]["turns"]);

    // Two requests for one body, the second back to the value before the first. A person has one
    // undo of each. Undoing the older one first fails, says so, and is recorded; undoing the
    // newer one goes back to what it found, and the rest is set by hand.
    let turns = || b.json(&["body", "codex"])["caps"]["turns"].clone();
    let start = b.ask(&json!({ "op": "set_body", "body": "codex", "turns": 5 }));
    until("the starting cap", || turns() == 5);
    let older = b.ask(&json!({ "op": "set_body", "body": "codex", "turns": 40 }));
    until("the cap raised", || turns() == 40);
    let newer = b.ask(&json!({ "op": "set_body", "body": "codex", "turns": 5 }));
    until("the cap as before", || turns() == 5);
    let hold = |act: &str| b.ok(&["holds", "--json"]).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["act"] == act).unwrap_or(Value::Null);
    until("the newer request done", || hold(&newer)["state"] == "done");
    b.ok(&["undo", &older, "--as", "ada"]);
    until("the undo of the older one failed", || hold(&older)["state"] == "revert_failed");
    assert!(hold(&older)["error"].as_str().is_some_and(|e| e.contains("newest first") && e.contains("cannot be undone again")), "{}", hold(&older));
    assert_eq!(turns(), 5);
    let again = b.cmd(&["undo", &older, "--as", "ada"]).output().unwrap();
    assert!(!again.status.success() && String::from_utf8_lossy(&again.stderr).contains("already undone"), "{again:?}");
    b.ok(&["undo", &newer, "--as", "ada"]);
    until("the newer one undone", || hold(&newer)["state"] == "reverted");
    assert_eq!(turns(), 40);
    // the older one still stands: so does the one before it
    b.ok(&["undo", &start, "--as", "ada"]);
    until("the undo of the first failed", || hold(&start)["state"] == "revert_failed");
    assert_eq!(turns(), 40);
}
