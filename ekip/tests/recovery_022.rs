//! Offline scheduler and wake fences. Stand-in bodies and a real signed log.
mod common;
#[path = "common/world.rs"]
mod world;
use kernel::agent::{Agent, How};
use kernel::body::{Body, Ended, Profile};
use kernel::node::{Node, Options};
use kernel::wake::{Config, Trigger};
use kernel::{Filter, Kernel};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{atomic::Ordering, Arc};
use world::*;

fn signal(w: &World, a: &Agent) -> Value {
    let v = w.node.inspect(Some("agents"));
    v["agents"].as_array().unwrap().iter().find(|r| r["key"] == a.key).unwrap()["last_signal"].clone()
}

#[test]
fn refusal_is_structured_not_a_word_in_an_answer() {
    for (stop, reason) in [("refusal", "policy_refusal"), ("end_turn", "ended")] {
        let mut w = world("022-harness");
        let a = w.spawn("reader", "");
        w.advance(SETTLE);
        let s = w.last(&a);
        let mut ended = Ended::new(true, "private detail");
        ended.trace = Some(json!({"stop":stop,"text":"I refuse; private detail"}));
        ended.said = Some("I refuse".into());
        *s.over.lock().unwrap() = Some(ended);
        w.tick();
        let sig = signal(&w, &a);
        assert_eq!(sig["reason"], reason);
        assert_eq!(sig["wake"], s.wake);
        let pulse = kernel::views::pulse_at(&w.node.k, 10, w.now()).unwrap();
        assert_eq!(pulse["waits"][0]["last_signal"], sig);
        assert!(!sig.to_string().contains("private"));
        w = restart(w);
        assert_eq!(sig, signal(&w, &a));
    }
}

// Use two distinct local bodies under different names. No network or provider setup.
fn restart(mut w: World) -> World {
    drop(w.node);
    let k = Kernel::open_with(&w.dir, setup(&w.time)).unwrap();
    let bodies: BTreeMap<String, Box<dyn Body>> = ["stand-in", "backup"]
        .into_iter()
        .map(|name| (name.to_string(), Box::new(w.stage.clone()) as Box<dyn Body>))
        .collect();
    let wake = Config {
        window_ms: WINDOW,
        jitter_ms: JITTER,
        rest_ms: 0,
        timer_floor_ms: 0,
        person_slots: 0,
        ..Config::default()
    };
    let opts = Options {
        wake,
        habitats: Some(w.dir.join("habitats")),
        profile: Profile::Plain,
        ..Options::default()
    };
    let time = w.time.clone();
    w.node = Node::new(
        k,
        Arc::new(move || time.load(Ordering::SeqCst)),
        opts,
        bodies,
        "http://127.0.0.1:0/mcp".into(),
        Default::default(),
    )
    .unwrap();
    w
}

fn worker(w: &mut World, owner: &Agent, name: &str, body: &str) -> Agent {
    let worker = w.ada().spawn(Some(name), "", body, &w.on_board(), None).unwrap();
    w.first_wake(
        &worker,
        Some(json!({"repeat":true,"filter":{"in":[w.board],"by":[owner.key],"tags":[format!("worker-{}",worker.key)]}})),
    );
    worker
}

fn start() -> (World, Agent, Agent, Agent, Shot, Value) {
    let mut w = world("022-pool");
    w = restart(w);
    let owner = w.spawn("boss", "");
    w.advance(SETTLE);
    let shot = w.last(&owner);
    let a = worker(&mut w, &owner, "one", "stand-in");
    let b = worker(&mut w, &owner, "two", "backup");
    let req = json!({"space":w.board,"body":r#"{"revision":"r1","checkpoint":"state1","budget":17}"#,"assignment":{"task":"job_1","worker":a.key}});
    (w, owner, a, b, shot, req)
}

// Exercise the actual kernel wake and close records. Supply a fixture for the
// bounded proxy observation, tested separately through the HTTP proxy.
fn fail(w: &World, agent: &Agent, prior: &str, reason: &str, work: bool) -> String {
    let k = &w.node.k;
    let key = k.store.load_agent_key("one").unwrap();
    let triggers = k.triggers(agent, &key).unwrap();
    assert!(matches!(triggers.as_slice(),[Trigger::Event{id,..}] if id==prior), "{triggers:?}");
    let opened = k.open_wake(agent, &key, &triggers, false, &Default::default()).unwrap();
    if work {
        k.session(key).emit(&w.board, "proposal", &[], &[], None, None).unwrap();
    }
    let trace = json!({"observed":{"outcome":{"reason":reason,"source":"provider","retry_at_ms":null}}});
    k.close_wake_with(
        &opened.wake,
        How::Failed,
        &BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]),
        Some(&trace),
    )
    .unwrap();
    opened.wake
}

