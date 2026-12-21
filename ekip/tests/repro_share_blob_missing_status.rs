//! Repro: once the host bridge gives up on a patch whose blob never arrived (it records the
//! patch as `blob-missing`, posts a verdict and moves its cursor past it), `mcp_status` still
//! reports that patch as `queued`, a state it will never leave.

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{HostBridge, InviteSpec, ShareMode, ShareOptions, MISSING_BLOB_MAX_MS};
use kernel::{Identity, Kernel, Rule, Setup, NAME};
use std::path::PathBuf;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ekip-repro-share-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn status_of_patch_dropped_for_missing_blob_is_not_queued() {
    let root = temp_root("blob-status");
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "alice", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let alice = k.session_as("alice").unwrap();
    alice.create_space("work", Rule::Open, None).unwrap();
    alice.create_space("patches", Rule::Open, None).unwrap();

    let mut bridge = HostBridge::open_or_init(&folder, Some(state), "alice", ShareOptions::default()).unwrap();
    let inv = bridge
        .create_invite(InviteSpec {
            mode: ShareMode::Open,
            label: "g".into(),
            max_uses: Some(1),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();
    let guest_key = Identity::generate();
    let claim = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("g"), Some(&guest_key.id())).unwrap();

    let host_log = std::fs::read_to_string(
        bridge.room_dir.join(format!(".{NAME}")).join("log").join(format!("{}.jsonl", bridge.state.room_host_key)),
    )
    .unwrap();
    let grant_id = host_log
        .lines()
        .filter_map(|l| serde_json::from_str::<Line>(l).ok())
        .find(|l| match &l.event.body {
            Body::Text(t) => {
                t.contains(&guest_key.id())
                    && t.contains("\"op\":\"grant\"")
                    && t.contains("\"write\"")
                    && t.contains(&bridge.state.room_patches_space)
            }
            _ => false,
        })
        .expect("guest write grant on patches")
        .event
        .id;

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let ev = Event::sign(
        &guest_key,
        Draft {
            at: At(now, 0),
            via: Some(grant_id),
            space: bridge.state.room_patches_space.clone(),
            prev: None,
            refs: Vec::new(),
            tags: vec!["patch".into()],
            weight: None,
            verdict: None,
            body: Body::Blob(BlobRef { blob: blob_id(b"never uploaded") }),
        },
    );
    let patch_id = ev.id.clone();
    let log = format!("{}\n", serde_json::to_string(&Line { event: ev, stamp: None }).unwrap());
    bridge.sync_push_log(&claim.token, &guest_key.id(), log.as_bytes()).unwrap();

    // Let the wait run out, as `host_bounds_missing_blob_wait_and_advances_cursor_with_verdict` does.
    let first = *bridge.state.missing_blob_since.get(&patch_id).expect("wait recorded");
    bridge.state.missing_blob_since.insert(patch_id.clone(), first.saturating_sub(MISSING_BLOB_MAX_MS));
    bridge.sync_once().unwrap();
    assert_eq!(bridge.state.room_to_host.get(&patch_id).map(String::as_str), Some("blob-missing"));

    let status = bridge.mcp_status(&claim.token, Some(&patch_id)).unwrap();
    let shown = status["patches"][0]["status"].as_str().unwrap_or("").to_string();
    assert_ne!(shown, "queued", "a patch the bridge dropped for good must not be reported as queued: {status}");
    let _ = std::fs::remove_dir_all(&root);
}
