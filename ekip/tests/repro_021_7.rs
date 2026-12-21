//! Repro for 0.2.1 starter folder defect (`ekip/src/main.rs:1888-1897`):
//! Before creating swarm state, `starter_up` estimates the orchestrator's expanded seed size
//! against `INLINE_MAX` (4096 bytes), but its `dummy_spaces` map only includes
//! `pack.manifest.spaces` and omits the built-in spaces (`main`, `work`, `config`) — unlike
//! `LoadedStarter::check_seed_sizes` (`ekip/src/starter.rs:502-512`), which includes them.
//! When `orchestrator.md` uses `{space_id:work}` (15 bytes -> 64 bytes) and sits just below
//! 4096 bytes unexpanded, the pre-check falsely passes, `Kernel::init` creates `.ekip/` and
//! emits spaces/items, and then `spawn_labelled("orchestrator")` fails mid-creation, leaving a
//! broken half-initialized `.ekip` folder on disk.

use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_file(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

#[test]
fn oversized_orchestrator_seed_with_builtin_space_id_must_fail_before_creating_swarm() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("repro-021-7-{}", std::process::id()));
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

    // 4065 bytes unexpanded (<= 4096 INLINE_MAX), but expanding `{space_id:work}` (15 -> 64 bytes)
    // yields 4114 bytes (> 4096 INLINE_MAX).
    let pack = base.join("pack");
    let mut seed = "{space_id:work}\n".to_string();
    seed.push_str(&"x".repeat(4065 - seed.len()));
    assert_eq!(seed.len(), 4065);
    write_file(&pack.join("orchestrator.md"), &seed);
    let manifest = json!({
        "name": "oversized-orch-pack",
        "tidy": false,
        "orchestrator": { "seed": "orchestrator.md" }
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    let out = Command::new(env!("CARGO_BIN_EXE_ekip"))
        .args(["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()])
        .current_dir(&dir)
        .env("EKIP_STATE", &state)
        .env("EKIP_TOOLS", &tools)
        .env("PATH", &path_env)
        .output()
        .unwrap();
    let combined = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success(), "oversized orchestrator seed must be refused:\n{combined}");

    // Invariant (`docs/build-log.md`, `starter.rs:233`, `starter_dir.rs:232`): validation failures
    // must refuse cleanly *before* any swarm state (`.ekip/`) is created on disk.
    assert!(
        !dir.join(".ekip").exists(),
        "oversized orchestrator seed leaked a half-initialized .ekip directory after passing pre-check:\n{combined}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
