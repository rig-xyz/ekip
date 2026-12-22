// State model of the share-rooms guest patch lifecycle in ekip/src/share.rs (HostBridge)
// coupled with the host gate (ekip/src/node.rs:863-869) and person admit (ekip/src/index.rs:1196-1198).
//
// Actors: two guests (g1, g2), host bridge, host gate, host person/admin.
// Items:  three patches (p1, p2, p3).
//
// States of a patch p:
//   absent -> queued -> waiting_blob -> blob_missing
//                    -> rate_limited
//                    -> dropped_revoked
//                    -> pending_gate -> admitted | refused
module share_patch_lifecycle {
  pure val GUESTS: Set[str] = Set("g1", "g2")
  pure val PATCHES: List[str] = ["p1", "p2", "p3"]
  pure val PATCH_SET: Set[str] = Set("p1", "p2", "p3")

  pure val MISSING_BLOB_MAX: int = 2
  pure val HOUR: int = 4
  pure val MAX_PATCHES_PER_HOUR: int = 1

  var now: int
  var revoked: Set[str]
  var nextSeq: int
  var cursorSeq: int

  var patchState: str -> str
  var patchAuthor: str -> str
  var patchSeq: str -> int
  var blobPresent: Set[str]
  var missingSince: str -> int
  var roomToHost: str -> str
  var guestPatches: Set[str]
  var hostBridgedCount: str -> int
  // Tags attached by HostBridge::sync_once when emitting to host #patches (share.rs:1114-1118)
  var hasUncheckedTags: Set[str]
  // Mechanical gate judgement recorded by the node key (judged WHERE by = self.own, gate.rs:261)
  var nodeJudgement: str -> str
  // Whether a passing mechanical check was attempted on this claim
  var checkPassed: Set[str]
  // Effective host event origin (events.origin: "outside" | "admitted", index.rs:1196-1198)
  var hostOrigin: str -> str
  // Verdict mirrored to room tasks (reported_verdicts, share.rs:1011-1034)
  var reportedVerdict: str -> str
  var roomVerdictCount: str -> int
  var patchTimes: str -> List[int]

  action init = all {
    now' = 0,
    revoked' = Set(),
    nextSeq' = 1,
    cursorSeq' = 0,
    patchState' = PATCH_SET.mapBy(_ => "absent"),
    patchAuthor' = PATCH_SET.mapBy(_ => ""),
    patchSeq' = PATCH_SET.mapBy(_ => 0),
    blobPresent' = Set(),
    missingSince' = PATCH_SET.mapBy(_ => -1),
    roomToHost' = PATCH_SET.mapBy(_ => ""),
    guestPatches' = Set(),
    hostBridgedCount' = PATCH_SET.mapBy(_ => 0),
    hasUncheckedTags' = Set(),
    nodeJudgement' = PATCH_SET.mapBy(_ => ""),
    checkPassed' = Set(),
    hostOrigin' = PATCH_SET.mapBy(_ => ""),
    reportedVerdict' = PATCH_SET.mapBy(_ => ""),
    roomVerdictCount' = PATCH_SET.mapBy(_ => 0),
    patchTimes' = GUESTS.mapBy(_ => []),
  }

  // HostBridge::host_claim_verdict (share.rs:714-726): checks host.judgement (node key)
  // BEFORE checking whether the host event has origin == Origin::Admitted.
  pure def hostClaimVerdict(nj: str -> str, ho: str -> str, p: str): str =
    if (nj.get(p) != "") {
      nj.get(p)
    } else if (ho.get(p) == "admitted") {
      "admitted"
    } else {
      ""
    }

  // HostBridge::mcp_status (share.rs:1351-1363).
  pure def observedStatus(
    gp: Set[str],
    nj: str -> str,
    ho: str -> str,
    r2h: str -> str,
    p: str
  ): str =
    if (gp.contains(p)) {
      val v = hostClaimVerdict(nj, ho, p)
      if (v != "") v else "pending_gate"
    } else if (r2h.get(p) == "rate-limited") {
      "rate_limited"
    } else if (r2h.get(p) == "blob-missing") {
      "blob_missing"
    } else {
      "queued"
    }

  // Active guest submits a patch into room `patches` (sync_push_log or mcp_submit_patch).
  action submitPatch(g: str, p: str, withBlob: bool): bool = all {
    not(revoked.contains(g)),
    patchState.get(p) == "absent",
    patchState' = patchState.set(p, "queued"),
    patchAuthor' = patchAuthor.set(p, g),
    patchSeq' = patchSeq.set(p, nextSeq),
    nextSeq' = nextSeq + 1,
    blobPresent' = if (withBlob) blobPresent.union(Set(p)) else blobPresent,
    now' = now,
    revoked' = revoked,
    cursorSeq' = cursorSeq,
    missingSince' = missingSince,
    roomToHost' = roomToHost,
    guestPatches' = guestPatches,
    hostBridgedCount' = hostBridgedCount,
    hasUncheckedTags' = hasUncheckedTags,
    nodeJudgement' = nodeJudgement,
    checkPassed' = checkPassed,
    hostOrigin' = hostOrigin,
    reportedVerdict' = reportedVerdict,
    roomVerdictCount' = roomVerdictCount,
    patchTimes' = patchTimes,
  }

