//! The hourly post quota of a shared room counts each guest post once: a teammate guest gets
//! exactly `max_posts_per_hour` posts, every one of them reaches the host, and the next is refused.

use kernel::share::{HostBridge, InviteSpec, Quotas, ShareMode, ShareOptions};
use kernel::{Cursor, Filter, Kernel, Rule, Setup};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_root(tag: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ekip-share-quota-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bridge_with_guest(tag: &str, mode: ShareMode, posts: usize) -> (PathBuf, Kernel, HostBridge, String) {
    let root = temp_root(tag);
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "alice", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let alice = k.session_as("alice").unwrap();
    alice.create_space("work", Rule::Open, None).unwrap();
    alice.create_space("patches", Rule::Open, None).unwrap();
    let opts = ShareOptions {
        quotas: Quotas { max_patches_per_hour: 5, max_posts_per_hour: posts, max_blob_bytes: 512 * 1024 },
        ..ShareOptions::default()
    };
    let mut bridge = HostBridge::open_or_init(&folder, Some(state), "alice", opts).unwrap();
    let inv = bridge
        .create_invite(InviteSpec {
            mode,
            label: "carol".into(),
            max_uses: Some(1),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();
    let carol = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("carol"), None).unwrap();
    (root, k, bridge, carol.token)
}

fn guest_notes_in_host(k: &Kernel) -> Vec<String> {
    let work = k.space_id("work").unwrap();
    let (seen, _) = k
        .session_as("alice")
        .unwrap()
        .query(&Filter { spaces: vec![work], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();
    seen.into_iter()
        .filter(|f| f.event.tags.iter().any(|t| t == "guest-note"))
        .map(|f| match f.event.body {
            kernel::event::Body::Text(t) => t,
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn teammate_gets_exactly_the_post_quota_and_every_post_reaches_the_host() {
    let (root, k, mut bridge, token) = bridge_with_guest("teammate", ShareMode::Teammate, 2);
    bridge.mcp_post(&token, "first note").unwrap();
    bridge.mcp_post(&token, "second note").unwrap();
    let third = bridge.mcp_post(&token, "third note");
    let err = third.expect_err("a quota of 2 posts an hour must refuse the third").to_string();
    assert!(err.contains("rate limit reached"), "{err}");
    // More passes must not count the bridged posts again or drop any of them.
    bridge.sync_once().unwrap();
    bridge.sync_once().unwrap();
    let notes = guest_notes_in_host(&k);
    assert_eq!(notes, vec!["first note".to_string(), "second note".to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn teammate_with_quota_of_one_still_gets_its_one_post_into_the_host() {
    let (root, k, mut bridge, token) = bridge_with_guest("one", ShareMode::Teammate, 1);
    bridge.mcp_post(&token, "only note").unwrap();
    assert!(bridge.mcp_post(&token, "one too many").is_err());
    bridge.sync_once().unwrap();
    assert_eq!(guest_notes_in_host(&k), vec!["only note".to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn open_guest_post_quota_is_still_enforced() {
    let (root, _k, mut bridge, token) = bridge_with_guest("open", ShareMode::Open, 2);
    bridge.mcp_post(&token, "first").unwrap();
    bridge.mcp_post(&token, "second").unwrap();
    assert!(bridge.mcp_post(&token, "third").is_err(), "an open guest's third post must be refused");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn post_at_blob_size_limit_is_allowed_and_one_byte_over_is_refused() {
    let (root, _k, mut bridge, token) = bridge_with_guest("blob-boundary", ShareMode::Open, 3);
    let limit = 512 * 1024;
    bridge.mcp_post(&token, &"x".repeat(limit)).unwrap();
    let err = bridge.mcp_post(&token, &"x".repeat(limit + 1)).unwrap_err().to_string();
    assert!(err.contains("payload too large"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_patch_note_counts_once_against_the_post_quota() {
    let (root, k, mut bridge, token) = bridge_with_guest("patchnote", ShareMode::Teammate, 2);
    bridge.mcp_submit_patch(&token, "diff --git a/x b/x\n+x\n", Some("see this")).unwrap();
    // One post left after the patch's note: this one goes in, the next is refused.
    bridge.mcp_post(&token, "after the patch").unwrap();
    assert!(bridge.mcp_post(&token, "one too many").is_err());
    bridge.sync_once().unwrap();
    let notes = guest_notes_in_host(&k);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].contains("see this"), "{notes:?}");
    assert_eq!(notes[1], "after the patch");
    let _ = std::fs::remove_dir_all(&root);
}
