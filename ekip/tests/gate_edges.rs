//! Tests that bite on the gate code (mutation survivors of a cargo-mutants pass): the checks
//! file, the declared project, the bytes of an item, and how a judgement is read back.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::gate::Check;
use kernel::Rule;
use std::collections::BTreeMap;
use world::*;

fn check(project: Option<std::path::PathBuf>) -> Check {
    Check { argv: vec!["/usr/bin/true".into()], read: vec![], ms: None, output: false, project, scored: false }
}

#[test]
fn a_missing_checks_file_is_no_checks_and_an_unreadable_one_is_an_error() {
    let w = world("gb-checks-file");
    let store = &w.node.k.store;
    let file = store.state.join("checks.json");
    let _ = std::fs::remove_file(&file);
    assert!(kernel::gate::checks(store).unwrap().is_empty(), "no file: no checks");
    // a path that cannot be read as text is an error, not "no checks"
    std::fs::create_dir(&file).unwrap();
    assert!(kernel::gate::checks(store).is_err(), "an unreadable checks file must not read as empty");
    std::fs::remove_dir(&file).unwrap();
    // a file that is not json is an error too
    std::fs::write(&file, "not json").unwrap();
    assert!(kernel::gate::checks(store).is_err());
    std::fs::remove_file(&file).unwrap();
    // a declared check reads back
    kernel::gate::set_checks(store, &BTreeMap::from([("ok".to_string(), check(None))])).unwrap();
    assert!(kernel::gate::checks(store).unwrap().contains_key("ok"));
}

#[test]
fn a_check_project_that_holds_or_sits_in_the_state_folder_is_refused() {
    let w = world("gb-project-state");
    let state = std::fs::canonicalize(&w.node.k.store.state).unwrap();
    let state_parent = state.parent().unwrap().to_path_buf();
    let swarm = std::fs::canonicalize(&w.node.k.store.dir).unwrap();
    // inside the state folder's parent, outside the swarm folder
    let inside = state_parent.join("gb-inside");
    std::fs::create_dir_all(&inside).unwrap();
    if !inside.starts_with(&swarm) {
        let err = kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("p".to_string(), check(Some(inside)))]));
        assert!(err.as_ref().is_err_and(|e| e.to_string().contains("state folder")), "{err:?}");
    }
    // the state folder itself
    let err = kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("p".to_string(), check(Some(state)))]));
    assert!(err.is_err(), "{err:?}");
}

#[test]
fn item_bytes_gives_an_events_body_or_a_blob_and_refuses_what_is_unknown() {
    let w = world("gb-item-bytes");
    let k = &w.node.k;
    let id = w.ada().emit(&w.board, "the body of an event", &[], &[], None, None).unwrap().id;
    assert_eq!(k.item_bytes(&id).unwrap(), b"the body of an event".to_vec());
    let blob = k.store.put(b"some stored bytes").unwrap();
    assert_eq!(k.item_bytes(&blob).unwrap(), b"some stored bytes".to_vec());
    assert!(k.item_bytes(&"0".repeat(64)).is_err());
}

#[test]
fn judgements_read_back_as_written() {
    let w = world("gb-judge");
    let k = &w.node.k;
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    kernel::gate::set_checks(&k.store, &BTreeMap::from([("c".to_string(), check(None))])).unwrap();
    w.ada().gate(&results, "c").unwrap();
    let a = w.ada().emit(&results, "one", &[], &[], None, None).unwrap().id;
    let b = w.ada().emit(&results, "two", &[], &[], None, None).unwrap().id;
    let c = w.ada().emit(&results, "three", &[], &[], None, None).unwrap().id;
    let claims = k.claims().unwrap();
    let claim = |id: &str| claims.iter().find(|c| c.id == id).cloned().unwrap();
    // before any judgement: neither a refusal nor an admission
    assert!(k.refusal_of(&a).unwrap().is_none());
    assert!(k.admission_of(&a).unwrap().is_none());
    // refused with output: the output is kept; the record's id is the refusal
    k.judge_with(&claim(&a), Err("nope".into()), Some("what the check printed".into())).unwrap();
    let refusal = k.refusal_of(&a).unwrap().expect("refused");
    assert!(!refusal.is_empty() && refusal.len() == 64, "{refusal}");
    assert!(k.admission_of(&a).unwrap().is_none(), "a refused claim has no admission");
    assert_eq!(k.judgement(&a).unwrap().map(|j| j.0), Some(false));
    let Some(kernel::Item::Event(rec)) = Some(w.ada().fetch(&refusal).unwrap()) else { panic!("refusal is an event") };
    assert!(rec.event.refs.len() >= 3, "refusal record names claim, gate and the kept output: {:?}", rec.event.refs);
    // admitted with output given to judge_with: the output is dropped (only a refusal keeps it)
    k.judge_with(&claim(&b), Ok(()), Some("ignored".into())).unwrap();
    let adm = k.admission_of(&b).unwrap().expect("admitted");
    assert!(adm.output.is_none(), "an admission keeps no output via judge_with: {adm:?}");
    assert!(adm.score.is_none());
    assert!(k.refusal_of(&b).unwrap().is_none(), "an admitted claim has no refusal");
    // judge_scored: output kept when non-empty; empty output kept as nothing; score recorded
    k.judge_scored(&claim(&c), Ok(()), Some("printed".into()), Some("0.75".into())).unwrap();
    let adm = k.admission_of(&c).unwrap().expect("admitted");
    assert!(adm.output.is_some());
    assert_eq!(adm.score.as_deref(), Some("0.75"));
    assert_eq!(k.judgement(&c).unwrap().map(|j| j.0), Some(true));
}

#[test]
fn an_empty_output_on_admission_is_kept_as_nothing() {
    let w = world("gb-empty-output");
    let k = &w.node.k;
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    kernel::gate::set_checks(&k.store, &BTreeMap::from([("c".to_string(), check(None))])).unwrap();
    w.ada().gate(&results, "c").unwrap();
    let a = w.ada().emit(&results, "one", &[], &[], None, None).unwrap().id;
    let claim = k.claims().unwrap().into_iter().find(|c| c.id == a).unwrap();
    k.judge_scored(&claim, Ok(()), Some(String::new()), None).unwrap();
    assert!(k.admission_of(&a).unwrap().unwrap().output.is_none());
}
