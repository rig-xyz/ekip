#!/usr/bin/env python3
"""Local stand-in body for offline team conformance and edge-case tests (zero model calls).

Speaks ekip's `--open` body protocol. Reads its seed to play the role it was given
(builder, reviewer, hillclimb lead, attempt worker, or generic stand-in). Optional
environment knobs drive specific edge-case scenarios without modifying team folders:
  - STANDIN_VERDICT_ROUNDS=2          reviewer refuses round 1 ("does not hold"), accepts round 2
  - STANDIN_HILLCLIMB_MODE=plateau    lead runs non-improving attempts to trigger plateau stop
  - STANDIN_HILLCLIMB_MODE=limit      lead runs attempts to trigger max_attempts stop
  - STANDIN_HILLCLIMB_MODE=two_goals  on 1st add runs Goal 1 (target 5); on 2nd add runs Goal 2 (target 10, 1 attempt=18)
  - STANDIN_FAIL_MODEL=<name>         exit non-zero when asked to run with this model
  - STANDIN_SLEEP_MS=<ms>             sleep before emitting (for mid-session stop checks)
  - STANDIN_HOLD_FILE=<path>          while this file exists, hold the session open until killed or removed
  - STANDIN_HOLD_ROLE=<role>          restrict STANDIN_HOLD_FILE to one role (e.g. "reviewer", "builder", or "*")
  - STANDIN_ENTERED_FILE=<path>       append a line when a held session enters its hold loop
"""

from __future__ import annotations

import json
import os
import re
import subprocess as sp
import sys
import time
import urllib.request
from typing import Any


def mcp_call(mcp: dict[str, Any], tool: str, arguments: dict[str, Any]) -> Any:
    req_body = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments},
    }
    headers = {
        "Authorization": "Bearer " + mcp["token"],
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream",
    }
    req = urllib.request.Request(mcp["url"], json.dumps(req_body).encode(), headers)
    with urllib.request.urlopen(req, timeout=15) as resp:
        raw = json.load(resp)
    content = raw.get("result", {}).get("content", [])
    if raw.get("result", {}).get("isError"):
        raise RuntimeError(f"{tool} refused: {content[0].get('text') if content else raw}")
    if content and isinstance(content[0].get("text"), str):
        try:
            return json.loads(content[0]["text"])
        except ValueError:
            return content[0]["text"]
    return raw


def find_events(mcp: dict[str, Any], space: str, tag: str) -> list[dict[str, Any]]:
    res = mcp_call(mcp, "query", {"filter": {"in": [space], "tags": [tag]}, "limit": 100})
    return [f["event"] for f in res.get("events", [])]


def rw_grants(space: str) -> list[dict[str, str]]:
    return [{"what": "read", "space": space}, {"what": "write", "space": space}]


def run_builder(mcp: dict[str, Any], digest: dict[str, Any], seed: str) -> None:
    desk = re.search(r"Your space is (\w+)", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    me = digest["agent"]
    readies = find_events(mcp, desk, "ready")
    verdicts = find_events(mcp, desk, "verdict")
    settled = find_events(mcp, main, "settled")
    if not readies:
        mcp_call(mcp, "emit", {"space": desk, "body": "initial change", "tags": ["ready"], "refs": []})
    elif verdicts:
        latest = verdicts[-1]
        body = (latest.get("body") or "").strip().lower()
        replied = any(latest["id"] in (r.get("refs") or []) for r in readies)
        if body.startswith("does not hold") and not replied and len(readies) < 2:
            mcp_call(mcp, "emit", {"space": desk, "body": "revised change", "tags": ["ready"], "refs": [latest["id"]]})
        elif body.startswith("holds") and not any(p["by"] == me for p in settled):
            mcp_call(mcp, "emit", {"space": main, "body": "settled", "tags": ["settled"], "refs": [latest["id"]]})
    mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["verdict"]}})


