//! Step 6c: a gate's check that reads the project the swarm lives in, as a body does; and the
//! verdict of a check told to the claim's writer, either way.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::gate::Check;
use kernel::{Rule, What};
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

fn settle(w: &mut World, claims: &[&str]) {
    for _ in 0..400 {
        w.tick();
        if claims.iter().all(|c| w.node.k.judgement(c).unwrap().is_some()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("not judged: {:?}", w.node.notes);
}

#[test]
fn a_check_reads_the_project_the_swarm_lives_in_and_not_the_swarm() {
    // the swarm in the project's folder, as `up` makes it; habitats beside, as a node keeps them
    let base = common::folder("6c-check-project");
    let project = base.join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let time = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let k = kernel::Kernel::init_with(&project, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    let stage = Stage::default();
    let node = node_on(&base, &time, &stage, k);
    let mut w = World { dir: project.clone(), node, time, stage, board };
    std::fs::write(w.dir.join("README.md"), "the project").unwrap();
    let dir = w.dir.canonicalize().unwrap();
    // a root that holds the swarm's folder is refused when the check is declared
    let wide = Check { argv: vec!["/usr/bin/true".into()], read: vec![dir.clone()], ms: None, output: false, project: None, scored: false };
    let refused = kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("t".to_string(), wide)]));
    assert!(refused.as_ref().is_err_and(|e| e.to_string().contains("--project")), "{refused:?}");
    // as the project, it is read, and the swarm's folder in it is not
    let script = format!("/bin/cat {d}/README.md >/dev/null && ! /bin/cat {d}/.ekip/root 2>/dev/null && ! /usr/bin/touch {d}/written 2>/dev/null", d = dir.display());
    let check = Check { argv: vec!["/bin/sh".into(), "-c".into(), script], read: vec![], ms: None, output: true, project: Some(dir.clone()), scored: false };
    kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("reads-project".to_string(), check)])).unwrap();
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    w.ada().gate(&results, "reads-project").unwrap();
    let claim = w.ada().emit(&results, "a patch", &[], &[], None, None).unwrap().id;
    let _ = What::Read;
    settle(&mut w, &[&claim]);
    assert_eq!(w.node.k.judgement(&claim).unwrap(), Some((true, None)), "{:?}", w.node.notes);
    assert!(!dir.join("written").exists());
}

#[test]
fn a_reviewer_is_woken_by_admitted_claims_only() {
    // no new filter: `origin: admitted` selects what a gate admitted
    let mut w = world("6c-reviewer");
    let check = Check { argv: vec!["/usr/bin/grep".into(), "-q".into(), "PASS".into(), "claim".into()], read: vec![], ms: None, output: false, project: None, scored: false };
    kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("has-pass".to_string(), check)])).unwrap();
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    w.ada().gate(&results, "has-pass").unwrap();
    let gives = vec![kernel::agent::Give::new(What::Read, Some(&results), false), kernel::agent::Give::new(What::Write, Some(&results), false)];
    let reviewer = w.ada().spawn(Some("reviewer"), "", "stand-in", &gives, None).unwrap();
    let builder = w.ada().spawn(Some("builder"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let s = w.last(&reviewer);
    w.ok(&s, "subscribe", json!({ "filter": { "in": [results], "origin": "admitted" } }));
    w.end(&s);
    let s = w.last(&builder);
    let failed = w.ok(&s, "emit", json!({ "space": results, "body": "broken" }))["id"].as_str().unwrap().to_string();
    w.end(&s);
    settle(&mut w, &[&failed]);
    w.advance(SETTLE);
    assert_eq!(w.shots(&reviewer).len(), 1, "a refused claim does not wake the reviewer");
    let passed = w.as_agent("builder").emit(&results, "PASS", &[], &[], None, None).unwrap().id;
    settle(&mut w, &[&passed]);
    w.advance(SETTLE);
    assert_eq!(w.shots(&reviewer).len(), 2, "an admitted one does");
    assert!(w.last(&reviewer).digest.items.iter().any(|i| i.id == passed));
}

#[test]
fn a_check_project_inside_the_swarm_folder_is_refused_at_declaration() {
    let w = world("6c-project-swarm");
    let swarm_dir = w.node.k.store.dir.clone();
    let inside_swarm = swarm_dir.join("blobs");
    std::fs::create_dir_all(&inside_swarm).unwrap();

    let on_swarm = Check { argv: vec!["/usr/bin/true".into()], read: vec![], ms: None, output: false, project: Some(swarm_dir.clone()), scored: false };
    let err = kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("s".to_string(), on_swarm)]));
    assert!(err.is_err(), "check --project pointing at the swarm folder must be refused at declaration: {err:?}");

    let on_inside = Check { argv: vec!["/usr/bin/true".into()], read: vec![], ms: None, output: false, project: Some(inside_swarm), scored: false };
    let err = kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("s".to_string(), on_inside)]));
    assert!(err.is_err(), "check --project inside the swarm folder must be refused at declaration: {err:?}");
}
