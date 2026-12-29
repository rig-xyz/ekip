//! 0.2.4: a session the node's stop cut off is taken up again when the node is back, with nobody
//! typing anything. Any agent's, and only such a session: not one that ended, failed, was capped
//! or was refused, and not one an earlier build left behind.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::{Agent, Give, How};
use kernel::body::Ended;
use kernel::lens::{Caps, Why};
use kernel::node::{Note, BACKOFF_MAX_MS};
use kernel::recovery::CUT_OFF_MAX;
use kernel::wake::Trigger;
use kernel::{Kernel, What};
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

/// Stop the node in order, and leave it stopped.
fn stop(w: World) -> (std::path::PathBuf, std::sync::Arc<std::sync::atomic::AtomicU64>, Stage, String) {
    let World { dir, mut node, time, stage, board } = w;
    node.cancel_on_shutdown();
    drop(node);
    (dir, time, stage, board)
}

fn restart_after(w: World, meanwhile: impl FnOnce(&Kernel)) -> World {
    let (dir, time, stage, board) = stop(w);
    let k = Kernel::open_with(&dir, setup(&time)).unwrap();
    meanwhile(&k);
    let node = node_on(&dir, &time, &stage, k);
    World { dir, node, time, stage, board }
}

fn restart(w: World) -> World {
    restart_after(w, |_| {})
}

/// An agent that waits for posts tagged `brief`, once.
fn waits_for_a_brief(w: &mut World) -> Agent {
    let a = w.spawn("a", "");
    let board = w.board.clone();
    w.first_wake(&a, Some(json!({ "filter": { "in": [board], "tags": ["brief"] } })));
    a
}

/// Another agent posts a brief. Returns its id.
fn brief(w: &mut World) -> String {
    if w.node.k.store.load_agent_key("lead").is_err() {
        let lead = w.spawn("lead", "");
        w.first_wake(&lead, None);
    }
    w.as_agent("lead").emit(&w.board, "build it", &[], &["brief".into()], None, None).unwrap().id
}

fn opened(w: &World, a: &Agent) -> usize {
    w.shots(a).len()
}

/// However long it takes, no new session of this agent opens.
fn stays_closed(w: &mut World, a: &Agent) {
    let before = opened(w, a);
    for _ in 0..5 {
        w.advance(BACKOFF_MAX_MS + SETTLE);
    }
    assert_eq!(opened(w, a), before, "nothing should have woken it");
}

/// What a person reads on screen, as the node starts, of the agents that were cut off.
fn said(w: &World) -> String {
    w.node.notes.iter().filter(|n| matches!(n, Note::CutOff { .. })).map(|n| n.to_string()).collect::<Vec<_>>().join("\n")
}

fn told(w: &World, a: &Agent) -> String {
    let (_, untaken) = w.node.k.read_up_to(a).unwrap();
    kernel::prompt::untaken_line(&untaken)
}

#[test]
fn a_session_cut_off_by_a_stop_is_taken_up_again_once() {
    let mut w = world("resume-once");
    let a = waits_for_a_brief(&mut w);
    let id = brief(&mut w);
    w.advance(SETTLE);
    let cut = w.last_shot(&a, 2);
    let board = w.board.clone();
    let posted = w.ok(&cut, "emit", json!({ "space": board, "body": "half of it", "tags": ["change"] }))["id"].as_str().unwrap().to_string();

    // several starts before it had time to open are one wake, and so is what else is new
    let mut w = restart(restart(w));
    let line = told(&w, &a);
    assert!(line.contains(&cut.wake) && line.contains(&posted) && line.contains("cut off") && line.contains("second time"), "{line}");
    let more = brief(&mut w);
    w.advance(SETTLE);
    let again = w.last_shot(&a, 3);
    assert_eq!(again.digest.why, [Why::Event { id: id.clone() }], "for what the session it takes up was opened for");
    let shown: Vec<&str> = again.digest.items.iter().map(|s| s.id.as_str()).collect();
    assert!(shown.contains(&id.as_str()) && shown.contains(&more.as_str()), "{shown:?}");
    w.end(&again);
    assert_eq!(told(&w, &a), "");
    stays_closed(&mut w, &a);
    let mut w = restart(w);
    stays_closed(&mut w, &a);
}