#[test]
fn one_handoff_survives_restart_duplicate_ack_and_stale_owner() {
    let (mut w, owner, a, b, shot, req) = start();
    let first = w.ok(&shot, "emit", req.clone());
    assert_eq!(first, w.ok(&shot, "emit", req.clone()));
    let mut extra = req.clone();
    extra["assignment"]["task"] = json!("job_2");
    assert!(!w.call(&shot, "emit", extra).ok, "don't batch two independent tasks into one wake");
    let mut transfer = req.clone();
    transfer["assignment"]["worker"] = json!(b.key);
    transfer["assignment"]["previous"] = first["id"].clone();
    transfer["assignment"]["failed_wake"] = json!("not-a-wake");
    assert!(!w.call(&shot, "emit", transfer.clone()).ok);
    let wake = fail(&w, &a, first["id"].as_str().unwrap(), "provider_unavailable", false);
    assert_eq!(signal(&w, &a)["no_work"], true);
    assert!(
        !w.call(&shot, "emit", transfer.clone()).ok,
        "a different wake cannot authorize the transfer"
    );
    transfer["assignment"]["failed_wake"] = json!(wake);
    w = restart(w);
    w.ada().wake(&owner.key, None, None).unwrap();
    w.advance(SETTLE);
    let boss = w.last(&owner);
    assert_ne!(boss.wake, shot.wake);
    let mut changed = transfer.clone();
    changed["body"] = json!("different budget");
    assert!(!w.call(&boss, "emit", changed).ok);
    let second = w.ok(&boss, "emit", transfer.clone());
    assert_ne!(first, second);
    assert_eq!(second, w.ok(&boss, "emit", transfer.clone()));
    assert!(!w.call(&boss, "emit", req).ok);
    w = restart(w);
    w.ada().wake(&owner.key, None, None).unwrap();
    w.advance(SETTLE);
    let boss = w.last(&owner);
    assert_eq!(second, w.ok(&boss, "emit", transfer));
    let events = common::all(
        &w.ada(),
        &Filter {
            spaces: vec![w.board.clone()],
            tags: vec!["ekip-assignment-v1".into()],
            ..Default::default()
        },
    );
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event.body, events[1].event.body);
    assert!(events[1].event.tags.contains(&"attempt-2".into()));
    assert_eq!(w.shots(&a).len(), 1, "primary should have only its bootstrap model session");
    assert_eq!(w.shots(&b).len(), 2, "one backup wake after bootstrap");
}

#[test]
fn withdrawing_a_handoff_does_not_restore_the_former_owner() {
    let (mut w, owner, a, b, shot, req) = start();
    let first = w.ok(&shot, "emit", req.clone());
    let wake = fail(&w, &a, first["id"].as_str().unwrap(), "provider_unavailable", false);
    let mut transfer = req.clone();
    transfer["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":wake});
    let second = w.ok(&shot, "emit", transfer.clone());
    w.ada().undo(second["id"].as_str().unwrap()).unwrap();
    w = restart(w);
    w.ada().wake(&owner.key, None, None).unwrap();
    w.advance(SETTLE);
    let boss = w.last(&owner);
    for request in [req, transfer] {
        let reply = w.call(&boss, "emit", request);
        assert!(!reply.ok && reply.value["error"].as_str().unwrap().contains("withdrawn"), "{:?}", reply.value);
    }
    assert_eq!(w.shots(&b).len(), 1);
}

