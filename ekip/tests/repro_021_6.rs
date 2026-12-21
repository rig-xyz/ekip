//! Repro for 0.2.1 starter folder defect (`ekip/src/starter.rs:580-592`):
//! `apply_spaces_and_items` deduplicates starter items by querying `me.query(&filter, &Cursor::default(), 50)`
//! with only `marker_tag` (`starter-item:<hash(file)>`) in `filter.tags` (neither paginating nor
//! filtering on `hash_tag`). Because `query` returns the oldest 50 matching events, once a
//! starter item has 50 prior versions in the log, version 51+ is never seen and every unchanged
//! `ekip up --starter <dir>` re-emits a duplicate event forever.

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
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("repro-021-6-{name}-{}", std::process::id()));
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
fn starter_item_dedup_stays_idempotent_past_50_versions() {
    let b = Bench::new("dedup-50");
    let pack = b.base.join("pack");
    write_file(&pack.join("guide.md"), "version 0\n");
    let manifest = json!({
        "name": "dedup-pack",
        "tidy": false,
        "items": [
            { "space": "work", "file": "guide.md", "tags": ["reference"] }
        ]
    });
    write_file(&pack.join("starter.json"), &serde_json::to_string_pretty(&manifest).unwrap());

    // Initial fresh start emits version 0 (1st event with this starter-item marker).
    let out1 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out1.contains("items: 1 emitted, 0 kept"), "{out1}");

    let pulse: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    let root_id = pulse["swarm"]["root"].as_str().unwrap().to_string();

    // Emit 49 more historical versions of `guide.md` (total 50 prior versions in `work`),
    // using the exact same `starter-item:` and `starter-hash:` tags `starter.rs` writes.
    {
        let k = kernel::Kernel::open_with(
            &b.dir,
            kernel::Setup { state: Some(b.state.join(&root_id)), ..kernel::Setup::default() },
        )
        .unwrap();
        let me = k.session_as("ada").unwrap();
        let work_id = k.space_id("work").unwrap();
        let marker_tag = format!("starter-item:{}", &blake3::hash(b"guide.md").to_hex()[..16]);
        for v in 1..50 {
            let content = format!("version {v}\n");
            let hash_tag = format!("starter-hash:{}", &blake3::hash(content.as_bytes()).to_hex()[..16]);
            me.emit(&work_id, content.as_str(), &[], &["reference".into(), marker_tag.clone(), hash_tag], None, None)
                .unwrap();
        }
    }

    // Update `guide.md` to version 50 (the 51st distinct version) and reconcile once.
    write_file(&pack.join("guide.md"), "version 50\n");
    let out_v50 = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    assert!(out_v50.contains("items: 1 emitted, 0 kept"), "{out_v50}");

    let pulse_after_v50: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    let events_after_v50 = pulse_after_v50["swarm"]["events"].as_u64().unwrap();

    // Re-running with ZERO changes must be idempotent: 0 emitted, 1 kept, 0 new events.
    let out_repeat = b.ok(&["up", "--make", "--as", "ada", "--starter", pack.to_str().unwrap()]);
    let pulse_repeat: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    let events_repeat = pulse_repeat["swarm"]["events"].as_u64().unwrap();
    assert!(
        out_repeat.contains("items: 0 emitted, 1 kept") && events_repeat == events_after_v50,
        "unchanged resume after 50 prior item versions re-emitted duplicate item (events {events_after_v50} -> {events_repeat}):\n{out_repeat}"
    );

    let _ = std::fs::remove_dir_all(&b.base);
}