#[test]
fn a_first_session_cut_off_by_a_crash_is_taken_up_again() {
    let w = world("resume-crash");
    let a = w.spawn("a", "do it");
    // a node that is killed closes nothing: its wake is still open when the next one starts
    let mut w = restart_after(w, |k| {
        let key = k.store.load_agent_key("a").unwrap();
        k.open_wake(&a, &key, &[Trigger::Spawn], false, &Caps::default()).unwrap();
    });
    assert!(told(&w, &a).contains("It posted nothing"));
    w.advance(SETTLE);
    let again = w.last_shot(&a, 1);
    assert_eq!(again.digest.why, [Why::Spawn]);
    w.end(&again);
    stays_closed(&mut w, &a);
}

#[test]
fn a_second_interruption_is_taken_up_too_for_the_same_reason() {
    let mut w = world("resume-twice");
    let a = waits_for_a_brief(&mut w);
    let id = brief(&mut w);
    w.advance(SETTLE);
    for n in 3..5 {
        w = restart(w);
        w.advance(SETTLE);
        let shot = w.last_shot(&a, n);
        assert_eq!(shot.digest.why, [Why::Event { id: id.clone() }]);
        assert!(shot.digest.items.iter().any(|s| s.id == id), "the brief is shown again");
    }
    let last = w.last(&a);
    w.end(&last);
    stays_closed(&mut w, &a);
}

#[test]
fn a_session_that_was_over_before_the_stop_is_not_taken_up() {
    let worked = || BTreeMap::from([("turns".to_string(), 3), ("tool_calls".to_string(), 2)]);
    let refused = Ended { trace: Some(json!({ "stop": "refusal" })), usage: nothing(), ..Ended::new(false, "refused") };
    let ways = [
        ("ended", Ended::new(true, "exit 0"), How::Ended),
        ("failed", Ended { usage: worked(), ..Ended::new(false, "broke off") }, How::Failed),
        ("capped", Ended { capped: true, usage: worked(), ..Ended::new(false, "its cap") }, How::Capped),
        ("refused", refused, How::Failed),
    ];
    for (name, over, how) in ways {
        // whether the node noticed before it was stopped, or is stopped in the same moment
        for noticed in [true, false] {
            let mut w = world(&format!("resume-not-{name}-{noticed}"));
            let a = waits_for_a_brief(&mut w);
            brief(&mut w);
            w.advance(SETTLE);
            *w.last_shot(&a, 2).over.lock().unwrap() = Some(over.clone());
            if noticed {
                w.tick();
            }
            let mut w = restart(w);
            assert_eq!(w.node.k.sessions().unwrap().last().unwrap().how, Some(how), "{name}, noticed: {noticed}");
            stays_closed(&mut w, &a);
        }
    }
}

#[test]
fn an_agent_undone_while_the_node_was_down_stays_down() {
    let mut w = world("resume-undone");
    let a = waits_for_a_brief(&mut w);
    brief(&mut w);
    w.advance(SETTLE);
    let mut w = restart_after(w, |k| {
        k.session_as("ada").unwrap().undo(&a.id).unwrap();
    });
    assert_eq!(said(&w), "");
    stays_closed(&mut w, &a);
}

