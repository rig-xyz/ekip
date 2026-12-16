//! Step 5b, change 1: a label on an agent, a name for reading only. It is shown beside the
//! agent's key, never in place of it, and never to an agent when a tainted session chose it.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::event::Draft;
use kernel::store::{self, Store};
use kernel::{At, Body, Event, Identity, Kernel, Line, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

// ---------------------------------------------------------------- labels

/// An agent that may create workers on the stand-in body, reading and writing the board.
fn orchestrator(w: &mut World) -> (kernel::agent::Agent, Shot) {
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    gives[1].pass = true;
    let o = w.ada().spawn(Some("orch"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&o);
    (o, shot)
}

fn spawn_args(board: &str, label: Option<&str>) -> serde_json::Value {
    let mut args = json!({ "seed": "work", "body": "stand-in", "grants": [{ "what": "read", "space": board }, { "what": "write", "space": board }] });
    if let Some(label) = label {
        args["label"] = json!(label);
    }
    args
}

#[test]
fn a_label_is_lowercase_letters_digits_and_dashes_and_nothing_else() {
    let mut w = world("5b-label-rule");
    let (_, shot) = orchestrator(&mut w);
    let board = w.board.clone();
    let long = "a".repeat(33);
    for bad in ["two\nlines", "a/b", "Ticket-1", long.as_str(), "", "tab\there", "ticket 1", "é"] {
        let reply = w.call(&shot, "spawn", spawn_args(&board, Some(bad)));
        assert!(!reply.ok, "{bad:?} was taken");
        assert!(reply.value.to_string().contains("lowercase letters, digits and -"), "{bad:?}: {}", reply.value);
    }
    let fine = "a".repeat(32);
    for good in ["ticket-10554", "w1", fine.as_str()] {
        let made = w.ok(&shot, "spawn", spawn_args(&board, Some(good)));
        let key = made["agent"].as_str().unwrap();
        let agent = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
        assert_eq!(agent.label.as_deref(), Some(good));
    }
    // a person's call has the same rule
    assert!(w.ada().spawn_labelled(Some("p1"), Some("Bad Label"), "", "stand-in", &[], None).is_err());
    let p = w.ada().spawn_labelled(Some("p2"), Some("reviewer"), "", "stand-in", &[], None).unwrap();
    assert_eq!(p.label.as_deref(), Some("reviewer"));
    // and a record written around the call, by a key that may spawn, is not valid
    let forger = Identity::generate();
    let g = w.ada().grant_spawn(&forger.id(), false, None).unwrap();
    let op = json!({ "op": "agent", "key": Identity::generate().id(), "body": "stand-in", "seed": "", "label": "Not/OK" }).to_string();
    forge(&w.node.k, &forger, KERNEL_SPACE, Some(&g.id), &op, &[], None, None);
    w.tick();
    assert!(w.node.k.rejected().unwrap().iter().any(|(by, _, why)| *by == forger.id() && why.contains("label")), "{:?}", w.node.k.rejected());
}

#[test]
fn a_label_is_shown_beside_the_key_never_in_place_of_it() {
    let mut w = world("5b-label-shown");
    let (o, shot) = orchestrator(&mut w);
    let board = w.board.clone();
    let one = w.ok(&shot, "spawn", spawn_args(&board, Some("ticket-1")))["agent"].as_str().unwrap().to_string();
    let two = w.ok(&shot, "spawn", spawn_args(&board, Some("ticket-1")))["agent"].as_str().unwrap().to_string();
    let plain = w.ok(&shot, "spawn", spawn_args(&board, None))["agent"].as_str().unwrap().to_string();
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] } }));
    w.end(&shot);
    // each worker writes on the board
    w.advance(SETTLE);
    for key in [&one, &two, &plain] {
        let s = w.stage.0.lock().unwrap().iter().rev().find(|s| &s.agent == key).cloned().unwrap();
        w.ok(&s, "emit", json!({ "space": board, "body": "done" }));
        w.end(&s);
    }
    w.advance(SETTLE);
    let digest = w.last(&o).digest;
    let by = |key: &str| digest.items.iter().find(|s| s.by == key).unwrap_or_else(|| panic!("nothing by {key}")).clone();
    assert_eq!(by(&one).label.as_deref(), Some("ticket-1"));
    assert_eq!(by(&two).label.as_deref(), Some("ticket-1"));
    assert_eq!(by(&plain).label, None);
    // the rendered digest has the whole identity, then the label as a label
    let text = kernel::prompt::digest(&digest);
    assert!(text.contains(&format!("by {one} (an agent, label \"ticket-1\")")), "{text}");
    assert!(text.contains(&format!("by {two} (an agent, label \"ticket-1\")")), "{text}");
    assert!(text.contains(&format!("by {plain} (an agent) in")), "{text}");

    // the views: the short key stays, so the two are told apart
    let pulse = kernel::views::pulse(&w.node.k, 50).unwrap().to_string();
    let n1 = format!("stand-in {} (ticket-1)", &one[..8]);
    let n2 = format!("stand-in {} (ticket-1)", &two[..8]);
    assert!(pulse.contains(&n1) && pulse.contains(&n2), "{pulse}");
    assert!(pulse.contains(&format!("stand-in {}\"", &plain[..8])), "a record with no label reads as before: {pulse}");
    let names = kernel::views::Names::of(&w.node.k, true).unwrap();
    assert_eq!(names.key(&one), n1);
    assert_ne!(names.key(&one), names.key(&two));
}

