//! Repro: a teammate guest's post is counted twice against `max_posts_per_hour`: once by
//! `mcp_post` when it is written, and again by the bridge pass (`sync_once`, step 3b) when the
//! same note is copied into the host. With a quota of 2 posts an hour, the second post is refused.

use kernel::share::{HostBridge, InviteSpec, Quotas, ShareMode, ShareOptions};
use kernel::{Kernel, Rule, Setup};
use std::path::PathBuf;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ekip-repro-share-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn teammate_post_quota_counts_each_post_once() {
    let root = temp_root("post-quota");
    let folder = root.join("swarm");
    let state = root.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "alice", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let alice = k.session_as("alice").unwrap();
    alice.create_space("work", Rule::Open, None).unwrap();
    alice.create_space("patches", Rule::Open, None).unwrap();

    let opts = ShareOptions {
        quotas: Quotas { max_patches_per_hour: 5, max_posts_per_hour: 2, max_blob_bytes: 512 * 1024 },
        ..ShareOptions::default()
    };
    let mut bridge = HostBridge::open_or_init(&folder, Some(state), "alice", opts).unwrap();
    let inv = bridge
        .create_invite(InviteSpec {
            mode: ShareMode::Teammate,
            label: "carol".into(),
            max_uses: Some(1),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();
    let carol = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("carol"), None).unwrap();

    bridge.mcp_post(&carol.token, "first note").unwrap();
    let second = bridge.mcp_post(&carol.token, "second note");
    assert!(
        second.is_ok(),
        "a quota of 2 posts an hour must allow 2 posts; the second was refused: {:?}",
        second.err().map(|e| e.to_string())
    );
    let _ = std::fs::remove_dir_all(&root);
}
