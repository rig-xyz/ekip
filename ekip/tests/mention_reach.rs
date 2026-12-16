//! A writer is told, of each identity its post mentions, whether the post can wake it: what
//! `emit` returns beside the id. The answer is read from the look the node takes to decide a
//! wake, so each case here also checks that the node then does what the writer was told.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::lens::mention;
use kernel::What;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use world::*;

/// The word `emit` said for each mentioned identity.
fn words(reply: &Value) -> BTreeMap<String, String> {
    reply["mentions"].as_array().map(|all| all.iter().map(|m| (m["to"].as_str().unwrap().to_string(), m["wake"].as_str().unwrap().to_string())).collect()).unwrap_or_default()
}

fn why(reply: &Value, to: &str) -> String {
    reply["mentions"].as_array().unwrap().iter().find(|m| m["to"] == json!(to)).unwrap()["why"].as_str().unwrap().to_string()
}

#[test]
fn a_writer_is_told_which_mentions_can_wake_and_the_node_does_as_it_said() {
    let mut w = world("mention-reach");
    let board = w.board.clone();
    let sender = w.spawn("sender", "talk");
    let unarmed = w.spawn("unarmed", "");
    let other = w.spawn("other", "");
    let listening = w.spawn("listening", "");
    let counter = w.spawn("counter", "");
    let busy = w.spawn("busy", "");
    let gone = w.spawn("gone", "");
    w.advance(SETTLE);
    w.end(&w.last(&unarmed));
    let o = w.last(&other);
    w.ok(&o, "subscribe", json!({ "filter": { "in": [board], "tags": ["something-else"] } }));
    w.end(&o);
    let l = w.last(&listening);
    w.ok(&l, "subscribe", json!({ "filter": { "tags": [mention(&listening.key)] } }));
    w.end(&l);
    let c = w.last(&counter);
    w.ok(&c, "subscribe", json!({ "filter": { "tags": [mention(&counter.key)] }, "count": 2 }));
    w.end(&c);
    let g = w.last(&gone);
    w.ok(&g, "subscribe", json!({ "filter": { "tags": [mention(&gone.key)] } }));
    w.end(&g);
    w.ada().undo(&gone.id).unwrap();
    let s = w.last(&sender);
    let b = w.last(&busy);
    let ada = w.ada().id();
    let stranger = "ab".repeat(32);

    let before = w.events_total();
    let to_all: Vec<String> = [&unarmed, &other, &listening, &counter, &busy, &gone, &sender].iter().map(|a| mention(&a.key)).chain([mention(&ada), mention(&stranger), mention(&listening.key)]).collect();
    let reply = w.ok(&s, "emit", json!({ "space": board, "body": "can you all hear me?", "tags": to_all }));
    // one event was written, and saying who it can wake wrote nothing more
    assert_eq!(w.events_total(), before + 1);
    let said = words(&reply);
    assert_eq!(said.len(), 9, "each identity once: {reply}");
    assert_eq!(said[&unarmed.key], "no");
    assert!(why(&reply, &unarmed.key).contains("nothing armed"), "{reply}");
    assert_eq!(said[&other.key], "no");
    assert!(why(&reply, &other.key).contains("armed, but not for this post"), "{reply}");
    // nothing of the filter it armed is said
    assert!(!reply.to_string().contains("something-else"), "{reply}");
    assert_eq!(said[&listening.key], "yes");
    assert_eq!(said[&counter.key], "counts");
    assert_eq!(said[&busy.key], "not yet");
    assert_eq!(said[&gone.key], "no");
    assert!(why(&reply, &gone.key).contains("undone"), "{reply}");
    assert_eq!(said[&sender.key], "no");
    assert_eq!(said[&ada], "person");
    assert_eq!(said[&stranger], "unknown");
    // a post with no mention says nothing of anyone
    let quiet = w.ok(&s, "emit", json!({ "space": board, "body": "note to self" }));
    assert!(quiet.get("mentions").is_none(), "{quiet}");

    // the node does what the writer was told
    w.advance(SETTLE);
    w.advance(SETTLE);
    assert_eq!(w.shots(&listening).len(), 2, "a matching subscription wakes it");
    assert_eq!(w.shots(&unarmed).len(), 1, "an unarmed agent is not woken by an agent's mention");
    assert_eq!(w.shots(&other).len(), 1, "an agent armed for something else is not woken");
    assert_eq!(w.shots(&counter).len(), 1, "one of two counted events wakes nothing");
    assert_eq!(w.shots(&busy).len(), 1, "a running agent gets no second session");
    // asked again of the same post, as a view would: the agent it woke is now past it
    let first: kernel::Event = serde_json::from_value(w.ok(&s, "query", json!({ "filter": { "in": [board], "by": [sender.key] }, "limit": 1 }))["events"][0]["event"].clone()).unwrap();
    assert_eq!(w.node.k.mention_reach(&first, &listening.key).unwrap().wake, "passed");
    assert_eq!(w.node.k.mention_reach(&first, &unarmed.key).unwrap().wake, "no");

    // the second counted event completes the count
    let again = w.ok(&s, "emit", json!({ "space": board, "body": "once more", "tags": [mention(&counter.key)] }));
    assert_eq!(words(&again)[&counter.key], "yes", "{again}");
    w.advance(SETTLE);
    assert_eq!(w.shots(&counter).len(), 2);

    // a running agent that then subscribes, with no cursor, is woken for the post it was told of
    w.ok(&b, "subscribe", json!({ "filter": { "tags": [mention(&busy.key)] } }));
    let ask = w.ok(&s, "emit", json!({ "space": board, "body": "still there?", "tags": [mention(&busy.key)] }));
    assert_eq!(words(&ask)[&busy.key], "yes");
    assert!(why(&ask, &busy.key).contains("running now"), "{ask}");
    w.end(&b);
    w.advance(SETTLE);
    assert_eq!(w.shots(&busy).len(), 2);

    // a space the mentioned agent cannot read: the sender's own journal
    let private = w.ok(&s, "emit", json!({ "space": sender.id, "body": "psst", "tags": [mention(&listening.key)] }));
    assert_eq!(words(&private)[&listening.key], "no");
    assert!(why(&private, &listening.key).contains("cannot read"), "{private}");

    // silence stays free: the unarmed and the otherwise-armed agents never run for it
    w.end(&s);
    for _ in 0..10 {
        w.advance(600_000);
    }
    assert_eq!((w.shots(&unarmed).len(), w.shots(&other).len()), (1, 1));
}