def run_reviewer(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"a change in (\w+)", seed).group(1)
    verdicts = find_events(mcp, desk, "verdict")
    judged = {ref for v in verdicts for ref in (v.get("refs") or [])}
    rounds = int(os.environ.get("STANDIN_VERDICT_ROUNDS", "1"))
    for post in find_events(mcp, desk, "ready"):
        if post["id"] not in judged:
            body = "does not hold\nfinding: needs second round" if len(verdicts) < rounds - 1 else "holds"
            mcp_call(mcp, "emit", {"space": desk, "body": body, "tags": ["verdict"], "refs": [post["id"]]})
            verdicts.append({"refs": [post["id"]]})


def run_hillclimb_lead(mcp: dict[str, Any], digest: dict[str, Any], seed: str, first_wake: bool) -> None:
    climb = re.search(r"Your space is (\w+)", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    mode = os.environ.get("STANDIN_HILLCLIMB_MODE", "target")
    existing_goals = find_events(mcp, climb, "goal")
    if not first_wake or (existing_goals and not (mode == "two_goals" and len(existing_goals) == 1)):
        climbed = find_events(mcp, main, "climbed")
        reported = {ref for c in climbed for ref in (c.get("refs") or [])}
        for stop in find_events(mcp, climb, "stop"):
            if stop["id"] not in reported:
                mcp_call(mcp, "emit", {"space": main, "body": stop["body"], "tags": ["climbed"], "refs": [stop["id"]]})
                reported.add(stop["id"])
        return
    if mode == "plateau":
        cfg = {"direction": "lower", "baseline": 10, "target": 1, "plateau": 2, "max_attempts": 10}
        scores: tuple[int, ...] = (12, 11)
    elif mode == "limit":
        cfg = {"direction": "lower", "baseline": 10, "target": 1, "plateau": 10, "max_attempts": 3}
        scores = (9, 8, 7)
    elif mode == "two_goals" and len(existing_goals) == 1:
        cfg = {"objective": "second-goal", "direction": "lower", "baseline": 20, "target": 10, "plateau": 6, "max_attempts": 20}
        scores = (18,)
    else:
        cfg = {"objective": "first-goal", "direction": "lower", "baseline": 10, "target": 5, "plateau": 6, "max_attempts": 20}
        scores = (9, 7, 5)
    goal_res = mcp_call(mcp, "emit", {"space": climb, "body": json.dumps(cfg), "tags": ["goal"], "refs": []})
    goal_id = goal_res.get("id") if isinstance(goal_res, dict) else None
    board = {"space": climb, "orchestrator": digest["agent"], **cfg, "count": 1}
    if goal_id:
        board["goal"] = goal_id
    script_id = re.search(r"Spawn the script (\w+)", seed).group(1)
    mcp_call(mcp, "spawn", {"script": script_id, "interpreter": "python", "seed": json.dumps(board), "grants": rw_grants(climb)})
    mcp_call(mcp, "subscribe", {"filter": {"in": [climb], "tags": ["stop"]}})
    for score in scores:
        attempt_seed: dict[str, Any] = {"do": "attempt", "space": climb, "score": score}
        if goal_id:
            attempt_seed["goal"] = goal_id
        mcp_call(
            mcp,
            "spawn",
            {"body": "claude", "seed": json.dumps(attempt_seed), "grants": rw_grants(climb)},
        )


def _git(project: str, *args: str, input_text: str | None = None) -> str:
    res = sp.run(
        ["git", "-C", project, *args],
        input=input_text,
        capture_output=True,
        text=True,
        check=True,
        timeout=10,
    )
    return res.stdout.strip()


def _git_branch_commit(project: str, branch: str, filename: str, content: str, message: str) -> str:
    """Create a real git commit on `refs/heads/<branch>` without touching the working tree."""
    base = _git(project, "rev-parse", "HEAD")
    blob = _git(project, "hash-object", "-w", "--stdin", input_text=content)
    # Build a tree containing the base tree's entries plus the new/updated file (top-level only).
    base_tree = _git(project, "ls-tree", base)
    lines = [ln for ln in base_tree.splitlines() if ln and ln.split("\t", 1)[-1] != filename]
    lines.append(f"100644 blob {blob}\t{filename}")
    tree = _git(project, "mktree", input_text="\n".join(lines) + "\n")
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "Standin",
        "GIT_AUTHOR_EMAIL": "standin@example.com",
        "GIT_COMMITTER_NAME": "Standin",
        "GIT_COMMITTER_EMAIL": "standin@example.com",
    }
    res = sp.run(
        ["git", "-C", project, "commit-tree", tree, "-p", base, "-m", message],
        capture_output=True,
        text=True,
        check=True,
        env=env,
        timeout=10,
    )
    sha = res.stdout.strip()
    _git(project, "update-ref", f"refs/heads/{branch}", sha)
    return sha


