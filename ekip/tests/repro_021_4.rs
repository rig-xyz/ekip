//! Repro for 0.2.1 starter folder defect (`ekip/src/starter.rs:396-401, 682`):
//! `AgentSpec::seed_json` ("Structured JSON seed ... Placeholders in string values are expanded")
//! serializes the JSON value via `serde_json::to_string` *before* running raw string `.replace()`
//! for template placeholders. Whenever an expanded placeholder contains JSON-special characters
//! (e.g., `\n` in `{bodies}` when 2+ harnesses are ready, or `"` / `\` in `{project}`), raw
//! replacement injects unescaped characters inside JSON string literals, producing invalid JSON
//! that crashes the standing agent when it parses its seed.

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
    fn new(name: &str, repo_name: &str) -> Self {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("repro-021-4-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join(repo_name);
        let state = base.join("state");
        let tools = base.join("tools");
        let bin = base.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        // Claude Code's adapter as a file where `up` looks for it: enough for a harness to be ready on a
        // machine that has none installed. Nothing here is ever run.
        let adapter = tools.join("node_modules").join("@agentclientprotocol").join("claude-agent-acp").join("dist");
        std::fs::create_dir_all(&adapter).unwrap();
        std::fs::write(adapter.join("index.js"), "").unwrap();
        std::fs::create_dir_all(&bin).unwrap();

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

    fn ok(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_ekip"))
            .args(args)
            .current_dir(&self.dir)
            .env("EKIP_STATE", &self.state)
            .env("EKIP_TOOLS", &self.tools)
            .env("PATH", &self.path_env)
            .output()
            .unwrap();
        let combined = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "ekip {args:?} failed:\n{combined}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn write_file(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

#[test]
fn starter_seed_json_must_remain_valid_json_after_placeholder_expansion() {
    let b = Bench::new("seed-json", "repo\"quoted");
    let pack = b.base.join("pack");
    let manifest = json!({
        "name": "seed-json-pack",
        "tidy": false,
        "agents": [
            {
                "name": "bot",
                "label": "bot",
                "body": "orchestrator",
                "seed_json": {
                    "project": "{project}",
                    "bodies": "{bodies}",
                    "work": "{work_id}"
                },
                "read": ["work"],
                "write": ["work"]
            }
        ]
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    let digest_json: Value = serde_json::from_str(&b.ok(&["digest", "bot", "--json"])).unwrap();
    let seed_body = digest_json["seed"]["body"].as_str().expect("seed body string");

    let parsed: Result<Value, _> = serde_json::from_str(seed_body);
    assert!(
        parsed.is_ok(),
        "seed_json produced syntactically invalid JSON after placeholder expansion: err={:?}\nraw seed:\n{seed_body}",
        parsed.err()
    );
    let parsed = parsed.unwrap();
    let canon_dir = std::fs::canonicalize(&b.dir).unwrap();
    assert_eq!(parsed["project"].as_str(), Some(canon_dir.to_string_lossy().as_ref()));

    let _ = std::fs::remove_dir_all(&b.base);
}