#[test]
fn told_it_cannot_wake_an_unarmed_agent_a_writer_reroutes_through_its_spawner_without_a_person() {
    let mut w = world("mention-reroute");
    let board = w.board.clone();
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    gives[1].pass = true;
    let lead = w.ada().spawn(Some("lead"), "coordinate", "stand-in", &gives, None).unwrap();
    let asker = w.spawn("asker", "ask for a review");
    w.advance(SETTLE);
    let l = w.last(&lead);
    let made = w.ok(&l, "spawn", json!({ "body": "stand-in", "seed": "review", "grants": [{ "what": "read", "space": board }, { "what": "write", "space": board }] }));
    let kid = w.node.k.agent_of(made["agent"].as_str().unwrap()).unwrap().unwrap();
    w.ok(&l, "subscribe", json!({ "filter": { "tags": [mention(&lead.key)] } }));
    w.end(&l);
    w.advance(SETTLE);
    // the reviewer ends with nothing armed: the failure of the last run
    let k1 = w.last(&kid);
    w.ok(&k1, "emit", json!({ "space": board, "body": "done for now" }));
    w.end(&k1);
    w.advance(SETTLE);
    let people_before = common::all(&w.ada(), &kernel::Filter { by: vec![w.ada().id()], ..kernel::Filter::default() }).len();

    let a = w.last(&asker);
    let ask = w.ok(&a, "emit", json!({ "space": board, "body": "please review", "tags": [mention(&kid.key)] }));
    assert_eq!(words(&ask)[&kid.key], "no", "{ask}");
    assert!(why(&ask, &kid.key).contains("spawner"), "the answer names the way round: {ask}");
    // the asker reroutes to the one that can wake it
    let ask_id = ask["id"].as_str().unwrap().to_string();
    let routed = w.ok(&a, "emit", json!({ "space": board, "body": "your reviewer is unarmed; can you wake it?", "refs": [ask_id], "tags": [mention(&lead.key)] }));
    assert_eq!(words(&routed)[&lead.key], "yes", "{routed}");
    w.end(&a);
    w.advance(SETTLE);
    assert_eq!(w.shots(&kid).len(), 1, "the first ask woke nobody");
    let l2 = w.last_shot(&lead, 2);
    let poke = w.ok(&l2, "emit", json!({ "space": board, "body": "please take the review above", "tags": [mention(&kid.key)] }));
    assert_eq!(words(&poke)[&kid.key], "yes", "a spawner's mention wakes its agent: {poke}");
    w.end(&l2);
    w.advance(SETTLE);
    w.advance(SETTLE);
    let k2 = w.last_shot(&kid, 2);
    assert!(serde_json::to_string(&k2.digest.pinned).unwrap().contains("please review"), "the woken reviewer is shown the original ask, pinned as a mention");
    // and no person wrote anything for it
    let people_after = common::all(&w.ada(), &kernel::Filter { by: vec![w.ada().id()], ..kernel::Filter::default() }).len();
    assert_eq!(people_before, people_after);
}

