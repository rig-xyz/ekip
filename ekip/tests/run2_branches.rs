//! Run 2, item 2, through the binary: the spawner of a child that was capped mid-work is told,
//! at its next wake, the child's branch and whether the node committed what the child left;
//! `inspect` with scope `agents` lists the branch; a swarm with no worktree says neither.
//! Scripted and shell bodies, throwaway repositories.
#![cfg(target_os = "macos")]

#[path = "common/plain.rs"]
mod plain;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("run2br-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { base, dir, state }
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
        String::from_utf8_lossy(&out.stdout).to_string()
    }
    fn serve(&self) -> Node {
        let args = ["serve", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0", "--grace", "500", "--no-shared-target"];
        let err = std::fs::File::create(self.base.join("serve-stderr.txt")).unwrap();
        let mut child = self.command(&args).stdout(Stdio::piped()).stderr(err).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("serving http://127.0.0.1:"), "{line}");
        Node(child)
    }
    /// The bodies of the events on the board with this tag, written by this agent, oldest first.
    fn tagged(&self, tag: &str, by: &str) -> Vec<Value> {
        self.ok(&["query", "--in", "board", "--tag", tag, "--by", by, "--as", "ada"])
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v["event"]["body"].as_str().and_then(|b| serde_json::from_str(b).ok()))
            .collect()
    }
    fn until<T>(&self, what: &str, mut found: impl FnMut() -> Option<T>) -> T {
        let started = Instant::now();
        loop {
            if let Some(t) = found() {
                return t;
            }
            let said = std::fs::read_to_string(self.base.join("serve-stderr.txt")).unwrap_or_default();
            assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for {what}: {said}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A node, ended when the test ends, whether it passed or not.
struct Node(Child);

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = plain::command("git").arg("-C").arg(dir).args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn make_repo(dir: &Path) {
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(dir.join("README.md"), "a project\n").unwrap();
    git(dir, &["add", "--all", ":!.ekip"]);
    git(dir, &["commit", "--quiet", "-m", "first"]);
}

/// A swarm with a lead on a body that does not write, which calls `inspect` at every wake,
/// and a worker it spawned on `body`. The lead's identity.
fn swarm(b: &Bench, lead: &str, body: &[&str]) -> String {
    let scripted = env!("CARGO_BIN_EXE_scripted");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "lead", lead, "--", scripted, "caller"]);
    let mut args = vec!["body", "w"];
    args.extend_from_slice(body);
    b.ok(&args);
    let seed = json!({ "calls": [{ "tool": "inspect", "args": { "scope": "agents" } }] }).to_string();
    let made: Value = serde_json::from_str(b.ok(&["spawn", "--seed", &seed, "--body", "lead", "--name", "lead", "--grant", "read:board", "--grant", "write:board", "--grant", "spawn", "--as", "ada"]).trim()).unwrap();
    // the worker, spawned by the lead: it writes a file in its worktree, commits nothing, and
    // is still running at its cap
    b.ok(&["spawn", "--seed", "x", "--body", "w", "--label", "half", "--name", "kid", "--as", "lead"]);
    made["key"].as_str().unwrap_or_else(|| panic!("{made}")).to_string()
}

const HALF: &str = "echo half done > half.txt; sleep 30";

#[test]
fn a_child_capped_mid_work_is_named_to_its_spawner_with_its_branch_and_inspect_lists_it() {
    let b = Bench::new("capped");
    make_repo(&b.dir);
    let lead = swarm(&b, "--open", &["--open", "--writes", "--ms", "1500", "--", "/bin/sh", "-c", HALF]);
    let _node = b.serve();
    // the lead is woken by its child's capped session, and says what its digest held
    let failed = b.until("the lead's wake on its child's cap", || b.tagged("failed-children", &lead).pop());
    let child = &failed[0];
    assert_eq!(child["how"], "capped", "{failed}");
    let branch = child["branch"].as_str().unwrap_or_else(|| panic!("no branch: {failed}")).to_string();
    assert!(branch.starts_with("ekip/half-"), "{failed}");
    // it ended with nothing to wake it: the node took its worktree back and committed what it
    // left on its own branch, and the note says which commit
    assert_eq!(child["worktree"], false, "{failed}");
    let saved = child["saved"].as_str().unwrap_or_else(|| panic!("nothing saved: {failed}"));
    assert_eq!(git(&b.dir, &["show", &format!("{saved}:half.txt")]), "half done");
    assert_eq!(git(&b.dir, &["rev-parse", &format!("refs/heads/{branch}")]), saved);
    // the words a harness reads say it too
    let digest: kernel::lens::ChildFailed = serde_json::from_value(child.clone()).unwrap();
    let text = kernel::prompt::child_failed_line(&digest);
    assert!(text.contains(&format!("Its branch is {branch}; the node committed there what it left not committed, as commit {saved}.")), "{text}");
    // inspect, at that same wake, lists the child with its branch
    let called = b.tagged("called", &lead);
    let agents = called.last().and_then(|c| c[0]["value"]["agents"].as_array().cloned()).unwrap_or_else(|| panic!("{called:?}"));
    let row = agents.iter().find(|a| a["label"] == "half").unwrap_or_else(|| panic!("{agents:?}"));
    assert_eq!(row["branch"], branch, "{row}");
    // the lead itself writes nothing, and has no branch
    let lead_row = agents.iter().find(|a| a["key"] == lead.as_str()).unwrap_or_else(|| panic!("{agents:?}"));
    assert!(lead_row.get("branch").is_none(), "{lead_row}");
}

