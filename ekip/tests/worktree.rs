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
use kernel::worktree::{Record, Worktrees};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A git call in a test repository, with nothing of the person's own git setup that signs or
/// runs hooks.
fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let out = common::plain::command("git")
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

/// The swarm's folder made a repository with one commit.
fn make_repo(dir: &Path, files: &[(&str, &str)]) {
    git(dir, &["init", "--quiet", "--initial-branch=main"]).unwrap();
    std::fs::write(dir.join("README.md"), "a project\n").unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    git(dir, &["add", "--all", ":!.ekip"]).unwrap();
    git(dir, &["commit", "--quiet", "-m", "first"]).unwrap();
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

/// A node over a swarm in a fresh repository, at most `running` sessions at once.
fn in_repo(name: &str, entries: &[(&str, Spec)], running: usize, files: &[(&str, &str)]) -> Bench {
    let files: Vec<(String, String)> = files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    bench_tuned(
        name,
        Profile::Open,
        &bodies(entries),
        |_| None,
        move |k| {
            let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            make_repo(k.store.dir.parent().unwrap(), &refs);
        },
        |o| o.wake.max_running = running,
    )
}

fn records(b: &Bench) -> BTreeMap<String, Record> {
    Worktrees::read(&b.cli.store.state)
}

fn said(b: &Bench) -> Vec<String> {
    b.notes().into_iter().filter_map(|n| if let Note::Worktree { agent, what } = n { Some(format!("{agent} {what}")) } else { None }).collect()
}

/// What a prober wrote of its attempts in the folder it works in.
fn report(at: &Path, again: bool) -> Vec<(bool, String)> {
    let text = std::fs::read_to_string(at.join(if again { "probe-again.json" } else { "probe.json" })).unwrap_or_else(|e| panic!("no report in {}: {e}", at.display()));
    let all: Vec<Value> = serde_json::from_str(&text).unwrap();
    all.iter().map(|r| (r["ok"].as_bool().unwrap(), r["said"].as_str().unwrap_or_default().to_string())).collect()
}

fn seed(v: Value) -> String {
    v.to_string()
}

const COMMIT: [&str; 13] = ["git", "-c", "user.name=agent", "-c", "user.email=agent@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "agent work"];

/// Wait, turning the node, until `done`.
fn turn_until(b: &Bench, what: &str, mut done: impl FnMut() -> bool) {
    until(what, || {
        b.advance(50);
        done()
    });
}

#[test]
fn two_writers_get_their_own_worktree_and_branch_and_neither_sees_the_others_work() {
    let b = in_repo("wt-two", &[("w", writer(prober()))], 8, &[]);
    let one = b.spawn("one", "w", &seed(json!({ "try": [{ "write": "one.txt" }], "again": true })));
    let two = b.spawn("two", "w", &seed(json!({ "try": [{ "write": "two.txt" }], "again": true })));
    b.run(2);
    let all = records(&b);
    let (r1, r2) = (&all[&one.id], &all[&two.id]);
    assert!(r1.branch.starts_with("ekip/one-") && r2.branch.starts_with("ekip/two-"), "{r1:?} {r2:?}");
    assert_ne!(r1.branch, r2.branch);
    let (p1, p2) = (r1.path.clone().unwrap(), r2.path.clone().unwrap());
    assert_ne!(p1, p2);
    assert!(p1.join("one.txt").exists() && !p1.join("two.txt").exists());
    assert!(p2.join("two.txt").exists() && !p2.join("one.txt").exists());
    // the person's checkout is not where they write, and the worktrees are not in it
    assert!(!b.dir.join("one.txt").exists() && !b.dir.join("two.txt").exists());
    let project = std::fs::canonicalize(&b.dir).unwrap();
    assert!(!p1.starts_with(&project) && p1.starts_with(std::fs::canonicalize(&b.cli.store.state).unwrap()));
    assert_eq!(git(&b.dir, &["branch", "--show-current"]).unwrap(), "main");
    let lines = said(&b);
    assert!(lines.iter().any(|l| l.starts_with("one has a worktree of its own, on branch ekip/one-")), "{lines:?}");
}

#[test]
fn an_open_agent_whose_body_does_not_write_works_in_the_project() {
    let reader = Spec { habitat: Some(Profile::Open), ..prober() };
    let b = in_repo("wt-reader", &[("r", reader)], 8, &[]);
    b.spawn("rea", "r", &seed(json!({ "try": [{ "write": "here.txt" }] })));
    b.run(1);
    assert!(b.dir.join("here.txt").exists());
    assert!(records(&b).is_empty());
}

#[test]
fn an_agent_gets_its_worktree_and_its_commits_back_at_its_next_wake() {
    let b = in_repo("wt-again", &[("w", writer(prober()))], 8, &[]);
    let first = json!([{ "write": "a.txt" }, { "run": ["git", "add", "a.txt"] }, { "run": COMMIT }]);
    let then = json!([{ "read": "a.txt" }, { "run": ["git", "log", "--format=%s"], "find": "agent work" }, { "run": ["git", "branch", "--show-current"], "find": "ekip/ann-" }]);
    let agent = b.spawn("ann", "w", &seed(json!({ "try": first, "again": true, "then": then })));
    b.run(1);
    let before = records(&b)[&agent.id].clone();
    let at = before.path.clone().unwrap();
    assert!(report(&at, false).iter().all(|(ok, _)| *ok), "{:?}", report(&at, false));
    b.mention(&agent);
    b.run(2);
    let after = records(&b)[&agent.id].clone();
    assert_eq!((after.branch.clone(), after.path.clone()), (before.branch.clone(), Some(at.clone())));
    assert!(report(&at, true).iter().all(|(ok, _)| *ok), "{:?}", report(&at, true));
}

#[test]
fn at_the_cap_an_idle_worktree_is_taken_back_and_its_uncommitted_file_comes_back_from_its_branch() {
    let b = in_repo("wt-cap", &[("w", writer(prober()))], 1, &[]);
    let x = b.spawn("xen", "w", &seed(json!({ "try": [{ "write": "x-draft.txt" }], "again": true, "then": [{ "read": "x-draft.txt" }] })));
    b.run(1);
    let at = records(&b)[&x.id].path.clone().unwrap();
    assert!(at.join("x-draft.txt").exists());
    // a second writer, with one session at a time: x has none, and its worktree goes
    b.spawn("yan", "w", &seed(json!({ "try": [{ "write": "y.txt" }], "again": true })));
    b.run(2);
    let rx = records(&b)[&x.id].clone();
    assert_eq!(rx.path, None, "x's worktree was taken back");
    assert!(!at.exists());
    assert_eq!(records(&b).values().filter(|r| r.path.is_some()).count(), 1);
    // what x had not committed is on its branch, in a commit the node says is its own
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    assert!(git(&repo, &["show", &format!("{}:x-draft.txt", rx.branch)]).is_ok());
    assert!(git(&repo, &["log", "-1", "--format=%an %s", &rx.branch]).unwrap().starts_with("ekip ekip: work left uncommitted"));
    let lines = said(&b);
    assert!(lines.iter().any(|l| l.contains("taken back for another agent")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("the node committed them on branch")), "{lines:?}");
    // its next wake: the worktree again, from the branch, with the file
    b.mention(&x);
    b.run(3);
    let back = records(&b)[&x.id].path.clone().expect("x has its worktree again");
    assert!(report(&back, true).iter().all(|(ok, _)| *ok), "{:?}", report(&back, true));
}

#[test]
fn undoing_an_agent_removes_its_worktree_and_keeps_a_branch_with_commits() {
    let b = in_repo("wt-undo", &[("w", writer(prober())), ("quiet", writer(Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), "idle".to_string()], BTreeMap::new())))], 8, &[]);
    let u = b.spawn("uma", "w", &seed(json!({ "try": [{ "write": "u.txt" }, { "run": ["git", "add", "u.txt"] }, { "run": COMMIT }], "again": true })));
    b.run(1);
    let ru = records(&b)[&u.id].clone();
    b.ada().undo(&u.id).unwrap();
    turn_until(&b, "the undone agent's worktree to go", || !records(&b).contains_key(&u.id));
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    assert!(!ru.path.unwrap().exists());
    assert!(git(&repo, &["show", &format!("{}:u.txt", ru.branch)]).is_ok(), "the branch with commits stays");
    // an agent that ends with nothing to wake it and wrote nothing: no worktree, no branch
    let q = b.spawn("qed", "quiet", "x");
    b.run(2);
    let rq = records(&b)[&q.id].clone();
    assert_eq!((rq.path.clone(), rq.base.clone()), (None, None), "{rq:?}");
    assert!(git(&repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", rq.branch)]).is_err());
}

#[test]
fn undoing_an_agent_whose_empty_branch_was_already_removed_does_not_say_it_is_left() {
    let quiet = writer(Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), "idle".to_string()], BTreeMap::new()));
    let b = in_repo("wt-undo-gone", &[("quiet", quiet)], 8, &[]);
    // it ends with nothing to wake it and wrote nothing: its worktree and its branch go
    let q = b.spawn("qed", "quiet", "x");
    b.run(1);
    let rq = records(&b)[&q.id].clone();
    assert_eq!((rq.path.clone(), rq.base.clone()), (None, None), "{rq:?}");
    b.ada().undo(&q.id).unwrap();
    turn_until(&b, "the undone agent's record to go", || !records(&b).contains_key(&q.id));
    let lines: Vec<String> = said(&b);
    assert!(lines.iter().any(|l| l.ends_with(&format!(" it had no worktree by then; branch {} is gone", rq.branch))), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("is left as it is")), "{lines:?}");
}

