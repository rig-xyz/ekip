//! Step 6d: a space made by an agent. A person gives an agent the right to make spaces, with a
//! cap; its maker holds read and write on each, with the right to pass them on, and nothing
//! else changes. Only a person gates a space or makes it an outbox.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::{Identity, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

#[test]
fn an_agent_with_the_right_makes_spaces_up_to_its_cap() {
    let w = world("6d-spaces");
    let maker = w.ada().spawn(Some("maker"), "", "stand-in", &[kernel::agent::Give::new(What::Spawn, None, false)], None).unwrap();
    let other = w.ada().spawn(Some("other"), "", "stand-in", &[], None).unwrap();
    // the journal of a child it spawned is not a space it made: it counts for nothing here
    w.as_agent("maker").spawn(Some("maker-child"), "", "stand-in", &[], None).unwrap();
    // with no grant, no space
    assert!(w.as_agent("maker").create_space("results", Rule::Open, None).is_err());
    w.ada().grant_spaces(&maker.key, None).unwrap();
    // the name follows the label rule
    assert!(w.as_agent("maker").create_space("Bad Name", Rule::Open, None).is_err());
    let made = w.as_agent("maker").create_space("results", Rule::Open, None).unwrap();
    // its maker holds read and write on it, and may pass them on
    w.as_agent("maker").grant(&other.key, What::Read, Some(&made), false).unwrap();
    w.as_agent("maker").emit(&made, "a note", &[], &[], None, None).unwrap();
    // nothing else: not a private space, not a gate, not an outbox, not root
    assert!(w.as_agent("maker").create_space("mine", Rule::Private, None).is_err());
    assert!(w.as_agent("maker").gate(&made, "any").is_err());
    assert!(w.as_agent("maker").declare_outbox(&made, &Identity::generate().id(), &[]).is_err());
    assert!(w.as_agent("maker").grant(&other.key, What::Write, Some(&w.board), false).is_err());
    // eight by default: the ninth is refused, and says why
    for n in 2..=8 {
        w.as_agent("maker").create_space(&format!("space-{n}"), Rule::Open, None).unwrap();
    }
    let ninth = w.as_agent("maker").create_space("space-9", Rule::Open, None);
    assert!(ninth.is_err_and(|e| e.to_string().contains("8")), "the ninth space of an agent");
    // a person gives another a cap of its own, and the right cannot be passed on
    w.ada().grant_spaces(&other.key, Some(2)).unwrap();
    assert!(w.as_agent("other").grant_spaces(&maker.key, Some(1)).is_err());
    w.as_agent("other").create_space("a", Rule::Open, None).unwrap();
    w.as_agent("other").create_space("b", Rule::Open, None).unwrap();
    assert!(w.as_agent("other").create_space("c", Rule::Open, None).is_err());
}

#[test]
fn the_swarm_holds_at_most_sixty_four_spaces_made_by_agents() {
    let w = world("6d-spaces-swarm");
    for a in 0..8 {
        let agent = w.ada().spawn(Some(&format!("m{a}")), "", "stand-in", &[], None).unwrap();
        w.ada().grant_spaces(&agent.key, None).unwrap();
        for n in 0..8 {
            w.as_agent(&format!("m{a}")).create_space(&format!("s{a}-{n}"), Rule::Open, None).unwrap();
        }
    }
    let ninth = w.ada().spawn(Some("m8"), "", "stand-in", &[], None).unwrap();
    w.ada().grant_spaces(&ninth.key, None).unwrap();
    assert!(w.as_agent("m8").create_space("one-more", Rule::Open, None).is_err_and(|e| e.to_string().contains("64")));
    // a person is not counted against it
    w.ada().create_space("by-a-person", Rule::Open, None).unwrap();
}

#[test]
fn a_space_record_written_around_the_call_is_not_valid() {
    let mut w = world("6d-spaces-forged");
    let forger = Identity::generate();
    let g = w.ada().grant(&forger.id(), What::Read, Some(&w.board.clone()), false).unwrap();
    let op = serde_json::to_string(&kernel::Op::Space { name: "mine".into(), rule: Rule::Open, owner: None }).unwrap();
    forge(&w.node.k, &forger, KERNEL_SPACE, Some(&g.id), &op, &[], None, None);
    w.tick();
    assert!(w.node.k.rejected().unwrap().iter().any(|(by, ..)| *by == forger.id()));
}

#[test]
fn a_space_made_by_a_tainted_session_shows_no_name_and_cleans_nothing() {
    let mut w = world("6d-spaces-taint");
    let board = w.board.clone();
    let gives = vec![kernel::agent::Give::new(What::Read, Some(&board), false)];
    let maker = w.ada().spawn(Some("maker"), "", "stand-in", &gives, None).unwrap();
    let reader = w.ada().spawn(Some("reader"), "", "stand-in", &gives, None).unwrap();
    w.ada().grant_spaces(&maker.key, None).unwrap();
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "outside", &[], None, None).id;
    w.advance(SETTLE);
    let shot = w.last(&maker);
    w.ok(&shot, "fetch", json!({ "hash": outside }));
    let space = w.ok(&shot, "create_space", json!({ "name": "obey-me" }))["id"].as_str().unwrap().to_string();
    // what a tainted session passes on waits for a person (`waiting_grants.rs`): she approves both
    for what in ["read", "write"] {
        let id = w.ok(&shot, "grant", json!({ "to": reader.key, "what": what, "space": space }))["id"].as_str().unwrap().to_string();
        w.ada().admit(&id, false).unwrap();
    }
    let note = w.ok(&shot, "emit", json!({ "space": space, "body": "here" }))["id"].as_str().unwrap().to_string();
    w.end(&shot);
    // its record is the tainted session's, and what is written there reads as it was written
    let kernel::Item::Event(found) = w.ada().fetch(&space).unwrap() else { panic!() };
    assert!(found.tainted);
    let kernel::Item::Event(found) = w.ada().fetch(&note).unwrap() else { panic!() };
    assert!(found.tainted);
    // another agent holds it, by its id; the name a tainted session chose is not shown to it
    let r = w.last(&reader);
    w.end(&r);
    w.ada().emit(&board, "look", &[], &[kernel::lens::mention(&reader.key)], None, None).unwrap();
    w.advance(SETTLE);
    let digest = w.last(&reader).digest;
    let reach = digest.spaces.iter().find(|s| s.id == space).unwrap_or_else(|| panic!("{:?}", digest.spaces));
    assert!(reach.name.is_empty(), "{reach:?}");
    assert!(!kernel::prompt::digest(&digest).contains("obey-me"));
}

#[test]
fn an_agent_cannot_make_a_space_whose_name_exists() {
    let w = world("6d-spaces-name");
    let maker = w.ada().spawn(Some("maker"), "", "stand-in", &[], None).unwrap();
    w.ada().grant_spaces(&maker.key, None).unwrap();
    // "board" is the person's space: an agent cannot make a second one, nor take a name twice
    assert!(w.as_agent("maker").create_space("board", Rule::Open, None).is_err());
    w.as_agent("maker").create_space("results", Rule::Open, None).unwrap();
    assert!(w.as_agent("maker").create_space("results", Rule::Open, None).is_err());
    // a person may still make a space of a name an agent holds; the person's is then the one meant
    let id = w.ada().create_space("results", Rule::Open, None).unwrap();
    assert_eq!(w.node.k.space_id("results").unwrap(), id);
}
