//! Slice 3 of open by default: the log keeps the rule that a child is never more open than its
//! parent. An agent record written by an agent recorded sealed, that does not say sealed, is
//! refused by the index, whoever wrote it, when the log is read and when the index is rebuilt.
//! And a swarm that never uses `sealed` or `writes` writes its records as before.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Give, Narrow};
use kernel::{Identity, Op, What, KERNEL_SPACE};
use world::*;

fn agent_op(key: &str, sealed: Option<bool>) -> String {
    let op = Op::Agent { key: key.to_string(), body: "stand-in".into(), seed: "".into(), label: None, script: None, model: None, effort: None, sealed, writes: None };
    serde_json::to_string(&op).unwrap()
}

/// An agent record by `by`, on its spawn grant, and the new key's answer, both around the kernel.
fn forge_child(w: &World, by: &Identity, grant: &str, sealed: Option<bool>) -> Identity {
    let child = Identity::generate();
    let record = forge(&w.node.k, by, KERNEL_SPACE, Some(grant), &agent_op(&child.id(), sealed), &[], None, None);
    forge(&w.node.k, &child, KERNEL_SPACE, Some(&record.id), &serde_json::to_string(&Op::Key { agent: record.id.clone() }).unwrap(), &[], None, None);
    child
}

fn is_agent(w: &World, key: &Identity) -> Option<bool> {
    w.node.k.agents().unwrap().into_iter().find(|a| a.key == key.id()).map(|a| a.sealed)
}

#[test]
fn a_sealed_agents_open_child_is_refused_by_the_index_also_on_a_rebuild() {
    let mut w = world("s3-index");
    let parent = w.ada().spawn_narrowed(Some("par"), None, "", "stand-in", None, None, Narrow { sealed: true, writes: None }, &[], None).unwrap();
    assert!(parent.sealed);
    let grant = w.ada().give_with(&parent.key, &Give::new(What::Spawn, None, false)).unwrap().id;
    // through the kernel, it spawns sealed whatever it asks
    let made = w.as_agent("par").spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
    assert!(made.sealed);
    // around it: an open child is not an agent, a sealed one is, and `sealed: false` is no record
    let me = w.node.k.store.load_agent_key("par").unwrap();
    let open = forge_child(&w, &me, &grant, None);
    let shut = forge_child(&w, &me, &grant, Some(true));
    let said_false = forge_child(&w, &me, &grant, Some(false));
    w.tick();
    assert_eq!(is_agent(&w, &open), None);
    assert_eq!(is_agent(&w, &shut), Some(true));
    assert_eq!(is_agent(&w, &said_false), None);
    // the open child's own spawns would rest on nothing; and its grandchildren by a sealed
    // forged child are refused the same way
    let grant2 = w.ada().give_with(&shut.id(), &Give::new(What::Spawn, None, false)).unwrap().id;
    let grandchild = forge_child(&w, &shut, &grant2, None);
    w.tick();
    assert_eq!(is_agent(&w, &grandchild), None);
    // the index again from the log alone
    w.node.k.rebuild().unwrap();
    assert_eq!(is_agent(&w, &open), None);
    assert_eq!(is_agent(&w, &grandchild), None);
    assert_eq!(is_agent(&w, &shut), Some(true));
    assert!(w.node.k.agents().unwrap().into_iter().any(|a| a.key == made.key && a.sealed));
}

#[test]
fn undoing_a_sealed_agent_does_not_open_its_key() {
    let w = world("s3-undo");
    let parent = w.ada().spawn_narrowed(Some("par"), None, "", "stand-in", None, None, Narrow { sealed: true, writes: None }, &[], None).unwrap();
    w.ada().undo(&parent.id).unwrap();
    assert!(w.node.k.is_sealed(&parent.key).unwrap(), "its record still says sealed, undone or not");
}

#[test]
fn a_swarm_that_uses_neither_field_writes_its_agent_records_as_before() {
    let w = world("s3-bytes");
    let made = w.spawn("ann", "");
    assert!(!made.sealed && made.writes.is_none());
    let ada = w.node.k.store.load_key("ada").unwrap().id();
    let line = lines(&w.node.k, &ada).into_iter().find(|l| l.contains(&format!("\"id\":\"{}\"", made.id))).unwrap();
    assert!(!line.contains("sealed") && !line.contains("writes"), "{line}");
    // the body of an agent record, as the build before this one wrote it, reads and writes back
    // byte for byte
    let before = r#"{"op":"agent","key":"0000000000000000000000000000000000000000000000000000000000000000","body":"stand-in","seed":"a seed","label":"ann","model":"opus","effort":"high"}"#;
    let op: Op = serde_json::from_str(before).unwrap();
    assert_eq!(serde_json::to_string(&op).unwrap(), before);
}

fn grant_op(to: &Identity) -> String {
    serde_json::to_string(&Op::Grant { to: to.id(), what: What::Spawn, space: None, pass: true, bodies: None, scripts: None, spaces: None }).unwrap()
}