  // Active guest uploads a patch's blob via sync_put_blob.
  action uploadBlob(g: str, p: str): bool = all {
    not(revoked.contains(g)),
    not(blobPresent.contains(p)),
    blobPresent' = blobPresent.union(Set(p)),
    now' = now,
    revoked' = revoked,
    nextSeq' = nextSeq,
    cursorSeq' = cursorSeq,
    patchState' = patchState,
    patchAuthor' = patchAuthor,
    patchSeq' = patchSeq,
    missingSince' = missingSince,
    roomToHost' = roomToHost,
    guestPatches' = guestPatches,
    hostBridgedCount' = hostBridgedCount,
    hasUncheckedTags' = hasUncheckedTags,
    nodeJudgement' = nodeJudgement,
    checkPassed' = checkPassed,
    hostOrigin' = hostOrigin,
    reportedVerdict' = reportedVerdict,
    roomVerdictCount' = roomVerdictCount,
    patchTimes' = patchTimes,
  }

  // Host admin appends guest to append-only revocations.txt (revoke / revoke_in_file).
  action revokeGuest(g: str): bool = all {
    not(revoked.contains(g)),
    revoked' = revoked.union(Set(g)),
    now' = now,
    nextSeq' = nextSeq,
    cursorSeq' = cursorSeq,
    patchState' = patchState,
    patchAuthor' = patchAuthor,
    patchSeq' = patchSeq,
    blobPresent' = blobPresent,
    missingSince' = missingSince,
    roomToHost' = roomToHost,
    guestPatches' = guestPatches,
    hostBridgedCount' = hostBridgedCount,
    hasUncheckedTags' = hasUncheckedTags,
    nodeJudgement' = nodeJudgement,
    checkPassed' = checkPassed,
    hostOrigin' = hostOrigin,
    reportedVerdict' = reportedVerdict,
    roomVerdictCount' = roomVerdictCount,
    patchTimes' = patchTimes,
  }

  // Wall clock advances.
  action tickTime: bool = all {
    now < 12,
    now' = now + 1,
    revoked' = revoked,
    nextSeq' = nextSeq,
    cursorSeq' = cursorSeq,
    patchState' = patchState,
    patchAuthor' = patchAuthor,
    patchSeq' = patchSeq,
    blobPresent' = blobPresent,
    missingSince' = missingSince,
    roomToHost' = roomToHost,
    guestPatches' = guestPatches,
    hostBridgedCount' = hostBridgedCount,
    hasUncheckedTags' = hasUncheckedTags,
    nodeJudgement' = nodeJudgement,
    checkPassed' = checkPassed,
    hostOrigin' = hostOrigin,
    reportedVerdict' = reportedVerdict,
    roomVerdictCount' = roomVerdictCount,
    patchTimes' = patchTimes,
  }

  // Host gate runs on a bridged claim (ekip/src/node.rs:863-869):
  // If unchecked_tags is non-empty, the node refuses immediately without running the check.
  // Otherwise, the check runs and records admitted (updating hostOrigin) or refused.
  action hostGateCheck(p: str, passes: bool): bool = {
    val outcome = if (hasUncheckedTags.contains(p)) "refused" else if (passes) "admitted" else "refused"
    all {
      guestPatches.contains(p),
      nodeJudgement.get(p) == "",
      nodeJudgement' = nodeJudgement.set(p, outcome),
      checkPassed' = if (passes) checkPassed.union(Set(p)) else checkPassed,
      hostOrigin' = if (outcome == "admitted") hostOrigin.set(p, "admitted") else hostOrigin,
      now' = now,
      revoked' = revoked,
      nextSeq' = nextSeq,
      cursorSeq' = cursorSeq,
      patchState' = patchState,
      patchAuthor' = patchAuthor,
      patchSeq' = patchSeq,
      blobPresent' = blobPresent,
      missingSince' = missingSince,
      roomToHost' = roomToHost,
      guestPatches' = guestPatches,
      hostBridgedCount' = hostBridgedCount,
      hasUncheckedTags' = hasUncheckedTags,
      reportedVerdict' = reportedVerdict,
      roomVerdictCount' = roomVerdictCount,
      patchTimes' = patchTimes,
    }
  }

