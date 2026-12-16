//! Run 2, item 3: `scripts/run-report.py` on a small log written here, as a swarm's writers'
//! files hold it: what it counts, the window, the pull requests from a saved file, and that it
//! writes nothing in the folder it reads.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

const P: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
const NODE: &str = "bb00000000000000000000000000000000000000000000000000000000000000";
/// 2026-12-08 10:00 UTC.
const T0: u64 = 1_796_724_000_000;
const MIN: u64 = 60_000;

fn key(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

struct Log {
    lines: Vec<(String, String)>,
    n: u64,
}

impl Log {
    /// One event, by `by`, at `at`, in `space`, with this body: an id of its own.
    fn event(&mut self, by: &str, at: u64, space: &str, body: Value, tags: &[&str]) -> String {
        self.n += 1;
        let id = format!("{:064x}", self.n);
        let body = if body.is_string() { body.as_str().unwrap().to_string() } else { body.to_string() };
        let line = json!({ "event": { "id": id, "at": [at, 0], "by": by, "in": space, "refs": [], "tags": tags, "body": body, "sig": "00" }, "stamp": { "node": NODE, "origin": "internal", "tainted": false, "sig": "00" } });
        self.lines.push((by.to_string(), line.to_string()));
        id
    }
    fn kernel(&mut self, by: &str, at: u64, op: Value) -> String {
        self.event(by, at, "kernel", op, &[])
    }
    fn write(&self, folder: &Path) {
        let log = folder.join(".ekip").join("log");
        std::fs::create_dir_all(&log).unwrap();
        let mut files: std::collections::BTreeMap<&str, String> = Default::default();
        for (by, line) in &self.lines {
            let text = files.entry(by.as_str()).or_default();
            text.push_str(line);
            text.push('\n');
        }
        for (by, text) in files {
            std::fs::write(log.join(format!("{by}.jsonl")), text).unwrap();
        }
        // a line no reader can make sense of is counted, not fatal
        std::fs::write(log.join(format!("{}.jsonl", key(99))), "not json\n").unwrap();
    }
}

/// A run: a person starts a swarm, an orchestrator and a gardener; the orchestrator spawns three
/// builders on claude and a reviewer on codex. Sessions, holds, the person's lines; one more
/// agent after the window.
fn fixture(folder: &Path) {
    let mut l = Log { lines: Vec::new(), n: 0 };
    l.kernel(P, T0, json!({ "op": "root", "format": 3 }));
    let main = l.kernel(P, T0, json!({ "op": "space", "name": "main", "rule": "open" }));
    let work = l.kernel(P, T0, json!({ "op": "space", "name": "work", "rule": "open" }));
    l.event(P, T0, &work, json!("the topology guide"), &["reference", "topology"]);
    let agent = |l: &mut Log, by: &str, at: u64, k: &str, body: &str, label: &str| l.kernel(by, at, json!({ "op": "agent", "key": k, "body": body, "seed": "x", "label": label }));
    let (orch, gard) = (key(1), key(2));
    let o = agent(&mut l, P, T0, &orch, "orchestrator", "orchestrator");
    let g = agent(&mut l, P, T0, &gard, "orchestrator", "gardener");
    let b: Vec<String> = (0..3).map(|i| agent(&mut l, &orch, T0 + 10 * MIN, &key(10 + i), "claude", &format!("builder-{i}"))).collect();
    let r = agent(&mut l, &orch, T0 + 20 * MIN, &key(20), "codex", "review");
    // after the window
    agent(&mut l, &orch, T0 + 200 * MIN, &key(30), "claude", "late");
    l.event(P, T0 + MIN, &main, json!("build the thing"), &[]);
    l.event(P, T0 + 90 * MIN, &main, json!("how is it going?"), &[]);
    // sessions: (agent, start minute, length in minutes, how, metered or reported tokens)
    let metered = |input: u64, read: u64| json!({ "input": input, "output": 100, "cache_read": read, "cache_write": 0, "cost": 1_000_000, "calls": 1 });
    let sessions = [
        (&o, 0, 2, "ended", Some(metered(900, 9_000)), None),
        (&o, 30, 2, "ended", Some(metered(900, 9_000)), None),
        (&o, 60, 2, "ended", Some(metered(900, 9_000)), None),
        (&g, 5, 1, "ended", Some(metered(400, 0)), None),
        (&b[0], 10, 15, "ended", None, Some(json!({ "reported_tokens": 2_000, "reported_cached_read": 1_000, "reported_cost": 500_000 }))),
        (&b[0], 40, 10, "capped", None, None),
        (&b[1], 10, 5, "failed", Some(metered(1_900, 0)), None),
        (&b[2], 10, 20, "ended", Some(metered(900, 2_000)), None),
        (&r, 20, 5, "ended", Some(metered(400, 0)), None),
    ];
    for (agent, at, long, how, metered, usage) in sessions {
        let wake = l.kernel(NODE, T0 + at * MIN, json!({ "op": "wake", "agent": agent, "digest": "d", "cursor": "" }));
        let mut close = json!({ "op": "close", "wake": wake, "how": how });
        if let Some(m) = metered {
            close["metered"] = m;
        }
        if let Some(u) = usage {
            close["usage"] = u;
        }
        l.kernel(NODE, T0 + (at + long) * MIN, close);
    }
    let h1 = l.kernel(NODE, T0 + 50 * MIN, json!({ "op": "hold", "act": "a", "outbox": "o", "kind": "pr_open", "tier": "approval", "until": 0 }));
    let h2 = l.kernel(NODE, T0 + 51 * MIN, json!({ "op": "hold", "act": "b", "outbox": "o", "kind": "pr_merge", "tier": "approval", "until": 0 }));
    l.kernel(NODE, T0 + 52 * MIN, json!({ "op": "hold", "act": "c", "outbox": "o", "kind": "pr_push", "tier": "free", "until": 0 }));
    l.kernel(P, T0 + 55 * MIN, json!({ "op": "answer", "hold": h1, "say": "yes", "shown": "s" }));
    l.kernel(P, T0 + 56 * MIN, json!({ "op": "answer", "hold": h2, "say": "no", "shown": "s" }));
    l.write(folder);
}

fn at(minute: u64) -> String {
    let secs = (T0 + minute * MIN) / 1000;
    // the tests run in UTC, so these are the times the log holds
    let days = secs / 86_400;
    assert_eq!(days, 20_795, "2026-12-08");
    let s = secs % 86_400;
    format!("2026-12-08T{:02}:{:02}:00Z", s / 3600, (s % 3600) / 60)
}

fn report(folder: &Path, args: &[&str]) -> Value {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scripts").join("run-report.py");
    let out = Command::new("python3").arg("-I").arg(script).arg(folder).args(args).arg("--json").env("TZ", "UTC").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn listing(folder: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut all = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                all.push((entry.path(), meta.len(), meta.modified().unwrap()));
            }
        }
    }
    all.sort();
    all
}