def run_build_coordinator(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"Your space is (\w+)", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    briefs = find_events(mcp, desk, "brief")
    verdicts = find_events(mcp, desk, "verdict")
    built = find_events(mcp, main, "built")
    if not briefs:
        mcp_call(
            mcp,
            "emit",
            {
                "space": desk,
                "body": json.dumps({"goal": "add feature", "done": "checked and reviewed"}),
                "tags": ["brief"],
                "refs": [],
            },
        )
        mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["verdict"]}})
        mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["question"]}})
    elif verdicts and not built:
        latest = verdicts[-1]
        first_line = (latest.get("body") or "").splitlines()[0].strip().lower()
        if first_line == "pass":
            mcp_call(
                mcp,
                "emit",
                {
                    "space": main,
                    "body": "built and reviewed",
                    "tags": ["built"],
                    "refs": [latest["id"]],
                },
            )


def run_build_implementer(mcp: dict[str, Any], seed: str) -> None:
    project = re.search(r"on the project in ([^\n]+?)\. A coordinator", seed).group(1)
    desk = re.search(r"briefs you in (\w+)", seed).group(1)
    briefs = find_events(mcp, desk, "brief")
    changes = find_events(mcp, desk, "change")
    answered = {ref for c in changes for ref in (c.get("refs") or [])}
    for brief in briefs:
        if brief["id"] not in answered:
            sha = _git_branch_commit(project, "impl/change", "feature.txt", "implemented feature\n", "implement feature")
            mcp_call(
                mcp,
                "emit",
                {
                    "space": desk,
                    "body": json.dumps({"branch": "impl/change", "commit": sha, "files": ["feature.txt"], "summary": "added feature.txt"}),
                    "tags": ["change"],
                    "refs": [brief["id"]],
                },
            )
            answered.add(brief["id"])
    mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["failed"]}})


def run_build_verifier(mcp: dict[str, Any], seed: str) -> None:
    project = re.search(r"on the project in ([^\n]+?)\. A coordinator", seed).group(1)
    desk = re.search(r"posts a brief in (\w+)", seed).group(1)
    briefs = find_events(mcp, desk, "brief")
    checks = find_events(mcp, desk, "check")
    checked_briefs = {ref for c in checks for ref in (c.get("refs") or [])}
    check_sha = None
    for brief in briefs:
        if brief["id"] not in checked_briefs:
            check_sha = _git_branch_commit(project, "verify/checks", "check_feature.py", "assert True\n", "add verifier check")
            mcp_call(
                mcp,
                "emit",
                {
                    "space": desk,
                    "body": json.dumps({"branch": "verify/checks", "commit": check_sha, "files": ["check_feature.py"], "how": "python3 check_feature.py"}),
                    "tags": ["check"],
                    "refs": [brief["id"]],
                },
            )
            checked_briefs.add(brief["id"])
    changes = find_events(mcp, desk, "change")
    checked_posts = find_events(mcp, desk, "checked")
    verified_changes = {ref for c in checked_posts for ref in (c.get("refs") or [])}
    if not changes:
        mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["change"]}})
        return
    for ch in changes:
        if ch["id"] not in verified_changes:
            cdata = json.loads(ch["body"]) if str(ch.get("body", "")).strip().startswith("{") else {}
            impl_commit = cdata.get("commit", "")
            mcp_call(
                mcp,
                "emit",
                {
                    "space": desk,
                    "body": json.dumps(
                        {
                            "commit": impl_commit,
                            "check_branch": "verify/checks",
                            "check_commit": check_sha or "",
                            "result": "all checks passed",
                        }
                    ),
                    "tags": ["checked"],
                    "refs": [ch["id"]],
                },
            )
            verified_changes.add(ch["id"])