#[test]
fn undoing_an_agent_whose_worktree_was_taken_back_does_not_say_it_was_removed() {
    let b = in_repo("wt-undo-taken", &[("w", writer(prober()))], 1, &[]);
    let x = b.spawn("xen", "w", &seed(json!({ "try": [{ "write": "x.txt" }, { "run": ["git", "add", "x.txt"] }, { "run": COMMIT }], "again": true })));
    b.run(1);
    // one session at a time: a second writer takes x's worktree back
    b.spawn("yan", "w", &seed(json!({ "try": [{ "write": "y.txt" }], "again": true })));
    b.run(2);
    let rx = records(&b)[&x.id].clone();
    assert_eq!(rx.path, None, "x's worktree was taken back");
    b.ada().undo(&x.id).unwrap();
    turn_until(&b, "the undone agent's record to go", || !records(&b).contains_key(&x.id));
    // an undone agent is still named by its label, not by a run of hex
    let lines: Vec<String> = said(&b);
    assert!(lines.contains(&format!("xen it had no worktree by then; branch {} keeps its work", rx.branch)), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("removed, as its agent was undone")), "{lines:?}");
}

#[test]
fn worktrees_left_by_a_node_that_died_are_kept_on_their_branches_and_removed_at_start() {
    let leftover = std::sync::Mutex::new(Vec::new());
    let b = bench_tuned(
        "wt-dead",
        Profile::Open,
        &bodies(&[("w", writer(prober()))]),
        |_| None,
        |k| {
            let repo = k.store.dir.parent().unwrap().to_path_buf();
            make_repo(&repo, &[]);
            let repo = std::fs::canonicalize(&repo).unwrap();
            let root = k.store.state.join("worktrees");
            std::fs::create_dir_all(&root).unwrap();
            let root = std::fs::canonicalize(&root).unwrap();
            let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
            // one the node recorded, and one it made and did not get to record
            let (dead, ghost) = (root.join("0123456789abcdef"), root.join("fedcba9876543210"));
            git(&repo, &["worktree", "add", "--quiet", "-b", "ekip/dead-0000", &dead.display().to_string(), "HEAD"]).unwrap();
            git(&repo, &["worktree", "add", "--quiet", "-b", "ekip/ghost-0000", &ghost.display().to_string(), "HEAD"]).unwrap();
            std::fs::write(dead.join("dead.txt"), "unsaved").unwrap();
            std::fs::write(ghost.join("ghost.txt"), "unsaved").unwrap();
            let record = Record { repo: repo.clone(), branch: "ekip/dead-0000".into(), base: Some(head), path: Some(dead.clone()), used: 1, kept: Vec::new(), saved: None };
            std::fs::write(k.store.state.join("worktrees.json"), serde_json::to_vec(&BTreeMap::from([("0123456789abcdef0000".to_string(), record)])).unwrap()).unwrap();
            *leftover.lock().unwrap() = vec![dead, ghost];
        },
        |_| (),
    );
    let lines = said(&b);
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    for path in leftover.lock().unwrap().iter() {
        assert!(!path.exists(), "{} is still there: {lines:?}", path.display());
    }
    assert!(git(&repo, &["show", "ekip/dead-0000:dead.txt"]).is_ok());
    // one no record names: no branch is taken as an agent's, its work goes on one of its own
    let kept = git(&repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads/ekip/left-fedcba9876543210-kept-*"]).unwrap();
    assert!(git(&repo, &["show", &format!("{kept}:ghost.txt")]).is_ok(), "{kept:?}");
    assert_eq!(git(&repo, &["rev-parse", "ekip/ghost-0000"]).unwrap(), git(&repo, &["rev-parse", "main"]).unwrap(), "the branch it had out did not move");
    assert!(lines.iter().filter(|l| l.contains("a node that stopped left it")).count() >= 2, "{lines:?}");
    assert_eq!(git(&repo, &["worktree", "list", "--porcelain"]).unwrap().matches("worktree ").count(), 1);
}

#[test]
fn a_worktree_left_with_no_record_by_a_repository_with_a_separate_git_folder_is_kept_and_removed() {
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

/// The lock file of an agent's branch.
fn ref_lock(b: &Bench, agent: &kernel::agent::Agent) -> PathBuf {
    let branch = records(b)[&agent.id].branch.clone();
    std::fs::canonicalize(&b.dir).unwrap().join(".git/refs/heads").join(format!("{branch}.lock"))
}

#[test]
fn a_held_git_lock_is_tried_again_then_said_and_the_node_goes_on() {
    let reader = Spec { habitat: Some(Profile::Open), ..prober() };
    let b = in_repo("wt-lock", &[("w", writer(prober())), ("r", reader)], 8, &[]);
    let x = b.spawn("xia", "w", &seed(json!({ "try": [{ "write": "x.txt" }], "again": true })));
    b.run(1);
    // the lock of its branch, which the node must move to keep what x left uncommitted
    let lock = ref_lock(&b, &x);
    std::fs::write(&lock, "").unwrap();
    b.ada().undo(&x.id).unwrap();
    let named = lock.display().to_string();
    turn_until(&b, "the node to say git is busy, and which file", || said(&b).iter().any(|l| l.contains("could not have its worktree removed") && l.contains("git is busy") && l.contains(&named)));
    // the node still runs sessions
    b.spawn("rob", "r", &seed(json!({ "try": [{ "write": "rob.txt" }] })));
    b.run(2);
    assert!(b.dir.join("rob.txt").exists());
    // the lock goes; the node tries again later, and the work is kept
    std::fs::remove_file(&lock).unwrap();
    b.advance(kernel::node::RELEASE_AGAIN_MS + 1);
    turn_until(&b, "the worktree to go once git is free", || !records(&b).contains_key(&x.id));
}

#[test]
fn a_lock_let_go_while_the_node_waits_is_not_said() {
    let b = in_repo("wt-lock-brief", &[("w", writer(prober()))], 8, &[]);
    let x = b.spawn("xio", "w", &seed(json!({ "try": [{ "write": "x.txt" }], "again": true })));
    b.run(1);
    let lock = ref_lock(&b, &x);
    std::fs::write(&lock, "").unwrap();
    let gone = lock.clone();
    let freer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        std::fs::remove_file(gone).unwrap();
    });
    b.ada().undo(&x.id).unwrap();
    turn_until(&b, "the worktree to go", || !records(&b).contains_key(&x.id));
    freer.join().unwrap();
    assert!(!said(&b).iter().any(|l| l.contains("git is busy")));
}

