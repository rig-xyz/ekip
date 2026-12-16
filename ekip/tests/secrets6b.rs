//! Step 6b: a secret kept once for the machine, and a swarm's own of the same name first.

mod common;

use kernel::store::Store;

#[test]
fn a_swarms_own_secret_is_used_before_the_machines() {
    let base = common::folder("6b-vault");
    let (dir, state) = (base.join("swarm").join(".ekip"), base.join("state").join("root-of-it"));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::new(dir, "root-of-it", Some(state.clone())).unwrap();
    assert!(store.load_secret("claude").is_err());
    store.machine().save("claude", b"machine").unwrap();
    assert_eq!(store.load_secret("claude").unwrap(), b"machine");
    assert!(base.join("state").join("secrets").join("claude").exists(), "kept beside the swarms' state, for all of them");
    store.save_secret("claude", b"swarm").unwrap();
    assert_eq!(store.load_secret("claude").unwrap(), b"swarm");
    store.remove_secret("claude").unwrap();
    assert_eq!(store.load_secret("claude").unwrap(), b"machine");
    assert!(store.machine().save("../escape", b"x").is_err());
}
