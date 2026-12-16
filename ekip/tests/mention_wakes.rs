//! Stand-in peers exercise the sender-visible facts behind mentions. A saved event is not
//! itself proof of a wake: ordinary peers need a matching subscription, while a person or a
//! parent/child mention has its own wake rule.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::lens::{mention, Why};
use kernel::wake::Trigger;
use kernel::What;
use serde_json::json;
use world::*;

fn finish_first(w: &mut World, agent: &kernel::agent::Agent, subscribe: Option<serde_json::Value>) {
    w.advance(SETTLE);
    let shot = w.last(agent);
    if let Some(args) = subscribe {
        w.ok(&shot, "subscribe", args);
    }
    w.end(&shot);
}

/// The post, and what the sender is told of whether it can wake `to` (`Kernel::mention_reach`,
/// what `emit` returns under `mentions`), asked right after it is stored.
fn announce(w: &World, from: &str, to: &kernel::agent::Agent, text: &str) -> (String, &'static str) {
    let event = w.as_agent(from).emit(&w.board, text, &[], &[mention(&to.key)], None, None).unwrap();
    let told = w.node.k.mention_reach(&event, &to.key).unwrap().wake;
    (event.id, told)
}

#[test]
fn an_agent_mention_only_wakes_a_matching_subscriber_or_its_kin() {
    let mut w = world("mention-peer-eligibility");
    let sender = w.spawn("sender", "");
    let unarmed = w.spawn("unarmed", "");
    let unrelated = w.spawn("unrelated", "");
    let matching = w.spawn("matching", "");
    finish_first(&mut w, &sender, None);
    finish_first(&mut w, &unarmed, None);
    finish_first(
        &mut w,
        &unrelated,
        Some(json!({"filter":{"tags":["other"]}})),
    );
    finish_first(
        &mut w,
        &matching,
        Some(json!({"filter":{"tags":[mention(&matching.key)]}})),
    );

    let (_mention_id, told_unarmed) = announce(&w, "sender", &unarmed, "work?");
    let (sub_id, told_matching) = announce(&w, "sender", &matching, "work?");
    let (_unrelated_id, told_unrelated) = announce(&w, "sender", &unrelated, "work?");
    assert_eq!((told_unarmed, told_matching, told_unrelated), ("no", "yes", "no"), "the sender is told what the triggers say");
    assert!(w.node.k.triggers_of(&unarmed, &unarmed.key).unwrap().is_empty());
    assert!(w.node.k.triggers_of(&unrelated, &unrelated.key).unwrap().is_empty());
    assert!(matches!(w.node.k.triggers_of(&matching, &matching.key).unwrap().as_slice(), [Trigger::Event { id, person: false }] if id == &sub_id));

    // A person naming the same unarmed peer is an immediate steer, independent of its filters.
    let human = w.ada().emit(&w.board, "please look", &[], &[mention(&unarmed.key)], None, None).unwrap();
    assert_eq!(w.node.k.mention_reach(&human, &unarmed.key).unwrap().wake, "yes");
    let human_id = human.id;
    assert!(matches!(w.node.k.triggers_of(&unarmed, &unarmed.key).unwrap().as_slice(), [Trigger::Event { id, person: true }] if id == &human_id));

    // A parent mention wakes its child even when the child armed for something else.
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
    w.ok(&child_shot, "subscribe", json!({"filter":{"tags":["other"]}}));
    w.end(&child_shot);
    let (kin_id, told_child) = announce(&w, "parent", &child, "child task");
    assert_eq!(told_child, "yes", "a parent's mention can wake its child");
    assert!(matches!(w.node.k.triggers_of(&child, &child.key).unwrap().as_slice(), [Trigger::Event { id, person: false }] if id == &kin_id));
}