#[test]
fn outside_a_repository_writers_share_the_project_folder() {
    // the bench's folder is inside an ignored folder of this checkout, which counts as no repository
    let b = bench("wt-none", Profile::Open, &bodies(&[("w", writer(prober()))]));
    b.spawn("ana", "w", &seed(json!({ "try": [{ "write": "a.txt" }] })));
    b.spawn("bea", "w", &seed(json!({ "try": [{ "write": "b.txt" }] })));
    b.run(2);
    assert!(b.dir.join("a.txt").exists() && b.dir.join("b.txt").exists());
    assert!(records(&b).is_empty());
}

#[test]
fn a_rust_project_builds_in_a_folder_of_each_worktree_unless_told_not_to() {
    let printed = |v: &str| json!({ "run": ["sh", "-c", "printf '%s' \"$CARGO_TARGET_DIR\""], "find": v });
    let cargo = [("Cargo.toml", "[package]\nname = \"p\"\n")];
    let person_set = std::env::var_os("CARGO_TARGET_DIR").is_some();
    // what an earlier node left: the one folder it shared among all worktrees, and a worktree's
    // folder with no worktree now
    let b = bench_tuned("wt-target", Profile::Open, &bodies(&[("w", writer(prober()))]), |_| None, |k| {
        make_repo(k.store.dir.parent().unwrap(), &cargo);
        for stale in ["debug", "0123456789abcdef"] {
            std::fs::create_dir_all(k.store.state.join("target").join(stale).join("deps")).unwrap();
        }
        std::fs::write(k.store.state.join("target").join("CACHEDIR.TAG"), "").unwrap();
    }, |_| {});
    let targets = b.cli.store.state.join("target");
    assert_eq!(std::fs::read_dir(&targets).map(|d| d.count()).unwrap_or(0), 0, "an earlier node's builds go at the start");
    // each agent builds in its own folder, and while it runs the folder can be built in
    let builds = json!({ "run": ["sh", "-c", "mkdir -p \"$CARGO_TARGET_DIR/debug\" && printf '%s' \"$CARGO_TARGET_DIR\" > built-in.txt && printf ok"], "find": "ok" });
    let ari = b.spawn("ari", "w", &seed(json!({ "try": [printed(&targets.display().to_string()), builds.clone()] })));
    let bea = b.spawn("bea", "w", &seed(json!({ "try": [printed(&targets.display().to_string()), builds] })));
    b.run(2);
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    let mut seen = Vec::new();
    for a in [&ari, &bea] {
        // it ended with nothing armed: its worktree went, and its report is on its branch
        let branch = records(&b)[&a.id].branch.clone();
        let shown = git(&repo, &["show", &format!("{branch}:probe.json")]).unwrap();
        assert_eq!(shown.matches("\"ok\":true").count(), if person_set { 1 } else { 2 }, "{shown}");
        let built = git(&repo, &["show", &format!("{branch}:built-in.txt")]).unwrap();
        if !person_set {
            assert_eq!(Path::new(&built), targets.join(&a.id[..16]), "a folder of its worktree's, named as its worktree is");
            assert!(!Path::new(&built).exists(), "its builds went with its worktree");
        }
        seen.push(built);
    }
    assert!(person_set || seen[0] != seen[1], "never one folder for two worktrees: {seen:?}");

    // the entry names its own: left as it is
    let own = Spec { env: BTreeMap::from([("CARGO_TARGET_DIR".to_string(), "/its/own".to_string())]), ..writer(prober()) };
    let b = in_repo("wt-target-own", &[("w", own)], 8, &cargo);
    let a = b.spawn("ori", "w", &seed(json!({ "try": [printed("/its/own")] })));
    b.run(1);
    let branch = records(&b)[&a.id].branch.clone();
    assert!(git(&std::fs::canonicalize(&b.dir).unwrap(), &["show", &format!("{branch}:probe.json")]).unwrap().contains("\"ok\":true"));

    // the node told not to: nothing set
    let b = bench_tuned("wt-target-off", Profile::Open, &bodies(&[("w", writer(prober()))]), |_| None, |k| make_repo(k.store.dir.parent().unwrap(), &cargo), |o| o.shared_target = false);
    let a = b.spawn("uri", "w", &seed(json!({ "try": [{ "run": ["sh", "-c", "test -z \"$CARGO_TARGET_DIR\""] }] })));
    b.run(1);
    let branch = records(&b)[&a.id].branch.clone();
    let shown = git(&std::fs::canonicalize(&b.dir).unwrap(), &["show", &format!("{branch}:probe.json")]).unwrap();
    assert_eq!(shown.contains("\"ok\":true"), !person_set, "{shown}");
}

