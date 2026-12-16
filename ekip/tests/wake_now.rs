//! Step 3a: a person wakes an agent at once, on their own authority, whether or not the agent
//! armed anything. The wake is an event the person wrote, mentioning the agent where it reads.
//! No process and no HTTP: the node on a clock the test holds, as in `agents.rs`.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::lens::{mention, Why};
use kernel::node::Note;
use kernel::{Body, Origin, Rule, What};
use serde_json::json;
use world::*;

/// A node with the dials a real one has: a timer never under a minute, half a minute of rest.
fn slow(name: &str) -> World {
    world_with(name, Tuning { timer_floor_ms: 60_000, rest_ms: 30_000, ..Tuning::default() })
}

#[test]
fn a_person_wakes_an_agent_that_armed_nothing_at_once_and_the_log_says_who() {
    let mut w = slow("wake-now");
    let bea = w.spawn("bea", "build what you are asked");
    // its first session ends with nothing armed: nothing of its own will wake it again
    w.first_wake(&bea, None);
    assert!(w.node.notes.iter().any(|n| matches!(n, Note::Unarmed { agent, .. } if *agent == bea.key)));
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&bea).len(), 1);

    // the person wakes it, with a line for it: at the node's next look, with no window and
    // no floor in the way
    let before = w.now();
    let woke = w.ada().wake(&bea.key, Some("the build is red again: look at it"), None).unwrap();
    w.tick();
    let shot = w.last_shot(&bea, 2);
    assert_eq!(w.now(), before, "no time passed");
    // why it woke, and what it is shown: the person's line, as a person's
    assert_eq!(shot.digest.why, [Why::Event { id: woke.id.clone() }]);
    let shown = shot.digest.pinned.iter().find(|s| s.id == woke.id).expect("the person's line is pinned");
    assert_eq!((shown.origin, shown.body.as_deref()), (Origin::Person, Some("the build is red again: look at it")));
    // the log says who did it: an ordinary event, by the person, that mentions the agent
    let found = all(&w.ada(), &within(&w.board)).into_iter().find(|f| f.event.id == woke.id).unwrap();
    assert_eq!((found.event.by.clone(), found.origin, found.event.tags.clone()), (w.ada().id(), Origin::Person, vec![mention(&bea.key)]));
    assert_eq!(found.event.space, w.board);

    // and again the moment that session is over, with no line: no rest in the way either,
    // and it is shown that a person woke it
    w.end(&shot);
    let woke = w.ada().wake(&bea.key, None, None).unwrap();
    w.tick();
    assert_eq!(w.now(), before, "still no time passed");
    let shot = w.last_shot(&bea, 3);
    assert!(shot.digest.pinned.iter().any(|s| s.id == woke.id && s.origin == Origin::Person));
    assert!(matches!(&woke.body, Body::Text(text) if !text.is_empty()));
    // one wake for one event: when that session is over, nothing wakes it again
    w.end(&shot);
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&bea).len(), 3);
}

#[test]
fn only_a_person_wakes_this_way_and_only_where_the_agent_reads() {
    let mut w = slow("wake-who");
    let (bea, _cal) = (w.spawn("bea", ""), w.spawn("cal", ""));
    w.first_wake(&bea, None);
    let board = w.board.clone();
    // an agent that mentions another does not wake it: it writes where the other listens,
    // and the other did not arm anything
    w.as_agent("cal").emit(&board, "bea, wake up", &[], &[mention(&bea.key)], None, None).unwrap();
    // nor can it use the person's call
    assert!(w.as_agent("cal").wake(&bea.key, Some("wake up"), None).unwrap_err().to_string().contains("only a person"));
    // a person who writes without naming it does not wake it either
    w.ada().emit(&board, "a note for everyone", &[], &[], None, None).unwrap();
    // and a mention where the agent does not read reaches nobody
    let elsewhere = w.ada().create_space("elsewhere", Rule::Open, None).unwrap();
    w.ada().emit(&elsewhere, "bea?", &[], &[mention(&bea.key)], None, None).unwrap();
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&bea).len(), 1, "none of these is a person naming the agent where it reads");

    // the call says so, when no space can carry the wake, or when it would have to guess
    assert!(w.ada().wake(&bea.key, None, Some(&elsewhere)).unwrap_err().to_string().contains("does not read"));
    w.ada().grant(&bea.key, What::Read, Some(&elsewhere), false).unwrap();
    let unsure = w.ada().wake(&bea.key, None, None).unwrap_err().to_string();
    assert!(unsure.contains("board") && unsure.contains("elsewhere"), "{unsure}");
    assert!(w.ada().wake("not-an-agent", None, None).is_err());
    let before = w.shots(&bea).len();
    w.ada().wake(&bea.key, None, Some(&elsewhere)).unwrap();
    w.tick();
    assert_eq!(w.shots(&bea).len(), before + 1);
}

#[test]
fn a_person_who_names_a_running_agent_steers_it_and_it_is_woken_once_more_after() {
    let mut w = slow("wake-running");
    let bea = w.spawn("bea", "");
    w.advance(SETTLE);
    let shot = w.last(&bea);
    let board = w.board.clone();
    // while it runs: on the result of its next call, as any steer
    let woke = w.ada().wake(&bea.key, Some("stop and report"), None).unwrap();
    let reply = w.call(&shot, "query", json!({ "filter": { "in": [board] }, "limit": 1 }));
    assert_eq!(reply.notice.unwrap()["events"][0]["id"], json!(woke.id));
    // and when the session is over it is woken for it, at once: a line a session may not
    // have acted on is shown twice, never lost
    w.end(&shot);
    w.tick();
    let again = w.last_shot(&bea, 2);
    assert_eq!(again.digest.why, [Why::Event { id: woke.id.clone() }]);
    w.end(&again);
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&bea).len(), 2);
}
