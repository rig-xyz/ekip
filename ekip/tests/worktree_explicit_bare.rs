//! Replay (history path, node-loop): a person who has set `safe.bareRepository=explicit` (git's
//! hardening setting) must still get a leftover worktree of a repository with a separate git
//! folder kept and removed at node start. Copied from tests/worktree.rs, run with that setting.
//! Slice 2 of open by default: an open agent whose body writes works in a git worktree of its
//! own, on a branch of its own, made by the node from the project's last commit. The branch
//! lasts; the worktree is a cache of it, capped at the number of sessions that may run at once.
//! Nothing uncommitted is lost when one is taken back. Against scripted agents and the stand-in
//! harness, in throwaway repositories made here: no model runs, and nothing reaches a remote.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::body::{Profile, Spec};
use kernel::node::Note;
use std::collections::BTreeMap;
use std::path::Path;

/// A git call in a test repository, with nothing of the person's own git setup that signs or
/// runs hooks.
fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .unwrap();
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}


fn prober() -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), "prober".to_string()], BTreeMap::new())
}

/// An open body whose agents write.
fn writer(spec: Spec) -> Spec {
    Spec { habitat: Some(Profile::Open), writes: true, ..spec }
}

fn bodies(entries: &[(&str, Spec)]) -> BTreeMap<String, Spec> {
    entries.iter().map(|(n, s)| (n.to_string(), s.clone())).collect()
}


fn said(b: &Bench) -> Vec<String> {
    b.notes().into_iter().filter_map(|n| if let Note::Worktree { agent, what } = n { Some(format!("{agent} {what}")) } else { None }).collect()
}

#[test]
fn a_leftover_worktree_of_a_separate_git_folder_repository_is_removed_under_safe_bare_repository_explicit() {
    // as if in the person's global git config; git reads it from the environment
    std::env::set_var("GIT_CONFIG_PARAMETERS", "'safe.bareRepository=explicit'");
    let leftover = std::sync::Mutex::new(None);
    let b = bench_tuned(
        "wt-separate",
        Profile::Open,
        &bodies(&[("w", writer(prober()))]),
        |_| None,
        |k| {
            let repo = std::fs::canonicalize(k.store.dir.parent().unwrap()).unwrap();
            // its git folder is not `.git` in the checkout, and so not beside the checkout's top
            let elsewhere = repo.parent().unwrap().join(format!("{}-git", repo.file_name().unwrap().to_string_lossy()));
            git(&repo, &["init", "--quiet", "--initial-branch=main", "--separate-git-dir", &elsewhere.display().to_string()]).unwrap();
            std::fs::write(repo.join("README.md"), "a project\n").unwrap();
            git(&repo, &["add", "README.md"]).unwrap();
            git(&repo, &["commit", "--quiet", "-m", "first"]).unwrap();
            let root = k.store.state.join("worktrees");
            std::fs::create_dir_all(&root).unwrap();
            let ghost = std::fs::canonicalize(&root).unwrap().join("fedcba9876543210");
            git(&repo, &["worktree", "add", "--quiet", "-b", "ekip/ghost-0000", &ghost.display().to_string(), "HEAD"]).unwrap();
            std::fs::write(ghost.join("ghost.txt"), "unsaved").unwrap();
            *leftover.lock().unwrap() = Some(ghost);
        },
        |_| (),
    );
    let lines = said(&b);
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    let ghost = leftover.lock().unwrap().clone().unwrap();
    assert!(!ghost.exists(), "{} is still there: {lines:?}", ghost.display());
    let kept = git(&repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads/ekip/left-fedcba9876543210-kept-*"]).unwrap();
    assert!(git(&repo, &["show", &format!("{kept}:ghost.txt")]).is_ok(), "{kept:?} {lines:?}");
    assert_eq!(git(&repo, &["worktree", "list", "--porcelain"]).unwrap().matches("worktree ").count(), 1);
}
