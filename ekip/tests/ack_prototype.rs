//! A test-only experiment: an explicit acknowledgement that a request was handled.
//!
//! What happened on Day 1. A parent asked its running child for a review. The child answered in
//! that session, then subscribed with an explicit cursor past the request, and ended. It was woken
//! for the same request again. The cursor was set. But a mention by a spawner, a child or a person
//! is looked for from the cursor of the agent's last wake (`triggers_seen` in ekip/src/agent.rs),
//! and no subscription cursor is read for it. The request was posted after that wake opened, so
//! it was a trigger again once the session closed.
//!
//! Nothing here changes the kernel. The experimental policy is written in this file, on top of
//! what the kernel exposes. The agent acknowledges with what it already has: an event in its own
//! journal, tagged `ack`, that refers to the requests it handled. The policy reads acknowledgements
//! only from the agent's last session, and only if that session ended well. It drops only the
//! triggers they name, and never a person's. The experiment then hands the kernel's own triggers,
//! with and without that filter, to the kernel's own planner (`wake::plan`), and compares what each
//! would start.
//!
//! Each test checks the current behaviour, which the node really does, against the
//! experimental one, which only the planner sees.

mod common;
#[path = "common/world.rs"]
mod world;

use std::collections::HashSet;

use kernel::agent::{Agent, Give};
use kernel::lens::{mention, Why};
use kernel::wake::{plan, Config, Trigger, Waiting};
use kernel::{Filter, What};
use serde_json::{json, Value};
use world::*;

const ACK: &str = "ack";

/// The planner's dials, as the stand-in world sets them.
fn config() -> Config {
    Config { window_ms: WINDOW, jitter_ms: JITTER, max_running: 8, session_cap_ms: 60_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }
}

/// What the agent acknowledged, by event id: the refs of the `ack` events it wrote in its own
/// journal during its last session. Nothing if that session did not end well, so a session that
/// failed or was capped cannot swallow work it said it had done.
fn acknowledged(w: &World, agent: &Agent) -> HashSet<String> {
    let Some(last) = w.node.k.last_wake(&agent.id).unwrap() else { return HashSet::new() };
    if last.closed.as_deref() != Some("ended") {
        return HashSet::new();
    }
    let filter = Filter { spaces: vec![agent.id.clone()], by: vec![agent.key.clone()], tags: vec![ACK.into()], ..Filter::default() };
    // past the cursor of its last wake: only what that session wrote
    let (found, _) = w.ada().query(&filter, &last.cursor, 1000).unwrap();
    found.into_iter().flat_map(|f| f.event.refs).collect()
}

/// The kernel's triggers for the agent, as they are today.
fn current(w: &World, agent: &Agent) -> Vec<Trigger> {
    w.node.k.triggers_of(agent, &agent.key).unwrap()
}

/// The experiment: the same triggers, less the events the agent acknowledged. A person's event
/// is never dropped, and nothing else is either: timers, counts, refusals, children that failed.
fn experimental(w: &World, agent: &Agent) -> Vec<Trigger> {
    drop_acknowledged(current(w, agent), &acknowledged(w, agent))
}

fn drop_acknowledged(triggers: Vec<Trigger>, acked: &HashSet<String>) -> Vec<Trigger> {
    triggers.into_iter().filter(|t| !matches!(t, Trigger::Event { id, person: false } if acked.contains(id))).collect()
}

/// Would the planner, given these triggers now and after a window, open a session?
fn would_wake(w: &World, agent: &Agent, triggers: Vec<Trigger>) -> bool {
    let waiting = [Waiting { agent: agent.id.clone(), triggers, due: None, rested: None, held_until: None }];
    let now = plan(w.now(), &waiting, 0, &config());
    let later = plan(w.now() + SETTLE, &waiting, 0, &config());
    !now.schedule.is_empty() || !now.start.is_empty() || later.start == [agent.id.clone()]
}

fn event_ids(ts: &[Trigger]) -> Vec<String> {
    ts.iter().filter_map(|t| if let Trigger::Event { id, .. } = t { Some(id.clone()) } else { None }).collect()
}

