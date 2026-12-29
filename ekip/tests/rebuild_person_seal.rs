//! What the running node accepted, an index built again from the files
//! accepts too. A key that a sealed agent record names, and never answered, is bound by that
//! record unless it is a person's key.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::{Identity, Op, What, KERNEL_SPACE};
use world::*;

/// `named_first`: whether the key is named a person before or after it is given its grant.
fn spawns_alike_live_and_rebuilt(name: &str, named_first: bool) {
    let mut w = world(name);
    let ada = w.node.k.store.load_key("ada").unwrap();
    let root = w.node.k.root();
    let kay = Identity::generate();
    w.node.k.store.save_key("kay", &kay).unwrap();
    // a sealed agent record for a key that never answers it
    let record = Op::Agent { key: kay.id(), body: "stand-in".into(), seed: "".into(), label: None, script: None, model: None, effort: None, sealed: Some(true), writes: None };
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &serde_json::to_string(&record).unwrap(), &[], None, None);
    w.tick();
    if named_first {
        w.ada().name_person(&kay.id()).unwrap();
        w.tick();
    }
    w.ada().give_with(&kay.id(), &Give::new(What::Spawn, None, false)).unwrap();
    w.tick();
    if !named_first {
        w.ada().name_person(&kay.id()).unwrap();
        w.tick();
    }
    let kid = w.node.k.session_as("kay").unwrap().spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
    assert!(!kid.sealed);
    let is_agent = |w: &World| w.node.k.agents().unwrap().into_iter().any(|a| a.key == kid.key);
    assert!(is_agent(&w), "the running node has the agent");
    let dump = w.node.k.dump().unwrap();
    w.node.k.rebuild().unwrap();
    assert!(is_agent(&w), "after a rebuild the agent is gone: {:?}", w.node.k.rejected().unwrap());
    assert_eq!(w.node.k.dump().unwrap(), dump, "a rebuild changed the index");
}

#[test]
fn a_key_named_a_person_before_its_grant_spawns_alike_after_a_rebuild() {
    spawns_alike_live_and_rebuilt("rebuild-person-first", true);
}

#[test]
fn a_key_named_a_person_after_its_grant_spawns_alike_after_a_rebuild() {
    spawns_alike_live_and_rebuilt("rebuild-person-after", false);
}
