//! Replays for half-done faults in `HostBridge` (`ekip/src/share.rs`), shrunk from the stateful
//! order-and-faults harness (`ekip/tests/share_order_faults.rs`) at commit `67e659a`.
//!
//! 1. `transient_host_write_failure_burns_patch_quota_and_drops_patch`:
//!    In `HostBridge::sync_once` (step 3a), `check_and_record_quota` pushes a timestamp into
//!    `guest.patch_times` BEFORE `bridge_sess.emit` writes to host `#patches`. A single transient
//!    host write failure leaves the patch unbridged while consuming the quota slot; on recovery,
//!    retrying the same patch hits the quota and permanently drops it as `rate-limited` (with 0
//!    patches ever reaching the host). Same check-before-emit ordering exists in step 3b and
//!    `mcp_post`.
//!    Expectation: `ekip/tests/share.rs` N1 (`n1_failed_pass_does_not_drop_events`: a pass that
//!    fails on a transient error must deliver the event after recovery) and `ekip/tests/share_post_quota.rs`
//!    (quotas count each accepted/bridged submission once).
//!
//! 2. `mid_pass_failure_then_restart_duplicates_already_emitted_host_task`:
//! 3. `mid_pass_failure_then_restart_duplicates_already_bridged_guest_patch`:
//!    `HostBridge::sync_once` persists `state.json` only once at the very end of the pass. If an
//!    event is emitted to the room log (step 1/2) or host log (step 3a/3b) and a later event in
//!    the same pass fails with a transient error (e.g. unreadable blob), reopening `HostBridge`
//!    via `HostBridge::open_or_init` replays from the stale cursor with empty dedup maps and emits
//!    the already-delivered event a second time (for patches: two claims in host `#patches`,
//!    consuming two quota slots and falsely rate-limiting the second patch).
//!    Expectation: `ekip/tests/share.rs` G1 ("must arrive once (no drop, no duplicate)") and N1.

#![cfg(unix)]

use kernel::event::{blob_id, At, BlobRef, Body, Draft, Event, Line};
use kernel::share::{HostBridge, InviteSpec, Quotas, ShareMode, ShareOptions};
use kernel::{Cursor, Filter, Identity, Kernel, Rule, Setup, NAME};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_root(tag: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ekip-repro-of-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn find_blob(root: &Path, hash: &str) -> Option<PathBuf> {
    let want = Path::new("blobs").join(&hash[..2]).join(&hash[2..]);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.ends_with(&want) {
                return Some(p);
            }
        }
    }
    None
}

fn find_room_write_grant(bridge: &HostBridge, pubkey: &str, space_id: &str) -> String {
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
                t.contains(pubkey)
                    && t.contains("\"op\":\"grant\"")
                    && t.contains("\"write\"")
                    && t.contains(space_id)
            }
            _ => false,
        })
        .expect("guest write grant in room")
        .event
        .id
}

fn init_host(tag: &str) -> (PathBuf, PathBuf, PathBuf, Kernel) {
    let root = temp_root(tag);
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(
        &folder,
        "alice",
        Setup { state: Some(state.clone()), ..Setup::default() },
    )
    .unwrap();
    let alice = k.session_as("alice").unwrap();
    alice.create_space("work", Rule::Open, None).unwrap();
    alice.create_space("patches", Rule::Open, None).unwrap();
    (root, folder, state, k)
}