#[test]
fn a_provider_retry_window_survives_restart() {
    let (mut w, owner, a, b, shot, mut req) = start();
    let first = w.ok(&shot, "emit", req.clone());
    let k = &w.node.k;
    let key = k.store.load_agent_key("one").unwrap();
    let triggers = k.triggers(&a, &key).unwrap();
    let opened = k.open_wake(&a, &key, &triggers, false, &Default::default()).unwrap();
    let retry = w.now() + 120_000;
    let trace = json!({"observed":{"outcome":{"reason":"provider_unavailable","source":"provider","retry_at_ms":retry}}});
    let usage = BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]);
    k.close_wake_with(&opened.wake, How::Failed, &usage, Some(&trace)).unwrap();
    req["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":opened.wake});
    w = restart(w);
    w.ada().wake(&owner.key, None, None).unwrap();
    w.advance(SETTLE);
    let boss = w.last(&owner);
    assert_eq!(signal(&w, &a)["retry_at_ms"], retry);
    w.advance(retry - w.now() - 1);
    assert!(!w.call(&boss, "emit", req.clone()).ok);
    w.advance(1);
    w.ok(&boss, "emit", req);
}

#[test]
fn refusals_ambiguity_and_partial_progress_never_transfer() {
    for (reason, worked) in [
        ("policy_refusal", false),
        ("authentication_required", false),
        ("unknown", false),
        ("rate_limited", false),
        ("provider_unavailable", true),
    ] {
        let (mut w, _, a, b, shot, mut req) = start();
        let first = w.ok(&shot, "emit", req.clone());
        let wake = fail(&w, &a, first["id"].as_str().unwrap(), reason, worked);
        req["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":wake});
        assert!(!w.call(&shot, "emit", req).ok);
    }
}

#[test]
fn a_refusal_does_not_spend_or_replay_an_unused_timer_on_restart() {
    let mut w = world("022-stop");
    let a = w.spawn("worker", "");
    w.first_wake(&a, Some(json!({"timer":500})));
    w.advance(700);
    let s = w.last(&a);
    let mut ended = Ended::new(false, "not a classification");
    ended.usage = BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]);
    ended.trace = Some(json!({"stop":"refusal"}));
    *s.over.lock().unwrap() = Some(ended);
    w.tick();
    let sig = signal(&w, &a);
    assert_eq!(sig["reason"], "policy_refusal");
    w.advance(61_000);
    assert_eq!(w.shots(&a).len(), 2);
    w = restart(w);
    w.advance(121_000);
    assert_eq!(w.shots(&a).len(), 2);
    assert_eq!(signal(&w, &a), sig);
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&a).len(), 3);
}

/// Nobody has to wake each agent by hand after the sign-in is renewed or the limit passes.
#[test]
fn a_missing_sign_in_is_tried_again_without_a_person() {
    let mut w = world("022-sign-in");
    let a = w.spawn("worker", "");
    w.first_wake(&a, Some(json!({"timer":500})));
    w.advance(700);
    let mut ended = Ended::new(false, "signed out");
    ended.usage = BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]);
    ended.signed_out = true;
    *w.last(&a).over.lock().unwrap() = Some(ended);
    w.tick();
    assert_eq!(signal(&w, &a)["reason"], "authentication_required");
    assert_eq!(w.shots(&a).len(), 2);
    w.advance(61_000);
    assert_eq!(w.shots(&a).len(), 3);
}

/// A retry time the proxy cannot read is kept as the last moment there is.
#[test]
fn a_provider_can_hold_an_agent_for_an_hour_at_most() {
    let mut w = world("022-hold");
    w = restart(w);
    let a = w.ada().spawn(Some("one"), "", "stand-in", &w.on_board(), None).unwrap();
    w.first_wake(&a, Some(json!({"timer":500})));
    w.advance(700);
    let mut ended = Ended::new(false, "limited");
    ended.usage = BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]);
    *w.last(&a).over.lock().unwrap() = Some(ended);
    w.tick();
    let k = &w.node.k;
    let key = k.store.load_agent_key("one").unwrap();
    let triggers = k.triggers(&a, &key).unwrap();
    let opened = k.open_wake(&a, &key, &triggers, false, &Default::default()).unwrap();
    let trace = json!({"observed":{"outcome":{"reason":"rate_limited","source":"provider","retry_at_ms":kernel::event::MAX_SAFE}}});
    let usage = BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)]);
    k.close_wake_with(&opened.wake, How::Failed, &usage, Some(&trace)).unwrap();
    w = restart(w);
    let before = w.shots(&a).len();
    w.advance(59 * 60_000);
    assert_eq!(w.shots(&a).len(), before, "the provider's word is kept for a while");
    w.advance(2 * 60_000);
    assert_eq!(w.shots(&a).len(), before + 1, "and not for ever");
}