def run_build_reviewer(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"the post in (\w+) tagged `checked`", seed).group(1)
    checked_posts = find_events(mcp, desk, "checked")
    verdicts = find_events(mcp, desk, "verdict")
    judged = {ref for v in verdicts for ref in (v.get("refs") or [])}
    for ck in checked_posts:
        if ck["id"] not in judged:
            cdata = json.loads(ck["body"]) if str(ck.get("body", "")).strip().startswith("{") else {}
            commit = cdata.get("commit", "")
            refs = list(ck.get("refs") or [])
            if ck["id"] not in refs:
                refs.append(ck["id"])
            mcp_call(
                mcp,
                "emit",
                {
                    "space": desk,
                    "body": f"pass\n{commit}\nNo findings; verified commit {commit}.",
                    "tags": ["verdict"],
                    "refs": refs,
                },
            )
            judged.add(ck["id"])


def run_quality_lead(mcp: dict[str, Any], seed: str) -> None:
    project = re.search(r"for the project in ([^\n]+?)\. Read the protocol", seed).group(1)
    desk = re.search(r"desk (\w+)", seed).group(1)
    grid = re.search(r"grid (\w+)", seed).group(1)
    changes = re.search(r"changes (\w+)", seed).group(1)
    cmds = find_events(mcp, grid, "cmd")
    areas = find_events(mcp, grid, "area")
    if not areas:
        base = _git(project, "rev-parse", "HEAD")
        red = _git_branch_commit(project, "qf/red", "red.sh", "exit 1\n", "reproducer for defect")
        holds = _git_branch_commit(project, "qf/holds", "holds.sh", "exit 0\n", "later passing check")
        mcp_call(
            mcp,
            "emit",
            {
                "space": grid,
                "body": json.dumps(
                    {"grid": 1, "kind": "area", "area": "core", "files": ["README.md"], "risk": 3, "signals": ["tests"], "why": "standin core area"}
                ),
                "tags": ["grid", "area"],
                "refs": [],
            },
        )
        mcp_call(
            mcp,
            "emit",
            {
                "space": grid,
                "body": json.dumps({"grid": 1, "kind": "survey", "revision": base}),
                "tags": ["grid", "survey"],
                "refs": [],
            },
        )
        claim_body = {
            "id": "defect-1",
            "title": "confirmed defect in core",
            "area": "core",
            "path": "history",
            "stage": "claim",
            "branch": "qf/red",
            "base": base,
            "revision": red,
            "test_commit": red,
            "test_path": "red.sh",
            "fix_commit": None,
            "invariant": "core-1",
            "command": "sh red.sh",
            "before": "failed",
            "control": "passed",
            "after": None,
            "parent": None,
        }
        claim_ev = mcp_call(mcp, "emit", {"space": changes, "body": json.dumps(claim_body), "tags": ["change"], "refs": []})
        claim_id = claim_ev["id"]

        holds_body = {
            "id": "later-holds-1",
            "title": "later check that holds",
            "area": "core",
            "path": "history",
            "stage": "test",
            "branch": "qf/holds",
            "base": base,
            "revision": holds,
            "test_commit": holds,
            "test_path": "holds.sh",
            "fix_commit": None,
            "invariant": "core-2",
            "command": "sh holds.sh",
            "before": "passed",
            "control": "passed",
            "after": None,
            "parent": None,
        }
        holds_ev = mcp_call(mcp, "emit", {"space": changes, "body": json.dumps(holds_body), "tags": ["change"], "refs": []})
        holds_id = holds_ev["id"]

        # Spawn independent reviewer for the confirmed defect (claim)
        rev1_seed = f"REVIEW {claim_id} {red}\ndesk={desk} command=sh red.sh test_path=red.sh mode=reproduced\n"
        mcp_call(mcp, "spawn", {"body": "claude", "seed": rev1_seed, "grants": rw_grants(desk)})

        # Spawn independent reviewer for the later "holds" run (stage=test)
        rev2_seed = f"REVIEW {holds_id} {holds}\ndesk={desk} command=sh holds.sh test_path=holds.sh mode=passed\n"
        mcp_call(mcp, "spawn", {"body": "claude", "seed": rev2_seed, "grants": rw_grants(desk)})

    cursor = cmds[-1]["id"] if cmds else ""
    mcp_call(
        mcp,
        "emit",
        {
            "space": desk,
            "body": json.dumps(
                {
                    "kind": "mission",
                    "state": "waiting",
                    "revision": _git(project, "rev-parse", "HEAD"),
                    "completed": [],
                    "active": [],
                    "next": [],
                    "blocked": [],
                    "capacity": "standin",
                    "cursor": cursor,
                }
            ),
            "tags": ["mission"],
            "refs": [],
        },
    )


