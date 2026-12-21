//! Integration tests for `ekip watch --in <space> -- <command>` (0.2.1):
//! - Unchanged output emits zero events and wakes nothing (0 tokens while quiet).
//! - Changed output or exit code emits one `outside` event tagged `["cmd"]` and wakes subscribers.
//! - Commands run asynchronously without blocking node ticks or agent tool calls.
//! - Timeouts kill the whole process group (including child `sleep` processes) promptly and emit one `["cmd", "gap"]` event.
//! - Emit write failures back off for `every_ms` instead of re-running the command on every tick.
//! - Baselines survive node restarts in `cmd_watched.json`; changes while offline emit `["cmd", "offline"]`.
//! - CLI enforces full-path program names, validation bounds, listing, and `--stop` removal.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::{Kernel, Origin};
use serde_json::{json, Value};
use std::process::Command;
use std::time::{Duration, Instant};
use world::*;

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        kernel::Body::Text(t) => t.clone(),
        kernel::Body::Blob(_) => String::new(),
    }
}

fn written(w: &World) -> Vec<(Vec<String>, Value, Origin)> {
    all(&w.ada(), &within(&w.board))
        .iter()
        .map(|f| (f.event.tags.clone(), serde_json::from_str(&text(f)).unwrap_or(Value::Null), f.origin))
        .collect()
}

fn restart(w: World) -> World {
    let World { dir, node, time, stage, board } = w;
    drop(node);
    let node = node_on(&dir, &time, &stage, Kernel::open_with(&dir, setup(&time)).unwrap());
    World { dir, node, time, stage, board }
}