#[test]
fn a_matching_mention_while_running_waits_until_close_then_wakes_once() {
    let mut w = world("mention-running-peer");
    let sender = w.spawn("sender", "");
    let target = w.spawn("target", "");
    finish_first(&mut w, &sender, None);
    finish_first(
        &mut w,
        &target,
        Some(json!({"filter":{"tags":[mention(&target.key)]},"repeat":true})),
    );
    // An agent mention opens a second session through the matching repeat subscription.
    w.advance(SETTLE);
    let (_opening, told) = announce(&w, "sender", &target, "open the session");
    assert_eq!(told, "yes");
    w.advance(SETTLE);
    let open = w.last_shot(&target, 2);
    let (id, told) = announce(&w, "sender", &target, "while running");
    assert_eq!(told, "yes", "a running agent whose armed subscription matches: a wake once it is over");
    assert!(matches!(w.node.k.triggers_of(&target, &target.key).unwrap().as_slice(), [Trigger::Event { id: found, person: false }] if found == &id));
    w.end(&open);
    w.advance(SETTLE);
    let after_close = w.shots(&target);
    assert_eq!(after_close.len(), 3, "the mention should be delivered once after the open session");
    assert_eq!(after_close[2].digest.why, [Why::Event { id: id.clone() }]);
    w.end(&after_close[2]);
    w.advance(SETTLE * 2);
    assert_eq!(w.shots(&target).len(), 3, "handled mention must not duplicate a wake");
}

#[test]
fn two_matching_mentions_batch_into_one_wake_without_replaying() {
    let mut w = world("mention-batch");
    let sender = w.spawn("sender", "");
    let target = w.spawn("target", "");
    finish_first(&mut w, &sender, None);
    finish_first(
        &mut w,
        &target,
        Some(json!({"filter":{"tags":[mention(&target.key)]}})),
    );

    let (first, told_first) = announce(&w, "sender", &target, "first");
    let (second, told_second) = announce(&w, "sender", &target, "second");
    assert_eq!((told_first, told_second), ("yes", "yes"), "each is a trigger; together they are one wake");
    let waiting = w.node.k.triggers_of(&target, &target.key).unwrap();
    assert_eq!(waiting.len(), 2, "both distinct matching events remain triggers");
    w.advance(SETTLE);
    let shot = w.last_shot(&target, 2);
    assert_eq!(shot.digest.why, [Why::Event { id: first }, Why::Event { id: second }]);
    w.end(&shot);
    w.advance(SETTLE * 2);
    assert_eq!(w.shots(&target).len(), 2, "one batch opens one session and is not replayed");
}

#[test]
fn late_read_permission_makes_an_earlier_kin_mention_reachable_once() {
    let mut w = world("mention-late-permission");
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
        json!({"body":"stand-in","seed":"child","grants":[{"what":"write","space":w.board}]}),
    );
    let child_key = child_json["agent"].as_str().unwrap().to_owned();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == child_key).unwrap();
    w.end(&parent_shot);
    w.advance(SETTLE);
    let child_shot = w.last(&child);
    w.end(&child_shot);
    // It cannot see a mention written where it has no read grant.
    let event = w.as_agent("parent").emit(&w.board, "before read", &[], &[mention(&child.key)], None, None).unwrap();
    let told = w.node.k.mention_reach(&event, &child.key).unwrap();
    assert_eq!(told.wake, "no");
    assert!(told.why.contains("cannot read"), "{told:?}");
    let id = event.id.clone();
    assert!(w.node.k.triggers_of(&child, &child.key).unwrap().is_empty());
    w.ada().grant(&child.key, What::Read, Some(&w.board), false).unwrap();
    // the answer is for the moment it is asked: after the grant, the same post can wake it
    assert_eq!(w.node.k.mention_reach(&event, &child.key).unwrap().wake, "yes");
    assert!(matches!(w.node.k.triggers_of(&child, &child.key).unwrap().as_slice(), [Trigger::Event { id: found, person: false }] if found == &id));
    assert!(matches!(w.node.k.triggers_of(&child, &child.key).unwrap().as_slice(), [Trigger::Event { id: found, .. }] if found == &id), "rechecking does not duplicate the event");
}
