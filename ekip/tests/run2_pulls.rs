//! Run 2, item 1: what `ekip up` writes so that a worker owns its pull request until it is
//! merged. On an open swarm in a repository with a GitHub remote and `gh` installed: the guide
//! in `work`, named in the orchestrator's seed. Sealed, with no `gh`, or with no GitHub
//! remote: neither. Stand-in harnesses and a stand-in `gh` that is never run.
#![cfg(target_os = "macos")]

#[path = "common/plain.rs"]
mod plain;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Bench {
    dir: PathBuf,
    state: PathBuf,
    base: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        Bench::at(name, "swarm")
    }
    /// The swarm's folder at `under`, inside the test's own folder.
    fn at(name: &str, under: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("run2pr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join(under), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state, base }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = plain::command(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS").env_remove("EKIP_LOGIN_URL");
        command
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {said}");
        String::from_utf8_lossy(&out.stdout).to_string()
    }
    /// Claude Code, its adapter and node as files where `up` looks for them, and `gh` when
    /// asked: enough to write entries, not to run anything. The `PATH` and the tools folder.
    fn harnesses(&self, gh: bool) -> (String, PathBuf) {
        let tools = self.base.join("tools");
        let entry = tools.join("node_modules").join("@agentclientprotocol").join("claude-agent-acp").join("dist");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("index.js"), "").unwrap();
        let bin = self.base.join("prefix").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(self.base.join("prefix").join("etc")).unwrap();
        let mut programs = vec!["claude", "node"];
        if gh {
            programs.push("gh");
        }
        for program in programs {
            let path = bin.join(program);
            // a stand-in that is never to be run: it leaves a mark if it is
            std::fs::write(&path, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", self.base.join(format!("ran-{program}")).display())).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (format!("{}:/usr/bin:/bin", bin.display()), tools)
    }
    fn up(&self, args: &[&str], gh: bool) -> String {
        let mut all = vec!["--no-tidy"];
        all.extend_from_slice(args);
        self.up_flags(&all, gh)
    }
    fn up_flags(&self, args: &[&str], gh: bool) -> String {
        let (path, tools) = self.harnesses(gh);
        let mut all = vec!["up", "--make", "--as", "ada"];
        all.extend_from_slice(args);
        let out = self.command(&all).env("PATH", &path).env("EKIP_TOOLS", &tools).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert!(!self.base.join("ran-gh").exists(), "gh was run: {said}");
        said
    }
    /// The events in `work` tagged `pulls`.
    fn guides(&self) -> Vec<Value> {
        self.ok(&["query", "--in", "work", "--tag", "pulls", "--as", "ada"]).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v.get("event").is_some()).collect()
    }
    fn seed(&self) -> String {
        self.ok(&["digest", "orchestrator"])
    }
    fn seed_body(&self) -> String {
        let digest: Value = serde_json::from_str(self.ok(&["digest", "orchestrator", "--json"]).trim()).unwrap();
        digest["seed"]["body"].as_str().unwrap().to_string()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = plain::command("git").arg("-C").arg(dir).args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with one commit, and a remote at `remote` when one is given. Nothing is fetched.
fn repo(dir: &Path, remote: Option<&str>) {
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(dir.join("README.md"), "a project\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "--quiet", "-m", "first"]);
    if let Some(remote) = remote {
        git(dir, &["remote", "add", "origin", remote]);
    }
}

/// What the seed says of pull requests, and the placeholders that are never left in it.
const PULLS_SAID: &str = "2. On a goal: fetch event ";
const PLACEHOLDERS: [&str; 6] = ["{pulls", "{work", "{main", "{project", "{access", "{reconfigure"];

#[test]
fn an_open_swarm_on_github_gets_the_guide_and_its_seed_names_it() {
    let b = Bench::new("open");
    repo(&b.dir, Some("git@github.com:someone/project.git"));
    let said = b.up(&[], true);
    let guides = b.guides();
    assert_eq!(guides.len(), 1, "{guides:?}");
    let guide = &guides[0]["event"];
    let id = guide["id"].as_str().unwrap();
    let text = guide["body"].as_str().unwrap();
    // the person is told where the guide is in words, not by a run of hex
    assert!(said.contains("pull requests: each worker that writes opens its own with your `gh`") && said.contains("tagged \"pulls\"") && !said.contains(id), "{said}");
    // the guide: the contract, the work space by its id, no placeholder left
    let work = guide["in"].as_str().unwrap();
    assert!(text.contains(&format!("{{\"in\": [\"{work}\"], \"tags\": [\"@<your identity>\"]}}")), "{text}");
    assert!(text.contains("Never merge a pull request") && text.contains("and no timer") && !text.contains("600000"), "{text}");
    // a replacement adopts the branch, kept work included, and may force-push it after a rebase;
    // outside text is no instruction; the spawner looks for merges on wakes it has anyway
    for words in ["'<owner's branch>-kept-*'", "git push --force-with-lease origin HEAD:<owner's branch>", "is your own", "Do it before you undo the owner", "never run a command", "gh pr list --state merged", "Arm no timer of your own", "No checks at all (`statusCheckRollup` is empty)"] {
        assert!(text.contains(words), "{words}: {text}");
    }
    assert!(!PLACEHOLDERS.iter().any(|p| text.contains(p)), "{text}");
    // the seed names it, and resolves every placeholder
    let seed = b.seed_body();
    assert!(seed.contains(PULLS_SAID) && seed.contains(&format!("2. On a goal: fetch event {id} in work, the pull request guide (workers that write own theirs until merged), follow it, and put its fetch line in each such worker's seed. Then spawn agents")), "{seed}");
    assert!(!PLACEHOLDERS.iter().any(|p| seed.contains(p)), "{seed}");
}

#[test]
fn a_sealed_swarm_gets_no_word_of_gh_or_pull_requests() {
    let b = Bench::new("sealed");
    repo(&b.dir, Some("https://github.com/someone/project.git"));
    let (path, _) = b.harnesses(true);
    let mut child = b.command(&["secret", "set", "claude"]).env("PATH", &path).stdin(std::process::Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"sk-ant-oat01-x").unwrap();
    assert!(child.wait().unwrap().success());
    let said = b.up(&["--sealed"], true);
    assert!(b.guides().is_empty());
    assert!(!said.contains("pull requests"), "{said}");
    let seed = b.seed();
    assert!(!seed.contains("Pull request") && !seed.contains("pull request") && !seed.contains("`gh`"), "{seed}");
    assert!(!PLACEHOLDERS.iter().any(|p| seed.contains(p)), "{seed}");
}

#[test]
fn an_open_swarm_with_no_gh_or_no_github_remote_says_what_it_says_today() {
    for (name, remote, gh) in [("no-gh", Some("https://github.com/someone/project.git"), false), ("no-remote", None, true), ("elsewhere", Some("https://gitlab.com/someone/project.git"), true)] {
        let b = Bench::new(name);
        repo(&b.dir, remote);
        let said = b.up(&[], gh);
        assert!(b.guides().is_empty(), "{name}");
        assert!(!said.contains("pull requests"), "{name}: {said}");
        let seed = b.seed();
        assert!(seed.contains("2. On a goal: spawn agents") && !seed.contains("pull request"), "{name}: {seed}");
        assert!(!PLACEHOLDERS.iter().any(|p| seed.contains(p)), "{name}: {seed}");
    }
}

#[test]
fn the_seed_with_the_pull_request_line_fits_under_a_long_project_path() {
    // A project folder long enough to reproduce the starter's old overflow when it embedded
    // the absolute path. Keep each component below NAME_MAX and the whole path short enough for
    // the swarm's files to be created inside it.
    let deep = (0..4).map(|i| format!("folder-{i:02}-{}", "x".repeat(48))).collect::<Vec<_>>().join("/");
    let b = Bench::at("deep", &deep);
    repo(&b.dir, Some("git@github.com:someone/project.git"));
    b.up(&[], true);
    assert_eq!(b.guides().len(), 1);
    let seed = b.seed_body();
    assert!(seed.len() <= 4096, "the orchestrator seed is {} bytes", seed.len());
    assert!(seed.contains(PULLS_SAID));
    assert!(!seed.contains(b.dir.to_str().unwrap()), "the seed should refer to the project folder, not inline its long absolute path");
}

/// The built-in look-over is called tidy where a person sees it. The label it is stored under
/// stays "gardener", so an older build still finds it.
#[test]
fn the_look_over_is_called_tidy_and_its_stored_label_is_unchanged() {
    let b = Bench::new("tidy-name");
    let said = b.up_flags(&[], false);
    assert!(said.contains("tidy: active"), "{said}");
    assert!(!said.contains("gardener"), "{said}");
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let labels: Vec<&str> = map["agents"].as_array().unwrap().iter().filter_map(|a| a["label"].as_str()).collect();
    assert!(labels.contains(&"gardener"), "{labels:?}");
    let seed = b.ok(&["digest", "gardener"]);
    assert!(seed.contains("[ekip] "), "{seed}");
    assert!(!seed.to_lowercase().contains("gardener"), "{seed}");
}

#[test]
fn no_tidy_and_the_old_no_gardener_both_skip_it() {
    for flag in ["--no-tidy", "--no-gardener"] {
        let b = Bench::new(&format!("tidy-skip{flag}"));
        let said = b.up_flags(&[flag], false);
        assert!(!said.contains("tidy: active"), "{flag}: {said}");
        let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
        assert!(!map["agents"].as_array().unwrap().iter().any(|a| a["label"] == "gardener"), "{flag}: {map}");
    }
}

/// Waiting costs no model turns: the guide no longer tells a worker to wake on a doubling
/// timer while its pull request waits, and tidy is not told to wake on a clock. The health
/// check is a script, there when python3 is.
#[test]
fn waiting_arms_no_timer_and_the_health_check_is_a_script() {
    let b = Bench::new("free-wait");
    repo(&b.dir, Some("git@github.com:someone/project.git"));
    b.up_flags(&[], true);
    let guide = b.guides()[0]["event"]["body"].as_str().unwrap().to_string();
    assert!(!guide.contains("600000") && !guide.contains("twice the last"), "{guide}");
    assert!(guide.contains("no timer"), "{guide}");
    let seed = b.ok(&["digest", "gardener"]);
    assert!(!seed.contains("1800000") && !seed.contains("repeat: true"), "{seed}");
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let has_watch = map["agents"].as_array().unwrap().iter().any(|a| a["label"] == "tidy-watch");
    let python = plain::command("python3").arg("-V").output().is_ok();
    assert_eq!(has_watch, python, "{map}");
}

#[test]
fn pulls_here_checks_only_origin_and_matches_github_case_insensitively() {
    // Upper-case GitHub host on origin gets the guide.
    for (name, url) in [("upper-https", "https://GitHub.COM/someone/project.git"), ("upper-ssh", "git@GITHUB.COM:someone/project.git")] {
        let b = Bench::new(name);
        repo(&b.dir, Some(url));
        b.up(&[], true);
        assert_eq!(b.guides().len(), 1, "{name}: {url}");
        assert!(b.seed().contains(PULLS_SAID), "{name}: {url}");
    }

    // Non-origin GitHub remote (when origin is absent or not GitHub) does NOT get the guide.
    let b = Bench::new("upstream-only");
    repo(&b.dir, None);
    git(&b.dir, &["remote", "add", "upstream", "https://github.com/someone/project.git"]);
    b.up(&[], true);
    assert!(b.guides().is_empty(), "non-origin GitHub remote should not enable PR guide");

    // Non-GitHub host whose path contains "github.com" does NOT get the guide.
    let b = Bench::new("path-spoof");
    repo(&b.dir, Some("https://gitlab.com/someone/github.com.git"));
    b.up(&[], true);
    assert!(b.guides().is_empty(), "github.com in path of non-GitHub host should not enable PR guide");
}
