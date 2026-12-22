//! Passing companion state-model tests for the core `HostBridge` guest patch lifecycle invariants
//! verified by `ekip/models/share_patch_lifecycle.qnt` (`invCoreBridge`):
//! - Revoking a guest while their patch is `waiting_blob` drops the patch, clears `missing_blob_since`,
//!   unblocks `room_patches_cursor`, and does not duplicate concurrent patches from other guests.
//! - Uploading a missing blob after `MISSING_BLOB_MAX_MS` timeout never re-bridges a `blob_missing`
//!   patch and never emits a second room verdict.
//! - A `rate_limited` patch stays terminal even after the guest's hourly quota window clears, while
//!   fresh patches bridge cleanly.

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{HostBridge, InviteSpec, Quotas, ShareMode, ShareOptions, MISSING_BLOB_MAX_MS};
use kernel::{Cursor, Filter, Identity, Kernel, Rule, Setup, NAME};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn init_host(tag: &str, quotas: Quotas) -> (PathBuf, Kernel, HostBridge) {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("ekip-share-sm-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "alice", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let alice = k.session_as("alice").unwrap();
    alice.create_space("work", Rule::Open, None).unwrap();
    alice.create_space("patches", Rule::Open, None).unwrap();
    let bridge = HostBridge::open_or_init(
        &folder,
        Some(state),
        "alice",
        ShareOptions { quotas, ..ShareOptions::default() },
    )
    .unwrap();
    (root, k, bridge)
}

fn patches_write_grant(bridge: &HostBridge, guest_pubkey: &str) -> String {
    let host_log = std::fs::read_to_string(
        bridge
            .room_dir
            .join(format!(".{NAME}"))
            .join("log")
            .join(format!("{}.jsonl", bridge.state.room_host_key)),
    )
    .unwrap();
    host_log
        .lines()
        .filter_map(|l| serde_json::from_str::<Line>(l).ok())
        .find(|l| match &l.event.body {
            Body::Text(t) => {
                t.contains(guest_pubkey)
                    && t.contains("\"op\":\"grant\"")
                    && t.contains("\"write\"")
                    && t.contains(&bridge.state.room_patches_space)
            }
            _ => false,
        })
        .expect("guest write grant on patches")
        .event
        .id
}

fn host_patch_count(k: &Kernel) -> usize {
    let patches = k.space_id("patches").unwrap();
    let (claims, _) = k
        .session_as("alice")
        .unwrap()
        .query(&Filter { spaces: vec![patches], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();
    claims.len()
}

fn verdicts_for(bridge: &HostBridge, patch_id: &str) -> Vec<Vec<String>> {
    let room = Kernel::open_with(
        &bridge.room_dir,
        Setup { state: Some(bridge.room_state.clone()), ..Setup::default() },
    )
    .unwrap();
    let room_host = room.session_as("room-host").unwrap();
    let (tasks, _) = room_host
        .query(
            &Filter { spaces: vec![bridge.state.room_tasks_space.clone()], ..Filter::default() },
            &Cursor::default(),
            100,
        )
        .unwrap();
    let want = format!("for:{patch_id}");
    tasks
        .into_iter()
        .filter(|f| f.event.tags.contains(&want))
        .map(|f| f.event.tags)
        .collect()
}

#[test]
fn revoking_guest_while_patch_waits_for_blob_drops_it_and_unblocks_cursor() {
    let (root, host, mut bridge) = init_host("revoke-wait", Quotas::default());
    let inv = bridge
        .create_invite(InviteSpec {
            mode: ShareMode::Open,
            label: "team".into(),
            max_uses: Some(2),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();

    let g1_key = Identity::generate();
    let g1 = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("g1"), Some(&g1_key.id())).unwrap();
    let g2 = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("g2"), None).unwrap();

    let grant1 = patches_write_grant(&bridge, &g1_key.id());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let ev1 = Event::sign(
        &g1_key,
        Draft {
            at: At(now, 0),
            via: Some(grant1),
            space: bridge.state.room_patches_space.clone(),
            prev: None,
            refs: Vec::new(),
            tags: vec!["patch".into()],
            weight: None,
            verdict: None,
            body: Body::Blob(BlobRef { blob: blob_id(b"missing-blob-1") }),
        },
    );
    let p1_id = ev1.id.clone();
    let log1 = format!("{}\n", serde_json::to_string(&Line { event: ev1, stamp: None }).unwrap());
    bridge.sync_push_log(&g1.token, &g1_key.id(), log1.as_bytes()).unwrap();

    // p1 is waiting for its blob and holds room_patches_cursor back.
    assert!(bridge.state.missing_blob_since.contains_key(&p1_id));
    assert!(bridge.state.room_patches_cursor.is_empty());

    // g2 submits a valid patch while p1 is still waiting: g2's patch bridges once, cursor stays held.
    let p2 = bridge.mcp_submit_patch(&g2.token, "diff --git a/a b/a\n+ok\n", None).unwrap();
    assert_eq!(p2["status"], "pending_gate");
    assert_eq!(host_patch_count(&host), 1);
    assert!(bridge.state.room_patches_cursor.is_empty());

    // Revoke g1 while p1 is still waiting_blob: next sync drops p1, clears wait, advances cursor,
    // and never duplicates g2's patch.
    bridge.revoke("g1").unwrap();
    let rep = bridge.sync_once().unwrap();
    assert_eq!(rep.room_to_host, 0);
    assert!(!bridge.state.missing_blob_since.contains_key(&p1_id));
    assert!(!bridge.state.guest_patches.contains_key(&p1_id));
    assert!(!bridge.state.room_patches_cursor.is_empty(), "cursor must advance once revoked wait is dropped");
    assert_eq!(host_patch_count(&host), 1, "g2's patch must never be bridged twice");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn late_blob_upload_after_timeout_never_bridges_blob_missing_patch() {
    let (root, host, mut bridge) = init_host("late-blob", Quotas::default());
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
    let g_key = Identity::generate();
    let g = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("g"), Some(&g_key.id())).unwrap();

    let grant = patches_write_grant(&bridge, &g_key.id());
    let payload = b"diff --git a/late.rs b/late.rs\n+fn late() {}\n";
    let hash = blob_id(payload);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let ev = Event::sign(
        &g_key,
        Draft {
            at: At(now, 0),
            via: Some(grant),
            space: bridge.state.room_patches_space.clone(),
            prev: None,
            refs: Vec::new(),
            tags: vec!["patch".into()],
            weight: None,
            verdict: None,
            body: Body::Blob(BlobRef { blob: hash.clone() }),
        },
    );
    let p_id = ev.id.clone();
    let log = format!("{}\n", serde_json::to_string(&Line { event: ev, stamp: None }).unwrap());
    bridge.sync_push_log(&g.token, &g_key.id(), log.as_bytes()).unwrap();

    // Expire the wait -> terminal blob_missing.
    let first = bridge.state.missing_blob_since[&p_id];
    bridge.state.missing_blob_since.insert(p_id.clone(), first.saturating_sub(MISSING_BLOB_MAX_MS));
    bridge.sync_once().unwrap();
    assert_eq!(bridge.mcp_status(&g.token, Some(&p_id)).unwrap()["patches"][0]["status"], "blob_missing");
    assert_eq!(verdicts_for(&bridge, &p_id).len(), 1);

    // Uploading the blob AFTER timeout must never bridge the timed-out patch or add a second verdict.
    bridge.sync_put_blob(&g.token, &hash, payload).unwrap();
    bridge.sync_once().unwrap();
    assert_eq!(host_patch_count(&host), 0);
    assert!(!bridge.state.guest_patches.contains_key(&p_id));
    assert_eq!(bridge.mcp_status(&g.token, Some(&p_id)).unwrap()["patches"][0]["status"], "blob_missing");
    assert_eq!(verdicts_for(&bridge, &p_id).len(), 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rate_limited_patch_stays_terminal_even_after_quota_window_clears() {
    let quotas = Quotas { max_patches_per_hour: 1, max_posts_per_hour: 10, max_blob_bytes: 512 * 1024 };
    let (root, host, mut bridge) = init_host("rate-terminal", quotas);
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
    let g = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("g"), None).unwrap();

    let p1 = bridge.mcp_submit_patch(&g.token, "diff --git a/1 b/1\n+1\n", None).unwrap();
    assert_eq!(p1["status"], "pending_gate");
    let p2 = bridge.mcp_submit_patch(&g.token, "diff --git a/2 b/2\n+2\n", None).unwrap();
    assert_eq!(p2["status"], "rate_limited");
    let p2_id = p2["patch_id"].as_str().unwrap().to_string();
    assert_eq!(host_patch_count(&host), 1);
    assert_eq!(verdicts_for(&bridge, &p2_id).len(), 1);

    // Simulate 1 hour passing by clearing the sliding window timestamps, then sync again.
    bridge.state.guests.get_mut(&g.guest_id).unwrap().patch_times.clear();
    bridge.sync_once().unwrap();
    assert_eq!(host_patch_count(&host), 1, "previously rate_limited patch must never bridge later");
    assert_eq!(bridge.mcp_status(&g.token, Some(&p2_id)).unwrap()["patches"][0]["status"], "rate_limited");
    assert_eq!(verdicts_for(&bridge, &p2_id).len(), 1);

    // A fresh patch after the window clears bridges normally.
    let p3 = bridge.mcp_submit_patch(&g.token, "diff --git a/3 b/3\n+3\n", None).unwrap();
    assert_eq!(p3["status"], "pending_gate");
    assert_eq!(host_patch_count(&host), 2);

    let _ = std::fs::remove_dir_all(&root);
}