#[test]
fn a_rust_crate_in_a_subfolder_of_the_repository_builds_in_a_folder_of_its_worktree() {
    // checked with no CARGO_TARGET_DIR of the person's: run it so, as `env -u CARGO_TARGET_DIR`
    if std::env::var_os("CARGO_TARGET_DIR").is_some() {
        eprintln!("CARGO_TARGET_DIR is set: the node leaves the person's own, and there is nothing to check");
        return;
    }
    let b = in_repo("wt-target-sub", &[("w", writer(prober()))], 8, &[(".gitignore", "probe*.json\n")]);
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    std::fs::create_dir_all(repo.join("tool")).unwrap();
    std::fs::write(repo.join("tool/Cargo.toml"), "[package]\nname = \"tool\"\n").unwrap();
    git(&repo, &["add", "tool/Cargo.toml"]).unwrap();
    git(&repo, &["commit", "--quiet", "-m", "a crate in a subfolder"]).unwrap();
    let a = b.spawn("sub", "w", &seed(json!({ "try": [{ "run": ["sh", "-c", "printf '%s' \"$CARGO_TARGET_DIR\" > built-in.txt"] }] })));
    b.run(1);
    let branch = records(&b)[&a.id].branch.clone();
    let built = git(&repo, &["show", &format!("{branch}:built-in.txt")]).unwrap();
    assert_eq!(Path::new(&built), b.cli.store.state.join("target").join(&a.id[..16]), "{built:?}");
}

