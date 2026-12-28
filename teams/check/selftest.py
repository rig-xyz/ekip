#!/usr/bin/env python3
"""Compact self-test for teams/check/ monitors, shape comparison, and per-shape checks.

    python3 -IB teams/check/selftest.py

Runs completely offline with no ekip binary. Feeds each monitor, shape.diff_shapes,
and each per-shape check one passing input and one violating input, and asserts the
verifier accepts the passing input and catches the violation.
"""

from __future__ import annotations

import json
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import cases  # noqa: E402
import guards  # noqa: E402
import monitors  # noqa: E402
import shape  # noqa: E402
import shapes  # noqa: E402


class LogBuilder:
    """Minimal synthetic event-log builder with valid per-author hash chains."""

    def __init__(self) -> None:
        self.events: list[dict[str, Any]] = []
        self.last_by: dict[str, str] = {}
        self.t = 1_000_000
        self.seq = 0

    def add(
        self,
        by: str,
        space: str,
        body: Any,
        *,
        tags: list[str] | None = None,
        refs: list[str] | None = None,
        t: int | None = None,
        eid: str | None = None,
        prev: str | None = "__auto__",
    ) -> str:
        self.seq += 1
        if t is None:
            self.t += 100
            t = self.t
        else:
            self.t = max(self.t, t)
        eid = eid or f"e{self.seq:063x}"
        op = body if (space == "kernel" and isinstance(body, dict) and "op" in body) else None
        raw_body = json.dumps(body) if isinstance(body, dict) else body
        p = self.last_by.get(by) if prev == "__auto__" else prev
        ev: dict[str, Any] = {
            "id": eid,
            "by": by,
            "in": space,
            "at": [t, self.seq],
            "body": raw_body,
            "tags": tags or [],
            "refs": refs or [],
            "op": op,
            "file": f"{by}.jsonl",
            "position": sum(1 for e in self.events if e["by"] == by),
            "t": t,
        }
        if p is not None:
            ev["prev"] = p
        self.last_by[by] = eid
        self.events.append(ev)
        return eid

    def trace(self, *, state_dir: Path | None = None, strict: bool = True) -> monitors.Trace:
        ordered = sorted(self.events, key=lambda e: (e["at"][0], e["at"][1], e["file"], e["position"]))
        return monitors.Trace(ordered, state_dir=state_dir, strict=strict)


def _base() -> tuple[LogBuilder, str, str, str, str]:
    lb = LogBuilder()
    person, agent_key = "p" * 64, "a" * 64
    lb.add(person, "kernel", {"op": "root"})
    main_id = lb.add(person, "kernel", {"op": "space", "name": "main"})
    desk_id = lb.add(person, "kernel", {"op": "space", "name": "alpha.desk"})
    aid = lb.add(person, "kernel", {"op": "agent", "key": agent_key, "label": "alpha-lead", "body": "claude", "seed": "hi"})
    return lb, person, agent_key, desk_id, aid


def _check_monitor(name: str, fn: Any, good: monitors.Trace, bad: monitors.Trace) -> list[str]:
    errs: list[str] = []
    g = list(fn(good))
    b = list(fn(bad))
    if g:
        errs.append(f"{name}: false positive on passing input: {g}")
    if not b:
        errs.append(f"{name}: missed violation on failing input")
    return errs