/// The Day 1 setup (the characterization probe's): a peer and a parent, both on the board, and
/// a child the parent spawns. Returns the parent, the child, the child's first session (still
/// open) and the peer.
fn family(name: &str) -> (World, Agent, Agent, Shot, Agent) {
    let mut w = world(name);
    let peer = w.spawn("peer", "");
    let mut grants = w.on_board();
    grants.push(Give::new(What::Spawn, None, false));
    grants[0].pass = true;
    grants[1].pass = true;
    let parent = w.ada().spawn(Some("parent"), "", "stand-in", &grants, None).unwrap();
    w.advance(SETTLE);
    let parent_shot = w.last(&parent);
    let child_json = w.ok(
        &parent_shot,
        "spawn",
        json!({"body":"stand-in","seed":"child","grants":[{"what":"read","space":w.board},{"what":"write","space":w.board}]}),
    );
    let child_key = child_json["agent"].as_str().unwrap().to_owned();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == child_key).unwrap();
    w.end(&parent_shot);
    w.advance(SETTLE);
    let child_shot = w.last(&child);
    let peer_shot = w.last(&peer);
    w.end(&peer_shot);
    (w, parent, child, child_shot, peer)
}

fn ask(w: &World, from: &str, to: &Agent, tags: &[&str]) -> String {
    let mut all: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    all.push(mention(&to.key));
    w.as_agent(from).emit(&w.board, "review this", &[], &all, None, None).unwrap().id
}

/// The child reads what names it, and answers each request it saw by referring to it.
fn read_and_answer(w: &mut World, child_shot: &Shot, child: &Agent, tags: &[&str]) -> (Vec<String>, Value) {
    let mut all = vec![mention(&child.key)];
    all.extend(tags.iter().map(|t| t.to_string()));
    let page = w.ok(child_shot, "query", json!({"filter": {"in": [w.board], "tags": all}}));
    let seen: Vec<String> = page["events"].as_array().unwrap().iter().map(|e| e["event"]["id"].as_str().unwrap().to_owned()).collect();
    for id in &seen {
        w.ok(child_shot, "emit", json!({"space": w.board, "body": "done", "refs": [id], "tags": [mention(&child.by)]}));
    }
    (seen, page["cursor"].clone())
}

/// An acknowledgement, in the agent's own journal.
fn ack(w: &mut World, shot: &Shot, agent: &Agent, ids: &[String]) {
    w.ok(shot, "emit", json!({"space": agent.id, "body": "handled", "tags": [ACK], "refs": ids}));
}

fn subscribe_from(w: &mut World, child_shot: &Shot, child: &Agent, cursor: &Value) {
    w.ok(child_shot, "subscribe", json!({"filter": {"in": [w.board], "tags": [mention(&child.key)]}, "cursor": cursor}));
}

#[test]
fn an_acknowledged_request_avoids_the_redundant_wake() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-handled");
    let req = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    assert_eq!(seen, std::slice::from_ref(&req));
    ack(&mut w, &child_shot, &child, &seen);
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);

    // today: the parent's request is a trigger again, the cursor notwithstanding
    assert_eq!(event_ids(&current(&w, &child)), std::slice::from_ref(&req));
    assert!(would_wake(&w, &child, current(&w, &child)));
    // the experiment: nothing left to wake it for
    assert_eq!(experimental(&w, &child), []);
    assert!(!would_wake(&w, &child, experimental(&w, &child)));

    // and the node, unchanged, does wake it again, for that request
    w.advance(SETTLE);
    let shots = w.shots(&child);
    assert_eq!(shots.len(), 2);
    assert_eq!(shots[1].digest.why, [Why::Event { id: req }]);
}

#[test]
fn an_unseen_late_request_still_wakes() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-late");
    let req = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    ack(&mut w, &child_shot, &child, &seen);
    // posted after the child's last look, while it is still running
    let during = ask(&w, "parent", &child, &["review-request"]);
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);
    // and one after it closed
    let after = ask(&w, "parent", &child, &[]);

    assert_eq!(event_ids(&current(&w, &child)), [req, during.clone(), after.clone()]);
    assert_eq!(event_ids(&experimental(&w, &child)), [during, after]);
    assert!(would_wake(&w, &child, experimental(&w, &child)));
}

