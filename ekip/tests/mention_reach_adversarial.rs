//! A deterministic, seeded stand-in exercise of the sender's prediction against the node's
//! next wake. It deliberately changes subscriptions, writers, and read grants over time.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::lens::{Why, mention};
use kernel::{Item, What};
use serde_json::json;
use world::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 as usize) % n
    }
}

fn agent_event(w: &World, id: &str) -> kernel::Event {
    match w.ada().fetch(id).unwrap() {
        Item::Event(found) => found.event,
        Item::Blob(_) => panic!("mention event should not be a blob"),
    }
}

#[test]
fn seeded_posts_agree_with_the_next_wake_across_changing_stand_in_state() {
    let mut w = world("mention-reach-adversarial");
    let mut grants = w.on_board();
    grants.push(Give::new(What::Spawn, None, false));
    grants[0].pass = true;
    grants[1].pass = true;
    grants[2].pass = true;
    let parent = w
        .ada()
        .spawn_labelled(
            Some("parent"),
            Some("parent"),
            "parent",
            "stand-in",
            &grants,
            None,
        )
        .unwrap();
    w.advance(SETTLE);
    let mut children = Vec::new();
    for i in 0..4 {
        let child_grants = if i == 0 {
            vec![Give::new(What::Write, Some(&w.board), false)]
        } else {
            w.on_board()
        };
        let child = w
            .as_agent("parent")
            .spawn_labelled(
                Some(&format!("child-{i}")),
                Some(&format!("child-{i}")),
                &format!("child-{i}"),
                "stand-in",
                &child_grants,
                None,
            )
            .unwrap();
        children.push(child);
    }
    w.end(&w.last(&parent));
    w.advance(SETTLE);
    for child in &children {
        let shot = w.last(child);
        w.end(&shot);
    }

    let agents = std::iter::once(parent.clone())
        .chain(children.clone())
        .collect::<Vec<_>>();
    let mut can_read = vec![true; agents.len()];
    can_read[1] = false;
    let mut rng = Rng(0x6a09_e667_f3bc_c909);

    for step in 0..48 {
        let target_i = rng.next(agents.len());
        let target = &agents[target_i];
        if !can_read[target_i] && rng.next(2) == 0 {
            w.ada()
                .grant(&target.key, What::Read, Some(&w.board), false)
                .unwrap();
            can_read[target_i] = true;
        }
        if !can_read[target_i] {
            let sent = w
                .ada()
                .emit(
                    &w.board,
                    format!("unreadable seeded message {step}"),
                    &[],
                    &[mention(&target.key)],
                    None,
                    None,
                )
                .unwrap();
            let event = agent_event(&w, &sent.id);
            let reach = w.node.k.mention_reach(&event, &target.key).unwrap();
            assert_eq!(reach.wake, "no", "seed step {step}: {}", reach.why);
            assert!(reach.why.contains("cannot read"), "{reach:?}");
            assert!(!w.node.k.triggers_of(target, &target.key).unwrap().iter().any(|trigger| matches!(trigger, kernel::wake::Trigger::Event { id, .. } if id == &sent.id)));
            let before = w.shots(target).len();
            w.advance(SETTLE);
            assert_eq!(
                w.shots(target).len(),
                before,
                "unreadable post must stay silent"
            );
            continue;
        }
        // A person mention supplies a fresh stand-in run in which this iteration can arm a
        // different subscription. It is already in that run's cursor before the new arm.
        w.ada()
            .emit(
                &w.board,
                "prepare next observation",
                &[],
                &[mention(&target.key)],
                None,
                None,
            )
            .unwrap();
        w.advance(SETTLE);
        let shot = w.last(target);
        let kind = rng.next(7);
        let filter = match kind {
            0 => None, // unarmed
            1 => Some((json!({"filter":{"tags":["other-tag"]}}), None)),
            2 => Some((json!({"filter":{"tags":[mention(&target.key)]}}), None)),
            3 => Some((json!({"filter":{"tags":[mention(&target.key)]}}), Some(2))),
            4 => Some((
                json!({"filter":{"tags":[mention(&target.key)]},"repeat":true}),
                None,
            )),
            5 => {
                let alias = target.label.as_deref().unwrap();
                let (seen, cursor) = w
                    .as_agent(alias)
                    .query(&kernel::Filter::default(), &kernel::Cursor::default(), 1000)
                    .unwrap();
                let _ = seen;
                Some((
                    json!({"filter":{"tags":[mention(&target.key)]},"cursor":cursor.to_string()}),
                    None,
                ))
            }
            _ => Some((json!({"timer":1}), None)), // timer-only
        };
        if let Some((mut args, count)) = filter {
            if let Some(n) = count {
                args["count"] = json!(n);
            }
            w.ok(&shot, "subscribe", args);
        }
        let leave_running = rng.next(4) == 0;
        if !leave_running {
            w.end(&shot);
        }

        let writer_kind = rng.next(3);
        let writer = match writer_kind {
            0 => None,                                // person
            1 if target_i > 0 => Some(&parent),       // kin for a child
            1 => Some(&children[0]),                  // kin for the parent
            _ if target_i == 0 => Some(&children[1]), // an agent child that did not spawn target
            _ => Some(&children[(target_i % 3) + 1]), // a sibling, not the target's parent
        };
        let sent = match writer {
            Some(agent) => w
                .as_agent(agent.label.as_deref().unwrap())
                .emit(
                    &w.board,
                    format!("seeded message {step}"),
                    &[],
                    &[mention(&target.key)],
                    None,
                    None,
                )
                .unwrap(),
            None => w
                .ada()
                .emit(
                    &w.board,
                    format!("seeded person message {step}"),
                    &[],
                    &[mention(&target.key)],
                    None,
                    None,
                )
                .unwrap(),
        };
        // A removed person post should cease to be a trigger before the node takes its next
        // look. This interleaves undo with the same seeded sequence as ordinary posts.
        let undone = writer.is_none() && rng.next(5) == 0;
        if undone {
            w.ada().undo(&sent.id).unwrap();
        }
        let event = agent_event(&w, &sent.id);
        let reach = w.node.k.mention_reach(&event, &target.key).unwrap();
        let found_before = w.node.k.triggers_of(target, &target.key).unwrap().iter().any(|trigger| matches!(trigger, kernel::wake::Trigger::Event { id, .. } if id == &sent.id));
        assert_eq!(
            reach.wake == "yes",
            found_before,
            "seed step {step}, arm {kind}, writer {writer_kind}: {} ({})",
            reach.wake,
            reach.why
        );

        let shots_before = w.shots(target).len();
        if reach.wake == "yes" {
            if leave_running {
                w.end(&shot);
            }
            w.advance(SETTLE);
            let shots = w.shots(target);
            if shots.len() > shots_before {
                let delivered = shots.iter().skip(shots_before).find(|opened| {
                    opened.digest.why.contains(&Why::Event {
                        id: sent.id.clone(),
                    })
                });
                assert!(
                    delivered.is_some(),
                    "seed step {step}: yes but new digest omitted event; reach={:?}, digests={:?}",
                    reach,
                    shots
                        .iter()
                        .skip(shots_before)
                        .map(|opened| &opened.digest.why)
                        .collect::<Vec<_>>()
                );
                for opened in shots
                    .iter()
                    .skip(shots_before)
                    .filter(|opened| opened.over.lock().unwrap().is_none())
                {
                    w.end(opened);
                }
            } else {
                panic!("seed step {step}: yes did not open a next session: {reach:?}");
            }
        } else {
            // `counts`, `no`, and `not yet` may be useful information, but do not claim this
            // event itself will wake the target.
            assert!(
                !found_before,
                "seed step {step}: {} unexpectedly included event",
                reach.wake
            );
            w.advance(SETTLE);
            if leave_running {
                w.end(&shot);
                w.advance(SETTLE);
            }
            let shots = w.shots(target);
            for opened in shots.iter().skip(shots_before) {
                assert!(
                    !opened.digest.why.contains(&Why::Event {
                        id: sent.id.clone()
                    }),
                    "seed step {step}: {} was delivered despite the prediction: {}",
                    reach.wake,
                    reach.why
                );
            }
            for opened in shots
                .iter()
                .skip(shots_before)
                .filter(|opened| opened.over.lock().unwrap().is_none())
            {
                w.end(opened);
            }
        }
    }
}
