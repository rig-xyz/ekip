#!/usr/bin/env python3
"""Offline wake-path rehearsal on a real temporary Ekip 0.2.2 node with local stand-ins.

Exercises the ACTUAL `examples/playbook/grid.py` coordinator wake path (no mock kernel,
no external network, no paid models) against a disposable temporary Ekip 0.2.2 node and
local loopback HTTP stand-in providers routed through Ekip's real model proxy.

Verifies:
  1. Unchanged behavior when no approved recovery pool is configured.
  2. One-time person-authored `ekip-recovery-v1` subscription on the real coordinator.
  3. Live preference change (`prefer`) via `ekip recovery` waking the coordinator and
     passing `strategy_revision`.
  4. Runtime pause (`paused: true`) blocking new dispatches, persisting across a real
     node restart (`SIGINT` + fresh `ekip serve`), and resuming on `paused: false`.
  5. One eligible operational outage handoff (real proxy HTTP 503 -> kernel
     `provider_unavailable` / `no_work: true` -> real kernel `ekip-assignment-v1` transfer
     to backup body -> fenced completion).
  6. Zero transfers on structured provider refusal (real proxy `{"stop_reason":"refusal"}`
     -> kernel `policy_refusal` -> zero handoff even past timeout/cooldown).

Run with:
    EKIP_BIN=/path/to/ekip-0.2.2 python3 -IB examples/playbook/test_wake_recovery.py -v
"""

from __future__ import annotations

import http.server
import json
import os
import signal
import socketserver
import subprocess as sp
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import grid  # noqa: E402
import pulse  # noqa: E402
import recovery  # noqa: E402

PY = str(Path(sys.executable).resolve())


def _find_ekip_022_binary() -> Path | None:
    candidates: list[Path] = []
    if os.environ.get("EKIP_BIN"):
        candidates.append(Path(os.environ["EKIP_BIN"]).resolve())
    for p in candidates:
        if not p.exists():
            continue
        try:
            res = sp.run([str(p), "recovery", "--help"], capture_output=True, text=True, timeout=5)
            if res.returncode == 0:
                return p
        except OSError:
            continue
    return None


