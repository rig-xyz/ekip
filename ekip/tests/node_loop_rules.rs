//! History-path regression tests for the `node-loop` area (`node.rs`, `body.rs`, `worktree.rs`).
//!
//! Covers three Risk-3 rules that previously had no check:
//! 1. On startup, `Node::new` closes wakes left open by a dead run as `How::Lost`, attaches any
//!    cost/usage saved in `<state>/metered/<wake>`, and removes that journal file.
//! 2. A credential handed to a session is scrubbed from its last words (`ended.said`) before they
//!    are written to a shared space, and a failed `body.open` removes already-written secret files
//!    and revokes the session token.
//! 3. `worktree::repo_of` refuses a project kept in a gitignored subfolder of an enclosing
//!    repository, `worktree::dirty` ignores `.ekip`, and `Worktrees::ensure` refuses a repository
//!    with no commits yet.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Give, How};
use kernel::body::{Profile, Spec};
use kernel::guard;
use kernel::lens::Caps;
use kernel::node::{Node, Options, Tokens};
use kernel::wake::{Config, Trigger};
use kernel::worktree::{self, Worktrees};
use kernel::{Filter, Kernel, Rule, What};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use world::*;

fn plain_options(dir: &Path) -> Options {
    Options {
        wake: Config { window_ms: 0, jitter_ms: 0, max_running: 4, session_cap_ms: 60_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 },
        habitats: Some(dir.join("habitats")),
        profile: Profile::Plain,
        ..Options::default()
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "user.name=test", "-c", "user.email=test@localhost"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Rule 1: a crashed node's left-open wake is closed as `How::Lost` on `Node::new`, carrying
/// whatever the model proxy wrote to `<state>/metered/<wake>`, and the journal file is removed.
#[test]
fn node_startup_closes_left_open_wakes_as_lost_with_metered_journal() {
    let dir = folder("node-loop-crash-metered");
    let time = Arc::new(AtomicU64::new(1_000_000));
    let k = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    let gives = [Give::new(What::Read, Some(&board), false)];
    let agent = k.session_as("ada").unwrap().spawn(Some("kay"), "work", "stand-in", &gives, None).unwrap();
    let key = k.store.load_agent_key("kay").unwrap();

    // Simulate a previous node opening a wake and dying before Drop/close could run.
    let opened = k.open_wake(&agent, &key, &[Trigger::Spawn], false, &Caps::default()).unwrap();
    let journal_dir = k.store.state.join("metered");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let journal = journal_dir.join(&opened.wake);
    std::fs::write(&journal, json!({ "calls": 2, "cost": 12_345, "input": 100, "output": 50 }).to_string()).unwrap();

    assert_eq!(k.wakes().unwrap().len(), 1);
    assert_eq!(k.wakes().unwrap()[0].closed, None);
    assert_eq!(k.day(time.load(Ordering::SeqCst)).unwrap().spent, 0);

    // Starting a new Node must recover the unclosed wake with its metered spend.
    let clock = time.clone();
    let node = Node::new(
        k,
        Arc::new(move || clock.load(Ordering::SeqCst)),
        plain_options(&dir),
        BTreeMap::new(),
        "http://127.0.0.1:0/mcp".into(),
        Tokens::default(),
    )
    .unwrap();

    let sessions = node.k.sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].how, Some(How::Lost));
    assert_eq!(sessions[0].metered.get("cost"), Some(&12_345));
    assert_eq!(sessions[0].metered.get("calls"), Some(&2));
    assert_eq!(node.k.day(time.load(Ordering::SeqCst)).unwrap().spent, 12_345);
    assert!(!journal.exists(), "metered journal file should be removed after recovery");
}

/// Rule 2a: a credential handed to a session is scrubbed from `ended.said` before last words
/// are emitted into a shared space.
#[test]
fn a_handed_credential_is_scrubbed_from_a_sessions_last_words() {
    let dir = folder("node-loop-said-scrub");
    let time = Arc::new(AtomicU64::new(1_000_000));
    let k = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();

    let secret = "sk-live-last-words-secret-987654";
    k.store.save_secret("login", secret.as_bytes()).unwrap();

    // Minimal stand-in ACP program that echoes its handed MODEL_LOGIN env var as its final
    // assistant text without calling any kernel tool, so Node::close sends last words.
    let script = dir.join("quiet-leaker.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentInfo":{"name":"leaker","version":"0"},"agentCapabilities":{"mcpCapabilities":{"http":true}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"s1"}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"need help with %s"}}}}\n' "$MODEL_LOGIN"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
    *'"method":"session/close"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"#,
    )
    .unwrap();

    let spec = Spec {
        acp: vec!["/bin/sh".into(), script.display().to_string()],
        secret_env: BTreeMap::from([("MODEL_LOGIN".into(), "login".into())]),
        ..Spec::default()
    };
    kernel::body::set_bodies(&k.store, &BTreeMap::from([("leaker".to_string(), spec)])).unwrap();

    let gives = [Give::new(What::Read, Some(&board), false), Give::new(What::Write, Some(&board), false)];
    let agent = k.session_as("ada").unwrap().spawn(Some("wren"), "work", "leaker", &gives, None).unwrap();

    let clock = time.clone();
    let mut node = Node::new(
        k,
        Arc::new(move || clock.load(Ordering::SeqCst)),
        plain_options(&dir),
        BTreeMap::new(),
        "http://127.0.0.1:1/mcp".into(),
        Tokens::default(),
    )
    .unwrap();

    let started = Instant::now();
    loop {
        node.tick().unwrap();
        let sessions = node.k.sessions().unwrap();
        if sessions.len() == 1 && sessions[0].how.is_some() {
            assert_eq!(sessions[0].how, Some(How::Ended), "notes: {:?}", node.notes);
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(15), "timed out waiting for session close; notes: {:?}", node.notes);
        std::thread::sleep(Duration::from_millis(20));
    }

    let ada = node.k.session_as("ada").unwrap();
    let found = all(&ada, &Filter { by: vec![agent.key.clone()], ..within(&board) });
    assert_eq!(found.len(), 1, "expected last words on board");
    let text = bodies(&found).pop().unwrap();
    assert!(text.contains("need help with "), "{text}");
    assert!(text.contains(guard::CUT), "expected scrubbed marker in last words: {text}");
    assert!(!text.contains(secret), "handed credential leaked into last words: {text}");
}