#[test]
fn the_scheduler_cannot_move_a_checkpoint_to_a_worker_with_different_grants() {
    let (mut w, _, a, b, shot, mut req) = start();
    let first = w.ok(&shot, "emit", req.clone());
    let wake = fail(&w, &a, first["id"].as_str().unwrap(), "provider_unavailable", false);
    let additional = w.ada().create_space("extra", kernel::Rule::Open, None).unwrap();
    w.ada().grant(&b.key, kernel::What::Read, Some(&additional), false).unwrap();
    req["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":wake});
    let reply = w.call(&shot, "emit", req);
    assert!(
        !reply.ok && reply.value["error"].as_str().unwrap().contains("grants differ"),
        "{:?}",
        reply.value
    );
}

#[test]
fn missing_counters_or_an_unrelated_wake_are_not_transfer_evidence() {
    for unrelated in [false, true] {
        let (mut w, _, a, b, shot, mut req) = start();
        let first = w.ok(&shot, "emit", req.clone());
        let k = &w.node.k;
        let key = k.store.load_agent_key("one").unwrap();
        let triggers = if unrelated {
            vec![Trigger::Spawn]
        } else {
            k.triggers(&a, &key).unwrap()
        };
        let opened = k.open_wake(&a, &key, &triggers, false, &Default::default()).unwrap();
        let usage = if unrelated {
            BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)])
        } else {
            BTreeMap::new()
        };
        let trace = json!({"observed":{"outcome":{"reason":"provider_unavailable","source":"provider","retry_at_ms":null}}});
        k.close_wake_with(&opened.wake, How::Failed, &usage, Some(&trace)).unwrap();
        req["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":opened.wake});
        assert!(!w.call(&shot, "emit", req).ok);
    }
}

fn steer(w: &World, settings: Value) -> String {
    w.ada().set_recovery(&w.board, &serde_json::from_value(settings).unwrap()).unwrap().id
}

#[test]
fn live_steering_survives_rebuild_and_overrides_only_the_requested_fields() {
    let (mut w, owner, _, _, shot, mut request) = start();
    let read = json!({"recovery":"board"});
    let set = json!({"space":"board","recovery":{"max_attempts":2, "prefer":["backup"], "target_parallelism":3}});
    let defaults = w.ok(&shot, "emit", set.clone());
    assert_eq!(defaults, w.ok(&shot, "emit", set));
    let before = w.ok(&shot, "query", read.clone());
    request["assignment"]["strategy_revision"] = before["revision"].clone();
    let pause = steer(&w, json!({"paused":true,"prefer":["stand-in"]}));
    // A coordinator can keep updating its own layer during a human pause.
    w.ok(&shot, "emit", json!({"space":"board","recovery":{"paused":false,"prefer":["backup"],"target_parallelism":2}}));
    let paused = w.ok(&shot, "query", read.clone());
    assert_eq!(paused["effective"], json!({"paused":true,"prefer":["stand-in"],"target_parallelism":2}));
    assert!(!w.call(&shot, "emit", request.clone()).ok);
    w.node.k.rebuild().unwrap();
    w = restart(w);
    w.ada().wake(&owner.key, None, None).unwrap();
    w.advance(SETTLE);
    let next = w.last(&owner);
    assert_eq!(w.ok(&next, "query", read.clone()), paused);
    let mut legacy = request.clone();
    legacy["assignment"].as_object_mut().unwrap().remove("strategy_revision");
    assert!(!w.call(&next, "emit", legacy).ok);
    w.ada().undo(&pause).unwrap();
    let current = w.ok(&next, "query", read);
    assert_eq!(current["effective"], json!({"paused":false,"prefer":["backup"],"target_parallelism":2}));
    assert!(!w.call(&next, "emit", request.clone()).ok, "old decision after strategy change");
    request["assignment"]["strategy_revision"] = current["revision"].clone();
    let id = w.ok(&next, "emit", request.clone());
    steer(&w, json!({"paused":true}));
    assert_eq!(w.ok(&next, "emit", request), id, "lost acknowledgement is still safe");
}

