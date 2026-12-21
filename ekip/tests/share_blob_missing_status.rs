//! `room_status` names the state of a patch whose blob never arrived: `queued` while the host
//! bridge still waits for it, and `blob_missing` once the bridge has given up on it.

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{HostBridge, InviteSpec, ShareMode, ShareOptions, MISSING_BLOB_MAX_MS};
use kernel::{Identity, Kernel, Rule, Setup, NAME};
use serde_json::Value;
use std::path::PathBuf;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ekip-share-blobstatus-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn statuses(v: &Value) -> Vec<(String, String)> {
    v["patches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["patch_id"].as_str().unwrap().to_string(), p["status"].as_str().unwrap().to_string()))
        .collect()
}

#[test]
fn status_is_queued_while_waiting_then_blob_missing_once_given_up() {
    let root = temp_root("wait");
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
            body: Body::Blob(BlobRef { blob: blob_id(b"not uploaded yet") }),
        },
    );
    let patch_id = ev.id.clone();
    let log = format!("{}\n", serde_json::to_string(&Line { event: ev, stamp: None }).unwrap());
    bridge.sync_push_log(&claim.token, &guest_key.id(), log.as_bytes()).unwrap();

    // Still inside the wait: the patch may yet go in.
    let waiting = bridge.mcp_status(&claim.token, None).unwrap();
    assert_eq!(statuses(&waiting), vec![(patch_id.clone(), "queued".to_string())], "{waiting}");

    let first = *bridge.state.missing_blob_since.get(&patch_id).expect("wait recorded");
    bridge.state.missing_blob_since.insert(patch_id.clone(), first.saturating_sub(MISSING_BLOB_MAX_MS));
    bridge.sync_once().unwrap();

    let all = bridge.mcp_status(&claim.token, None).unwrap();
    assert_eq!(statuses(&all), vec![(patch_id.clone(), "blob_missing".to_string())], "{all}");
    let one = bridge.mcp_status(&claim.token, Some(&patch_id[..8])).unwrap();
    assert_eq!(statuses(&one), vec![(patch_id.clone(), "blob_missing".to_string())], "{one}");
    // It stays there on later passes.
    bridge.sync_once().unwrap();
    let again = bridge.mcp_status(&claim.token, None).unwrap();
    assert_eq!(statuses(&again), vec![(patch_id, "blob_missing".to_string())], "{again}");
    let _ = std::fs::remove_dir_all(&root);
}