#[test]
fn a_failed_session_cannot_silently_swallow_work() {
    let (mut w, parent, child, child_shot, _peer) = family("ack-failed");
    let req = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    ack(&mut w, &child_shot, &child, &seen);
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    // the child's answer wakes the parent, which acknowledges it, and the child itself, and ends
    w.advance(SETTLE);
    let parent_shot = w.last_shot(&parent, 2);
    let answers = event_ids(&parent_shot.digest.why.iter().map(|y| match y {
        Why::Event { id } => Trigger::Event { id: id.clone(), person: false },
        _ => Trigger::Spawn,
    }).collect::<Vec<_>>());
    assert!(!answers.is_empty());
    ack(&mut w, &parent_shot, &parent, &answers);
    w.end(&parent_shot);
    // then the child's body fails after it wrote its acknowledgement
    *child_shot.over.lock().unwrap() = Some(kernel::body::Ended::new(false, "crashed"));
    w.tick();
    assert_eq!(w.node.k.last_wake(&child.id).unwrap().unwrap().closed.as_deref(), Some("failed"));

    assert!(acknowledged(&w, &child).is_empty());
    assert_eq!(event_ids(&experimental(&w, &child)), std::slice::from_ref(&req));
    assert!(would_wake(&w, &child, experimental(&w, &child)));
    // the parent's last session ended well and acknowledged the child's answers, and it still
    // hears that the child failed: a failure is not an event, and no acknowledgement drops it
    assert_eq!(acknowledged(&w, &parent), answers.into_iter().collect::<HashSet<_>>());
    assert!(current(&w, &parent).iter().any(|t| matches!(t, Trigger::ChildFailed { .. })));
    assert!(experimental(&w, &parent).iter().any(|t| matches!(t, Trigger::ChildFailed { .. })));
    assert!(would_wake(&w, &parent, experimental(&w, &parent)));
}

#[test]
fn a_mixed_batch_keeps_what_was_not_acknowledged() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-mixed");
    // a review request it will see, a request in a tag its query leaves out, and a normal
    // peer's mention, which wakes it only through a subscription
    let handled = ask(&w, "parent", &child, &["review-request"]);
    let unseen = ask(&w, "parent", &child, &["question"]);
    let from_peer = ask(&w, "peer", &child, &["review-request"]);
    let (seen, _) = read_and_answer(&mut w, &child_shot, &child, &["review-request"]);
    assert_eq!(seen, [handled.clone(), from_peer.clone()]);
    // it acknowledges only the parent's request, and subscribes with no cursor
    ack(&mut w, &child_shot, &child, std::slice::from_ref(&handled));
    w.ok(&child_shot, "subscribe", json!({"filter": {"in": [w.board], "tags": [mention(&child.key)]}}));
    w.end(&child_shot);

    assert_eq!(event_ids(&current(&w, &child)), [handled, unseen.clone(), from_peer.clone()]);
    assert_eq!(event_ids(&experimental(&w, &child)), [unseen, from_peer]);
}

/// A person's mention is never dropped, acknowledged or not. A person's mention reopens a session
/// in the same look of the node that closes it. Here every slot is taken when the child ends, and
/// the peer, whom the person wrote to earlier, takes the one it frees. So the child stays closed,
/// and the policy can be run on the kernel's own triggers.
#[test]
fn a_person_mention_is_never_dropped() {
    let (mut w, _parent, child, child_shot, peer) = family("ack-person");
    // seven others start beside the child and take every slot
    let fillers: Vec<Agent> = (0..7).map(|i| w.spawn(&format!("filler{i}"), "")).collect();
    w.advance(SETTLE);
    assert!(fillers.iter().all(|f| w.shots(f).len() == 1));
    // the person writes to the peer, who waits for a slot, due before anything the child gets
    w.ada().emit(&w.board, "and you", &[], &[mention(&peer.key)], None, None).unwrap();
    w.advance(SETTLE);
    assert_eq!(w.shots(&peer).len(), 1);

    let from_person = w.ada().emit(&w.board, "please look", &[], &[mention(&child.key)], None, None).unwrap().id;
    let from_parent = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    assert_eq!(seen, [from_person.clone(), from_parent.clone()]);
    ack(&mut w, &child_shot, &child, &seen);
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);
    assert_eq!(w.shots(&peer).len(), 2, "the peer takes the slot");
    assert_eq!(w.shots(&child).len(), 1, "the child must stay closed for the comparison");
    assert_eq!(w.node.k.last_wake(&child.id).unwrap().unwrap().closed.as_deref(), Some("ended"));

    // today: both are triggers again; the experiment drops the parent's, keeps the person's
    let now = current(&w, &child);
    assert!(now.contains(&Trigger::Event { id: from_person.clone(), person: true }));
    assert_eq!(event_ids(&now), [from_person.clone(), from_parent]);
    assert_eq!(experimental(&w, &child), [Trigger::Event { id: from_person.clone(), person: true }]);
    assert!(would_wake(&w, &child, experimental(&w, &child)));
    // and when a slot frees, the node, unchanged, wakes it
    let shot = w.last(&fillers[0]);
    w.end(&shot);
    let shots = w.shots(&child);
    assert_eq!(shots.len(), 2);
    assert!(shots[1].digest.why.contains(&Why::Event { id: from_person }));
}

