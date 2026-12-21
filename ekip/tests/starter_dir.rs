//! Integration tests for declarative starter folders (`ekip up --starter <dir>`, 0.2.1):
//! - Fresh start creates declared spaces (including gated), emits items, registers folder watches,
//!   applies lower-or-equal budget & node limits with explicit numbers printed, and spawns standing
//!   model & script agents with `{space_id:...}` and `{item_id:...}` placeholders expanded.
//! - Resume is additive & idempotent: never overwrites hand-edited budget or limits, reports
//!   changed scripts/seeds (including orchestrator seed) loudly, reports person-removed agents
//!   distinctly from kept ones, and matches standing agents strictly by key name (never by label).
//! - Refuses zero or raised budget/limits, path traversal, symlinks outside the starter folder,
//!   project escapes, unknown fields, missing bodies, and incompatible resume flags cleanly.
//! - Preserves single-file `--starter <file.md>` backwards compatibility.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
    tools: PathBuf,
    path_env: String,
}

impl Bench {
    fn new(name: &str) -> Self {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("starter-dir-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("repo");
        let state = base.join("state");
        let tools = base.join("tools");
        let bin = base.join("bin");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        // Claude Code's adapter as a file where `up` looks for it: enough for a harness to be ready on a
        // machine that has none installed. Nothing here is ever run.
        let adapter = tools.join("node_modules").join("@agentclientprotocol").join("claude-agent-acp").join("dist");
        std::fs::create_dir_all(&adapter).unwrap();
        std::fs::write(adapter.join("index.js"), "").unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();

        for h in ["claude", "codex", "node"] {
            let p = bin.join(h);
            std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let path_env = format!("{}:{sys_path}", bin.display());
        Self { base, dir, state, tools, path_env }
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_ekip"))
            .args(args)
            .current_dir(&self.dir)
            .env("EKIP_STATE", &self.state)
            .env("EKIP_TOOLS", &self.tools)
            .env("PATH", &self.path_env)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out) = self.run(args);
        assert_eq!(code, 0, "ekip {args:?} failed:\n{out}");
        out
    }
}

fn write_file(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

#[test]
fn starter_folder_fresh_start_idempotent_resume_and_safe_updates() {
    let b = Bench::new("fresh-resume");
    let pack = b.base.join("pack");
    write_file(&pack.join("orchestrator.md"), "Lead for {project}. Claims={space_id:claims} Motif={item_id:motifs/breaker.md}\n");
    write_file(&pack.join("steward.py"), "import sys; print('v1')\n");
    write_file(&pack.join("motifs/breaker.md"), "# Breaker motif v1\n");
    write_file(&pack.join("personas/auditor.md"), "Audit {space_id:claims} with {item_id:motifs/breaker.md}\n");
    let manifest = json!({
        "name": "quality-test-pack",
        "description": "Declarative quality pack",
        "budget": "30M/day",
        "limits": { "max_agents": 24, "max_running": 4 },
        "tidy": false,
        "orchestrator": {
            "seed": "orchestrator.md",
            "spaces": ["claims", "verified"]
        },
        "spaces": [
            { "name": "claims", "rule": "open" },
            { "name": "verified", "rule": "gated", "check": "verify-claim" }
        ],
        "items": [
            { "space": "work", "file": "steward.py", "tags": ["script", "steward"] },
            { "space": "work", "file": "motifs/breaker.md", "tags": ["reference", "motif"] }
        ],
        "watches": [
            { "folder": "src", "space": "work" }
        ],
        "agents": [
            {
                "name": "steward",
                "label": "steward",
                "script": { "item_file": "steward.py", "interpreter": "python" },
                "seed_json": { "claims": "{space_id:claims}", "script": "{item_id:steward.py}" },
                "read": ["main", "work", "claims"],
                "write": ["work"]
            },
            {
                "name": "auditor",
                "label": "auditor",
                "body": "orchestrator",
                "seed": "personas/auditor.md",
                "read": ["main", "work", "claims"],
                "write": ["claims"]
            }
        ]
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    // 1. Fresh start prints exact budget and limits numbers, expands placeholders, warns on missing gate check.
    let out1 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out1.contains("starter pack: quality-test-pack — Declarative quality pack"), "{out1}");
    assert!(out1.contains("spaces: 2 created, 0 kept"), "{out1}");
    assert!(out1.contains("items: 2 emitted, 0 kept"), "{out1}");
    assert!(out1.contains("watches: 1 added, 0 kept"), "{out1}");
    assert!(out1.contains("agents: 2 spawned, 0 kept"), "{out1}");
    assert!(out1.contains("budget: 30000000 tokens/day (from starter)"), "report must show exact budget:\n{out1}");
    assert!(out1.contains("limits: max_agents=24, max_running=4 (from starter)"), "report must show exact limits:\n{out1}");
    assert!(out1.contains("not declared on this node yet"), "{out1}");

    let budget: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!(budget["budget"], 30_000_000);
    let pulse1: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    let root_id = pulse1["swarm"]["root"].as_str().unwrap();
    let limits_raw: Value = serde_json::from_str(&std::fs::read_to_string(b.state.join(root_id).join("limits.json")).unwrap()).unwrap();
    assert_eq!(limits_raw["max_agents"], 24);
    assert_eq!(limits_raw["max_running"], 4);

    let orch_digest = b.ok(&["digest", "orchestrator"]);
    assert!(!orch_digest.contains("{space_id:claims}") && !orch_digest.contains("{item_id:motifs/breaker.md}"), "{orch_digest}");
    let events_after_first = pulse1["swarm"]["events"].as_u64().unwrap();
    assert_eq!(pulse1["swarm"]["agents"].as_u64().unwrap(), 3);

    // 2. Exact same command on existing swarm -> zero new events, zero stale warnings.
    let out2 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out2.contains("spaces: 0 created, 2 kept"), "{out2}");
    assert!(out2.contains("items: 0 emitted, 2 kept"), "{out2}");
    assert!(out2.contains("watches: 0 added, 1 kept"), "{out2}");
    assert!(out2.contains("agents: 0 spawned, 2 kept"), "{out2}");
    assert!(!out2.contains("changed in the starter folder"), "unchanged resume must not flag stale:\n{out2}");
    let pulse2: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    assert_eq!(pulse2["swarm"]["events"].as_u64().unwrap(), events_after_first);

    // 3. Hand-edited budget (lowered to 10M) is NEVER overwritten by re-running `ekip up --starter <dir>`.
    b.ok(&["budget", "10M/day", "--as", "ada"]);
    let out_keep_budget = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out_keep_budget.contains("kept your current 10000000/day"), "{out_keep_budget}");
    let budget_after: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!(budget_after["budget"], 10_000_000, "resume must never overwrite the person's budget");

    // 4. Editing steward.py, auditor.md, and orchestrator.md reports drift explicitly on resume.
    write_file(&pack.join("steward.py"), "import sys; print('v2')\n");
    write_file(&pack.join("personas/auditor.md"), "Audit v2 {space_id:claims}\n");
    write_file(&pack.join("orchestrator.md"), "Lead v2 for {project}\n");
    let out_drift = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out_drift.contains("! orchestrator: seed changed in the starter folder, not applied"), "{out_drift}");
    assert!(out_drift.contains("! steward: script changed in the starter folder, not applied"), "{out_drift}");
    assert!(out_drift.contains("! auditor: seed changed in the starter folder, not applied"), "{out_drift}");

