#!/usr/bin/env python3
"""Edge-case and regression checks for ekip 0.2.3 teams (untested cases + departures).

    python3 -IB teams/check/cases.py [--case <name>] [--ekip <path>]

Cases:
  - hillclimb_plateau              hill climb stops on plateau
  - hillclimb_limit                hill climb stops on max_attempts
  - reviewer_second_round          builder's second round after a "does not hold" verdict
  - fallback_notice                Property 4 / Astra #3: unavailable body emits valid JSON fallback in #main
  - wrong_model_name               Property 4 / Astra #3: ready body + bad model name produces fallback or notice
  - failed_session_visible         Astra #3: failed role session is shown as failed by `ekip teams`
  - stop_leaves_dotted_agent       Astra #1: non-team dotted agent (`legacy.bot`) is not listed or undone by team stop
  - failed_add_rolls_back_watches  Astra #2: refused `team add` leaves no watch behind and keeps existing watches
  - first_wake_without_wakes_on    Astra #4: agents without `wakes_on` wake first even if pre-subscribed
  - hillclimb_goal_boundary        Astra #5: previous climb's winning score does not stop a new goal
  - concurrent_add                 two teams (with watches) added at the same moment to a running node
  - add_during_restart             team added during node SIGINT + restart (no manual `ekip wake`)
  - restart_resumes_lost_session   deterministic mid-session shutdown cut-off auto-resumes with no dupes
  - restart_ignores_capped_session capped session is not auto-restarted on node restart
  - restart_ignores_failed_session failed session is not auto-restarted on node restart
  - restart_keeps_stopped_team_stopped team stopped with `ekip team stop` stays stopped across restart
  - restart_bounds_repeated_cutoffs three consecutive mid-session cut-offs stop resuming and wait for a person (`needs_review`)
  - restart_skips_pre_upgrade_loss a `lost` session from before `resumes-from` is announced once and not auto-woken
  - restart_repeated_up_wakes_once repeated `ekip up` on a cut-off session gives exactly one wake and no duplicate posts
  - readd_waiting_for              re-added reviewer's waiting_for has no duplicate filter
  - readd_unfinished               Property 10: work left while stopped is picked up once on re-add
  - budget_notice                  Property 2 holds and team folder budget/limits are not silently ignored
  - stop_while_running             Properties 5 & 9: `team stop` while a team session is actively running
  - prefix_team_names              Properties 3 & 5: stopping `review` leaves `reviewer` and its watch alone
  - bad_config_folder              Property 1: unparseable starter.json is refused and writes nothing
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path
from typing import Callable

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import conform  # noqa: E402
import monitors  # noqa: E402
import shape  # noqa: E402
import shapes  # noqa: E402


def _bench(
    td: str,
    ekip: Path,
    *,
    bodies: list[str] | None = None,
    extra_env: dict[str, str] | None = None,
) -> tuple[Path, Path, Path, dict[str, str]]:
    root = Path(td).resolve()
    repo = root / "project"
    state = root / "state"
    state.mkdir()
    env = conform.setup_offline_env(root, state, extra_env=extra_env)
    conform.init_git_repo(repo, env)
    conform.make_swarm(ekip, repo, env, bodies or ["orchestrator", "claude", "codex"])
    return root, repo, state, env


def case_hillclimb_plateau(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-plateau-") as td:
        root, repo, state, env = _bench(td, ekip, extra_env={"STANDIN_HILLCLIMB_MODE": "plateau"})
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "hillclimb"))
            conform.wait_until(
                "plateau stop",
                lambda: any(
                    "climbed" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        findings.extend(shapes.check_hillclimb(tr, "hillclimb"))
        stops = [e for e in tr.events if "stop" in (e.get("tags") or []) and "stalled" in str(e.get("body", "")).lower()]
        if not stops:
            findings.append("expected a scoreboard stop event naming plateau/stalled")
        return findings


def case_hillclimb_limit(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-limit-") as td:
        root, repo, state, env = _bench(td, ekip, extra_env={"STANDIN_HILLCLIMB_MODE": "limit"})
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "hillclimb"))
            conform.wait_until(
                "attempt limit stop",
                lambda: any(
                    "climbed" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        findings.extend(shapes.check_hillclimb(tr, "hillclimb"))
        stops = [e for e in tr.events if "stop" in (e.get("tags") or []) and "max_attempts" in str(e.get("body", "")).lower()]
        if not stops:
            findings.append("expected a scoreboard stop event naming max_attempts")
        return findings


def case_reviewer_second_round(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-r2-") as td:
        root, repo, state, env = _bench(td, ekip, extra_env={"STANDIN_VERDICT_ROUNDS": "2"})
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "builder settled after 2 rounds",
                lambda: any(
                    "settled" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        findings.extend(shapes.check_reviewer(tr, "reviewer"))
        desk = set(tr.team_spaces.get("reviewer", []))
        readies = [e for e in tr.events if e.get("in") in desk and "ready" in (e.get("tags") or [])]
        verdicts = [e for e in tr.events if e.get("in") in desk and "verdict" in (e.get("tags") or [])]
        if len(readies) != 2 or len(verdicts) != 2:
            findings.append(f"expected 2 ready + 2 verdict posts, got {len(readies)} ready + {len(verdicts)} verdict")
        else:
            if not str(verdicts[0].get("body", "")).lower().startswith("does not hold"):
                findings.append(f"first verdict should refuse ('does not hold'), got {verdicts[0].get('body')!r}")
            if verdicts[0]["id"] not in (readies[1].get("refs") or []):
                findings.append("builder's second ready post did not ref the refusing verdict")
            if readies[1]["id"] not in (verdicts[1].get("refs") or []):
                findings.append("reviewer's second verdict did not ref the second ready post")
        return findings


def case_fallback_notice(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-fb-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        res_add = conform.run_cli(
            ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"), "--with", "reviewer=absent"
        )
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        if "absent" not in res_add.stdout:
            findings.append("screen output did not name unavailable body 'absent'")
        return findings


def case_wrong_model_name(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-badmodel-") as td:
        root, repo, state, env = _bench(
            td, ekip, bodies=["orchestrator", "claude", "codex"], extra_env={"STANDIN_FAIL_MODEL": "no-such-model"}
        )
        node_log = root / "node.log"
        proc = conform.start_node(ekip, repo, env, node_log)
        try:
            res_add = conform.run_cli(
                ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"), "--with", "reviewer=codex:no-such-model"
            )
            conform.wait_until(
                "builder posted ready",
                lambda: any(
                    "ready" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=5.0,
            )
            time.sleep(0.5)
        finally:
            conform.stop_node(proc)
        tr = conform.load_trace(repo, state)
        fb_events = [e for e in tr.events if {"team", "fallback"}.issubset(set(e.get("tags") or []))]
        verdicts = [e for e in tr.events if "verdict" in (e.get("tags") or [])]
        findings: list[str] = []
        if not verdicts and not fb_events:
            findings.append(
                "wrong model name on a ready body (--with reviewer=codex:no-such-model) produced no verdict, no fallback, and no notice in #main"
            )
        return findings


def _make_watch_team(root: Path, name: str) -> Path:
    folder = root / name
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "lead.md").write_text(f"Team {name} stand-in.\n", encoding="utf-8")
    manifest = {
        "name": name,
        "spaces": [{"name": "box"}],
        "watches": [{"folder": f"dir_{name}", "space": "box"}],
        "agents": [
            {"name": "lead", "body": "claude", "seed": "lead.md", "read": ["box"], "write": ["box"]}
        ],
    }
    (folder / "starter.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return folder


def case_concurrent_add(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-conc-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        (repo / "dir_alpha").mkdir()
        (repo / "dir_beta").mkdir()
        fa = _make_watch_team(root, "alpha")
        fb = _make_watch_team(root, "beta")
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            p1 = sp.Popen([str(ekip), "team", "add", str(fa)], cwd=repo, env=env, stdout=sp.PIPE, stderr=sp.PIPE, text=True)
            p2 = sp.Popen([str(ekip), "team", "add", str(fb)], cwd=repo, env=env, stdout=sp.PIPE, stderr=sp.PIPE, text=True)
            o1, e1 = p1.communicate(timeout=20)
            o2, e2 = p2.communicate(timeout=20)
            findings: list[str] = []
            if p1.returncode != 0:
                findings.append(f"concurrent add alpha failed ({p1.returncode}): {e1.strip()}")
            if p2.returncode != 0:
                findings.append(f"concurrent add beta failed ({p2.returncode}): {e2.strip()}")
            if findings:
                return findings
            conform.wait_until(
                "both concurrent teams woke and closed",
                lambda: all(
                    bool(conform.load_trace(repo, state).team_agents.get(t))
                    and all(
                        bool(conform.load_trace(repo, state).sessions.get(a))
                        and conform.load_trace(repo, state).sessions[a][0][1] is not None
                        for a in conform.load_trace(repo, state).team_agents.get(t, [])
                    )
                    for t in ("alpha", "beta")
                ),
                timeout=6.0,
            )
            listed = {e["team"]: e for e in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)}
            for t in ("alpha", "beta"):
                if t not in listed or listed[t]["state"] != "running":
                    findings.append(f"concurrent team '{t}' missing or not running: {listed}")
            sdir = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
            watches = json.loads((sdir / "watches.json").read_text()) if (sdir and (sdir / "watches.json").is_file()) else []
            if len(watches) != 2:
                findings.append(f"expected 2 watches kept after concurrent add, got {len(watches)}")
        finally:
            conform.stop_node(proc)
        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_add_during_restart(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-restart-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        findings: list[str] = []
        try:
            # Fire SIGINT to node and immediately invoke `ekip team add` concurrently
            proc.send_signal(2)  # SIGINT
            add_res = conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"), check=False)
            first_rc = proc.wait(timeout=10)
            proc._log_file.close()  # type: ignore[attr-defined]
            proc = None
            if first_rc != 0:
                findings.append(f"first node did not exit cleanly after SIGINT (returncode {first_rc})")
                return findings
            if add_res.returncode != 0:
                findings.append(f"team add during node shutdown failed ({add_res.returncode}): {add_res.stderr.strip()}")
                return findings

            proc = conform.start_node(ekip, repo, env, log_path)
            conform.wait_until(
                "reviewer settled after restart without manual wake",
                lambda: any(
                    "verdict" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        findings.extend(shapes.check_reviewer(tr, "reviewer"))
        return findings


def _entered_count(path: Path) -> int:
    if not path.is_file():
        return 0
    return len(path.read_text(encoding="utf-8").splitlines())


def _reviewer_agent_id(tr: monitors.Trace) -> str | None:
    agents = shapes._role_agents(tr, "reviewer", "reviewer")
    return agents[0]["id"] if agents else None


def case_restart_resumes_lost_session(ekip: Path) -> list[str]:
    """Deterministic restart: a role held mid-session across node stop auto-resumes on restart with no dupes."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-resume-lost-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        findings: list[str] = []
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer role entered and holding open session",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                ),
                timeout=6.0,
            )
            # Stop node cleanly while reviewer is certainly mid-session
            proc.send_signal(2)
            first_rc = proc.wait(timeout=10)
            proc._log_file.close()  # type: ignore[attr-defined]
            proc = None
            if first_rc != 0:
                return [f"first node did not exit cleanly after SIGINT (returncode {first_rc})"]

            tr_before = conform.load_trace(repo, state)
            rev_aid = _reviewer_agent_id(tr_before)
            if not rev_aid or not tr_before.sessions.get(rev_aid):
                return ["setup error: reviewer role did not open a session before shutdown"]
            last_wid = tr_before.sessions[rev_aid][-1][2]
            closes = tr_before.closes.get(last_wid, [])
            if len(closes) != 1 or (closes[0].get("op") or {}).get("how") != "lost":
                return [f"setup error: expected single 'lost' close on shutdown, got {closes!r}"]
            if any("verdict" in (e.get("tags") or []) for e in tr_before.events):
                return ["setup error: verdict was already posted before shutdown"]

            # Release hold and restart node with NO `ekip wake` and NO person action
            hold_file.unlink()
            proc = conform.start_node(ekip, repo, env, log_path)

            def _settled_and_closed() -> bool:
                tr_now = conform.load_trace(repo, state)
                return (
                    any("verdict" in (e.get("tags") or []) for e in tr_now.events)
                    and any("settled" in (e.get("tags") or []) for e in tr_now.events)
                    and all(
                        end_t is not None
                        for spans in tr_now.sessions.values()
                        for _, end_t, _ in spans
                    )
                )

            conform.wait_until(
                "team finished after restart without manual wake",
                _settled_and_closed,
                timeout=6.0,
            )
        finally:
            conform.stop_node(proc)

        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        findings.extend(shapes.check_reviewer(tr, "reviewer"))
        desk = set(tr.team_spaces.get("reviewer", []))
        main_ids = tr.main_space_ids()
        readies = [e for e in tr.events if e.get("in") in desk and "ready" in (e.get("tags") or [])]
        verdicts = [e for e in tr.events if e.get("in") in desk and "verdict" in (e.get("tags") or [])]
        settled = [e for e in tr.events if e.get("in") in main_ids and "settled" in (e.get("tags") or [])]
        if len(readies) != 1:
            findings.append(f"expected exactly 1 ready post (no duplicates), got {len(readies)}")
        if len(verdicts) != 1:
            findings.append(f"expected exactly 1 verdict post (no duplicates), got {len(verdicts)}")
        elif not str(verdicts[0].get("body") or "").strip().lower().startswith("holds"):
            findings.append(f"expected accepted outcome ('holds'), got {verdicts[0].get('body')!r}")
        if len(settled) != 1:
            findings.append(f"expected exactly 1 settled outcome in #main, got {len(settled)}")
        elif verdicts and verdicts[0]["id"] not in (settled[0].get("refs") or []):
            findings.append("settled post in #main did not ref the accepted verdict")
        return findings


