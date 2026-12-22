//! Rules of the share-rooms area (`ekip/src/share.rs`) that had no test coverage:
//! 1. M5: host check refusal output is never forwarded back to the room unless `share_check_output` is opted in.
//! 2. Invite claim and token auth: wrong/empty secret, missing invite, `max_uses` cap, expired invite,
//!    revoked token, and forged bearer token are all refused.
//! 3. M4 Open-mode log sync & sync integrity: in Open mode `sync_heads` and `sync_get_log` hide other
//!    guests' writer logs and Open-mode notes never enter host `#work`; `sync_push_log` refuses other
//!    writers' logs and `sync_put_blob` refuses hash mismatches and oversized payloads.

use kernel::share::{HostBridge, InviteSpec, Quotas, ShareMode, ShareOptions};
use kernel::{Cursor, Filter, Identity, Kernel, Rule, Setup};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_swarm(tag: &str) -> (PathBuf, PathBuf, PathBuf, Kernel) {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("ekip-share-rules-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (folder, state) = (root.join("swarm"), root.join("state"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let k = Kernel::init_with(&folder, "ada", Setup { state: Some(state.clone()), ..Setup::default() }).unwrap();
    let me = k.session_as("ada").unwrap();
    for space in ["main", "work", "patches"] {
        me.create_space(space, Rule::Open, None).unwrap();
    }
    (root, folder, state, k)
}

fn make_invite(b: &mut HostBridge, mode: ShareMode, max_uses: Option<u64>) -> kernel::share::CreatedInvite {
    b.create_invite(InviteSpec {
        mode,
        label: "guest".into(),
        max_uses,
        expires_hours: 1,
        title: "t".into(),
        brief: "b".into(),
        repo_url: None,
    })
    .unwrap()
}

/// M5: host check refusal output (`why`) is never forwarded to the room unless `share_check_output` is true.
#[test]
fn host_check_refusal_output_is_hidden_unless_share_check_output_is_enabled() {
    for share_output in [false, true] {
        let tag = if share_output { "m5-on" } else { "m5-off" };
        let (root, folder, state, host) = temp_swarm(tag);
        let ada = host.session_as("ada").unwrap();
        let host_patches = host.space_id("patches").unwrap();
        ada.gate(&host_patches, "ci-check").unwrap();

        let opts = ShareOptions { share_check_output: share_output, ..ShareOptions::default() };
        let mut b = HostBridge::open_or_init(&folder, Some(state), "ada", opts).unwrap();
        let inv = make_invite(&mut b, ShareMode::Open, Some(2));
        let guest = b.claim_invite(&inv.invite_id, &inv.secret, Some("bob"), None).unwrap();

        let submitted = b.mcp_submit_patch(&guest.token, "diff --git a/x b/x\n+bad\n", None).unwrap();
        assert_eq!(submitted["status"], "pending_gate");

        let claims = host.claims().unwrap();
        assert_eq!(claims.len(), 1);
        let secret_why = "failed at /srv/internal/secret-repo/credentials.rs:42";
        host.judge(&claims[0], Err(secret_why.into())).unwrap();

        let report = b.sync_once().unwrap();
        assert_eq!(report.verdicts_reported, 1);

        let read = b.mcp_read(&guest.token, 20).unwrap().to_string();
        assert!(read.contains("refused"), "guest must see refusal verdict: {read}");
        if share_output {
            assert!(read.contains(secret_why), "opt-in share_check_output must forward why: {read}");
        } else {
            assert!(
                !read.contains("secret-repo") && !read.contains("credentials.rs"),
                "M5: default share_check_output=false must never forward check refusal output: {read}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Invite claim requires a valid, unrevoked, unexpired invite with remaining uses and the exact secret;
/// forged or revoked bearer tokens are rejected across MCP and sync endpoints.
#[test]
fn claim_requires_valid_secret_live_unexpired_invite_within_uses_and_valid_token() {
    let (root, folder, state, _k) = temp_swarm("claim-auth");
    let mut b = HostBridge::open_or_init(&folder, Some(state), "ada", ShareOptions::default()).unwrap();
    let inv = make_invite(&mut b, ShareMode::Open, Some(1));

    for wrong in ["", "nope", &inv.secret[..inv.secret.len() - 1]] {
        let e = b.claim_invite(&inv.invite_id, wrong, None, None).expect_err("wrong secret");
        assert!(e.to_string().contains("invalid invite secret"), "{e}");
    }
    assert!(b.claim_invite("inv_missing00", &inv.secret, None, None).is_err());

    let g = b.claim_invite(&inv.invite_id, &inv.secret, Some("alice"), None).unwrap();
    let spent = b.claim_invite(&inv.invite_id, &inv.secret, Some("bob"), None).expect_err("spent");
    assert!(spent.to_string().contains("maximum uses"), "{spent}");

    // Expired invite is refused even with uses remaining and the right secret.
    let exp = make_invite(&mut b, ShareMode::Open, Some(5));
    b.state.invites.get_mut(&exp.invite_id).unwrap().expires_at_ms = 1;
    let expired = b.claim_invite(&exp.invite_id, &exp.secret, Some("late"), None).expect_err("expired");
    assert!(expired.to_string().contains("expired"), "{expired}");

    // Revoked guest stops working on every endpoint; forged token is refused too.
    b.mcp_read(&g.token, 10).unwrap();
    b.revoke(&g.guest_id).unwrap();
    assert!(b.mcp_read(&g.token, 10).is_err());
    assert!(b.mcp_post(&g.token, "hi").is_err());
    assert!(b.sync_heads(&g.token).is_err());
    assert!(b.sync_get_blob(&g.token, &"0".repeat(64)).is_err());
    assert!(b.mcp_read("eksh_forged_token", 10).is_err());
    assert!(b.sync_heads("eksh_forged_token").is_err());

    let _ = std::fs::remove_dir_all(&root);
}

/// M4 Open-mode log sync isolation + sync writer-ownership and blob integrity checks.
#[test]
fn open_mode_hides_other_guests_logs_and_sync_enforces_writer_and_blob_hash() {
    let (root, folder, state, host) = temp_swarm("open-sync");
    let opts = ShareOptions {
        quotas: Quotas { max_blob_bytes: 128, ..Quotas::default() },
        ..ShareOptions::default()
    };
    let mut b = HostBridge::open_or_init(&folder, Some(state), "ada", opts).unwrap();
    let inv = make_invite(&mut b, ShareMode::Open, Some(5));
    let a = b.claim_invite(&inv.invite_id, &inv.secret, Some("a"), None).unwrap();
    let c = b.claim_invite(&inv.invite_id, &inv.secret, Some("c"), None).unwrap();

    b.mcp_post(&a.token, "private note from stranger a").unwrap();

    // M4: guest a reads its own log; guest c cannot see it in sync_heads, sync_get_log, or mcp_read.
    assert!(b.sync_get_log(&a.token, &a.pubkey).is_ok());
    let hidden = b.sync_get_log(&c.token, &a.pubkey).expect_err("hidden in Open mode");
    assert!(hidden.to_string().contains("not visible"), "{hidden}");
    let heads = b.sync_heads(&c.token).unwrap();
    assert!(heads["writers"].get(&a.pubkey).is_none(), "{heads}");
    assert!(!b.mcp_read(&c.token, 50).unwrap().to_string().contains("private note from stranger a"));

    // Open-mode guest notes never bridge into host #work.
    let ada = host.session_as("ada").unwrap();
    let work = host.space_id("work").unwrap();
    let (work_events, _) = ada
        .query(&Filter { spaces: vec![work], ..Filter::default() }, &Cursor::default(), 50)
        .unwrap();
    assert!(work_events.is_empty(), "Open-mode guest notes must not enter host #work: {work_events:?}");

    // Teammate mode still sees the note (isolation is Open-mode specific).
    let tm = make_invite(&mut b, ShareMode::Teammate, Some(2));
    let t = b.claim_invite(&tm.invite_id, &tm.secret, Some("t"), None).unwrap();
    assert!(b.mcp_read(&t.token, 50).unwrap().to_string().contains("private note from stranger a"));

    // Sync integrity: blob hash mismatch, oversized blob, and cross-writer log push are all refused.
    let mismatch = b.sync_put_blob(&a.token, &"1".repeat(64), b"wrong bytes").expect_err("hash mismatch");
    assert!(mismatch.to_string().contains("do not match"), "{mismatch}");
    let big = vec![b'x'; 256];
    let big_hash = kernel::event::blob_id(&big);
    let too_big = b.sync_put_blob(&a.token, &big_hash, &big).expect_err("oversized blob");
    assert!(too_big.to_string().contains("exceeds size quota"), "{too_big}");

    let other = Identity::generate().id();
    let cross = b.sync_push_log(&a.token, &other, b"").expect_err("cross-writer push");
    assert!(cross.to_string().contains("only push their own"), "{cross}");

    let _ = std::fs::remove_dir_all(&root);
}
