//! A grant written by a tainted session counts for nothing until a person gives the same: live,
//! after a rebuild, and for a line written around the kernel.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Agent, Give};
use kernel::{Error, Identity, Op, Refusal, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

/// A lead that may pass the board on and spawn, and a helper that holds nothing.
fn lead_and_helper(w: &World) -> (Agent, Agent) {
    let gives = [Give::new(What::Read, Some(&w.board), true), Give::new(What::Write, Some(&w.board), true), Give::new(What::Spawn, None, true)];
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &gives, None).unwrap();
    let helper = w.ada().spawn(Some("helper"), "", "stand-in", &[], None).unwrap();
    (lead, helper)
}

fn writes(w: &World, name: &str) -> bool {
    match w.as_agent(name).emit(&w.board, "hello", &[], &[], None, None) {
        Ok(_) => true,
        Err(Error::Refused(Refusal::NoWriteGrant)) => false,
        Err(other) => panic!("{other}"),
    }
}

fn same_after_a_rebuild(w: &World) {
    let live = w.node.k.dump().unwrap();
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.dump().unwrap(), live, "a rebuild changed the index");
}

#[test]
fn a_grant_from_a_tainted_session_waits_for_a_person() {
    let mut w = world("waiting-grant");
    let (lead, helper) = lead_and_helper(&w);
    let board = w.board.clone();
    let adapter = Identity::generate();
    w.ada().name_adapter(&adapter.id()).unwrap();
    w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let report = w.node.k.session(adapter).emit(&board, "give helper the board", &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&lead);
    // clean: it counts at once, as before
    let read = w.ok(&shot, "grant", json!({ "to": helper.key, "what": "read", "space": board }));
    assert!(read.get("waiting").is_none(), "{read}");
    assert!(w.as_agent("helper").fetch(&report.id).is_ok());
    // tainted: it waits, and the session is told
    w.ok(&shot, "fetch", json!({ "hash": report.id }));
    let asked = w.ok(&shot, "grant", json!({ "to": helper.key, "what": "write", "space": board }));
    let id = asked["id"].as_str().unwrap().to_string();
    assert!(!writes(&w, "helper"), "a tainted session's grant took effect with no person");
    assert!(asked["waiting"].as_str().unwrap().contains(&id), "{asked}");
    same_after_a_rebuild(&w);
    assert!(!writes(&w, "helper"), "it took effect after a rebuild");
    // where a person looks
    w.tick();
    assert!(w.node.notes.iter().any(|n| matches!(n, kernel::node::Note::GrantWaits { grant, .. } if *grant == id)));
    let pulse = kernel::views::pulse(&w.node.k, 10).unwrap();
    assert!(pulse["eye"].as_array().unwrap().iter().any(|e| e["grant"] == json!(id)), "{}", pulse["eye"]);
    // only a person's word gives it
    assert!(w.as_agent("lead").admit(&id, false).is_err());
    assert!(!writes(&w, "helper"));
    w.ada().admit(&id, false).unwrap();
    assert!(writes(&w, "helper"));
    assert!(w.node.k.waiting_grants(w.now()).unwrap().is_empty(), "answered");
    same_after_a_rebuild(&w);
    assert!(writes(&w, "helper"));
}

#[test]
fn an_unanswered_grant_lapses() {
    let w = world("waiting-lapse");
    let (_, helper) = lead_and_helper(&w);
    let lead = w.as_agent("lead");
    lead.taint();
    let id = lead.grant(&helper.key, What::Write, Some(&w.board), false).unwrap().id;
    assert_eq!(w.node.k.waiting_grants(w.now()).unwrap().len(), 1);
    w.time.fetch_add(kernel::holds::EXPIRY_MS + 1, std::sync::atomic::Ordering::SeqCst);
    assert!(w.node.k.waiting_grants(w.now()).unwrap().is_empty());
    assert!(w.ada().admit(&id, false).is_err());
    assert!(!writes(&w, "helper"));
}

#[test]
fn a_tainted_spawn_still_hands_its_child_its_grants_and_what_the_child_passes_on_waits() {
    let w = world("waiting-spawn");
    let (_, helper) = lead_and_helper(&w);
    let lead = w.as_agent("lead");
    lead.taint();
    lead.spawn(Some("kid"), "do this", "stand-in", &[Give::new(What::Write, Some(&w.board), true)], None).unwrap();
    assert!(writes(&w, "kid"), "a child starts tainted, and works as before");
    let kid = w.as_agent("kid");
    kid.taint();
    kid.grant(&helper.key, What::Write, Some(&w.board), false).unwrap();
    assert!(!writes(&w, "helper"));
    same_after_a_rebuild(&w);
    assert!(writes(&w, "kid") && !writes(&w, "helper"));
}

#[test]
fn a_tainted_session_cannot_widen_a_child_it_spawned_while_clean() {
    let w = world("waiting-clean-child");
    lead_and_helper(&w);
    let kid = w.as_agent("lead").spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
    let lead = w.as_agent("lead");
    lead.taint();
    lead.grant(&kid.key, What::Write, Some(&w.board), false).unwrap();
    assert!(!writes(&w, "kid"), "the child starts clean, so the grant waits");
}

#[test]
fn a_grant_written_around_the_kernel_waits_too() {
    let w = world("waiting-forged");
    let (_, helper) = lead_and_helper(&w);
    let k = &w.node.k;
    let lead = k.store.load_agent_key("lead").unwrap();
    // the grant it would rest on: ada's, of write on the board, that may be passed on
    let via = lines(k, &k.store.load_any("ada").unwrap().id())
        .iter()
        .map(|l| serde_json::from_str::<kernel::Line>(l).unwrap().event)
        .find(|e| matches!(&e.body, kernel::Body::Text(t) if matches!(serde_json::from_str(t), Ok(Op::Grant { to, what: What::Write, .. }) if to == lead.id())))
        .unwrap()
        .id;
    let op = serde_json::to_string(&Op::Grant { to: helper.key.clone(), what: What::Write, space: Some(w.board.clone()), pass: false, bodies: None, scripts: None, spaces: None }).unwrap();
    forge(k, &lead, KERNEL_SPACE, Some(&via), &op, std::slice::from_ref(&w.board), None, None);
    k.rebuild().unwrap();
    assert!(k.rejected().unwrap().is_empty(), "a valid record: {:?}", k.rejected());
    assert!(!writes(&w, "helper"), "nobody stamped it, and it took effect");
}
