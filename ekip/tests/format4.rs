//! Format 4 (0.2.3). A swarm 0.2.2 wrote opens, holds what it held, and goes on in format 3.

mod common;

use common::*;
use kernel::agent::Give;
use kernel::body::Interpreter;
use kernel::meter::Ceiling;
use kernel::store::{self, Store};
use kernel::{Identity, Item, Kernel, Line, Rule, Setup, What, KERNEL_SPACE};
use std::collections::BTreeMap;

/// The lines a build of 0.2.2 (`main` at 2a024c8, format 3) wrote: a person, a script agent, a
/// lead, a helper, a budget and a ceiling. The person's key and the node's are patterns, made
/// for this file: no key of a real swarm is here.
const WRITTEN: &str = include_str!("fixtures/format3.txt");

fn by_022() -> Kernel {
    let dir = folder("format-3-fixture");
    let events: Vec<Line> = WRITTEN.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let root = events.iter().find(|l| l.event.via.is_none() && l.event.prev.is_none() && l.event.refs.is_empty()).unwrap().event.clone();
    let state = dir.join("state");
    let store = Store::new(store::dir_in(&dir), &root.id, Some(state.clone())).unwrap();
    store.create(&root.id).unwrap();
    std::fs::write(state.join("node.key"), "02".repeat(32)).unwrap();
    for (raw, line) in WRITTEN.lines().zip(&events) {
        store.append(&line.event.by, &[raw.to_string()]).unwrap();
    }
    store.save_key("ada", &Identity::from_hex(&"01".repeat(32)).unwrap()).unwrap();
    Kernel::open_with(&dir, Setup { state: Some(state), ..Setup::default() }).unwrap()
}

#[test]
fn a_swarm_written_by_0_2_2_opens_and_keeps_working() {
    let k = by_022();
    assert_eq!(k.format().unwrap(), 3);
    assert!(k.rejected().unwrap().is_empty(), "every line is still valid: {:?}", k.rejected());
    assert_eq!(k.dump().unwrap().iter().filter(|r| r.starts_with("events:")).count(), WRITTEN.lines().count());
    assert_eq!(k.budget().unwrap(), Some(1_000_000));
    assert_eq!(k.ceiling().unwrap(), Some(Ceiling { per_day: 20_000_000, day_starts: 0, reserve: 2_000_000 }));
    let agents = k.agents().unwrap();
    assert_eq!(agents.len(), 3);
    let item = agents.iter().find_map(|a| a.script.clone()).expect("the script agent");
    // the one difference 0.2.3 makes to it: a grant its tainted lead gave the helper waits now
    assert_eq!(k.waiting_grants(1_700_000_001_000).unwrap().len(), 1);

    // and it goes on
    let ada = k.session_as("ada").unwrap();
    let board = k.space_id("board").unwrap();
    let note = ada.emit(&board, "from 0.2.3", std::slice::from_ref(&item), &[], None, None).unwrap();
    assert!(matches!(ada.fetch(&note.id).unwrap(), Item::Event(_)));
    ada.set_budget(2_000_000).unwrap();
    ada.set_ceiling(&Ceiling { per_day: 5_000_000, day_starts: 0, reserve: 0 }).unwrap();
    kernel::body::set_interpreters(&k.store, &BTreeMap::from([("sh".to_string(), Interpreter { path: "/bin/sh".into(), read: vec![] })])).unwrap();
    ada.spawn_script(Some("second"), None, "", "sh", &item, &[Give::new(What::Read, Some(&board), false)], None).unwrap();
    let live = k.dump().unwrap();
    k.rebuild().unwrap();
    assert_eq!(k.dump().unwrap(), live);
    assert!(k.rejected().unwrap().is_empty());
    assert_eq!((k.format().unwrap(), k.budget().unwrap(), k.agents().unwrap().len()), (3, Some(2_000_000), 4));
}

