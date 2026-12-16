//! The hub is shown what it is owed: a table in a spawner's digest, derived from the log.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::body::Ended;
use kernel::What;
use serde_json::json;
use world::*;

#[test]
fn a_spawner_is_shown_each_agent_it_spawned_and_its_pull_request() {
    let mut w = world("owed-table");
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    gives[1].pass = true;
    let orch = w.ada().spawn(Some("orch"), "coordinate", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    let spawned = w.ok(
        &o_shot,
        "spawn",
        json!({ "body": "stand-in", "label": "worker-1", "seed": "do it",
                "grants": [{ "what": "read", "space": w.board.clone() }, { "what": "write", "space": w.board.clone() }] }),
    );
    let child_key = spawned["agent"].as_str().unwrap().to_string();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == child_key).unwrap();
    w.ok(&o_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "timer": 1_200_000 }));
    w.end(&o_shot);

    w.advance(SETTLE);
    let c_shot = w.last(&child);
    w.ok(&c_shot, "emit", json!({ "space": w.board.clone(), "body": "opened https://github.com/o/r/pull/7 for review" }));
    *c_shot.over.lock().unwrap() = Some(Ended::new(false, "401 unauthorized"));

    w.advance(SETTLE);
    let woke = w.shots(&orch).last().unwrap().clone();
    assert_eq!(woke.digest.owed.len(), 1);
    let row = &woke.digest.owed[0];
    assert_eq!((row.key.as_str(), row.label.as_deref()), (child_key.as_str(), Some("worker-1")));
    assert_eq!(row.pr.as_deref(), Some("https://github.com/o/r/pull/7"));
    assert!(row.quiet_ms.is_some());
    let text = woke.digest.render();
    assert!(text.contains("what you are owed") && text.contains("\"worker-1\"") && text.contains("pull/7"), "{text}");

    // the child spawned nobody: it is shown no table
    let child_digest = w.shots(&child).last().unwrap().digest.clone();
    assert!(child_digest.owed.is_empty());
}

fn orchestrator(w: &mut World) -> (kernel::agent::Agent, Shot) {
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    gives[1].pass = true;
    let orch = w.ada().spawn(Some("orch"), "coordinate", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&orch);
    (orch, shot)
}

fn child_of(w: &mut World, shot: &Shot, label: &str) -> kernel::agent::Agent {
    let spawned = w.ok(
        shot,
        "spawn",
        json!({ "body": "stand-in", "label": label, "seed": "do it",
                "grants": [{ "what": "read", "space": w.board.clone() }, { "what": "write", "space": w.board.clone() }] }),
    );
    let key = spawned["agent"].as_str().unwrap().to_string();
    w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap()
}

#[test]
fn a_link_the_spawner_cannot_read_is_not_shown_and_the_time_is_the_kernels() {
    let mut w = world("owed-private");
    let (orch, o_shot) = orchestrator(&mut w);
    let child = child_of(&mut w, &o_shot, "worker-1");
    w.ok(&o_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "timer": 1_200_000 }));
    w.end(&o_shot);
    w.advance(SETTLE);
    let c_shot = w.last(&child);
    // the link is in the child's own journal, which its spawner cannot read
    w.ok(&c_shot, "emit", json!({ "space": child.id.clone(), "body": "secret https://github.com/o/r/pull/9" }));
    *c_shot.over.lock().unwrap() = Some(Ended::new(false, "401 unauthorized"));
    w.advance(SETTLE);
    let row = w.shots(&orch).last().unwrap().digest.owed[0].clone();
    assert_eq!(row.pr, None);
    // the kernel's clock is controlled here: a child that wrote moments ago is not days quiet
    assert!(row.quiet_ms.unwrap() < 24 * 3600 * 1000, "{:?}", row.quiet_ms);
}

#[test]
fn past_the_row_limit_the_newest_agents_are_shown_and_the_rest_counted() {
    let mut w = world_with("owed-many", Tuning { max_agents: 64, ..Tuning::default() });
    let (orch, o_shot) = orchestrator(&mut w);
    let labels: Vec<String> = (0..32).map(|i| format!("w{i:02}")).collect();
    let kids: Vec<_> = labels.iter().map(|l| child_of(&mut w, &o_shot, l)).collect();
    w.ok(&o_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "timer": 1_200_000 }));
    w.end(&o_shot);
    w.advance(SETTLE);
    // each child's first session ends, then something is written to the orchestrator
    let mut ended = std::collections::HashSet::new();
    for _ in 0..200 {
        w.advance(SETTLE);
        for k in &kids {
            if !ended.contains(&k.key) {
                if let Some(shot) = w.shots(k).last().cloned() {
                    w.end(&shot);
                    ended.insert(k.key.clone());
                }
            }
        }
        if ended.len() == kids.len() {
            break;
        }
    }
    assert_eq!(ended.len(), kids.len());
    let tag = format!("@{}", orch.key);
    w.ada().emit(&w.board, kernel::Content::Text("status?".into()), &[], &[tag], None, None).unwrap();
    for _ in 0..6 {
        w.advance(SETTLE);
    }
    let d = w.shots(&orch).last().unwrap().digest.clone();
    let shown: Vec<_> = d.owed.iter().map(|o| o.label.clone().unwrap()).collect();
    assert_eq!(shown, labels[2..], "the newest 30, oldest first");
    assert_eq!(d.owed_left_out, 2);
    assert!(d.render().contains("2 older agents"), "{}", d.render());
}

#[test]
fn an_old_pull_request_link_is_still_shown_after_many_newer_events() {
    let mut w = world("owed-old-link");
    let (orch, o_shot) = orchestrator(&mut w);
    let child = child_of(&mut w, &o_shot, "worker-1");
    w.ok(&o_shot, "subscribe", json!({ "filter": { "in": [w.board.clone()] }, "timer": 1_200_000 }));
    w.end(&o_shot);
    w.advance(SETTLE);
    let c_shot = w.last(&child);
    w.ok(&c_shot, "emit", json!({ "space": w.board.clone(), "body": "opened https://github.com/o/r/pull/7" }));
    for i in 0..60 {
        w.ok(&c_shot, "emit", json!({ "space": w.board.clone(), "body": format!("progress {i}") }));
    }
    *c_shot.over.lock().unwrap() = Some(Ended::new(false, "401 unauthorized"));
    w.advance(SETTLE);
    let row = w.shots(&orch).last().unwrap().digest.owed[0].clone();
    assert_eq!(row.pr.as_deref(), Some("https://github.com/o/r/pull/7"));
}