def test_all_monitors() -> list[str]:
    errs: list[str] = []

    # 1. chain
    lb_g, p, _, _, _ = _base()
    lb_b, p, _, _, _ = _base()
    lb_b.add(p, "main", "broken-prev", prev="0" * 64)
    errs.extend(_check_monitor("chain", monitors.chain, lb_g.trace(), lb_b.trace()))

    # 2. refs_resolve
    lb_g, p, _, d, _ = _base()
    e1 = lb_g.add(p, d, "ok")
    lb_g.add(p, d, "reply", refs=[e1])
    lb_b, p, _, d, _ = _base()
    lb_b.add(p, d, "dangling", refs=["f" * 64])
    errs.extend(_check_monitor("refs_resolve", monitors.refs_resolve, lb_g.trace(), lb_b.trace()))

    # 3. close_matches_wake
    lb_g, p, _, _, aid = _base()
    w = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(p, "kernel", {"op": "close", "wake": w, "usage": {"turns": 1}})
    lb_b, p, _, _, aid = _base()
    w = lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_b.add(p, "kernel", {"op": "close", "wake": w})
    lb_b.add(p, "kernel", {"op": "close", "wake": w})
    errs.extend(_check_monitor("close_matches_wake", monitors.close_matches_wake, lb_g.trace(), lb_b.trace()))

    # 4. one_session_at_a_time
    lb_g, p, _, _, aid = _base()
    w1 = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(p, "kernel", {"op": "close", "wake": w1})
    w2 = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(p, "kernel", {"op": "close", "wake": w2})
    lb_b, p, _, _, aid = _base()
    w1 = lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_b.add(p, "kernel", {"op": "close", "wake": w1})
    errs.extend(_check_monitor("one_session_at_a_time", monitors.one_session_at_a_time, lb_g.trace(), lb_b.trace()))

    # 5. sessions_end
    lb_g, p, _, _, aid = _base()
    w = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(p, "kernel", {"op": "close", "wake": w})
    lb_b, p, _, _, aid = _base()
    lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    errs.extend(_check_monitor("sessions_end", monitors.sessions_end, lb_g.trace(), lb_b.trace()))

    # 6. quiet_after_undo
    lb_g, p, ak, d, aid = _base()
    w = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(ak, d, "before-undo")
    lb_g.add(p, "kernel", {"op": "close", "wake": w})
    lb_g.add(p, "kernel", {"op": "undo", "of": aid})
    lb_b, p, ak, d, aid = _base()
    lb_b.add(p, "kernel", {"op": "undo", "of": aid})
    lb_b.add(ak, d, "after-undo")
    errs.extend(_check_monitor("quiet_after_undo", monitors.quiet_after_undo, lb_g.trace(), lb_b.trace()))

    # 7. speaks_only_while_awake
    lb_g, p, ak, d, aid = _base()
    w = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(ak, d, "while-awake")
    lb_g.add(p, "kernel", {"op": "close", "wake": w})
    lb_b, p, ak, d, aid = _base()
    lb_b.add(ak, d, "while-asleep", t=lb_b.t + 10_000)
    errs.extend(_check_monitor("speaks_only_while_awake", monitors.speaks_only_while_awake, lb_g.trace(), lb_b.trace()))

    # 8. owed_wakes_are_taken
    lb_g, p, ak, _, aid = _base()
    w1 = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(ak, "kernel", {"op": "subscribe", "timer": 60_000})
    lb_g.add(p, "kernel", {"op": "close", "wake": w1})
    w2 = lb_g.add(p, "kernel", {"op": "wake", "agent": aid}, t=lb_g.t + 60_000)
    lb_g.add(p, "kernel", {"op": "close", "wake": w2})
    lb_b, p, ak, _, aid = _base()
    w1 = lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_b.add(ak, "kernel", {"op": "subscribe", "timer": 60_000})
    lb_b.add(p, "kernel", {"op": "close", "wake": w1})
    lb_b.add(p, "main", "later", t=lb_b.t + 300_000)
    errs.extend(_check_monitor("owed_wakes_are_taken", monitors.owed_wakes_are_taken, lb_g.trace(), lb_b.trace()))

    # 9. closed_sessions_report_use
    lb_g, p, _, _, aid = _base()
    w = lb_g.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_g.add(p, "kernel", {"op": "close", "wake": w, "usage": {"turns": 1}})
    lb_b, p, _, _, aid = _base()
    w = lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    lb_b.add(p, "kernel", {"op": "close", "wake": w})
    errs.extend(_check_monitor("closed_sessions_report_use", monitors.closed_sessions_report_use, lb_g.trace(), lb_b.trace()))

    # 10. stopped_team_stays_quiet
    lb_g, p, _, _, aid = _base()
    lb_g.add(p, "kernel", {"op": "undo", "of": aid})
    lb_b, p, _, _, aid = _base()
    lb_b.add(p, "kernel", {"op": "undo", "of": aid})
    lb_b.add(p, "kernel", {"op": "wake", "agent": aid})
    errs.extend(_check_monitor("stopped_team_stays_quiet", monitors.stopped_team_stays_quiet, lb_g.trace(), lb_b.trace()))

    # 11. no_watch_firing_when_stopped
    with tempfile.TemporaryDirectory(prefix="ekip-selftest-") as td:
        sdir_g = Path(td) / "good"
        sdir_b = Path(td) / "bad"
        sdir_g.mkdir()
        sdir_b.mkdir()
        lb_g, p, _, d, aid = _base()
        ad = "w" * 64
        lb_g.add(p, "kernel", {"op": "adapter", "key": ad})
        lb_g.add(ad, d, "before-stop")
        lb_g.add(p, "kernel", {"op": "undo", "of": aid})
        (sdir_g / "watches.json").write_text("[]", encoding="utf-8")
        tr_g = lb_g.trace(state_dir=sdir_g)

        lb_b, p, _, d, aid = _base()
        lb_b.add(p, "kernel", {"op": "adapter", "key": ad})
        lb_b.add(p, "kernel", {"op": "undo", "of": aid})
        lb_b.add(ad, d, "after-stop")
        (sdir_b / "watches.json").write_text(json.dumps([{"space": d, "folder": "."}]), encoding="utf-8")
        tr_b = lb_b.trace(state_dir=sdir_b)
        errs.extend(_check_monitor("no_watch_firing_when_stopped", monitors.no_watch_firing_when_stopped, tr_g, tr_b))

    # 12. fallback_notices_valid
    lb_g, p, _, _, _ = _base()
    main_id = lb_g.events[1]["id"]
    lb_g.add(p, main_id, {"role": "reviewer", "asked_model": "codex", "used_model": "claude"}, tags=["team", "fallback"])
    lb_b, p, _, _, _ = _base()
    lb_b.add(p, lb_b.events[1]["id"], "plain English sentence, not JSON", tags=["team", "fallback"])
    errs.extend(_check_monitor("fallback_notices_valid", monitors.fallback_notices_valid, lb_g.trace(), lb_b.trace()))

    # 13. no_duplicate_live_team_resources
    lb_g, p, _, _, _ = _base()
    lb_b, p, _, _, _ = _base()
    lb_b.add(p, "kernel", {"op": "space", "name": "alpha.desk"})
    errs.extend(
        _check_monitor("no_duplicate_live_team_resources", monitors.no_duplicate_live_team_resources, lb_g.trace(), lb_b.trace())
    )

    return errs