#[test]
fn a_sealed_swarm_says_no_branch() {
    // sealed bodies, in a repository, and a child capped the same way: the note and inspect
    // are as they were before
    let b = Bench::new("sealed");
    make_repo(&b.dir);
    let lead = swarm(&b, "--sealed", &["--sealed", "--ms", "1500", "--", "/bin/sh", "-c", "sleep 30"]);
    let _node = b.serve();
    let failed = b.until("the lead's wake on its child's cap", || b.tagged("failed-children", &lead).pop());
    let child = failed[0].as_object().unwrap();
    let mut keys: Vec<&str> = child.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["agent", "body", "how", "key", "label", "wake"], "{failed}");
    let digest: kernel::lens::ChildFailed = serde_json::from_value(failed[0].clone()).unwrap();
    assert!(!kernel::prompt::child_failed_line(&digest).contains("branch"));
    let called = b.tagged("called", &lead);
    let agents = called.last().and_then(|c| c[0]["value"]["agents"].as_array().cloned()).unwrap_or_else(|| panic!("{called:?}"));
    assert!(agents.iter().all(|a| a.get("branch").is_none() && a.get("kept").is_none()), "{agents:?}");
}

#[test]
fn a_child_that_left_nothing_is_named_with_no_branch_once_its_empty_branch_is_gone() {
    // capped before it wrote anything: its worktree goes, and its branch, with nothing on it,
    // goes too. Neither the note nor inspect names a branch that is not there
    let b = Bench::new("empty");
    make_repo(&b.dir);
    let lead = swarm(&b, "--open", &["--open", "--writes", "--ms", "1500", "--", "/bin/sh", "-c", "sleep 30"]);
    let _node = b.serve();
    let failed = b.until("the lead's wake on its child's cap", || b.tagged("failed-children", &lead).pop());
    let child = &failed[0];
    assert_eq!(child["how"], "capped", "{failed}");
    assert!(child.get("branch").is_none() && child.get("saved").is_none(), "{failed}");
    assert_eq!(git(&b.dir, &["branch", "--list", "ekip/half-*"]), "", "the empty branch is gone");
    let digest: kernel::lens::ChildFailed = serde_json::from_value(child.clone()).unwrap();
    assert!(!kernel::prompt::child_failed_line(&digest).contains("branch"));
    let called = b.tagged("called", &lead);
    let agents = called.last().and_then(|c| c[0]["value"]["agents"].as_array().cloned()).unwrap_or_else(|| panic!("{called:?}"));
    assert!(agents.iter().all(|a| a.get("branch").is_none()), "{agents:?}");
}

/// A worktree made by the node for `agent` in a fresh repository, its records' folder, and the
/// records' file with `saved` set to a commit that is on no branch: as a release whose worktree
/// could not be removed would have left it.
fn stale(name: &str) -> (PathBuf, PathBuf, String, String) {
    let b = Bench::new(name);
    make_repo(&b.dir);
    let agent = "a".repeat(64);
    let mut w = kernel::worktree::Worktrees::load(&b.state);
    w.ensure(&agent, "stale", &b.dir, 4, &Default::default(), 1).unwrap();
    // a commit on no branch
    let tree = git(&b.dir, &["rev-parse", "HEAD^{tree}"]);
    let orphan = git(&b.dir, &["commit-tree", &tree, "-m", "orphan"]);
    let file = b.state.join("worktrees.json");
    let mut records: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    records[&agent]["saved"] = json!(orphan);
    std::fs::write(&file, serde_json::to_vec(&records).unwrap()).unwrap();
    (b.dir, b.state, agent, orphan)
}

#[test]
fn a_worktree_used_again_forgets_the_commit_of_an_earlier_release() {
    let (dir, state, agent, _) = stale("stale-ensure");
    let mut w = kernel::worktree::Worktrees::load(&state);
    w.ensure(&agent, "stale", &dir, 4, &Default::default(), 2).unwrap();
    assert_eq!(w.record(&agent).unwrap().saved, None);
}

#[test]
fn a_release_that_commits_nothing_names_no_commit() {
    let (_, state, agent, orphan) = stale("stale-keep");
    let mut w = kernel::worktree::Worktrees::load(&state);
    assert_eq!(w.record(&agent).unwrap().saved.as_deref(), Some(orphan.as_str()));
    w.release(&agent, "removed for the test", false).unwrap();
    assert_eq!(kernel::worktree::Worktrees::read(&state)[&agent].saved, None);
}
