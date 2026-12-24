#!/usr/bin/env python3
"""Per-shape checks called by conform.py for index teams with shape-specific invariants.

Currently covers:
  - reviewer:  builder and reviewer on different harnesses; reviewer wakes only after
               builder posts; reviewer's verdict points at that post.
  - hillclimb: a goal with a baseline, a scoreboard, at least one scored attempt,
               and a stop on target, plateau, or the attempt limit.
  - quality:   its own lead; swarm's orchestrator untouched (seed and grants); command
               watch and subscription fire on trigger; confirmed defect still offered
               after a later run says "holds"; after stop, watch no longer runs.
  - build:     four roles; work passes coordinator, implementer, verifier, reviewer in
               order; verifier adds a check and does not write the change; reviewer's
               verdict names the implementer's exact commit; implementer does not write
               to what the verifier wrote.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import monitors  # noqa: E402


def _parse_json(body: Any) -> dict[str, Any] | None:
    if isinstance(body, str) and body.strip().startswith("{"):
        try:
            d = json.loads(body)
            if isinstance(d, dict):
                return d
        except ValueError:
            pass
    return None


def _role_agents(tr: monitors.Trace, team: str, role_hint: str) -> list[dict[str, Any]]:
    """Return agent events belonging to `team` whose local label matches or contains `role_hint`."""
    exact: list[dict[str, Any]] = []
    partial: list[dict[str, Any]] = []
    prefix_dot = team.lower() + "."
    prefix_dash = team.lower() + "-"
    for aid in tr.team_agents.get(team, []):
        ae = tr.agents[aid]
        lbl = (ae["op"].get("label") or "").lower()
        if lbl.startswith(prefix_dot):
            local = lbl[len(prefix_dot):]
        elif lbl.startswith(prefix_dash):
            local = lbl[len(prefix_dash):]
        else:
            local = lbl
        if local == role_hint:
            exact.append(ae)
        elif role_hint in local:
            partial.append(ae)
    return exact or partial


def check_reviewer(tr: monitors.Trace, team: str = "reviewer") -> list[str]:
    """Verify the `reviewer` team shape in a swarm log."""
    findings: list[str] = []
    builders = _role_agents(tr, team, "builder")
    reviewers = _role_agents(tr, team, "reviewer")
    if not builders:
        findings.append(f"reviewer shape: no builder agent found for team '{team}'")
    if not reviewers:
        findings.append(f"reviewer shape: no reviewer agent found for team '{team}'")
    if findings:
        return findings

    builder = builders[0]
    reviewer = reviewers[0]
    b_body = builder["op"].get("body")
    r_body = reviewer["op"].get("body")
    if not b_body or not r_body or b_body == r_body:
        findings.append(
            f"reviewer shape: builder ({b_body!r}) and reviewer ({r_body!r}) must run on different harnesses"
        )

    b_key = builder["op"]["key"]
    r_key = reviewer["op"]["key"]
    b_posts = [e for e in tr.events if e["by"] == b_key and e.get("in") != "kernel"]
    if not b_posts:
        findings.append("reviewer shape: builder posted nothing")
        return findings

    first_b_post_t = min(e["t"] for e in b_posts)
    b_post_ids = {e["id"] for e in b_posts}

    r_wakes = [w for w in tr.wakes.values() if w["op"]["agent"] == reviewer["id"]]
    if not r_wakes:
        findings.append("reviewer shape: reviewer never woke")
        return findings

    early_wakes = [w for w in r_wakes if w["t"] <= first_b_post_t]
    if early_wakes:
        findings.append(
            f"reviewer shape: reviewer woke before builder posted (wake {early_wakes[0]['id'][:8]})"
        )

    r_posts = [e for e in tr.events if e["by"] == r_key and e.get("in") != "kernel"]
    verdict_posts = [
        e
        for e in r_posts
        if (
            e.get("verdict") is not None
            or "verdict" in (e.get("tags") or [])
            or "review" in (e.get("tags") or [])
            or (_parse_json(e.get("body")) or {}).get("verdict") is not None
        )
    ]
    if not verdict_posts:
        findings.append("reviewer shape: reviewer posted no verdict")
        return findings

    points_at_builder = any(
        any(ref in b_post_ids for ref in (vp.get("refs") or []))
        for vp in verdict_posts
    )
    if not points_at_builder:
        findings.append("reviewer shape: reviewer verdict does not reference any builder post in refs")

    return findings


def check_hillclimb(tr: monitors.Trace, team: str = "hillclimb") -> list[str]:
    """Verify the `hillclimb` team shape in a swarm log."""
    findings: list[str] = []
    team_space_ids = set(tr.team_spaces.get(team, []))
    team_keys = {k for k, t in tr.key_team.items() if t == team}

    relevant = [
        e
        for e in tr.events
        if e.get("in") != "kernel" and (e.get("in") in team_space_ids or e["by"] in team_keys)
    ]
    if not relevant:
        return [f"hillclimb shape: no events found for team '{team}'"]

    has_goal_baseline = False
    has_scoreboard = False
    scored_attempts: list[dict[str, Any]] = []
    stop_events: list[dict[str, Any]] = []
    valid_stop_reasons = {"target", "plateau", "limit", "attempt_limit", "max_attempts"}

    for e in relevant:
        tags = {t.lower() for t in (e.get("tags") or [])}
        data = _parse_json(e.get("body")) or {}
        body_lower = e.get("body", "").lower() if isinstance(e.get("body"), str) else ""

        if (
            ("goal" in tags and ("baseline" in tags or "baseline" in data))
            or ("goal" in data and "baseline" in data)
            or ("baseline" in tags and "goal" in body_lower)
            or (data.get("kind") == "goal" and "baseline" in data)
        ):
            has_goal_baseline = True

        if (
            "scoreboard" in tags
            or "scoreboard" in data
            or data.get("kind") == "scoreboard"
            or ("best" in data and "scores" in data)
        ):
            has_scoreboard = True

        is_attempt = (
            ("attempt" in tags and ("score" in tags or "scored" in tags or "score" in data))
            or (data.get("kind") == "attempt" and isinstance(data.get("score"), (int, float)))
            or ("attempt" in data and isinstance(data.get("score"), (int, float)))
        )
        if is_attempt:
            scored_attempts.append(e)

        reason = str(data.get("stop_reason") or data.get("reason") or data.get("stop") or "").lower()
        if (
            ("stop" in tags or "done" in tags or data.get("kind") == "stop" or data.get("stopped") is True)
            and (
                reason in valid_stop_reasons
                or any(r in reason for r in ("target", "plateau", "stalled", "limit", "max_attempts"))
                or any(r in tags for r in ("target", "plateau", "limit", "attempt-limit", "max-attempts"))
                or any(r in body_lower for r in ("target", "plateau", "stalled", "attempt limit", "max_attempts"))
            )
        ):
            stop_events.append(e)

    if not has_goal_baseline:
        findings.append("hillclimb shape: missing goal with a baseline")
    if not has_scoreboard:
        findings.append("hillclimb shape: missing scoreboard")
    if not scored_attempts:
        findings.append("hillclimb shape: missing at least one scored attempt")
    if not stop_events:
        findings.append("hillclimb shape: missing stop on target, plateau, or attempt limit")
    elif scored_attempts:
        stop_t = min(e["t"] for e in stop_events)
        late = [a for a in scored_attempts if a["t"] > stop_t]
        if late:
            findings.append(f"hillclimb shape: {len(late)} scored attempt(s) posted after stop")

    return findings


SHA40 = re.compile(r"\b[0-9a-f]{40}\b")


def check_quality(tr: monitors.Trace, team: str = "quality") -> list[str]:
    """Verify the `quality` team shape in a swarm log."""
    findings: list[str] = []

    # 1. Its own lead, distinct from the swarm's orchestrator
    leads = _role_agents(tr, team, "lead")
    if not leads:
        return [f"quality shape: no lead agent found for team '{team}'"]
    lead_keys = {a["op"]["key"] for a in leads}
    lead_ids = {a["id"] for a in leads}

    # 2. Swarm's orchestrator untouched by the add (seed and grants)
    orchs = [a for a in tr.agents.values() if (a["op"].get("label") or "").lower() == "orchestrator"]
    first_team_t = min(
        [a["t"] for a in leads]
        + [tr.spaces[sid]["t"] for sid in tr.team_spaces.get(team, []) if sid in tr.spaces]
    )
    if orchs:
        orch_keys = {o["op"]["key"] for o in orchs}
        if len(orchs) > 1:
            seeds = {o["op"].get("seed") for o in orchs}
            if len(seeds) > 1 or any(o["t"] >= first_team_t for o in orchs[1:]):
                findings.append("quality shape: swarm orchestrator was recreated or its seed changed after team add")
        late_orch_grants = [
            e
            for e in tr.events
            if e["op"]
            and e["op"].get("op") == "grant"
            and e["op"].get("to") in orch_keys
            and e["t"] >= first_team_t
        ]
        if late_orch_grants:
            findings.append(
                f"quality shape: swarm orchestrator received {len(late_orch_grants)} grant(s) at/after team add"
            )
        if orch_keys & lead_keys:
            findings.append("quality shape: quality lead shares key with swarm orchestrator")

    # 3. Command watch and lead subscription fire on a trigger
    grid_ids = [
        sid
        for sid in tr.team_spaces.get(team, [])
        if tr.spaces[sid]["op"].get("name", "").endswith(".grid")
    ]
    changes_ids = [
        sid
        for sid in tr.team_spaces.get(team, [])
        if tr.spaces[sid]["op"].get("name", "").endswith(".changes")
    ]
    desk_ids = [
        sid
        for sid in tr.team_spaces.get(team, [])
        if tr.spaces[sid]["op"].get("name", "").endswith(".desk")
    ]

    cmd_events = [
        e for e in tr.events if e.get("in") in grid_ids and "cmd" in (e.get("tags") or [])
    ]
    if not cmd_events:
        findings.append("quality shape: command watch never fired (no `cmd` event in quality.grid)")
        return findings

    first_cmd_t = min(e["t"] for e in cmd_events)
    lead_wakes = [w for w in tr.wakes.values() if w["op"]["agent"] in lead_ids]
    if not lead_wakes:
        findings.append("quality shape: quality lead never woke")
        return findings
    if min(w["t"] for w in lead_wakes) <= first_cmd_t:
        findings.append("quality shape: quality lead woke before its command watch fired")

    # 4. A confirmed defect is still offered after a later run says "holds"
    claim_events: dict[str, dict[str, Any]] = {}
    holds_change_ids: set[str] = set()
    for e in tr.events:
        if e.get("in") in changes_ids and "change" in (e.get("tags") or []):
            data = _parse_json(e.get("body")) or {}
            if data.get("stage") == "claim":
                claim_events[e["id"]] = data
            elif data.get("stage") == "test":
                holds_change_ids.add(e["id"])

    confirmed_claims: list[tuple[str, int, str]] = []
    holds_t: list[int] = []
    for e in tr.events:
        if e.get("in") in desk_ids and "validation" in (e.get("tags") or []):
            data = _parse_json(e.get("body")) or {}
            req = data.get("request")
            if req in claim_events and data.get("reproduction") == "reproduced" and data.get("diagnosis") == "supported":
                confirmed_claims.append((req, e["t"], str(claim_events[req].get("revision") or "")))
            if req in holds_change_ids and data.get("reproduction") == "passed":
                holds_t.append(e["t"])
        if e.get("in") in grid_ids and "cell" in (e.get("tags") or []):
            data = _parse_json(e.get("body")) or {}
            if data.get("result") == "nothing":
                holds_t.append(e["t"])

    if not confirmed_claims:
        findings.append("quality shape: no independently reproduced defect (`stage=claim` + `reproduction=reproduced`)")
    if not holds_t:
        findings.append("quality shape: no later 'holds' run (`stage=test` passed or `cell` nothing)")
    if confirmed_claims and holds_t:
        claim_id, claim_val_t, claim_rev = confirmed_claims[0]
        latest_holds_t = max(holds_t)
        pulses_after = []
        for ce in cmd_events:
            if ce["t"] <= max(claim_val_t, latest_holds_t):
                continue
            outer = _parse_json(ce.get("body")) or {}
            pulse = _parse_json(outer.get("output")) or {}
            if pulse.get("pulse") == 1:
                pulses_after.append(pulse)
        if not pulses_after:
            findings.append("quality shape: no pulse `cmd` event fired after the confirmed defect and 'holds' run")
        else:
            still_offered = any(
                any(
                    item.get("why") == "fix"
                    and item.get("event") == claim_id
                    and (not claim_rev or item.get("commit") == claim_rev)
                    for item in (p.get("next") or [])
                )
                for p in pulses_after
            )
            if not still_offered:
                findings.append(
                    f"quality shape: confirmed defect {claim_id[:8]} was not offered (`why=fix`) after later 'holds' run"
                )

    # 5. After `team stop`, its watch no longer runs
    stop_windows: list[tuple[int, int | None]] = []
    # A team stop window starts when all live leads at that point are undone, and ends on a later lead creation.
    lead_events_sorted = sorted(leads, key=lambda a: a["t"])
    for idx, le in enumerate(lead_events_sorted):
        ut = tr.undone_at.get(le["id"])
        if ut is not None:
            next_t = lead_events_sorted[idx + 1]["t"] if idx + 1 < len(lead_events_sorted) else None
            stop_windows.append((ut, next_t))
    for ut, next_t in stop_windows:
        leaked = [
            ce
            for ce in cmd_events
            if ce["t"] > ut and (next_t is None or ce["t"] < next_t)
        ]
        if leaked:
            findings.append(
                f"quality shape: command watch fired {len(leaked)} time(s) after team stop (e.g. {leaked[0]['id'][:8]})"
            )

    return findings


def check_build(tr: monitors.Trace, team: str = "build") -> list[str]:
    """Verify the `build` team shape in a swarm log."""
    findings: list[str] = []
    roles: dict[str, list[dict[str, Any]]] = {}
    for role in ("coordinator", "implementer", "verifier", "reviewer"):
        found = _role_agents(tr, team, role)
        if not found:
            findings.append(f"build shape: missing role '{role}' for team '{team}'")
        else:
            roles[role] = found
    if findings:
        return findings

    keys = {role: {a["op"]["key"] for a in ags} for role, ags in roles.items()}
    desk_ids = set(tr.team_spaces.get(team, []))
    desk_events = [e for e in tr.events if e.get("in") in desk_ids]

    briefs = [e for e in desk_events if "brief" in (e.get("tags") or []) and e["by"] in keys["coordinator"]]
    changes = [e for e in desk_events if "change" in (e.get("tags") or []) and e["by"] in keys["implementer"]]
    checks = [e for e in desk_events if "check" in (e.get("tags") or []) and e["by"] in keys["verifier"]]
    checked = [e for e in desk_events if "checked" in (e.get("tags") or []) and e["by"] in keys["verifier"]]
    verdicts = [e for e in desk_events if "verdict" in (e.get("tags") or []) and e["by"] in keys["reviewer"]]

    if not briefs:
        findings.append("build shape: coordinator posted no `brief`")
    if not changes:
        findings.append("build shape: implementer posted no `change`")
    if not checks:
        findings.append("build shape: verifier posted no `check`")
    if not checked:
        findings.append("build shape: verifier posted no `checked`")
    if not verdicts:
        findings.append("build shape: reviewer posted no `verdict`")
    if findings:
        return findings

    # 1. Order: coordinator (brief) -> implementer (change) -> verifier (checked) -> reviewer (verdict)
    order_seq = [
        ("coordinator/brief", briefs[0]),
        ("implementer/change", changes[0]),
        ("verifier/checked", checked[0]),
        ("reviewer/verdict", verdicts[0]),
    ]
    event_index = {e["id"]: i for i, e in enumerate(tr.events)}
    for (n1, e1), (n2, e2) in zip(order_seq, order_seq[1:]):
        if event_index[e1["id"]] >= event_index[e2["id"]]:
            findings.append(f"build shape: wrong handoff order: {n2} appeared before {n1}")

    # 2. Verifier does not write the change; implementer does not write to what the verifier wrote
    verifier_wrote_change = [
        e for e in desk_events if "change" in (e.get("tags") or []) and e["by"] in keys["verifier"]
    ]
    if verifier_wrote_change:
        findings.append("build shape: verifier posted a `change` event (verifier must not write the change)")
    impl_wrote_check = [
        e for e in desk_events if ("check" in (e.get("tags") or []) or "checked" in (e.get("tags") or [])) and e["by"] in keys["implementer"]
    ]
    if impl_wrote_check:
        findings.append("build shape: implementer posted a `check`/`checked` event")

    change_data = _parse_json(changes[0].get("body")) or {}
    check_data = _parse_json(checks[0].get("body")) or {}
    impl_files = set(change_data.get("files") or [])
    check_files = set(check_data.get("files") or [])
    overlap = impl_files & check_files
    if overlap:
        findings.append(f"build shape: implementer wrote to verifier's check file(s): {sorted(overlap)}")

    # 3. Reviewer's verdict names the implementer's exact commit and refs change & checked
    change_body = str(changes[0].get("body") or "")
    impl_commit = change_data.get("commit")
    if not impl_commit:
        m = SHA40.search(change_body)
        impl_commit = m.group(0) if m else None
    if not impl_commit or not SHA40.fullmatch(str(impl_commit)):
        findings.append("build shape: implementer `change` does not name a 40-char commit SHA")
    else:
        verdict_body = str(verdicts[0].get("body") or "")
        if impl_commit not in verdict_body:
            findings.append(f"build shape: reviewer verdict does not name implementer's exact commit {impl_commit}")

    v_refs = set(verdicts[0].get("refs") or [])
    if changes[0]["id"] not in v_refs:
        findings.append("build shape: reviewer verdict does not reference implementer's `change` post")
    if checked[0]["id"] not in v_refs:
        findings.append("build shape: reviewer verdict does not reference verifier's `checked` post")

    return findings


def check_fanout(tr: monitors.Trace, team: str = "fanout") -> list[str]:
    """Verify the `fanout` team shape: lead starts >=2 helpers, wakes once after all report, posts one synthesis."""
    findings: list[str] = []
    leads = _role_agents(tr, team, "lead")
    if not leads:
        return [f"fanout shape: no lead agent found for team '{team}'"]

    ev_idx = {e["id"]: i for i, e in enumerate(tr.events)}
    # Scope to the first lead instance that spawned helpers (conform.py stops and re-adds).
    lead = None
    helpers: list[dict[str, Any]] = []
    for cand in sorted(leads, key=lambda a: ev_idx[a["id"]]):
        spawned = [a for a in tr.agents.values() if a["by"] == cand["op"]["key"]]
        if spawned:
            lead = cand
            helpers = spawned
            break
    if lead is None:
        return [f"fanout shape: lead started 0 helpers (need at least 2)"]
    if len(helpers) < 2:
        findings.append(f"fanout shape: lead started {len(helpers)} helper(s), need at least 2")
        return findings

    lead_id = lead["id"]
    lead_key = lead["op"]["key"]
    helper_keys = {h["op"]["key"] for h in helpers}
    desk_ids = set(tr.team_spaces.get(team, []))
    main_ids = tr.main_space_ids()

    parts = [
        e
        for e in tr.events
        if e.get("in") in desk_ids and "part" in (e.get("tags") or []) and e["by"] in helper_keys
    ]
    missing_helpers = helper_keys - {p["by"] for p in parts}
    if missing_helpers:
        findings.append(f"fanout shape: {len(missing_helpers)} helper(s) never posted a `part`")
        return findings

    first_spawn_idx = min(ev_idx[h["id"]] for h in helpers)
    last_part_idx = max(ev_idx[p["id"]] for p in parts)
    undo_t = tr.undone_at.get(lead_id)

    wakes_after_spawn = [
        w
        for w in tr.wakes.values()
        if w["op"]["agent"] == lead_id
        and ev_idx[w["id"]] > first_spawn_idx
        and (undo_t is None or w["t"] <= undo_t)
    ]
    if len(wakes_after_spawn) != 1:
        findings.append(
            f"fanout shape: lead woke {len(wakes_after_spawn)} time(s) after spawning helpers (expected 1)"
        )
    else:
        wake_idx = ev_idx[wakes_after_spawn[0]["id"]]
        if wake_idx <= last_part_idx:
            findings.append("fanout shape: lead woke before every helper had reported its `part`")

    synths = [
        e
        for e in tr.events
        if e.get("in") in main_ids and e["by"] == lead_key and "synthesis" in (e.get("tags") or [])
    ]
    if len(synths) != 1:
        findings.append(f"fanout shape: expected 1 `synthesis` in #main by lead, found {len(synths)}")
    else:
        s = synths[0]
        if ev_idx[s["id"]] <= last_part_idx:
            findings.append("fanout shape: synthesis was posted before every helper reported")
        s_refs = set(s.get("refs") or [])
        part_ids = {p["id"] for p in parts}
        if not part_ids.issubset(s_refs):
            findings.append("fanout shape: synthesis refs do not include every helper's `part` post")

    return findings


def check_mesh(tr: monitors.Trace, team: str = "mesh") -> list[str]:
    """Verify the `mesh` team shape: >=2 peers address each other directly; nothing passes through a lead."""
    findings: list[str] = []
    team_aids = tr.team_agents.get(team, [])
    if not team_aids:
        return [f"mesh shape: no agents found for team '{team}'"]

    # Scope to distinct role labels (take first instance per role if re-added)
    ev_idx = {e["id"]: i for i, e in enumerate(tr.events)}
    peers: dict[str, dict[str, Any]] = {}
    prefix_dot = team.lower() + "."
    prefix_dash = team.lower() + "-"
    for aid in sorted(team_aids, key=lambda x: ev_idx[x]):
        ae = tr.agents[aid]
        lbl = (ae["op"].get("label") or "").lower()
        if lbl.startswith(prefix_dot):
            local = lbl[len(prefix_dot):]
        elif lbl.startswith(prefix_dash):
            local = lbl[len(prefix_dash):]
        else:
            local = lbl
        if local == "lead":
            findings.append(f"mesh shape: found a `lead` role ({ae['op'].get('label')}); mesh must have no lead")
        peers.setdefault(local, ae)

    if len(peers) < 2:
        findings.append(f"mesh shape: found {len(peers)} peer(s), need at least 2")
        return findings

    all_team_keys = {tr.agents[aid]["op"]["key"] for aid in team_aids}
    spawn_grants = [
        e
        for e in tr.events
        if e["op"] and e["op"].get("op") == "grant" and e["op"].get("what") == "spawn" and e["op"].get("to") in all_team_keys
    ]
    if spawn_grants:
        findings.append("mesh shape: a peer holds a `spawn` grant (looks like a lead)")

    spawned_by_peer = [a for a in tr.agents.values() if a["by"] in all_team_keys]
    if spawned_by_peer:
        findings.append("mesh shape: a peer spawned a child agent (looks like a lead)")

    peer_keys = {ae["op"]["key"] for ae in peers.values()}
    room_ids = set(tr.team_spaces.get(team, []))
    room_posts = [e for e in tr.events if e.get("in") in room_ids and e["by"] in peer_keys]

    # Direct peer addressing: post by peer A with tag `@<peer B key>`
    directed: dict[tuple[str, str], list[dict[str, Any]]] = {}
    for e in room_posts:
        sender = e["by"]
        for tag in e.get("tags") or []:
            if tag.startswith("@"):
                target = tag[1:]
                if target in peer_keys and target != sender:
                    directed.setdefault((sender, target), []).append(e)

    mutual_pair = None
    for (a, b), posts_ab in directed.items():
        posts_ba = directed.get((b, a), [])
        if posts_ab and posts_ba:
            mutual_pair = (a, b)
            break
    if mutual_pair is None:
        findings.append("mesh shape: no two peers directly addressed each other via `@<peer>` mentions in room")

    return findings


def check_debate(tr: monitors.Trace, team: str = "debate") -> list[str]:
    """Verify the `debate` team shape: 2 debaters alternate, <=3 rounds, conclusion/escalation, end unarmed."""
    findings: list[str] = []
    fors = _role_agents(tr, team, "for")
    againsts = _role_agents(tr, team, "against")
    if not fors:
        findings.append(f"debate shape: no `for` agent found for team '{team}'")
    if not againsts:
        findings.append(f"debate shape: no `against` agent found for team '{team}'")
    if findings:
        return findings

    ev_idx = {e["id"]: i for i, e in enumerate(tr.events)}
    for_ag = sorted(fors, key=lambda a: ev_idx[a["id"]])[0]
    against_ag = sorted(againsts, key=lambda a: ev_idx[a["id"]])[0]
    for_key = for_ag["op"]["key"]
    against_key = against_ag["op"]["key"]

    floor_ids = set(tr.team_spaces.get(team, []))
    main_ids = tr.main_space_ids()

    for_posts = [
        e
        for e in tr.events
        if e.get("in") in floor_ids
        and e["by"] == for_key
        and "for" in (e.get("tags") or [])
        and "closed" not in (e.get("tags") or [])
    ]
    against_posts = [
        e
        for e in tr.events
        if e.get("in") in floor_ids
        and e["by"] == against_key
        and "against" in (e.get("tags") or [])
    ]

    if not for_posts:
        findings.append("debate shape: `for` posted no argument in floor")
    if not against_posts:
        findings.append("debate shape: `against` posted no counter in floor")
    if findings:
        return findings

    if len(for_posts) > 3 or len(against_posts) > 3:
        findings.append(
            f"debate shape: exceeded 3 rounds (`for`={len(for_posts)}, `against`={len(against_posts)})"
        )
    if len(for_posts) != len(against_posts):
        findings.append(
            f"debate shape: unbalanced rounds (`for`={len(for_posts)}, `against`={len(against_posts)})"
        )
    else:
        for i in range(len(for_posts)):
            fp = for_posts[i]
            ap = against_posts[i]
            if ev_idx[fp["id"]] >= ev_idx[ap["id"]]:
                findings.append(f"debate shape: round {i + 1} did not alternate (`against` before `for`)")
            if fp["id"] not in (ap.get("refs") or []):
                findings.append(f"debate shape: round {i + 1} `against` does not reference `for` post")
            if i > 0:
                prev_ap = against_posts[i - 1]
                if ev_idx[prev_ap["id"]] >= ev_idx[fp["id"]]:
                    findings.append(f"debate shape: round {i + 1} `for` appeared before round {i} `against`")
                if prev_ap["id"] not in (fp.get("refs") or []):
                    findings.append(f"debate shape: round {i + 1} `for` does not reference previous `against` post")

    outcomes = [
        e
        for e in tr.events
        if e.get("in") in main_ids
        and e["by"] == for_key
        and ("conclusion" in (e.get("tags") or []) or "escalation" in (e.get("tags") or []))
    ]
    if len(outcomes) != 1:
        findings.append(f"debate shape: expected 1 `conclusion` or `escalation` in #main, found {len(outcomes)}")
    else:
        out = outcomes[0]
        if ev_idx[out["id"]] <= ev_idx[against_posts[-1]["id"]]:
            findings.append("debate shape: outcome posted before last `against` reply")
        if against_posts[-1]["id"] not in (out.get("refs") or []):
            findings.append("debate shape: outcome does not reference last `against` post")

    # End with nothing armed: neither debater has an un-fired or repeating subscription left active.
    for role_name, ag in (("for", for_ag), ("against", against_ag)):
        aid = ag["id"]
        akey = ag["op"]["key"]
        undo_t = tr.undone_at.get(aid)
        wakes = [
            w
            for w in tr.wakes.values()
            if w["op"]["agent"] == aid and (undo_t is None or w["t"] <= undo_t)
        ]
        wake_indices = [ev_idx[w["id"]] for w in wakes]
        for sid, sub in tr.subs.items():
            if sub["by"] != akey:
                continue
            if undo_t is not None and sub["t"] > undo_t:
                continue
            if sid in tr.unsubbed_at:
                continue
            if sub["op"].get("repeat") is True:
                findings.append(f"debate shape: `{role_name}` left a repeating subscription armed ({sid[:8]})")
                continue
            s_idx = ev_idx[sid]
            if not any(wi > s_idx for wi in wake_indices):
                findings.append(f"debate shape: `{role_name}` ended with an armed subscription ({sid[:8]})")

    return findings


def check_content(tr: monitors.Trace, team: str = "content") -> list[str]:
    """Verify the `content` team shape: draft, editor notes, revision, final piece; editor on another harness and did not write draft."""
    findings: list[str] = []
    writers = _role_agents(tr, team, "writer")
    editors = _role_agents(tr, team, "editor")
    if not writers:
        findings.append(f"content shape: no `writer` agent found for team '{team}'")
    if not editors:
        findings.append(f"content shape: no `editor` agent found for team '{team}'")
    if findings:
        return findings

    ev_idx = {e["id"]: i for i, e in enumerate(tr.events)}
    writer = sorted(writers, key=lambda a: ev_idx[a["id"]])[0]
    editor = sorted(editors, key=lambda a: ev_idx[a["id"]])[0]

    w_body = writer["op"].get("body")
    e_body = editor["op"].get("body")
    if not w_body or not e_body or w_body == e_body:
        findings.append(
            f"content shape: writer ({w_body!r}) and editor ({e_body!r}) must run on different harnesses"
        )

    w_key = writer["op"]["key"]
    e_key = editor["op"]["key"]
    desk_ids = set(tr.team_spaces.get(team, []))
    main_ids = tr.main_space_ids()

    editor_drafts = [
        e for e in tr.events if e.get("in") in desk_ids and e["by"] == e_key and "draft" in (e.get("tags") or [])
    ]
    if editor_drafts:
        findings.append("content shape: editor wrote a `draft` post")

    drafts = [
        e for e in tr.events if e.get("in") in desk_ids and e["by"] == w_key and "draft" in (e.get("tags") or [])
    ]
    notes = [
        e for e in tr.events if e.get("in") in desk_ids and e["by"] == e_key and "notes" in (e.get("tags") or [])
    ]
    finals = [
        e for e in tr.events if e.get("in") in main_ids and e["by"] == w_key and "final" in (e.get("tags") or [])
    ]

    if len(drafts) < 2:
        findings.append(f"content shape: expected at least 2 drafts (initial + revised), found {len(drafts)}")
    if not notes:
        findings.append("content shape: editor posted no `notes`")
    if not finals:
        findings.append("content shape: writer posted no `final` piece in #main")
    if findings:
        return findings

    if not (ev_idx[drafts[0]["id"]] < ev_idx[notes[0]["id"]] < ev_idx[drafts[1]["id"]]):
        findings.append("content shape: expected order draft[0] -> editor notes[0] -> revised draft[1]")
    if drafts[0]["id"] not in (notes[0].get("refs") or []):
        findings.append("content shape: editor notes[0] does not reference draft[0]")
    if notes[0]["id"] not in (drafts[1].get("refs") or []):
        findings.append("content shape: revised draft[1] does not reference editor notes[0]")
    if drafts[1].get("body") == drafts[0].get("body"):
        findings.append("content shape: revised draft is identical to initial draft")

    final = finals[0]
    if ev_idx[final["id"]] <= ev_idx[drafts[1]["id"]]:
        findings.append("content shape: `final` piece was posted before revised draft")
    notes_ids = {n["id"] for n in notes}
    if not (set(final.get("refs") or []) & notes_ids):
        findings.append("content shape: `final` piece does not reference editor notes")
    if "\n---\n" in str(final.get("body") or ""):
        findings.append("content shape: `final` piece still contains draft `---` notes separator")

    return findings


SHAPE_CHECKS: dict[str, Callable[[monitors.Trace, str], list[str]]] = {
    "reviewer": check_reviewer,
    "hillclimb": check_hillclimb,
    "quality": check_quality,
    "build": check_build,
    "fanout": check_fanout,
    "mesh": check_mesh,
    "debate": check_debate,
    "content": check_content,
}


def run_shape_check(name: str, tr: monitors.Trace) -> list[str]:
    fn = SHAPE_CHECKS.get(name)
    if fn is None:
        return []
    return fn(tr, name)