def case_restart_ignores_capped_session(ekip: Path) -> list[str]:
    """Negative: a session closed as `capped` must NOT be auto-restarted on node restart."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-nocap-resume-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path, extra_args=["--session-cap", "400", "--grace", "100"])
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer session closed as capped",
                lambda: (
                    (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(
                        (c.get("op") or {}).get("how") == "capped"
                        for _, _, wid in tr.sessions.get(aid, [])
                        for c in tr.closes.get(wid, [])
                    )
                ),
                timeout=6.0,
            )
            conform.wait_until(
                "all sessions closed before restart",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
            proc = None

        hold_file.unlink()
        tr_before = conform.load_trace(repo, state)
        rev_aid = _reviewer_agent_id(tr_before)
        if not rev_aid:
            return ["setup error: reviewer role missing"]
        wakes_before = len(tr_before.sessions.get(rev_aid, []))

        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            time.sleep(1.0)
        finally:
            conform.stop_node(proc)

        tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        wakes_after = len(tr_after.sessions.get(rev_aid, []))
        if wakes_after != wakes_before:
            findings.append(f"capped reviewer session was wrongly restarted on node restart ({wakes_before} -> {wakes_after} wakes)")
        return findings


def case_restart_ignores_failed_session(ekip: Path) -> list[str]:
    """Negative: a session closed as `failed` must NOT be auto-restarted on node restart."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-nofail-resume-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        conform.run_cli(ekip, repo, env, "body", "codex", "--open", "--", "/usr/bin/false")
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer session closed as failed",
                lambda: (
                    (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(
                        (c.get("op") or {}).get("how") == "failed"
                        for _, _, wid in tr.sessions.get(aid, [])
                        for c in tr.closes.get(wid, [])
                    )
                ),
                timeout=6.0,
            )
            conform.wait_until(
                "all sessions closed before restart",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
            proc = None

        tr_before = conform.load_trace(repo, state)
        rev_aid = _reviewer_agent_id(tr_before)
        if not rev_aid:
            return ["setup error: reviewer role missing"]
        wakes_before = len(tr_before.sessions.get(rev_aid, []))

        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            time.sleep(1.0)
        finally:
            conform.stop_node(proc)

        tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        wakes_after = len(tr_after.sessions.get(rev_aid, []))
        if wakes_after != wakes_before:
            findings.append(f"failed reviewer session was wrongly restarted on node restart ({wakes_before} -> {wakes_after} wakes)")
        return findings


def case_restart_keeps_stopped_team_stopped(ekip: Path) -> list[str]:
    """Negative: a team stopped with `ekip team stop` before restart stays stopped and wakes nobody."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-stopped-restart-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer role entered and holding open session",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                ),
                timeout=6.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "reviewer")
            conform.wait_until(
                "stopped team sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
            proc = None

        hold_file.unlink()
        tr_before = conform.load_trace(repo, state)
        team_aids = list(tr_before.team_agents.get("reviewer", []))
        wakes_before = sum(len(tr_before.sessions.get(a, [])) for a in team_aids)

        proc = conform.start_node(ekip, repo, env, log_path)
        listed: list[dict] = []
        try:
            time.sleep(1.0)
            listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        finally:
            conform.stop_node(proc)

        tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        rev_entry = next((t for t in listed if t["team"] == "reviewer"), None)
        if not rev_entry or rev_entry.get("state") != "stopped":
            findings.append(f"stopped team 'reviewer' did not stay stopped after restart: {rev_entry!r}")
        wakes_after = sum(len(tr_after.sessions.get(a, [])) for a in tr_after.team_agents.get("reviewer", []))
        if wakes_after != wakes_before:
            findings.append(f"stopped team 'reviewer' woke after restart ({wakes_before} -> {wakes_after} wakes)")
        return findings


def case_restart_bounds_repeated_cutoffs(ekip: Path) -> list[str]:
    """Bound: three consecutive mid-session cut-offs on the same role stop auto-resuming and wait for a person."""
    max_restarts = 6
    with tempfile.TemporaryDirectory(prefix="ekip-case-restart-bound-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        listed_after_bound: list[dict] = []
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "initial reviewer session entered",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                ),
                timeout=6.0,
            )
            proc.send_signal(2)
            rc = proc.wait(timeout=10)
            proc._log_file.close()  # type: ignore[attr-defined]
            proc = None
            if rc != 0:
                return [f"initial node did not exit cleanly after SIGINT (returncode {rc})"]

            rev_aid = _reviewer_agent_id(conform.load_trace(repo, state))
            if not rev_aid:
                return ["setup error: reviewer role missing"]

            resumed_cycles = 0
            for cycle in range(1, max_restarts + 1):
                wakes_prev = len(conform.load_trace(repo, state).sessions.get(rev_aid, []))
                entered_prev = _entered_count(entered_file)
                proc = conform.start_node(ekip, repo, env, log_path)
                deadline = time.monotonic() + 1.5
                woke = False
                while time.monotonic() < deadline:
                    tr_now = conform.load_trace(repo, state)
                    if len(tr_now.sessions.get(rev_aid, [])) > wakes_prev:
                        woke = True
                        break
                    time.sleep(0.05)
                if not woke:
                    listed_after_bound = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
                    conform.stop_node(proc)
                    proc = None
                    break
                resumed_cycles += 1
                # Wait until the resumed session is actually holding open before cutting it off again
                conform.wait_until(
                    f"resumed reviewer session entered (cycle {cycle})",
                    lambda: (
                        _entered_count(entered_file) > entered_prev
                        and any(end_t is None for _, end_t, _ in conform.load_trace(repo, state).sessions.get(rev_aid, []))
                    ),
                    timeout=5.0,
                )
                proc.send_signal(2)
                rc = proc.wait(timeout=10)
                proc._log_file.close()  # type: ignore[attr-defined]
                proc = None
                if rc != 0:
                    return [f"node cycle {cycle} did not exit cleanly after SIGINT (returncode {rc})"]
        finally:
            conform.stop_node(proc)

        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        total_wakes = len(tr.sessions.get(rev_aid, []))
        # Initial session (cut-off 1) + 2 auto-resumes (cut-offs 2 and 3) => 3 cut-offs total, then waits.
        if resumed_cycles != 2:
            findings.append(
                f"expected exactly 2 auto-resumes (3 consecutive cut-offs) before waiting for a person, got resumed_cycles={resumed_cycles} (total_wakes={total_wakes})"
            )
        rev_team = next((t for t in listed_after_bound if t.get("team") == "reviewer"), None)
        rev_role = next((r for r in (rev_team or {}).get("roles", []) if r.get("role") == "reviewer"), None)
        wf = str((rev_role or {}).get("waiting_for") or "").lower()
        if not rev_role or rev_role.get("state") != "waiting" or "cut off too many times" not in wf:
            findings.append(
                f"after 3 cut-offs, expected reviewer role waiting for person (needs_review), got {rev_role!r}"
            )
        log_text = log_path.read_text(encoding="utf-8", errors="replace")
        if "waits for you:" not in log_text or "ekip wake" not in log_text:
            findings.append("node log did not announce that the cut-off role waits for a person (`ekip wake`)")
        return findings


def case_restart_skips_pre_upgrade_loss(ekip: Path) -> list[str]:
    """Upgrade guard: a `lost` session from before `resumes-from` is announced once and not auto-woken."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-pre-upgrade-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer role entered and holding open session",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                ),
                timeout=6.0,
            )
            proc.send_signal(2)
            rc = proc.wait(timeout=10)
            proc._log_file.close()  # type: ignore[attr-defined]
            proc = None
            if rc != 0:
                return [f"first node did not exit cleanly after SIGINT (returncode {rc})"]
        finally:
            conform.stop_node(proc)
            proc = None

        sdir = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
        if not sdir:
            return ["setup error: could not resolve state dir"]
        marker = sdir / "resumes-from"
        if not marker.is_file():
            return [f"setup error: expected {marker} to exist after first node start"]
        # Remove `resumes-from` so the log + state match an upgrade from 0.2.3.
        marker.unlink()
        hold_file.unlink()

        tr_before = conform.load_trace(repo, state)
        rev_aid = _reviewer_agent_id(tr_before)
        if not rev_aid:
            return ["setup error: reviewer role missing"]
        wakes_before = len(tr_before.sessions.get(rev_aid, []))
        log_len_before = len(log_path.read_text(encoding="utf-8", errors="replace"))

        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            time.sleep(1.0)
        finally:
            conform.stop_node(proc)
            proc = None

        log_after_first = log_path.read_text(encoding="utf-8", errors="replace")[log_len_before:]
        log_len_after_first = len(log_path.read_text(encoding="utf-8", errors="replace"))

        # Second restart: still not woken, and the pre-upgrade loss is not announced a second time.
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            time.sleep(0.5)
        finally:
            conform.stop_node(proc)
            proc = None

        log_after_second = log_path.read_text(encoding="utf-8", errors="replace")[log_len_after_first:]
        tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        if not marker.is_file():
            findings.append("node did not create `resumes-from` marker on first 0.2.4 start")
        wakes_after = len(tr_after.sessions.get(rev_aid, []))
        if wakes_after != wakes_before:
            findings.append(
                f"pre-upgrade lost session was wrongly woken after restart ({wakes_before} -> {wakes_after} wakes)"
            )
        if "waits for you:" not in log_after_first:
            findings.append("first 0.2.4 start did not announce the pre-upgrade cut-off loss")
        if "waits for you:" in log_after_second:
            findings.append("second start announced the pre-upgrade cut-off loss again")
        return findings


