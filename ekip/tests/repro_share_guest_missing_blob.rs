//! Repro: on the guest side (`ekip join`), one note in room `tasks` whose blob the host does not
//! have makes every `GuestBridge::sync_once` fail at the blob fetch. A co-guest in the same
//! teammate room can do that by pushing such a note, and from then on the joined guest's own
//! patches are never pushed. The host side bounds the same wait (`MISSING_BLOB_MAX_MS`); the
//! guest side does not.

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{GuestBridge, HostBridge, InviteSpec, ShareMode, ShareOptions, ShareServer};
use kernel::{Cursor, Filter, Identity, Kernel, Rule, Setup, NAME};
use std::path::PathBuf;

fn swarm(tag: &str, person: &str) -> (PathBuf, PathBuf, PathBuf, Kernel) {
    let root = std::env::temp_dir().join(format!("ekip-repro-share-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, person, Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let me = k.session_as(person).unwrap();
    me.create_space("work", Rule::Open, None).unwrap();
    me.create_space("patches", Rule::Open, None).unwrap();
    (root, folder, state, k)
}

#[test]
fn co_guest_note_with_missing_blob_does_not_stop_joined_guest_sync() {
    let (hroot, hdir, hstate, host) = swarm("gblob-host", "alice");
    let (groot, gdir, gstate, guest_swarm) = swarm("gblob-guest", "bob");
    let alice = host.session_as("alice").unwrap();
    let bob = guest_swarm.session_as("bob").unwrap();
    let host_patches = host.space_id("patches").unwrap();
    let guest_patches = guest_swarm.space_id("patches").unwrap();

    let bridge = HostBridge::open_or_init(&hdir, Some(hstate), "alice", ShareOptions::default()).unwrap();
    let server = ShareServer::start(bridge, "127.0.0.1:0", None).unwrap();
    let inv = server
        .bridge
        .lock()
        .unwrap()
        .create_invite(InviteSpec {
            mode: ShareMode::Teammate,
            label: "team".into(),
            max_uses: Some(3),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();

    // bob joins and syncs cleanly
    let link = server.join_link(&inv);
    let mut joined = GuestBridge::join_link(&gdir, Some(gstate), "bob", &link, Some("bob"), "work", "patches").unwrap();
    joined.sync_once().unwrap();

    // carol, a co-guest on the same teammate invite, pushes a note whose blob she never uploads
    let carol_key = Identity::generate();
    let carol = {
        let mut b = server.bridge.lock().unwrap();
        b.claim_invite(&inv.invite_id, &inv.secret, Some("carol"), Some(&carol_key.id())).unwrap()
    };
    let (room_dir, room_host_key, tasks_space) = {
        let b = server.bridge.lock().unwrap();
        (b.room_dir.clone(), b.state.room_host_key.clone(), b.state.room_tasks_space.clone())
    };
    let host_log =
        std::fs::read_to_string(room_dir.join(format!(".{NAME}")).join("log").join(format!("{room_host_key}.jsonl"))).unwrap();
    let grant_id = host_log
        .lines()
        .filter_map(|l| serde_json::from_str::<Line>(l).ok())
        .find(|l| match &l.event.body {
            Body::Text(t) => {
                t.contains(&carol_key.id()) && t.contains("\"op\":\"grant\"") && t.contains("\"write\"") && t.contains(&tasks_space)
            }
            _ => false,
        })
        .expect("carol's write grant on tasks")
        .event
        .id;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let note = Event::sign(
        &carol_key,
        Draft {
            at: At(now, 0),
            via: Some(grant_id),
            space: tasks_space,
            prev: None,
            refs: Vec::new(),
            tags: vec!["note".into()],
            weight: None,
            verdict: None,
            body: Body::Blob(BlobRef { blob: blob_id(b"carol never uploads this") }),
        },
    );
    let log = format!("{}\n", serde_json::to_string(&Line { event: note, stamp: None }).unwrap());
    server.bridge.lock().unwrap().sync_push_log(&carol.token, &carol_key.id(), log.as_bytes()).unwrap();

    // bob writes a patch in his own swarm and syncs: it should reach the host
    bob.emit(&guest_patches, "diff --git a/x.rs b/x.rs\n+fn fixed() {}\n", &[], &[], None, None).unwrap();
    let synced = joined.sync_once();
    let (claims, _) = alice
        .query(&Filter { spaces: vec![host_patches], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();

    drop(server);
    let _ = std::fs::remove_dir_all(&hroot);
    let _ = std::fs::remove_dir_all(&groot);
    assert!(synced.is_ok(), "bob's sync must not fail on a co-guest's missing blob: {:?}", synced.err().map(|e| e.to_string()));
    assert_eq!(claims.len(), 1, "bob's patch must reach the host's #patches");
}