/// Drive non-blocking ticks until any in-flight command watch finishes (without advancing the
/// simulated clock). Returns the worst single-tick wall-clock latency observed.
fn drive_cmd_until(w: &mut World, max_wait: Duration, mut done: impl FnMut(&World) -> bool) -> Duration {
    let start = Instant::now();
    let mut max_tick = Duration::ZERO;
    loop {
        let t0 = Instant::now();
        let next = w.tick();
        let dt = t0.elapsed();
        if dt > max_tick {
            max_tick = dt;
        }
        if done(w) || (next.is_none() && start.elapsed() >= Duration::from_millis(20)) {
            return max_tick;
        }
        if start.elapsed() >= max_wait {
            return max_tick;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Start a due command watch and wait for its non-blocking child process to be reaped on a later tick.
fn run_due_cmd(w: &mut World) {
    let t0 = Instant::now();
    let _ = w.tick();
    assert!(t0.elapsed() < Duration::from_millis(200), "starting a command watch blocked tick for {:?}", t0.elapsed());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(15));
        let next = w.tick();
        // `tick()` returns `Some(now + 50)` while any watched command is still in flight.
        if next.is_none_or(|at| at > w.now() + 50) {
            break;
        }
    }
}

#[test]
fn cmd_watch_stays_quiet_when_unchanged_and_wakes_agent_only_on_change() {
    let mut w = world_with("cmd-watch-change", Tuning::default());
    let work = folder("cmd-watch-change-work");
    let data_file = work.join("sensor.txt");
    std::fs::write(&data_file, "v1\n").unwrap();

    let watcher = w.spawn("steward", "watch sensor output");
    let board = w.board.clone();
    w.first_wake(&watcher, Some(json!({ "filter": { "in": [board] }, "repeat": true })));
    assert_eq!(w.shots(&watcher).len(), 1);

    let cw = kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/cat".into(), data_file.to_string_lossy().into_owned()],
        &work,
        &w.board,
        5_000,
        5_000,
    )
    .unwrap();
    assert!(cw.id.starts_with("cmd-"));

    // First look emits one ["cmd", "initial"] event (so an already-failing command is never
    // silently swallowed) and wakes subscribers after SETTLE.
    run_due_cmd(&mut w);
    w.advance(SETTLE);
    let init_evs = written(&w);
    assert_eq!(init_evs.len(), 1, "first run must emit one initial event, got {init_evs:?}");
    assert_eq!(init_evs[0].0, vec!["cmd", "initial"]);
    assert_eq!(init_evs[0].1["output"], "v1\n");
    assert_eq!(init_evs[0].2, Origin::Outside);
    assert_eq!(w.shots(&watcher).len(), 2, "subscriber must wake on initial result");
    let shot2 = w.last_shot(&watcher, 2);
    w.end(&shot2);

    // Three scheduled polls with unchanged output: 0 new events, 0 new wakes.
    for _ in 0..3 {
        w.time.fetch_add(5_000, std::sync::atomic::Ordering::SeqCst);
        run_due_cmd(&mut w);
    }
    assert_eq!(written(&w).len(), 1, "unchanged command output must stay silent");
    assert_eq!(w.shots(&watcher).len(), 2);

    // Output changes -> next due tick emits one `outside` event tagged `["cmd"]`,
    // and after the batching window (`SETTLE`) the subscriber wakes.
    std::fs::write(&data_file, "v2\n").unwrap();
    w.time.fetch_add(5_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    w.advance(SETTLE);
    let evs = written(&w);
    assert_eq!(evs.len(), 2, "expected initial + 1 change event, got {evs:?}");
    assert_eq!(evs[1].0, vec!["cmd"]);
    assert_eq!(evs[1].1["output"], "v2\n");
    assert_eq!(evs[1].1["exit_code"], 0);
    assert_eq!(evs[1].2, Origin::Outside);
    assert_eq!(w.shots(&watcher).len(), 3, "subscriber must wake on changed command output");
    let shot3 = w.last_shot(&watcher, 3);
    w.end(&shot3);

    // Subsequent poll with unchanged `v2` emits nothing more.
    w.time.fetch_add(5_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    assert_eq!(written(&w).len(), 2);
    assert_eq!(w.shots(&watcher).len(), 3);
}

#[test]
fn cmd_watch_does_not_block_node_tick_or_agent_tool_calls() {
    let mut w = world_with("cmd-watch-nonblocking", Tuning::default());
    let work = folder("cmd-watch-nonblocking-work");
    let agent = w.spawn("worker", "emit while command watch runs");
    w.advance(SETTLE);
    let shot = w.last(&agent);

    kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/sh".into(), "-c".into(), "sleep 1.2; echo done".into()],
        &work,
        &w.board,
        60_000,
        5_000,
    )
    .unwrap();

    // Tick that launches the 1.2s command must return immediately (never block for 1.2s).
    let t0 = Instant::now();
    let _ = w.tick();
    let launch_elapsed = t0.elapsed();
    assert!(launch_elapsed < Duration::from_millis(200), "tick blocked while starting slow command: {launch_elapsed:?}");

    // Another tick while the command is mid-flight also returns immediately.
    let t1 = Instant::now();
    let _ = w.tick();
    let poll_elapsed = t1.elapsed();
    assert!(poll_elapsed < Duration::from_millis(200), "tick blocked while polling slow command: {poll_elapsed:?}");

    // An agent's MCP tool call succeeds immediately while the watched command is still sleeping.
    let t2 = Instant::now();
    w.ok(&shot, "emit", json!({ "space": w.board.clone(), "body": "unblocked" }));
    let tool_elapsed = t2.elapsed();
    assert!(tool_elapsed < Duration::from_millis(200), "agent tool call blocked by slow command: {tool_elapsed:?}");
    w.end(&shot);
}

#[test]
fn cmd_watch_timeout_kills_process_group_promptly_and_recovers() {
    let mut w = world_with("cmd-watch-timeout", Tuning::default());
    let work = folder("cmd-watch-timeout-work");
    let script = work.join("probe.sh");
    // Spawns a child `sleep 4` process: if only the direct `sh` were killed, the pipe would
    // stay open for 4 seconds. Process-group SIGKILL must end both well under 1 second.
    std::fs::write(&script, "#!/bin/sh\nsleep 4\necho late\n").unwrap();

    kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/sh".into(), script.to_string_lossy().into_owned()],
        &work,
        &w.board,
        2_000,
        150,
    )
    .unwrap();

    // First run times out -> emits one ["cmd", "gap"] event promptly (< 1s total, never 4s).
    let wall_start = Instant::now();
    let max_tick = drive_cmd_until(&mut w, Duration::from_secs(3), |w| !written(w).is_empty());
    let total_elapsed = wall_start.elapsed();
    assert!(max_tick < Duration::from_millis(200), "a single tick blocked for {max_tick:?}");
    assert!(total_elapsed < Duration::from_millis(1_000), "timeout did not kill child process group promptly: took {total_elapsed:?}");

    let evs = written(&w);
    assert_eq!(evs.len(), 1, "expected 1 gap event on timeout");
    assert_eq!(evs[0].0, vec!["cmd", "gap"]);
    assert!(evs[0].1["gap"].as_str().unwrap().contains("timed out"));

    // Second timeout still only reported once (no spam).
    w.time.fetch_add(2_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    assert_eq!(written(&w).len(), 1, "repeated failure must not spam gap events");

    // Fix the command -> recovers cleanly, emits initial result, then detects next change.
    std::fs::write(&script, "#!/bin/sh\necho ok-1\n").unwrap();
    w.time.fetch_add(2_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    let evs_rec = written(&w);
    assert_eq!(evs_rec.len(), 2, "first healthy run after gap emits initial result");
    assert_eq!(evs_rec[1].0, vec!["cmd", "initial"]);
    assert_eq!(evs_rec[1].1["output"], "ok-1\n");

    std::fs::write(&script, "#!/bin/sh\necho ok-2\n").unwrap();
    w.time.fetch_add(2_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    let evs2 = written(&w);
    assert_eq!(evs2.len(), 3);
    assert_eq!(evs2[2].0, vec!["cmd"]);
    assert_eq!(evs2[2].1["output"], "ok-2\n");
}

#[test]
fn cmd_watch_backs_off_when_change_cannot_be_written() {
    let mut w = world_with("cmd-watch-emit-backoff", Tuning::default());
    let work = folder("cmd-watch-emit-backoff-work");
    let count_file = work.join("runs.log");
    let val_file = work.join("val.txt");
    let script = work.join("count.sh");
    std::fs::write(&val_file, "v1\n").unwrap();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho run >> '{}'\n/bin/cat '{}'\n",
            count_file.display(),
            val_file.display()
        ),
    )
    .unwrap();

    let cw = kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/sh".into(), script.to_string_lossy().into_owned()],
        &work,
        &w.board,
        10_000,
        5_000,
    )
    .unwrap();

    // Initial run -> 1 execution recorded, 1 initial event.
    run_due_cmd(&mut w);
    let runs = || std::fs::read_to_string(&count_file).unwrap_or_default().lines().count();
    assert_eq!(runs(), 1, "expected 1 initial run");
    assert_eq!(written(&w).len(), 1, "expected 1 initial event");

    // Break event writing by moving the adapter's key aside, then change output so emit fails.
    let key_path = w.node.k.store.state.join("agents").join(format!("{}.key", cw.key));
    let backup_path = w.node.k.store.state.join("agents").join(format!("{}.key.bak", cw.key));
    std::fs::rename(&key_path, &backup_path).unwrap();
    std::fs::write(&val_file, "v2\n").unwrap();

    // Advance past interval: runs once, fails to emit, and MUST back off for `every_ms`.
    w.time.fetch_add(10_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    assert_eq!(runs(), 2, "expected 1 run on due interval");
    assert_eq!(written(&w).len(), 1, "emit should have failed while key was missing");

    // 10 rapid ticks with NO time passing must NOT re-run the command.
    for _ in 0..10 {
        w.tick();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runs(), 2, "emit failure must back off instead of re-running on every tick");

    // Restore key and advance one full interval -> retries once and emits the pending `v2` diff!
    std::fs::rename(&backup_path, &key_path).unwrap();
    w.time.fetch_add(10_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    assert_eq!(runs(), 3, "expected 1 retry after backoff interval");
    let evs = written(&w);
    assert_eq!(evs.len(), 2, "pending change should be emitted once writing works again");
    assert_eq!(evs[1].1["output"], "v2\n");
}

#[test]
fn cmd_watch_persists_baseline_across_restart_and_tags_offline_change() {
    let mut w = world("cmd-watch-offline");
    let work = folder("cmd-watch-offline-work");
    let data = work.join("val.txt");
    std::fs::write(&data, "before-stop\n").unwrap();

    kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/cat".into(), data.to_string_lossy().into_owned()],
        &work,
        &w.board,
        60_000,
        5_000,
    )
    .unwrap();

    // Node 1 emits initial event ("before-stop\n") and persists baseline.
    run_due_cmd(&mut w);
    let init = written(&w);
    assert_eq!(init.len(), 1);
    assert_eq!(init[0].0, vec!["cmd", "initial"]);

    // Node stops; watched command output changes while offline; Node 2 restarts.
    let w0 = w;
    std::fs::write(&data, "changed-while-offline\n").unwrap();
    let mut w = restart(w0);
    run_due_cmd(&mut w);

    let evs = written(&w);
    assert_eq!(evs.len(), 2, "expected initial + 1 offline change event, got {evs:?}");
    assert_eq!(evs[1].0, vec!["cmd", "offline"]);
    assert_eq!(evs[1].1["output"], "changed-while-offline\n");
    assert_eq!(evs[1].2, Origin::Outside);

    // Next online change is tagged ["cmd"] (not offline).
    std::fs::write(&data, "changed-online\n").unwrap();
    w.time.fetch_add(60_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    let evs2 = written(&w);
    assert_eq!(evs2.len(), 3);
    assert_eq!(evs2[2].0, vec!["cmd"]);
    assert_eq!(evs2[2].1["output"], "changed-online\n");
}

#[test]
fn cli_ekip_watch_adds_lists_validates_and_stops_command_watches() {
    let tmp = std::env::temp_dir().join(format!("ekip-cmd-watch-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let swarm = tmp.join("swarm");
    let home = tmp.join("home");
    let state = tmp.join("state");
    std::fs::create_dir_all(&swarm).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();

    let ekip = env!("CARGO_BIN_EXE_ekip");
    let run = |args: &[&str]| {
        Command::new(ekip)
            .args(args)
            .current_dir(&swarm)
            .env("HOME", &home)
            .env("EKIP_STATE", &state)
            .output()
            .expect("run ekip")
    };

    assert!(run(&["init", "--as", "owner"]).status.success());
    assert!(run(&["space", "audit", "--as", "owner"]).status.success());

    // Bare `--in <space>` with no folder and no `-- <command>` is refused (never silently lists).
    let bare_in = run(&["watch", "--in", "audit"]);
    assert!(!bare_in.status.success(), "expected refusal for `ekip watch --in audit` without folder or command");

    // Bare program name (PATH lookup) is refused: must be a full path.
    let rel = run(&["watch", "--in", "audit", "--every", "5000", "--as", "owner", "--", "echo", "hi"]);
    assert!(!rel.status.success(), "expected refusal for non-absolute program path");
    assert!(String::from_utf8_lossy(&rel.stderr).contains("full path"));

    // Floor validation: --every below 1000ms is refused.
    let bad = run(&["watch", "--in", "audit", "--every", "500", "--as", "owner", "--", "/bin/echo", "hi"]);
    assert!(!bad.status.success(), "expected refusal for --every < 1000");

    // Valid command watch registers and prints JSON.
    let added = run(&["watch", "--in", "audit", "--every", "5000", "--timeout", "2000", "--as", "owner", "--", "/bin/echo", "hello"]);
    let out = String::from_utf8_lossy(&added.stdout);
    let err = String::from_utf8_lossy(&added.stderr);
    assert!(added.status.success(), "watch cmd add failed: {err}");
    let rec: Value = serde_json::from_str(out.trim()).expect("valid watch JSON");
    let id = rec["id"].as_str().unwrap().to_string();
    assert_eq!(rec["command"], json!(["/bin/echo", "hello"]));
    assert_eq!(rec["every_ms"], 5000);
    assert_eq!(rec["timeout_ms"], 2000);

    // Duplicate registration is refused cleanly.
    let dup = run(&["watch", "--in", "audit", "--every", "5000", "--as", "owner", "--", "/bin/echo", "hello"]);
    assert!(!dup.status.success(), "expected refusal on duplicate command watch");

    // `ekip watch` lists the command watch.
    let listed = run(&["watch"]);
    assert!(listed.status.success());
    assert!(String::from_utf8_lossy(&listed.stdout).contains("/bin/echo"));

    // `ekip watch --stop <id>` removes the watch cleanly.
    let stopped = run(&["watch", "--stop", &id, "--as", "owner"]);
    assert!(stopped.status.success(), "watch --stop failed: {}", String::from_utf8_lossy(&stopped.stderr));
    let listed_after = run(&["watch"]);
    assert!(listed_after.status.success());
    assert!(!String::from_utf8_lossy(&listed_after.stdout).contains(&id), "stopped watch must disappear from listing");

    // Stopping an unknown id is refused.
    let missing = run(&["watch", "--stop", &id, "--as", "owner"]);
    assert!(!missing.status.success(), "stopping an already-removed watch should fail");

    // Re-adding the exact same stopped command watch succeeds and reuses its adapter key cleanly.
    let readded = run(&["watch", "--in", "audit", "--every", "5000", "--timeout", "2000", "--as", "owner", "--", "/bin/echo", "hello"]);
    assert!(readded.status.success(), "re-adding a stopped command watch failed: {}", String::from_utf8_lossy(&readded.stderr));
    let rec2: Value = serde_json::from_str(String::from_utf8_lossy(&readded.stdout).trim()).unwrap();
    assert_eq!(rec2["id"].as_str(), Some(id.as_str()));

    // Stopping and re-adding a folder watch also works cleanly.
    let watched_dir = tmp.join("watched-folder");
    std::fs::create_dir_all(&watched_dir).unwrap();
    let f1 = run(&["watch", watched_dir.to_str().unwrap(), "--in", "audit", "--as", "owner"]);
    assert!(f1.status.success(), "folder watch add failed: {}", String::from_utf8_lossy(&f1.stderr));
    let fstop = run(&["watch", "--stop", watched_dir.to_str().unwrap(), "--as", "owner"]);
    assert!(fstop.status.success(), "folder watch stop failed: {}", String::from_utf8_lossy(&fstop.stderr));
    let f2 = run(&["watch", watched_dir.to_str().unwrap(), "--in", "audit", "--as", "owner"]);
    assert!(f2.status.success(), "re-adding stopped folder watch failed: {}", String::from_utf8_lossy(&f2.stderr));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cmd_watch_open_pipe_from_detached_daemon_emits_gap_not_empty_baseline() {
    let Some(python) = ["/usr/bin/python3", "/opt/homebrew/bin/python3", "/usr/local/bin/python3"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
    else {
        return;
    };
    let mut w = world_with("cmd-watch-open-pipe", Tuning::default());
    let work = folder("cmd-watch-open-pipe-work");
    let script = work.join("daemon.py");
    // Writes "one\n" and spawns a grandchild in a new session (`setsid`) that keeps stdout open
    // past the 50 ms bounded EOF wait: the watch MUST emit a gap rather than hashing empty bytes.
    std::fs::write(
        &script,
        "import subprocess, sys\n\
         sys.stdout.write('one\\n')\n\
         sys.stdout.flush()\n\
         subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(0.5)'], start_new_session=True)\n",
    )
    .unwrap();

    kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec![python.into(), script.to_string_lossy().into_owned()],
        &work,
        &w.board,
        2_000,
        2_000,
    )
    .unwrap();

    run_due_cmd(&mut w);
    let evs = written(&w);
    assert_eq!(evs.len(), 1, "expected 1 gap event when detached child keeps pipe open, got {evs:?}");
    assert_eq!(evs[0].0, vec!["cmd", "gap"]);
    assert!(evs[0].1["gap"].as_str().unwrap().contains("pipe stayed open"), "{evs:?}");

    // Once fixed so stdout closes cleanly, the watch recovers and emits the real output.
    std::fs::write(&script, "import sys\nsys.stdout.write('two\\n')\n").unwrap();
    w.time.fetch_add(2_000, std::sync::atomic::Ordering::SeqCst);
    run_due_cmd(&mut w);
    let evs2 = written(&w);
    assert_eq!(evs2.len(), 2, "expected recovery initial event, got {evs2:?}");
    assert_eq!(evs2[1].0, vec!["cmd", "initial"]);
    assert_eq!(evs2[1].1["output"], "two\n");
}