#[test]
fn a_sealed_body_that_says_it_writes_is_untouched() {
    let sealed = Spec { habitat: Some(Profile::Sealed), writes: true, ..prober() };
    let b = in_repo("wt-sealed", &[("s", sealed)], 8, &[]);
    let agent = b.spawn("sal", "s", &seed(json!({ "try": [{ "write": "s.txt" }] })));
    b.run(1);
    assert!(b.habitat(&agent).join("s.txt").exists());
    assert!(!b.dir.join("s.txt").exists());
    assert!(records(&b).is_empty());
    assert!(said(&b).is_empty());
}

#[test]
fn an_acp_agent_in_a_worktree_is_told_its_branch_and_to_commit_there() {
    let fake = Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), "worker".to_string()], ..Spec::default() };
    let b = in_repo("wt-acp", &[("f", writer(fake))], 8, &[]);
    let agent = b.spawn("fay", "f", "say you are ready");
    b.run(1);
    let record = records(&b)[&agent.id].clone();
    // what it wrote in its worktree: there while it has one, else on its branch
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    let read = |name: &str| match &record.path {
        Some(path) => std::fs::read_to_string(path.join(name)).unwrap(),
        None => git(&repo, &["show", &format!("{}:{name}", record.branch)]).unwrap(),
    };
    let prompt = read("prompt.txt");
    assert!(prompt.contains(&format!("on the branch {}", record.branch)), "{prompt}");
    assert!(prompt.contains("Commit your work on that branch") && prompt.contains("Other agents do not see your work until the branch is merged") && prompt.contains("may be committed on your branch by the node"), "{prompt}");
    let new: Value = serde_json::from_str(&read("session-new.json")).unwrap();
    let cwd = PathBuf::from(new["cwd"].as_str().unwrap());
    assert!(cwd.ends_with(&agent.id[..16]) && cwd.starts_with(std::fs::canonicalize(b.cli.store.state.join("worktrees")).unwrap()), "{cwd:?}");
}