def test_shape_and_per_shape() -> list[str]:
    errs: list[str] = []

    # shape.diff_shapes: passing (equal) vs violating (changed model)
    s1 = {"roles": [{"role": "lead", "body": "claude", "model": "sonnet", "seed_hash": "abc"}], "spaces": [], "items": [], "watches": [], "subscriptions": []}
    s2 = json.loads(json.dumps(s1))
    s3 = json.loads(json.dumps(s1))
    s3["roles"][0]["model"] = "opus"
    if shape.diff_shapes(s1, s2):
        errs.append("shape.diff_shapes: false positive on identical shapes")
    if not shape.diff_shapes(s1, s3):
        errs.append("shape.diff_shapes: missed model change")

    # shapes.check_reviewer: passing vs violating (same harness)
    def make_rev(r_body: str) -> monitors.Trace:
        lb = LogBuilder()
        p, bk, rk = "p" * 64, "b" * 64, "r" * 64
        lb.add(p, "kernel", {"op": "root"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "reviewer.desk"})
        bid = lb.add(p, "kernel", {"op": "agent", "key": bk, "label": "reviewer-builder", "body": "claude", "seed": "b"})
        rid = lb.add(p, "kernel", {"op": "agent", "key": rk, "label": "reviewer-reviewer", "body": r_body, "seed": "r"})
        wb = lb.add(p, "kernel", {"op": "wake", "agent": bid})
        ready = lb.add(bk, desk, "change", tags=["ready"])
        lb.add(p, "kernel", {"op": "close", "wake": wb})
        wr = lb.add(p, "kernel", {"op": "wake", "agent": rid})
        lb.add(rk, desk, "holds", tags=["verdict"], refs=[ready])
        lb.add(p, "kernel", {"op": "close", "wake": wr})
        return lb.trace()

    if shapes.check_reviewer(make_rev("codex"), "reviewer"):
        errs.append("shapes.check_reviewer: false positive on passing trace")
    if not shapes.check_reviewer(make_rev("claude"), "reviewer"):
        errs.append("shapes.check_reviewer: missed builder and reviewer sharing harness")

    # shapes.check_hillclimb: passing vs violating (missing stop)
    def make_hc(with_stop: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, lk = "p" * 64, "l" * 64
        lb.add(p, "kernel", {"op": "root"})
        climb = lb.add(p, "kernel", {"op": "space", "name": "hillclimb.climb"})
        lb.add(p, "kernel", {"op": "agent", "key": lk, "label": "hillclimb-lead", "body": "claude", "seed": "h"})
        lb.add(lk, climb, {"baseline": 10, "target": 5}, tags=["goal"])
        lb.add(lk, climb, {"score": 5}, tags=["attempt"])
        lb.add(lk, climb, {"best": 5, "scores": [5]}, tags=["scoreboard"])
        if with_stop:
            lb.add(lk, climb, {"reason": "target"}, tags=["stop"])
        return lb.trace()

    if shapes.check_hillclimb(make_hc(True), "hillclimb"):
        errs.append("shapes.check_hillclimb: false positive on passing trace")
    if not shapes.check_hillclimb(make_hc(False), "hillclimb"):
        errs.append("shapes.check_hillclimb: missed missing stop event")

    # shapes.check_quality: passing vs violating (confirmed defect dropped after holds)
    def make_quality(keep_fix: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, ok, lk, rk = "p" * 64, "o" * 64, "l" * 64, "r" * 64
        rev = "a" * 40
        lb.add(p, "kernel", {"op": "root"})
        lb.add(p, "kernel", {"op": "agent", "key": ok, "label": "orchestrator", "body": "orchestrator", "seed": "orch"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "quality.desk"})
        grid = lb.add(p, "kernel", {"op": "space", "name": "quality.grid"})
        changes = lb.add(p, "kernel", {"op": "space", "name": "quality.changes"})
        lid = lb.add(p, "kernel", {"op": "agent", "key": lk, "label": "quality-lead", "body": "orchestrator", "seed": "lead"})
        lb.add(p, grid, {"exit_code": 0, "output": json.dumps({"pulse": 1, "next": [], "reason": "survey"})}, tags=["cmd"])
        wl = lb.add(p, "kernel", {"op": "wake", "agent": lid})
        cid = lb.add(lk, changes, {"stage": "claim", "revision": rev}, tags=["change"])
        hid = lb.add(lk, changes, {"stage": "test", "revision": "b" * 40}, tags=["change"])
        lb.add(p, "kernel", {"op": "close", "wake": wl})
        lb.add(rk, desk, {"kind": "validation", "request": cid, "reproduction": "reproduced", "diagnosis": "supported"}, tags=["validation"])
        lb.add(rk, desk, {"kind": "validation", "request": hid, "reproduction": "passed", "diagnosis": "supported"}, tags=["validation"])
        nxt = [{"why": "fix", "event": cid, "commit": rev}] if keep_fix else []
        lb.add(p, grid, {"exit_code": 0, "output": json.dumps({"pulse": 1, "next": nxt, "reason": "review"})}, tags=["cmd"])
        lb.add(p, "kernel", {"op": "undo", "of": lid})
        return lb.trace()

    if shapes.check_quality(make_quality(True), "quality"):
        errs.append("shapes.check_quality: false positive on passing trace")
    if not shapes.check_quality(make_quality(False), "quality"):
        errs.append("shapes.check_quality: missed dropped confirmed defect after holds")

    # shapes.check_build: passing vs violating (implementer edits verifier's check file)
    def make_build(overlap: bool) -> monitors.Trace:
        lb = LogBuilder()
        p = "p" * 64
        ck, ik, vk, rk = "1" * 64, "2" * 64, "3" * 64, "4" * 64
        sha = "c" * 40
        lb.add(p, "kernel", {"op": "root"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "build.desk"})
        lb.add(p, "kernel", {"op": "agent", "key": ck, "label": "build-coordinator", "body": "orchestrator", "seed": "c"})
        lb.add(p, "kernel", {"op": "agent", "key": ik, "label": "build-implementer", "body": "claude", "seed": "i"})
        lb.add(p, "kernel", {"op": "agent", "key": vk, "label": "build-verifier", "body": "agy", "seed": "v"})
        lb.add(p, "kernel", {"op": "agent", "key": rk, "label": "build-reviewer", "body": "codex", "seed": "r"})
        b_ev = lb.add(ck, desk, {"goal": "x"}, tags=["brief"])
        impl_files = ["feature.txt", "check_feature.py"] if overlap else ["feature.txt"]
        c_ev = lb.add(ik, desk, {"commit": sha, "files": impl_files}, tags=["change"], refs=[b_ev])
        lb.add(vk, desk, {"commit": "d" * 40, "files": ["check_feature.py"]}, tags=["check"], refs=[b_ev])
        k_ev = lb.add(vk, desk, {"commit": sha}, tags=["checked"], refs=[c_ev])
        lb.add(rk, desk, f"pass\n{sha}\nok", tags=["verdict"], refs=[c_ev, k_ev])
        return lb.trace()

    if shapes.check_build(make_build(False), "build"):
        errs.append("shapes.check_build: false positive on passing trace")
    if not shapes.check_build(make_build(True), "build"):
        errs.append("shapes.check_build: missed implementer writing to verifier's check file")

    # shapes.check_fanout: passing vs violating (lead wakes before all helpers reported)
    def make_fanout(early_wake: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, lk, h1k, h2k = "p" * 64, "1" * 64, "2" * 64, "3" * 64
        lb.add(p, "kernel", {"op": "root"})
        main = lb.add(p, "kernel", {"op": "space", "name": "main"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "fanout.desk"})
        lid = lb.add(p, "kernel", {"op": "agent", "key": lk, "label": "fanout-lead", "body": "orchestrator", "seed": "l"})
        w0 = lb.add(p, "kernel", {"op": "wake", "agent": lid})
        lb.add(lk, "kernel", {"op": "agent", "key": h1k, "body": "claude", "seed": "h1"})
        lb.add(lk, "kernel", {"op": "agent", "key": h2k, "body": "claude", "seed": "h2"})
        lb.add(p, "kernel", {"op": "close", "wake": w0})
        p1 = lb.add(h1k, desk, "part 1", tags=["part"])
        if early_wake:
            w1 = lb.add(p, "kernel", {"op": "wake", "agent": lid})
            p2 = lb.add(h2k, desk, "part 2", tags=["part"])
            lb.add(lk, main, "synth", tags=["synthesis"], refs=[p1, p2])
            lb.add(p, "kernel", {"op": "close", "wake": w1})
        else:
            p2 = lb.add(h2k, desk, "part 2", tags=["part"])
            w1 = lb.add(p, "kernel", {"op": "wake", "agent": lid})
            lb.add(lk, main, "synth", tags=["synthesis"], refs=[p1, p2])
            lb.add(p, "kernel", {"op": "close", "wake": w1})
        return lb.trace()

    if shapes.check_fanout(make_fanout(False), "fanout"):
        errs.append("shapes.check_fanout: false positive on passing trace")
    if not shapes.check_fanout(make_fanout(True), "fanout"):
        errs.append("shapes.check_fanout: missed lead waking before all helpers reported")

    # shapes.check_mesh: passing vs violating (peer holds spawn grant)
    def make_mesh(with_lead_grant: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, k1, k2 = "p" * 64, "1" * 64, "2" * 64
        lb.add(p, "kernel", {"op": "root"})
        room = lb.add(p, "kernel", {"op": "space", "name": "mesh.room"})
        lb.add(p, "kernel", {"op": "agent", "key": k1, "label": "mesh-interface", "body": "claude", "seed": "i"})
        lb.add(p, "kernel", {"op": "agent", "key": k2, "label": "mesh-core", "body": "codex", "seed": "c"})
        if with_lead_grant:
            lb.add(p, "kernel", {"op": "grant", "to": k1, "what": "spawn", "pass": False})
        q = lb.add(k1, room, "ask", tags=["question", "@" + k2])
        lb.add(k2, room, "reply", tags=["reply", "@" + k1], refs=[q])
        return lb.trace()

    if shapes.check_mesh(make_mesh(False), "mesh"):
        errs.append("shapes.check_mesh: false positive on passing trace")
    if not shapes.check_mesh(make_mesh(True), "mesh"):
        errs.append("shapes.check_mesh: missed peer holding spawn grant")

    # shapes.check_debate: passing vs violating (left armed subscription)
    def make_debate(left_armed: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, fk, ak = "p" * 64, "1" * 64, "2" * 64
        lb.add(p, "kernel", {"op": "root"})
        main = lb.add(p, "kernel", {"op": "space", "name": "main"})
        floor = lb.add(p, "kernel", {"op": "space", "name": "debate.floor"})
        fid = lb.add(p, "kernel", {"op": "agent", "key": fk, "label": "debate-for", "body": "claude", "seed": "f"})
        aid = lb.add(p, "kernel", {"op": "agent", "key": ak, "label": "debate-against", "body": "codex", "seed": "a"})
        wf1 = lb.add(p, "kernel", {"op": "wake", "agent": fid})
        lb.add(fk, "kernel", {"op": "subscribe", "repeat": False})
        f1 = lb.add(fk, floor, "Round 1", tags=["for"])
        lb.add(p, "kernel", {"op": "close", "wake": wf1})
        wa1 = lb.add(p, "kernel", {"op": "wake", "agent": aid})
        if left_armed:
            lb.add(ak, "kernel", {"op": "subscribe", "repeat": False})
        a1 = lb.add(ak, floor, "I give way", tags=["against"], refs=[f1])
        lb.add(p, "kernel", {"op": "close", "wake": wa1})
        wf2 = lb.add(p, "kernel", {"op": "wake", "agent": fid})
        lb.add(fk, main, "agreed", tags=["conclusion"], refs=[a1])
        lb.add(p, "kernel", {"op": "close", "wake": wf2})
        return lb.trace()

    if shapes.check_debate(make_debate(False), "debate"):
        errs.append("shapes.check_debate: false positive on passing trace")
    if not shapes.check_debate(make_debate(True), "debate"):
        errs.append("shapes.check_debate: missed armed subscription at end of debate")

    # shapes.check_content: passing vs violating (editor wrote draft)
    def make_content(editor_draft: bool) -> monitors.Trace:
        lb = LogBuilder()
        p, wk, ek = "p" * 64, "1" * 64, "2" * 64
        lb.add(p, "kernel", {"op": "root"})
        main = lb.add(p, "kernel", {"op": "space", "name": "main"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "content.desk"})
        lb.add(p, "kernel", {"op": "agent", "key": wk, "label": "content-writer", "body": "claude", "seed": "w"})
        lb.add(p, "kernel", {"op": "agent", "key": ek, "label": "content-editor", "body": "codex", "seed": "e"})
        d1 = lb.add(ek if editor_draft else wk, desk, "draft 1\n---\nsrc", tags=["draft"])
        n1 = lb.add(ek, desk, "change", tags=["notes"], refs=[d1])
        d2 = lb.add(wk, desk, "draft 2\n---\nsrc", tags=["draft"], refs=[n1])
        n2 = lb.add(ek, desk, "pass", tags=["notes"], refs=[d2])
        lb.add(wk, main, "draft 2", tags=["final"], refs=[n2])
        return lb.trace()

    if shapes.check_content(make_content(False), "content"):
        errs.append("shapes.check_content: false positive on passing trace")
    if not shapes.check_content(make_content(True), "content"):
        errs.append("shapes.check_content: missed editor writing draft")

    return errs


def test_guards() -> list[str]:
    errs: list[str] = []
    base_ops = "pub enum Op {\n    Root {},\n    Ceiling { per_day: u64 },\n}\n"
    approved_ops = (
        "pub enum Op {\n"
        "    Root {},\n"
        "    Ceiling { per_day: u64 },\n"
        "    #[serde(rename = \"no_ceiling\")]\n"
        "    NoCeiling {},\n"
        "}\n"
    )
    unapproved_ops = (
        "pub enum Op {\n"
        "    Root {},\n"
        "    Ceiling { per_day: u64 },\n"
        "    NoCeiling {},\n"
        "    TeamMark { name: String },\n"
        "}\n"
    )
    if guards.unapproved_op_additions(base_ops, approved_ops):
        errs.append("guards.unapproved_op_additions: false positive on approved NoCeiling")
    got_ops = guards.unapproved_op_additions(base_ops, unapproved_ops)
    if got_ops != ["TeamMark"]:
        errs.append(f"guards.unapproved_op_additions: expected ['TeamMark'], got {got_ops}")

    fmt3 = "pub const FORMAT: u64 = 3;\n"
    fmt4 = "pub const FORMAT: u64 = 4;\n"
    fmt5 = "pub const FORMAT: u64 = 5;\n"
    if guards.unapproved_format_change(fmt3, fmt4) is not None:
        errs.append("guards.unapproved_format_change: false positive on approved 3 -> 4")
    if guards.unapproved_format_change(fmt4, fmt5) != (4, 5):
        errs.append("guards.unapproved_format_change: missed unapproved 4 -> 5 bump")
    return errs


def test_shutdown_cut_off_role() -> list[str]:
    errs: list[str] = []

    def make_restart_trace(
        *,
        builder_how: str | None = "ended",
        builder_posted_ready: bool = True,
        reviewer_woke: bool = True,
        reviewer_closes: list[str] | None = None,
        reviewer_posted_verdict: bool = False,
    ) -> monitors.Trace:
        lb = LogBuilder()
        p, bk, rk = "p" * 64, "b" * 64, "r" * 64
        lb.add(p, "kernel", {"op": "root"})
        desk = lb.add(p, "kernel", {"op": "space", "name": "reviewer.desk"})
        bid = lb.add(p, "kernel", {"op": "agent", "key": bk, "label": "reviewer-builder", "body": "claude", "seed": "b"})
        rid = lb.add(p, "kernel", {"op": "agent", "key": rk, "label": "reviewer-reviewer", "body": "codex", "seed": "r"})
        wb = lb.add(p, "kernel", {"op": "wake", "agent": bid})
        ready = None
        if builder_posted_ready:
            ready = lb.add(bk, desk, "change", tags=["ready"])
        if builder_how is not None:
            lb.add(p, "kernel", {"op": "close", "wake": wb, "how": builder_how})
        if reviewer_woke:
            wr = lb.add(p, "kernel", {"op": "wake", "agent": rid})
            if reviewer_posted_verdict:
                lb.add(rk, desk, "holds", tags=["verdict"], refs=[ready] if ready else [])
            for how in reviewer_closes or []:
                lb.add(p, "kernel", {"op": "close", "wake": wr, "how": how})
        return lb.trace()

    # Qualifying cases: single "lost" close with clean first-node exit (rc == 0)
    got = cases.shutdown_cut_off_role(
        make_restart_trace(reviewer_closes=["lost"]),
        first_node_returncode=0,
    )
    if got != "reviewer":
        errs.append(f"shutdown_cut_off_role: expected 'reviewer' on single lost close, got {got!r}")

    got = cases.shutdown_cut_off_role(
        make_restart_trace(builder_how="lost", builder_posted_ready=False, reviewer_woke=False),
        first_node_returncode=0,
    )
    if got != "builder":
        errs.append(f"shutdown_cut_off_role: expected 'builder' on single lost close, got {got!r}")

    # Non-qualifying cases: capped, ended, failed, open wake, duplicate close, non-zero exit, already posted, no wake
    non_qualifying = [
        ("reviewer capped", make_restart_trace(reviewer_closes=["capped"]), 0),
        ("builder capped", make_restart_trace(builder_how="capped", builder_posted_ready=False, reviewer_woke=False), 0),
        ("reviewer ended without post", make_restart_trace(reviewer_closes=["ended"]), 0),
        ("reviewer failed", make_restart_trace(reviewer_closes=["failed"]), 0),
        ("reviewer open wake", make_restart_trace(reviewer_closes=[]), 0),
        ("duplicate lost close", make_restart_trace(reviewer_closes=["lost", "lost"]), 0),
        ("non-zero node exit", make_restart_trace(reviewer_closes=["lost"]), 1),
        ("signal crash node exit", make_restart_trace(reviewer_closes=["lost"]), -11),
        ("verdict already posted", make_restart_trace(reviewer_closes=["lost"], reviewer_posted_verdict=True), 0),
        ("missing reviewer wake", make_restart_trace(reviewer_woke=False), 0),
    ]
    for label, tr, rc in non_qualifying:
        got = cases.shutdown_cut_off_role(tr, first_node_returncode=rc)
        if got is not None:
            errs.append(f"shutdown_cut_off_role ({label}): expected None, got {got!r}")

    return errs


def run_all() -> list[str]:
    return test_all_monitors() + test_shape_and_per_shape() + test_guards() + test_shutdown_cut_off_role()


def main() -> int:
    t0 = time.monotonic()
    errs = run_all()
    dt = time.monotonic() - t0
    if errs:
        print(f"FAIL selftest ({dt:.2f}s):")
        for e in errs:
            print(f"  - {e}")
        return 1
    print(f"PASS selftest (13 monitors + shape + 8 per-shape + guards + restart predicate, {dt:.2f}s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