class _StandinProvider:
    """Loopback HTTP stand-in provider routed through Ekip's real model proxy."""

    def __init__(self, initial_mode: str = "ok") -> None:
        self.mode = initial_mode  # "ok" | "503" | "refusal"
        self.calls: list[str] = []
        self._lock = threading.Lock()
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("content-length") or 0)
                if length:
                    self.rfile.read(length)
                with parent._lock:
                    mode = parent.mode
                    parent.calls.append(mode)
                if mode == "503":
                    self.send_response(503)
                    self.send_header("content-length", "0")
                    self.send_header("connection", "close")
                    self.end_headers()
                    return
                if mode == "refusal":
                    body = b'{"stop_reason":"refusal","usage":{"input_tokens":1,"output_tokens":0}}'
                else:
                    body = b'{"id":"ok","usage":{"input_tokens":1,"output_tokens":2}}'
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(body)))
                self.send_header("connection", "close")
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

        class _Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True
            allow_reuse_address = True

        self._server = _Server(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def set_mode(self, mode: str) -> None:
        with self._lock:
            self.mode = mode

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()


def _between(text: str, before: str, after: str) -> str:
    if before not in text:
        return ""
    rest = text.split(before, 1)[1]
    if after not in rest:
        return rest
    return rest.split(after, 1)[0]


def _standin_worker_main() -> int:
    """Minimal ACP stand-in model worker invoked by Ekip's real ACP runner & metered proxy.

    Speaks JSON-RPC 2.0 ACP (`initialize`, `session/new`, `session/prompt`, `session/close`)
    so Ekip records explicit `turns=0, tool_calls=0` on upstream 503 (`no_work: true`).
    """
    mcp_cfg: dict[str, str] = {}

    def say(msg: dict[str, Any]) -> None:
        sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        mid = msg.get("id")
        method = msg.get("method", "")

        if method == "initialize":
            say(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "protocolVersion": 1,
                        "agentInfo": {"name": "standin-acp", "version": "0"},
                        "agentCapabilities": {
                            "mcpCapabilities": {"http": True},
                            "sessionCapabilities": {"close": {}},
                        },
                    },
                }
            )
            continue

        if method == "session/new":
            srv = (msg.get("params", {}).get("mcpServers") or [{}])[0]
            headers = srv.get("headers") or []
            auth = next((h.get("value", "") for h in headers if h.get("name") == "Authorization"), "")
            token = auth.removeprefix("Bearer ").strip()
            mcp_cfg = {"url": srv.get("url", ""), "token": token}
            say({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "session-1", "configOptions": []}})
            continue

        if method == "session/close":
            say({"jsonrpc": "2.0", "id": mid, "result": {}})
            break

        if method != "session/prompt":
            if mid is not None:
                say({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
            continue

        prompt_items = msg.get("params", {}).get("prompt") or []
        text = prompt_items[0].get("text", "") if prompt_items else ""
        me = _between(text, "You are agent ", ".").strip()
        seed_block = _between(text, "## Your seed\n", "\n\n")
        seed_lines = [ln.strip() for ln in seed_block.splitlines() if ln.strip().startswith("{")]
        seed = json.loads(seed_lines[0]) if seed_lines else {}
        work_space = seed["work"]
        dealer_label = seed["dealer_label"]
        endpoint = seed.get("endpoint", "/v1/messages")
        call = grid._mcp_caller(mcp_cfg)

        # 1. Bootstrap wake: register the single repeating Contract v1 worker subscription and end cleanly.
        if "Woken because: you were created" in text:
            agents = call("inspect", {"scope": "agents"}).get("agents", [])
            dealer_key = next(
                (a["key"] for a in agents if isinstance(a, dict) and a.get("label") == dealer_label),
                None,
            )
            if not dealer_key:
                say({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "missing dealer key"}})
                continue
            call("subscribe", recovery.worker_subscription(work_space, dealer_key, me))
            say({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
            continue

        # 2. Assignment / health wake: call our metered local stand-in provider FIRST (zero MCP calls!).
        model_url = os.environ.get("MODEL", "").rstrip("/")
        stand_in_key = os.environ.get("KEY", "")
        if not model_url or not stand_in_key:
            say({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "missing MODEL/KEY"}})
            continue
        req = Request(
            model_url + endpoint,
            data=b'{"model":"standin","max_tokens":32,"messages":[]}',
            headers={
                "authorization": "Bearer " + stand_in_key,
                "content-type": "application/json",
            },
            method="POST",
        )
        try:
            with urlopen(req, timeout=10) as resp:
                payload = json.loads(resp.read().decode("utf-8"))
        except HTTPError as err:
            # Upstream 503 with 0 turns, 0 tool_calls, 0 writes -> kernel records provider_unavailable + no_work=True!
            say({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": f"upstream http {err.code}"}})
            continue

        if payload.get("stop_reason") == "refusal":
            say({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "refusal"}})
            continue

        # 3. Healthy response: verify ownership fence and write result for any active assignment owned by `me`.
        agents = call("inspect", {"scope": "agents"}).get("agents", [])
        dealer_key = next(
            (a["key"] for a in agents if isinstance(a, dict) and a.get("label") == dealer_label),
            None,
        )
        if dealer_key:
            rows, q_err = recovery.query_space_checked(call, work_space)
            if q_err is None:
                for tname in recovery.known_tasks_in_space(rows, scheduler_key=dealer_key):
                    tv = recovery.fold_task(rows, task=tname, scheduler_key=dealer_key)
                    if tv.ambiguous or tv.current is None or tv.completion is not None:
                        continue
                    if tv.current.worker != me:
                        continue
                    if not recovery.check_worker_ownership(
                        rows,
                        task=tname,
                        scheduler_key=dealer_key,
                        worker_key=me,
                        expected_assignment_id=tv.current.id,
                    ):
                        continue
                    call(
                        "emit",
                        {
                            "space": work_space,
                            "body": json.dumps(
                                {"kind": "result", "task": tname, "assignment": tv.current.id, "outcome": "passed"}
                            ),
                            "refs": [],
                            "tags": ["result", f"task-{tname}"],
                        },
                    )
        say({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    return 0


class RealNodeWakeRecoveryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.ekip = _find_ekip_022_binary()
        if self.ekip is None:
            self.skipTest("Set EKIP_BIN to an Ekip 0.2.2 binary with `recovery` support to run real-node test")

    def _cli(self, repo: Path, env: dict[str, str], *args: str, stdin_text: str | None = None) -> str:
        res = sp.run(
            [str(self.ekip), *args],
            cwd=repo,
            env=env,
            input=stdin_text,
            capture_output=True,
            text=True,
            timeout=30,
        )
        if res.returncode != 0:
            raise AssertionError(
                f"ekip {' '.join(args)} failed ({res.returncode}):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
            )
        return res.stdout.strip()

    def _start_node(self, repo: Path, env: dict[str, str], log_path: Path) -> sp.Popen[str]:
        log_file = log_path.open("a")
        proc = sp.Popen(
            [
                str(self.ekip),
                "serve",
                "--open",
                "--max-agents",
                "16",
                "--max-sessions",
                "4",
                "--timer-floor",
                "1000",
                "--rest",
                "200",
                "--jitter",
                "0",
                "--window",
                "100",
            ],
            cwd=repo,
            env=env,
            stdout=log_file,
            stderr=sp.STDOUT,
            stdin=sp.DEVNULL,
            text=True,
        )
        proc._log_file = log_file  # type: ignore[attr-defined]
        return proc

    def _stop_node(self, proc: sp.Popen[str]) -> None:
        try:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=15)
                except sp.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
        finally:
            lf = getattr(proc, "_log_file", None)
            if lf is not None:
                lf.close()

    def _wait_until(self, desc: str, predicate, *, timeout: float = 25.0, interval: float = 0.25):
        deadline = time.time() + timeout
        last_val = None
        while time.time() < deadline:
            last_val = predicate()
            if last_val:
                return last_val
            time.sleep(interval)
        raise AssertionError(f"Timed out waiting for {desc} (last={last_val!r})")

    def _query_events(self, repo: Path, env: dict[str, str], space: str) -> list[dict[str, Any]]:
        out = self._cli(repo, env, "query", "--in", space, "--as", "operator", "--limit", "500")
        rows = []
        for line in out.splitlines():
            line = line.strip()
            if line:
                rows.append(json.loads(line))
        return rows

    def _assignments_for(self, rows: list[dict[str, Any]], task: str) -> list[dict[str, Any]]:
        out = []
        for r in rows:
            ev = r.get("event", r)
            tags = ev.get("tags") or []
            if recovery.CONTRACT_TAG in tags and f"task-{task}" in tags:
                out.append(ev)
        return out

    def _decisions_for(self, rows: list[dict[str, Any]], task: str) -> list[dict[str, Any]]:
        out = []
        for r in rows:
            ev = r.get("event", r)
            tags = ev.get("tags") or []
            if recovery.DECISION_TAG in tags and f"task-{task}" in tags:
                out.append(json.loads(ev["body"]))
        return out

    def _make_repo(self, root: Path, name: str) -> tuple[Path, dict[str, str]]:
        repo = root / name
        repo.mkdir()
        state = root / f"state_{name}"
        state.mkdir()
        env = {
            **os.environ,
            "HOME": str(root),
            "EKIP_STATE": str(state),
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        sp.run(["/usr/bin/git", "init", "-q", "-b", "main"], cwd=repo, env=env, check=True)
        (repo / "README.md").write_text("fixture\n")
        sp.run(["/usr/bin/git", "add", "."], cwd=repo, env=env, check=True)
        sp.run(
            ["/usr/bin/git", "-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "-qm", "init"],
            cwd=repo,
            env=env,
            check=True,
        )
        return repo, env

    def _parse_spawn_key(self, repo: Path, env: dict[str, str], label: str) -> str:
        # Read signed agent record directly from .ekip/log to get exact Ed25519 public key.
        for ev in pulse.read(repo):
            if ev.get("in") != "kernel":
                continue
            body = pulse.parse(ev.get("body"))
            if body.get("op") == "agent" and body.get("label") == label:
                return body["key"]
        raise AssertionError(f"agent with label {label!r} not found in log")

    def _space_id(self, repo: Path, name: str) -> str:
        for ev in pulse.read(repo):
            if ev.get("in") != "kernel":
                continue
            body = pulse.parse(ev.get("body"))
            if body.get("op") == "space" and body.get("name") == name:
                return ev["id"]
        raise AssertionError(f"space {name!r} not found")

    def _patch_bodies_json(self, env: dict[str, str], updates: dict[str, dict[str, Any]]) -> None:
        matches = list(Path(env["EKIP_STATE"]).rglob("bodies.json"))
        self.assertTrue(matches, f"bodies.json not found under {env['EKIP_STATE']}")
        for path in matches:
            data = json.loads(path.read_text())
            for name, patch in updates.items():
                data.setdefault(name, {}).update(patch)
            path.write_text(json.dumps(data, indent=2))

    def test_unchanged_behavior_without_approved_pool_on_real_node(self) -> None:
        """Without `recovery.pool`, actual `grid.py` deals `next`, arms 1 sub, and does zero recovery calls."""
        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            repo, env = self._make_repo(root, "plain_repo")
            self._cli(repo, env, "init", "--as", "operator")
            self._cli(repo, env, "space", "work", "--as", "operator")
            self._cli(repo, env, "space", "grid", "--as", "operator")
            grid_id = self._space_id(repo, "grid")
            work_id = self._space_id(repo, "work")

            self._cli(repo, env, "body", "dealer", "--open", "--", PY, "-IB", str(HERE / "grid.py"))
            seed = json.dumps({"grid": grid_id})
            self._cli(
                repo,
                env,
                "spawn",
                "--body",
                "dealer",
                "--label",
                "dealer",
                "--grant",
                f"read:{grid_id}",
                "--grant",
                f"write:{grid_id}",
                "--grant",
                f"read:{work_id}",
                "--grant",
                f"write:{work_id}",
                "--seed",
                seed,
                "--as",
                "operator",
            )
            # Emit one area in grid before serving so dealer deals `next` on wake.
            self._cli(
                repo,
                env,
                "emit",
                "--in",
                grid_id,
                "--as",
                "operator",
                "--body",
                json.dumps({"grid": 1, "kind": "area", "area": "billing", "signals": [], "files": ["src/**"], "risk": 2}),
            )

            proc = self._start_node(repo, env, root / "plain.log")
            try:
                self._wait_until(
                    "plain grid next event",
                    lambda: any(
                        "next" in (r.get("event", r).get("tags") or [])
                        for r in self._query_events(repo, env, grid_id)
                    ),
                )
                time.sleep(0.5)
            except BaseException:
                if log_path.exists():
                    print("=== NODE LOG ===\n" + log_path.read_text()[-2500:], file=sys.stderr)
                try:
                    for r in self._query_events(repo, env, work_id):
                        ev = r.get("event", r)
                        print("WORK:", ev.get("by", "")[:8], ev.get("tags"), str(ev.get("body"))[:200], file=sys.stderr)
                except Exception:
                    pass
                raise
            finally:
                self._stop_node(proc)

            work_rows = self._query_events(repo, env, work_id)
            self.assertEqual(
                [r for r in work_rows if recovery.CONTRACT_TAG in (r.get("event", r).get("tags") or [])],
                [],
            )
            self.assertEqual(
                [r for r in work_rows if recovery.DECISION_TAG in (r.get("event", r).get("tags") or [])],
                [],
            )
            # Only ONE repeating filter subscription (grid) was ever registered by dealer.
            subs = [
                pulse.parse(e["body"])
                for e in pulse.read(repo)
                if e["in"] == "kernel" and pulse.parse(e["body"]).get("op") == "subscribe"
            ]
            dealer_key = self._parse_spawn_key(repo, env, "dealer")
            dealer_subs = [
                e for e in pulse.read(repo)
                if e["in"] == "kernel" and e["by"] == dealer_key and pulse.parse(e["body"]).get("op") == "subscribe"
            ]
            self.assertEqual(len(dealer_subs), 1, f"expected 1 sub for plain dealer, got {subs}")

    def test_real_node_wake_path_preference_pause_restart_resume_outage_handoff_and_refusal(self) -> None:
        """Full end-to-end wake-path test on a real temporary Ekip 0.2.2 node."""
        prov_claude = _StandinProvider("ok")
        prov_codex = _StandinProvider("ok")
        self.addCleanup(prov_claude.close)
        self.addCleanup(prov_codex.close)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td).resolve()
            repo, env = self._make_repo(root, "rec_repo")
            self._cli(repo, env, "init", "--as", "operator")
            self._cli(repo, env, "budget", "40M/day", "--as", "operator")
            self._cli(repo, env, "space", "work", "--as", "operator")
            self._cli(repo, env, "space", "grid", "--as", "operator")
            grid_id = self._space_id(repo, "grid")
            work_id = self._space_id(repo, "work")

            # Store dummy secrets for the two local metered stand-in routes.
            self._cli(repo, env, "secret", "set", "dummy_claude", stdin_text="sk-test-claude-123\n")
            self._cli(repo, env, "secret", "set", "dummy_codex", stdin_text="sk-test-codex-456\n")

            # Register bodies via `ekip body` (`--acp` for workers so Ekip records explicit turns/tool_calls)
            # and attach loopback metered stand-in routes in bodies.json.
            self._cli(repo, env, "body", "dealer", "--open", "--", PY, "-IB", str(HERE / "grid.py"))
            for bname in ("claude", "codex"):
                self._cli(
                    repo,
                    env,
                    "body",
                    bname,
                    "--acp",
                    "--",
                    PY,
                    "-IB",
                    str(Path(__file__).resolve()),
                    "worker",
                )
            self._patch_bodies_json(
                env,
                {
                    "claude": {
                        "habitat": "plain",
                        "env": {"MODEL": "{model_proxy}", "KEY": "{stand_in}"},
                        "metered": {
                            "provider": "anthropic",
                            "upstream": f"http://127.0.0.1:{prov_claude.port}",
                            "secret": "dummy_claude",
                            "header": "authorization",
                            "scheme": "Bearer ",
                        },
                    },
                    "codex": {
                        "habitat": "plain",
                        "env": {"MODEL": "{model_proxy}", "KEY": "{stand_in}"},
                        "metered": {
                            "provider": "openai",
                            "upstream": f"http://127.0.0.1:{prov_codex.port}",
                            "secret": "dummy_codex",
                            "header": "authorization",
                            "scheme": "Bearer ",
                        },
                    },
                },
            )

            # Spawn dedicated pool workers first (offline, before serve starts) so we know their exact real keys.
            worker_seed_claude = json.dumps({"work": work_id, "dealer_label": "dealer", "endpoint": "/v1/messages"})
            worker_seed_codex = json.dumps({"work": work_id, "dealer_label": "dealer", "endpoint": "/v1/responses"})
            for body_name, label, wseed in (
                ("claude", "worker-claude", worker_seed_claude),
                ("codex", "worker-codex", worker_seed_codex),
            ):
                self._cli(
                    repo,
                    env,
                    "spawn",
                    "--body",
                    body_name,
                    "--label",
                    label,
                    "--grant",
                    f"read:{work_id}",
                    "--grant",
                    f"write:{work_id}",
                    "--seed",
                    wseed,
                    "--as",
                    "operator",
                )
            claude_key = self._parse_spawn_key(repo, env, "worker-claude")
            codex_key = self._parse_spawn_key(repo, env, "worker-codex")

            # Spawn the REAL `grid.py` coordinator with approved pool [claude, codex] on `work`.
            dealer_seed = json.dumps(
                {
                    "grid": grid_id,
                    "recovery": {
                        "space": work_id,
                        "pool": [
                            {
                                "key": claude_key,
                                "body": "claude",
                                "provider": "anthropic",
                                "permissions": "open-ro",
                                "data_policy": "local-test",
                            },
                            {
                                "key": codex_key,
                                "body": "codex",
                                "provider": "openai",
                                "permissions": "open-ro",
                                "data_policy": "local-test",
                            },
                        ],
                        "search_timeout_ms": 3000,
                        "cooldown_base_ms": 1000,
                        "cooldown_max_ms": 5000,
                        "max_attempts": 2,
                    },
                }
            )
            self._cli(
                repo,
                env,
                "spawn",
                "--body",
                "dealer",
                "--label",
                "dealer",
                "--grant",
                f"read:{grid_id}",
                "--grant",
                f"write:{grid_id}",
                "--grant",
                f"read:{work_id}",
                "--grant",
                f"write:{work_id}",
                "--seed",
                dealer_seed,
                "--as",
                "operator",
            )
            dealer_key = self._parse_spawn_key(repo, env, "dealer")
            log_path = root / "node.log"

            def count_dealer_filter_subs() -> int:
                return sum(
                    1
                    for e in pulse.read(repo)
                    if e["in"] == "kernel"
                    and e["by"] == dealer_key
                    and pulse.parse(e["body"]).get("op") == "subscribe"
                    and pulse.parse(e["body"]).get("repeat") is True
                )

            def has_bootstrapped(agent_key: str) -> bool:
                return any(
                    e["in"] == "kernel"
                    and e["by"] == agent_key
                    and pulse.parse(e["body"]).get("op") == "subscribe"
                    for e in pulse.read(repo)
                )

            # ---- Phase 1: Boot node, wait for both dedicated workers + dealer to bootstrap ----
            proc = self._start_node(repo, env, log_path)
            try:
                self._wait_until(
                    "bootstrap subscriptions for claude, codex, and dealer",
                    lambda: has_bootstrapped(claude_key)
                    and has_bootstrapped(codex_key)
                    and count_dealer_filter_subs() == 2,
                )

                # ---- Phase 2: Preference change (`prefer: ["codex", "claude"]`) via real CLI ----
                # Emit area `pref_area` AFTER setting human preference to `codex` first!
                self._cli(
                    repo,
                    env,
                    "recovery",
                    "--in",
                    work_id,
                    "--as",
                    "operator",
                    "--set",
                    json.dumps({"prefer": ["codex", "claude"], "max_attempts": 2, "cooldown_ms": 1000}),
                )
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    grid_id,
                    "--as",
                    "operator",
                    "--body",
                    json.dumps({"grid": 1, "kind": "area", "area": "pref_area", "signals": [], "files": ["a"], "risk": 3}),
                )
                pref_task = "grid-pref_area-history"
                self._wait_until(
                    "pref_area completed on preferred codex body",
                    lambda: any(
                        d.get("decision") == "completed" and d.get("worker") == codex_key
                        for d in self._decisions_for(self._query_events(repo, env, work_id), pref_task)
                    ),
                    timeout=12.0,
                )
                pref_asgns = self._assignments_for(self._query_events(repo, env, work_id), pref_task)
                self.assertEqual(len(pref_asgns), 1)
                self.assertIn(f"worker-{codex_key}", pref_asgns[0]["tags"])
                # Confirm person-authored ekip-recovery-v1 subscription was registered ONCE (still 2 repeating subs).
                self.assertEqual(count_dealer_filter_subs(), 2)

                # ---- Phase 3: Pause -> Real Node Restart -> Still Paused -> Resume ----
                self._cli(
                    repo,
                    env,
                    "recovery",
                    "--in",
                    work_id,
                    "--as",
                    "operator",
                    "--set",
                    json.dumps({"paused": True, "prefer": ["claude", "codex"], "max_attempts": 2, "cooldown_ms": 1000}),
                )
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    grid_id,
                    "--as",
                    "operator",
                    "--body",
                    json.dumps({"grid": 1, "kind": "area", "area": "outage_area", "signals": [], "files": ["b"], "risk": 3}),
                )
                outage_task = "grid-outage_area-history"
                self._wait_until(
                    "outage_area blocked while paused",
                    lambda: any(
                        d.get("decision") == "blocked" and d.get("reason") == "recovery_paused"
                        for d in self._decisions_for(self._query_events(repo, env, work_id), outage_task)
                    ),
                )
                self.assertEqual(self._assignments_for(self._query_events(repo, env, work_id), outage_task), [])
            except BaseException:
                if log_path.exists():
                    print("=== NODE LOG ===\n" + log_path.read_text()[-2500:], file=sys.stderr)
                try:
                    for r in self._query_events(repo, env, work_id):
                        ev = r.get("event", r)
                        print("WORK:", ev.get("by", "")[:8], ev.get("tags"), str(ev.get("body"))[:200], file=sys.stderr)
                except Exception:
                    pass
                raise
            finally:
                self._stop_node(proc)

            # REAL NODE RESTART: start a brand-new `ekip serve` process on the same repo!
            prov_claude.set_mode("503")
            proc2 = self._start_node(repo, env, log_path)
            try:
                # Verify `paused: true` persisted across restart even when a new grid event wakes dealer!
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    grid_id,
                    "--as",
                    "operator",
                    "--body",
                    json.dumps({"grid": 1, "kind": "note", "after_restart": True}),
                )
                time.sleep(1.5)
                self.assertEqual(
                    self._assignments_for(self._query_events(repo, env, work_id), outage_task),
                    [],
                    "paused override must persist across node restart",
                )
                rec_after_restart = json.loads(
                    self._cli(repo, env, "recovery", "--in", work_id, "--as", "operator")
                )
                self.assertTrue(rec_after_restart["effective"].get("paused"))

                # ---- Phase 4: Resume -> Eligible Outage (HTTP 503) -> Automatic Cross-Provider Handoff ----
                # Resuming via `ekip recovery` wakes dealer directly through its person-origin subscription!
                self._cli(
                    repo,
                    env,
                    "recovery",
                    "--in",
                    work_id,
                    "--as",
                    "operator",
                    "--set",
                    json.dumps({"paused": False, "prefer": ["claude", "codex"], "max_attempts": 2, "cooldown_ms": 1000}),
                )
                self._wait_until(
                    "outage_area handed off from claude (503) to codex and completed",
                    lambda: any(
                        d.get("decision") == "completed" and d.get("worker") == codex_key and d.get("attempt") == 2
                        for d in self._decisions_for(self._query_events(repo, env, work_id), outage_task)
                    ),
                    timeout=25.0,
                )
                outage_asgns = self._assignments_for(self._query_events(repo, env, work_id), outage_task)
                self.assertEqual(len(outage_asgns), 2)
                self.assertIn(f"worker-{claude_key}", outage_asgns[0]["tags"])
                self.assertIn("attempt-1", outage_asgns[0]["tags"])
                self.assertIn(f"worker-{codex_key}", outage_asgns[1]["tags"])
                self.assertIn("attempt-2", outage_asgns[1]["tags"])
                self.assertIn(f"after-{outage_asgns[0]['id']}", outage_asgns[1]["tags"])
                self.assertTrue(any(t.startswith("failure-") for t in outage_asgns[1]["tags"]))
                self.assertEqual(outage_asgns[0]["body"], outage_asgns[1]["body"])

                # ---- Phase 5: Structured Policy Refusal -> ZERO Transfer ----
                # First give claude one fresh healthy wake (person mention while provider_a returns 200 OK)
                # so claude re-enters ready (`ended`/`ended`) state cleanly.
                prov_claude.set_mode("ok")
                before_ok = len(prov_claude.calls)
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    work_id,
                    "--as",
                    "operator",
                    "--tag",
                    f"@{claude_key}",
                    "--body",
                    f"@{claude_key} health check",
                )
                self._wait_until(
                    "claude fresh healthy wake before refusal test",
                    lambda: len(prov_claude.calls) > before_ok,
                )
                time.sleep(0.6)

                # Now switch provider_a to structured Anthropic refusal and emit a new grid area.
                prov_claude.set_mode("refusal")
                refusal_task = "grid-refusal_area-history"
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    grid_id,
                    "--as",
                    "operator",
                    "--body",
                    json.dumps({"grid": 1, "kind": "area", "area": "refusal_area", "signals": [], "files": ["c"], "risk": 3}),
                )
                self._wait_until(
                    "refusal_area blocked with zero handoff",
                    lambda: any(
                        d.get("decision") == "blocked"
                        and d.get("reason") in ("needs_review", "policy_refusal")
                        for d in self._decisions_for(self._query_events(repo, env, work_id), refusal_task)
                    ),
                    timeout=25.0,
                )
                # Trigger another wake past cooldown & search_timeout to verify zero late transfer!
                time.sleep(1.5)
                self._cli(
                    repo,
                    env,
                    "emit",
                    "--in",
                    grid_id,
                    "--as",
                    "operator",
                    "--body",
                    json.dumps({"grid": 1, "kind": "note", "recheck_refusal": True}),
                )
                time.sleep(1.5)
                ref_asgns = self._assignments_for(self._query_events(repo, env, work_id), refusal_task)
                self.assertEqual(len(ref_asgns), 1, f"refusal must NEVER transfer: {ref_asgns}")
                self.assertIn(f"worker-{claude_key}", ref_asgns[0]["tags"])
                # Subscription count stayed strictly 2 across restart and all wakes!
                self.assertEqual(count_dealer_filter_subs(), 2)
            except BaseException:
                if log_path.exists():
                    print("=== NODE LOG (PHASE 4-5) ===\n" + log_path.read_text()[-3000:], file=sys.stderr)
                try:
                    for r in self._query_events(repo, env, work_id):
                        ev = r.get("event", r)
                        print("WORK2:", ev.get("by", "")[:8], ev.get("tags"), str(ev.get("body")), file=sys.stderr)
                except Exception:
                    pass
                raise
            finally:
                self._stop_node(proc2)


if __name__ == "__main__":
    if sys.argv[1:] == ["worker"]:
        raise SystemExit(_standin_worker_main())
    unittest.main()