    // 5. Person undoes auditor -> resume reports it as "removed by person", NOT "kept".
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let auditor_id = map["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["label"].as_str() == Some("auditor"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok(&["undo", &auditor_id, "--as", "ada"]);
    let out_removed = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out_removed.contains("agents: 0 spawned, 1 kept, 1 removed by person (left out: auditor)"), "{out_removed}");

    // 6. Another agent squatting on a standing agent's label ("sweeper") cannot block creation.
    b.ok(&["spawn", "--name", "squatter", "--label", "sweeper", "--body", "orchestrator", "--seed", "decoy", "--as", "ada"]);
    write_file(&pack.join("personas/sweeper.md"), "Real sweeper for {space_id:deps}\n");
    let mut m2 = manifest.clone();
    m2["orchestrator"]["spaces"] = json!(["claims", "verified", "deps"]);
    m2["spaces"].as_array_mut().unwrap().push(json!({ "name": "deps", "rule": "open" }));
    m2["agents"].as_array_mut().unwrap().push(json!({
        "name": "sweeper",
        "label": "sweeper",
        "body": "orchestrator",
        "seed": "personas/sweeper.md",
        "read": ["deps"],
        "write": ["deps"]
    }));
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&m2).unwrap());

    let out_squat = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out_squat.contains("spaces: 1 created, 2 kept"), "{out_squat}");
    assert!(out_squat.contains("agents: 1 spawned, 1 kept, 1 removed by person (left out: auditor)"), "{out_squat}");
    let sweeper_digest = b.ok(&["digest", "sweeper"]);
    assert!(sweeper_digest.contains("Real sweeper for") && !sweeper_digest.contains("{space_id:deps}"), "{sweeper_digest}");

    // 7. Combining `--starter <dir>` with `--no-tidy` on an existing swarm returns a clear error.
    let (code, said) = b.run(&["up", "--make", "--no-tidy", "--starter", pack.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("takes no creation flags"), "{said}");

    // 8. Single-file `--starter <file.md>` on an existing swarm keeps original refusal.
    let single = b.base.join("single.md");
    write_file(&single, "single seed");
    let (code, said) = b.run(&["up", "--make", "--starter", single.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("has a swarm already"), "{said}");

    let _ = std::fs::remove_dir_all(&b.base);
}

#[test]
fn starter_folder_refuses_raised_or_zero_limits_and_escapes_before_writing_anything() {
    let b = Bench::new("validation");
    let secret = b.base.join("outside.txt");
    write_file(&secret, "top-secret");

    // 1. Starter folder cannot raise budget above default 50M/day (e.g. 900000M/day).
    let pack_huge_budget = b.base.join("pack-huge-budget");
    write_file(&pack_huge_budget.join("starter.json"), r#"{"budget":"900000M/day"}"#);
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack_huge_budget.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("may only lower the budget"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // 2. Zero budget and zero limits are refused.
    let pack_zero_budget = b.base.join("pack-zero-budget");
    write_file(&pack_zero_budget.join("starter.json"), r#"{"budget":"0"}"#);
    assert_eq!(b.run(&["up", "--make", "--as", "ada", "--starter", pack_zero_budget.to_str().unwrap()]).0, 1);
    assert!(!b.dir.join(".ekip").exists());

    let pack_zero_agents = b.base.join("pack-zero-agents");
    write_file(&pack_zero_agents.join("starter.json"), r#"{"limits":{"max_agents":0}}"#);
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack_zero_agents.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("at least 1"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // 3. Starter folder cannot raise limits above node default or person's CLI flags.
    let pack_huge_running = b.base.join("pack-huge-running");
    write_file(&pack_huge_running.join("starter.json"), r#"{"limits":{"max_running":500}}"#);
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack_huge_running.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("may only lower limits") && said.contains("--max-sessions 500"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // Respects person's own stricter `--max-sessions 2` flag (starter asking for 4 is refused!).
    let pack_cap4 = b.base.join("pack-cap4");
    write_file(&pack_cap4.join("starter.json"), r#"{"limits":{"max_running":4}}"#);
    let (code, said) = b.run(&["up", "--make", "--max-sessions", "2", "--as", "ada", "--starter", pack_cap4.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("above this node's cap of 2"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // 4. Path traversal & symlink escapes in starter.json are refused.
    let pack_escape = b.base.join("pack-escape");
    write_file(&pack_escape.join("starter.json"), r#"{"orchestrator":{"seed":"../outside.txt"}}"#);
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack_escape.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("escapes the starter folder"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    let pack_sym = b.base.join("pack-symlink");
    std::fs::create_dir_all(&pack_sym).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, pack_sym.join("orchestrator.md")).unwrap();
    write_file(&pack_sym.join("starter.json"), r#"{"orchestrator":{"seed":"orchestrator.md"}}"#);
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack_sym.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(said.contains("escapes the starter folder"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // 5. Watch folder escaping project, unknown field, and missing body are refused cleanly.
    let pack_w = b.base.join("pack-watch-escape");
    write_file(&pack_w.join("starter.json"), r#"{"watches":[{"folder":"..","space":"work"}]}"#);
    assert_eq!(b.run(&["up", "--make", "--as", "ada", "--starter", pack_w.to_str().unwrap()]).0, 1);
    assert!(!b.dir.join(".ekip").exists());

    let pack_bad = b.base.join("pack-bad-field");
    write_file(&pack_bad.join("starter.json"), r#"{"habitat":"open"}"#);
    assert_eq!(b.run(&["up", "--make", "--as", "ada", "--starter", pack_bad.to_str().unwrap()]).0, 1);
    assert!(!b.dir.join(".ekip").exists());

    let pack_body = b.base.join("pack-missing-body");
    write_file(&pack_body.join("a.md"), "hello");
    write_file(
        &pack_body.join("starter.json"),
        r#"{"agents":[{"name":"bot","body":"nonexistent","seed":"a.md","read":["work"]}]}"#,
    );
    assert_eq!(b.run(&["up", "--make", "--as", "ada", "--starter", pack_body.to_str().unwrap()]).0, 1);
    assert!(!b.dir.join(".ekip").exists());

    let _ = std::fs::remove_dir_all(&b.base);
}


#[test]
fn starter_folder_item_cannot_ask_for_an_action() {
    // An item is emitted as the person, and a person's own action is released at once. An item
    // tagged `do:configure` into `config` used to raise the budget on the node's first tick.
    let b = Bench::new("item-action");
    let pack = b.base.join("pack");
    write_file(&pack.join("x.json"), r#"{"op":"set_budget","tokens_per_day":9000000000000}"#);
    write_file(
        &pack.join("starter.json"),
        r#"{"items":[{"space":"config","file":"x.json","tags":["do:configure"]}]}"#,
    );
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("may not ask for actions"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    // The same tag is refused in any space, and on a resume of an existing swarm.
    let plain = b.base.join("plain");
    write_file(&plain.join("starter.json"), r#"{"items":[]}"#);
    b.ok(&["up", "--make", "--as", "ada", "--starter", plain.to_str().unwrap()]);
    write_file(
        &pack.join("starter.json"),
        r#"{"items":[{"space":"work","file":"x.json","tags":["note","do:anything"]}]}"#,
    );
    let (code, said) = b.run(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("may not ask for actions"), "{said}");
}
