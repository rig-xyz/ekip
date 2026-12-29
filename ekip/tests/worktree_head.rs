//! When git cannot say which branch a worktree has out, the node does not take it for a
//! detached HEAD: it keeps nothing elsewhere, says it could not, and tries again later. Alone in
//! its own binary: it puts a git of its own first on the `PATH` of the whole process.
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

/// A git that cannot read HEAD's branch in the folder named by `flag`, and is git elsewhere.
fn failing_git(top: &Path) -> PathBuf {
    let real = String::from_utf8(plain::command("sh").args(["-c", "command -v git"]).output().unwrap().stdout).unwrap().trim().to_string();
    let bin = top.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let flag = top.join("flag");
    let script = format!(
        "#!/bin/sh\nif [ -f '{flag}' ] && [ \"$1\" = -C ] && [ \"$2\" = \"$(cat '{flag}')\" ]; then\n  for a in \"$@\"; do\n    case \"$a\" in symbolic-ref|--symbolic-full-name) echo 'fatal: unable to read HEAD' >&2; exit 128;; esac\n  done\nfi\nexec '{real}' \"$@\"\n",
        flag = flag.display()
    );
    std::fs::write(bin.join("git"), script).unwrap();
    std::process::Command::new("chmod").args(["+x", &bin.join("git").display().to_string()]).status().unwrap();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
    flag
}

#[test]
fn a_head_git_cannot_read_is_not_taken_for_a_detached_one() {
    let top = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("keep-head-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    let flag = failing_git(&top);
    let repo = top.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]).unwrap();
    std::fs::write(repo.join("README.md"), "a project\n").unwrap();
    git(&repo, &["add", "--all"]).unwrap();
    git(&repo, &["commit", "--quiet", "-m", "first"]).unwrap();
    let repo = std::fs::canonicalize(&repo).unwrap();
    let agent = "0123456789abcdef0123456789abcdef";
    let mut w = Worktrees::load(&top.join("state"));
    let made = w.ensure(agent, "ann", &repo, 4, &HashSet::new(), 1).unwrap();
    std::fs::write(made.path.join("x.txt"), "work").unwrap();
    std::fs::write(&flag, made.path.display().to_string()).unwrap();
    let first = w.release(agent, "taken back for another agent", false);
    let kept = git(&repo, &["for-each-ref", "--format=%(refname:short)", &format!("refs/heads/{}-kept-*", made.branch)]).unwrap();
    assert!(first.is_err() && kept.is_empty(), "{first:?}, kept on {kept:?}");
    assert!(made.path.join("x.txt").exists());
    // git can read it again: the work goes on the agent's own branch
    std::fs::remove_file(&flag).unwrap();
    w.release(agent, "taken back for another agent", false).unwrap();
    assert!(git(&repo, &["show", &format!("{}:x.txt", made.branch)]).is_ok());
}
