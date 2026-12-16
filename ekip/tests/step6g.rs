//! Step 6g: when a child session fails or hits its cap, the kernel wakes the agent that spawned
//! it (ordinary trigger: batches across children, respects window/rest, never taints), excluding
//! children whose spawn was undone.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::body::Ended;
use kernel::lens::Why;
use kernel::What;
use serde_json::json;
use world::*;

fn spawn_orchestrator(w: &mut World) -> kernel::agent::Agent {
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    gives[1].pass = true;
    w.ada().spawn(Some("orch"), "coordinate", "stand-in", &gives, None).unwrap()
}

fn finish_shot(shot: &Shot, ok: bool, detail: &str) {
    *shot.over.lock().unwrap() = Some(Ended::new(ok, detail));
}

#[test]
fn a_failed_child_session_wakes_its_spawner_once_with_clean_digest() {
    let mut w = world("6g-child-failed");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "review-1",
            "seed": "review the patch",
            "grants": [
                { "what": "read", "space": w.board.clone() },
                { "what": "write", "space": w.board.clone() }
            ]
        }),
    );
    let child_key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == child_key).unwrap();
    // Orchestrator subscribes with a long 20-minute timer and ends.
    w.ok(&o_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "timer": 1_200_000 }));
    w.end(&o_shot);

    // Child wakes and fails (e.g., 401 unauthorized).
    w.advance(SETTLE);
    let c_shot = w.last(&child);
    let failed_wake = c_shot.wake.clone();
    finish_shot(&c_shot, false, "401 unauthorized");

    // Orchestrator should wake after SETTLE without waiting 20 minutes.
    w.advance(SETTLE);
    let shots = w.shots(&orch);
    assert_eq!(shots.len(), 2, "orchestrator should wake on child failure");
    let woke = shots.last().unwrap();
    assert!(!woke.digest.tainted, "kernel-observed child failure must not taint spawner");
    assert!(
        matches!(&woke.digest.why[..], [Why::ChildFailed { agent, wake, how }] if agent == &child.id && wake == &failed_wake && how == "failed"),
        "unexpected why: {:?}",
        woke.digest.why
    );
    assert_eq!(woke.digest.failed_children.len(), 1);
    let f = &woke.digest.failed_children[0];
    assert_eq!(f.agent, child.id);
    assert_eq!(f.key, child.key);
    assert_eq!(f.label.as_deref(), Some("review-1"));
    assert_eq!(f.body, "stand-in");
    assert_eq!(f.wake, failed_wake);
    assert_eq!(f.how, "failed");

    let rendered = woke.digest.render();
    assert!(rendered.contains("review-1") && rendered.contains("failed"), "{rendered}");

    // Once handled, ending the session does not wake the orchestrator again.
    w.end(woke);
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&orch).len(), 2, "must not re-wake for the same failed child session");
}

#[test]
fn multiple_failed_children_batch_into_one_spawner_wake() {
    let mut w = world("6g-child-failed-batch");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let mut children = Vec::new();
    for label in ["review-a", "review-b"] {
        let spawned = w.ok(
            &o_shot,
            "spawn",
            json!({
                "body": "stand-in",
                "label": label,
                "seed": "review",
                "grants": [{ "what": "read", "space": w.board.clone() }]
            }),
        );
        let key = spawned["agent"].as_str().unwrap().to_string();
        children.push(w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap());
    }
    w.end(&o_shot);

    w.advance(SETTLE);
    for child in &children {
        let c_shot = w.last(child);
        finish_shot(&c_shot, false, "auth expired");
    }

    w.advance(SETTLE);
    let shots = w.shots(&orch);
    assert_eq!(shots.len(), 2, "both child failures should batch into one spawner wake");
    let woke = shots.last().unwrap();
    assert_eq!(woke.digest.failed_children.len(), 2);
    let labels: Vec<Option<&str>> = woke.digest.failed_children.iter().map(|f| f.label.as_deref()).collect();
    assert!(labels.contains(&Some("review-a")) && labels.contains(&Some("review-b")), "{labels:?}");
}

#[test]
fn an_undone_child_capped_on_stop_does_not_wake_its_spawner() {
    let mut w = world("6g-child-undone-no-wake");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "temp-worker",
            "seed": "do work",
            "grants": [{ "what": "read", "space": w.board.clone() }]
        }),
    );
    let child_key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == child_key).unwrap();
    w.end(&o_shot);

    // Let child open, then person undoes its spawn while open (node reaps it as How::Capped).
    w.advance(SETTLE);
    let _c_shot = w.last(&child);
    w.ada().undo(&child.id).unwrap();

    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&orch).len(), 1, "undoing a child must not trigger a ChildFailed wake");
}