/// A record written around the kernel: valid from a person who holds root in format 4, and from
/// nobody else or in an older swarm.
#[test]
fn only_a_root_person_lifts_the_ceiling_and_only_in_format_4() {
    let lift = r#"{"op":"no_ceiling"}"#;
    let c = Ceiling { per_day: 5, day_starts: 0, reserve: 0 };
    let k = Kernel::init(&folder("format-4"), "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    ada.set_ceiling(&c).unwrap();
    let agent = Identity::generate();
    k.store.save_key("bot", &agent).unwrap();
    let grant = ada.grant(&agent.id(), What::Root, None, false).unwrap().id;
    assert!(k.session_as("bot").unwrap().lift_ceiling().is_err());
    forge(&k, &agent, KERNEL_SPACE, Some(&grant), lift, std::slice::from_ref(&grant), None, None);
    k.rebuild().unwrap();
    assert_eq!((k.ceiling().unwrap(), k.rejected().unwrap().len()), (Some(c), 1));
    ada.lift_ceiling().unwrap();
    assert_eq!(k.ceiling().unwrap(), None);

    let old = by_022();
    let ada = old.session_as("ada").unwrap();
    assert!(ada.lift_ceiling().is_err());
    let root = old.root();
    forge(&old, &Identity::from_hex(&"01".repeat(32)).unwrap(), KERNEL_SPACE, Some(&root), lift, std::slice::from_ref(&root), None, None);
    old.rebuild().unwrap();
    assert!(old.rejected().unwrap()[0].2.contains("format 4"), "{:?}", old.rejected());
    assert_eq!(old.ceiling().unwrap().unwrap().per_day, 20_000_000);
}

/// The refs of the agent record with this id.
fn refs_of(k: &Kernel, id: &str) -> Vec<String> {
    let Item::Event(found) = k.session_as("ada").unwrap().fetch(id).unwrap() else { panic!("an event") };
    found.event.refs
}

#[test]
fn a_forged_script_item_is_refused_on_replay() {
    let k = Kernel::init(&folder("format-4-script"), "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let secret = ada.create_space("secret", Rule::Open, None).unwrap();
    kernel::body::set_interpreters(&k.store, &BTreeMap::from([("sh".to_string(), Interpreter { path: "/bin/sh".into(), read: vec![] })])).unwrap();
    let maker = Identity::generate();
    k.store.save_key("maker", &maker).unwrap();
    let read = ada.grant(&maker.id(), What::Read, Some(&board), false).unwrap().id;
    let mut scripts = Give::new(What::Spawn, None, false);
    scripts.scripts = true;
    let spawn = ada.give_with(&maker.id(), &scripts).unwrap().id;
    let small = ada.emit(&board, "echo small", &[], &[], None, None).unwrap().id;
    let large = ada.emit(&board, "echo large # ".repeat(1000).as_str(), &[], &[], None, None).unwrap();
    let blob = large.body.blob().unwrap().to_string();
    let hidden = ada.emit(&secret, "echo hidden", &[], &[], None, None).unwrap().id;

    // the call names what the record rests on, and the rebuilt index takes it: an event, a blob,
    // and for a person who holds root
    let by_maker = k.session_as("maker").unwrap();
    let one = by_maker.spawn_script(Some("one"), None, "", "sh", &small, &[], None).unwrap();
    assert_eq!(refs_of(&k, &one.id), [small.clone(), read.clone()]);
    let two = by_maker.spawn_script(Some("two"), None, "", "sh", &blob, &[], None).unwrap();
    assert_eq!(refs_of(&k, &two.id), [blob.clone(), large.id.clone(), read.clone()]);
    ada.spawn_script(Some("three"), None, "", "sh", &hidden, &[], None).unwrap();
    assert!(by_maker.spawn_script(Some("four"), None, "", "sh", &hidden, &[], None).is_err());
    let live = k.dump().unwrap();
    k.rebuild().unwrap();
    assert_eq!(k.dump().unwrap(), live);
    assert!(k.rejected().unwrap().is_empty(), "{:?}", k.rejected());

    // written around the kernel: naming nothing, naming the item alone, with a grant on another
    // space, and with an event that does not carry it
    let forged = |item: &str, refs: &[&String]| {
        let op = serde_json::json!({ "op": "agent", "key": Identity::generate().id(), "body": "sh", "seed": "", "script": item }).to_string();
        let refs: Vec<String> = refs.iter().map(|r| r.to_string()).collect();
        forge(&k, &maker, KERNEL_SPACE, Some(&spawn), &op, &refs, None, None);
    };
    forged(&small, &[]);
    forged(&hidden, &[&hidden]);
    forged(&hidden, &[&hidden, &read]);
    forged(&hidden, &[&hidden, &small, &read]);
    k.rebuild().unwrap();
    let rejected = k.rejected().unwrap();
    assert_eq!(rejected.len(), 4, "{rejected:?}");
    assert!(rejected.iter().all(|(by, _, why)| *by == maker.id() && why.contains("names in refs the item")), "{rejected:?}");
    // the same with everything named is the record the call writes
    forged(&small, &[&small, &read]);
    k.rebuild().unwrap();
    assert_eq!(k.rejected().unwrap().len(), 4);
}
