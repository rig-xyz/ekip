//! Child processes that know nothing of the repository the tests were started from. Git exports
//! `GIT_DIR` and its like to a hook and to `git rebase --exec`, and every git started from there
//! works on that repository, whatever folder it is started in.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const OF_THE_CALLER: [&str; 5] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_COMMON_DIR"];

/// Every test that runs git, or a program that does (`ekip`, a connector), starts it with this.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    process();
    Command::new(program)
}

/// Forget them in the whole process, not in the child alone: a node that runs in the test hands
/// its own environment to the agents it starts. Nothing is written when there is nothing to
/// forget, as almost always.
pub fn process() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for name in OF_THE_CALLER.iter().filter(|name| std::env::var_os(name).is_some()) {
            std::env::remove_var(name);
        }
    });
}

/// Every file under a folder, with what it holds.
fn files(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
}

/// Run a test of this same file again with the environment a git hook gives, naming a scratch
/// repository: the test passes, and the repository is as it was, file by file.
pub fn from_a_hook(name: &str, test: &str) {
    let top = std::env::temp_dir().join(format!("ekip-hook-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    std::fs::create_dir_all(&top).unwrap();
    let git = |args: &[&str]| assert!(command("git").arg("-C").arg(&top).args(args).status().unwrap().success(), "git {args:?}");
    git(&["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(top.join("kept.txt"), "kept\n").unwrap();
    git(&["add", "kept.txt"]);
    git(&["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "first"]);
    let (mut before, mut after) = (BTreeMap::new(), BTreeMap::new());
    files(&top, &mut before);
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("GIT_DIR", top.join(".git"))
        .env("GIT_WORK_TREE", &top)
        .env("GIT_INDEX_FILE", top.join(".git").join("index"))
        .output()
        .unwrap();
    files(&top, &mut after);
    let names = |all: &BTreeMap<PathBuf, Vec<u8>>, other: &BTreeMap<PathBuf, Vec<u8>>| all.iter().filter(|(path, held)| other.get(*path) != Some(*held)).map(|(path, _)| path.clone()).collect::<Vec<_>>();
    assert!(before == after, "the tests wrote in the repository they were started from: {:?} {:?}", names(&before, &after), names(&after, &before));
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(&top);
}
