//! Step 5: format 3. A new swarm is written in format 3, and has holds and gates. A swarm of
//! format 2 opens and runs as before, and the records of format 3 are not valid in it.

mod common;

use common::*;
use kernel::event::Draft;
use kernel::holds::{Kind, Tier};
use kernel::store::{self, Store};
use kernel::{At, Body, Event, Identity, Item, Kernel, Line, Rule, KERNEL_SPACE};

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