fn bench(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runreport-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    fixture(&dir);
    dir
}

#[test]
fn the_report_counts_agents_wakes_tokens_holds_and_the_persons_lines_in_a_window() {
    let dir = bench("window");
    let before = listing(&dir);
    let r = report(&dir, &["--from", "2026-12-08T10:00:00+00:00", "--to", "2026-12-08T12:00"]);
    assert_eq!(listing(&dir), before, "the script wrote in the folder it read");
    assert_eq!(r["unreadable_lines"], 1);
    let a = &r["agents"];
    assert_eq!(a["spawned"], 6, "{a}");
    assert_eq!(a["by_body"], json!({ "orchestrator": 2, "claude": 3, "codex": 1 }));
    assert_eq!(a["by_spawner"], json!({ "orchestrator": 4, format!("person {}", &P[..8]): 2 }));
    assert_eq!(a["largest_spawner"], "orchestrator");
    assert!((a["largest_spawner_share"].as_f64().unwrap() - 4.0 / 6.0).abs() < 1e-9);
    // wakes per agent: orchestrator 3, builder-0 2, the other four 1
    let w = &r["wakes"];
    assert_eq!((w["sessions"].as_u64(), w["per_agent_median"].as_f64(), w["per_agent_p90"].as_u64()), (Some(9), Some(1.0), Some(3)), "{w}");
    assert_eq!(w["closed"], json!({ "ended": 7, "capped": 1, "failed": 1 }));
    // tokens: the proxy's where it counted, else the harness's; nothing for the capped session
    let t = &r["tokens"];
    assert_eq!(t["total"], 3 * 10_000 + 500 + 2_000 + 2_000 + 3_000 + 500, "{t}");
    assert_eq!(t["cached"], 3 * 9_000 + 1_000 + 2_000);
    assert_eq!(t["counted_by"], json!({ "proxy": 7, "harness": 1, "none": 1 }));
    assert!((t["cost_dollars"].as_f64().unwrap() - 7.5).abs() < 1e-9, "{t}");
    // and the cost the harnesses reported, beside the proxy's: one session reported $0.50
    assert!((t["harness_reported_cost_dollars"].as_f64().unwrap() - 0.5).abs() < 1e-9, "{t}");
    let first = &t["per_agent"][0];
    assert_eq!((first["agent"].as_str(), first["wakes"].as_u64(), first["tokens"].as_u64()), (Some("orchestrator"), Some(3), Some(30_000)));
    assert!(t["per_agent"].as_array().unwrap().iter().any(|row| row["agent"] == "gardener" && row["tokens"] == 500));
    // holds: two asked of the person, one yes and one no; one free
    let h = &r["holds"];
    assert_eq!(h["asked_of_the_person"], 2);
    assert_eq!(h["by_tier_and_answer"], json!([{ "tier": "approval", "answer": "no", "count": 1 }, { "tier": "approval", "answer": "yes", "count": 1 }, { "tier": "free", "answer": "unanswered", "count": 1 }]));
    // the person's two lines in main; the guide `up` writes is none of theirs
    assert_eq!(r["person_messages"], json!({ "total": 2, "by_space": { "main": 2 } }));
    // the window is 10:00 to 11:30, the last event in it. Sessions are open in minutes 0-1,
    // 5, 10-29, 30-31, 40-49 and 60-61: 37 of 90
    assert_eq!(r["window"]["minutes"], 90);
    assert_eq!(r["idle_minutes"], 90 - 37, "{r}");
}

