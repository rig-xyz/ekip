//! Stress and regression tests for the Quality Factory kernel primitives:
//! - K1 / ST-2: active-only `max_agents` cap lets ephemeral pods recycle slots across 50+ workers
//!   while armed/pending/live agents remain bounded and undo frees a slot immediately.
//! - ST-1 (sleep case): a repeating timer that goes overdue across a long machine sleep fires
//!   exactly once on return (never N backlogged wakes) and settles cleanly back to 0 sessions.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::What;
use serde_json::json;
use world::*;

#[test]
fn k1_st2_ephemeral_pods_recycle_slots_across_50_workers_under_small_cap() {
    // Cap active agents at 6 (1 lead + 5 ephemeral workers per wave), then run 10 waves = 50 workers.
    let mut w = world_with("k1-st2", Tuning { max_agents: 6, ..Tuning::default() });
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &[Give::new(What::Spawn, None, true)], None).unwrap();
    w.advance(SETTLE);
    let mut lead_shot = w.last(&lead);

    let mut total_spawned = 0usize;
    for wave in 0..10 {
        let mut children = Vec::new();
        for i in 0..5 {
            let reply = w.ok(&lead_shot, "spawn", json!({ "label": format!("w{wave}-{i}"), "seed": "ephemeral", "body": "stand-in" }));
            children.push(reply["journal"].as_str().unwrap().to_string());
            total_spawned += 1;
        }
        // Cap is now saturated (1 live lead + 5 pending children = 6 active).
        let refused = w.call(&lead_shot, "spawn", json!({ "seed": "over-cap", "body": "stand-in" }));
        assert_eq!((refused.ok, refused.value["refused"].clone()), (false, json!(true)));
        let err = refused.value["error"].as_str().unwrap();
        assert!(err.contains("as many agents as it allows") && err.contains("unarmed"), "expected actionable refusal: {err}");

        // Arm the lead on a timer so it sleeps while the 5 children run and end unarmed.
        w.ok(&lead_shot, "subscribe", json!({ "timer": 10_000 }));
        w.end(&lead_shot);

        // Let every child take its first wake and end unarmed (no subscription).
        w.advance(SETTLE);
        let all_agents = w.node.k.agents().unwrap();
        for child_id in &children {
            let child = all_agents.iter().find(|a| &a.id == child_id).expect("child agent present");
            let shot = w.last(child);
            w.end(&shot);
        }
        w.tick();

        // Only the armed lead remains active; historical agents stay intact in the log.
        assert_eq!(w.node.k.active_agent_count().unwrap(), 1, "wave {wave}: unarmed children must not hold active slots");
        assert_eq!(w.node.k.agents().unwrap().len(), 1 + total_spawned, "historical agents remain auditable");

        // Advance past lead's timer so the next wave begins.
        w.advance(10_000 + SETTLE);
        lead_shot = w.last(&lead);
    }

    assert_eq!(total_spawned, 50);
    w.end(&lead_shot);
    w.tick();
    assert_eq!(w.node.k.active_agent_count().unwrap(), 0, "all agents unarmed -> 0 active");
}

