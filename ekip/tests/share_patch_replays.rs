//! Replays of the two state-model counterexamples from `ekip/models/share_patch_lifecycle.qnt`
//! against the real `HostBridge` and real `Node` gate check.
//!
//! Both tests failed on commit 67e659a8, before the fix:
//! 1. `bridged_guest_patch_passes_host_mechanical_gate` (`invPassingPatchAdmittedByGate`):
//!    `HostBridge::sync_once` (`ekip/src/share.rs:1114-1122`) attaches three non-mention tags
//!    (`guest-patch`, `from:<name>`, `room:<id>`) to every claim bridged into `#patches`, so
//!    `Node` (`ekip/src/node.rs:863-869`, S5P2-F3) unconditionally refuses every bridged guest
//!    patch before running the gate check ("tags are not checked"). The `admitted` state is
//!    unreachable through any mechanical gate on `#patches`.
//! 2. `person_admit_after_gate_refusal_reports_admitted_not_refused` (`invAdmittedNotReportedRefused`):
//!    When a person overrides a gate refusal via `Session::admit(&claim_id, true)`, the host
//!    kernel sets `events.origin = 'admitted', tainted = 0` (`ekip/src/index.rs:1196-1198`), but
//!    `HostBridge::host_claim_verdict` (`ekip/src/share.rs:714-726`) checks `host.judgement`
//!    (the node's earlier refusal) before `found.origin == Origin::Admitted`, so `sync_once` and
//!    `mcp_status` still report `"refused"` for an admitted claim.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::gate::Check;
use kernel::share::{HostBridge, InviteSpec, ShareMode, ShareOptions};
use kernel::{Item, Origin, Rule};
use std::collections::BTreeMap;
use world::*;

fn settle(w: &mut World, claims: &[&str]) {
    for _ in 0..400 {
        w.tick();
        if claims.iter().all(|c| w.node.k.judgement(c).unwrap().is_some()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("claims not judged in time: {:?}", w.node.notes);
}

fn setup_gated_host(name: &str) -> (World, HostBridge, String) {
    let w = world(name);
    let checks = BTreeMap::from([(
        "has-pass".to_string(),
        Check {
            argv: vec!["/usr/bin/grep".into(), "-q".into(), "PASS".into(), "claim".into()],
            read: vec![],
            ms: None,
            output: false,
            project: None,
            scored: false,
        },
    )]);
    kernel::gate::set_checks(&w.node.k.store, &checks).unwrap();
    let _work = w.ada().create_space("work", Rule::Open, None).unwrap();
    let patches = w.ada().create_space("patches", Rule::Open, None).unwrap();
    w.ada().gate(&patches, "has-pass").unwrap();

    let mut bridge = HostBridge::open_or_init(
        &w.dir,
        Some(w.node.k.store.state.clone()),
        "ada",
        ShareOptions { share_check_output: true, ..ShareOptions::default() },
    )
    .unwrap();
    let inv = bridge
        .create_invite(InviteSpec {
            mode: ShareMode::Open,
            label: "guest".into(),
            max_uses: Some(1),
            expires_hours: 1,
            title: "t".into(),
            brief: "b".into(),
            repo_url: None,
        })
        .unwrap();
    let claim = bridge.claim_invite(&inv.invite_id, &inv.secret, Some("bob"), None).unwrap();
    (w, bridge, claim.token)
}

#[test]
fn bridged_guest_patch_passes_host_mechanical_gate() {
    let (mut w, mut bridge, token) = setup_gated_host("repro-share-gate-tags");

    // Trace from invPassingPatchAdmittedByGate:
    //   submitPatch(g1, p1, true) -> syncOnce -> hostGateCheck(p1, passes=true) -> syncOnce
    let submitted = bridge
        .mcp_submit_patch(&token, "diff --git a/x.rs b/x.rs\n+// PASS\n", None)
        .unwrap();
    assert_eq!(submitted["status"], "pending_gate", "{submitted}");
    let patch_id = submitted["patch_id"].as_str().unwrap().to_string();
    let host_claim_id = bridge.state.guest_patches.get(&patch_id).unwrap().clone();

    // Let the real host node run the mechanical gate check on `#patches`.
    settle(&mut w, &[&host_claim_id]);

    let judgement = w.node.k.judgement(&host_claim_id).unwrap();
    assert_eq!(
        judgement,
        Some((true, None)),
        "a guest patch whose body satisfies the host gate check must be admitted, not refused: {judgement:?}"
    );

    let Item::Event(found) = w.ada().fetch(&host_claim_id).unwrap() else { panic!("missing claim") };
    assert_eq!(found.origin, Origin::Admitted);
    assert!(!found.tainted);

    bridge.sync_once().unwrap();
    let status = bridge.mcp_status(&token, Some(&patch_id)).unwrap();
    assert_eq!(status["patches"][0]["status"], "admitted", "{status}");
}

#[test]
fn person_admit_after_gate_refusal_reports_admitted_not_refused() {
    let (mut w, mut bridge, token) = setup_gated_host("repro-share-person-admit");

    // Trace from invAdmittedNotReportedRefused:
    //   submitPatch(g1, p1, true) -> syncOnce -> hostGateCheck(p1, passes=false)
    //   -> personAdmit(p1) -> syncOnce / mcp_status
    let submitted = bridge
        .mcp_submit_patch(&token, "diff --git a/x.rs b/x.rs\n+// needs person review\n", None)
        .unwrap();
    assert_eq!(submitted["status"], "pending_gate", "{submitted}");
    let patch_id = submitted["patch_id"].as_str().unwrap().to_string();
    let host_claim_id = bridge.state.guest_patches.get(&patch_id).unwrap().clone();

    // Host gate refuses the claim.
    settle(&mut w, &[&host_claim_id]);
    assert!(matches!(w.node.k.judgement(&host_claim_id).unwrap(), Some((false, _))));

    // Host person reviews and explicitly admits the claim with tags checked.
    w.ada().admit(&host_claim_id, true).unwrap();
    let Item::Event(found) = w.ada().fetch(&host_claim_id).unwrap() else { panic!("missing claim") };
    assert_eq!(found.origin, Origin::Admitted, "host kernel marks person-admitted claim Origin::Admitted");
    assert!(!found.tainted, "host kernel clears taint on person-admitted claim");

    // Bridge sync and room_status must reflect the claim's admitted status, not the superseded refusal.
    bridge.sync_once().unwrap();
    let status = bridge.mcp_status(&token, Some(&patch_id)).unwrap();
    assert_eq!(
        status["patches"][0]["status"], "admitted",
        "mcp_status reported stale refusal for an Origin::Admitted host claim: {status}"
    );

    let room_read = bridge.mcp_read(&token, 50).unwrap();
    let verdicts: Vec<&serde_json::Value> = room_read["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| {
            it["tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x == &format!("for:{patch_id}")))
        })
        .collect();
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert!(
        verdicts[0]["tags"].as_array().unwrap().iter().any(|t| t == "admitted"),
        "room verdict reported refused for an Origin::Admitted claim: {:?}",
        verdicts[0]
    );
}