#[test]
fn an_agent_whose_worktree_has_another_branch_out_is_told_so_at_its_next_wake() {
    let fake = Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), "worker".to_string()], ..Spec::default() };
    let b = in_repo("wt-left", &[("f", writer(fake))], 8, &[]);
    let agent = b.spawn("fen", "f", "say you are ready");
    b.run(1);
    let record = records(&b)[&agent.id].clone();
    let at = record.path.clone().expect("armed on mentions, it keeps its worktree");
    let prompt = || std::fs::read_to_string(at.join("prompt.txt")).unwrap();
    assert!(!prompt().contains("out now, not your branch"), "{}", prompt());
    // between its sessions, the worktree is left on another branch
    git(&at, &["switch", "--quiet", "-c", "elsewhere"]).unwrap();
    b.mention(&agent);
    b.run(2);
    let text = prompt();
    assert!(text.contains(&format!("on the branch {}", record.branch)), "{text}");
    assert!(text.contains(&format!("Your worktree has the branch elsewhere out now, not your branch {}", record.branch)), "{text}");
    let lines = said(&b);
    assert_eq!(lines.iter().filter(|l| l.as_str() == format!("fen has the branch elsewhere out in its worktree, not its own branch {}", record.branch)).count(), 1, "{lines:?}");
    // then on no branch at all
    git(&at, &["switch", "--quiet", "--detach"]).unwrap();
    let short = git(&at, &["rev-parse", "--short", "HEAD"]).unwrap();
    b.mention(&agent);
    b.run(3);
    let text = prompt();
    assert!(text.contains(&format!("Your worktree has a detached HEAD at {short} out now, not your branch {}", record.branch)), "{text}");
    // and back on its own: nothing is said
    git(&at, &["switch", "--quiet", &record.branch]).unwrap();
    b.mention(&agent);
    b.run(4);
    assert!(!prompt().contains("out now, not your branch"), "{}", prompt());
    // left on the other branch once more, the node says it again
    git(&at, &["switch", "--quiet", "elsewhere"]).unwrap();
    b.mention(&agent);
    b.run(5);
    let lines = said(&b);
    assert_eq!(lines.iter().filter(|l| l.as_str() == format!("fen has the branch elsewhere out in its worktree, not its own branch {}", record.branch)).count(), 2, "{lines:?}");
}

/// What the prober writes of itself is not the agent's work.
const IGNORE_REPORTS: (&str, &str) = (".gitignore", "probe*.json\n");

/// The branches of the repository whose name starts with this.
fn branches(repo: &Path, stem: &str) -> Vec<String> {
    git(repo, &["for-each-ref", "--format=%(refname:short)", &format!("refs/heads/{stem}*")]).unwrap().lines().map(String::from).filter(|l| !l.is_empty()).collect()
}