#[test]
fn an_agent_cut_off_again_and_again_waits_for_a_person() {
    let mut w = world("resume-bound");
    let a = waits_for_a_brief(&mut w);
    brief(&mut w);
    w.advance(SETTLE);
    for n in 1..CUT_OFF_MAX as usize {
        w = restart(w);
        assert!(said(&w).contains("woken again"), "{}", said(&w));
        w.advance(SETTLE);
        assert_eq!(opened(&w, &a), 2 + n, "cut off {n} times, it is taken up again");
    }
    w = restart(w);
    assert!(said(&w).contains("a was cut off") && said(&w).contains("waits for you: `ekip wake a "), "{}", said(&w));
    assert_eq!(w.node.inspect(Some("agents"))["agents"].as_array().unwrap().iter().find(|r| r["key"] == a.key).unwrap()["needs_review"], true);
    stays_closed(&mut w, &a);
    let before = opened(&w, &a);
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last_shot(&a, before + 1);
    // a session that ends starts the count again
    w.end(&shot);
    brief(&mut w);
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    let mut w = restart(w);
    w.advance(SETTLE);
    assert_eq!(opened(&w, &a), before + 3);
}

/// A session that fails before it does anything takes nothing up: the work still waits, and is
/// tried later each time, also when the agent is armed on nothing.
#[test]
fn an_empty_failure_does_not_use_up_the_work() {
    let mut w = world("resume-empty");
    let a = waits_for_a_brief(&mut w);
    let id = brief(&mut w);
    w.advance(SETTLE);
    let mut w = restart(w);
    w.advance(SETTLE);
    *w.last_shot(&a, 3).over.lock().unwrap() = Some(Ended { usage: nothing(), ..Ended::new(false, "no network") });
    w.tick();
    w.advance(SETTLE);
    assert_eq!(opened(&w, &a), 3, "not at once");
    w.advance(BACKOFF_MAX_MS);
    let shot = w.last_shot(&a, 4);
    assert_eq!(shot.digest.why, [Why::Event { id }]);
    w.end(&shot);
    stays_closed(&mut w, &a);
}

fn nothing() -> BTreeMap<String, u64> {
    BTreeMap::from([("turns".to_string(), 0), ("tool_calls".to_string(), 0)])
}

/// The session that takes the work up settles it by ending or being capped, also when its body
/// says that it did nothing and it wrote nothing: one interruption is one more wake, not a loop.
#[test]
fn a_session_that_ends_or_is_capped_settles_the_work_even_if_it_did_nothing() {
    for (name, ok, capped) in [("ended", true, false), ("capped", false, true)] {
        let mut w = world(&format!("resume-settled-{name}"));
        let a = waits_for_a_brief(&mut w);
        brief(&mut w);
        w.advance(SETTLE);
        let mut w = restart(w);
        w.advance(SETTLE);
        *w.last_shot(&a, 3).over.lock().unwrap() = Some(Ended { capped, usage: nothing(), ..Ended::new(ok, name) });
        w.tick();
        stays_closed(&mut w, &a);
        let mut w = restart(w);
        assert_eq!(said(&w), "");
        stays_closed(&mut w, &a);
        assert_eq!(opened(&w, &a), 3, "{name}");
    }
}

/// A refusal settles it too: a person's later wake that fails empty does not bring it back.
#[test]
fn a_refusal_settles_the_work() {
    let mut w = world("resume-refused");
    let a = waits_for_a_brief(&mut w);
    brief(&mut w);
    w.advance(SETTLE);
    let mut w = restart(w);
    w.advance(SETTLE);
    *w.last_shot(&a, 3).over.lock().unwrap() = Some(Ended { trace: Some(json!({ "stop": "refusal" })), usage: nothing(), ..Ended::new(false, "refused") });
    w.tick();
    stays_closed(&mut w, &a);
    w.ada().wake(&a.key, None, None).unwrap();
    w.advance(SETTLE);
    *w.last_shot(&a, 4).over.lock().unwrap() = Some(Ended { usage: nothing(), ..Ended::new(false, "no network") });
    w.tick();
    stays_closed(&mut w, &a);
    let mut w = restart(w);
    stays_closed(&mut w, &a);
}

