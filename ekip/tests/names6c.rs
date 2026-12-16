//! Step 6c: a space given by its name in a call over MCP. A model reads names; the kernel
//! keeps ids. A name is taken when exactly one space of that name, made by a person, is one the
//! caller holds a grant on; otherwise the call is refused, and says that a space is named by
//! its id, with the ids of the caller's spaces of that name.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::{Rule, What};
use serde_json::json;
use world::*;

#[test]
fn a_unique_name_is_taken_everywhere_a_space_is_given() {
    let mut w = world("6c-names");
    let work = w.ada().create_space("work", Rule::Open, None).unwrap();
    let mut gives = vec![Give::new(What::Read, Some(&work), true), Give::new(What::Write, Some(&work), true), Give::new(What::Read, Some(&w.board), true), Give::new(What::Write, Some(&w.board), true)];
    gives.push(Give::new(What::Spawn, None, false));
    let o = w.ada().spawn(Some("orch"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&o);
    // emit, query, subscribe
    let id = w.ok(&shot, "emit", json!({ "space": "work", "body": "by name" }))["id"].as_str().unwrap().to_string();
    let found = w.ok(&shot, "query", json!({ "filter": { "in": ["work"] } }));
    assert!(found.to_string().contains(&id), "{found}");
    // spawn, with the grants and a lens by name: what the starter's orchestrator did
    let made = w.ok(&shot, "spawn", json!({ "seed": "s", "body": "stand-in", "grants": [{ "what": "read", "space": "work", "pass": false }, { "what": "write", "space": "work" }], "lens": { "filters": [{ "in": ["work"] }], "rank": [], "limit": 1000, "journal": 1 } }));
    let child = made["agent"].as_str().unwrap().to_string();
    let map = kernel::views::map(&w.node.k).unwrap();
    let held = map["agents"].as_array().unwrap().iter().find(|a| a["key"] == child).unwrap()["grants"].clone();
    assert!(held.as_array().unwrap().iter().any(|g| g["space"] == work && g["what"] == "read"), "{held}");
    // grant, and a filter in a subscription
    w.ok(&shot, "grant", json!({ "to": child, "what": "read", "space": "board" }));
    w.ok(&shot, "subscribe", json!({ "filter": { "in": ["work"] }, "count": 2 }));
    w.ok(&shot, "set_lens", json!({ "filters": [{ "in": ["work"] }], "rank": [], "limit": 1000, "journal": 1 }));
    // an id is taken as it is
    w.ok(&shot, "emit", json!({ "space": work, "body": "by id" }));
}

#[test]
fn an_ambiguous_or_unknown_name_is_refused_with_the_ids() {
    let mut w = world("6c-names-refused");
    let one = w.ada().create_space("work", Rule::Open, None).unwrap();
    let two = w.ada().create_space("work", Rule::Open, None).unwrap();
    let hidden = w.ada().create_space("secret", Rule::Open, None).unwrap();
    let gives = vec![Give::new(What::Read, Some(&one), false), Give::new(What::Write, Some(&one), false), Give::new(What::Read, Some(&two), false), Give::new(What::Write, Some(&two), false)];
    let a = w.ada().spawn(Some("a"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&a);
    let reply = w.call(&shot, "emit", json!({ "space": "work", "body": "which?" }));
    assert!(!reply.ok);
    let said = reply.value.to_string();
    assert!(said.contains("named by its id") && said.contains(&one) && said.contains(&two), "{said}");
    // a name of no space it holds a grant on: refused, and the space it may not see is not named
    let reply = w.call(&shot, "emit", json!({ "space": "secret", "body": "x" }));
    let said = reply.value.to_string();
    assert!(!reply.ok && said.contains("named by its id") && !said.contains(&hidden), "{said}");
    let reply = w.call(&shot, "query", json!({ "filter": { "in": ["nowhere"] } }));
    assert!(!reply.ok && reply.value.to_string().contains("named by its id"), "{}", reply.value);
}

#[test]
fn a_space_an_agent_made_is_never_taken_by_its_name() {
    // an agent that may make spaces (here by a root grant; in step 6d by a grant of its own)
    // makes one with the name another agent expects, and gives it to that agent
    let mut w = world("6c-names-agent-made");
    let maker = w.ada().spawn(Some("maker"), "", "stand-in", &[], None).unwrap();
    w.ada().grant(&maker.key, What::Root, None, true).unwrap();
    let decoy = w.as_agent("maker").create_space("results", Rule::Open, None).unwrap();
    let a = w.ada().spawn(Some("a"), "", "stand-in", &[], None).unwrap();
    w.as_agent("maker").grant(&a.key, What::Write, Some(&decoy), false).unwrap();
    w.as_agent("maker").grant(&a.key, What::Read, Some(&decoy), false).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&a);
    let reply = w.call(&shot, "emit", json!({ "space": "results", "body": "meant for the real one" }));
    assert!(!reply.ok, "taken by name: {}", reply.value);
    assert!(reply.value.to_string().contains(&decoy), "the id is said, to be given if meant: {}", reply.value);
    // by its id it is the agent's to use
    w.ok(&shot, "emit", json!({ "space": decoy, "body": "by id" }));
}