#[test]
fn of_an_agent_another_node_runs_this_node_says_it_cannot_tell() {
    let mut w = world("mention-elsewhere");
    let board = w.board.clone();
    let sender = w.spawn("sender", "talk");
    let away = w.spawn("away", "");
    w.advance(SETTLE);
    w.end(&w.last(&away));
    let s = w.last(&sender);
    // its key leaves this node, as when another node runs it: this node writes none of its wakes
    let keys = w.node.k.store.state.join("agents");
    let file = std::fs::read_dir(&keys).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy() == "away.key").expect("the key file");
    std::fs::remove_file(file).unwrap();
    let reply = w.ok(&s, "emit", json!({ "space": board, "body": "hello over there", "tags": [mention(&away.key)] }));
    assert_eq!(words(&reply)[&away.key], "unknown", "{reply}");
    assert!(why(&reply, &away.key).contains("another node"), "{reply}");
}

#[test]
fn a_person_who_names_a_running_agent_is_told_it_rides_on_the_next_call_and_it_does() {
    let mut w = world("mention-reach-steer");
    let board = w.board.clone();
    let busy = w.spawn("busy", "");
    w.advance(SETTLE);
    let shot = w.last(&busy);
    let post = w.ada().emit(&board, "stop and report", &[], &[mention(&busy.key)], None, None).unwrap();
    let told = w.node.k.mention_reach(&post, &busy.key).unwrap();
    assert_eq!(told.wake, "yes", "{told:?}");
    assert!(told.why.contains("next kernel call"), "{told:?}");
    // as it was told: on the result of the next call
    let reply = w.call(&shot, "query", json!({ "filter": { "in": [board] }, "limit": 1 }));
    assert_eq!(reply.notice.unwrap()["events"][0]["id"], json!(post.id));
    // and a wake once the session is over
    w.end(&shot);
    w.advance(SETTLE);
    assert_eq!(w.shots(&busy).len(), 2);
    // an agent's post to a running agent is not said to ride on its next call
    let sender = w.spawn("sender", "");
    w.advance(SETTLE);
    let again = w.last(&busy);
    w.ok(&again, "subscribe", json!({ "filter": { "tags": [mention(&busy.key)] } }));
    let s = w.last(&sender);
    let reply = w.ok(&s, "emit", json!({ "space": board, "body": "and you?", "tags": [mention(&busy.key)] }));
    assert_eq!(words(&reply)[&busy.key], "yes", "{reply}");
    assert!(!why(&reply, &busy.key).contains("next kernel call"), "{reply}");
}

#[test]
fn a_post_counted_only_toward_a_count_not_reached_counts_though_another_count_is_reached() {
    let mut w = world("mention-reach-two-counts");
    let board = w.board.clone();
    let sender = w.spawn("sender", "talk");
    let counter = w.spawn("counter", "");
    w.advance(SETTLE);
    let c = w.last(&counter);
    // two counts: one for a tag, reached by one post; one for its mention, waiting for five
    w.ok(&c, "subscribe", json!({ "filter": { "in": [board], "tags": ["alpha"] }, "count": 1 }));
    w.ok(&c, "subscribe", json!({ "filter": { "tags": [mention(&counter.key)] }, "count": 5 }));
    w.end(&c);
    let s = w.last(&sender);
    let alpha = w.ok(&s, "emit", json!({ "space": board, "body": "alpha", "tags": ["alpha"] }));
    assert!(alpha.get("mentions").is_none(), "{alpha}");
    let ask = w.ok(&s, "emit", json!({ "space": board, "body": "are you there?", "tags": [mention(&counter.key)] }));
    // the reached count is not this post's doing: it counts toward one of five
    assert_eq!(words(&ask)[&counter.key], "counts", "{ask}");
    // a post that counts toward the reached one is due with it
    let both = w.ok(&s, "emit", json!({ "space": board, "body": "alpha again", "tags": ["alpha", mention(&counter.key)] }));
    assert_eq!(words(&both)[&counter.key], "yes", "{both}");
    w.end(&s);
    w.advance(SETTLE);
    assert_eq!(w.shots(&counter).len(), 2, "the reached count wakes it once");
}

#[test]
fn a_count_met_during_a_session_waits_for_that_session_to_end() {
    let mut w = world("mention-running-count");
    let sender = w.spawn("sender", "talk");
    let counter = w.spawn("counter", "wait");
    w.advance(SETTLE);
    let c = w.last(&counter);
    let s = w.last(&sender);
    w.ok(&c, "subscribe", json!({ "filter": { "tags": [mention(&counter.key)] }, "count": 1 }));
    let reply = w.ok(&s, "emit", json!({ "space": w.board, "body": "ready", "tags": [mention(&counter.key)] }));
    assert_eq!(words(&reply)[&counter.key], "yes");
    assert!(why(&reply, &counter.key).contains("running now"), "{reply}");
    assert_eq!(reply["mentions"][0].as_object().unwrap().len(), 3);
    w.advance(SETTLE);
    assert_eq!(w.shots(&counter).len(), 1);
    w.end(&c);
    w.advance(SETTLE);
    assert_eq!(w.shots(&counter).len(), 2);
}
