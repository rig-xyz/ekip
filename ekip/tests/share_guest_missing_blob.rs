//! A joined guest (`ekip join`) waits a bounded time for a room note whose blob the host does not
//! have: the note holds the pull cursor back while it may still arrive, is mirrored if it does,
//! and is skipped after MISSING_BLOB_MAX_MS so the cursor moves on.

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{
    ClaimReply, GuestBridge, HostBridge, InviteSpec, ShareMode, ShareOptions, ShareServer, MISSING_BLOB_MAX_MS,
};
use kernel::{Cursor, Filter, Identity, Kernel, Rule, Setup, NAME};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn swarm(tag: &str, person: &str) -> (PathBuf, PathBuf, PathBuf, Kernel) {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("ekip-share-gblob-{tag}-{}-{n}", std::process::id()));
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

struct Room {
    hroot: PathBuf,
    groot: PathBuf,
    host: Kernel,
    guest_swarm: Kernel,
    server: ShareServer,
    joined: GuestBridge,
    carol: ClaimReply,
    note_id: String,
    blob: Vec<u8>,
}

/// bob joins a teammate room and syncs; then co-guest carol pushes a note whose blob she has not
/// uploaded.
fn room_with_missing_note(tag: &str) -> Room {
    let (hroot, hdir, hstate, host) = swarm(&format!("{tag}-host"), "alice");
    let (groot, gdir, gstate, guest_swarm) = swarm(&format!("{tag}-guest"), "bob");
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
    let link = server.join_link(&inv);
    let mut joined = GuestBridge::join_link(&gdir, Some(gstate), "bob", &link, Some("bob"), "work", "patches").unwrap();
    joined.sync_once().unwrap();

    let carol_key = Identity::generate();
    let carol = server
        .bridge
        .lock()
        .unwrap()
        .claim_invite(&inv.invite_id, &inv.secret, Some("carol"), Some(&carol_key.id()))
        .unwrap();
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
    let blob = format!("carol's note {tag}").into_bytes();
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
            body: Body::Blob(BlobRef { blob: blob_id(&blob) }),
        },
    );
    let note_id = note.id.clone();
    let log = format!("{}\n", serde_json::to_string(&Line { event: note, stamp: None }).unwrap());
    server.bridge.lock().unwrap().sync_push_log(&carol.token, &carol_key.id(), log.as_bytes()).unwrap();
    Room { hroot, groot, host, guest_swarm, server, joined, carol, note_id, blob }
}

fn count(k: &Kernel, person: &str, space: &str) -> usize {
    let id = k.space_id(space).unwrap();
    let (seen, _) = k
        .session_as(person)
        .unwrap()
        .query(&Filter { spaces: vec![id], ..Filter::default() }, &Cursor::default(), 100)
        .unwrap();
    seen.len()
}

fn local_notes(r: &Room) -> Vec<String> {
    let id = r.guest_swarm.space_id("work").unwrap();
    let (seen, _) = r
        .guest_swarm
        .session_as("bob")
        .unwrap()
        .query(&Filter { spaces: vec![id], ..Filter::default() }, &Cursor::default(), 100)
        .unwrap();
    seen.into_iter()
        .filter(|f| f.event.tags.iter().any(|t| t == "guest-note"))
        .map(|f| match f.event.body {
            Body::Text(t) => t,
            other => format!("{other:?}"),
        })
        .collect()
}

fn clean_up(r: Room) {
    drop(r.server);
    let _ = std::fs::remove_dir_all(&r.hroot);
    let _ = std::fs::remove_dir_all(&r.groot);
}

#[test]
fn joined_guest_holds_cursor_while_waiting_then_skips_the_note_and_moves_on() {
    let mut r = room_with_missing_note("bound");
    let held = r.joined.state.room_tasks_cursor.clone();

    // Inside the wait: the pass succeeds, the note is not mirrored, the cursor stays.
    r.joined.sync_once().unwrap();
    r.joined.sync_once().unwrap();
    assert!(r.joined.missing_blob_since.contains_key(&r.note_id), "the wait is recorded");
    assert_eq!(r.joined.state.room_tasks_cursor, held, "the cursor waits for the note");
    assert!(!r.joined.state.room_to_local.contains(&r.note_id));

    // The wait runs out: the note is skipped and the cursor moves past it.
    let first = r.joined.missing_blob_since[&r.note_id];
    r.joined.missing_blob_since.insert(r.note_id.clone(), first.saturating_sub(MISSING_BLOB_MAX_MS));
    r.joined.sync_once().unwrap();
    assert!(r.joined.missing_blob_since.is_empty(), "{:?}", r.joined.missing_blob_since);
    assert!(r.joined.state.room_to_local.contains(&r.note_id), "the note is marked handled");
    assert_ne!(r.joined.state.room_tasks_cursor, held, "the cursor moves on");
    assert!(local_notes(&r).is_empty(), "a note without its blob is never mirrored");

    // Later passes stay clean, and bob's patches still reach the host.
    let bob = r.guest_swarm.session_as("bob").unwrap();
    let patches = r.guest_swarm.space_id("patches").unwrap();
    bob.emit(&patches, "diff --git a/y.rs b/y.rs\n+fn y() {}\n", &[], &[], None, None).unwrap();
    r.joined.sync_once().unwrap();
    assert!(r.joined.missing_blob_since.is_empty());
    assert_eq!(count(&r.host, "alice", "patches"), 1, "bob's patch reaches the host");
    clean_up(r);
}

#[test]
fn joined_guest_mirrors_the_note_when_its_blob_arrives_within_the_wait() {
    let mut r = room_with_missing_note("late");
    r.joined.sync_once().unwrap();
    assert!(local_notes(&r).is_empty());
    assert!(r.joined.missing_blob_since.contains_key(&r.note_id));

    // carol uploads the blob late, but within the wait.
    let hash = blob_id(&r.blob);
    r.server.bridge.lock().unwrap().sync_put_blob(&r.carol.token, &hash, &r.blob).unwrap();
    r.joined.sync_once().unwrap();
    assert_eq!(local_notes(&r), vec![String::from_utf8(r.blob.clone()).unwrap()]);
    assert!(r.joined.missing_blob_since.is_empty());
    assert!(r.joined.state.room_to_local.contains(&r.note_id));
    clean_up(r);
}