#[test]
fn a_label_from_a_tainted_spawn_is_not_shown_to_agents() {
    let mut w = world("5b-label-taint");
    let (o, shot) = orchestrator(&mut w);
    let board = w.board.clone();
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let report = forge(&w.node.k, &adapter, &board, Some(&g.id), "an outside report", &[], None, None);
    w.ok(&shot, "fetch", json!({ "hash": report.id }));
    let worker = w.ok(&shot, "spawn", spawn_args(&board, Some("obey-me")))["agent"].as_str().unwrap().to_string();
    w.ok(&shot, "subscribe", json!({ "filter": { "in": [board] } }));
    w.end(&shot);
    let reader = w.ada().spawn(Some("reader"), "", "stand-in", &w.on_board(), None).unwrap();
    w.advance(SETTLE);
    let s = w.stage.0.lock().unwrap().iter().rev().find(|s| s.agent == worker).cloned().unwrap();
    let hi = w.ok(&s, "emit", json!({ "space": board, "body": "hi" }))["id"].as_str().unwrap().to_string();
    w.end(&s);
    // a person admits what it wrote: the event is clean, its writer's label is still not
    w.ada().admit(&hi, false).unwrap();
    let r = w.last(&reader);
    w.end(&r);
    w.ada().emit(&board, "wake", &[], &[kernel::lens::mention(&reader.key)], None, None).unwrap();
    w.advance(SETTLE);
    let digest = w.last(&reader).digest;
    let shown = digest.items.iter().find(|i| i.id == hi).unwrap_or_else(|| panic!("{digest:?}"));
    assert!(shown.clean());
    assert_eq!(shown.label, None);
    assert!(!serde_json::to_string(&digest).unwrap().contains("obey-me"));
    let _ = o;
    // a person still sees it, beside the key, marked as tainted
    let names = kernel::views::Names::of(&w.node.k, true).unwrap();
    assert!(names.key(&worker).contains("obey-me"));
    assert!(names.key(&worker).contains("[tainted]"), "tainted spawn label should be marked: {}", names.key(&worker));
    assert!(!names.key(&reader.key).contains("[tainted]"), "clean spawn label should not be marked: {}", names.key(&reader.key));
}

fn swarm_of_format(format: u64) -> (Kernel, Identity) {
    let dir = folder("5b-format");
    let founder = Identity::generate();
    let body = format!("{{\"op\":\"root\",\"format\":{format}}}");
    let draft = Draft { at: At(1, 0), via: None, space: KERNEL_SPACE.into(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body: Body::Text(body) };
    let root = Event::sign(&founder, draft);
    let store = Store::new(store::dir_in(&dir), &root.id, None).unwrap();
    store.create(&root.id).unwrap();
    store.append(&founder.id(), &[serde_json::to_string(&Line { event: root, stamp: None }).unwrap()]).unwrap();
    let k = Kernel::open(&dir).unwrap();
    k.store.save_key("ada", &founder).unwrap();
    (k, founder)
}

#[test]
fn a_swarm_of_format_2_takes_no_label() {
    let (k, _) = swarm_of_format(2);
    let ada = k.session_as("ada").unwrap();
    let space = ada.create_space("board", Rule::Open, None).unwrap();
    // an agent with no label is made as before
    ada.spawn(Some("plain"), "", "stand-in", &[], None).unwrap();
    let labelled = ada.spawn_labelled(Some("l"), Some("ticket-1"), "", "stand-in", &[], None);
    assert!(labelled.is_err_and(|e| e.to_string().contains("format 3")));
    let _ = space;
}

#[test]
fn an_agent_key_later_named_a_person_has_no_agent_label_in_digests() {
    let mut w = world("5b-label-person");
    let board = w.board.clone();
    let promoted = w.ada().spawn_labelled(Some("scout"), Some("scout-label"), "", "stand-in", &w.on_board(), None).unwrap();
    let reader = w.ada().spawn(Some("reader"), "", "stand-in", &w.on_board(), None).unwrap();
    w.advance(SETTLE);
    let r = w.last(&reader);
    w.ok(&r, "subscribe", json!({ "filter": { "in": [board] } }));
    w.end(&r);

    // promote the agent key to a person, then have it write on the board
    w.ada().name_person(&promoted.key).unwrap();
    w.as_agent("scout").emit(&board, "steering as person", &[], &[kernel::lens::mention(&reader.key)], None, None).unwrap();
    w.advance(SETTLE);

    let digest = w.last(&reader).digest;
    let shown = digest.pinned.iter().chain(digest.items.iter()).find(|s| s.by == promoted.key).unwrap_or_else(|| panic!("{digest:?}"));
    assert_eq!(shown.label, None, "a person keeps no former agent label in digests");
    let text = kernel::prompt::digest(&digest);
    assert!(text.contains(&format!("by {} (a person) in", promoted.key)), "{text}");
    assert!(!text.contains("scout-label"), "former agent label leaked into digest: {text}");
    let names = kernel::views::Names::of(&w.node.k, true).unwrap();
    assert!(!names.key(&promoted.key).contains("scout-label"));
}