#[test]
fn a_worktree_that_cannot_be_taken_back_does_not_hold_back_another_writer() {
    let b = in_repo("wt-stuck", &[("w", writer(prober()))], 1, &[]);
    let x = b.spawn("xen", "w", &seed(json!({ "try": [{ "write": "x-draft.txt" }], "again": true })));
    b.run(1);
    // x's branch cannot be moved: what x left uncommitted cannot be kept, so its worktree stays
    let lock = ref_lock(&b, &x);
    std::fs::write(&lock, "").unwrap();
    let y = b.spawn("yan", "w", &seed(json!({ "try": [{ "write": "y.txt" }], "again": true })));
    b.run(2);
    let all = records(&b);
    let at = all[&y.id].path.clone().expect("y has its worktree, past the cap");
    assert!(report(&at, false).iter().all(|(ok, _)| *ok), "y's session ran");
    assert!(all[&x.id].path.as_ref().is_some_and(|p| p.join("x-draft.txt").exists()), "x keeps its worktree and its work");
    let lines = said(&b);
    let named = lock.display().to_string();
    assert_eq!(lines.iter().filter(|l| l.starts_with("xen could not have its worktree taken back") && l.contains(&named)).count(), 1, "{lines:?}");
    std::fs::remove_file(&lock).unwrap();
}

#[test]
fn a_lock_left_in_a_worktree_by_a_stopped_command_does_not_stop_it_being_taken_back() {
    let b = in_repo("wt-index-lock", &[("w", writer(prober()))], 1, &[]);
    let x = b.spawn("xan", "w", &seed(json!({ "try": [{ "write": "x-draft.txt" }], "again": true })));
    b.run(1);
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    std::fs::write(repo.join(".git/worktrees").join(&x.id[..16]).join("index.lock"), "").unwrap();
    b.spawn("yon", "w", &seed(json!({ "try": [{ "write": "y.txt" }], "again": true })));
    b.run(2);
    let rx = records(&b)[&x.id].clone();
    assert_eq!(rx.path, None, "{:?}", said(&b));
    assert!(git(&repo, &["show", &format!("{}:x-draft.txt", rx.branch)]).is_ok());
}

#[test]
fn work_on_a_detached_head_is_kept_on_a_branch_of_its_own() {
    let b = in_repo("wt-detached", &[("w", writer(prober()))], 8, &[IGNORE_REPORTS]);
    let commit = |file: &str| vec![json!({ "run": ["git", "checkout", "--quiet", "--detach"] }), json!({ "write": file }), json!({ "run": ["git", "add", file] }), json!({ "run": COMMIT })];
    // one leaves its tree clean, the other leaves a file not committed as well
    let clean = b.spawn("cal", "w", &seed(json!({ "try": commit("a.txt") })));
    let mut more = commit("c.txt");
    more.push(json!({ "write": "b.txt" }));
    let dirty = b.spawn("dot", "w", &seed(json!({ "try": more })));
    b.run(2);
    turn_until(&b, "both worktrees to go", || records(&b).values().all(|r| r.path.is_none()));
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    let lines = said(&b);
    for (agent, files) in [(&clean, vec!["a.txt"]), (&dirty, vec!["c.txt", "b.txt"])] {
        let record = records(&b)[&agent.id].clone();
        let kept = branches(&repo, &format!("{}-kept-", record.branch));
        assert_eq!(kept.len(), 1, "{lines:?}");
        assert_eq!(record.kept, kept);
        for file in files {
            assert!(git(&repo, &["show", &format!("{}:{file}", kept[0])]).is_ok(), "{file} on {}", kept[0]);
        }
        assert!(lines.iter().any(|l| l.contains("had a detached HEAD") && l.contains(&kept[0])), "{lines:?}");
        // the agent's own branch had nothing: it went, and says so
        assert!(!lines.iter().any(|l| l.contains(&format!("branch {} keeps its work", record.branch))), "{lines:?}");
    }
}

#[test]
fn the_node_never_commits_on_a_branch_that_is_not_the_agents() {
    let b = bench_tuned(
        "wt-other-branch",
        Profile::Open,
        &bodies(&[("w", writer(prober()))]),
        |_| None,
        |k| {
            let repo = k.store.dir.parent().unwrap();
            make_repo(repo, &[IGNORE_REPORTS]);
            git(repo, &["branch", "feature"]).unwrap();
        },
        |_| (),
    );
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    let before = git(&repo, &["rev-parse", "feature"]).unwrap();
    let f = b.spawn("fay", "w", &seed(json!({ "try": [{ "run": ["git", "checkout", "--quiet", "feature"] }, { "write": "f.txt" }] })));
    b.run(1);
    turn_until(&b, "the worktree to go", || records(&b)[&f.id].path.is_none());
    assert_eq!(git(&repo, &["rev-parse", "feature"]).unwrap(), before, "the person's branch did not move");
    let record = records(&b)[&f.id].clone();
    let kept = branches(&repo, &format!("{}-kept-", record.branch));
    assert_eq!(kept.len(), 1, "{:?}", said(&b));
    assert!(git(&repo, &["show", &format!("{}:f.txt", kept[0])]).is_ok());
    let lines = said(&b);
    assert!(lines.iter().any(|l| l.contains("had branch feature out") && l.contains(&kept[0])), "{lines:?}");
}

