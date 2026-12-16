//! Step 6d: a body made by an agent: a script from a stored item, run by an interpreter a
//! person declared. Who may make one, and when it starts tainted. (That it runs sealed, and
//! what it can reach, is tested from the command line, where the node seals.)

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::body::Interpreter;
use kernel::{Identity, What};
use std::collections::BTreeMap;
use world::*;

fn declare_sh(w: &World) {
    kernel::body::set_interpreters(&w.node.k.store, &BTreeMap::from([("sh".to_string(), Interpreter { path: "/bin/sh".into(), read: vec![] })])).unwrap();
}

#[test]
fn only_a_spawn_grant_that_says_scripts_makes_a_script_body() {
    let w = world("6d-who");
    let board = w.board.clone();
    let item = w.ada().emit(&board, "echo hello", &[], &[], None, None).unwrap().id;
    let reads = Give::new(What::Read, Some(&board), false);
    // no interpreter declared: the feature is off, and the call says so
    let no = w.ada().spawn_script(Some("s0"), None, "", "sh", &item, &[], None);
    assert!(no.is_err_and(|e| e.to_string().contains("no interpreter")));
    declare_sh(&w);
    // a spawn grant that does not say scripts
    let plain = w.ada().spawn(Some("plain"), "", "stand-in", &[reads.clone(), Give::new(What::Spawn, None, false)], None).unwrap();
    assert!(w.as_agent("plain").spawn_script(Some("s1"), None, "", "sh", &item, &[], None).is_err());
    // one that does
    let mut may = Give::new(What::Spawn, None, false);
    may.scripts = true;
    w.ada().spawn(Some("maker"), "", "stand-in", &[reads.clone(), may], None).unwrap();
    let made = w.as_agent("maker").spawn_script(Some("s2"), Some("referee"), "", "sh", &item, &[], None).unwrap();
    assert_eq!(made.script.as_deref(), Some(item.as_str()));
    assert_eq!(made.body, "sh");
    // a spawn grant limited to bodies, with scripts: a script is decided by scripts alone
    let mut limited = Give::new(What::Spawn, None, false);
    limited.bodies = Some(vec!["claude".to_string()]);
    limited.scripts = true;
    w.ada().spawn(Some("limited"), "", "stand-in", &[reads.clone(), limited], None).unwrap();
    w.as_agent("limited").spawn_script(Some("s5"), None, "", "sh", &item, &[], None).unwrap();
    // one with no scripts says so, and not that there is no spawn grant
    let said = w.as_agent("plain").spawn_script(Some("s6"), None, "", "sh", &item, &[], None).unwrap_err().to_string();
    assert!(said.contains("does not allow scripts"), "{said}");
    // an interpreter not declared, and an item the caller cannot fetch
    assert!(w.as_agent("maker").spawn_script(Some("s3"), None, "", "python", &item, &[], None).is_err());
    let elsewhere = w.ada().create_space("elsewhere", kernel::Rule::Open, None).unwrap();
    let hidden = w.ada().emit(&elsewhere, "echo hidden", &[], &[], None, None).unwrap().id;
    assert!(w.as_agent("maker").spawn_script(Some("s4"), None, "", "sh", &hidden, &[], None).is_err());
    // a grant that says scripts is passed on only by one that does
    let child = Identity::generate();
    let mut passing = Give::new(What::Spawn, None, true);
    passing.scripts = true;
    assert!(w.as_agent("plain").give_with(&child.id(), &passing).is_err());
    let _ = plain;
    // a record written around the call, on a spawn grant that does not say scripts, is not valid
    let forger = Identity::generate();
    let g = w.ada().grant_spawn(&forger.id(), false, None).unwrap();
    let op = serde_json::json!({ "op": "agent", "key": Identity::generate().id(), "body": "sh", "seed": "", "script": item }).to_string();
    forge(&w.node.k, &forger, kernel::KERNEL_SPACE, Some(&g.id), &op, &[], None, None);
    let mut w = w;
    w.tick();
    assert!(w.node.k.rejected().unwrap().iter().any(|(by, _, why)| *by == forger.id() && why.contains("script")), "{:?}", w.node.k.rejected());
}

