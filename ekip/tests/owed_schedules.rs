//! 0.2.1: native "what each standing agent owes" schedule view across kernel, pulse, inspect, and CLI.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::body::Ended;
use serde_json::{json, Value};
use std::process::Command;
use world::*;

#[test]
fn schedules_tracks_last_fire_open_ended_failed_and_overdue_without_new_records() {
    let mut w = world_with("owed-states", Tuning { timer_floor_ms: 10_000, ..Tuning::default() });
    let a = w
        .ada()
        .spawn_labelled(Some("deps-watcher"), Some("deps-watcher"), "check deps on a schedule", "stand-in", &w.on_board(), None)
        .unwrap();
    w.first_wake(&a, Some(json!({ "timer": 10_000, "repeat": true })));

    // Armed but not yet fired on its repeating timer.
    let before = w.node.k.schedules(10_000).unwrap();
    assert_eq!(before.len(), 1);
    let s0 = &before[0];
    assert_eq!(s0.by, a.key);
    assert_eq!(s0.label.as_deref(), Some("deps-watcher"));
    assert_eq!(s0.every, Some(10_000));
    assert_eq!(s0.last_fired, None);
    assert_eq!(s0.last_how, None);
    assert_eq!(s0.attention(w.now()), None);
    let due1 = s0.next.expect("timer schedule has next");

    // Advance past due1 so the repeating subscription fires a wake; while open, not overdue.
    w.time.store(due1 + 100, std::sync::atomic::Ordering::SeqCst);
    w.tick();
    let shot2 = w.last_shot(&a, 2);
    let while_open = w.node.k.schedules(10_000).unwrap();
    assert_eq!(while_open[0].last_how.as_deref(), Some("open"));
    assert!(while_open[0].last_fired.is_some());
    assert_eq!(while_open[0].overdue_ms(due1 + 999_999), None);
    assert_eq!(while_open[0].attention(due1 + 999_999), None);

    // Close cleanly -> last_how = "ended"; 1 ms past due stays quiet (grace margin),
    // overdue only after OVERDUE_GRACE_MS.
    w.end(&shot2);
    let after_ok = w.node.k.schedules(10_000).unwrap();
    assert_eq!(after_ok[0].last_how.as_deref(), Some("ended"));
    assert_eq!(after_ok[0].attention(w.now()), None);
    let due2 = after_ok[0].next.expect("next due after clean close");
    assert_eq!(after_ok[0].overdue_ms(due2 + 1), None, "1 ms past due must not flicker overdue");
    assert_eq!(after_ok[0].attention(due2 + 4_999), None, "within grace margin must not flicker overdue");
    assert_eq!(after_ok[0].overdue_ms(due2 + 5_000), Some(5_000));
    assert_eq!(after_ok[0].attention(due2 + 5_000), Some("overdue"));

    // Fire again and fail -> attention = "failed", reflected in pulse JSON and inspect.
    w.time.store(due2 + 100, std::sync::atomic::Ordering::SeqCst);
    w.tick();
    let shot3 = w.last_shot(&a, 3);
    *shot3.over.lock().unwrap() = Some(Ended::new(false, "exit 1"));
    w.tick();

    let after_fail = w.node.k.schedules(10_000).unwrap();
    assert_eq!(after_fail[0].last_how.as_deref(), Some("failed"));
    assert_eq!(after_fail[0].attention(w.now()), Some("failed"));

    let pulse = kernel::views::pulse_at(&w.node.k, 10, w.now()).unwrap();
    assert_eq!(pulse["schedules"][0]["last_how"].as_str(), Some("failed"));
    assert_eq!(pulse["schedules"][0]["attention"].as_str(), Some("failed"));
    assert!(pulse["schedules"][0]["last_fired"].as_u64().is_some());

    // A peer inspecting schedules sees the kernel-observed failure without taint.
    let observer = w.spawn("observer", "inspect schedules");
    w.advance(SETTLE);
    let obs_shot = w.last(&observer);
    let inspected = w.ok(&obs_shot, "inspect", json!({ "scope": "schedules" }));
    let rows = inspected["schedules"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["label"].as_str(), Some("deps-watcher"));
    assert_eq!(rows[0]["last_how"].as_str(), Some("failed"));
    assert_eq!(rows[0]["attention"].as_str(), Some("failed"));
    assert!(rows[0].get("filter").is_none(), "inspect must not expose raw filter text");
    w.end(&obs_shot);
}

#[test]
fn schedules_hides_tainted_spawn_label() {
    let mut w = world_with("owed-taint-label", Tuning { timer_floor_ms: 10_000, ..Tuning::default() });
    let parent = w.spawn("parent", "read outside then spawn");
    w.advance(SETTLE);
    let pshot = w.last(&parent);
    // Grant parent spawn rights, then taint parent by reading an adapter's outside event.
    w.ada().grant(&parent.key, kernel::What::Spawn, None, false).unwrap();
    w.ada().grant(&parent.key, kernel::What::Read, Some(&w.board), true).unwrap();
    let outside_id = kernel::Identity::generate();
    w.ada().grant(&outside_id.id(), kernel::What::Write, Some(&w.board), false).unwrap();
    w.ada().name_adapter(&outside_id.id()).unwrap();
    w.node.k.session(outside_id).emit(&w.board, "untrusted input", &[], &[], None, None).unwrap();
    w.ok(&pshot, "query", json!({ "filter": { "in": [w.board.clone()] } }));

    let _ = w.ok(&pshot, "spawn", json!({
        "label": "injected-label",
        "body": "stand-in",
        "seed": "repeat",
        "grants": [{ "what": "read", "space": w.board.clone() }],
    }));
    w.end(&pshot);
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.by == parent.key).expect("spawned child");
    let child_key = child.key.clone();
    w.first_wake(&child, Some(json!({ "timer": 10_000, "repeat": true })));

    let schedules = w.node.k.schedules(10_000).unwrap();
    let row = schedules.iter().find(|s| s.by == child_key).expect("child repeating schedule");
    assert_eq!(row.label, None, "tainted spawner's label must not appear in schedules()");
}