/// A child record by `by` on `via`, and the child's answer.
fn forge_on(w: &World, by: &Identity, via: &str, sealed: Option<bool>) -> Identity {
    forge_child(w, by, via, sealed)
}

#[test]
fn a_spawn_grant_from_a_sealed_agent_makes_only_sealed_agents_however_many_hops_later() {
    let mut w = world("s3-grant-hops");
    let parent = w.ada().spawn_narrowed(Some("par"), None, "", "stand-in", None, None, Narrow { sealed: true, writes: None }, &[Give::new(What::Spawn, None, true)], None).unwrap();
    assert!(parent.sealed);
    // the sealed agent passes its spawn grant to a bare key, through the kernel
    let k1 = Identity::generate();
    let g1 = w.as_agent("par").give_with(&k1.id(), &Give::new(What::Spawn, None, true)).unwrap().id;
    // which spawns open around the kernel: not an agent; sealed: one
    let open = forge_on(&w, &k1, &g1, None);
    let shut = forge_on(&w, &k1, &g1, Some(true));
    // and passes it on again, by hand, to a second bare key: the same
    let k2 = Identity::generate();
    let g2 = forge(&w.node.k, &k1, KERNEL_SPACE, Some(&g1), &grant_op(&k2), &[], None, None).id;
    let open2 = forge_on(&w, &k2, &g2, None);
    let shut2 = forge_on(&w, &k2, &g2, Some(true));
    w.tick();
    let check = |w: &World| {
        assert_eq!(is_agent(w, &open), None);
        assert_eq!(is_agent(w, &shut), Some(true));
        assert_eq!(is_agent(w, &open2), None);
        assert_eq!(is_agent(w, &shut2), Some(true));
    };
    check(&w);
    w.node.k.rebuild().unwrap();
    check(&w);
}

#[test]
fn an_open_agent_spawning_on_a_grant_from_a_sealed_one_spawns_sealed() {
    let w = world("s3-grant-honest");
    w.ada().spawn_narrowed(Some("par"), None, "", "stand-in", None, None, Narrow { sealed: true, writes: None }, &[Give::new(What::Spawn, None, true)], None).unwrap();
    let open = w.spawn("ope", "");
    assert!(!open.sealed);
    w.as_agent("par").give_with(&open.key, &Give::new(What::Spawn, None, false)).unwrap();
    let child = w.as_agent("ope").spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
    assert!(child.sealed, "sealed by the grant it rests on, not refused");
    // the open agent itself stays open
    assert!(!w.node.k.agents().unwrap().into_iter().find(|a| a.key == open.key).unwrap().sealed);
    // given a grant of its own by a person, it spawns open again: the unsealed grant comes first
    w.ada().give_with(&open.key, &Give::new(What::Spawn, None, false)).unwrap();
    let child = w.as_agent("ope").spawn(Some("kid2"), "", "stand-in", &[], None).unwrap();
    assert!(!child.sealed);
}

#[test]
fn a_key_spawned_sealed_spawns_only_sealed_before_it_answers_and_nobody_else_can_seal_a_key() {
    let mut w = world("s3-before-key");
    let ada = w.node.k.store.load_key("ada").unwrap();
    let root = w.node.k.root();
    // a person's sealed record for a new key and a spawn grant to it, and the key spawns open
    // before it ever answers its record
    let ks = Identity::generate();
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &agent_op(&ks.id(), Some(true)), &[], None, None);
    let g = forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &grant_op(&ks), &[], None, None).id;
    let early = forge_on(&w, &ks, &g, None);
    // a third party's sealed record naming a key binds nothing that key has not answered
    let t = w.ada().spawn(Some("tee"), "", "stand-in", &[Give::new(What::Spawn, None, false)], None).unwrap();
    let tk = w.node.k.store.load_agent_key("tee").unwrap();
    let tg = w.ada().give_with(&t.key, &Give::new(What::Spawn, None, false)).unwrap().id;
    let named = Identity::generate();
    forge(&w.node.k, &tk, KERNEL_SPACE, Some(&tg), &agent_op(&named.id(), Some(true)), &[], None, None);
    let gn = forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &grant_op(&named), &[], None, None).id;
    let free = forge_on(&w, &named, &gn, None);
    // nor does it stop a person's open record for that key, which the key answers
    let record = forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &agent_op(&named.id(), None), &[], None, None);
    forge(&w.node.k, &named, KERNEL_SPACE, Some(&record.id), &serde_json::to_string(&Op::Key { agent: record.id.clone() }).unwrap(), &[], None, None);
    w.tick();
    let check = |w: &World| {
        assert_eq!(is_agent(w, &early), None, "spawned open before it answered");
        assert_eq!(is_agent(w, &free), Some(false));
        assert_eq!(is_agent(w, &named), Some(false), "a record by someone else does not seal it");
    };
    check(&w);
    w.node.k.rebuild().unwrap();
    check(&w);
}
