//! Repro for 0.2.1 starter folder defect (`ekip/src/starter.rs:863-871, 918-928` vs `ekip/src/main.rs:1868-1884`):
//! `resume_starter_dir` only expands 7 of the 16 placeholders that `starter_up` expands (omitting
//! documented placeholders such as `{bodies}`, `{scoreboard}`, `{hillclimb}`, `{pulls}`,
//! `{access}`, `{scripts}`, `{topologies}`, `{reconfigure}`, `{configure}`).
//! As a result:
//! 1. An unchanged resume falsely reports stale-seed drift for the orchestrator and any standing
//!    agent whose seed uses those placeholders.
//! 2. Any new standing agent added on resume receives literal unexpanded `{bodies}` / `{scoreboard}`.

use serde_json::json;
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
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("repro-021-3-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("repo");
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
        combined
    }
}

fn write_file(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

#[test]
fn starter_resume_expands_all_documented_placeholders_consistently() {
    let b = Bench::new("placeholders");
    let pack = b.base.join("pack");
    write_file(&pack.join("orchestrator.md"), "Lead for {project}\nBodies:\n{bodies}\nScoreboard: {scoreboard}\n");
    write_file(&pack.join("auditor.md"), "Audit with:\n{bodies}\nGuide: {hillclimb}\n");
    let manifest = json!({
        "name": "placeholder-pack",
        "tidy": false,
        "orchestrator": { "seed": "orchestrator.md" },
        "agents": [
            {
                "name": "auditor",
                "label": "auditor",
                "body": "orchestrator",
                "seed": "auditor.md",
                "read": ["work"],
                "write": ["work"]
            }
        ]
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    // 1. Fresh start expands {bodies}, {scoreboard}, {hillclimb}.
    let _out1 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    let orch_digest = b.ok(&["digest", "orchestrator"]);
    assert!(!orch_digest.contains("{bodies}") && !orch_digest.contains("{scoreboard}"), "{orch_digest}");

    // 2. Unchanged resume must report ZERO stale-seed warnings.
    let out2 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(
        !out2.contains("changed in the starter folder"),
        "unchanged resume falsely flagged seed drift because resume_starter_dir omits documented placeholders:\n{out2}"
    );

    // 3. A new agent added on resume must also have documented placeholders expanded.
    write_file(&pack.join("added.md"), "Added agent bodies:\n{bodies}\nScoreboard: {scoreboard}\n");
    let mut m2 = manifest;
    m2["agents"].as_array_mut().unwrap().push(json!({
        "name": "added",
        "label": "added",
        "body": "orchestrator",
        "seed": "added.md",
        "read": ["work"],
        "write": ["work"]
    }));
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&m2).unwrap());
    b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    let added_digest = b.ok(&["digest", "added"]);
    assert!(
        !added_digest.contains("{bodies}") && !added_digest.contains("{scoreboard}"),
        "agent added on resume received literal unexpanded placeholders:\n{added_digest}"
    );

    let _ = std::fs::remove_dir_all(&b.base);
}
