//! Step 6d: an agent stops what it made. It may undo the spawn of an agent it spawned itself,
//! and nothing else: that is how a module is replaced, by spawning the new one and undoing the
//! old one.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::{Identity, What, KERNEL_SPACE};
use world::*;

#[test]
fn an_agent_undoes_the_spawn_of_its_own_child_and_nothing_else() {
    let mut w = world("6d-undo");
    let board = w.board.clone();
    let gives = vec![Give::new(What::Read, Some(&board), false), Give::new(What::Write, Some(&board), false), Give::new(What::Spawn, None, false)];
    w.ada().spawn(Some("a"), "", "stand-in", &gives, None).unwrap();
    w.ada().spawn(Some("b"), "", "stand-in", &gives, None).unwrap();
    let mine = w.as_agent("a").spawn(Some("a-child"), "", "stand-in", &[], None).unwrap();
    let theirs = w.as_agent("b").spawn(Some("b-child"), "", "stand-in", &[], None).unwrap();
    let note = w.as_agent("b").emit(&board, "b's note", &[], &[], None, None).unwrap().id;
    // a sibling's child, another's event, and itself: refused
    assert!(w.as_agent("a").undo(&theirs.id).is_err(), "a sibling's child");
    assert!(w.as_agent("a").undo(&note).is_err(), "an event");
    // its own child: undone, and gone from the agents
    w.as_agent("a").undo(&mine.id).unwrap();
    assert!(w.node.k.agents().unwrap().iter().all(|x| x.id != mine.id));
    assert!(w.node.k.agents().unwrap().iter().any(|x| x.id == theirs.id));
    // a child's child is not its own
    let grand = w.ada().spawn(Some("c"), "", "stand-in", &gives, None).unwrap();
    let _ = grand;
    let g = w.as_agent("c").spawn(Some("c-child"), "", "stand-in", &[], None).unwrap();
    assert!(w.as_agent("a").undo(&g.id).is_err());
    // an undo written around the kernel, of a sibling's child, is not valid
    let a_key = w.node.k.store.load_agent_key("a").unwrap();
    let op = serde_json::to_string(&kernel::Op::Undo { of: theirs.id.clone() }).unwrap();
    forge(&w.node.k, &a_key, KERNEL_SPACE, None, &op, std::slice::from_ref(&theirs.id), None, None);
    w.tick();
    assert!(w.node.k.agents().unwrap().iter().any(|x| x.id == theirs.id));
    assert!(w.node.k.rejected().unwrap().iter().any(|(by, ..)| *by == a_key.id()));
    // an agent whose own spawn is undone undoes nothing more
    let other = w.as_agent("b").spawn(Some("b-second"), "", "stand-in", &[], None).unwrap();
    let b = w.node.k.agents().unwrap().into_iter().find(|x| x.key == w.node.k.store.load_agent_key("b").unwrap().id()).unwrap();
    w.ada().undo(&b.id).unwrap();
    let b_key = w.node.k.store.load_agent_key("b").unwrap();
    let op = serde_json::to_string(&kernel::Op::Undo { of: other.id.clone() }).unwrap();
    forge(&w.node.k, &b_key, KERNEL_SPACE, None, &op, std::slice::from_ref(&other.id), None, None);
    w.tick();
    assert!(w.node.k.agents().unwrap().iter().any(|x| x.id == other.id), "an undone agent's undo counts for nothing");
    let _ = Identity::generate();
}

#[test]
fn over_mcp_an_agent_replaces_what_it_spawned() {
    let mut w = world("6d-undo-mcp");
    let gives = vec![Give::new(What::Spawn, None, false)];
    let a = w.ada().spawn(Some("a"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&a);
    let old = w.ok(&shot, "spawn", serde_json::json!({ "seed": "v1", "body": "stand-in" }))["journal"].as_str().unwrap().to_string();
    let v2 = w.ok(&shot, "spawn", serde_json::json!({ "seed": "v2", "body": "stand-in" }));
    let v2_key = v2["agent"].as_str().unwrap().to_string();
    let v2_id = v2["journal"].as_str().unwrap().to_string();
    w.ok(&shot, "undo", serde_json::json!({ "agent": old }));
    assert!(w.node.k.agents().unwrap().iter().all(|x| x.id != old));
    // passing the agent's public key (`spawn.agent`) resolves to its spawn record cleanly
    w.ok(&shot, "undo", serde_json::json!({ "agent": v2_key }));
    assert!(w.node.k.agents().unwrap().iter().all(|x| x.id != v2_id));
    // and not one it did not spawn (by either record id or public key)
    let reply = w.call(&shot, "undo", serde_json::json!({ "agent": a.id }));
    assert!(!reply.ok && reply.value.to_string().contains("spawned itself"), "{}", reply.value);
    let reply_key = w.call(&shot, "undo", serde_json::json!({ "agent": a.key }));
    assert!(!reply_key.ok && reply_key.value.to_string().contains("spawned itself"), "{}", reply_key.value);
}
