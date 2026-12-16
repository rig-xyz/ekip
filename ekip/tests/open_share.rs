//! Slice 1 of open by default: `share` and `join` bridge text from people outside into the
//! swarm, which the sandbox, taint and holds keep from acting as the person. A swarm that has
//! an open body is refused, unless the person says to go on.

use kernel::body::{self, Profile, Spec};
use kernel::share::{GuestBridge, HostBridge, ShareOptions};
use kernel::{Kernel, Rule, Setup};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn swarm(tag: &str) -> (PathBuf, PathBuf, Kernel) {
    let root = std::env::temp_dir().join(format!("ekip-open-share-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (folder, state) = (root.join("swarm"), root.join("state"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "ada", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let me = k.session_as("ada").unwrap();
    for space in ["main", "work", "patches"] {
        me.create_space(space, Rule::Open, None).unwrap();
    }
    (folder, state, k)
}

fn entry(habitat: Option<Profile>) -> Spec {
    Spec { habitat, ..Spec::command(vec!["/bin/true".to_string()], BTreeMap::new()) }
}

#[test]
fn share_refuses_a_swarm_with_an_open_body_and_goes_on_when_told() {
    let (folder, state, k) = swarm("host");
    body::set_bodies(&k.store, &BTreeMap::from([("worker".to_string(), entry(Some(Profile::Open)))])).unwrap();
    let refused = HostBridge::open_or_init(&folder, Some(state.clone()), "ada", ShareOptions::default()).err().expect("refused");
    let said = refused.to_string();
    assert!(said.contains("open bodies (worker)") && said.contains("--sealed") && said.contains("--allow-open-agents"), "{said}");
    HostBridge::open_or_init(&folder, Some(state), "ada", ShareOptions { allow_open_agents: true, ..ShareOptions::default() }).unwrap();
}

#[test]
fn an_entry_with_no_habitat_counts_by_the_node_and_sealed_in_a_swarm_made_before() {
    let (folder, state, k) = swarm("by-node");
    body::set_bodies(&k.store, &BTreeMap::from([("worker".to_string(), entry(None))])).unwrap();
    // bodies and no habitat kept: a swarm made before agents ran open, which runs sealed
    HostBridge::open_or_init(&folder, Some(state.clone()), "ada", ShareOptions::default()).unwrap();
    // its node ran open: the entry is open, and sharing is refused
    body::set_node_habitat(&k.store, Profile::Open).unwrap();
    assert!(HostBridge::open_or_init(&folder, Some(state.clone()), "ada", ShareOptions::default()).is_err());
    // and sealed again: it goes on
    body::set_node_habitat(&k.store, Profile::Sealed).unwrap();
    HostBridge::open_or_init(&folder, Some(state), "ada", ShareOptions::default()).unwrap();
}

#[test]
fn join_refuses_before_it_asks_the_host_anything() {
    let (folder, state, k) = swarm("guest");
    body::set_bodies(&k.store, &BTreeMap::from([("worker".to_string(), entry(Some(Profile::Open))), ("shut".to_string(), entry(Some(Profile::Sealed)))])).unwrap();
    // no host listens at this address: a refusal that comes first never reaches it
    let link = "http://127.0.0.1:9/j/someinvite#somesecret";
    let said = GuestBridge::join_link(&folder, Some(state.clone()), "ada", link, None, "room", "patches").err().expect("refused").to_string();
    assert!(said.contains("open bodies (worker)") && said.contains("ekip join"), "{said}");
    // allowed, it goes on to the host, which is not there
    let said = GuestBridge::join_link_allowing(&folder, Some(state), "ada", link, None, "room", "patches", true).err().expect("no host").to_string();
    assert!(!said.contains("open bodies"), "{said}");
}

#[test]
fn a_sealed_swarm_is_shared_as_before() {
    let (folder, state, k) = swarm("sealed");
    body::set_bodies(&k.store, &BTreeMap::from([("shut".to_string(), entry(Some(Profile::Sealed)))])).unwrap();
    HostBridge::open_or_init(&folder, Some(state), "ada", ShareOptions::default()).unwrap();
}