  // Host person manually admits a bridged claim with --with-tags (kernel.rs:1438, index.rs:1196-1198).
  // Sets events.origin = 'admitted', tainted = 0 on the host even if the node gate refused it.
  action personAdmit(p: str): bool = all {
    guestPatches.contains(p),
    hostOrigin.get(p) != "admitted",
    hostOrigin' = hostOrigin.set(p, "admitted"),
    now' = now,
    revoked' = revoked,
    nextSeq' = nextSeq,
    cursorSeq' = cursorSeq,
    patchState' = patchState,
    patchAuthor' = patchAuthor,
    patchSeq' = patchSeq,
    blobPresent' = blobPresent,
    missingSince' = missingSince,
    roomToHost' = roomToHost,
    guestPatches' = guestPatches,
    hostBridgedCount' = hostBridgedCount,
    hasUncheckedTags' = hasUncheckedTags,
    nodeJudgement' = nodeJudgement,
    checkPassed' = checkPassed,
    reportedVerdict' = reportedVerdict,
    roomVerdictCount' = roomVerdictCount,
    patchTimes' = patchTimes,
  }

  type SyncAcc = {
    st: str -> str,
    ms: str -> int,
    r2h: str -> str,
    gp: Set[str],
    hb: str -> int,
    ut: Set[str],
    ho: str -> str,
    rv: str -> str,
    rvc: str -> int,
    pt: str -> List[int],
    missingAny: bool,
  }

  pure def stepVerdict(acc: SyncAcc, nj: str -> str, p: str): SyncAcc = {
    val v = hostClaimVerdict(nj, acc.ho, p)
    if (acc.gp.contains(p) and acc.rv.get(p) == "" and v != "") {
      {
        ...acc,
        st: acc.st.set(p, v),
        rv: acc.rv.set(p, v),
        rvc: acc.rvc.set(p, acc.rvc.get(p) + 1),
      }
    } else {
      acc
    }
  }

  pure def stepPatch(
    acc: SyncAcc,
    t: int,
    rev: Set[str],
    author: str -> str,
    blobs: Set[str],
    p: str
  ): SyncAcc =
    if (acc.r2h.get(p) != "") {
      acc
    } else if (rev.contains(author.get(p))) {
      {
        ...acc,
        ms: acc.ms.set(p, -1),
        st: acc.st.set(p, "dropped_revoked"),
      }
    } else if (not(blobs.contains(p))) {
      val firstSeen = if (acc.ms.get(p) >= 0) acc.ms.get(p) else t
      if (t - firstSeen >= MISSING_BLOB_MAX) {
        {
          ...acc,
          ms: acc.ms.set(p, -1),
          r2h: acc.r2h.set(p, "blob-missing"),
          rvc: acc.rvc.set(p, acc.rvc.get(p) + 1),
          st: acc.st.set(p, "blob_missing"),
        }
      } else {
        {
          ...acc,
          ms: acc.ms.set(p, firstSeen),
          st: acc.st.set(p, "waiting_blob"),
          missingAny: true,
        }
      }
    } else {
      val g = author.get(p)
      val cutoff = if (t >= HOUR) t - HOUR else 0
      val recent = acc.pt.get(g).select(ts => ts >= cutoff)
      if (recent.length() >= MAX_PATCHES_PER_HOUR) {
        {
          ...acc,
          ms: acc.ms.set(p, -1),
          r2h: acc.r2h.set(p, "rate-limited"),
          rvc: acc.rvc.set(p, acc.rvc.get(p) + 1),
          st: acc.st.set(p, "rate_limited"),
        }
      } else {
        // share.rs:1114-1122 emits bridged patch with tags ["guest-patch", "from:...", "room:..."]
        {
          ...acc,
          ms: acc.ms.set(p, -1),
          r2h: acc.r2h.set(p, "claim"),
          gp: acc.gp.union(Set(p)),
          hb: acc.hb.set(p, acc.hb.get(p) + 1),
          ut: acc.ut.union(Set(p)),
          ho: acc.ho.set(p, "outside"),
          pt: acc.pt.set(g, recent.append(t)),
          st: acc.st.set(p, "pending_gate"),
        }
      }
    }