#[test]
fn with_no_window_every_event_counts() {
    let dir = bench("all");
    let r = report(&dir, &[]);
    assert_eq!(r["agents"]["spawned"], 7);
    assert_eq!(r["window"]["from"], "2026-12-08 10:00");
    assert_eq!(r["window"]["to"], at(200).replace('T', " ")[..16]);
}

#[test]
fn pull_requests_come_from_a_saved_file() {
    let dir = bench("prs");
    let prs = dir.join("prs.json");
    let check = |conclusion: &str, done: u64| json!({ "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": conclusion, "completedAt": at(done) });
    std::fs::write(
        &prs,
        json!([
            { "number": 1, "headRefName": "ekip/builder-0-a1b2", "state": "MERGED", "createdAt": at(25), "mergedAt": at(70), "closedAt": at(70), "commits": [{}], "statusCheckRollup": [check("SUCCESS", 35)] },
            { "number": 2, "headRefName": "ekip/builder-2-c3d4", "state": "OPEN", "createdAt": at(31), "mergedAt": null, "closedAt": null, "commits": [{}, {}], "statusCheckRollup": [check("FAILURE", 45)] },
            { "number": 3, "headRefName": "elsewhere", "state": "OPEN", "createdAt": at(500), "commits": [{}], "statusCheckRollup": [] }
        ])
        .to_string(),
    )
    .unwrap();
    let r = report(&dir, &["--to", "2026-12-08T12:00", "--prs", prs.to_str().unwrap()]);
    let q = &r["pull_requests"];
    // the request is the person's first line, at 10:01
    assert_eq!(q["request_at"], "2026-12-08 10:01");
    assert_eq!(q["opened"], 2, "{q}");
    assert_eq!(q["request_to_first_open"], "24 min");
    assert_eq!(q["request_to_green"], json!({ "1": "34 min", "2": "never" }));
    assert_eq!(q["merged"], 1);
    assert_eq!(q["first_push_green_share"], 0.5);
    assert_eq!(q["agents_per_merged_change"], 6.0);
    // and in markdown, with the command to save them in --help
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scripts").join("run-report.py");
    let help = Command::new("python3").arg("-I").arg(&script).arg("--help").output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("gh pr list --state all --limit 200 --json number,title,headRefName"));
    let md = Command::new("python3").arg("-I").arg(&script).arg(&dir).args(["--to", "2026-12-08T12:00", "--prs"]).arg(&prs).env("TZ", "UTC").output().unwrap();
    let md = String::from_utf8_lossy(&md.stdout);
    assert!(md.contains("## Pull requests") && md.contains("- Merged: 1") && md.contains("| orchestrator | 3 | 30,000 |"), "{md}");
}

