//! Slice 2, through the binary: what `serve` says at start about the project of bodies that
//! write (not a repository; changes not committed), the person's own build folder left alone,
//! and where a person finds an agent's branch. Scripted agents, throwaway repositories.
#![cfg(target_os = "macos")]

#[path = "common/plain.rs"]
mod plain;

use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("wtcli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = plain::command(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS").env_remove("CARGO_TARGET_DIR");
        command
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }
    fn serve(&self, flags: &[&str], env: &[(&str, &str)]) -> Child {
        let mut args = vec!["serve", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
        args.extend_from_slice(flags);
        let mut command = self.command(&args);
        command.envs(env.iter().copied());
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("serving http://127.0.0.1:"), "{line}");
        child
    }
    fn sessions_over(&self, n: usize) {
        let started = Instant::now();
        loop {
            let over = self.ok(&["sessions", "--json"]).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["session"]["how"].is_string()).count();
            if over >= n {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for {n} sessions");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn stop(mut child: Child) -> String {
    child.kill().unwrap();
    child.wait().unwrap();
    let mut said = String::new();
    child.stderr.take().unwrap().read_to_string(&mut said).unwrap();
    said
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = plain::command("git").arg("-C").arg(dir).args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn make_repo(dir: &Path, files: &[(&str, &str)]) {
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(dir.join("README.md"), "a project\n").unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    git(dir, &["add", "--all", ":!.ekip"]);
    git(dir, &["commit", "--quiet", "-m", "first"]);
}

fn scripted() -> &'static str {
    env!("CARGO_BIN_EXE_scripted")
}

/// A swarm with one open body whose agents write, running the prober.
fn swarm(name: &str) -> Bench {
    let b = Bench::new(name);
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "w", "--open", "--writes", "--", scripted(), "prober"]);
    b
}

const NOT_A_REPO: &str = "is not a git repository: agents that write share it";
const DIRTY: &str = "has changes not committed: each agent that writes works in a copy of its last commit, without them. It can still read them here";

#[test]
fn a_project_that_is_not_a_repository_is_said_once_at_start() {
    // the test's folder is in an ignored folder of this checkout: no repository of its own
    let b = swarm("none");
    assert!(b.ok(&["body"]).contains("(open, writes)"));
    let said = stop(b.serve(&[], &[]));
    assert_eq!(said.matches(NOT_A_REPO).count(), 1, "{said}");
    assert!(!said.contains(DIRTY), "{said}");
}

#[test]
fn changes_not_committed_are_said_once_at_start_and_a_clean_checkout_says_nothing() {
    let b = swarm("dirty");
    make_repo(&b.dir, &[]);
    // the swarm's own folder does not count
    let said = stop(b.serve(&["--no-shared-target"], &[]));
    assert!(!said.contains(DIRTY) && !said.contains(NOT_A_REPO), "{said}");
    std::fs::write(b.dir.join("draft.txt"), "not committed").unwrap();
    let said = stop(b.serve(&[], &[]));
    assert_eq!(said.matches(DIRTY).count(), 1, "{said}");
    // nothing in the person's checkout was touched
    assert_eq!(git(&b.dir, &["status", "--porcelain", "--untracked-files=normal", ":!.ekip"]), "?? draft.txt");
}

#[test]
fn the_persons_build_folder_is_left_alone_and_the_branch_is_listed() {
    let b = swarm("target");
    make_repo(&b.dir, &[("Cargo.toml", "[package]\nname = \"p\"\n")]);
    let seed = serde_json::json!({ "try": [{ "run": ["sh", "-c", "printf '%s' \"$CARGO_TARGET_DIR\""], "find": "/the/persons/target" }] }).to_string();
    b.ok(&["spawn", "--seed", &seed, "--body", "w", "--name", "pia", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    let node = b.serve(&[], &[("CARGO_TARGET_DIR", "/the/persons/target")]);
    b.sessions_over(1);
    // it ended with nothing to wake it: its worktree goes, its work kept on its branch
    let started = Instant::now();
    while b.ok(&["habitat", "pia"]).contains(", worktree ") {
        assert!(started.elapsed() < Duration::from_secs(30), "the worktree was not taken back");
        std::thread::sleep(Duration::from_millis(100));
    }
    let said = stop(node);
    assert!(said.contains("pia has a worktree of its own, on branch ekip/pia-"), "{said}");
    let shown = b.ok(&["habitat", "pia"]);
    let branch = shown.lines().nth(1).and_then(|l| l.strip_prefix("branch ")).unwrap_or_else(|| panic!("{shown}")).split(',').next().unwrap().to_string();
    assert!(branch.starts_with("ekip/pia-"), "{shown}");
    let probe = git(&b.dir, &["show", &format!("{branch}:probe.json")]);
    assert!(probe.contains("\"ok\":true"), "{probe}");
}
