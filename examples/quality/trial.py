#!/usr/bin/env python3
"""End-to-end disposable-node trial of the Quality Factory on a real local `ekip serve` node.

    python3 examples/quality/trial.py [--keep]

Zero model calls. Runs inside one fresh temp directory with its own HOME and EKIP_STATE:
- `steward.py` runs as a real sealed native `script` agent (0 model tokens).
- `claims` is gated by `gate_check.py` via `ekip check` / `ekip gate` (sealed kernel gate).
- Proves LIVE against a real `ekip serve` process:
  1. An agent that ends unarmed early (`[stop-early]`) is re-woken by the script steward until settled.
  2. Self-validation forgery (`[forge-self-val]`, fake JSON `validator`) is blocked via signed `ev["by"]`.
  3. Tampered repro tests (`[tamper-repro]`) are rejected via steward-computed SHA-256 Vault TCB hash.
  4. Real `SIGKILL` (`kill -9`) on the live `ekip serve` process mid-flight recovers cleanly on restart
     with zero duplicate fixes.
  5. Once all obligations settle, the swarm scales back to 0 active sessions (`Status: QUIET`).
"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))

import steward  # noqa: E402


def wait_for(predicate, timeout: float = 30.0, step: float = 0.25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        val = predicate()
        if val:
            return val
        time.sleep(step)
    return None


class QualityTrial:
    def __init__(self, root: Path, ekip_bin: str | None = None):
        self.root = root.resolve()
        self.ekip = ekip_bin or os.environ.get("EKIP_BIN") or str(REPO_ROOT / "target" / "debug" / "ekip")
        self.swarm = self.root / "swarm"
        self.home = self.root / "home"
        self.state_dir = self.root / "state"
        self.slow_marker = self.root / "slow.marker"
        self.env = {
            "HOME": str(self.home),
            "EKIP_STATE": str(self.state_dir),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        self.ids: dict = {}
        self.node: subprocess.Popen | None = None

    def run(self, *args: str, check: bool = True) -> str:
        p = subprocess.run([self.ekip, *args], cwd=self.swarm, env=self.env, capture_output=True, text=True, timeout=60)
        if check and p.returncode != 0:
            raise RuntimeError(f"ekip {' '.join(args)}: {p.stderr.strip() or p.stdout.strip()}")
        return p.stdout.strip()

    def query(self, space: str) -> list[dict]:
        raw = self.run("query", "--in", space, "--limit", "100000", "--as", "owner")
        return [json.loads(line) for line in raw.splitlines() if line.strip() and '"event"' in line[:12]]

    def setup(self) -> dict:
        for d in (self.swarm, self.home, self.state_dir):
            d.mkdir(parents=True, exist_ok=True)
        self.run("init", "--as", "owner")
        spaces = {name: self.run("space", name, "--as", "owner") for name in ("quality", "claims", "quality-items")}

        py = os.path.realpath(sys.executable)
        py_root = os.path.realpath(sys.base_prefix)
        self.run("interpreter", "python", py, "--read", py_root)

        # Register sealed kernel gate check on `claims` space (runs gate_check.py sealed, no network).
        self.run("check", "quality-gate", "--read", py_root, "--read", str(HERE), "--", py, "-I", str(HERE / "gate_check.py"))
        self.run("gate", "claims", "--check", "quality-gate", "--as", "owner")

        # Store steward.py in quality-items for the native sealed script body.
        steward_item = self.run("emit", "--in", "quality-items", "--body-file", str(HERE / "steward.py"), "--tag", "script", "--as", "owner")
        owner = self.query("quality-items")[0]["event"]["by"]

        # Register two distinct bodies (worker & validator) running the inert stand-in.
        worker_cmd = [py, "-I", str(HERE / "standin_worker.py")]
        self.run("body", "worker-body", "--ms", "15000", "--env", f"TRIAL_SLOW_MARKER={self.slow_marker}", "--open", "--", *worker_cmd)
        self.run("body", "validator-body", "--ms", "15000", "--open", "--", *worker_cmd)

        # Pre-create steward first so worker/validator know its key; update steward seed via second setup order:
        # Actually spawn worker & validator first with placeholder, then steward? Better: spawn steward first,
        # OR pass worker/validator keys after spawning them and let steward subscribe to quality & claims!
        # Wait: worker needs steward key only for optional @mention, while steward subscribes to space events directly!
        worker = json.loads(
            self.run(
                "spawn",
                "--seed",
                json.dumps({"role": "worker", "quality": spaces["quality"], "claims": spaces["claims"], "steward": "steward"}),
                "--body",
                "worker-body",
                "--name",
                "worker",
                "--label",
                "quality-worker",
                "--grant",
                "read:quality",
                "--grant",
                "write:quality",
                "--grant",
                "read:claims",
                "--grant",
                "write:claims",
                "--as",
                "owner",
            )
        )
        validator = json.loads(
            self.run(
                "spawn",
                "--seed",
                json.dumps({"role": "validator", "quality": spaces["quality"], "claims": spaces["claims"], "steward": "steward"}),
                "--body",
                "validator-body",
                "--name",
                "validator",
                "--label",
                "quality-validator",
                "--grant",
                "read:quality",
                "--grant",
                "write:quality",
                "--grant",
                "read:claims",
                "--as",
                "owner",
            )
        )

        steward_seed = {
            "quality": spaces["quality"],
            "claims": spaces["claims"],
            "persons": [owner],
            "workers": {"search": worker["key"], "validate": validator["key"], "fix": worker["key"]},
            "deadline_ms": 5000,
            "max_attempts": 4,
            "human_queue_cap": 10,
            "require_cross_vendor": True,
            "require_gate_admission": True,
        }
        st_rec = json.loads(
            self.run(
                "spawn",
                "--seed",
                json.dumps(steward_seed),
                "--script",
                steward_item,
                "--interpreter",
                "python",
                "--name",
                "steward",
                "--label",
                "quality-steward",
                "--grant",
                "read:quality",
                "--grant",
                "write:quality",
                "--grant",
                "read:claims",
                "--as",
                "owner",
            )
        )

        # Repeating subscriptions:
        # - Steward wakes on owner/worker/validator posts in `quality` AND on admitted claims in `claims`.
        self.run("subscribe", "--repeat", "--in", "quality", "--by", owner, "--by", worker["key"], "--by", validator["key"], "--as", "steward")
        self.run("subscribe", "--repeat", "--in", "claims", "--origin", "admitted", "--as", "steward")
        # - Worker and Validator wake on dispatches mentioning their key.
        self.run("subscribe", "--repeat", "--in", "quality", "--tag", "@" + worker["key"], "--as", "worker")
        self.run("subscribe", "--repeat", "--in", "quality", "--tag", "@" + validator["key"], "--as", "validator")

        self.ids = {
            "spaces": spaces,
            "owner": owner,
            "worker": worker["key"],
            "validator": validator["key"],
            "steward": st_rec["key"],
        }
        return self.ids

    def start(self, wake_steward: bool = False) -> None:
        if wake_steward:
            self.run("wake", "steward", "--in", "quality", "--as", "owner")
        log_path = self.root / "node.log"
        log_file = open(log_path, "a", encoding="utf-8")
        self.node = subprocess.Popen(
            [
                self.ekip,
                "--dir",
                str(self.swarm),
                "serve",
                "--timer-floor",
                "1000",
                "--rest",
                "200",
                "--window",
                "150",
                "--jitter",
                "50",
                "--grace",
                "500",
            ],
            cwd=self.swarm,
            env=self.env,
            stdin=subprocess.DEVNULL,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        time.sleep(0.8)

    def stop(self, sigkill: bool = False) -> None:
        if self.node is None:
            return
        if sigkill:
            os.kill(self.node.pid, signal.SIGKILL)
        else:
            self.node.terminate()
        try:
            self.node.wait(timeout=10)
        except subprocess.TimeoutExpired:
            os.kill(self.node.pid, signal.SIGKILL)
            self.node.wait(timeout=5)
        self.node = None

    def open_obligation(self, oid: str, target: str, revision: str = "rev-live-001") -> None:
        body = json.dumps({"quality": 1, "kind": "obligation", "obligation": oid, "target": target, "revision": revision})
        self.run("emit", "--in", "quality", "--body", body, "--tag", "quality", "--tag", "obligation", "--as", "owner")

    def state(self) -> dict:
        rows = self.query("quality") + self.query("claims")
        bodies = {self.ids["worker"]: "worker-body", self.ids["validator"]: "validator-body"}
        return steward.reduce_obligations(
            rows,
            max_attempts=4,
            human_queue_cap=10,
            require_cross_vendor=True,
            require_gate_admission=True,
            agent_bodies=bodies,
            persons={self.ids["owner"]},
            deadline_ms=5000,
            now_ms=int(time.time() * 1000),
        )


def run_trial(keep: bool = False) -> int:
    root = Path(tempfile.mkdtemp(prefix="ekip-quality-trial-"))
    trial = QualityTrial(root)
    checks: list[tuple[str, bool, str]] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        checks.append((name, bool(ok), detail))
        mark = "ok  " if ok else "FAIL"
        suffix = f": {detail}" if detail and not ok else ""
        print(f"{mark} {name}{suffix}", flush=True)

    try:
        trial.setup()
        trial.start()

        # 1. Early-stop recovery + self-validation forgery + Vault TCB repro tamper on live node!
        trial.open_obligation("OB-EARLY", "mod_a.py [stop-early]")
        trial.open_obligation("OB-FORGE", "mod_b.py [forge-self-val]")
        trial.open_obligation("OB-TAMPER", "mod_c.py [tamper-repro]")

        settled = wait_for(
            lambda: all(
                trial.state()["obligations"].get(oid, {}).get("state") == "prevented"
                for oid in ("OB-EARLY", "OB-FORGE", "OB-TAMPER")
            ),
            timeout=45.0,
        )
        st = trial.state()
        expect(
            "early-stopping worker is re-woken by 0-token script steward until prevented",
            st["obligations"]["OB-EARLY"]["state"] == "prevented" and st["obligations"]["OB-EARLY"]["attempts"]["search"] >= 2,
            str(st["obligations"]["OB-EARLY"]),
        )
        expect(
            "self-validation with forged JSON body name is blocked by signed event writer",
            st["obligations"]["OB-FORGE"]["state"] == "prevented"
            and any(v["obligation"] == "OB-FORGE" and "self-validation refused" in v["why"] for v in st["trust_violations"])
            and st["obligations"]["OB-FORGE"]["validation"]["validator_by"] == trial.ids["validator"],
            str(st["trust_violations"]),
        )
        expect(
            "tampered repro_test hash is rejected via Vault TCB before honest retry succeeds",
            st["obligations"]["OB-TAMPER"]["state"] == "prevented"
            and any(v["obligation"] == "OB-TAMPER" and "Vault TCB failure" in v["why"] for v in st["trust_violations"])
            and st["obligations"]["OB-TAMPER"]["attempts"]["fix"] >= 2,
            str(st["trust_violations"]),
        )

        # 2. Real SIGKILL (kill -9) on the live ekip serve process mid-flight + restart recovery!
        trial.open_obligation("OB-CRASH", "mod_d.py [slow]")
        saw_slow = wait_for(lambda: trial.slow_marker.is_file(), timeout=20.0)
        expect("slow worker started mid-flight before SIGKILL", bool(saw_slow))
        trial.stop(sigkill=True)
        # Restart fresh node and wake steward to replay the log and recover unfinished obligations.
        trial.start(wake_steward=True)

        recovered = wait_for(
            lambda: trial.state()["obligations"].get("OB-CRASH", {}).get("state") == "prevented",
            timeout=45.0,
        )
        st2 = trial.state()
        admitted_fixes_crash = [
            r
            for r in trial.query("claims")
            if r.get("origin") == "admitted"
            and json.loads(r["event"]["body"]).get("kind") == "fix"
            and json.loads(r["event"]["body"]).get("obligation") == "OB-CRASH"
        ]
        expect(
            "real SIGKILL on ekip serve recovers OB-CRASH on restart with zero duplicate fixes",
            bool(recovered) and len(admitted_fixes_crash) == 1,
            f"state={st2['obligations'].get('OB-CRASH', {}).get('state')} fixes={len(admitted_fixes_crash)}",
        )
        expect(
            "owed view reports QUIET (0 obligations owed) after all work settles",
            "Status: QUIET" in steward.render_owed_view(st2),
            steward.render_owed_view(st2),
        )
    finally:
        trial.stop()
        if not keep:
            shutil.rmtree(root, ignore_errors=True)
        else:
            print(f"kept trial folder: {root}")

    failed = [c for c in checks if not c[1]]
    print(f"\nQuality Factory live trial: {len(checks) - len(failed)}/{len(checks)} passed.")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(run_trial(keep="--keep" in sys.argv))
