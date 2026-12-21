//! Repro for 0.2.1 starter folder defect (`ekip/src/starter.rs:628, 716, 719, 852-857`):
//! On resume, `resume_starter_dir` only inserts built-in spaces (`main`, `work`, `config`) into
//! `space_ids` when they already exist in the swarm. While `apply_spaces_and_items` uses safe
//! `.get().ok_or_else(...)`, `apply_rest` uses unchecked indexing `&space_ids[sp_name]` (line 628)
//! and `&space_ids[s]` (lines 716, 719), causing an unconditional Rust panic (exit code 101) when
//! a declarative starter folder is applied to an existing swarm created via `ekip init`,
//! `ekip up --harness ...`, or an older build without `config`/`work`.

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
fn starter_resume_on_swarm_missing_builtin_space_must_not_panic() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("repro-021-5-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let dir = base.join("repo");
    let state = base.join("state");
    let tools = base.join("tools");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    write_file(&dir.join("src/lib.rs"), "pub fn ok() {}\n");

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_ekip"))
            .args(args)
            .current_dir(&dir)
            .env("EKIP_STATE", &state)
            .env("EKIP_TOOLS", &tools)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)),
        )
    };

    // Valid existing swarm created with `ekip init` (has no `work` / `main` / `config` yet).
    let (code, out) = run(&["init", "--as", "ada"]);
    assert_eq!(code, 0, "init failed:\n{out}");
    let true_bin = ["/usr/bin/true", "/bin/true"].into_iter().find(|p| Path::new(p).exists()).unwrap();
    let (code, out) = run(&["body", "worker", "--", true_bin]);
    assert_eq!(code, 0, "body failed:\n{out}");

    // Starter folder targeting built-in `work` in watches and agent grants (and declaring an extra space).
    let pack = base.join("pack");
    write_file(&pack.join("agent.md"), "Watch work\n");
    let manifest = json!({
        "name": "resume-missing-builtin",
        "spaces": [{ "name": "audit", "rule": "open" }],
        "watches": [{ "folder": "src", "space": "work" }],
        "agents": [
            {
                "name": "bot",
                "label": "bot",
                "body": "worker",
                "seed": "agent.md",
                "read": ["work", "audit"],
                "write": ["audit"]
            }
        ]
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    let (code, combined) = run(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(
        code != 101 && !combined.contains("panicked at"),
        "ekip up --starter panicked (exit {code}) instead of handling missing built-in space cleanly:\n{combined}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