/// Rule 2b: when `body.open` fails after secrets were written into the habitat, every written
/// secret file is removed and the session's bearer token hash is removed from `tokens`.
#[test]
fn a_failed_body_open_removes_secret_files_and_revokes_its_token() {
    let dir = folder("node-loop-open-fail-cleanup");
    let time = Arc::new(AtomicU64::new(1_000_000));
    let k = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();

    k.store.save_secret("sign-in", b"super-secret-file-value-5555").unwrap();
    let spec = Spec {
        command: vec!["/nonexistent/ekip-body-that-cannot-open".into()],
        secret_files: BTreeMap::from([(".harness/auth.json".into(), "sign-in".into())]),
        ..Spec::default()
    };
    kernel::body::set_bodies(&k.store, &BTreeMap::from([("broken".to_string(), spec)])).unwrap();

    let gives = [Give::new(What::Read, Some(&board), false)];
    let agent = k.session_as("ada").unwrap().spawn(Some("kay"), "work", "broken", &gives, None).unwrap();

    let tokens = Tokens::default();
    let clock = time.clone();
    let mut node = Node::new(
        k,
        Arc::new(move || clock.load(Ordering::SeqCst)),
        plain_options(&dir),
        BTreeMap::new(),
        "http://127.0.0.1:0/mcp".into(),
        tokens.clone(),
    )
    .unwrap();

    node.tick().unwrap();

    assert!(node.k.wakes().unwrap().is_empty(), "failed open must not write a wake record");
    assert!(tokens.lock().unwrap().is_empty(), "failed open must remove the token hash from live tokens");
    let secret_path = dir.join("habitats").join(&agent.id[..16]).join(".harness/auth.json");
    assert!(!secret_path.exists(), "secret file left behind after failed body.open: {}", secret_path.display());
    let snap = node.inspect(Some("agents"));
    let row = snap["agents"].as_array().unwrap().iter().find(|r| r["id"] == agent.id).unwrap();
    assert_eq!(row["held"]["tries"], json!(1), "{row}");
}

/// Rule 3a: a project kept inside a gitignored subfolder of an enclosing repository is not treated
/// as part of that repository (`repo_of` returns `None`), and `.ekip` does not count as dirty.
#[test]
fn repo_of_excludes_gitignored_subfolders_and_dirty_ignores_ekip() {
    let dir = folder("node-loop-worktree-ignore");
    let outer = dir.join("outer");
    std::fs::create_dir_all(&outer).unwrap();
    git(&outer, &["init", "--quiet", "-b", "main"]);
    std::fs::write(outer.join(".gitignore"), "ignored-proj/\n").unwrap();
    git(&outer, &["add", ".gitignore"]);
    git(&outer, &["commit", "--quiet", "-m", "init"]);

    let tracked = outer.join("tracked-sub");
    let ignored = outer.join("ignored-proj");
    let nested = ignored.join("nested");
    std::fs::create_dir_all(&tracked).unwrap();
    std::fs::create_dir_all(&nested).unwrap();

    let canon_outer = std::fs::canonicalize(&outer).unwrap();
    assert_eq!(worktree::repo_of(&outer), Some(canon_outer.clone()));
    assert_eq!(worktree::repo_of(&tracked), Some(canon_outer));
    assert_eq!(worktree::repo_of(&ignored), None, "gitignored subfolder must not inherit enclosing repo");
    assert_eq!(worktree::repo_of(&nested), None, "nested folder under gitignored dir must not inherit enclosing repo");

    // `.ekip` inside the checkout must not make `dirty` report uncommitted changes.
    assert!(!worktree::dirty(&outer).unwrap());
    std::fs::create_dir_all(outer.join(".ekip/logs")).unwrap();
    std::fs::write(outer.join(".ekip/root"), "0000").unwrap();
    std::fs::write(outer.join(".ekip/logs/a.jsonl"), "{}\n").unwrap();
    assert!(!worktree::dirty(&outer).unwrap(), ".ekip must not count as dirty");

    std::fs::write(outer.join("README.md"), "change\n").unwrap();
    assert!(worktree::dirty(&outer).unwrap(), "real untracked file must count as dirty");
}

/// Rule 3b: `Worktrees::ensure` refuses a repository with no commits yet rather than failing
/// midway or mutating the checkout.
#[test]
fn worktree_ensure_refuses_an_empty_repository_with_no_commits() {
    let dir = folder("node-loop-worktree-empty-repo");
    let repo: PathBuf = dir.join("repo");
    let state = dir.join("state");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);

    let mut wt = Worktrees::load(&state);
    let err = wt.ensure("agent0123456789ab", "builder", &repo, 4, &HashSet::new(), 1_000).err().expect("empty repo must be refused");
    assert!(err.to_string().contains("no commit yet"), "{err}");
    assert!(wt.record("agent0123456789ab").is_none());
    assert!(wt.live().is_empty());
}
