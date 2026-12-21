//! Step 5: format 3. A new swarm is written in format 3, and has holds and gates. A swarm of
//! format 2 opens and runs as before, and the records of format 3 are not valid in it.

mod common;

use common::*;
use kernel::agent::Give;
use kernel::event::Draft;
use kernel::holds::{Kind, Tier};
use kernel::store::{self, Store};
use kernel::{At, Body, Event, Identity, Item, Kernel, Line, Op, Rule, What, KERNEL_SPACE};

fn swarm_of_format(format: u64) -> (Kernel, Identity) {
    let dir = folder("format");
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
fn a_swarm_of_format_2_runs_as_before_and_has_no_holds() {
    let (k, _) = swarm_of_format(2);
    let ada = k.session_as("ada").unwrap();
    let space = ada.create_space("board", Rule::Open, None).unwrap();
    let note = ada.emit(&space, "a note", &[], &[], None, None).unwrap();
    assert!(matches!(ada.fetch(&note.id).unwrap(), Item::Event(_)));
    let refused = ada.declare_outbox(&space, &Identity::generate().id(), &[Kind { name: "post".into(), tier: Tier::Delay, inverse: true }]);
    assert!(refused.is_err_and(|e| e.to_string().contains("format 3")), "an outbox in a swarm of format 2");
    assert!(ada.gate(&space, "any").is_err());
    assert!(k.outboxes().unwrap().is_empty() && k.gates().unwrap().is_empty());
}

#[test]
fn a_swarm_of_format_3_has_them() {
    let (k, _) = swarm_of_format(3);
    let ada = k.session_as("ada").unwrap();
    let space = ada.create_space("board", Rule::Open, None).unwrap();
    ada.declare_outbox(&space, &Identity::generate().id(), &[Kind { name: "post".into(), tier: Tier::Delay, inverse: true }]).unwrap();
    assert_eq!(k.outboxes().unwrap().len(), 1);
    // and a new swarm is written in format 3
    let made = Kernel::init(&folder("format-new"), "ada").unwrap();
    let Item::Event(root) = made.session_as("ada").unwrap().fetch(&made.root()).unwrap() else { panic!() };
    assert_eq!(root.event.body, Body::Text("{\"op\":\"root\",\"format\":3}".to_string()));
}

#[test]
fn a_swarm_of_format_2_refuses_step6d_agent_undo_and_own_space_grant() {
    let (k, founder) = swarm_of_format(2);
    let ada = k.session(founder.clone());
    let space = ada.create_space("board", Rule::Open, None).unwrap();
    let _parent = ada.spawn(Some("parent"), "spawner", "stand-in", &[Give::new(What::Spawn, None, false)], None).unwrap();
    let parent_key = k.store.load_agent_key("parent").unwrap();
    let parent_sess = k.session(parent_key.clone());
    let child = parent_sess.spawn(Some("child"), "worker", "stand-in", &[], None).unwrap();

    // Step 6d agent self-child undo is format 3: refused on write in format 2.
    let refused = parent_sess.undo(&child.id);
    assert!(refused.is_err_and(|e| e.to_string().contains("format 3")), "agent undo in format 2");
    assert!(k.agents().unwrap().iter().any(|a| a.id == child.id));

    // Written around the kernel, replay rejects both Step 6d records in format 2.
    let forged_undo = serde_json::to_string(&Op::Undo { of: child.id.clone() }).unwrap();
    forge(&k, &parent_key, KERNEL_SPACE, None, &forged_undo, std::slice::from_ref(&child.id), None, None);
    let forged_grant = serde_json::to_string(&Op::Grant { to: founder.id(), what: What::Read, space: Some(space.clone()), pass: true, bodies: None, scripts: None, spaces: None }).unwrap();
    forge(&k, &founder, KERNEL_SPACE, Some(&space), &forged_grant, std::slice::from_ref(&space), None, None);
    k.rebuild().unwrap();
    let rejected = k.rejected().unwrap();
    assert!(rejected.iter().any(|(by, _, reason)| *by == parent_key.id() && reason.contains("format 3")), "{rejected:?}");
    assert!(rejected.iter().any(|(by, _, reason)| *by == founder.id() && reason.contains("format 3")), "{rejected:?}");
    assert!(k.agents().unwrap().iter().any(|a| a.id == child.id));
    assert!(k.undone().unwrap().is_empty());

    // Positive controls: a person still undoes in format 2, and an agent undoes its child in format 3.
    ada.undo(&child.id).unwrap();
    assert!(k.agents().unwrap().iter().all(|a| a.id != child.id));

    let (k3, founder3) = swarm_of_format(3);
    let ada3 = k3.session(founder3);
    let _p3 = ada3.spawn(Some("parent"), "spawner", "stand-in", &[Give::new(What::Spawn, None, false)], None).unwrap();
    let p3_sess = k3.session(k3.store.load_agent_key("parent").unwrap());
    let c3 = p3_sess.spawn(Some("child"), "worker", "stand-in", &[], None).unwrap();
    p3_sess.undo(&c3.id).unwrap();
    assert!(k3.agents().unwrap().iter().all(|a| a.id != c3.id));
}