#[test]
fn a_new_cooldown_or_attempt_limit_applies_before_transfer_even_for_older_callers() {
    let (mut w, _, a, b, shot, mut request) = start();
    let first = w.ok(&shot, "emit", request.clone());
    let wake = fail(&w, &a, first["id"].as_str().unwrap(), "provider_unavailable", false);
    request["assignment"] = json!({"task":"job_1","worker":b.key,"previous":first["id"],"failed_wake":wake});
    steer(&w, json!({"max_attempts":1}));
    assert!(!w.call(&shot, "emit", request.clone()).ok);
    steer(&w, json!({"cooldown_ms":10_000}));
    w.advance(9_999);
    assert!(!w.call(&shot, "emit", request.clone()).ok);
    w.advance(1);
    w.ok(&shot, "emit", request);
}

#[test]
fn coordinator_defaults_are_private_to_the_writer_for_routing_and_do_not_spill_across_spaces() {
    let mut w = world("022-isolation");
    let a = w.spawn("a", "");
    let b = w.spawn("b", "");
    w.advance(SETTLE);
    let (first, second) = (w.last(&a), w.last(&b));
    w.ok(&first, "emit", json!({"space":"board","recovery":{"max_attempts":1}}));
    w.ok(&second, "emit", json!({"space":"board","recovery":{"max_attempts":6}}));
    let read = json!({"recovery":"board"});
    assert_eq!(w.ok(&first, "query", read.clone())["effective"]["max_attempts"], 1);
    assert_eq!(w.ok(&second, "query", read.clone())["effective"]["max_attempts"], 6);
    steer(&w, json!({"max_attempts":2}));
    for shot in [&first, &second] {
        assert_eq!(w.ok(shot, "query", read.clone())["effective"]["max_attempts"], 2);
    }
    let private = w.ada().create_space("elsewhere", kernel::Rule::Open, None).unwrap();
    assert!(w.ada().recovery_strategy(&private, &a.key).unwrap().human.max_attempts.is_none());
    assert!(!w.call(&first, "query", json!({"recovery":private})).ok);
    for invalid in [json!({"max_attempts":0}),json!({"prefer":["a","a"]}),json!({"paused":null}),json!({"allow_refusal":true})] {
        assert!(!w.call(&first, "emit", json!({"space":"board","recovery":invalid})).ok);
    }
    assert!(!w.call(&first, "emit", json!({"space":"board","body":"{}","tags":["ekip-recovery-v1"]})).ok);
    assert_eq!(w.ok(&first, "query", read)["effective"]["max_attempts"], 2);
}

#[test]
fn a_person_can_wake_a_parked_coordinator_without_a_polling_loop() {
    let mut w = world("022-steer");
    let agent = w.spawn("boss", "");
    w.first_wake(&agent, Some(json!({"repeat":true,"filter":{"in":["board"],"origin":"person","tags":["ekip-recovery-v1"]}})));
    let id = steer(&w, json!({"prefer":["backup"]}));
    assert_eq!(id, steer(&w, json!({"prefer":["backup"]})));
    w.advance(SETTLE);
    let s = w.last_shot(&agent, 2);
    assert_eq!(w.ok(&s, "query", json!({"recovery":"board"}))["effective"]["prefer"], json!(["backup"]));
    w.ok(&s, "emit", json!({"space":"board","recovery":{"target_parallelism":1}}));
    w.end(&s);
    w.advance(SETTLE);
    assert_eq!(w.shots(&agent).len(), 2);
    steer(&w, json!({}));
    w.advance(SETTLE);
    w.last_shot(&agent, 3);
}

#[test]
fn a_coordinator_cannot_commit_a_stale_interpretation_of_a_persons_request() {
    let (mut w, _, _, _, shot, _) = start();
    let read = json!({"recovery":"board"});
    let before = w.ok(&shot, "query", read.clone());
    let mut edit = json!({"space":"board","recovery":{"target_parallelism":2},"recovery_revision":before["revision"]});
    steer(&w, json!({"target_parallelism":1,"paused":true}));
    let rejected = w.call(&shot, "emit", edit.clone());
    assert!(!rejected.ok && rejected.value["error"].as_str().unwrap().contains("strategy changed"));
    let current = w.ok(&shot, "query", read.clone());
    assert_eq!(current["swarm"], json!({}));
    edit["recovery_revision"] = current["revision"].clone();
    w.ok(&shot, "emit", edit);
    let view = w.ok(&shot, "query", read);
    assert_eq!(view["swarm"]["target_parallelism"], 2);
    assert_eq!(view["effective"], json!({"target_parallelism":1,"paused":true}));
    assert!(!w.call(&shot, "emit", json!({"space":"board","body":"oops","recovery_revision":"stale"})).ok);
}
