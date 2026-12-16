//! Step 5: the outside review of part 2. One test file, a test per finding, each written
//! before its fix and seen failing.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::adapter::{Follower, Outside};
use kernel::holds::{Kind, Tier};
use kernel::{Identity, Rule, What, KERNEL_SPACE};
use serde_json::json;
use std::sync::{Arc, Mutex};
use world::*;

/// An adapter that records what it was asked, by kind, and the outside id it is given back.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl Outside for Recorder {
    fn apply(&mut self, act: &str, kind: &str, _body: &[u8], _refs: &[kernel::adapter::Sent]) -> Result<String, String> {
        self.0.lock().unwrap().push(format!("apply {kind} {act}"));
        Ok(format!("out-{}", &act[..8]))
    }
    fn revert(&mut self, act: &str, kind: &str, outside: Option<&str>) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("revert {kind} {act} {}", outside.unwrap_or("-")));
        Ok(())
    }
}

#[test]
fn s5p2_f1_an_action_is_one_do_tag_of_a_declared_kind_and_go_carries_it() {
    let mut w = world("r5p2-f1");
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let kinds = vec![Kind { name: "note".into(), tier: Tier::Free, inverse: true }, Kind { name: "wipe".into(), tier: Tier::Free, inverse: false }];
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let gives = vec![kernel::agent::Give::new(What::Write, Some(&space), false)];
    let doer = ada.spawn(Some("doer"), "act", "stand-in", &gives, None).unwrap();
    drop(ada);
    w.advance(SETTLE);
    let shot = w.last(&doer);
    // two do: tags, or one that names no kind, are refused at the call, saying which kinds exist
    let two = w.call(&shot, "emit", json!({ "space": space, "body": "x", "tags": ["do:note", "do:wipe"] }));
    assert!(!two.ok && two.value["error"].as_str().unwrap().contains("note, wipe"), "{}", two.value);
    let unknown = w.call(&shot, "emit", json!({ "space": space, "body": "x", "tags": ["do:launch"] }));
    assert!(!unknown.ok && unknown.value["error"].as_str().unwrap().contains("note, wipe"), "{}", unknown.value);
    // the same event written around the kernel is no action, and never released
    let key = w.node.k.store.load_agent_key("doer").unwrap();
    let grant = all(&w.ada(), &kernel::Filter { spaces: vec![KERNEL_SPACE.into()], refs: Some(space.clone()), ..kernel::Filter::default() })
        .into_iter()
        .find(|f| matches!(&f.event.body, kernel::Body::Text(t) if t.contains("\"op\":\"grant\"") && t.contains(&key.id()) && t.contains("write")))
        .unwrap()
        .event
        .id;
    let forged = forge_tagged(&w.node.k, &key, &space, &grant, "wipe it all", &["do:note", "do:wipe"]);
    w.tick();
    assert!(w.node.k.cards(w.now()).unwrap().iter().all(|c| c.act != forged));
    let not = w.node.k.not_actions().unwrap();
    assert!(not.iter().any(|(id, why)| *id == forged && why.contains("more than one")), "{not:?}");
    // a proper action: go carries the kind, and the adapter is given it and the outside id back
    let act = w.ok(&shot, "emit", json!({ "space": space, "body": "hello", "tags": ["do:note"] }))["id"].as_str().unwrap().to_string();
    w.tick();
    let rec = Recorder::default();
    let mut follower = Follower::new(&outbox, &w.node.k.node());
    follower.step(&w.node.k.session(adapter.clone()), &mut rec.clone()).unwrap();
    w.ada().undo(&act).unwrap();
    w.tick();
    // a fresh follower, as after a restart, still finds the outside id from the log
    let mut again = Follower::new(&outbox, &w.node.k.node());
    again.step(&w.node.k.session(adapter.clone()), &mut rec.clone()).unwrap();
    let seen = rec.0.lock().unwrap().clone();
    assert_eq!(seen, [format!("apply note {act}"), format!("revert note {act} out-{}", &act[..8])]);
    let gos: Vec<String> = all(&w.ada(), &kernel::Filter { spaces: vec![KERNEL_SPACE.into()], refs: Some(act.clone()), ..kernel::Filter::default() })
        .into_iter()
        .filter_map(|f| if let kernel::Body::Text(t) = f.event.body { t.contains("\"op\":\"go\"").then_some(t) } else { None })
        .collect();
    assert!(gos.len() == 2 && gos.iter().all(|g| g.contains("\"kind\":\"note\"")), "{gos:?}");
    // the forged two-kind event, undone, counts for no kind; the held one for note alone
    w.ada().undo(&forged).unwrap();
    let kinds = w.node.k.kinds(w.now()).unwrap();
    let note = kinds.iter().find(|k| k.kind == "note").unwrap();
    assert!(matches!(&note.why, kernel::holds::Reason::Declared), "note is declared free: an undo cannot move it past that");
    assert_eq!(note.taken_back, 1);
}

fn forge_tagged(k: &kernel::Kernel, who: &Identity, space: &str, via: &str, body: &str, tags: &[&str]) -> String {
    let prev = k.head(&who.id()).unwrap().map(|h| h.1);
    let at = kernel::At(k.now() + 5, 0);
    let draft = kernel::event::Draft { at, via: Some(via.into()), space: space.into(), prev, refs: vec![], tags: tags.iter().map(|t| t.to_string()).collect(), weight: None, verdict: None, body: kernel::Body::Text(body.into()) };
    let e = kernel::Event::sign(who, draft);
    k.store.append(&who.id(), &[serde_json::to_string(&kernel::Line { event: e.clone(), stamp: None }).unwrap()]).unwrap();
    e.id
}