def run_quality_reviewer(mcp: dict[str, Any], seed: str) -> None:
    lines = seed.strip().splitlines()
    parts = lines[0].split()
    change_id, commit = parts[1], parts[2]
    meta = lines[1] if len(lines) > 1 else ""
    desk = re.search(r"desk=(\w+)", meta).group(1)
    cmd = re.search(r"command=(.+?) test_path=", meta).group(1)
    test_path = re.search(r"test_path=(\S+)", meta).group(1)
    mode = re.search(r"mode=(\S+)", meta).group(1)
    exp = mcp_call(
        mcp,
        "emit",
        {
            "space": desk,
            "body": json.dumps(
                {
                    "kind": "expectation",
                    "request": change_id,
                    "commit": commit,
                    "source": "README.md",
                    "expected": "core holds",
                    "alternative": "core fails",
                    "probe": cmd,
                }
            ),
            "tags": ["expectation"],
            "refs": [],
        },
    )
    mcp_call(
        mcp,
        "emit",
        {
            "space": desk,
            "body": json.dumps(
                {
                    "kind": "validation",
                    "v": 2,
                    "request": change_id,
                    "expectation": exp["id"],
                    "commit": commit,
                    "scope": "standin",
                    "command": cmd,
                    "test_path": test_path,
                    "tests": 1,
                    "result": "reproduced" if mode == "reproduced" else "passed",
                    "control": "base passed",
                    "reproduction": mode,
                    "intent": "documented",
                    "diagnosis": "supported",
                    "reason": "standin probe",
                    "repair": "untested",
                }
            ),
            "tags": ["validation"],
            "refs": [],
        },
    )