#[test]
fn an_interpreter_is_a_full_path_resolved_with_roots_that_are_not_wide() {
    let w = world("6d-interpreter");
    let set = |i: Interpreter| kernel::body::set_interpreters(&w.node.k.store, &BTreeMap::from([("x".to_string(), i)]));
    assert!(set(Interpreter { path: "sh".into(), read: vec![] }).is_err(), "a full path");
    assert!(set(Interpreter { path: "/nowhere/python".into(), read: vec![] }).is_err(), "a program that is there");
    assert!(set(Interpreter { path: "/bin/sh".into(), read: vec!["/".into()] }).is_err(), "no wide root");
    let wide = w.dir.join("bin");
    std::fs::create_dir_all(&wide).unwrap();
    assert!(set(Interpreter { path: "/bin/sh".into(), read: vec![wide] }).is_err());
    set(Interpreter { path: "/bin/sh".into(), read: vec![] }).unwrap();
}

#[test]
fn a_script_starts_tainted_when_its_spawner_was_or_its_item_is_not_clean() {
    let mut w = world("6d-taint");
    declare_sh(&w);
    let board = w.board.clone();
    let mut may = Give::new(What::Spawn, None, false);
    may.scripts = true;
    let gives = [Give::new(What::Read, Some(&board), false), Give::new(What::Write, Some(&board), false), may];
    let orch = w.ada().spawn(Some("orch"), "", "stand-in", &gives, None).unwrap();
    let clean = w.ada().emit(&board, "echo clean", &[], &[], None, None).unwrap().id;
    // an item from outside, seen as a handle and never fetched: the spawner stays clean
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "echo from outside", &[], None, None).id;
    w.advance(SETTLE);
    let shot = w.last(&orch);
    let spawn = |w: &mut World, item: &str| w.ok(&shot, "spawn", serde_json::json!({ "seed": "", "script": item, "interpreter": "sh" }))["agent"].as_str().unwrap().to_string();
    let from_clean = spawn(&mut w, &clean);
    let from_outside = spawn(&mut w, &outside);
    let agent = |w: &World, key: &str| w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    assert_eq!(w.node.k.script_taint(&agent(&w, &from_clean)).unwrap(), None);
    assert!(w.node.k.script_taint(&agent(&w, &from_outside)).unwrap().is_some_and(|why| why.contains("item")), "an outside item runs tainted");
    // a tainted spawner: its script's record is tainted, and so is every session of it
    w.ok(&shot, "fetch", serde_json::json!({ "hash": outside }));
    let from_tainted = spawn(&mut w, &clean);
    assert!(w.node.k.script_taint(&agent(&w, &from_tainted)).unwrap().is_some_and(|why| why.contains("spawned")));
    // a person's admit of the item clears the item's taint, and not the spawner's
    w.ada().admit(&outside, false).unwrap();
    assert_eq!(w.node.k.script_taint(&agent(&w, &from_outside)).unwrap(), None);
    assert!(w.node.k.script_taint(&agent(&w, &from_tainted)).unwrap().is_some());
}

#[test]
fn passing_a_scripts_grant_with_bodies_picks_a_grant_that_covers_both() {
    let w = world("6d-pass-bodies");
    // holder has two passable scripts grants: first restricted to ["alpha"], second to ["beta"]
    let mut g_alpha = Give::new(What::Spawn, None, true);
    g_alpha.bodies = Some(vec!["alpha".to_string()]);
    g_alpha.scripts = true;
    let mut g_beta = Give::new(What::Spawn, None, true);
    g_beta.bodies = Some(vec!["beta".to_string()]);
    g_beta.scripts = true;
    let mut g_any = Give::new(What::Spawn, None, true);
    g_any.scripts = true;
    w.ada().spawn(Some("broker"), "", "stand-in", &[g_alpha, g_beta, g_any], None).unwrap();

    let child1 = Identity::generate();
    let mut want_beta = Give::new(What::Spawn, None, false);
    want_beta.bodies = Some(vec!["beta".to_string()]);
    want_beta.scripts = true;
    w.as_agent("broker").give_with(&child1.id(), &want_beta).expect("second grant covers beta + scripts");

    // passing an unlimited-bodies scripts grant picks the third (unlimited) grant, not the first
    let child2 = Identity::generate();
    let mut want_any = Give::new(What::Spawn, None, false);
    want_any.scripts = true;
    w.as_agent("broker").give_with(&child2.id(), &want_any).expect("third grant covers unlimited bodies + scripts");

    // still refused when no grant covers the requested body
    let child3 = Identity::generate();
    let mut want_gamma = Give::new(What::Spawn, None, false);
    want_gamma.bodies = Some(vec!["gamma".to_string()]);
    want_gamma.scripts = true;
    // Wait: g_any covers gamma! Test a second broker with only [g_alpha, g_beta].
    let mut only_a = Give::new(What::Spawn, None, true);
    only_a.bodies = Some(vec!["alpha".to_string()]);
    only_a.scripts = true;
    let mut only_b = Give::new(What::Spawn, None, true);
    only_b.bodies = Some(vec!["beta".to_string()]);
    only_b.scripts = true;
    w.ada().spawn(Some("limited-broker"), "", "stand-in", &[only_a, only_b], None).unwrap();
    w.as_agent("limited-broker").give_with(&child3.id(), &want_beta).expect("limited broker passes beta + scripts");
    assert!(w.as_agent("limited-broker").give_with(&child3.id(), &want_gamma).is_err(), "no grant covers gamma");
    assert!(w.as_agent("limited-broker").give_with(&child3.id(), &want_any).is_err(), "no grant covers unlimited bodies");
}

