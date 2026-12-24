//! A grant written by a tainted session counts for nothing, live, after a rebuild, and for a line
//! written around the kernel. A person who wants it gives the same, by the command they are shown.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Agent, Give};
use kernel::{Error, Identity, Op, Refusal, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

/// Run a command as the person would type it.
fn person_types(w: &World, line: &str) {
    let words: Vec<&str> = line.split(' ').skip(1).map(|word| if word == "<you>" { "ada" } else { word }).collect();
    let out = ekip(w, &words);
    assert!(out.status.success(), "{line}: {}", String::from_utf8_lossy(&out.stderr));
}

fn ekip(w: &World, words: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_ekip")).args(words).current_dir(&w.dir).env("EKIP_STATE", kernel::store::state_root().unwrap()).output().unwrap()
}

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
    let command = format!("ekip grant write --to {} --in {board} --as <you>", helper.key);
    assert!(asked["waiting"].as_str().unwrap().contains(&command), "{asked}");
    same_after_a_rebuild(&w);
    assert!(!writes(&w, "helper"), "it took effect after a rebuild");
    // where a person looks
    w.tick();
    assert!(w.node.notes.iter().any(|n| matches!(n, kernel::node::Note::GrantWaits { grant, .. } if *grant == id)));
    let pulse = kernel::views::pulse(&w.node.k, 10).unwrap();
    assert!(pulse["eye"].as_array().unwrap().iter().any(|e| e["grant"] == json!(id)), "{}", pulse["eye"]);
    let held = String::from_utf8(ekip(&w, &["holds"]).stdout).unwrap();
    assert!(held.contains(&id) && held.contains(&command), "{held}");
    // it does not go away by itself, and nothing but a person's own grant makes it count
    w.advance(kernel::holds::EXPIRY_MS + 1);
    assert_eq!(w.node.k.waiting_grants().unwrap().len(), 1);
    assert!(w.ada().admit(&id, false).is_err());
    assert!(!writes(&w, "helper"));
    person_types(&w, &command);
    assert!(writes(&w, "helper"));
    assert!(w.node.k.waiting_grants().unwrap().is_empty(), "given");
    same_after_a_rebuild(&w);
    assert!(writes(&w, "helper"));
}

/// Whatever the terms, the command shown gives the same: nothing is left waiting, and what the
/// person gave says what the tainted session's grant said.
#[test]
fn the_command_a_person_is_shown_gives_the_same_terms() {
    let w = world("waiting-terms");
    let (lead, helper) = lead_and_helper(&w);
    w.ada().give_with(&lead.key, &Give { what: What::Spawn, space: None, pass: true, bodies: None, scripts: true }).unwrap();
    let spaces = w.ada().grant_spaces_passable(&lead.key, None, true).unwrap().id;
    let session = w.as_agent("lead");
    session.taint();
    let bodies = Some(vec!["stand-in".to_string(), "other".to_string()]);
    let terms = |e: &kernel::Event| match &e.body {
        kernel::Body::Text(t) => serde_json::from_str::<serde_json::Value>(t).unwrap(),
        _ => panic!(),
    };
    let capped = serde_json::to_string(&Op::Grant { to: helper.key.clone(), what: What::Space, space: None, pass: false, bodies: None, scripts: None, spaces: Some(3) }).unwrap();
    let asked = [
        session.grant(&helper.key, What::Read, Some(&w.board), true).unwrap(),
        session.give_with(&helper.key, &Give { what: What::Spawn, space: None, pass: true, bodies, scripts: true }).unwrap(),
        session.give_with(&helper.key, &Give::new(What::Spawn, None, false)).unwrap(),
        session.give_with(&helper.key, &Give::new(What::Space, None, true)).unwrap(),
        // no call lets an agent name a cap, and the record can say one
        forge(&w.node.k, &w.node.k.store.load_agent_key("lead").unwrap(), KERNEL_SPACE, Some(&spaces), &capped, &[], None, None),
    ];
    let waiting = w.node.k.waiting_grants().unwrap();
    assert_eq!(waiting.iter().map(|g| &g.id).collect::<Vec<_>>(), asked.iter().map(|e| &e.id).collect::<Vec<_>>());
    for (g, e) in waiting.iter().zip(&asked) {
        person_types(&w, &g.command());
        assert!(!w.node.k.waiting_grants().unwrap().iter().any(|left| left.id == g.id), "still waits after `{}`", g.command());
        let last = lines(&w.node.k, &w.ada().id()).last().map(|l| serde_json::from_str::<kernel::Line>(l).unwrap().event).unwrap();
        assert_eq!(terms(&last), terms(e));
    }
    assert!(w.node.k.waiting_grants().unwrap().is_empty());
}

/// Nobody is asked about a grant to an agent that is no more.
#[test]
fn a_grant_to_an_undone_agent_is_not_shown() {
    let w = world("waiting-undone");
    let (_, helper) = lead_and_helper(&w);
    let lead = w.as_agent("lead");
    lead.taint();
    lead.grant(&helper.key, What::Write, Some(&w.board), false).unwrap();
    assert_eq!(w.node.k.waiting_grants().unwrap().len(), 1);
    w.ada().undo(&helper.id).unwrap();
    assert!(w.node.k.waiting_grants().unwrap().is_empty());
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

/// The two-tier recipe agents are given (`starter/topologies.md`), with the grants it names, from
/// a lead that has read outside content: the sub-lead makes its space, spawns a helper and shares
/// the space with it, all with no person, and can hand neither right on.
#[test]
fn the_two_tier_recipe_works_with_the_grants_it_names() {
    let w = world("waiting-two-tier");
    let recipe = include_str!("../starter/topologies.md").lines().skip_while(|l| !l.contains("Two-Tier")).find(|l| l.contains("*How:*")).unwrap();
    let named: Vec<Give> = recipe
        .split('`')
        .filter(|code| code.starts_with("{\"what\""))
        .map(|code| serde_json::from_str::<serde_json::Value>(&code.replace("[...]", "[\"stand-in\"]")).unwrap())
        .map(|v| Give { what: serde_json::from_value(v["what"].clone()).unwrap(), space: None, pass: v["pass"].as_bool().unwrap(), bodies: v.get("bodies").map(|b| serde_json::from_value(b.clone()).unwrap()), scripts: false })
        .collect();
    assert_eq!(named.iter().map(|g| g.what).collect::<Vec<_>>(), [What::Spawn, What::Space]);
    // as `ekip up` gives them to the lead (`main.rs`)
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &[Give::new(What::Spawn, None, true)], None).unwrap();
    w.ada().grant_spaces_passable(&lead.key, Some(16), true).unwrap();
    let lead = w.as_agent("lead");
    lead.taint();
    lead.spawn(Some("sub"), "", "stand-in", &named, None).unwrap();
    let sub = w.as_agent("sub");
    sub.taint();
    let branch = sub.create_space("branch", kernel::Rule::Open, None).unwrap();
    let share = [Give::new(What::Read, Some(&branch), false), Give::new(What::Write, Some(&branch), false)];
    let helper = sub.spawn(Some("sub-helper"), "", "stand-in", &share, None).unwrap();
    w.as_agent("sub-helper").emit(&branch, "found it", &[], &[], None, None).unwrap();
    sub.emit(&branch, "good", &[], &[], None, None).unwrap();
    assert!(w.node.k.waiting_grants().unwrap().is_empty(), "nothing in the recipe waits for a person");
    for right in &named {
        assert!(sub.give_with(&helper.key, right).is_err(), "{:?} can be handed on", right.what);
    }
}