#[test]
fn transient_host_write_failure_burns_patch_quota_and_drops_patch() {
    let (root, folder, state, host) = init_host("quota-burn");
    let opts = ShareOptions {
        quotas: Quotas {
            max_patches_per_hour: 1,
            max_posts_per_hour: 5,
            max_blob_bytes: 64 * 1024,
        },
        ..ShareOptions::default()
    };
    let mut bridge = HostBridge::open_or_init(&folder, Some(state), "alice", opts).unwrap();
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
    let claim = bridge
        .claim_invite(&inv.invite_id, &inv.secret, Some("g"), Some(&guest_key.id()))
        .unwrap();
    let grant_id = find_room_write_grant(&bridge, &guest_key.id(), &bridge.state.room_patches_space);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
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
            body: Body::Text("diff --git a/x.rs b/x.rs\n+fn x() {}\n".into()),
        },
    );
    let log = format!("{}\n", serde_json::to_string(&Line { event: ev, stamp: None }).unwrap());

    // Simulate a transient write failure on the host swarm's log directory during sync_push_log.
    let host_log_dir = folder.join(format!(".{NAME}")).join("log");
    std::fs::set_permissions(&host_log_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let first = bridge.sync_push_log(&claim.token, &guest_key.id(), log.as_bytes());
    std::fs::set_permissions(&host_log_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(first.is_err(), "host emit must fail while host log dir is read-only");

    // Once the host log dir is writable again, retrying sync_once must bridge the 1 valid patch.
    let recovered = bridge.sync_once().unwrap();
    let alice = host.session_as("alice").unwrap();
    let host_patches = host.space_id("patches").unwrap();
    let (claims, _) = alice
        .query(&Filter { spaces: vec![host_patches], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(
        (recovered.room_to_host, recovered.rate_limited, claims.len()),
        (1, 0, 1),
        "transient host write failure must not burn patch quota and permanently drop the patch: {recovered:?}"
    );
}

#[test]
fn mid_pass_failure_then_restart_duplicates_already_emitted_host_task() {
    let (root, folder, state, host) = init_host("dup-task");
    let alice = host.session_as("alice").unwrap();
    let work = host.space_id("work").unwrap();

    let mut bridge =
        HostBridge::open_or_init(&folder, Some(state.clone()), "alice", ShareOptions::default())
            .unwrap();
    alice
        .emit(&work, "FIRST-TASK-INLINE", &[], &[], None, None)
        .unwrap();
    let long = format!("SECOND-TASK-BLOB {}", "B".repeat(5_000));
    let second = alice.emit(&work, long.as_str(), &[], &[], None, None).unwrap();
    let Body::Blob(b) = &second.body else {
        panic!("expected 5 KB body to be stored as a blob")
    };
    let blob_path = find_blob(&root, &b.blob).expect("host blob file");

    // Pass 1 emits FIRST-TASK-INLINE into the room, then fails reading SECOND-TASK-BLOB.
    std::fs::set_permissions(&blob_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let failed = bridge.sync_once();
    std::fs::set_permissions(&blob_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(failed.is_err(), "sync_once must fail on unreadable blob");

    // Restart HostBridge from disk (open_or_init) and sync again after the fault clears.
    let mut restarted =
        HostBridge::open_or_init(&folder, Some(state), "alice", ShareOptions::default()).unwrap();
    restarted.sync_once().unwrap();

    let room = Kernel::open_with(
        &restarted.room_dir,
        Setup { state: Some(restarted.room_state.clone()), ..Setup::default() },
    )
    .unwrap();
    let room_host = room.session_as("room-host").unwrap();
    let (tasks, _) = room_host
        .query(
            &Filter { spaces: vec![restarted.state.room_tasks_space.clone()], ..Filter::default() },
            &Cursor::default(),
            50,
        )
        .unwrap();
    let first_count = tasks
        .iter()
        .filter(|f| matches!(&f.event.body, Body::Text(t) if t == "FIRST-TASK-INLINE"))
        .count();
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(
        first_count, 1,
        "FIRST-TASK-INLINE must be mirrored once, not duplicated after mid-pass failure + restart"
    );
}

#[test]
fn mid_pass_failure_then_restart_duplicates_already_bridged_guest_patch() {
    let (root, folder, state, host) = init_host("dup-patch");
    let opts = ShareOptions {
        quotas: Quotas {
            max_patches_per_hour: 2,
            max_posts_per_hour: 5,
            max_blob_bytes: 64 * 1024,
        },
        ..ShareOptions::default()
    };
    let mut bridge =
        HostBridge::open_or_init(&folder, Some(state.clone()), "alice", opts.clone()).unwrap();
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
    let claim = bridge
        .claim_invite(&inv.invite_id, &inv.secret, Some("g"), Some(&guest_key.id()))
        .unwrap();
    let grant_id = find_room_write_grant(&bridge, &guest_key.id(), &bridge.state.room_patches_space);

    let big_patch = format!("diff --git a/p2.rs b/p2.rs\n+{}\n", "P".repeat(5_000));
    let hash = blob_id(big_patch.as_bytes());
    bridge
        .sync_put_blob(&claim.token, &hash, big_patch.as_bytes())
        .unwrap();
    let room_blob_path = find_blob(&bridge.room_dir, &hash).expect("room blob file");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let p1 = Event::sign(
        &guest_key,
        Draft {
            at: At(now, 0),
            via: Some(grant_id.clone()),
            space: bridge.state.room_patches_space.clone(),
            prev: None,
            refs: Vec::new(),
            tags: vec!["patch".into()],
            weight: None,
            verdict: None,
            body: Body::Text("diff --git a/p1.rs b/p1.rs\n+fn p1() {}\n".into()),
        },
    );
    let p2 = Event::sign(
        &guest_key,
        Draft {
            at: At(now + 1, 0),
            via: Some(grant_id),
            space: bridge.state.room_patches_space.clone(),
            prev: Some(p1.id.clone()),
            refs: Vec::new(),
            tags: vec!["patch".into()],
            weight: None,
            verdict: None,
            body: Body::Blob(BlobRef { blob: hash }),
        },
    );
    let log = format!(
        "{}\n{}\n",
        serde_json::to_string(&Line { event: p1, stamp: None }).unwrap(),
        serde_json::to_string(&Line { event: p2, stamp: None }).unwrap()
    );

    // Make p2's room blob temporarily unreadable: p1 bridges into host #patches, then p2 fails.
    std::fs::set_permissions(&room_blob_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let failed = bridge.sync_push_log(&claim.token, &guest_key.id(), log.as_bytes());
    std::fs::set_permissions(&room_blob_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(failed.is_err(), "sync must fail on unreadable room patch blob");

    // Restart HostBridge from disk and run sync_once after recovery.
    let mut restarted = HostBridge::open_or_init(&folder, Some(state), "alice", opts).unwrap();
    restarted.sync_once().unwrap();

    let alice = host.session_as("alice").unwrap();
    let host_patches = host.space_id("patches").unwrap();
    let (claims, _) = alice
        .query(&Filter { spaces: vec![host_patches], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();
    let p1_count = claims
        .iter()
        .filter(|f| matches!(&f.event.body, Body::Text(t) if t.contains("fn p1()")))
        .count();
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(
        (p1_count, claims.len()),
        (1, 2),
        "p1 must be bridged once and p2 must also arrive (not p1 twice pushing p2 out): p1_count={p1_count}, total_claims={}",
        claims.len()
    );
}