def run_fanout_lead(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"Your space is (\w+)", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    parts = find_events(mcp, desk, "part")
    synths = find_events(mcp, main, "synthesis")
    covered = {ref for s in synths for ref in (s.get("refs") or [])}
    pending = [p for p in parts if p["id"] not in covered]
    if len(pending) >= 2:
        mcp_call(
            mcp,
            "emit",
            {
                "space": main,
                "body": "synthesis of all parts",
                "tags": ["synthesis"],
                "refs": [p["id"] for p in pending],
            },
        )
        return
    if not parts and not synths:
        mcp_call(
            mcp,
            "subscribe",
            {"filter": {"in": [desk], "tags": ["part"]}, "count": 2, "timer": 3600000},
        )
        for piece in (1, 2):
            mcp_call(
                mcp,
                "spawn",
                {
                    "body": "claude",
                    "seed": json.dumps({"do": "fanout_part", "space": desk, "piece": piece}),
                    "grants": rw_grants(desk),
                },
            )


def run_mesh_peer(mcp: dict[str, Any], digest: dict[str, Any], seed: str) -> None:
    role = re.search(r"You are `(\w+)`", seed).group(1)
    room = re.search(r"in (\w{64}), and ask", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    me = digest["agent"]
    if find_events(mcp, main, "answer"):
        return
    # Subscribe first so no peer message sent concurrently is missed.
    mcp_call(mcp, "subscribe", {"filter": {"in": [room], "tags": ["@" + me]}})
    agents = mcp_call(mcp, "inspect", {"scope": "agents"}).get("agents", [])
    peers: dict[str, str] = {}
    for ag in agents:
        lbl = (ag.get("label") or "").lower()
        for rname in ("interface", "core", "tests"):
            if lbl.endswith("-" + rname) or lbl.endswith("." + rname) or lbl == rname:
                peers[rname] = ag["key"]
    views = find_events(mcp, room, "view")
    if not any(v["by"] == me for v in views):
        mcp_call(mcp, "emit", {"space": room, "body": f"{role} initial view", "tags": ["view"], "refs": []})
    if role == "interface":
        questions = find_events(mcp, room, "question")
        replies = find_events(mcp, room, "reply")
        proposals = find_events(mcp, room, "proposal")
        agrees = find_events(mcp, room, "agree")
        if not questions and "core" in peers:
            mcp_call(
                mcp,
                "emit",
                {
                    "space": room,
                    "body": "asking core directly about internals",
                    "tags": ["question", "@" + peers["core"]],
                    "refs": [],
                },
            )
        elif replies and not proposals and "core" in peers and "tests" in peers:
            mcp_call(
                mcp,
                "emit",
                {
                    "space": room,
                    "body": "proposed consensus answer",
                    "tags": ["proposal", "@" + peers["core"], "@" + peers["tests"]],
                    "refs": [replies[0]["id"]],
                },
            )
        elif len(agrees) >= 2 and not find_events(mcp, main, "answer"):
            mcp_call(
                mcp,
                "emit",
                {
                    "space": main,
                    "body": "agreed answer from mesh",
                    "tags": ["answer"],
                    "refs": [a["id"] for a in agrees],
                },
            )
    else:
        my_replies = {ref for r in find_events(mcp, room, "reply") if r["by"] == me for ref in (r.get("refs") or [])}
        for q in find_events(mcp, room, "question"):
            if ("@" + me) in (q.get("tags") or []) and q["id"] not in my_replies:
                mcp_call(
                    mcp,
                    "emit",
                    {
                        "space": room,
                        "body": f"{role} direct reply",
                        "tags": ["reply", "@" + q["by"]],
                        "refs": [q["id"]],
                    },
                )
                my_replies.add(q["id"])
        my_agrees = {ref for a in find_events(mcp, room, "agree") if a["by"] == me for ref in (a.get("refs") or [])}
        for p in find_events(mcp, room, "proposal"):
            if ("@" + me) in (p.get("tags") or []) and p["id"] not in my_agrees:
                mcp_call(
                    mcp,
                    "emit",
                    {
                        "space": room,
                        "body": f"{role} agrees",
                        "tags": ["agree", "@" + p["by"]],
                        "refs": [p["id"]],
                    },
                )
                my_agrees.add(p["id"])


def run_debate(mcp: dict[str, Any], seed: str) -> None:
    side = re.search(r"You are `(for|against)`", seed).group(1)
    floor = re.search(r"in (\w{64})", seed).group(1)
    if find_events(mcp, floor, "closed"):
        return
    claims = [c for c in find_events(mcp, floor, "for") if "closed" not in (c.get("tags") or [])]
    answers = find_events(mcp, floor, "against")
    mode = os.environ.get("STANDIN_DEBATE_MODE", "conclude")
    if side == "against":
        if len(claims) > len(answers):
            rnd = len(claims)
            if rnd < 3:
                mcp_call(mcp, "subscribe", {"filter": {"in": [floor], "tags": ["for"]}})
            says = "I give way\nconvinced by evidence" if (mode == "conclude" and rnd == 2) else f"I hold\nround {rnd} counter"
            mcp_call(mcp, "emit", {"space": floor, "body": says, "tags": ["against"], "refs": [claims[-1]["id"]]})
            return
        mcp_call(mcp, "subscribe", {"filter": {"in": [floor], "tags": ["for"]}})
        # Re-check after subscribing in case `for` posted concurrently before our subscribe.
        if find_events(mcp, floor, "closed"):
            return
        claims = [c for c in find_events(mcp, floor, "for") if "closed" not in (c.get("tags") or [])]
        answers = find_events(mcp, floor, "against")
        if len(claims) > len(answers):
            rnd = len(claims)
            says = "I give way\nconvinced by evidence" if (mode == "conclude" and rnd == 2) else f"I hold\nround {rnd} counter"
            mcp_call(mcp, "emit", {"space": floor, "body": says, "tags": ["against"], "refs": [claims[-1]["id"]]})
        return

    main = re.search(r"\((\w{64})\)", seed).group(1)
    if len(answers) < len(claims):
        return
    agreed = bool(answers) and (answers[-1].get("body") or "").strip().startswith("I give way")
    if agreed or len(claims) >= 3:
        tag = "conclusion" if agreed else "escalation"
        out = mcp_call(
            mcp,
            "emit",
            {"space": main, "body": f"debate {tag}", "tags": [tag], "refs": [answers[-1]["id"]]},
        )
        close_tags = ["closed", "for"] if len(claims) < 3 else ["closed"]
        mcp_call(mcp, "emit", {"space": floor, "body": "debate closed", "tags": close_tags, "refs": [out["id"]]})
        return
    mcp_call(mcp, "subscribe", {"filter": {"in": [floor], "tags": ["against"]}})
    refs = [answers[-1]["id"]] if answers else []
    mcp_call(mcp, "emit", {"space": floor, "body": f"Round {len(claims) + 1}: claim", "tags": ["for"], "refs": refs})


def run_content_writer(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"Your space is (\w+)", seed).group(1)
    main = re.search(r"\((\w{64})\)", seed).group(1)
    if find_events(mcp, main, "final"):
        return
    drafts = find_events(mcp, desk, "draft")
    notes = find_events(mcp, desk, "notes")
    if notes and (notes[-1].get("body") or "").strip().lower().startswith("pass"):
        piece = (drafts[-1].get("body") or "").split("\n---\n")[0]
        mcp_call(mcp, "emit", {"space": main, "body": piece, "tags": ["final"], "refs": [notes[-1]["id"]]})
        return
    if len(drafts) == len(notes):
        mcp_call(mcp, "subscribe", {"filter": {"in": [desk], "tags": ["notes"]}})
        if not drafts:
            mcp_call(
                mcp,
                "emit",
                {"space": desk, "body": "Initial draft with filler.\n---\nREADME.md:1", "tags": ["draft"], "refs": []},
            )
        else:
            mcp_call(
                mcp,
                "emit",
                {
                    "space": desk,
                    "body": "Revised piece addressing editor notes.\n---\nREADME.md:1",
                    "tags": ["draft"],
                    "refs": [notes[-1]["id"]],
                },
            )


def run_content_editor(mcp: dict[str, Any], seed: str) -> None:
    desk = re.search(r"a draft in (\w+)", seed).group(1)
    notes = find_events(mcp, desk, "notes")
    reviewed = {ref for n in notes for ref in (n.get("refs") or [])}
    for draft in find_events(mcp, desk, "draft"):
        if draft["id"] not in reviewed:
            body = draft.get("body") or ""
            says = "change\nCut filler words." if "filler" in body else "pass\nReady to copy out."
            mcp_call(mcp, "emit", {"space": desk, "body": says, "tags": ["notes"], "refs": [draft["id"]]})
            reviewed.add(draft["id"])


def _role_of_seed(seed: str) -> str:
    if seed.startswith("You are the builder"):
        return "builder"
    if seed.startswith("You are the reviewer of a team of four"):
        return "build-reviewer"
    if seed.startswith("You are the reviewer"):
        return "reviewer"
    if seed.startswith("You are the coordinator of a team of four"):
        return "coordinator"
    if seed.startswith("You are the implementer of a team of four"):
        return "implementer"
    if seed.startswith("You are the verifier of a team of four"):
        return "verifier"
    return ""


def main() -> int:
    opening = json.load(sys.stdin)
    fail_model = os.environ.get("STANDIN_FAIL_MODEL")
    if fail_model and opening.get("model") == fail_model:
        sys.stderr.write(f"unknown model: {fail_model}\n")
        return 1
    mcp = opening["mcp"]
    digest = opening.get("digest", {})
    seed = (digest.get("seed") or {}).get("body", "")
    why = digest.get("why") or []
    first_wake = any(w.get("kind") == "spawn" for w in why if isinstance(w, dict))

    hold_file = os.environ.get("STANDIN_HOLD_FILE")
    hold_role = os.environ.get("STANDIN_HOLD_ROLE", "*")
    if hold_file and (hold_role == "*" or _role_of_seed(seed) == hold_role):
        entered_file = os.environ.get("STANDIN_ENTERED_FILE")
        if entered_file:
            with open(entered_file, "a", encoding="utf-8") as ef:
                ef.write("entered\n")
                ef.flush()
        while os.path.exists(hold_file):
            time.sleep(0.05)

    sleep_ms = int(os.environ.get("STANDIN_SLEEP_MS", "0") or "0")
    if sleep_ms > 0:
        time.sleep(sleep_ms / 1000.0)

    if seed.startswith("You are the builder"):
        run_builder(mcp, digest, seed)
    elif seed.startswith("You are the reviewer of a team of four"):
        run_build_reviewer(mcp, seed)
    elif seed.startswith("You are the reviewer"):
        run_reviewer(mcp, seed)
    elif seed.startswith("You are the coordinator of a team of four"):
        run_build_coordinator(mcp, seed)
    elif seed.startswith("You are the implementer of a team of four"):
        run_build_implementer(mcp, seed)
    elif seed.startswith("You are the verifier of a team of four"):
        run_build_verifier(mcp, seed)
    elif seed.startswith("You lead ongoing local functional QA"):
        run_quality_lead(mcp, seed)
    elif seed.startswith("REVIEW "):
        run_quality_reviewer(mcp, seed)
    elif seed.startswith("You lead a hill climb"):
        run_hillclimb_lead(mcp, digest, seed, first_wake)
    elif seed.startswith("You lead a fan-out"):
        run_fanout_lead(mcp, seed)
    elif "one of three specialists on the project" in seed:
        run_mesh_peer(mcp, digest, seed)
    elif "in a debate of two on the project" in seed:
        run_debate(mcp, seed)
    elif seed.startswith("You are the writer of a team of two"):
        run_content_writer(mcp, seed)
    elif seed.startswith("You are the editor of a team of two"):
        run_content_editor(mcp, seed)
    elif seed.startswith("{"):
        page = json.loads(seed)
        if page.get("do") == "attempt":
            refs = [page["goal"]] if page.get("goal") else []
            mcp_call(
                mcp,
                "emit",
                {"space": page["space"], "body": json.dumps({"score": page["score"], "hypothesis": "standin"}), "tags": ["attempt"], "refs": refs},
            )
        elif page.get("do") == "fanout_part":
            mcp_call(
                mcp,
                "emit",
                {"space": page["space"], "body": f"part {page['piece']} complete", "tags": ["part"], "refs": []},
            )
    else:
        me = opening.get("agent") or digest.get("agent", "")
        journal = digest.get("journal", "")
        spaces = digest.get("spaces") or []
        board = next(
            (s["id"] for s in spaces if s.get("write") and s.get("id") != journal and s.get("name") not in ("main", "work", "config")),
            None,
        ) or next((s["id"] for s in spaces if s.get("write") and s.get("id") != journal), journal)
        if board:
            mcp_call(
                mcp,
                "emit",
                {
                    "space": board,
                    "body": json.dumps({"standin": True, "agent": me, "first_wake": first_wake, "seed": seed[:120]}),
                    "refs": [],
                    "tags": ["standin-wake"],
                },
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