  action syncOnce: bool = {
    val initAcc: SyncAcc = {
      st: patchState,
      ms: missingSince,
      r2h: roomToHost,
      gp: guestPatches,
      hb: hostBridgedCount,
      ut: hasUncheckedTags,
      ho: hostOrigin,
      rv: reportedVerdict,
      rvc: roomVerdictCount,
      pt: patchTimes,
      missingAny: false,
    }
    val afterVerdicts = PATCHES.foldl(initAcc, (acc, p) => stepVerdict(acc, nodeJudgement, p))
    val maxSeq = nextSeq - 1
    val afterPatches = range(cursorSeq + 1, maxSeq + 1).foldl(afterVerdicts, (acc, seq) =>
      PATCHES.foldl(acc, (a2, p) =>
        if (patchSeq.get(p) == seq) stepPatch(a2, now, revoked, patchAuthor, blobPresent, p) else a2
      )
    )
    all {
      patchState' = afterPatches.st,
      missingSince' = afterPatches.ms,
      roomToHost' = afterPatches.r2h,
      guestPatches' = afterPatches.gp,
      hostBridgedCount' = afterPatches.hb,
      hasUncheckedTags' = afterPatches.ut,
      hostOrigin' = afterPatches.ho,
      reportedVerdict' = afterPatches.rv,
      roomVerdictCount' = afterPatches.rvc,
      patchTimes' = afterPatches.pt,
      cursorSeq' = if (afterPatches.missingAny) cursorSeq else maxSeq,
      now' = now,
      revoked' = revoked,
      nextSeq' = nextSeq,
      patchAuthor' = patchAuthor,
      patchSeq' = patchSeq,
      blobPresent' = blobPresent,
      nodeJudgement' = nodeJudgement,
      checkPassed' = checkPassed,
    }
  }

  action step = any {
    nondet g = GUESTS.oneOf()
    nondet p = PATCH_SET.oneOf()
    nondet wb = Set(true, false).oneOf()
    submitPatch(g, p, wb),

    nondet g = GUESTS.oneOf()
    nondet p = PATCH_SET.oneOf()
    uploadBlob(g, p),

    nondet g = GUESTS.oneOf()
    revokeGuest(g),

    tickTime,

    nondet p = PATCH_SET.oneOf()
    nondet passes = Set(true, false).oneOf()
    hostGateCheck(p, passes),

    nondet p = PATCH_SET.oneOf()
    personAdmit(p),

    syncOnce,
  }

  // ---------------- Core bridge invariants (hold on 67e659a) ----------------

  val invNoDoubleBridge: bool =
    PATCH_SET.forall(p => hostBridgedCount.get(p) <= 1)

  val invSingleVerdict: bool =
    PATCH_SET.forall(p => roomVerdictCount.get(p) <= 1)

  val invTerminalExclusion: bool =
    PATCH_SET.forall(p => {
      val s = patchState.get(p)
      val notBridged = Set("absent", "queued", "waiting_blob", "blob_missing", "rate_limited", "dropped_revoked")
      val bridged = Set("pending_gate", "admitted", "refused")
      (notBridged.contains(s) implies (not(guestPatches.contains(p)) and hostBridgedCount.get(p) == 0)) and
      (bridged.contains(s) implies (guestPatches.contains(p) and hostBridgedCount.get(p) == 1 and roomToHost.get(p) == "claim")) and
      (s == "blob_missing" implies (roomToHost.get(p) == "blob-missing" and roomVerdictCount.get(p) == 1)) and
      (s == "rate_limited" implies (roomToHost.get(p) == "rate-limited" and roomVerdictCount.get(p) == 1)) and
      (s == "dropped_revoked" implies (revoked.contains(patchAuthor.get(p)) and missingSince.get(p) == -1))
    })

  val invCursorSafety: bool =
    PATCH_SET.forall(p =>
      (missingSince.get(p) >= 0 iff patchState.get(p) == "waiting_blob") and
      (patchState.get(p) == "waiting_blob" implies patchSeq.get(p) > cursorSeq)
    )

  val invQuotaRespected: bool =
    GUESTS.forall(g => {
      val cutoff = if (now >= HOUR) now - HOUR else 0
      patchTimes.get(g).select(ts => ts >= cutoff).length() <= MAX_PATCHES_PER_HOUR
    })

  val invCoreBridge: bool = all {
    invNoDoubleBridge,
    invSingleVerdict,
    invTerminalExclusion,
    invCursorSafety,
    invQuotaRespected,
  }

  // ---------------- Defect-catching invariants (FAIL on 67e659a) ----------------

  // A bridged patch whose body passes the host gate's check must be admitted by the gate,
  // never refused solely because HostBridge attached unchecked tags (share.rs:1114-1118 vs node.rs:863-869).
  val invPassingPatchAdmittedByGate: bool =
    PATCH_SET.forall(p =>
      checkPassed.contains(p) implies nodeJudgement.get(p) == "admitted"
    )

  // If a bridged claim is Origin::Admitted on the host (including via person sign-off after a gate refusal),
  // HostBridge::host_claim_verdict / mcp_status must report "admitted", never "refused" (share.rs:714-726).
  val invAdmittedNotReportedRefused: bool =
    PATCH_SET.forall(p =>
      (guestPatches.contains(p) and hostOrigin.get(p) == "admitted") implies
        observedStatus(guestPatches, nodeJudgement, hostOrigin, roomToHost, p) == "admitted"
    )

  val invAll: bool = all {
    invCoreBridge,
    invPassingPatchAdmittedByGate,
    invAdmittedNotReportedRefused,
  }
}