#[test]
fn a_status_with_no_completion_time_is_green_at_its_creation_or_at_no_time() {
    let dir = bench("status");
    let prs = dir.join("prs.json");
    let status = |created: Option<u64>| match created {
        Some(m) => json!({ "__typename": "StatusContext", "context": "ci", "state": "SUCCESS", "createdAt": at(m) }),
        None => json!({ "__typename": "StatusContext", "context": "ci", "state": "SUCCESS" }),
    };
    std::fs::write(
        &prs,
        json!([
            { "number": 4, "state": "OPEN", "createdAt": at(30), "commits": [{}], "statusCheckRollup": [status(Some(41))] },
            { "number": 5, "state": "OPEN", "createdAt": at(30), "commits": [{}], "statusCheckRollup": [status(None)] }
        ])
        .to_string(),
    )
    .unwrap();
    let r = report(&dir, &["--to", "2026-12-08T12:00", "--prs", prs.to_str().unwrap()]);
    // the request is at 10:01: green at 10:41 is 40 minutes, never a negative time
    assert_eq!(r["pull_requests"]["request_to_green"], json!({ "4": "40 min", "5": "green, at a time not known" }));
}

#[test]
fn the_markdown_gives_the_harnesses_cost_beside_the_proxys() {
    let dir = bench("cost");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scripts").join("run-report.py");
    let md = Command::new("python3").arg("-I").arg(&script).arg(&dir).args(["--to", "2026-12-08T12:00"]).env("TZ", "UTC").output().unwrap();
    let md = String::from_utf8_lossy(&md.stdout);
    assert!(md.contains("2,000 tokens, 50% cached, $0.50") && md.contains("- Cost: $7.50"), "{md}");
}

#[test]
fn request_time_option_overrides_first_person_message() {
    let dir = bench("request-opt");
    let prs = dir.join("prs.json");
    let check = |conclusion: &str, done: u64| json!({ "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": conclusion, "completedAt": at(done) });
    std::fs::write(
        &prs,
        json!([
            { "number": 1, "headRefName": "ekip/builder-0-a1b2", "state": "MERGED", "createdAt": at(25), "mergedAt": at(70), "closedAt": at(70), "commits": [{}], "statusCheckRollup": [check("SUCCESS", 35)] }
        ])
        .to_string(),
    )
    .unwrap();
    // Person's first message was at 10:01; overriding with --request 10:10 shifts open/green spans by 9 minutes.
    let r = report(&dir, &["--to", "2026-12-08T12:00", "--request", "2026-12-08T10:10", "--prs", prs.to_str().unwrap()]);
    let q = &r["pull_requests"];
    assert_eq!(q["request_at"], "2026-12-08 10:10");
    assert_eq!(q["request_from"], "from --request");
    assert_eq!(q["request_to_first_open"], "15 min");
    assert_eq!(q["request_to_green"], json!({ "1": "25 min" }));

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scripts").join("run-report.py");
    let md = Command::new("python3")
        .arg("-I")
        .arg(&script)
        .arg(&dir)
        .args(["--to", "2026-12-08T12:00", "--request", "2026-12-08T10:10", "--prs"])
        .arg(&prs)
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let md = String::from_utf8_lossy(&md.stdout);
    assert!(md.contains("- Request at 2026-12-08 10:10 (from --request)"), "{md}");
}
