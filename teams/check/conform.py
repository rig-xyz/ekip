#!/usr/bin/env python3
"""The one offline conformance test for any ekip team folder.

    python3 -IB teams/check/conform.py <team_folder> [--ekip <path>]

Runs completely offline with local stand-in agents (zero model calls, zero network):
  1. Creates a disposable git repo and isolated EKIP_STATE with fake harness stubs.
  2. Initializes a swarm via `ekip up --make --as operator --no-tidy`, binds `standin.py`
     to `orchestrator` and every body the team names, and starts a live `ekip serve`.
  3. Records budget, limits, and orchestrator (Property 2), adds the team, verifies atomic
     live add (Property 1), waits for the team to settle, checks Property 2 & Property 8
     (duplicate add writes nothing), and compares normalised shape against a second fresh
     swarm (Step 5).
  4. Adds a tiny second (`canary`) team beside it (Property 3) and verifies `ekip teams --json`.
  5. Stops the first team (Property 5), triggers again, verifies canary still wakes and the
     stopped team stays quiet while its space still answers queries.
  6. Restarts the node, triggers again, verifies still nothing from the stopped team (Property 6).
  7. Re-adds the first team (Property 10), verifies clean reactivation without duplicating spaces.
  8. Runs `ekip verify`, per-shape checks (`reviewer`, `hillclimb`), and all log monitors.

Target wall-clock time: under 5 seconds per folder.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import monitors  # noqa: E402
import shape  # noqa: E402
import shapes  # noqa: E402

PY = str(Path(sys.executable).resolve())
STANDIN = str((HERE / "standin.py").resolve())
DEFAULT_BODIES = ("orchestrator", "claude", "codex", "gemini", "canary")


def find_ekip_binary(explicit: str | None = None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit).resolve())
    if os.environ.get("EKIP_BIN"):
        candidates.append(Path(os.environ["EKIP_BIN"]).resolve())
    candidates.append(REPO_ROOT / "target" / "debug" / "ekip")
    candidates.append(REPO_ROOT / "target" / "release" / "ekip")
    for p in candidates:
        if p.is_file() and os.access(p, os.X_OK):
            return p
    raise FileNotFoundError(
        "ekip binary not found; build with `cargo build --bin ekip` or set EKIP_BIN"
    )


def bodies_declared_in_folder(folder: Path) -> set[str]:
    bodies = set(DEFAULT_BODIES)
    for name in ("starter.json", "team.json"):
        p = folder / name
        if p.is_file():
            try:
                manifest = json.loads(p.read_text(encoding="utf-8"))
                for ag in manifest.get("agents", []):
                    if ag.get("body"):
                        bodies.add(str(ag["body"]))
            except (OSError, ValueError):
                pass
            break
    return bodies


def team_name_of_folder(folder: Path) -> str:
    return folder.resolve().name


def make_canary_folder(root: Path) -> Path:
    canary = root / "canary"
    canary.mkdir(parents=True, exist_ok=True)
    (canary / "lead.md").write_text("Canary stand-in team for parallel isolation checks.\n", encoding="utf-8")
    manifest = {
        "name": "canary",
        "spaces": [{"name": "ping"}],
        "agents": [
            {
                "name": "lead",
                "body": "canary",
                "seed": "lead.md",
                "read": ["ping"],
                "write": ["ping"],
                "wakes_on": {"space": "ping", "tags": ["poke"]},
            }
        ],
    }
    (canary / "starter.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return canary


def setup_offline_env(
    root: Path,
    state: Path,
    extra_env: dict[str, str] | None = None,
    *,
    signed_in: bool = True,
) -> dict[str, str]:
    tools = root / "tools"
    bindir = root / "bin"
    (tools / "node_modules/@agentclientprotocol/claude-agent-acp/dist").mkdir(parents=True, exist_ok=True)
    (tools / "node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js").write_text("", encoding="utf-8")
    bindir.mkdir(parents=True, exist_ok=True)
    claude_stub = bindir / "claude"
    claude_stub.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    claude_stub.chmod(0o755)
    node_stub = bindir / "node"
    if signed_in:
        node_stub.write_text(
            f"#!{PY} -IB\n"
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    line = line.strip()\n"
            "    if not line: continue\n"
            "    msg = json.loads(line)\n"
            "    m, rid = msg.get('method'), msg.get('id')\n"
            "    if rid is None: continue\n"
            "    if m == 'initialize':\n"
            "        res = {'protocolVersion': 1, 'agentInfo': {'name': 'stub', 'version': '0'}, 'agentCapabilities': {'mcpCapabilities': {'http': True}}}\n"
            "    elif m == 'session/new':\n"
            "        res = {'sessionId': 's1', 'models': {'currentModelId': 'sonnet', 'availableModels': []}}\n"
            "    else:\n"
            "        res = {}\n"
            "    sys.stdout.write(json.dumps({'jsonrpc': '2.0', 'id': rid, 'result': res}) + '\\n')\n"
            "    sys.stdout.flush()\n",
            encoding="utf-8",
        )
    else:
        node_stub.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    node_stub.chmod(0o755)
    py_link = bindir / "python3"
    if not py_link.exists():
        py_link.symlink_to(PY)
    env = {
        **os.environ,
        "HOME": str(root),
        "EKIP_STATE": str(state),
        "EKIP_TOOLS": str(tools),
        "PATH": f"{bindir}:/usr/bin:/bin",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1",
    }
    if extra_env:
        env.update(extra_env)
    return env


def init_git_repo(repo: Path, env: dict[str, str]) -> None:
    repo.mkdir(parents=True, exist_ok=True)
    sp.run(["git", "init", "-q", "-b", "main"], cwd=repo, env=env, check=True)
    (repo / "README.md").write_text("conformance fixture\n", encoding="utf-8")
    sp.run(["git", "add", "."], cwd=repo, env=env, check=True)
    sp.run(
        ["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "init"],
        cwd=repo,
        env=env,
        check=True,
    )


def run_cli(ekip: Path, cwd: Path, env: dict[str, str], *args: str, check: bool = True) -> sp.CompletedProcess[str]:
    res = sp.run([str(ekip), *args], cwd=cwd, env=env, capture_output=True, text=True, timeout=20)
    if check and res.returncode != 0:
        raise RuntimeError(
            f"ekip {' '.join(args)} failed ({res.returncode}):\nSTDOUT: {res.stdout.strip()}\nSTDERR: {res.stderr.strip()}"
        )
    return res


def make_swarm(ekip: Path, repo: Path, env: dict[str, str], bodies: list[str]) -> None:
    run_cli(ekip, repo, env, "up", "--make", "--as", "operator", "--no-tidy")
    for bname in bodies:
        run_cli(ekip, repo, env, "body", bname, "--open", "--", PY, "-IB", STANDIN)


def start_node(
    ekip: Path,
    repo: Path,
    env: dict[str, str],
    log_path: Path,
    *,
    extra_args: list[str] | None = None,
    subcmd: str = "serve",
) -> sp.Popen[str]:
    lf = log_path.open("a", encoding="utf-8")
    cmd = [
        str(ekip),
        subcmd,
        "--open",
        "--max-agents",
        "16",
        "--max-sessions",
        "8",
        "--timer-floor",
        "500",
        "--rest",
        "0",
        "--jitter",
        "0",
        "--window",
        "0",
    ]
    if extra_args:
        cmd.extend(extra_args)
    proc = sp.Popen(
        cmd,
        cwd=repo,
        env=env,
        stdout=lf,
        stderr=sp.STDOUT,
        stdin=sp.DEVNULL,
        text=True,
    )
    proc._log_file = lf  # type: ignore[attr-defined]
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            lf.close()
            raise RuntimeError(f"ekip serve exited immediately ({proc.returncode}):\n{log_path.read_text()[-1000:]}")
        if log_path.is_file() and "serving http" in log_path.read_text(errors="replace"):
            return proc
        time.sleep(0.05)
    return proc


def stop_node(proc: sp.Popen[str] | None) -> None:
    if proc is None:
        return
    try:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=10)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
    finally:
        lf = getattr(proc, "_log_file", None)
        if lf is not None:
            lf.close()


def wait_until(desc: str, predicate, *, timeout: float = 5.0, interval: float = 0.05) -> Any:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = predicate()
        if last:
            return last
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {desc} (last={last!r})")


def load_trace(repo: Path, state: Path) -> monitors.Trace:
    lp = repo / ".ekip" / "log"
    return monitors.Trace(monitors.load(lp), state_dir=state, strict=False, log_dir=lp)


def swarm_dials(repo: Path, state: Path) -> tuple[Any, Any, Any, Any]:
    tr = load_trace(repo, state)
    budgets = [e["op"] for e in tr.events if e["op"] and e["op"]["op"] == "budget"]
    orchs = [e["op"] for e in tr.events if e["op"] and e["op"]["op"] == "agent" and e["op"].get("label") == "orchestrator"]
    orch_keys = {o.get("key") for o in orchs if o.get("key")}
    orch_grants = [
        e["op"]
        for e in tr.events
        if e["op"] and e["op"]["op"] == "grant" and e["op"].get("to") in orch_keys
    ]
    sdir = monitors.resolve_state_dir(repo / ".ekip" / "log", state)
    lim_path = sdir / "limits.json" if sdir else None
    limits = lim_path.read_text(encoding="utf-8") if (lim_path and lim_path.is_file()) else None
    return budgets, limits, orchs, orch_grants


def check_atomic_add(tr: monitors.Trace, team: str) -> None:
    """Property 1: no agent of the team woke before its initial spaces, agents, and setup subs were written."""
    team_agent_ids = set(tr.team_agents.get(team, []))
    initial_agents = [tr.agents[aid] for aid in team_agent_ids if tr.agents[aid]["by"] in tr.persons]
    if not initial_agents:
        return
    t_min = min(a["t"] for a in initial_agents)
    wave_agents = [a for a in initial_agents if a["t"] - t_min < 500]
    wave_ids = {a["id"] for a in wave_agents}
    wave_keys = {a["op"]["key"] for a in wave_agents}
    setup_t = max(a["t"] for a in wave_agents)
    for sid in tr.team_spaces.get(team, []):
        setup_t = max(setup_t, tr.spaces[sid]["t"])
    for sub in tr.subs.values():
        aid = tr.agent_of_key.get(sub["by"])
        # Setup subscriptions happen outside any agent session (runtime subs happen while awake).
        if sub["by"] in wave_keys and aid and not tr.awake(aid, sub["t"]) and sub["t"] - t_min < 500:
            setup_t = max(setup_t, sub["t"])
    for wid, w in tr.wakes.items():
        if w["op"]["agent"] in wave_ids and w["t"] < setup_t:
            raise AssertionError(f"Property 1 broken: agent woke at {w['t']} before setup finished at {setup_t}")


def conform(team_folder: Path, *, ekip_path: str | None = None) -> tuple[int, str]:
    t0 = time.monotonic()
    if not team_folder.is_dir():
        return 2, f"team folder not found: {team_folder}"
    ekip = find_ekip_binary(ekip_path)
    team = team_name_of_folder(team_folder)
    bodies = sorted(bodies_declared_in_folder(team_folder))

    with tempfile.TemporaryDirectory(prefix="ekip-conform-") as td:
        root = Path(td).resolve()
        repo = root / "project"
        state = root / "state"
        state.mkdir()
        env = setup_offline_env(root, state)

        # 1. Disposable git repository + swarm + stand-in bodies
        init_git_repo(repo, env)
        make_swarm(ekip, repo, env, bodies)
        dials_before = swarm_dials(repo, state)

        # 2. Start live node with fast timers
        node_log = root / "node.log"
        proc: sp.Popen[str] | None = start_node(ekip, repo, env, node_log)
        try:
            # 3. Add the team under test
            run_cli(ekip, repo, env, "team", "add", str(team_folder.resolve()))

            # Wait for standing agents (and any spawned helpers/scripts) to finish their first work
            def team_settled() -> bool:
                tr = load_trace(repo, state)
                aids = tr.team_agents.get(team, [])
                if not aids:
                    return False
                if team == "reviewer":
                    desk = tr.team_spaces.get(team, [])
                    has_verdict = any("verdict" in (e.get("tags") or []) for e in tr.events if e.get("in") in desk)
                    if not has_verdict:
                        return False
                elif team == "hillclimb":
                    climb = tr.team_spaces.get(team, [])
                    has_stop = any("stop" in (e.get("tags") or []) for e in tr.events if e.get("in") in climb)
                    has_climbed = any("climbed" in (e.get("tags") or []) for e in tr.events if e.get("in") in tr.main_space_ids())
                    if not (has_stop and has_climbed):
                        return False
                elif team == "build":
                    desk = tr.team_spaces.get(team, [])
                    has_verdict = any("verdict" in (e.get("tags") or []) for e in tr.events if e.get("in") in desk)
                    has_built = any("built" in (e.get("tags") or []) for e in tr.events if e.get("in") in tr.main_space_ids())
                    if not (has_verdict and has_built):
                        return False
                elif team == "quality":
                    spaces = tr.team_spaces.get(team, [])
                    validations = [e for e in tr.events if e.get("in") in spaces and "validation" in (e.get("tags") or [])]
                    missions = [e for e in tr.events if e.get("in") in spaces and "mission" in (e.get("tags") or [])]
                    if len(validations) < 2 or not missions:
                        return False
                elif team == "fanout":
                    has_synth = any("synthesis" in (e.get("tags") or []) for e in tr.events if e.get("in") in tr.main_space_ids())
                    if not has_synth:
                        return False
                elif team == "mesh":
                    has_answer = any("answer" in (e.get("tags") or []) for e in tr.events if e.get("in") in tr.main_space_ids())
                    if not has_answer or not all(tr.sessions.get(aid) for aid in aids):
                        return False
                elif team == "debate":
                    floor = tr.team_spaces.get(team, [])
                    has_out = any(
                        ("conclusion" in (e.get("tags") or []) or "escalation" in (e.get("tags") or []))
                        for e in tr.events
                        if e.get("in") in tr.main_space_ids()
                    )
                    has_closed = any("closed" in (e.get("tags") or []) for e in tr.events if e.get("in") in floor)
                    if not (has_out and has_closed):
                        return False
                elif team == "content":
                    has_final = any("final" in (e.get("tags") or []) for e in tr.events if e.get("in") in tr.main_space_ids())
                    if not has_final:
                        return False
                else:
                    if not any(tr.sessions.get(aid) for aid in aids):
                        return False
                # Every opened session in the swarm must be closed so the log is quiet
                for spans in tr.sessions.values():
                    for _, end_t, _ in spans:
                        if end_t is None:
                            return False
                return True

            wait_until(f"team '{team}' first run to settle", team_settled, timeout=8.0)

            # Wait for any trailing queued wake (exceeding --timer-floor 500) to settle before Property 8
            def log_quiescent() -> bool:
                n1 = len(load_trace(repo, state).events)
                time.sleep(0.6)
                tr_q = load_trace(repo, state)
                return len(tr_q.events) == n1 and all(
                    end_t is not None
                    for spans in tr_q.sessions.values()
                    for _, end_t, _ in spans
                )

            wait_until(f"team '{team}' log quiescent", log_quiescent, timeout=4.0)

            tr_initial = load_trace(repo, state)
            check_atomic_add(tr_initial, team)

            # Property 2: budget, limits, and orchestrator untouched
            if swarm_dials(repo, state) != dials_before:
                raise AssertionError("Property 2 broken: adding team changed swarm budget, limits, or orchestrator")

            # Property 8: adding the same team twice writes nothing the second time
            events_before_dup = {e["id"] for e in tr_initial.events}
            dup = run_cli(ekip, repo, env, "team", "add", str(team_folder.resolve()))
            if "running already" not in dup.stdout.lower():
                raise AssertionError(f"Property 8: duplicate add did not report already running: {dup.stdout!r}")
            tr_after_dup = load_trace(repo, state)
            added_events = [e for e in tr_after_dup.events if e["id"] not in events_before_dup]
            if added_events:
                kinds = [e["op"]["op"] if e["op"] else "post" for e in added_events]
                raise AssertionError(
                    f"Property 8 broken: duplicate add wrote {len(added_events)} record(s): {kinds}"
                )

            # Extract shape of swarm 1 before stop/trigger/re-add so we can compare with fresh swarm 2
            shape_a = shape.extract_from_swarm(repo, repo / ".ekip" / "log", team=team, state_dir=state)

            # 4. Add a tiny second (canary) team beside it (Property 3)
            canary_dir = make_canary_folder(root)
            run_cli(ekip, repo, env, "team", "add", str(canary_dir))

            # 5. `ekip teams --json` lists both and matches the log
            res_list = run_cli(ekip, repo, env, "teams", "--json")
            listed = json.loads(res_list.stdout)
            by_name = {entry["team"]: entry for entry in listed}
            for expected in (team, "canary"):
                if expected not in by_name:
                    raise AssertionError(f"`ekip teams --json` missing team '{expected}': {listed}")
                if by_name[expected].get("state") != "running":
                    raise AssertionError(f"expected '{expected}' running, got {by_name[expected]}")
                for role in by_name[expected].get("roles", []):
                    for field in ("role", "agent", "body", "model", "asked_model", "state", "waiting_for"):
                        if field not in role:
                            raise AssertionError(f"`ekip teams --json` role missing field '{field}': {role}")

            # 6. Stop the first team (Property 5)
            run_cli(ekip, repo, env, "team", "stop", team)
            wait_until(
                "stopped team sessions closed",
                lambda: all(
                    end_t is not None
                    for aid in load_trace(repo, state).team_agents.get(team, [])
                    for _, end_t, _ in load_trace(repo, state).sessions.get(aid, [])
                ),
                timeout=3.0,
            )

            tr_after_stop = load_trace(repo, state)
            team_spaces = tr_after_stop.team_spaces.get(team, [])
            canary_spaces = tr_after_stop.team_spaces.get("canary", [])
            wakes_before_trigger = sum(len(tr_after_stop.sessions.get(a, [])) for a in tr_after_stop.team_agents.get(team, []))

            # Trigger both spaces: stopped team stays quiet, its space still answers query, canary wakes
            if team_spaces:
                run_cli(ekip, repo, env, "emit", "--in", team_spaces[0], "--as", "operator", "--body", "trigger-after-stop")
                q = run_cli(ekip, repo, env, "query", "--in", team_spaces[0], "--as", "operator", "--limit", "100")
                if "trigger-after-stop" not in q.stdout:
                    raise AssertionError("stopped team's space did not return queried event")
            if canary_spaces:
                canary_wakes_before = sum(len(tr_after_stop.sessions.get(a, [])) for a in tr_after_stop.team_agents.get("canary", []))
                run_cli(ekip, repo, env, "emit", "--in", canary_spaces[0], "--as", "operator", "--body", "poke", "--tag", "poke")
                wait_until(
                    "canary wakes after first team stopped",
                    lambda: sum(len(load_trace(repo, state).sessions.get(a, [])) for a in load_trace(repo, state).team_agents.get("canary", [])) > canary_wakes_before,
                    timeout=3.0,
                )

            time.sleep(0.25)
            tr_check = load_trace(repo, state)
            wakes_after_trigger = sum(len(tr_check.sessions.get(a, [])) for a in tr_check.team_agents.get(team, []))
            if wakes_after_trigger != wakes_before_trigger:
                raise AssertionError(f"Property 5 broken: stopped team '{team}' woke after stop")

            # 7. Restart the node; still nothing from the stopped team (Property 6)
            stop_node(proc)
            proc = start_node(ekip, repo, env, node_log)
            if team_spaces:
                run_cli(ekip, repo, env, "emit", "--in", team_spaces[0], "--as", "operator", "--body", "trigger-after-restart")
            time.sleep(0.25)
            tr_restart = load_trace(repo, state)
            wakes_after_restart = sum(len(tr_restart.sessions.get(a, [])) for a in tr_restart.team_agents.get(team, []))
            if wakes_after_restart != wakes_before_trigger:
                raise AssertionError(f"Property 6 broken: stopped team '{team}' woke after node restart")

            # 8. Re-add the first team (Property 10)
            spaces_before_readd = list(tr_restart.team_spaces.get(team, []))
            cmds_before_readd = sum(
                1
                for e in tr_restart.events
                if e.get("in") in spaces_before_readd and "cmd" in (e.get("tags") or [])
            )
            run_cli(ekip, repo, env, "team", "add", str(team_folder.resolve()))
            wait_until(
                "re-added team running",
                lambda: any(
                    e["team"] == team and e["state"] == "running"
                    for e in json.loads(run_cli(ekip, repo, env, "teams", "--json").stdout)
                ),
                timeout=3.0,
            )
            # Wait for any re-added sessions to close cleanly before stopping node
            time.sleep(0.25)
            wait_until(
                "all team sessions closed",
                lambda: all(
                    end_t is not None
                    for aid in load_trace(repo, state).team_agents.get(team, [])
                    for _, end_t, _ in load_trace(repo, state).sessions.get(aid, [])
                ),
                timeout=4.0,
            )
            if team == "quality":
                # Ensure pulse.py runs while quality.lead is genuinely idle and emits the updated
                # board (confirming the defect survives the later "holds" run).
                # On re-add, the newly registered pulse watch fires immediately while the re-added
                # lead's first session may still be running, emitting a `cmd` event whose cursor
                # triggers a second lead session. Stopping the node before that lead session has
                # consumed the `cmd` and closed either cuts off the lead (so 0.2.4 auto-resumes it
                # on restart) or leaves an unconsumed `cmd` trigger (waking the lead on restart),
                # causing pulse.py to hold back while the lead is active. Wait until the lead is
                # truly idle (no open sessions and its latest wake cursor is past the latest `cmd`),
                # unless the updated `fix` board was already emitted.
                def _has_fix_board() -> bool:
                    tr_q = load_trace(repo, state)
                    for e in tr_q.events:
                        if e.get("in") in spaces_before_readd and "cmd" in (e.get("tags") or []):
                            try:
                                out = json.loads(json.loads(e["body"]).get("output", "{}"))
                                if any(item.get("why") == "fix" for item in out.get("next", [])):
                                    return True
                            except (ValueError, TypeError, AttributeError):
                                pass
                    return False

                def _quality_lead_idle() -> bool:
                    if _has_fix_board():
                        return True
                    tr_q = load_trace(repo, state)
                    cmds = [
                        e
                        for e in tr_q.events
                        if e.get("in") in spaces_before_readd and "cmd" in (e.get("tags") or [])
                    ]
                    if len(cmds) <= cmds_before_readd:
                        return False
                    latest_cmd = cmds[-1]
                    leads = shapes._role_agents(tr_q, team, "lead")
                    if not leads:
                        return False
                    latest_lead = max(leads, key=lambda a: a["t"])
                    spans = tr_q.sessions.get(latest_lead["id"], [])
                    if not spans:
                        return False
                    if not all(
                        end_t is not None
                        for aid in tr_q.team_agents.get(team, [])
                        for _, end_t, _ in tr_q.sessions.get(aid, [])
                    ):
                        return False
                    latest_wid = spans[-1][2]
                    raw_cursor = (tr_q.wakes[latest_wid].get("op") or {}).get("cursor") or ""
                    if isinstance(raw_cursor, dict):
                        wake_cursor = {str(k): int(v) for k, v in raw_cursor.items()}
                    else:
                        wake_cursor = {}
                        for part in str(raw_cursor).split(","):
                            if ":" in part:
                                by_k, n_v = part.split(":", 1)
                                wake_cursor[by_k] = int(n_v)
                    return wake_cursor.get(latest_cmd["by"], 0) > int(latest_cmd["position"])

                wait_until("quality.lead idle after re-add", _quality_lead_idle, timeout=5.0)

                if not _has_fix_board():
                    stop_node(proc)
                    proc = start_node(ekip, repo, env, node_log)
                    wait_until(
                        "quality pulse cmd after idle restart",
                        _has_fix_board,
                        timeout=5.0,
                    )
                    wait_until(
                        "quality sessions closed after pulse",
                        lambda: all(
                            end_t is not None
                            for aid in load_trace(repo, state).team_agents.get(team, [])
                            for _, end_t, _ in load_trace(repo, state).sessions.get(aid, [])
                        ),
                        timeout=4.0,
                    )
            tr_readd = load_trace(repo, state)
            if tr_readd.team_spaces.get(team, []) != spaces_before_readd:
                raise AssertionError("Property 10 broken: re-adding team duplicated spaces")

            stop_node(proc)
            proc = None

            # 9. Step 5 shape comparison: same folder added to a second fresh swarm gives same shape
            repo2 = root / "project2"
            state2 = root / "state2"
            state2.mkdir()
            env2 = setup_offline_env(root, state2)
            init_git_repo(repo2, env2)
            make_swarm(ekip, repo2, env2, bodies)
            run_cli(ekip, repo2, env2, "team", "add", str(team_folder.resolve()))
            shape_b = shape.extract_from_swarm(repo2, repo2 / ".ekip" / "log", team=team, state_dir=state2)
            shape_diffs = shape.diff_shapes(shape_a, shape_b)

            # 10. Run `ekip verify`, per-shape checks, and all log monitors
            run_cli(ekip, repo, env, "verify")
            final_tr, mon_results = monitors.run_monitors(
                repo / ".ekip" / "log", state_dir=state, strict=True, skip_usage=True
            )
            broken = {k: v for k, v in mon_results.items() if v}
            shape_findings = shapes.run_shape_check(team, final_tr)

            elapsed = time.monotonic() - t0
            if broken or shape_findings or shape_diffs:
                lines = [f"FAILED conformance for '{team}' in {elapsed:.2f}s:"]
                for k, v in broken.items():
                    lines.append(f"  monitor {k}: {v}")
                for sf in shape_findings:
                    lines.append(f"  shape-check: {sf}")
                for sd in shape_diffs:
                    lines.append(f"  shape-diff: {sd}")
                return 1, "\n".join(lines)

            note = " (OVER 5s target)" if elapsed > 5.0 else ""
            return 0, f"PASS conformance for '{team}' in {elapsed:.2f}s{note}"
        finally:
            stop_node(proc)


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        print(__doc__)
        return 2
    team_folder = Path(argv[1])
    ekip_path = None
    if "--ekip" in argv:
        idx = argv.index("--ekip")
        if idx + 1 >= len(argv):
            print("missing argument for --ekip", file=sys.stderr)
            return 2
        ekip_path = argv[idx + 1]
    try:
        code, msg = conform(team_folder, ekip_path=ekip_path)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(msg)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv))