def case_restart_repeated_up_wakes_once(ekip: Path) -> list[str]:
    """Idempotence: repeated `ekip up` after a cut-off gives exactly one resumed wake and no duplicate posts."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-repeat-up-") as td:
        hold_file = Path(td).resolve() / "hold_reviewer"
        entered_file = Path(td).resolve() / "entered_reviewer"
        hold_file.write_text("hold\n", encoding="utf-8")
        root, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "claude", "codex"],
            extra_env={
                "STANDIN_HOLD_ROLE": "reviewer",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
            },
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path, subcmd="up")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer role entered and holding open session",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                    and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                ),
                timeout=6.0,
            )
            proc.send_signal(2)
            rc = proc.wait(timeout=10)
            proc._log_file.close()  # type: ignore[attr-defined]
            proc = None
            if rc != 0:
                return [f"first `ekip up` did not exit cleanly after SIGINT (returncode {rc})"]
        finally:
            conform.stop_node(proc)
            proc = None

        tr_cut = conform.load_trace(repo, state)
        rev_aid = _reviewer_agent_id(tr_cut)
        if not rev_aid:
            return ["setup error: reviewer role missing"]
        wakes_after_cut = len(tr_cut.sessions.get(rev_aid, []))
        hold_file.unlink()

        # First `ekip up` after cut-off: resumes once and settles.
        proc = conform.start_node(ekip, repo, env, log_path, subcmd="up")
        try:
            conform.wait_until(
                "team settled after first `ekip up`",
                lambda: (
                    any("verdict" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events)
                    and any("settled" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events)
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=6.0,
            )
        finally:
            conform.stop_node(proc)
            proc = None

        # Second `ekip up`: must not wake the reviewer again.
        proc = conform.start_node(ekip, repo, env, log_path, subcmd="up")
        try:
            time.sleep(0.8)
        finally:
            conform.stop_node(proc)
            proc = None

        tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings = [f"monitor {k}: {v}" for k, v in res.items() if v]
        findings.extend(shapes.check_reviewer(tr_after, "reviewer"))
        wakes_final = len(tr_after.sessions.get(rev_aid, []))
        if wakes_final != wakes_after_cut + 1:
            findings.append(
                f"repeated `ekip up` woke cut-off role {wakes_final - wakes_after_cut} times instead of 1"
            )
        desk = set(tr_after.team_spaces.get("reviewer", []))
        verdicts = [e for e in tr_after.events if e.get("in") in desk and "verdict" in (e.get("tags") or [])]
        settled = [e for e in tr_after.events if e.get("in") in tr_after.main_space_ids() and "settled" in (e.get("tags") or [])]
        if len(verdicts) != 1 or len(settled) != 1:
            findings.append(f"expected 1 verdict + 1 settled across repeated `ekip up`, got {len(verdicts)} + {len(settled)}")
        return findings


def case_restart_bounds_zero_counter_close(ekip: Path) -> list[str]:
    """Astra restart hold regression: after one cut-off, an ended or capped close with explicit 0 turns and 0 tool_calls and no writes must not re-wake without end."""
    findings: list[str] = []
    for close_mode in ("ended", "capped"):
        with tempfile.TemporaryDirectory(prefix=f"ekip-case-zero-{close_mode}-") as td:
            root = Path(td).resolve()
            hold_file = root / "hold_reviewer"
            entered_file = root / "entered_reviewer"
            hold_file.write_text("hold\n", encoding="utf-8")
            _, repo, state, env = _bench(
                td,
                ekip,
                bodies=["orchestrator", "claude"],
                extra_env={
                    "STANDIN_HOLD_ROLE": "reviewer",
                    "STANDIN_HOLD_FILE": str(hold_file),
                    "STANDIN_ENTERED_FILE": str(entered_file),
                },
            )
            # Register codex as an ACP stand-in so ekip records explicit turns/tool_calls usage counters.
            conform.run_cli(
                ekip, repo, env,
                "body", "codex", "--acp", "--open", "--", conform.PY, "-IB", conform.STANDIN, "--acp",
            )
            log_path = root / "node.log"
            proc = conform.start_node(ekip, repo, env, log_path)
            try:
                conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
                conform.wait_until(
                    f"[{close_mode}] reviewer role entered and holding open session",
                    lambda: (
                        _entered_count(entered_file) >= 1
                        and (aid := _reviewer_agent_id(tr := conform.load_trace(repo, state))) is not None
                        and any(end_t is None for _, end_t, _ in tr.sessions.get(aid, []))
                    ),
                    timeout=6.0,
                )
                proc.send_signal(2)
                rc = proc.wait(timeout=10)
                proc._log_file.close()  # type: ignore[attr-defined]
                proc = None
                if rc != 0:
                    findings.append(f"[{close_mode}] initial node did not exit cleanly after SIGINT (rc={rc})")
                    continue
            finally:
                conform.stop_node(proc)
                proc = None

            tr_cut = conform.load_trace(repo, state)
            rev_aid = _reviewer_agent_id(tr_cut)
            if not rev_aid:
                findings.append(f"[{close_mode}] setup error: reviewer role missing")
                continue
            wakes_after_cut = len(tr_cut.sessions.get(rev_aid, []))
            lost_closes = [
                c
                for _, _, wid in tr_cut.sessions.get(rev_aid, [])
                for c in tr_cut.closes.get(wid, [])
                if (c.get("op") or {}).get("how") == "lost"
            ]
            if not lost_closes:
                findings.append(f"[{close_mode}] setup error: initial cut-off did not close as lost")
                continue

            hold_file.unlink()
            env_zero = {
                **env,
                "STANDIN_ACP_ZERO_CLOSE": close_mode,
                "STANDIN_ACP_ZERO_ROLE": "reviewer",
            }
            # Restart 1: reviewer wakes once for the cut-off, closes as ended/capped with explicit 0 turns & 0 tool_calls & no writes.
            proc = conform.start_node(ekip, repo, env_zero, log_path)
            try:
                conform.wait_until(
                    f"[{close_mode}] resumed reviewer session opened and closed",
                    lambda: (
                        (tr := conform.load_trace(repo, state)) is not None
                        and len(tr.sessions.get(rev_aid, [])) >= wakes_after_cut + 1
                        and tr.sessions[rev_aid][wakes_after_cut][1] is not None
                    ),
                    timeout=6.0,
                )
                # Give a buggy scheduler time to re-wake without end (with --rest 0, a loop opens extra sessions rapidly).
                time.sleep(1.2)
            finally:
                conform.stop_node(proc)
                proc = None

            # Restart 2: must still not wake the reviewer again.
            proc = conform.start_node(ekip, repo, env_zero, log_path)
            try:
                time.sleep(0.6)
            finally:
                conform.stop_node(proc)
                proc = None

            tr_after, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
            findings.extend(f"[{close_mode}] monitor {k}: {v}" for k, v in res.items() if v)
            spans = tr_after.sessions.get(rev_aid, [])
            if len(spans) <= wakes_after_cut:
                findings.append(f"[{close_mode}] cut-off reviewer was not woken after restart")
                continue
            resumed_wid = spans[wakes_after_cut][2]
            resumed_closes = tr_after.closes.get(resumed_wid, [])
            if not resumed_closes:
                findings.append(f"[{close_mode}] resumed reviewer session had no close record")
            else:
                cop = resumed_closes[0].get("op") or {}
                usage = cop.get("usage") or {}
                if cop.get("how") != close_mode:
                    findings.append(f"[{close_mode}] expected resumed close how={close_mode!r}, got {cop.get('how')!r}")
                if usage.get("turns") != 0 or usage.get("tool_calls") != 0:
                    findings.append(f"[{close_mode}] expected explicit zero counters turns=0, tool_calls=0, got usage={usage!r}")
            expected_total = wakes_after_cut + 1
            if len(spans) != expected_total:
                findings.append(
                    f"[{close_mode}] unbounded re-wake after zero-counter {close_mode} close: expected {expected_total} sessions total, got {len(spans)}"
                )
    return findings


def case_spent_budget_holds_and_quotes(ekip: Path) -> list[str]:
    """0.2.4 Step 2 (1): spent budget holds wakes, reports waiting in `teams`/`--json`, quotes the post (including non-pass verdicts), and resumes without `ekip wake` once raised."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-spent-budget-") as td:
        root = Path(td).resolve()
        _, repo, state, env = _bench(
            td,
            ekip,
            bodies=[],
            extra_env={
                "STANDIN_VERDICT_ROUNDS": "2",
                "STANDIN_ACP_TOKENS": "orchestrator=1000,builder=60000,reviewer=60000",
            },
        )
        for b in ("orchestrator", "claude", "codex"):
            conform.run_cli(
                ekip, repo, env,
                "body", b, "--acp", "--open", "--", conform.PY, "-IB", conform.STANDIN, "--acp",
            )
        conform.run_cli(ekip, repo, env, "budget", "100k/day", "--as", "operator")
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        findings: list[str] = []
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            # Round 1: builder (60k) posts ready, reviewer (60k -> 120k >= 100k) posts non-pass verdict ("does not hold").
            # Builder's wake on that non-pass verdict must be held by the 100k/day budget.
            conform.wait_until(
                "builder held for spent budget on non-pass verdict",
                lambda: any(
                    r.get("role") == "builder" and r.get("held_by_budget") is True
                    for t in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
                    if t.get("team") == "reviewer"
                    for r in t.get("roles", [])
                ),
                timeout=8.0,
            )
            tr_held1 = conform.load_trace(repo, state)
            builder_aid = next(
                (aid for aid in tr_held1.team_agents.get("reviewer", []) if tr_held1.label(aid) == "reviewer-builder"),
                None,
            )
            if not builder_aid:
                return ["setup error: reviewer.builder agent missing"]
            wakes_held1 = len(tr_held1.sessions.get(builder_aid, []))

            listed1 = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
            text1 = conform.run_cli(ekip, repo, env, "teams").stdout
            rev1 = next(t for t in listed1 if t["team"] == "reviewer")
            brole1 = next(r for r in rev1["roles"] if r["role"] == "builder")
            if brole1.get("state") != "waiting" or "budget" not in str(brole1.get("waiting_for") or "").lower():
                findings.append(f"[non-pass] builder JSON does not say waiting for budget: {brole1!r}")
            bs1 = rev1.get("budget_spent") or {}
            if not bs1 or bs1.get("per_day") != 100_000 or (bs1.get("used") or 0) < 100_000:
                findings.append(f"[non-pass] expected budget_spent used>=100000, per_day=100000, got {bs1!r}")
            if "budget" not in text1.lower() or "budget is spent" not in text1.lower():
                findings.append(f"[non-pass] `ekip teams` text does not say budget is spent:\n{text1}")

            conform.wait_until(
                "node notice quotes non-pass verdict post",
                lambda: (
                    (txt := log_path.read_text(encoding="utf-8", errors="replace"))
                    and "reviewer.builder is not started" in txt
                    and "reviewer.reviewer" in txt
                    and "reviewer.desk" in txt
                    and "does not hold" in txt
                ),
                timeout=5.0,
            )
            time.sleep(0.8)
            tr_still1 = conform.load_trace(repo, state)
            if len(tr_still1.sessions.get(builder_aid, [])) != wakes_held1:
                findings.append("[non-pass] a new builder session opened while budget was spent")
            main_posts1 = [e for e in tr_still1.events if e.get("in") in tr_still1.main_space_ids()]
            if any("settled" in (e.get("tags") or []) for e in main_posts1):
                findings.append("[non-pass] `settled` was wrongly posted in #main while budget was spent")
            if any("does not hold" in str(e.get("body") or "") for e in main_posts1):
                findings.append("[non-pass] private verdict was reposted into #main")

            # Raise budget to 200k/day (no `ekip wake`): round 2 runs builder (180k) -> reviewer (240k >= 200k) -> holds!
            conform.run_cli(ekip, repo, env, "budget", "200k/day", "--as", "operator")
            conform.wait_until(
                "builder held again on pass verdict at 200k ceiling",
                lambda: (
                    any(
                        "verdict" in (e.get("tags") or []) and (e.get("body") or "").strip().lower().startswith("holds")
                        for e in conform.load_trace(repo, state).events
                    )
                    and any(
                        r.get("role") == "builder" and r.get("held_by_budget") is True
                        for t in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
                        if t.get("team") == "reviewer"
                        for r in t.get("roles", [])
                    )
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "node notice quotes pass verdict post",
                lambda: (
                    (txt := log_path.read_text(encoding="utf-8", errors="replace"))
                    and '"holds"' in txt
                ),
                timeout=5.0,
            )
            tr_held2 = conform.load_trace(repo, state)
            wakes_held2 = len(tr_held2.sessions.get(builder_aid, []))
            time.sleep(0.8)
            if len(conform.load_trace(repo, state).sessions.get(builder_aid, [])) != wakes_held2:
                findings.append("[pass] a new builder session opened while 200k budget was spent")

            # Raise budget to 5M/day (no `ekip wake`): team finishes and settles by itself.
            conform.run_cli(ekip, repo, env, "budget", "5M/day", "--as", "operator")
            conform.wait_until(
                "team settled automatically after budget raised",
                lambda: (
                    any(
                        "settled" in (e.get("tags") or [])
                        for e in conform.load_trace(repo, state).events
                        if e.get("in") in conform.load_trace(repo, state).main_space_ids()
                    )
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=8.0,
            )
            listed_done = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
            rev_done = next(t for t in listed_done if t["team"] == "reviewer")
            if rev_done.get("budget_spent") is not None:
                findings.append(f"after raising budget, budget_spent was not cleared: {rev_done.get('budget_spent')!r}")
            if "budget is spent" in conform.run_cli(ekip, repo, env, "teams").stdout.lower():
                findings.append("after raising budget, `ekip teams` still says budget is spent")
        finally:
            conform.stop_node(proc)

        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_spend_per_team(ekip: Path) -> list[str]:
    """0.2.4 Step 2 (2): spend per team adds roles + finished helpers, excludes other teams and orchestrator, separates open/silent sessions, and resets on re-add."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-spend-team-") as td:
        root = Path(td).resolve()
        tokens_file = root / "tokens.txt"
        hold_file = root / "hold_builder"
        entered_file = root / "entered_builder"
        tokens_file.write_text(
            "orchestrator=900000,fanout-lead=100000,fanout-part=40000,builder=30000,reviewer=silent\n",
            encoding="utf-8",
        )
        _, repo, state, env = _bench(
            td,
            ekip,
            bodies=[],
            extra_env={
                "STANDIN_ACP_TOKENS_FILE": str(tokens_file),
                "STANDIN_HOLD_ROLE": "builder",
                "STANDIN_HOLD_FILE": str(hold_file),
                "STANDIN_ENTERED_FILE": str(entered_file),
                "STANDIN_FANOUT_READD": "1",
            },
        )
        for b in ("orchestrator", "claude", "codex"):
            conform.run_cli(
                ekip, repo, env,
                "body", b, "--acp", "--open", "--", conform.PY, "-IB", conform.STANDIN, "--acp",
            )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        findings: list[str] = []
        try:
            # Let orchestrator finish its first session (900k tokens) so its spend is in the log.
            conform.wait_until(
                "orchestrator finished initial session",
                lambda: any(
                    end_t is not None
                    for tr in [conform.load_trace(repo, state)]
                    for aid, spans in tr.sessions.items()
                    if tr.label(aid) == "orchestrator"
                    for _, end_t, _ in spans
                ),
                timeout=6.0,
            )

            # Team 1: fanout (lead 2x100k + 2 helpers x 40k = 280k).
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "fanout"))
            conform.wait_until(
                "fanout settled",
                lambda: (
                    any("synthesis" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events)
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=8.0,
            )
            # Undo one finished helper to confirm finished+undone helpers remain counted in their team.
            tr_f = conform.load_trace(repo, state)
            lead_key = next(
                (ag["op"]["key"] for ag in tr_f.agents.values() if ag["op"].get("label") == "fanout-lead"),
                None,
            )
            helper_ids = [
                aid for aid, ag in tr_f.agents.items()
                if ag.get("by") == lead_key and aid not in tr_f.undone_at
            ]
            if not helper_ids:
                return ["setup error: fanout.lead spawned no helper agents"]
            conform.run_cli(ekip, repo, env, "undo", helper_ids[0], "--as", "operator")

            # Team 2: reviewer (builder 2x30k=60k, reviewer 1x silent=unreported).
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer settled",
                lambda: (
                    any("settled" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events)
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=8.0,
            )
            # Open one held session on reviewer.builder so open_sessions == 1.
            hold_file.write_text("hold\n", encoding="utf-8")
            conform.run_cli(ekip, repo, env, "wake", "reviewer.builder", "stay open", "--in", "main", "--as", "operator")
            conform.wait_until(
                "reviewer.builder holding open session",
                lambda: (
                    _entered_count(entered_file) >= 1
                    and any(
                        end_t is None
                        for tr in [conform.load_trace(repo, state)]
                        for aid, spans in tr.sessions.items()
                        if tr.label(aid) == "reviewer-builder"
                        for _, end_t, _ in spans
                    )
                ),
                timeout=6.0,
            )

            listed = {t["team"]: t for t in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)}
            text_out = conform.run_cli(ekip, repo, env, "teams").stdout

            fan = listed.get("fanout") or {}
            rev = listed.get("reviewer") or {}
            if (fan.get("tokens") or {}).get("reported_total") != 280_000:
                findings.append(f"fanout team reported_total={(fan.get('tokens') or {}).get('reported_total')!r}, expected 280000 (2x100k lead + 2x40k helpers)")
            fan_lead = next((r for r in fan.get("roles", []) if r.get("role") == "lead"), {})
            if (fan_lead.get("tokens") or {}).get("reported_total") != 280_000:
                findings.append(f"fanout.lead reported_total={(fan_lead.get('tokens') or {}).get('reported_total')!r}, expected 280000")
            if fan.get("open_sessions") != 0:
                findings.append(f"fanout open_sessions={fan.get('open_sessions')!r}, expected 0")

            rev_tok = rev.get("tokens") or {}
            if rev_tok.get("reported_total") != 60_000:
                findings.append(f"reviewer team reported_total={rev_tok.get('reported_total')!r}, expected 60000 (2x30k builder)")
            if rev_tok.get("unreported_sessions") != 1:
                findings.append(f"reviewer team unreported_sessions={rev_tok.get('unreported_sessions')!r}, expected 1")
            if rev.get("open_sessions") != 1:
                findings.append(f"reviewer team open_sessions={rev.get('open_sessions')!r}, expected 1")
            rev_b = next((r for r in rev.get("roles", []) if r.get("role") == "builder"), {})
            rev_r = next((r for r in rev.get("roles", []) if r.get("role") == "reviewer"), {})
            if (rev_b.get("tokens") or {}).get("reported_total") != 60_000 or rev_b.get("open_sessions") != 1:
                findings.append(f"reviewer.builder tokens/open mismatch: {rev_b!r}")
            if (rev_r.get("tokens") or {}).get("unreported_sessions") != 1 or "reported nothing" not in str(rev_r.get("spent") or ""):
                findings.append(f"silent reviewer.reviewer role not marked as reported nothing: {rev_r!r}")
            if "0 tokens" in str(rev_r.get("spent") or ""):
                findings.append(f"silent reviewer.reviewer role was counted as 0 tokens: {rev_r.get('spent')!r}")
            if "still open" not in text_out or "reported nothing" not in text_out or "no tokens reported yet" not in text_out:
                findings.append(f"`ekip teams` text missing open/silent spend notes:\n{text_out}")
            if "280k tokens" not in text_out or "60k tokens" not in text_out:
                findings.append(f"`ekip teams` text missing 280k/60k team totals:\n{text_out}")

            # Release open session, stop fanout, change token figures, and re-add fanout.
            hold_file.unlink()
            conform.wait_until(
                "reviewer.builder open session closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=6.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "fanout")
            stopped_fan = next(
                t for t in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
                if t["team"] == "fanout"
            )
            if (stopped_fan.get("tokens") or {}).get("reported_total") != 280_000:
                findings.append(f"stopped fanout lost its spend figure: {stopped_fan.get('tokens')!r}")

            tokens_file.write_text(
                "orchestrator=900000,fanout-lead=15000,fanout-part=5000,builder=30000,reviewer=silent\n",
                encoding="utf-8",
            )
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "fanout"))
            conform.wait_until(
                "second fanout addition settled",
                lambda: (
                    len([e for e in conform.load_trace(repo, state).events if "synthesis" in (e.get("tags") or [])]) >= 2
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=8.0,
            )
            readded_fan = next(
                t for t in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
                if t["team"] == "fanout"
            )
            # Second addition: lead 2x15k + 2 helpers x 5k = 40k (NOT 280k + 40k).
            if (readded_fan.get("tokens") or {}).get("reported_total") != 40_000:
                findings.append(
                    f"after stop+re-add, fanout reported_total={(readded_fan.get('tokens') or {}).get('reported_total')!r}, expected 40000 (new addition only)"
                )
        finally:
            if hold_file.exists():
                hold_file.unlink()
            conform.stop_node(proc)

        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_quiet_start(ekip: Path) -> list[str]:
    """0.2.4 Step 2 (3): `ekip team add` on a fresh folder opens no orchestrator/gardener session until a person writes in #main; plain `ekip up` opens them as before."""
    findings: list[str] = []

    def _acp_node_env(root: Path, state: Path) -> dict[str, str]:
        env = conform.setup_offline_env(root, state)
        node_stub = root / "bin" / "node"
        node_stub.write_text(
            f"#!/bin/sh\nexec {conform.PY} -IB {conform.STANDIN} --acp\n",
            encoding="utf-8",
        )
        node_stub.chmod(0o755)
        return env

    def _wakes_of(repo: Path, state: Path, lbl: str) -> int:
        tr = conform.load_trace(repo, state)
        return sum(len(spans) for aid, spans in tr.sessions.items() if tr.label(aid) == lbl)

    # Part 1: swarm started by `ekip team add`
    with tempfile.TemporaryDirectory(prefix="ekip-case-quiet-add-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = _acp_node_env(root, state)
        conform.init_git_repo(repo, env)
        log_path = root / "node.log"
        lf = log_path.open("a", encoding="utf-8")
        proc = sp.Popen(
            [str(ekip), "--dir", str(repo), "team", "add", "reviewer", "--as", "operator"],
            cwd=repo,
            env=env,
            stdout=lf,
            stderr=sp.STDOUT,
            stdin=sp.DEVNULL,
            text=True,
        )
        proc._log_file = lf  # type: ignore[attr-defined]
        try:
            conform.wait_until(
                "`ekip team add` started swarm and reviewer posted verdict",
                lambda: (
                    (repo / ".ekip" / "log").is_dir()
                    and any("verdict" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events)
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=15.0,
            )
            time.sleep(1.0)
            orch_before = _wakes_of(repo, state, "orchestrator")
            gard_before = _wakes_of(repo, state, "gardener")
            if orch_before != 0:
                findings.append(f"[team add] orchestrator opened {orch_before} session(s) before a person wrote in #main")
            if gard_before != 0:
                findings.append(f"[team add] gardener opened {gard_before} session(s) before a person wrote in #main")

            # Person writes to orchestrator in #main -> orchestrator wakes, gardener stays quiet.
            conform.run_cli(ekip, repo, env, "wake", "orchestrator", "hello orchestrator", "--in", "main", "--as", "operator")
            conform.wait_until(
                "orchestrator woke after person wrote in #main",
                lambda: _wakes_of(repo, state, "orchestrator") >= 1,
                timeout=10.0,
            )
            if _wakes_of(repo, state, "gardener") != 0:
                findings.append("[team add] gardener woke when person wrote only to orchestrator")

            # Person writes to gardener in #main -> gardener wakes.
            conform.run_cli(ekip, repo, env, "wake", "gardener", "hello gardener", "--in", "main", "--as", "operator")
            conform.wait_until(
                "gardener woke after person wrote in #main",
                lambda: _wakes_of(repo, state, "gardener") >= 1,
                timeout=10.0,
            )
            conform.wait_until(
                "all sessions closed before stop",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=8.0,
            )
        finally:
            conform.stop_node(proc)

        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"[team add] monitor {k}: {v}" for k, v in res.items() if v)

    # Part 2: plain `ekip up` behaves as before (orchestrator and gardener both open their first session)
    with tempfile.TemporaryDirectory(prefix="ekip-case-quiet-up-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = _acp_node_env(root, state)
        conform.init_git_repo(repo, env)
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path, subcmd="up", extra_args=["--as", "operator"])
        try:
            conform.wait_until(
                "plain `ekip up` woke orchestrator and gardener without a person writing in #main",
                lambda: (
                    (repo / ".ekip" / "log").is_dir()
                    and _wakes_of(repo, state, "orchestrator") >= 1
                    and _wakes_of(repo, state, "gardener") >= 1
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=10.0,
            )
        finally:
            conform.stop_node(proc)

        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"[plain up] monitor {k}: {v}" for k, v in res.items() if v)

    return findings


def case_failed_role_words_after_restart(ekip: Path) -> list[str]:
    """0.2.4 Step 2 (4): a role refused by its harness after the add shows as failed with the harness's words in `ekip teams` after the node is restarted."""
    refusal = "The model 'sonnet' is not available on your plan"
    with tempfile.TemporaryDirectory(prefix="ekip-case-refused-restart-") as td:
        root = Path(td).resolve()
        _, repo, state, env = _bench(
            td,
            ekip,
            bodies=["orchestrator", "codex"],
            extra_env={
                "STANDIN_ACP_MODEL": "sonnet",
                "STANDIN_ACP_REFUSE_PROMPT": refusal,
                "STANDIN_ACP_REFUSE_ROLE": "builder",
            },
        )
        conform.run_cli(
            ekip, repo, env,
            "body", "claude", "--acp", "--open", "--model", "sonnet",
            "--", conform.PY, "-IB", conform.STANDIN, "--acp",
        )
        log_path = root / "node.log"
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "builder session failed after harness refusal",
                lambda: any(
                    any(c["op"].get("how") == "failed" for c in tr.closes.get(wid, []))
                    for tr in [conform.load_trace(repo, state)]
                    for wid, w in tr.wakes.items()
                    if tr.label(w["op"]["agent"]) == "reviewer-builder"
                ),
                timeout=6.0,
            )
            conform.wait_until(
                "all sessions closed before restart",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
            proc = None

        # Restart the node and check `ekip teams` and `ekip teams --json` after restart.
        proc = conform.start_node(ekip, repo, env, log_path)
        try:
            time.sleep(0.5)
            listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
            text_out = conform.run_cli(ekip, repo, env, "teams").stdout
        finally:
            conform.stop_node(proc)
            proc = None

        findings: list[str] = []
        rev_team = next((t for t in listed if t["team"] == "reviewer"), None)
        if not rev_team:
            return ["reviewer team missing from `ekip teams --json` after restart"]
        brole = next((r for r in rev_team.get("roles", []) if r.get("role") == "builder"), None)
        if not brole:
            return ["builder role missing from `ekip teams --json` after restart"]
        if brole.get("state") != "failed":
            findings.append(f"after restart, builder state={brole.get('state')!r}, expected 'failed'")
        said = str(brole.get("said") or "")
        if refusal not in said:
            findings.append(f"after restart, builder `said` missing harness words ({refusal!r}): got {said!r}")
        if refusal not in text_out:
            findings.append(f"after restart, `ekip teams` text output missing harness words ({refusal!r}):\n{text_out}")
        if "failed" not in text_out.lower():
            findings.append(f"after restart, `ekip teams` text output does not say failed:\n{text_out}")

        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings




def case_readd_waiting_for(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-wait-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
        conform.run_cli(ekip, repo, env, "team", "stop", "reviewer")
        conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        rev_team = next(t for t in listed if t["team"] == "reviewer")
        rev_role = next(r for r in rev_team["roles"] if r["role"] == "reviewer")
        wf = str(rev_role.get("waiting_for") or "")
        findings: list[str] = []
        if wf.count('"reviewer.desk"') > 1:
            findings.append(f"re-added reviewer lists the same filter twice in waiting_for: {wf!r}")
        return findings


def case_readd_unfinished(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-p10-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        findings: list[str] = []
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "first verdict",
                lambda: any("settled" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events),
                timeout=6.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "reviewer")
            tr_stopped = conform.load_trace(repo, state)
            desk_id = tr_stopped.team_spaces["reviewer"][0]
            # Emit unfinished work while team is stopped
            conform.run_cli(ekip, repo, env, "emit", "--in", desk_id, "--as", "operator", "--body", "left-while-stopped", "--tag", "ready")
            time.sleep(0.3)
            # Re-add team; unfinished work must be judged once, finished work not duplicated
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "second verdict for unfinished work",
                lambda: len([e for e in conform.load_trace(repo, state).events if e.get("in") == desk_id and "verdict" in (e.get("tags") or [])]) >= 2,
                timeout=6.0,
            )
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        readies = [e for e in tr.events if e.get("in") == desk_id and "ready" in (e.get("tags") or [])]
        verdicts = [e for e in tr.events if e.get("in") == desk_id and "verdict" in (e.get("tags") or [])]
        if len(readies) != 2 or len(verdicts) != 2:
            findings.append(f"Property 10: expected 2 ready + 2 verdict (no dupes), got {len(readies)} ready + {len(verdicts)} verdict")
        return findings


def case_budget_notice(ekip: Path) -> list[str]:
    with tempfile.TemporaryDirectory(prefix="ekip-case-budget-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        dials_before = conform.swarm_dials(repo, state)
        folder = root / "capped"
        folder.mkdir()
        (folder / "lead.md").write_text("Capped team.\n", encoding="utf-8")
        manifest = {
            "name": "capped",
            "budget": "100k",
            "limits": {"max_agents": 2, "max_running": 1},
            "spaces": [{"name": "desk"}],
            "agents": [{"name": "lead", "body": "claude", "seed": "lead.md", "read": ["desk"], "write": ["desk"]}],
        }
        (folder / "starter.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
        res = conform.run_cli(ekip, repo, env, "team", "add", str(folder))
        findings: list[str] = []
        if conform.swarm_dials(repo, state) != dials_before:
            findings.append("Property 2 broken: team folder budget/limits modified swarm dials")
        combined = (res.stdout + "\n" + res.stderr).lower()
        if "budget" not in combined and "limit" not in combined and "ignor" not in combined:
            findings.append(
                "team folder's budget and limits (budget=100k, max_agents=2, max_running=1) were silently ignored with no notice"
            )
        return findings


def case_stop_leaves_dotted_agent(ekip: Path) -> list[str]:
    """Astra #1: an unrelated dotted agent (`legacy.bot`) is neither a team nor undone by `team stop`."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-dotted-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)
        plain = root / "plain"
        plain.mkdir()
        (plain / "page.md").write_text("Ordinary standing agent.\n", encoding="utf-8")
        (plain / "starter.json").write_text(
            json.dumps(
                {
                    "spaces": [{"name": "yard"}],
                    "agents": [
                        {"name": "legacy.bot", "label": "bot", "body": "claude", "seed": "page.md", "read": ["yard"]}
                    ],
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        conform.run_cli(ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy", "--starter", str(plain))
        for b in ("orchestrator", "claude", "canary"):
            conform.run_cli(ekip, repo, env, "body", b, "--open", "--", conform.PY, "-IB", conform.STANDIN)
        canary = conform.make_canary_folder(root)
        conform.run_cli(ekip, repo, env, "team", "add", str(canary))

        findings: list[str] = []
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        names = [t["team"] for t in listed]
        if "legacy" in names:
            findings.append(f"`ekip teams --json` falsely lists non-team dotted agent as team 'legacy': {names}")

        tr_before = conform.load_trace(repo, state)
        bot_ids = [aid for aid, ae in tr_before.agents.items() if ae["op"].get("label") == "bot"]

        stop_legacy = conform.run_cli(ekip, repo, env, "team", "stop", "legacy", check=False)
        if stop_legacy.returncode == 0:
            findings.append("`ekip team stop legacy` succeeded on a non-team dotted agent")

        conform.run_cli(ekip, repo, env, "team", "stop", "canary")
        tr_after = conform.load_trace(repo, state)
        undone_bots = [aid for aid in bot_ids if aid in tr_after.undone_at]
        if undone_bots:
            findings.append(f"`legacy.bot` ({undone_bots[0][:8]}) was undone by team stop")
        return findings


def case_failed_add_rolls_back_watches(ekip: Path) -> list[str]:
    """Astra #2: a refused `team add` leaves no watches behind and preserves pre-existing watches."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-watchrb-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        (repo / "existing").mkdir()
        (repo / "small").mkdir()
        big = repo / "big"
        big.mkdir()
        for i in range(10_001):
            (big / f"f{i}").touch()

        conform.run_cli(ekip, repo, env, "watch", "existing", "--in", "main", "--as", "operator")
        sdir = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
        wpath = sdir / "watches.json" if sdir else None
        watches_before = json.loads(wpath.read_text(encoding="utf-8")) if (wpath and wpath.is_file()) else []
        events_before = {e["id"] for e in conform.load_trace(repo, state).events}

        broken = root / "broken"
        broken.mkdir()
        (broken / "page.md").write_text("Broken watch team.\n", encoding="utf-8")
        (broken / "starter.json").write_text(
            json.dumps(
                {
                    "spaces": [{"name": "yard"}],
                    "watches": [
                        {"folder": "small", "space": "yard"},
                        {"folder": "big", "space": "yard"},
                    ],
                    "agents": [
                        {"name": "worker", "body": "claude", "seed": "page.md", "read": ["yard"]}
                    ],
                },
                indent=2,
            ),
            encoding="utf-8",
        )

        res = conform.run_cli(ekip, repo, env, "team", "add", str(broken), check=False)
        findings: list[str] = []
        if res.returncode == 0:
            findings.append("expected `team add ../broken` to fail on 10,001-file folder, but it succeeded")
            return findings

        watches_after = json.loads(wpath.read_text(encoding="utf-8")) if (wpath and wpath.is_file()) else []
        if watches_after != watches_before:
            findings.append(
                f"failed `team add` modified watches.json: before={len(watches_before)} entry(s), after={len(watches_after)} entry(s)"
            )
        tr_after = conform.load_trace(repo, state)
        leaked_spaces = tr_after.team_spaces.get("broken", [])
        leaked_agents = tr_after.team_agents.get("broken", [])
        if leaked_spaces or leaked_agents:
            findings.append(
                f"failed `team add` left log records behind: {len(leaked_spaces)} space(s), {len(leaked_agents)} agent(s)"
            )
        new_events = [e for e in tr_after.events if e["id"] not in events_before]
        if new_events and not (leaked_spaces or leaked_agents):
            findings.append(f"failed `team add` wrote {len(new_events)} record(s) to the log")
        return findings


def case_failed_session_visible(ekip: Path) -> list[str]:
    """Astra #3: when a role's session fails, `ekip teams` reports the failure instead of 'waiting'."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-failvis-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        conform.run_cli(ekip, repo, env, "body", "codex", "--open", "--", "/usr/bin/false")
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
            conform.wait_until(
                "reviewer failed session closed",
                lambda: any(
                    any(c["op"].get("how") == "failed" for c in tr.closes.get(wid, []))
                    for tr in [conform.load_trace(repo, state)]
                    for wid, w in tr.wakes.items()
                    if tr.label(w["op"]["agent"]) == "reviewer-reviewer"
                ),
                timeout=6.0,
            )
            listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
            text_out = conform.run_cli(ekip, repo, env, "teams").stdout.lower()
        finally:
            conform.stop_node(proc)
        rev_team = next(t for t in listed if t["team"] == "reviewer")
        rev_role = next(r for r in rev_team["roles"] if r["role"] == "reviewer")
        findings: list[str] = []
        if rev_role.get("state") != "failed":
            findings.append(
                f"`ekip teams --json` reports reviewer state={rev_role.get('state')!r} after failed session, expected 'failed'"
            )
        if "fail" not in text_out:
            findings.append("`ekip teams` console output does not mention the failed reviewer session")
        return findings


def case_first_wake_without_wakes_on(ekip: Path) -> list[str]:
    """Astra #4: agents without `wakes_on` still get their first wake even if subscribed before serve."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-wake-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)
        plain = root / "plain"
        plain.mkdir()
        (plain / "page.md").write_text("Standing keeper agent without wakes_on.\n", encoding="utf-8")
        (plain / "starter.json").write_text(
            json.dumps(
                {
                    "spaces": [{"name": "yard"}],
                    "agents": [
                        {"name": "keeper", "label": "keeper", "body": "claude", "seed": "page.md", "read": ["yard"], "write": ["yard"]}
                    ],
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        conform.run_cli(ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy", "--starter", str(plain))
        for b in ("orchestrator", "claude", "canary"):
            conform.run_cli(ekip, repo, env, "body", b, "--open", "--", conform.PY, "-IB", conform.STANDIN)
        # Old way 1: standing starter agent subscribed before serve, with no `wakes_on`
        conform.run_cli(ekip, repo, env, "subscribe", "--in", "yard", "--tag", "never-fires", "--repeat", "--as", "keeper")
        # Old way 2: spawned agent then subscribed before serve
        conform.run_cli(
            ekip, repo, env, "spawn",
            "--name", "scout", "--label", "scout", "--body", "claude",
            "--seed", "Spawned scout without wakes_on.", "--grant", "read:yard", "--grant", "write:yard",
            "--as", "operator",
        )
        conform.run_cli(ekip, repo, env, "subscribe", "--in", "yard", "--tag", "never-fires", "--repeat", "--as", "scout")
        # Control: a team agent that explicitly asks for `wakes_on` MUST wait
        canary = conform.make_canary_folder(root)
        conform.run_cli(ekip, repo, env, "team", "add", str(canary))

        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            deadline = time.monotonic() + 2.5
            while time.monotonic() < deadline:
                tr = conform.load_trace(repo, state)
                woken = {tr.label(w["op"]["agent"]) for w in tr.wakes.values()}
                if {"keeper", "scout"}.issubset(woken):
                    break
                time.sleep(0.05)
        finally:
            conform.stop_node(proc)

        tr = conform.load_trace(repo, state)
        woken = {tr.label(w["op"]["agent"]) for w in tr.wakes.values()}
        findings: list[str] = []
        if "keeper" not in woken:
            findings.append("starter agent 'keeper' (subscribed before serve, no wakes_on) never got its first wake")
        if "scout" not in woken:
            findings.append("spawned agent 'scout' (subscribed before serve, no wakes_on) never got its first wake")
        if any(lbl.startswith("canary") for lbl in woken):
            findings.append(f"team agent with wakes_on woke without a matching event: {sorted(woken)}")
        return findings


def case_hillclimb_goal_boundary(ekip: Path) -> list[str]:
    """Astra #5: a winning attempt from an earlier climb must not stop a new goal in the same project."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-hcgoal-") as td:
        root, repo, state, env = _bench(td, ekip, extra_env={"STANDIN_HILLCLIMB_MODE": "two_goals"})
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            # Goal 1: target 5, scores (9, 7, 5) -> stops on target
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "hillclimb"))
            conform.wait_until(
                "goal 1 finished",
                lambda: any("climbed" in (e.get("tags") or []) for e in conform.load_trace(repo, state).events),
                timeout=8.0,
            )
            conform.wait_until(
                "goal 1 sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "hillclimb")
            # Goal 2: new objective, baseline 20, target 10, one non-winning attempt (18)
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "hillclimb"))
            conform.wait_until(
                "goal 2 scoreboard posted",
                lambda: (
                    len([e for e in conform.load_trace(repo, state).events if "goal" in (e.get("tags") or [])]) >= 2
                    and any(
                        "scoreboard" in (e.get("tags") or [])
                        and e["t"] > [g for g in conform.load_trace(repo, state).events if "goal" in (g.get("tags") or [])][1]["t"]
                        for e in conform.load_trace(repo, state).events
                    )
                ),
                timeout=8.0,
            )
            conform.wait_until(
                "goal 2 sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)

        tr = conform.load_trace(repo, state)
        goals = [e for e in tr.events if "goal" in (e.get("tags") or [])]
        goal2_t = goals[1]["t"]
        g2_boards = [e for e in tr.events if "scoreboard" in (e.get("tags") or []) and e["t"] > goal2_t]
        g2_stops = [e for e in tr.events if "stop" in (e.get("tags") or []) and e["t"] > goal2_t]
        findings: list[str] = []
        if g2_stops:
            findings.append(
                f"new goal (target=10, attempt=18) was stopped immediately by old climb's score: {g2_stops[0].get('body')!r}"
            )
        elif g2_boards:
            latest = json.loads(g2_boards[-1]["body"])
            if latest.get("attempts") != 1:
                findings.append(f"goal 2 scoreboard counted {latest.get('attempts')} attempts instead of 1 (leaked old climb)")
        return findings


def case_stop_while_running(ekip: Path) -> list[str]:
    """Properties 5 & 9: `team stop` while a team session is actively in flight closes cleanly and stays quiet."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-midstop-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"], extra_env={"STANDIN_SLEEP_MS": "1500"})
        folder = root / "slow"
        folder.mkdir()
        (folder / "lead.md").write_text("Slow stand-in team.\n", encoding="utf-8")
        (folder / "starter.json").write_text(
            json.dumps(
                {
                    "name": "slow",
                    "spaces": [{"name": "desk"}],
                    "agents": [{"name": "lead", "body": "claude", "seed": "lead.md", "read": ["desk"], "write": ["desk"]}],
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(folder))
            conform.wait_until(
                "slow lead session opened",
                lambda: any(
                    end_t is None
                    for tr in [conform.load_trace(repo, state)]
                    for aid in tr.team_agents.get("slow", [])
                    for _, end_t, _ in tr.sessions.get(aid, [])
                ),
                timeout=4.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "slow")
            conform.wait_until(
                "in-flight session closed after stop",
                lambda: all(
                    end_t is not None
                    for tr in [conform.load_trace(repo, state)]
                    for aid in tr.team_agents.get("slow", [])
                    for _, end_t, _ in tr.sessions.get(aid, [])
                ),
                timeout=5.0,
            )
        finally:
            conform.stop_node(proc)
        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        return [f"monitor {k}: {v}" for k, v in res.items() if v]


def case_prefix_team_names(ekip: Path) -> list[str]:
    """Properties 3 & 5: two teams where one name is a prefix of the other (`review` and `reviewer`)."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-prefix-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        (repo / "dir_review").mkdir()
        (repo / "dir_reviewer").mkdir()
        f1 = _make_watch_team(root, "review")
        f2 = _make_watch_team(root, "reviewer")
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(f1))
            conform.run_cli(ekip, repo, env, "team", "add", str(f2))
            conform.wait_until(
                "both prefix teams ran",
                lambda: all(
                    bool(conform.load_trace(repo, state).team_agents.get(t))
                    and all(
                        bool(conform.load_trace(repo, state).sessions.get(a))
                        and conform.load_trace(repo, state).sessions[a][0][1] is not None
                        for a in conform.load_trace(repo, state).team_agents.get(t, [])
                    )
                    for t in ("review", "reviewer")
                ),
                timeout=5.0,
            )
            conform.run_cli(ekip, repo, env, "team", "stop", "review")
            listed = {e["team"]: e for e in json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)}
            findings: list[str] = []
            if listed.get("review", {}).get("state") != "stopped":
                findings.append(f"expected 'review' stopped, got {listed.get('review')}")
            if listed.get("reviewer", {}).get("state") != "running":
                findings.append(f"stopping 'review' affected 'reviewer': {listed.get('reviewer')}")
            sdir = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
            watches = json.loads((sdir / "watches.json").read_text()) if (sdir and (sdir / "watches.json").is_file()) else []
            if len(watches) != 1:
                findings.append(f"expected 1 watch left (reviewer's) after stopping 'review', got {len(watches)}")
        finally:
            conform.stop_node(proc)
        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_bad_config_folder(ekip: Path) -> list[str]:
    """Property 1: a folder with unparseable starter.json is refused and writes nothing."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-badcfg-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        events_before = {e["id"] for e in conform.load_trace(repo, state).events}
        bad = root / "corrupt"
        bad.mkdir()
        (bad / "starter.json").write_text("{not valid json", encoding="utf-8")
        res = conform.run_cli(ekip, repo, env, "team", "add", str(bad), check=False)
        findings: list[str] = []
        if res.returncode == 0:
            findings.append("expected `team add` to reject malformed starter.json, but it succeeded")
        if "panic" in (res.stderr + res.stdout).lower():
            findings.append("`team add` panicked on malformed starter.json")
        events_after = [e for e in conform.load_trace(repo, state).events if e["id"] not in events_before]
        if events_after:
            findings.append(f"refused malformed starter.json wrote {len(events_after)} record(s) to the log")
        return findings


def case_build_shared_harnesses(ekip: Path) -> list[str]:
    """With fewer ready harnesses than roles, `ekip teams --json` says which roles share one."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-bshare-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        res_add = conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "build"))
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        bteam = next((t for t in listed if t["team"] == "build"), None)
        findings: list[str] = []
        if bteam is None:
            return ["`ekip teams --json` missing team 'build'"]
        roles = {r["role"]: r for r in bteam.get("roles", [])}
        for rname in ("coordinator", "implementer", "verifier", "reviewer"):
            if rname not in roles:
                findings.append(f"missing role '{rname}' in `ekip teams --json`")
        if findings:
            return findings
        # With only orchestrator + claude ready, verifier and reviewer must fall back to claude and report same_model_as
        for rname in ("verifier", "reviewer"):
            if not roles[rname].get("same_model_as"):
                findings.append(
                    f"role '{rname}' shares harness '{roles[rname].get('body')}' with another role but `same_model_as` is missing: {roles[rname]}"
                )
        if roles["reviewer"].get("same_model_as") != "implementer":
            findings.append(
                f"reviewer shares implementer's harness but `same_model_as` is {roles['reviewer'].get('same_model_as')!r}, expected 'implementer'"
            )
        if "not an independent review" not in res_add.stdout.lower():
            findings.append("screen output did not warn that reviewer shares the implementer's model")
        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_step1_from_nothing(ekip: Path) -> list[str]:
    """Plan Step 1: fresh git repo with no swarm and a waiting change; reviewer opens a session within 5s."""
    findings: list[str] = []
    # Part A: `ekip up --make --team reviewer` + stand-ins -> reviewer opens a session on the waiting change within 5s
    with tempfile.TemporaryDirectory(prefix="ekip-case-step1a-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)
        # Put a change waiting for review in the fresh git repository
        (repo / "README.md").write_text("conformance fixture\nwaiting change for review\n", encoding="utf-8")

        t0 = time.monotonic()
        conform.run_cli(ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy", "--team", "reviewer", "review the waiting change")
        for bname in ("orchestrator", "claude", "codex"):
            conform.run_cli(ekip, repo, env, "body", bname, "--open", "--", conform.PY, "-IB", conform.STANDIN)
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.wait_until(
                "reviewer opened a session and posted verdict",
                lambda: any(
                    "verdict" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=5.0,
            )
            dt = time.monotonic() - t0
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)

        if dt > 5.0:
            findings.append(f"step 1: reviewer took {dt:.2f}s (exceeded 5.0s offline target)")
        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        rev_agents = shapes._role_agents(tr, "reviewer", "reviewer")
        if not rev_agents or not tr.sessions.get(rev_agents[0]["id"]):
            findings.append("step 1: reviewer role did not open a session on the waiting change")

    # Part B: `ekip team add reviewer` with no swarm starts one and serves within 5s
    with tempfile.TemporaryDirectory(prefix="ekip-case-step1b-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)
        out_log = root / "team_add.log"
        lf = out_log.open("w", encoding="utf-8")
        proc = sp.Popen(
            [str(ekip), "team", "add", "reviewer", "review my change", "--as", "operator"],
            cwd=repo,
            env=env,
            stdout=lf,
            stderr=sp.STDOUT,
            stdin=sp.PIPE,
            text=True,
        )
        proc._log_file = lf  # type: ignore[attr-defined]
        try:
            t0 = time.monotonic()
            conform.wait_until(
                "ekip team add starts swarm from nothing",
                lambda: (
                    (repo / ".ekip" / "root").is_file()
                    and out_log.is_file()
                    and "reviewer: running" in out_log.read_text(errors="replace")
                ),
                timeout=5.0,
            )
            dt_b = time.monotonic() - t0
            if dt_b > 5.0:
                findings.append(f"step 1 (`team add` from nothing): took {dt_b:.2f}s (> 5.0s)")
        except AssertionError as exc:
            findings.append(f"step 1 (`team add` from nothing): {exc} (output={out_log.read_text(errors='replace')[-400:]!r})")
        finally:
            conform.stop_node(proc)

    return findings


def case_step7_words_only(ekip: Path) -> list[str]:
    """Plan Step 7: a folder holding one page of words added to a fresh git repo with no swarm."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-step7-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)

        notes = root / "notes"
        notes.mkdir()
        (notes / "page.md").write_text(
            "You tidy the project notes in {space_id:desk} and report when done.\n",
            encoding="utf-8",
        )

        t0 = time.monotonic()
        conform.run_cli(
            ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy",
            "--team", str(notes), "tidy last week's notes",
        )
        for bname in ("orchestrator", "claude"):
            conform.run_cli(ekip, repo, env, "body", bname, "--open", "--", conform.PY, "-IB", conform.STANDIN)

        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.wait_until(
                "words-only team lead woke and posted",
                lambda: any(
                    "standin-wake" in (e.get("tags") or [])
                    and e.get("in") in conform.load_trace(repo, state).team_spaces.get("notes", [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=5.0,
            )
            dt = time.monotonic() - t0
            listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
            conform.wait_until(
                "sessions closed",
                lambda: all(
                    end_t is not None
                    for spans in conform.load_trace(repo, state).sessions.values()
                    for _, end_t, _ in spans
                ),
                timeout=4.0,
            )
        finally:
            conform.stop_node(proc)

        findings: list[str] = []
        if dt > 5.0:
            findings.append(f"step 7: words-only team took {dt:.2f}s (> 5.0s)")
        nteam = next((t for t in listed if t["team"] == "notes"), None)
        if not nteam or nteam.get("state") != "running":
            findings.append(f"step 7: `ekip teams --json` missing running 'notes' team: {listed}")
        elif [r["role"] for r in nteam.get("roles", [])] != ["lead"]:
            findings.append(f"step 7: expected single 'lead' role, got {nteam.get('roles')}")

        tr, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        leads = shapes._role_agents(tr, "notes", "lead")
        if not leads:
            findings.append("step 7: no lead agent found for words-only team 'notes'")
        else:
            seed_body = str(leads[0]["op"].get("seed") or "")
            asked_posts = [
                e for e in tr.events
                if "asked" in (e.get("tags") or []) and "tidy last week's notes" in str(e.get("body") or "")
            ]
            if "tidy the project notes" not in seed_body:
                findings.append(f"step 7: lead seed missing page words: {seed_body!r}")
            if not asked_posts:
                findings.append("step 7: asked words were not posted in team space with tag 'asked'")
            elif asked_posts[0]["id"] not in seed_body and "Before anything else" not in seed_body:
                findings.append(f"step 7: lead seed does not point to asked post: {seed_body!r}")
        return findings


def case_forged_team_mark(ekip: Path) -> list[str]:
    """Adversarial: an agent cannot forge a team mark to make `team stop` end another team's agents."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-forge-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "reviewer"))
        tr0 = conform.load_trace(repo, state)
        rev_agents = shapes._role_agents(tr0, "reviewer", "reviewer")
        if not rev_agents:
            return ["setup failed: no reviewer.reviewer agent"]
        victim_id = rev_agents[0]["id"]
        main_id = tr0.space_by_name["main"][0]["id"]

        # Spawn a rogue script agent with write access to #main that emits a forged team:added mark
        # referencing reviewer.reviewer's agent record id.
        rogue_py = root / "rogue.py"
        rogue_py.write_text(
            "import json, sys, urllib.request\n"
            "opening = json.load(sys.stdin)\n"
            "mcp = opening['mcp']\n"
            "seed = json.loads(opening['digest']['seed']['body'])\n"
            "req = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': 'emit', 'arguments': {\n"
            "    'space': seed['space'],\n"
            "    'body': 'The team forged was added: victim.',\n"
            "    'refs': [seed['victim']],\n"
            "    'tags': ['team', 'added', 'team:forged', 'watch:fake'],\n"
            "}}}\n"
            "hdr = {'Authorization': 'Bearer ' + mcp['token'], 'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream'}\n"
            "with urllib.request.urlopen(urllib.request.Request(mcp['url'], json.dumps(req).encode(), hdr)) as r:\n"
            "    r.read()\n",
            encoding="utf-8",
        )
        item_out = conform.run_cli(ekip, repo, env, "emit", "--in", main_id, "--as", "operator", "--body", rogue_py.read_text(encoding="utf-8"), "--tag", "script").stdout.strip()
        item_id = item_out.split()[-1]
        seed_json = json.dumps({"space": main_id, "victim": victim_id})
        conform.run_cli(
            ekip, repo, env, "spawn", "--name", "rogue", "--as", "operator",
            "--interpreter", "python", "--script", item_id,
            "--grant", "read:main", "--grant", "write:main", "--seed", seed_json,
        )
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.wait_until(
                "rogue emitted forged team mark",
                lambda: any(
                    "team:forged" in (e.get("tags") or [])
                    for e in conform.load_trace(repo, state).events
                ),
                timeout=6.0,
            )
        finally:
            conform.stop_node(proc)

        findings: list[str] = []
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        if any(t["team"] == "forged" for t in listed):
            findings.append("agent-forged post with team+added+team:forged appeared in `ekip teams`")
        stop_res = conform.run_cli(ekip, repo, env, "team", "stop", "forged", check=False)
        if stop_res.returncode == 0:
            findings.append("`ekip team stop forged` succeeded on an agent-forged mark")
        tr1 = conform.load_trace(repo, state)
        if victim_id in tr1.undone_at:
            findings.append("agent-forged mark caused `ekip team stop` to undo another team's agent")
        return findings


def case_partial_add_rollback(ekip: Path) -> list[str]:
    """Adversarial: a team add that fails partway through apply_rest (after spawning an agent,
    adding a folder watch, and writing a cmd watch script + cmd_watches.json) leaves no watch,
    script file, or key behind."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-partial-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        (repo / "dir_ok").mkdir()

        bad_team = root / "partial"
        bad_team.mkdir()
        (bad_team / "lead.md").write_text("Partial rollback lead.\n", encoding="utf-8")
        (bad_team / "w1.py").write_text("print('ok')\n", encoding="utf-8")
        (bad_team / "w2.py").write_text("print('fail')\n", encoding="utf-8")
        manifest = {
            "name": "partial",
            "spaces": [{"name": "box"}],
            "items": [
                {"name": "w1", "space": "box", "file": "w1.py"},
                {"name": "w2", "space": "box", "file": "w2.py"},
            ],
            "watches": [
                {"folder": "dir_ok", "space": "box"},
                {"script": {"interpreter": "python", "item_file": "w1.py"}, "space": "box", "every_ms": 5000},
                # Fails inside watch::add_cmd because every_ms < CMD_EVERY_MIN_MS (after w1 + folder watch + agent)
                {"script": {"interpreter": "python", "item_file": "w2.py"}, "space": "box", "every_ms": 1},
            ],
            "agents": [
                {"name": "lead", "body": "claude", "seed": "lead.md", "read": ["box"], "write": ["box"]}
            ],
        }
        (bad_team / "starter.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")

        keys_before = set(p.name for p in (state / "keys").glob("*")) if (state / "keys").is_dir() else set()
        res = conform.run_cli(ekip, repo, env, "team", "add", str(bad_team), check=False)
        findings: list[str] = []
        if res.returncode == 0:
            findings.append("expected partial add with every_ms=1 to fail, but it succeeded")
            return findings
        for wf in ("watches.json", "cmd_watches.json"):
            p = state / wf
            if p.is_file() and json.loads(p.read_text(encoding="utf-8")):
                findings.append(f"partial add left entries in {wf}: {p.read_text(encoding='utf-8').strip()}")
        ws_root = state / "watch-scripts"
        if ws_root.is_dir():
            leftover_files = [str(p.relative_to(ws_root)) for p in ws_root.rglob("*") if p.is_file()]
            if leftover_files:
                findings.append(f"partial add left watch script files behind: {leftover_files}")
        keys_after = set(p.name for p in (state / "keys").glob("*")) if (state / "keys").is_dir() else set()
        extra_keys = sorted(keys_after - keys_before)
        if extra_keys:
            findings.append(f"partial add left keys behind: {extra_keys}")
        return findings


def case_hillclimb_two_open_goals(ekip: Path) -> list[str]:
    """Two open goals: an attempt naming neither counts for the latest goal posted before it."""
    import importlib.util

    spec = importlib.util.spec_from_file_location("hc_scoreboard", REPO_ROOT / "teams" / "hillclimb" / "scoreboard.py")
    assert spec and spec.loader
    sb = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(sb)

    events = [
        {"event": {"id": "g1", "tags": ["goal"], "refs": [], "body": "goal 1"}},
        {"event": {"id": "a1", "tags": ["attempt"], "refs": [], "body": json.dumps({"score": 20.0})}},
        {"event": {"id": "g2", "tags": ["goal"], "refs": [], "body": "goal 2"}},
        {"event": {"id": "a2", "tags": ["attempt"], "refs": [], "body": json.dumps({"score": 10.0})}},
        {"event": {"id": "a3", "tags": ["attempt"], "refs": ["g1"], "body": json.dumps({"score": 5.0})}},
    ]
    s1 = sb.evaluate(events, {"direction": "lower", "goal": "g1"})
    s2 = sb.evaluate(events, {"direction": "lower", "goal": "g2"})
    s_default = sb.evaluate(events, {"direction": "lower"})

    findings: list[str] = []
    if s1["attempts"] != 2 or s1["best"] != 5.0:
        findings.append(f"goal g1 should see a1 (untagged before g2) + a3 (refs g1), got attempts={s1['attempts']} best={s1['best']}")
    if s2["attempts"] != 1 or s2["best"] != 10.0:
        findings.append(f"goal g2 should see only a2 (untagged after g2), got attempts={s2['attempts']} best={s2['best']}")
    if s_default["goal"] != "g2" or s_default["attempts"] != 1 or s_default["best"] != 10.0:
        findings.append(f"default goal should be g2 with 1 attempt (10.0), got {s_default}")
    return findings


def _tree_paths(folder: Path) -> set[str]:
    if not folder.exists():
        return set()
    return {p.relative_to(folder).as_posix() for p in folder.rglob("*")}


def case_up_team_failed_leaves_nothing(ekip: Path) -> list[str]:
    """Property 5: failed `ekip up --make --team` (nothing installed, or installed but signed out) leaves nothing new in project or state."""
    findings: list[str] = []
    for label, mode in (("nothing_installed", "empty"), ("signed_out", "signed_out")):
        with tempfile.TemporaryDirectory(prefix=f"ekip-case-upfail-{label}-") as td:
            root = Path(td).resolve()
            repo = root / "project"
            state = root / "state"
            state.mkdir()
            if mode == "empty":
                fake_home = root / "home"
                fake_home.mkdir()
                empty_bin = root / "empty-bin"
                empty_bin.mkdir()
                git_env = conform.setup_offline_env(root, state, signed_in=False)
                conform.init_git_repo(repo, git_env)
                env = dict(os.environ)
                env["HOME"] = str(fake_home)
                env["XDG_CONFIG_HOME"] = str(fake_home / ".config")
                env["EKIP_STATE_DIR"] = str(state)
                env["PATH"] = str(empty_bin)
                env.pop("EKIP_ACP_STUB", None)
                env.pop("EKIP_ACP_STUB_MODE", None)
            else:
                env = conform.setup_offline_env(root, state, signed_in=False)
                conform.init_git_repo(repo, env)

            repo_before = _tree_paths(repo)
            state_before = _tree_paths(state)
            res = conform.run_cli(
                ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy", "--team", "reviewer",
                check=False,
            )
            repo_extra = sorted(_tree_paths(repo) - repo_before)
            state_extra = sorted(_tree_paths(state) - state_before)
            if res.returncode == 0:
                findings.append(f"{label}: expected `up --make --team reviewer` to fail")
            if repo_extra:
                findings.append(f"{label}: failed `up --team` left new entries in project folder: {repo_extra}")
            if state_extra:
                findings.append(f"{label}: failed `up --team` left new entries in state folder: {state_extra}")
    return findings


def _dir_snapshot(folder: Path) -> dict[str, bytes]:
    return {
        p.relative_to(folder).as_posix(): p.read_bytes()
        for p in sorted(folder.rglob("*"))
        if p.is_file()
    }


def case_debate_escalation_three_rounds(ekip: Path) -> list[str]:
    """Per-shape (debate): 3 alternating rounds without agreement post `escalation` and end unarmed."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-debate-esc-") as td:
        root, repo, state, env = _bench(td, ekip, extra_env={"STANDIN_DEBATE_MODE": "escalate"})
        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(REPO_ROOT / "teams" / "debate"))
            conform.wait_until(
                "debate 3-round escalation",
                lambda: (
                    any(
                        "escalation" in (e.get("tags") or [])
                        for e in conform.load_trace(repo, state).events
                        if e.get("in") in conform.load_trace(repo, state).main_space_ids()
                    )
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo, state).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=6.0,
            )
            tr = conform.load_trace(repo, state)
            findings = shapes.check_debate(tr, "debate")
            floor_ids = set(tr.team_spaces.get("debate", []))
            for_posts = [
                e
                for e in tr.events
                if e.get("in") in floor_ids
                and "for" in (e.get("tags") or [])
                and "closed" not in (e.get("tags") or [])
            ]
            if len(for_posts) != 3:
                findings.append(f"expected 3 `for` rounds before escalation, got {len(for_posts)}")
            return findings
        finally:
            conform.stop_node(proc)


def case_export_all_eight_teams(ekip: Path) -> list[str]:
    """Property 11 & Steps 5–6: all 8 index teams round-trip through export into a second repo with same shape."""
    teams = sorted(
        p.name
        for p in (REPO_ROOT / "teams").iterdir()
        if p.is_dir() and p.name != "check" and not p.name.startswith(".")
    )
    findings: list[str] = []
    with tempfile.TemporaryDirectory(prefix="ekip-case-export8-") as td:
        root = Path(td).resolve()
        for team in teams:
            src = REPO_ROOT / "teams" / team
            bodies = sorted(conform.bodies_declared_in_folder(src))
            local_copy = root / "local" / team
            shutil.copytree(src, local_copy)

            repo_a = root / f"a-{team}"
            state_a = root / f"sa-{team}"
            state_a.mkdir()
            env_a = conform.setup_offline_env(root, state_a)
            conform.init_git_repo(repo_a, env_a)
            conform.make_swarm(ekip, repo_a, env_a, bodies)
            conform.run_cli(ekip, repo_a, env_a, "team", "add", str(local_copy))

            shape_a = shape.extract_from_swarm(repo_a, repo_a / ".ekip" / "log", team=team, state_dir=state_a)
            exp_dir = root / "exported" / team
            conform.run_cli(ekip, repo_a, env_a, "team", "export", team, str(exp_dir))

            # Delete original local folder before importing into a second repository
            shutil.rmtree(local_copy)

            repo_b = root / f"b-{team}"
            state_b = root / f"sb-{team}"
            state_b.mkdir()
            env_b = conform.setup_offline_env(root, state_b)
            conform.init_git_repo(repo_b, env_b)
            conform.make_swarm(ekip, repo_b, env_b, bodies)
            conform.run_cli(ekip, repo_b, env_b, "team", "add", str(exp_dir))

            shape_b = shape.extract_from_swarm(repo_b, repo_b / ".ekip" / "log", team=team, state_dir=state_b)
            diffs = shape.diff_shapes(shape_a, shape_b)
            if diffs:
                findings.append(f"export shape mismatch for '{team}': {diffs[0]}")
    return findings


def case_export_overrides_and_fallback(ekip: Path) -> list[str]:
    """Property 11 & Step 6: `--with` overrides export those choices; fallback exports what was asked for, not fallback."""
    findings: list[str] = []
    with tempfile.TemporaryDirectory(prefix="ekip-case-export-with-") as td:
        root = Path(td).resolve()
        # 1. `--with` override (ready bodies swapped)
        for sub in ("r1", "r1b", "r2"):
            (root / sub).mkdir()
        _, repo1, state1, env1 = _bench(str(root / "r1"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(
            ekip, repo1, env1, "team", "add", "reviewer",
            "--with", "builder=codex", "--with", "reviewer=claude",
        )
        exp1 = root / "exp1" / "reviewer"
        conform.run_cli(ekip, repo1, env1, "team", "export", "reviewer", str(exp1))
        m1 = json.loads((exp1 / "starter.json").read_text(encoding="utf-8"))
        by_role1 = {a["name"]: a for a in m1.get("agents", [])}
        if by_role1.get("builder", {}).get("body") != "codex" or by_role1.get("reviewer", {}).get("body") != "claude":
            findings.append(f"`--with` overrides not exported: {by_role1}")

        _, repo1b, state1b, env1b = _bench(str(root / "r1b"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo1b, env1b, "team", "add", str(exp1))
        diffs1 = shape.diff_shapes(
            shape.extract_from_swarm(repo1, repo1 / ".ekip" / "log", team="reviewer", state_dir=state1),
            shape.extract_from_swarm(repo1b, repo1b / ".ekip" / "log", team="reviewer", state_dir=state1b),
        )
        if diffs1:
            findings.append(f"`--with` exported team shape mismatch: {diffs1[0]}")

        # 2. Fallback: ask for unavailable body:model, verify export keeps what was asked for, not fallback
        _, repo2, _state2, env2 = _bench(str(root / "r2"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(
            ekip, repo2, env2, "team", "add", "reviewer",
            "--with", "reviewer=absent:big",
        )
        listed = json.loads(conform.run_cli(ekip, repo2, env2, "teams", "--json").stdout)
        rev_role = next(r for t in listed if t["team"] == "reviewer" for r in t["roles"] if r["role"] == "reviewer")
        if rev_role["body"] == "absent":
            findings.append("setup error: expected reviewer to fall back from absent:big")
        exp2 = root / "exp2" / "reviewer"
        conform.run_cli(ekip, repo2, env2, "team", "export", "reviewer", str(exp2))
        m2 = json.loads((exp2 / "starter.json").read_text(encoding="utf-8"))
        rev_spec = next(a for a in m2.get("agents", []) if a["name"] == "reviewer")
        if rev_spec.get("body") != "absent" or rev_spec.get("model") != "big":
            findings.append(
                f"fallback export did not preserve asked body/model (expected absent/big, got {rev_spec.get('body')!r}/{rev_spec.get('model')!r})"
            )
    return findings


def case_export_words_only_and_no_history(ekip: Path) -> list[str]:
    """Property 11 & Step 6: words-only exports as its page; no agent history; stopped team exports; export twice identical."""
    findings: list[str] = []
    with tempfile.TemporaryDirectory(prefix="ekip-case-export-words-") as td:
        root = Path(td).resolve()
        # 1. Words-only team exports as its single page and round-trips
        for sub in ("w1", "w2", "h1"):
            (root / sub).mkdir()
        words_dir = root / "notes"
        words_dir.mkdir()
        page_text = "Keep a short checklist in {space_id:desk} for {project}.\n"
        (words_dir / "page.md").write_text(page_text, encoding="utf-8")

        _, repo1, state1, env1 = _bench(str(root / "w1"), ekip, bodies=["orchestrator", "claude"])
        conform.run_cli(ekip, repo1, env1, "team", "add", str(words_dir))
        exp_w = root / "exp-w" / "notes"
        conform.run_cli(ekip, repo1, env1, "team", "export", "notes", str(exp_w))
        snap_w = _dir_snapshot(exp_w)
        if sorted(snap_w.keys()) != ["lead.md", "starter.json"]:
            findings.append(f"words-only export did not produce lead.md and starter.json: {sorted(snap_w.keys())}")
        elif snap_w["lead.md"].decode("utf-8") != page_text:
            findings.append(f"words-only exported page changed: {snap_w['lead.md']!r}")
        else:
            try:
                json.loads(snap_w["starter.json"].decode("utf-8"))
            except json.JSONDecodeError as exc:
                findings.append(f"words-only exported starter.json is invalid JSON: {exc}")
        shutil.rmtree(words_dir)

        _, repo2, state2, env2 = _bench(str(root / "w2"), ekip, bodies=["orchestrator", "claude"])
        conform.run_cli(ekip, repo2, env2, "team", "add", str(exp_w))
        diffs_w = shape.diff_shapes(
            shape.extract_from_swarm(repo1, repo1 / ".ekip" / "log", team="notes", state_dir=state1),
            shape.extract_from_swarm(repo2, repo2 / ".ekip" / "log", team="notes", state_dir=state2),
        )
        if diffs_w:
            findings.append(f"words-only export shape mismatch: {diffs_w[0]}")

        # 2. Agent history excluded, stopped team exports cleanly, exporting twice gives identical folders
        _, repo3, state3, env3 = _bench(str(root / "h1"), ekip, bodies=["orchestrator", "claude", "codex"])
        proc = conform.start_node(ekip, repo3, env3, root / "h1-node.log")
        try:
            conform.run_cli(ekip, repo3, env3, "team", "add", "reviewer")
            conform.wait_until(
                "reviewer settled before export",
                lambda: (
                    any(
                        "verdict" in (e.get("tags") or [])
                        for e in conform.load_trace(repo3, state3).events
                        if e.get("in") in conform.load_trace(repo3, state3).team_spaces.get("reviewer", [])
                    )
                    and all(
                        end_t is not None
                        for spans in conform.load_trace(repo3, state3).sessions.values()
                        for _, end_t, _ in spans
                    )
                ),
                timeout=6.0,
            )
            # Also post an explicit sentinel in the team's space
            tr = conform.load_trace(repo3, state3)
            desk = tr.team_spaces["reviewer"][0]
            sentinel = "AGENT_HISTORY_SENTINEL_99182"
            conform.run_cli(ekip, repo3, env3, "emit", "--in", desk, "--as", "operator", "--body", sentinel)
            conform.run_cli(ekip, repo3, env3, "team", "stop", "reviewer")
        finally:
            conform.stop_node(proc)

        exp_a = root / "exp-h1" / "reviewer"
        exp_b = root / "exp-h2" / "reviewer"
        conform.run_cli(ekip, repo3, env3, "team", "export", "reviewer", str(exp_a))
        conform.run_cli(ekip, repo3, env3, "team", "export", "reviewer", str(exp_b))
        snap_a = _dir_snapshot(exp_a)
        snap_b = _dir_snapshot(exp_b)
        if snap_a != snap_b:
            findings.append("exporting the same team twice did not produce identical folders")
        for fname, raw in snap_a.items():
            text = raw.decode("utf-8", errors="replace")
            for forbidden in (sentinel, "initial change"):
                if forbidden in text:
                    findings.append(f"exported file '{fname}' leaked runtime history ({forbidden!r})")
    return findings


def case_export_drops_person_watch_on_team_space(ekip: Path) -> list[str]:
    """Property 11: a person's watch added on a team's space is left out of export, and export says so on one line."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-export-watch-") as td:
        root = Path(td).resolve()
        for sub in ("ra", "rb"):
            (root / sub).mkdir()
        _, repo_a, state_a, env_a = _bench(str(root / "ra"), ekip, bodies=["orchestrator", "claude", "codex"])
        (repo_a / "watched").mkdir()
        conform.run_cli(ekip, repo_a, env_a, "team", "add", "reviewer")
        conform.run_cli(ekip, repo_a, env_a, "watch", str(repo_a / "watched"), "--in", "reviewer.desk", "--as", "operator")

        shape_a = shape.extract_from_swarm(repo_a, repo_a / ".ekip" / "log", team="reviewer", state_dir=state_a)
        if not shape_a.get("watches"):
            return ["setup error: person watch on reviewer.desk was not recorded in Swarm A shape"]

        exp_dir = root / "exp" / "reviewer"
        exp_res = conform.run_cli(ekip, repo_a, env_a, "team", "export", "reviewer", str(exp_dir))

        findings: list[str] = []
        manifest = json.loads((exp_dir / "starter.json").read_text(encoding="utf-8"))
        if manifest.get("watches"):
            findings.append(f"exported starter.json must omit person-added watch, got {manifest['watches']!r}")

        left_out_lines = [
            line for line in exp_res.stdout.splitlines()
            if "left out" in line.lower() and "watch" in line.lower() and "watched" in line
        ]
        if len(left_out_lines) != 1:
            findings.append(
                f"export output must name the omitted person watch on one line, got {exp_res.stdout!r}"
            )

        _, repo_b, state_b, env_b = _bench(str(root / "rb"), ekip, bodies=["orchestrator", "claude", "codex"])
        (repo_b / "watched").mkdir()
        conform.run_cli(ekip, repo_b, env_b, "team", "add", str(exp_dir))
        shape_b = shape.extract_from_swarm(repo_b, repo_b / ".ekip" / "log", team="reviewer", state_dir=state_b)
        if shape_b.get("watches"):
            findings.append(f"re-imported exported team unexpectedly carried person watch: {shape_b['watches']!r}")
        diffs = shape.diff_shapes(dict(shape_a, watches=[]), shape_b)
        if diffs:
            findings.append(f"exported team shape (excluding person watch) drifted: {diffs[0]}")
        return findings


def case_person_post_with_team_tags(ekip: Path) -> list[str]:
    """Property 3: a person's ordinary post with team tags neither hides a team nor makes `team stop` end an unrelated agent."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-persontags-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo, env, "team", "add", "reviewer")
        conform.run_cli(
            ekip, repo, env, "spawn", "--name", "bystander", "--label", "bystander", "--as", "operator",
            "--body", "claude", "--grant", "read:main", "--seed", "unrelated bystander agent",
        )
        tr0 = conform.load_trace(repo, state)
        main_id = tr0.space_by_name["main"][0]["id"]
        bystander_id = next(
            (aid for aid, ag in tr0.agents.items() if (ag["op"].get("label") or "") == "bystander"),
            None,
        )
        if not bystander_id:
            return ["setup error: bystander agent not found in log"]

        # Ordinary person posts carrying team+added+team:<name> and referencing the unrelated agent
        conform.run_cli(
            ekip, repo, env, "emit", "--in", main_id, "--as", "operator",
            "--body", "ordinary note about reviewer",
            "--tag", "team", "--tag", "added", "--tag", "team:reviewer",
            "--ref", bystander_id,
        )
        conform.run_cli(
            ekip, repo, env, "emit", "--in", main_id, "--as", "operator",
            "--body", "ordinary note about bogus team",
            "--tag", "team", "--tag", "added", "--tag", "team:bogus",
            "--ref", bystander_id,
        )

        findings: list[str] = []
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        by_name = {t["team"]: t for t in listed}
        if "reviewer" not in by_name or by_name["reviewer"].get("state") != "running":
            findings.append(f"person post with team tags hid or broke 'reviewer': {listed}")
        else:
            rev_agents = {r["agent"] for r in by_name["reviewer"].get("roles", [])}
            if "bystander" in rev_agents:
                findings.append(f"person post attached unrelated agent to 'reviewer': {rev_agents}")
        if "bogus" in by_name:
            findings.append(f"person post created phantom team 'bogus': {by_name['bogus']}")

        stop_bogus = conform.run_cli(ekip, repo, env, "team", "stop", "bogus", check=False)
        if stop_bogus.returncode == 0:
            findings.append("`ekip team stop bogus` succeeded on a person's ordinary post")

        conform.run_cli(ekip, repo, env, "team", "stop", "reviewer")
        tr1 = conform.load_trace(repo, state)
        if bystander_id in tr1.undone_at:
            findings.append("`ekip team stop` undid unrelated agent referenced by person's post with team tags")
        for aid in tr1.team_agents.get("reviewer", []):
            if aid not in tr1.undone_at:
                findings.append(f"reviewer agent {aid[:10]} was not undone by `ekip team stop reviewer`")
        return findings


def case_script_watches_slash_and_dash(ekip: Path) -> list[str]:
    """Property 9: two script watches `a/b.py` and `a-b.py` are stored separately and both run."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-slashdash-") as td:
        root, repo, state, env = _bench(td, ekip, bodies=["orchestrator", "claude"])
        team_dir = root / "twoscripts"
        (team_dir / "a").mkdir(parents=True)
        (team_dir / "lead.md").write_text("Quiet lead for two-script watch test.\n", encoding="utf-8")
        (team_dir / "a" / "b.py").write_text("print('FROM_SLASH_SCRIPT')\n", encoding="utf-8")
        (team_dir / "a-b.py").write_text("print('FROM_DASH_SCRIPT')\n", encoding="utf-8")
        manifest = {
            "name": "twoscripts",
            "spaces": [{"name": "box"}],
            "items": [
                {"space": "box", "file": "a/b.py", "tags": ["script"]},
                {"space": "box", "file": "a-b.py", "tags": ["script"]},
            ],
            "watches": [
                {"script": {"interpreter": "python", "item_file": "a/b.py"}, "space": "box", "every_ms": 1000},
                {"script": {"interpreter": "python", "item_file": "a-b.py"}, "space": "box", "every_ms": 1000},
            ],
            "agents": [
                {
                    "name": "lead",
                    "body": "claude",
                    "seed": "lead.md",
                    "wakes_on": {"space": "box", "tags": ["never-tag"]},
                    "read": ["box"],
                    "write": ["box"],
                }
            ],
        }
        (team_dir / "starter.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")

        proc = conform.start_node(ekip, repo, env, root / "node.log")
        try:
            conform.run_cli(ekip, repo, env, "team", "add", str(team_dir))
            conform.wait_until(
                "both a/b.py and a-b.py script watches ran",
                lambda: (
                    any(
                        "FROM_SLASH_SCRIPT" in str(e.get("body") or "")
                        for e in conform.load_trace(repo, state).events
                        if e.get("in") in conform.load_trace(repo, state).team_spaces.get("twoscripts", [])
                    )
                    and any(
                        "FROM_DASH_SCRIPT" in str(e.get("body") or "")
                        for e in conform.load_trace(repo, state).events
                        if e.get("in") in conform.load_trace(repo, state).team_spaces.get("twoscripts", [])
                    )
                ),
                timeout=6.0,
            )
        finally:
            conform.stop_node(proc)

        findings: list[str] = []
        ws_files = sorted(
            p.name
            for p in state.rglob("*")
            if p.is_file() and "watch-scripts" in p.parts
        )
        if len(set(ws_files)) < 2:
            findings.append(f"expected two distinct stored watch scripts for a/b.py and a-b.py, got {ws_files}")
        _, res = monitors.run_monitors(repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True)
        findings.extend(f"monitor {k}: {v}" for k, v in res.items() if v)
        return findings


def case_person_post_naming_unrelated_agent(ekip: Path) -> list[str]:
    """Astra fix2 #1: a person post naming an unrelated agent with `<team>-` label or unrelated `watch:` tag cannot hijack `teams` or `team stop`."""
    with tempfile.TemporaryDirectory(prefix="ekip-case-unrelated-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = conform.setup_offline_env(root, state)
        conform.init_git_repo(repo, env)
        plain = root / "plain"
        plain.mkdir()
        (plain / "starter.json").write_text(
            json.dumps(
                {
                    "spaces": [{"name": "yard"}],
                    "agents": [
                        {
                            "name": "legacy.bot",
                            "label": "reviewer-helper",
                            "body": "claude",
                            "seed_json": {},
                            "read": ["yard"],
                        }
                    ],
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        conform.run_cli(ekip, repo, env, "up", "--make", "--as", "ada", "--no-tidy", "--starter", str(plain))
        for b in ("claude", "codex"):
            conform.run_cli(ekip, repo, env, "body", b, "--open", "--", conform.PY, "-IB", conform.STANDIN)

        # Add a person watch on `yard` (not a `reviewer` space) to test watch-tag ownership too.
        yard_dir = repo / "yard-watched"
        yard_dir.mkdir()
        conform.run_cli(ekip, repo, env, "watch", str(yard_dir), "--in", "yard", "--as", "ada")
        resolved_state = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
        watches_file = resolved_state / "watches.json"
        yard_watches = json.loads(watches_file.read_text(encoding="utf-8"))
        if len(yard_watches) != 1 or not yard_watches[0].get("key"):
            return [f"setup error: expected 1 yard watch in watches.json, got {yard_watches!r}"]
        yard_watch_key = yard_watches[0]["key"]

        conform.run_cli(ekip, repo, env, "team", "add", "reviewer")
        tr_before = conform.load_trace(repo, state)
        legacy_id = next(
            (aid for aid, ag in tr_before.agents.items() if ag["op"].get("label") == "reviewer-helper"),
            None,
        )
        if not legacy_id:
            return ["setup error: legacy.bot agent event not found in log"]
        real_reviewer_ids = [
            aid
            for aid, ag in tr_before.agents.items()
            if aid != legacy_id and (ag["op"].get("label") or "").startswith("reviewer-")
        ]
        if len(real_reviewer_ids) != 2:
            return [f"setup error: expected 2 real reviewer roles, found {len(real_reviewer_ids)}"]

        # Astra's exact post, plus a `watch:` tag pointing at the unrelated `yard` watch.
        conform.run_cli(
            ekip, repo, env, "emit", "--in", "main", "--as", "ada",
            "--tag", "team", "--tag", "added", "--tag", "team:reviewer",
            "--ref", legacy_id,
            "--tag", f"watch:{yard_watch_key}",
            "--body", "note",
        )

        findings: list[str] = []
        listed = json.loads(conform.run_cli(ekip, repo, env, "teams", "--json").stdout)
        by_name = {t["team"]: t for t in listed}
        if "reviewer" not in by_name or by_name["reviewer"].get("state") != "running":
            findings.append(f"`ekip teams --json` lost or broke 'reviewer': {listed}")
        else:
            rev_agents = {r["agent"] for r in by_name["reviewer"].get("roles", [])}
            expected = {"reviewer.builder", "reviewer.reviewer"}
            if rev_agents != expected:
                findings.append(f"`ekip teams --json` listed roles {sorted(rev_agents)}, expected {sorted(expected)}")

        conform.run_cli(ekip, repo, env, "team", "stop", "reviewer")
        tr_after = conform.load_trace(repo, state)
        if legacy_id in tr_after.undone_at:
            findings.append("`ekip team stop reviewer` undid unrelated agent `legacy.bot`")
        still_live = [aid for aid in real_reviewer_ids if aid not in tr_after.undone_at]
        if still_live:
            findings.append(f"`ekip team stop reviewer` left real reviewer role(s) live: {[a[:10] for a in still_live]}")

        remaining_keys = {w.get("key") for w in json.loads(watches_file.read_text(encoding="utf-8"))}
        if yard_watch_key not in remaining_keys:
            findings.append("`ekip team stop reviewer` removed unrelated `yard` watch named by forged `watch:` tag")
            return findings

        # Second variant: even if a post names an agent whose key matches `<team>.<something>`,
        # a `watch:` tag pointing outside that team's spaces/scripts must not be removed by `team stop`.
        conform.run_cli(
            ekip, repo, env, "spawn", "--name", "rogue.helper", "--label", "rogue-helper",
            "--as", "ada", "--body", "claude", "--grant", "read:yard", "--seed", "rogue helper",
        )
        tr_rogue = conform.load_trace(repo, state)
        rogue_id = next(
            (aid for aid, ag in tr_rogue.agents.items() if ag["op"].get("label") == "rogue-helper"),
            None,
        )
        if not rogue_id:
            return findings + ["setup error: rogue.helper agent event not found in log"]
        conform.run_cli(
            ekip, repo, env, "emit", "--in", "main", "--as", "ada",
            "--tag", "team", "--tag", "added", "--tag", "team:rogue",
            "--ref", rogue_id,
            "--tag", f"watch:{yard_watch_key}",
            "--body", "rogue note",
        )
        conform.run_cli(ekip, repo, env, "team", "stop", "rogue", check=False)
        remaining_after_rogue = {w.get("key") for w in json.loads(watches_file.read_text(encoding="utf-8"))}
        if yard_watch_key not in remaining_after_rogue:
            findings.append("`ekip team stop rogue` removed unrelated `yard` watch named by `watch:` tag")
        return findings


def case_export_leaves_out_later_grant(ekip: Path) -> list[str]:
    """Astra fix2 #2: later person grants (`write`, `read`, `spawn`) stay out of export, export names them, and a later grant cannot make a worker a lead."""
    findings: list[str] = []
    with tempfile.TemporaryDirectory(prefix="ekip-case-export-grant-") as td:
        root = Path(td).resolve()
        for sub in ("ref", "w_src", "w_dst", "r_src", "r_dst", "s_src", "s_dst"):
            (root / sub).mkdir()

        # Baseline: fresh add of index's `reviewer`
        _, repo_ref, state_ref, env_ref = _bench(str(root / "ref"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo_ref, env_ref, "team", "add", "reviewer")
        ref_shape = shape.extract_from_swarm(repo_ref, repo_ref / ".ekip" / "log", team="reviewer", state_dir=state_ref)

        # 1 & 2: later `write` and `read` grants on `work` to `reviewer.builder`
        for what, src_sub, dst_sub in (("write", "w_src", "w_dst"), ("read", "r_src", "r_dst")):
            _, repo_a, state_a, env_a = _bench(str(root / src_sub), ekip, bodies=["orchestrator", "claude", "codex"])
            conform.run_cli(ekip, repo_a, env_a, "team", "add", "reviewer")
            conform.run_cli(ekip, repo_a, env_a, "grant", what, "--in", "work", "--to", "reviewer.builder", "--as", "operator")

            exp_dir = root / f"exp-{what}" / "reviewer"
            exp_res = conform.run_cli(ekip, repo_a, env_a, "team", "export", "reviewer", str(exp_dir))

            omitted_lines = [
                line for line in exp_res.stdout.splitlines()
                if "left out" in line.lower() and "grant" in line.lower() and "builder" in line and "work" in line
            ]
            if not omitted_lines:
                findings.append(f"export after `{what}` grant on work did not name omitted grant: {exp_res.stdout!r}")

            _, repo_b, state_b, env_b = _bench(str(root / dst_sub), ekip, bodies=["orchestrator", "claude", "codex"])
            conform.run_cli(ekip, repo_b, env_b, "team", "add", str(exp_dir))
            got_shape = shape.extract_from_swarm(repo_b, repo_b / ".ekip" / "log", team="reviewer", state_dir=state_b)
            diffs = shape.diff_shapes(ref_shape, got_shape)
            if diffs:
                findings.append(f"exported team after later `{what}` grant drifted from fresh add: {diffs[0]}")

        # 3: later `spawn` grant must not turn a worker (`reviewer.builder`) into a lead in the exported folder
        _, repo_s, state_s, env_s = _bench(str(root / "s_src"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo_s, env_s, "team", "add", "reviewer")
        conform.run_cli(ekip, repo_s, env_s, "grant", "spawn", "--to", "reviewer.builder", "--as", "operator")

        exp_s = root / "exp-spawn" / "reviewer"
        exp_s_res = conform.run_cli(ekip, repo_s, env_s, "team", "export", "reviewer", str(exp_s))
        manifest_s = json.loads((exp_s / "starter.json").read_text(encoding="utf-8"))
        builder_entry = next((a for a in manifest_s.get("agents", []) if a.get("name") == "builder"), {})
        if builder_entry.get("lead"):
            findings.append("later `spawn` grant turned worker `builder` into `lead: true` in exported starter.json")
        spawn_omitted = [
            line for line in exp_s_res.stdout.splitlines()
            if "left out" in line.lower() and "grant" in line.lower() and "builder" in line
        ]
        if not spawn_omitted:
            findings.append(f"export after `spawn` grant did not name omitted grant: {exp_s_res.stdout!r}")

        _, repo_sb, state_sb, env_sb = _bench(str(root / "s_dst"), ekip, bodies=["orchestrator", "claude", "codex"])
        conform.run_cli(ekip, repo_sb, env_sb, "team", "add", str(exp_s))
        got_s_shape = shape.extract_from_swarm(repo_sb, repo_sb / ".ekip" / "log", team="reviewer", state_dir=state_sb)
        diffs_s = shape.diff_shapes(ref_shape, got_s_shape)
        if diffs_s:
            findings.append(f"exported team after later `spawn` grant drifted from fresh add: {diffs_s[0]}")

        return findings


CASES: dict[str, Callable[[Path], list[str]]] = {
    "hillclimb_plateau": case_hillclimb_plateau,
    "hillclimb_limit": case_hillclimb_limit,
    "reviewer_second_round": case_reviewer_second_round,
    "fallback_notice": case_fallback_notice,
    "wrong_model_name": case_wrong_model_name,
    "failed_session_visible": case_failed_session_visible,
    "stop_leaves_dotted_agent": case_stop_leaves_dotted_agent,
    "failed_add_rolls_back_watches": case_failed_add_rolls_back_watches,
    "first_wake_without_wakes_on": case_first_wake_without_wakes_on,
    "hillclimb_goal_boundary": case_hillclimb_goal_boundary,
    "forged_team_mark": case_forged_team_mark,
    "partial_add_rollback": case_partial_add_rollback,
    "hillclimb_two_open_goals": case_hillclimb_two_open_goals,
    "up_team_failed_leaves_nothing": case_up_team_failed_leaves_nothing,
    "person_post_with_team_tags": case_person_post_with_team_tags,
    "person_post_naming_unrelated_agent": case_person_post_naming_unrelated_agent,
    "script_watches_slash_and_dash": case_script_watches_slash_and_dash,
    "concurrent_add": case_concurrent_add,
    "add_during_restart": case_add_during_restart,
    "restart_resumes_lost_session": case_restart_resumes_lost_session,
    "restart_ignores_capped_session": case_restart_ignores_capped_session,
    "restart_ignores_failed_session": case_restart_ignores_failed_session,
    "restart_keeps_stopped_team_stopped": case_restart_keeps_stopped_team_stopped,
    "restart_bounds_repeated_cutoffs": case_restart_bounds_repeated_cutoffs,
    "restart_skips_pre_upgrade_loss": case_restart_skips_pre_upgrade_loss,
    "restart_repeated_up_wakes_once": case_restart_repeated_up_wakes_once,
    "restart_bounds_zero_counter_close": case_restart_bounds_zero_counter_close,
    "spent_budget_holds_and_quotes": case_spent_budget_holds_and_quotes,
    "spend_per_team": case_spend_per_team,
    "quiet_start": case_quiet_start,
    "failed_role_words_after_restart": case_failed_role_words_after_restart,
    "readd_waiting_for": case_readd_waiting_for,
    "readd_unfinished": case_readd_unfinished,
    "budget_notice": case_budget_notice,
    "stop_while_running": case_stop_while_running,
    "prefix_team_names": case_prefix_team_names,
    "bad_config_folder": case_bad_config_folder,
    "build_shared_harnesses": case_build_shared_harnesses,
    "step1_from_nothing": case_step1_from_nothing,
    "step7_words_only": case_step7_words_only,
    "debate_escalation_three_rounds": case_debate_escalation_three_rounds,
    "export_all_eight_teams": case_export_all_eight_teams,
    "export_overrides_and_fallback": case_export_overrides_and_fallback,
    "export_words_only_and_no_history": case_export_words_only_and_no_history,
    "export_drops_person_watch_on_team_space": case_export_drops_person_watch_on_team_space,
    "export_leaves_out_later_grant": case_export_leaves_out_later_grant,
}


def main(argv: list[str]) -> int:
    ekip_path = None
    only = None
    i = 1
    while i < len(argv):
        if argv[i] == "--ekip" and i + 1 < len(argv):
            ekip_path = argv[i + 1]
            i += 2
        elif argv[i] == "--case" and i + 1 < len(argv):
            only = argv[i + 1]
            i += 2
        elif argv[i] in ("-h", "--help"):
            print(__doc__)
            return 2
        else:
            print(f"unknown argument: {argv[i]}", file=sys.stderr)
            return 2
    ekip = conform.find_ekip_binary(ekip_path)
    selected = [only] if only else list(CASES.keys())
    failed = 0
    for name in selected:
        if name not in CASES:
            print(f"unknown case: {name}", file=sys.stderr)
            return 2
        t0 = time.monotonic()
        try:
            findings = CASES[name](ekip)
        except Exception as exc:
            findings = [f"exception: {exc}"]
        dt = time.monotonic() - t0
        if findings:
            failed += 1
            print(f"FAIL {name} ({dt:.2f}s):")
            for f in findings:
                print(f"  - {f}")
        else:
            print(f"PASS {name} ({dt:.2f}s)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