/// An agent that waits to be woken again holds no place under the limit on active agents: a
/// spawn can take it first, and the count passes the limit by that one.
#[test]
fn what_waits_to_be_taken_up_holds_no_place_under_the_agent_limit() {
    let mut w = world_with("resume-limit", Tuning { max_agents: 2, ..Tuning::default() });
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, true));
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &gives, None).unwrap();
    w.first_wake(&lead, Some(json!({ "timer": 3_600_000 })));
    let a = w.spawn("a", "");
    w.advance(SETTLE);
    assert_eq!(w.node.k.active_agent_count().unwrap(), 2);
    let mut w = restart(w);
    assert_eq!(w.node.k.active_agent_count().unwrap(), 1, "it waits, and is not counted");
    // a person's wake opens the lead at once, before the window of the other is over
    w.ada().wake(&lead.key, None, None).unwrap();
    w.tick();
    let (shot, one) = (w.last_shot(&lead, 2), json!({ "seed": "", "body": "stand-in" }));
    assert_eq!(opened(&w, &a), 1);
    w.ok(&shot, "spawn", one.clone());
    w.advance(SETTLE);
    assert_eq!(opened(&w, &a), 2, "it is taken up all the same");
    assert_eq!(w.node.k.active_agent_count().unwrap(), 3, "one over the limit of 2");
    assert!(!w.call(&shot, "spawn", one).ok, "and no spawn adds to that");
}

/// The budget holds it back like any wake of an agent's own, even when a person caused the
/// session that was cut off.
#[test]
fn the_days_budget_holds_back_what_was_cut_off() {
    let mut w = world("resume-budget");
    let a = w.spawn("a", "");
    w.first_wake(&a, None);
    w.ada().wake(&a.key, Some("go"), None).unwrap();
    w.advance(SETTLE);
    w.ada().set_budget(1).unwrap();
    let mut w = restart(w);
    w.advance(SETTLE);
    assert_eq!(opened(&w, &a), 2);
    w.ada().set_budget(100_000_000).unwrap();
    w.advance(SETTLE);
    assert_eq!(opened(&w, &a), 3);
}

/// What was lost before this node first ran a build that takes work up is left as it is: an
/// upgrade spends nothing on old work, closed or still open.
#[test]
fn an_upgrade_does_not_wake_old_losses() {
    for left_open in [false, true] {
        let mut w = world(&format!("resume-upgrade-{left_open}"));
        let a = waits_for_a_brief(&mut w);
        let old = brief(&mut w);
        w.advance(SETTLE);
        if left_open {
            let shot = w.last(&a);
            w.end(&shot);
        }
        // the log and the state folder as 0.2.3 leaves them
        let mut w = restart_after(w, |k| {
            if left_open {
                let key = k.store.load_agent_key("a").unwrap();
                k.open_wake(&a, &key, &[Trigger::Event { id: old.clone(), person: false }], false, &Caps::default()).unwrap();
            }
            std::fs::remove_file(k.store.state.join("resumes-from")).unwrap();
        });
        assert_eq!(w.node.k.sessions().unwrap().last().unwrap().how, Some(How::Lost));
        assert!(said(&w).contains("waits for you"), "said once, with what to type: {}", said(&w));
        stays_closed(&mut w, &a);
        let mut w = restart(w);
        assert_eq!(said(&w), "");
        stays_closed(&mut w, &a);
        // woken for something else, it is not shown the old work again
        w.ada().wake(&a.key, Some("hello"), None).unwrap();
        w.advance(SETTLE);
        let shot = w.last(&a);
        assert!(shot.digest.items.iter().chain(&shot.digest.pinned).all(|s| s.id != old));
        // and what is cut off from now on is taken up
        let before = opened(&w, &a);
        let mut w = restart(w);
        w.advance(SETTLE);
        assert_eq!(opened(&w, &a), before + 1);
    }
}