#[test]
fn an_interpreter_refuses_readable_roots_overlapping_swarm_or_state() {
    let w = world("6d-interpreter-never");
    let set = |read: Vec<std::path::PathBuf>| kernel::body::set_interpreters(&w.node.k.store, &BTreeMap::from([("x".to_string(), Interpreter { path: "/bin/sh".into(), read })]));

    // overlapping the swarm folder (the swarm dir itself, a subfolder inside it, and its parent project)
    let inside_swarm = w.node.k.store.dir.join("blobs");
    std::fs::create_dir_all(&inside_swarm).unwrap();
    assert!(set(vec![w.node.k.store.dir.clone()]).is_err(), "swarm dir itself must be refused");
    assert!(set(vec![inside_swarm]).is_err(), "subfolder inside swarm dir must be refused");
    assert!(set(vec![w.dir.clone()]).is_err(), "folder containing swarm dir must be refused");

    // overlapping the state root (the swarm state dir and its parent state root)
    assert!(set(vec![w.node.k.store.state.clone()]).is_err(), "state dir must be refused");
    if let Some(state_root) = w.node.k.store.state.parent() {
        assert!(set(vec![state_root.to_path_buf()]).is_err(), "state root must be refused");
    }

    // an unrelated folder is still accepted
    let ok_root = common::folder("6d-interp-ok");
    set(vec![ok_root]).expect("unrelated readable root should be allowed");
}

#[test]
fn a_script_the_node_cannot_open_says_why_in_its_spawners_inspect() {
    let mut w = world("6d-held");
    declare_sh(&w);
    let board = w.board.clone();
    let mut may = Give::new(What::Spawn, None, false);
    may.scripts = true;
    let gives = [Give::new(What::Read, Some(&board), false), Give::new(What::Write, Some(&board), false), may];
    let orch = w.ada().spawn(Some("orch"), "", "stand-in", &gives, None).unwrap();
    let item = w.ada().emit(&board, "echo hello", &[], &[], None, None).unwrap().id;
    let adapter = Identity::generate();
    let g = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let outside = forge(&w.node.k, &adapter, &board, Some(&g.id), "from outside", &[], None, None).id;
    w.advance(SETTLE);
    let shot = w.last(&orch);
    let spawn = |w: &mut World| w.ok(&shot, "spawn", serde_json::json!({ "seed": "", "script": item, "interpreter": "sh" }))["agent"].as_str().unwrap().to_string();
    let child = spawn(&mut w);
    // this node runs plain habitats, and a script runs sealed: it is held back each time
    w.advance(SETTLE);
    let row = |w: &mut World, key: &str| {
        let snap = w.ok(&shot, "inspect", serde_json::json!({ "scope": "agents" }));
        snap["agents"].as_array().unwrap().iter().find(|a| a["key"] == key).cloned().unwrap()
    };
    let held = row(&mut w, &child)["held"].clone();
    assert!(held["why"].as_str().is_some_and(|why| why.contains("runs sealed")), "{held}");
    assert!(held["tries"].as_u64().is_some_and(|n| n >= 1) && held["retry_at"].as_u64().is_some(), "{held}");
    // the orchestrator itself runs: nothing held
    assert!(row(&mut w, &orch.key)["held"].is_null());
    // a tainted spawner's child: that it is held is said, and not the reason
    w.ok(&shot, "fetch", serde_json::json!({ "hash": outside }));
    let tainted = spawn(&mut w);
    w.advance(SETTLE);
    let held = row(&mut w, &tainted)["held"].clone();
    assert!(held["tries"].as_u64().is_some_and(|n| n >= 1) && held["why"].is_null(), "{held}");
}