#[test]
fn a_child_that_keeps_failing_stops_waking_its_spawner_after_three() {
    let mut w = world("6g-child-failed-streak");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "broken",
            "seed": "work",
            "grants": [{ "what": "read", "space": w.board.clone() }]
        }),
    );
    let key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    w.end(&o_shot);

    // Each failure of the child wakes the spawner, up to STUCK_AFTER in a row.
    let mut woken = 1;
    for round in 0..(kernel::agent::STUCK_AFTER as usize + 2) {
        w.advance(SETTLE);
        // A failed child is not woken again by itself: round 0 is its first wake; each later
        // round needs a fresh (plain, not a mention, which would reset the streak) board event.
        if round > 0 {
            w.ada().emit(&w.board, kernel::Content::Text(format!("try again {round}")), &[], &[], None, None).unwrap();
            w.advance(SETTLE);
        }
        let c_shot = w.last_shot(&child, round + 1);
        // The child subscribes to the board so that a board event can wake it after it fails.
        w.ok(&c_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] } }));
        finish_shot(&c_shot, false, "401 unauthorized");
        w.advance(SETTLE);
        let shots = w.shots(&orch);
        if round < kernel::agent::STUCK_AFTER as usize {
            woken += 1;
            assert_eq!(shots.len(), woken, "failure {round} should wake the spawner");
            // The wake source is asserted directly: only a ChildFailed for this child.
            assert!(
                matches!(&shots.last().unwrap().digest.why[..], [Why::ChildFailed { agent, .. }] if agent == &child.id),
                "unexpected why: {:?}",
                shots.last().unwrap().digest.why
            );
            w.end(shots.last().unwrap());
        } else {
            assert_eq!(shots.len(), woken, "failure {round} is past the cap and must not wake it");
        }
    }
}

#[test]
fn a_person_mention_of_the_child_resets_the_failure_streak() {
    let mut w = world("6g-child-failed-mention-reset");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "broken",
            "seed": "work",
            "grants": [{ "what": "read", "space": w.board.clone() }]
        }),
    );
    let key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    w.end(&o_shot);

    let rounds = kernel::agent::STUCK_AFTER as usize + 2;
    let mut woken = 1;
    for round in 0..rounds {
        w.advance(SETTLE);
        if round > 0 {
            // A person's mention of the child: wakes it, and resets the streak as of that point.
            let tag = kernel::lens::mention(&child.key);
            w.ada().emit(&w.board, kernel::Content::Text(format!("again {round}")), &[], &[tag], None, None).unwrap();
            w.advance(SETTLE);
        }
        let c_shot = w.last_shot(&child, round + 1);
        finish_shot(&c_shot, false, "401 unauthorized");
        w.advance(SETTLE);
        let shots = w.shots(&orch);
        woken += 1;
        assert_eq!(shots.len(), woken, "failure {round}: a mention before each keeps the streak at one");
        assert!(
            matches!(&shots.last().unwrap().digest.why[..], [Why::ChildFailed { agent, .. }] if agent == &child.id),
            "unexpected why: {:?}",
            shots.last().unwrap().digest.why
        );
        w.end(shots.last().unwrap());
    }
}

#[test]
fn a_later_clean_close_does_not_reset_an_earlier_failure_streak() {
    let mut w = world("6g-child-failed-later-clean-close");
    let orch = spawn_orchestrator(&mut w);
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "broken",
            "seed": "work",
            "grants": [{ "what": "read", "space": w.board.clone() }]
        }),
    );
    let key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    w.end(&o_shot);

    // Failures 1 to STUCK_AFTER each wake the spawner; the spawner ends each of those sessions.
    let n = kernel::agent::STUCK_AFTER as usize;
    for round in 0..n {
        w.advance(SETTLE);
        if round > 0 {
            w.ada().emit(&w.board, kernel::Content::Text(format!("try again {round}")), &[], &[], None, None).unwrap();
            w.advance(SETTLE);
        }
        let c_shot = w.last_shot(&child, round + 1);
        w.ok(&c_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] } }));
        finish_shot(&c_shot, false, "401 unauthorized");
        w.advance(SETTLE);
        let shots = w.shots(&orch);
        assert_eq!(shots.len(), round + 2, "failure {round} should wake the spawner");
        if round + 1 < n {
            w.end(shots.last().unwrap());
        }
    }
    // The spawner's last session stays open, so it is not woken while the next two sessions of
    // the child close: a failure past the cap, then a clean close.
    let open = w.shots(&orch).len();
    w.ada().emit(&w.board, kernel::Content::Text("fourth".into()), &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    let c_shot = w.last_shot(&child, n + 1);
    w.ok(&c_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] } }));
    finish_shot(&c_shot, false, "401 unauthorized");
    w.advance(SETTLE);
    w.ada().emit(&w.board, kernel::Content::Text("fifth".into()), &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    let c_shot = w.last_shot(&child, n + 2);
    finish_shot(&c_shot, true, "fine");
    w.advance(SETTLE);
    w.end(w.shots(&orch).last().unwrap());
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(
        w.shots(&orch).len(),
        open,
        "the failure past the cap must stay quiet after the child later closes clean"
    );
}
