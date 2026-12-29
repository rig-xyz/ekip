//! What the node keeps of a worktree before it goes, through `Worktrees` itself: worktrees left
//! by a node that stopped, a folder the node finds in its way, and the worktree's index after the
//! node committed for its agent. Each test has its own repository and state folder.
#![cfg(target_os = "macos")]

#[path = "common/plain.rs"]
mod plain;

use kernel::worktree::Worktrees;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = plain::command("git")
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

/// A repository with one commit, and a state folder reached through a link, as macOS's own
/// temporary folder is (`/var` is a link to `/private/var`).
fn setup(name: &str) -> (PathBuf, PathBuf) {
    let top = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("keep-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    let repo = top.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(top.join("real-state")).unwrap();
    std::os::unix::fs::symlink(top.join("real-state"), top.join("state")).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]).unwrap();
    std::fs::write(repo.join("README.md"), "a project\n").unwrap();
    git(&repo, &["add", "--all"]).unwrap();
    git(&repo, &["commit", "--quiet", "-m", "first"]).unwrap();
    (std::fs::canonicalize(&repo).unwrap(), top.join("state"))
}

const AGENT: &str = "0123456789abcdef0123456789abcdef";

fn branches(repo: &Path, stem: &str) -> Vec<String> {
    git(repo, &["for-each-ref", "--format=%(refname:short)", &format!("refs/heads/{stem}*")]).unwrap().lines().map(String::from).filter(|l| !l.is_empty()).collect()
}

#[test]
fn a_worktree_left_on_a_branch_of_the_persons_is_kept_without_moving_that_branch() {
    let (repo, state) = setup("persons");
    git(&repo, &["branch", "feature"]).unwrap();
    let before = git(&repo, &["rev-parse", "feature"]).unwrap();
    let left = state.join("worktrees").join("dead1234");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    git(&repo, &["worktree", "add", "--quiet", &left.display().to_string(), "feature"]).unwrap();
    std::fs::write(left.join("oops.txt"), "unsaved").unwrap();
    let mut w = Worktrees::load(&state);
    let said = w.clean();
    assert_eq!(git(&repo, &["rev-parse", "feature"]).unwrap(), before, "{said:?}");
    let kept = branches(&repo, "ekip/left-dead1234-kept-");
    assert_eq!(kept.len(), 1, "{said:?}");
    assert!(git(&repo, &["show", &format!("{}:oops.txt", kept[0])]).is_ok());
    assert!(!left.exists());
    assert!(w.agents().is_empty(), "{:?}", w.agents());
}

#[test]
fn a_recorded_worktree_that_cannot_be_removed_at_start_gets_no_second_record() {
    let (repo, state) = setup("twice");
    let mut w = Worktrees::load(&state);
    let made = w.ensure(AGENT, "ann", &repo, 4, &HashSet::new(), 1).unwrap();
    // a locked worktree is not removed by `remove --force`
    git(&repo, &["worktree", "lock", &made.path.display().to_string()]).unwrap();
    let mut w = Worktrees::load(&state);
    let said = w.clean();
    assert_eq!(w.agents(), vec![AGENT.to_string()], "{said:?}");
    assert!(made.path.exists());
    git(&repo, &["worktree", "unlock", &made.path.display().to_string()]).unwrap();
}

#[test]
fn a_worktree_in_the_way_of_a_new_one_is_kept_before_it_goes() {
    let (repo, state) = setup("in-the-way");
    // the node made it, and lost its record: worktrees.json gone while it ran
    let root = state.join("worktrees");
    std::fs::create_dir_all(&root).unwrap();
    let at = std::fs::canonicalize(&root).unwrap().join(&AGENT[..16]);
    git(&repo, &["worktree", "add", "--quiet", "-b", "ekip/old-0000", &at.display().to_string(), "HEAD"]).unwrap();
    std::fs::write(at.join("draft.txt"), "unsaved").unwrap();
    let mut w = Worktrees::load(&state);
    let made = w.ensure(AGENT, "ann", &repo, 4, &HashSet::new(), 1).unwrap();
    assert!(!made.path.join("draft.txt").exists());
    let kept = branches(&repo, &format!("ekip/left-{}-kept-", &AGENT[..16]));
    assert_eq!(kept.len(), 1, "{:?}", made.said);
    assert!(git(&repo, &["show", &format!("{}:draft.txt", kept[0])]).is_ok());
    // the branch it had out is not moved
    assert!(git(&repo, &["show", "ekip/old-0000:draft.txt"]).is_err());
}

#[test]
fn after_the_node_commits_for_its_agent_the_worktree_is_clean_if_it_stays() {
    let (repo, state) = setup("stale-index");
    let mut w = Worktrees::load(&state);
    let made = w.ensure(AGENT, "ann", &repo, 4, &HashSet::new(), 1).unwrap();
    std::fs::write(made.path.join("x.txt"), "work").unwrap();
    git(&repo, &["worktree", "lock", &made.path.display().to_string()]).unwrap();
    assert!(w.release(AGENT, "taken back for another agent", false).is_err());
    assert_eq!(git(&made.path, &["log", "-1", "--format=%an"]).unwrap(), "ekip");
    assert_eq!(git(&made.path, &["status", "--porcelain"]).unwrap(), "", "the kept work is at HEAD, and nothing is staged against it");
    git(&repo, &["worktree", "unlock", &made.path.display().to_string()]).unwrap();
}