#[test]
fn a_branch_that_cannot_be_deleted_is_kept_and_the_record_follows_the_worktree() {
    let b = in_repo("wt-late", &[("w", writer(prober()))], 8, &[IGNORE_REPORTS]);
    // it writes nothing, and holds the lock of its own branch: the branch cannot go
    let hold = json!({ "run": ["sh", "-c", "touch \"$(git rev-parse --git-common-dir)/refs/heads/$(git branch --show-current).lock\""] });
    let l = b.spawn("lea", "w", &seed(json!({ "try": [hold] })));
    b.run(1);
    turn_until(&b, "the worktree to go", || records(&b)[&l.id].path.is_none());
    let record = records(&b)[&l.id].clone();
    let lines = said(&b);
    assert!(lines.iter().any(|l| l.contains(&format!("branch {} had nothing on it, and is kept", record.branch))), "{lines:?}");
    // the lock goes; its next wake makes its worktree again, on the same branch
    let lock = ref_lock(&b, &l);
    std::fs::remove_file(&lock).unwrap();
    b.mention(&l);
    b.run(2);
    assert_eq!(records(&b)[&l.id].branch, record.branch);
}

#[test]
fn a_change_that_git_does_not_commit_is_no_failure() {
    let b = bench_tuned(
        "wt-submodule",
        Profile::Open,
        &bodies(&[("w", writer(prober()))]),
        |_| None,
        |k| {
            let repo = k.store.dir.parent().unwrap().to_path_buf();
            let source = repo.with_file_name(format!("{}-sub", repo.file_name().unwrap().to_string_lossy()));
            std::fs::create_dir_all(&source).unwrap();
            make_repo(&source, &[("s.txt", "in the submodule\n")]);
            make_repo(&repo, &[IGNORE_REPORTS]);
            git(&repo, &["-c", "protocol.file.allow=always", "submodule", "add", "--quiet", &source.display().to_string(), "sub"]).unwrap();
            git(&repo, &["commit", "--quiet", "-m", "a submodule"]).unwrap();
        },
        |_| (),
    );
    let s = b.spawn("sam", "w", &seed(json!({ "try": [{ "run": ["git", "-c", "protocol.file.allow=always", "submodule", "update", "--quiet", "--init"] }, { "write": "sub/s.txt" }] })));
    b.run(1);
    turn_until(&b, "the worktree to go", || records(&b)[&s.id].path.is_none());
    let lines = said(&b);
    assert!(!lines.iter().any(|l| l.contains("could not")), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("the node committed them")), "{lines:?}");
}

#[test]
fn a_worktree_that_could_not_go_when_its_agent_ended_unarmed_is_tried_again() {
    let b = in_repo("wt-unarmed-again", &[("w", writer(prober()))], 8, &[]);
    // it leaves work not committed, holds the lock of its own branch, and arms nothing
    let hold = "touch \"$(git rev-parse --path-format=absolute --git-common-dir)/refs/heads/$(git branch --show-current).lock\"";
    let x = b.spawn("ula", "w", &seed(json!({ "try": [{ "write": "u.txt" }, { "run": ["sh", "-c", hold] }] })));
    turn_until(&b, "the node to say it could not remove the worktree", || said(&b).iter().any(|l| l.contains("could not have its worktree removed")));
    assert!(records(&b)[&x.id].path.is_some());
    // the lock goes; the node tries again later, with no wake of the agent, and the work is kept
    std::fs::remove_file(ref_lock(&b, &x)).unwrap();
    b.advance(kernel::node::RELEASE_AGAIN_MS + 1);
    turn_until(&b, "the worktree to go once git is free", || records(&b)[&x.id].path.is_none());
    let repo = std::fs::canonicalize(&b.dir).unwrap();
    assert!(git(&repo, &["show", &format!("{}:u.txt", records(&b)[&x.id].branch)]).is_ok());
    assert!(said(&b).iter().any(|l| l.contains("removed, as its agent ended with nothing to wake it")), "{:?}", said(&b));
}

/// Started from a git hook or a rebase, the tests, the node in them and its agents do nothing to
/// the repository they were started from.
#[test]
fn a_node_in_a_test_leaves_the_repository_the_tests_were_started_from() {
    common::plain::from_a_hook("node", "an_agent_gets_its_worktree_and_its_commits_back_at_its_next_wake");
}