#[test]
fn k1_armed_agents_still_count_and_undo_frees_slot_immediately() {
    let mut w = world_with("k1-armed-undo", Tuning { max_agents: 2, ..Tuning::default() });
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &[Give::new(What::Spawn, None, true)], None).unwrap();
    w.advance(SETTLE);
    let lead_shot = w.last(&lead);

    // Spawn one child and keep it armed on a repeating timer.
    let child_reply = w.ok(&lead_shot, "spawn", json!({ "label": "standing", "seed": "stay armed", "body": "stand-in" }));
    let child_id = child_reply["journal"].as_str().unwrap().to_string();
    w.ok(&lead_shot, "subscribe", json!({ "timer": 5_000 }));
    w.end(&lead_shot);

    w.advance(SETTLE);
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.id == child_id).unwrap();
    let child_shot = w.last(&child);
    w.ok(&child_shot, "subscribe", json!({ "timer": 60_000, "repeat": true }));
    w.end(&child_shot);
    w.tick();

    // Wake lead: child is armed, so 2 active slots are occupied -> spawning another is refused.
    w.advance(5_000 + SETTLE);
    let lead_shot2 = w.last(&lead);
    assert_eq!(w.node.k.active_agent_count().unwrap(), 2);
    let refused = w.call(&lead_shot2, "spawn", json!({ "seed": "blocked", "body": "stand-in" }));
    assert_eq!((refused.ok, refused.value["refused"].clone()), (false, json!(true)));

    // Undoing the armed child's spawn frees its slot immediately (no log format change).
    w.ok(&lead_shot2, "undo", json!({ "agent": child_id }));
    assert_eq!(w.node.k.active_agent_count().unwrap(), 1);
    w.ok(&lead_shot2, "spawn", json!({ "label": "replacement", "seed": "fresh", "body": "stand-in" }));
    assert_eq!(w.node.k.active_agent_count().unwrap(), 2);
    w.end(&lead_shot2);
}

#[test]
fn st1_sleep_repeating_timer_overdue_across_laptop_sleep_fires_exactly_once() {
    let mut w = world_with("st1-sleep", Tuning::default());
    let steward = w.spawn("steward", "watch quietly");
    let first = w.first_wake(&steward, Some(json!({ "timer": 60_000, "repeat": true })));
    assert_eq!(first.agent, steward.key);
    assert_eq!(w.shots(&steward).len(), 1);

    // Simulate the laptop sleeping for 6 hours (360 missed 1-minute intervals) in one jump.
    w.advance(6 * 3_600_000);
    assert_eq!(w.shots(&steward).len(), 2, "must wake once immediately on return from sleep");
    let awake = w.last_shot(&steward, 2);
    w.end(&awake);

    // Extra ticks right after closing must NOT fire a backlog of 359 missed intervals.
    for _ in 0..5 {
        w.advance(1_000);
    }
    assert_eq!(w.shots(&steward).len(), 2, "no ghost/backlog wake burst after sleep recovery");

    // After one normal interval (60s), it fires cleanly again.
    w.advance(60_000);
    assert_eq!(w.shots(&steward).len(), 3, "normal cadence resumes cleanly after sleep");
    let third = w.last_shot(&steward, 3);
    w.end(&third);
}

#[test]
fn check_body_uses_assumed_open_habitat_when_body_names_none() {
    use std::process::Command;

    let tmp = std::env::temp_dir().join(format!("ekip-check-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let swarm = tmp.join("swarm");
    let home = tmp.join("home");
    let state = tmp.join("state");
    std::fs::create_dir_all(&swarm).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();

    let ekip = env!("CARGO_BIN_EXE_ekip");
    let fake_acp = env!("CARGO_BIN_EXE_fake-acp");
    let run = |args: &[&str]| {
        Command::new(ekip)
            .args(args)
            .current_dir(&swarm)
            .env("HOME", &home)
            .env("EKIP_STATE", &state)
            .output()
            .expect("run ekip")
    };

    let init = run(&["init", "--as", "owner"]);
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));

    // Register an ACP body with NO --open / --sealed flag; on a 0.2.0 open-by-default swarm,
    // `assumed_habitat` is Open so `--check` must run it in an open habitat, not sealed.
    let add = run(&["body", "probe", "--acp", "--", fake_acp]);
    assert!(add.status.success(), "body add failed: {}", String::from_utf8_lossy(&add.stderr));

    let checked = run(&["body", "probe", "--check"]);
    let stdout = String::from_utf8_lossy(&checked.stdout);
    let stderr = String::from_utf8_lossy(&checked.stderr);
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(checked.status.success(), "body --check failed:\nstdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("probe: open in "), "expected open habitat check, got:\n{stdout}");
}
