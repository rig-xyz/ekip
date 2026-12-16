//! Step 3a, second part: seeing work that did not happen. What a session left, and when
//! nothing in a swarm can happen any more. No process and no HTTP, as in `agents.rs`.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::{How, Left};
use kernel::lens::mention;
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

#[test]
fn a_session_says_what_it_left_and_one_that_left_nothing_is_marked() {
    let mut w = world("seen-left");
    let bea = w.spawn("bea", "");
    let board = w.board.clone();
    w.advance(SETTLE);
    let first = w.last(&bea);
    // a session that worked: two events for others, its journal, and its next wake armed
    w.ok(&first, "emit", json!({ "space": board, "body": "the report" }));
    w.ok(&first, "emit", json!({ "space": board, "body": "and a note" }));
    w.ok(&first, "emit", json!({ "space": bea.id, "body": "done: the report. next: wait" }));
    w.ok(&first, "subscribe", json!({ "filter": { "tags": [mention(&bea.key)] } }));
    w.end(&first);
    // woken again, it ends well and does nothing at all (step 2b's findings 40 and 51)
    w.ada().wake(&bea.key, Some("and the second part?"), None).unwrap();
    w.tick();
    let second = w.last_shot(&bea, 2);
    w.end(&second);
    // and a third that is still open has left what it has left so far
    w.ada().wake(&bea.key, None, None).unwrap();
    w.tick();
    let third = w.last_shot(&bea, 3);
    w.ok(&third, "emit", json!({ "space": bea.id, "body": "started" }));

    let sessions = w.node.k.sessions().unwrap();
    assert_eq!(sessions.iter().map(|s| s.left).collect::<Vec<_>>(), [Left { events: 2, journal: 1, armed: 1 }, Left::default(), Left { events: 0, journal: 1, armed: 0 }]);
    assert_eq!(sessions[0].how, Some(How::Ended));
    assert!(!sessions[0].empty() && sessions[1].empty());
    assert!(!sessions[2].empty(), "a session that is still open has not ended with nothing");
    assert_eq!(sessions[0].says(), "left 2 events, 1 journal entry, 1 subscription");
    let said = sessions[1].says();
    assert!(said.starts_with("LEFT NOTHING") && said.contains("no event, no journal entry, nothing armed"), "{said}");
    // the stand-in body reports no usage: whether a model ran cannot be told, and that is said
    assert!(said.contains("cannot be told"), "{said}");
    assert_eq!(sessions[2].says(), "left 0 events, 1 journal entry, nothing armed");
}

#[test]
fn what_a_harness_reported_says_whether_a_model_read_the_prompt_when_it_says_anything() {
    let mut w = world("seen-model");
    let bea = w.spawn("bea", "");
    w.advance(SETTLE);
    let end = |w: &mut World, usage: &[(&str, u64)]| {
        let shot = w.last(&bea);
        let usage: BTreeMap<String, u64> = usage.iter().map(|(name, n)| (name.to_string(), *n)).collect();
        *shot.over.lock().unwrap() = Some(kernel::body::Ended { ok: true, detail: "the turn ended: end_turn".into(), usage, ..Default::default() });
        w.tick();
        w.ada().wake(&bea.key, None, None).unwrap();
        w.tick();
    };
    // as Antigravity ended on a key that was not valid: a context window, and nothing in it
    end(&mut w, &[("context_window", 1_048_576), ("context_end", 0), ("context_sum", 0), ("turns", 1), ("tool_calls", 0), ("ms", 305)]);
    // a harness whose model did read the prompt, and wrote nothing
    end(&mut w, &[("context_window", 200_000), ("context_end", 1500), ("context_sum", 1500), ("turns", 1)]);
    end(&mut w, &[("reported_tokens", 1700), ("turns", 1)]);
    // a harness that counted turns and nothing about its model
    end(&mut w, &[("turns", 1), ("ms", 12)]);
    let said: Vec<String> = w.node.k.sessions().unwrap().iter().take(4).map(|s| s.says()).collect();
    assert!(said[0].contains("an empty context") && said[0].contains("no model read the prompt"), "{}", said[0]);
    for ran in [&said[1], &said[2]] {
        assert!(ran.starts_with("LEFT NOTHING") && ran.contains("a model ran") && !ran.contains("cannot be told"), "{ran}");
    }
    assert!(said[3].contains("cannot be told"), "{}", said[3]);
}

#[test]
fn a_swarm_in_which_nothing_can_happen_says_so_and_who_waits_for_what() {
    let mut w = world("seen-stalled");
    let (bea, cal, dov) = (w.spawn("bea", ""), w.spawn("cal", ""), w.spawn("dov", ""));
    let board = w.board.clone();
    // agents that have not run yet are about to: something can happen
    assert_eq!(w.node.k.stalled().unwrap(), None);
    w.advance(SETTLE);
    let (b, c, d) = (w.last(&bea), w.last(&cal), w.last(&dov));
    assert_eq!(w.node.k.stalled().unwrap(), None, "sessions are open");
    // step 2b's finding 41: each waits for its mention, and the one who should have written
    // it did not. A third armed nothing.
    w.ok(&b, "subscribe", json!({ "filter": { "tags": [mention(&bea.key)] } }));
    w.ok(&c, "emit", json!({ "space": board, "body": "my work, and I forgot to say for whom" }));
    w.ok(&c, "subscribe", json!({ "filter": { "tags": [mention(&cal.key)], "in": [board] } }));
    w.end(&b);
    w.end(&c);
    assert_eq!(w.node.k.stalled().unwrap(), None, "one session is still open");
    w.end(&d);
    w.advance(10 * 60_000);
    let waits = w.node.k.stalled().unwrap().expect("nothing can happen");
    let of = |key: &str| waits.iter().find(|(agent, _)| agent.key == key).map(|(_, what)| what.as_str()).unwrap();
    assert_eq!(of(&bea.key), "waits for a mention of it");
    assert_eq!(of(&cal.key), "waits for a mention of it");
    assert_eq!(of(&dov.key), "armed nothing");
    assert_eq!(waits.len(), 3);

    // a person's mention is something that will happen: the line is gone before the wake opens
    w.ada().wake(&bea.key, Some("cal posted its work"), None).unwrap();
    assert_eq!(w.node.k.stalled().unwrap(), None);
    w.tick();
    let b = w.last_shot(&bea, 2);
    // an agent that waits on a timer will wake by itself, and one that waits for something
    // other than its mention is said to
    w.ok(&b, "subscribe", json!({ "timer": 5 * 60_000 }));
    w.end(&b);
    assert_eq!(w.node.k.stalled().unwrap(), None, "a timer runs");
    w.advance(5 * 60_000 + SETTLE);
    let b = w.last_shot(&bea, 3);
    w.ok(&b, "subscribe", json!({ "filter": { "tags": ["review"], "in": [board] } }));
    w.end(&b);
    w.advance(60_000);
    let waits = w.node.k.stalled().unwrap().expect("nothing can happen again");
    let what = waits.iter().find(|(agent, _)| agent.key == bea.key).map(|(_, what)| what.clone()).unwrap();
    assert!(what.starts_with("waits for an event") && what.contains("review"), "{what}");
}