#[test]
fn schedules_cli_outputs_enriched_jsonl_and_human_table() {
    let base = common::folder("owed-cli");
    let dir = base.join("swarm");
    let state = base.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_ekip");
    let run = |args: &[&str]| {
        let out = Command::new(bin)
            .args(args)
            .current_dir(&dir)
            .env("EKIP_STATE", &state)
            .env_remove("EKIP_TOOLS")
            .output()
            .unwrap();
        assert!(out.status.success(), "ekip {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };

    let true_bin = ["/usr/bin/true", "/bin/true"].into_iter().find(|p| std::path::Path::new(p).exists()).unwrap();
    run(&["init", "--as", "ada"]);
    run(&["body", "claude", "--", true_bin]);
    let spawned: Value = serde_json::from_str(
        run(&["spawn", "--name", "sweeper", "--label", "sweeper", "--body", "claude", "--seed", "keep repo tidy", "--as", "ada"]).trim(),
    )
    .unwrap();
    let agent_key = spawned["key"].as_str().unwrap().to_string();
    run(&["subscribe", "--timer", "60000", "--repeat", "--as", "sweeper"]);

    let json_stdout = run(&["schedules"]);
    let lines: Vec<Value> = json_stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["by"].as_str(), Some(agent_key.as_str()));
    assert_eq!(lines[0]["label"].as_str(), Some("sweeper"));
    assert_eq!(lines[0]["every"].as_u64(), Some(60_000));

    let table = run(&["schedules", "--table"]);
    assert!(table.contains("AGENT") && table.contains("TRIGGERS") && table.contains("STATUS"), "{table}");
    assert!(table.contains("sweeper") && table.contains("every 1m") && table.contains("never") && table.contains("ok"), "{table}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn schedules_drops_undone_agents_and_flags_self_stopped_standing_agents() {
    let mut w = world_with("owed-undone-stopped", Tuning { timer_floor_ms: 10_000, ..Tuning::default() });
    let a = w
        .ada()
        .spawn_labelled(Some("quitter"), Some("quitter"), "watch on timer", "stand-in", &w.on_board(), None)
        .unwrap();
    let b = w
        .ada()
        .spawn_labelled(Some("retired"), Some("retired"), "watch on timer", "stand-in", &w.on_board(), None)
        .unwrap();
    let c = w
        .ada()
        .spawn_labelled(Some("undone-bot"), Some("undone-bot"), "watch on timer", "stand-in", &w.on_board(), None)
        .unwrap();

    // All three arm repeating timers.
    w.advance(SETTLE);
    let sa = w.last(&a);
    let sb = w.last(&b);
    let sc = w.last(&c);
    let sub_a = w.ok(&sa, "subscribe", json!({ "timer": 10_000, "repeat": true }))["id"].as_str().unwrap().to_string();
    let sub_b = w.ok(&sb, "subscribe", json!({ "timer": 10_000, "repeat": true }))["id"].as_str().unwrap().to_string();
    let _sub_c = w.ok(&sc, "subscribe", json!({ "timer": 10_000, "repeat": true }));
    w.end(&sa);
    w.end(&sb);
    w.end(&sc);
    assert_eq!(w.node.k.schedules(10_000).unwrap().len(), 3);

    // 1. Agent `c` is undone by the person -> disappears from schedules (never stuck overdue!).
    w.ada().undo(&c.id).unwrap();
    let after_undo = w.node.k.schedules(10_000).unwrap();
    assert!(!after_undo.iter().any(|s| s.by == c.key), "undone agent must leave schedules(): {after_undo:?}");

    // 2. Agent `b`'s schedule is stopped by the person -> cleanly retired, not flagged as stopped.
    w.ada().unsubscribe(&sub_b).unwrap();
    let after_person_stop = w.node.k.schedules(10_000).unwrap();
    assert!(!after_person_stop.iter().any(|s| s.by == b.key), "person-stopped schedule stays cleanly retired: {after_person_stop:?}");

    // 3. Agent `a` stops its OWN repeating schedule and ends unarmed -> flagged as stopped!
    w.advance(10_000);
    let sa2 = w.last_shot(&a, 2);
    w.ok(&sa2, "subscribe", json!({ "stop": sub_a }));
    w.end(&sa2);

    let after_self_stop = w.node.k.schedules(10_000).unwrap();
    let row = after_self_stop.iter().find(|s| s.by == a.key).expect("self-stopped standing agent must appear in owed view");
    assert!(row.stopped, "{row:?}");
    assert_eq!(row.attention(w.now()), Some("stopped"));
    assert_eq!(row.overdue_ms(w.now() + 999_999), None);

    // Undoing `a` clears the stopped alert.
    w.ada().undo(&a.id).unwrap();
    assert!(w.node.k.schedules(10_000).unwrap().is_empty());
}