/// An acknowledgement counts only from the agent's last session. Here the child acknowledged a
/// request in its first session, was woken for it again, and in its second subscribed from a
/// cursor it kept from before the request: it asked to see it again, and it does.
#[test]
fn an_acknowledgement_from_an_earlier_session_does_not_count() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-earlier");
    let (none, before) = read_and_answer(&mut w, &child_shot, &child, &[]);
    assert!(none.is_empty());
    let req = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    ack(&mut w, &child_shot, &child, &seen);
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);
    w.advance(SETTLE);
    let second = w.last_shot(&child, 2);
    subscribe_from(&mut w, &second, &child, &before);
    w.end(&second);

    assert!(acknowledged(&w, &child).is_empty());
    assert_eq!(event_ids(&current(&w, &child)), std::slice::from_ref(&req));
    assert_eq!(experimental(&w, &child), current(&w, &child));
}

/// An acknowledgement counts only in the agent's own journal: one posted on the board, where any
/// reader sees it and nobody checks it, drops nothing.
#[test]
fn an_acknowledgement_outside_the_journal_does_not_count() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-board");
    let req = ask(&w, "parent", &child, &["review-request"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &[]);
    w.ok(&child_shot, "emit", json!({"space": w.board, "body": "handled", "tags": [ACK], "refs": seen}));
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);

    assert!(acknowledged(&w, &child).is_empty());
    assert_eq!(event_ids(&experimental(&w, &child)), std::slice::from_ref(&req));
    assert!(would_wake(&w, &child, experimental(&w, &child)));
}

/// Counterexample to the obvious fix, honouring the subscription's cursor for kin mentions too.
/// A query's cursor passes everything indexed when the page is not full, not only what matched.
/// So a child that queried for review requests carries a cursor past a question it never saw,
/// and that fix would drop the question without a trace. The ack by id keeps it.
#[test]
fn counterexample_a_query_cursor_is_not_an_acknowledgement() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-cursor-counterexample");
    let handled = ask(&w, "parent", &child, &["review-request"]);
    let unseen = ask(&w, "parent", &child, &["question"]);
    let (seen, cursor) = read_and_answer(&mut w, &child_shot, &child, &["review-request"]);
    assert_eq!(seen, std::slice::from_ref(&handled));
    // the cursor it got is past the question it never saw
    let after = w.ok(&child_shot, "query", json!({"filter": {"in": [w.board], "tags": [mention(&child.key)]}, "cursor": cursor}));
    assert_eq!(after["events"].as_array().unwrap().len(), 0);
    ack(&mut w, &child_shot, &child, std::slice::from_ref(&handled));
    subscribe_from(&mut w, &child_shot, &child, &cursor);
    w.end(&child_shot);

    // honouring that cursor would leave nothing; the ack keeps the question
    assert_eq!(event_ids(&current(&w, &child)), [handled, unseen.clone()]);
    assert_eq!(event_ids(&experimental(&w, &child)), [unseen]);
}

/// The limitation: an acknowledgement is the agent's word. A child that acknowledges a request
/// it did nothing about silences the wake as surely as one that did the work.
#[test]
fn limitation_an_acknowledgement_is_trusted_not_checked() {
    let (mut w, _parent, child, child_shot, _peer) = family("ack-limitation");
    let req = ask(&w, "parent", &child, &["review-request"]);
    let page = w.ok(&child_shot, "query", json!({"filter": {"in": [w.board], "tags": [mention(&child.key)]}}));
    // no answer: it only says it handled it
    ack(&mut w, &child_shot, &child, std::slice::from_ref(&req));
    subscribe_from(&mut w, &child_shot, &child, &page["cursor"]);
    w.end(&child_shot);
    assert_eq!(event_ids(&current(&w, &child)), [req]);
    assert_eq!(experimental(&w, &child), []);
}
