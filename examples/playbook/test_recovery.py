#!/usr/bin/env python3
"""Deterministic offline tests for Ekip 0.2.2 Contract v1 recovery scheduler.

Standard library unittest only. Zero live nodes, zero paid runs, zero text parsing.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import grid  # noqa: E402
import pulse  # noqa: E402
import recovery  # noqa: E402


class MockEkip022Kernel:
    """Offline mock of Ekip 0.2.2 Contract v1 MCP tools (`inspect`, `query`, `emit`, `subscribe`).

    Mirrors Astra's Rust kernel checks (`assignment.rs`, `recovery.rs`, `node.rs`, `tools.rs`):
      - Assignment emits carry ONLY `space`, `body`, and `assignment` (no extra options).
      - Generates exact kernel tags (`ekip-assignment-v1`, `task-*`, `worker-*`, `attempt-*`,
        and `after-*`, `failure-*` on handoffs).
      - Target worker must be ready (`last_how == "ended"`, `last_signal.reason == "ended"`,
        no hold, no stuck gate, `needs_review` false, no pending wake).
      - Transfer requires `last_how == "failed"`, `reason == "provider_unavailable"`,
        `source == "provider"`, `no_work is True`, `retry_at_ms` absent or elapsed,
        distinct body, matching `sealed`/`writes`/`habitat`, and matching journal-normalized grants.
      - Withdrawn (`undone`) assignment heads refuse further assignment and appear when `undone: True`.
      - Idempotent retry on lost ack returns the exact existing event id.
      - Tracks every `subscribe` timer call so tests enforce `<= 1` timer per reconcile step.
    """

    def __init__(
        self,
        *,
        scheduler_key: str = "sched_pub",
        start_ms: int = 1_000_000,
        page_limit: int = 500,
    ):
        self.scheduler_key = scheduler_key
        self.now_ms = start_ms
        self.page_limit = page_limit
        self._seq = 0
        self.events: list[dict[str, Any]] = []
        self.agents: dict[str, dict[str, Any]] = {}
        self.subscribes: list[dict[str, Any]] = []
        self.schedules: list[dict[str, Any]] = []
        self.budget_state: dict[str, Any] = {
            "budget_tokens_per_day": 40_000_000,
            "used_tokens_today": 0,
            "open_estimate": 0,
            "spent_usd": 0.0,
            "ceiling_usd": None,
        }
        self.emits: list[dict[str, Any]] = []
        self.queries: list[dict[str, Any]] = []
        self.fail_next_assignment: str | None = None  # "lost_ack" | "conflict" | "rejected"
        self.stall_query_cursor: bool = False
        self._idempotency: dict[tuple[str, str, str, str, str | None, str | None], str] = {}

    def clock(self) -> int:
        return self.now_ms

    def advance(self, delta_ms: int) -> None:
        self.now_ms += delta_ms

    def set_agent(
        self,
        key: str,
        body: str,
        *,
        agent_id: str | None = None,
        held: Any = None,
        stuck_gates: Any = None,
        needs_review: bool = False,
        pending_wake: bool = False,
        sealed: bool = True,
        writes: bool = False,
        habitat: str = "sealed",
        spaces: list[dict[str, Any]] | None = None,
        last_how: str | None = "ended",
        last_signal: Any = "DEFAULT_BOOT",
        closed_at_ms: int | None = None,
    ) -> None:
        aid = agent_id or f"ag_{key}"
        if last_signal == "DEFAULT_BOOT":
            last_signal = {
                "wake": f"boot_{key}",
                "reason": "ended",
                "source": "kernel",
                "no_work": False,
                "retry_at_ms": None,
            }
        if spaces is None:
            spaces = [
                {"id": "work", "name": "work", "read": True, "write": True},
                {"id": aid, "name": f"journal-{aid}", "read": True, "write": True},
            ]
        # Track closed_at internally for kernel cooldown_ms enforcement (matches assignment.rs:93).
        if not hasattr(self, "agent_closed_at"):
            self.agent_closed_at: dict[str, int | None] = {}
        if closed_at_ms is not None:
            self.agent_closed_at[key] = closed_at_ms
        elif last_how in ("failed", "ended", "capped", "lost"):
            self.agent_closed_at[key] = self.now_ms
        else:
            self.agent_closed_at[key] = None
        self.agents[key] = {
            "id": aid,
            "key": key,
            "body": body,
            "held": held,
            "stuck_gates": [] if stuck_gates is None else stuck_gates,
            "needs_review": needs_review,
            "pending_wake": pending_wake,
            "sealed": sealed,
            "writes": writes,
            "habitat": habitat,
            "spaces": spaces,
            "last_how": last_how,
            "last_signal": last_signal,
        }

    def append_raw(
        self,
        *,
        space: str,
        by: str,
        body: Any,
        tags: list[str] | None = None,
        at_ms: int | None = None,
        eid: str | None = None,
        undone: dict[str, Any] | None = None,
        origin: str = "internal",
        stamped: bool = True,
    ) -> str:
        if eid is None:
            self._seq += 1
            eid = f"ev{self._seq:04d}"
        row: dict[str, Any] = {
            "event": {
                "id": eid,
                "in": space,
                "by": by,
                "at": [self.now_ms if at_ms is None else at_ms, 0],
                "body": body,
                "tags": list(tags or []),
            },
            "origin": origin,
            "stamped": stamped,
            "tainted": False,
        }
        if undone is not None:
            row["undone"] = undone
        self.events.append(row)
        return eid

    def _strategy_tags(self, strat: recovery.RecoveryStrategy) -> list[str]:
        tags = [recovery.RECOVERY_TAG]
        for k, v in strat.to_emit_dict().items():
            tags.append(f"recovery:{k}={json.dumps(v, separators=(',', ':'))}")
        return tags

    def _strategy_from_tags(self, tags: list[str]) -> dict[str, Any]:
        fields: dict[str, Any] = {}
        for t in tags:
            if t == recovery.RECOVERY_TAG:
                continue
            if not t.startswith("recovery:") or "=" not in t:
                raise recovery.RejectedError("malformed recovery settings")
            name, val = t[len("recovery:") :].split("=", 1)
            fields[name] = json.loads(val)
        return recovery.validate_recovery_strategy(fields).to_emit_dict()

    def _strategy_head(self, space: str, *, coordinator: str | None) -> dict[str, Any] | None:
        for r in reversed(self.events):
            if not isinstance(r, dict) or not isinstance(r.get("event"), dict):
                continue
            if r.get("undone") or not r.get("stamped", True):
                continue
            ev = r["event"]
            if ev["in"] != space or recovery.RECOVERY_TAG not in ev["tags"]:
                continue
            if coordinator is None and r.get("origin") == "person":
                return ev
            if coordinator is not None and r.get("origin") == "internal" and ev["by"] == coordinator:
                return ev
        return None

    def recovery_strategy_view(self, space: str, coordinator: str | None = None) -> dict[str, Any]:
        coord = coordinator or self.scheduler_key
        own = self._strategy_head(space, coordinator=coord)
        steer = self._strategy_head(space, coordinator=None)
        swarm = self._strategy_from_tags(own["tags"]) if own else {}
        human = self._strategy_from_tags(steer["tags"]) if steer else {}
        effective: dict[str, Any] = {}
        for fname in ("paused", "prefer", "max_attempts", "cooldown_ms", "target_parallelism"):
            if fname in human:
                effective[fname] = human[fname]
            elif fname in swarm:
                effective[fname] = swarm[fname]
        rev = f"{own['id'] if own else ''}:{steer['id'] if steer else ''}"
        return {"revision": rev, "swarm": swarm, "human": human, "effective": effective}

    def set_human_recovery(self, space: str, strategy: dict[str, Any], *, by: str = "owner_pub") -> str:
        """Simulate a person steering via `/recovery` or `ekip recovery --set` (origin='person')."""
        validated = recovery.validate_recovery_strategy(strategy)
        tags = self._strategy_tags(validated)
        head = self._strategy_head(space, coordinator=None)
        if head and head["tags"] == tags:
            return head["id"]
        return self.append_raw(
            space=space,
            by=by,
            body=json.dumps(validated.to_emit_dict(), separators=(",", ":")),
            tags=tags,
            origin="person",
            stamped=True,
        )

    def edit_human_recovery(self, space: str, **updates: Any) -> str:
        """Simulate cockpit single-field `/recovery` edit preserving other human overrides."""
        current = dict(self.recovery_strategy_view(space)["human"])
        for k, v in updates.items():
            if v is None:
                current.pop(k, None)
            else:
                current[k] = v
        return self.set_human_recovery(space, current)

    def mark_undone(self, eid: str, *, by: str = "owner_pub") -> None:
        for row in self.events:
            if isinstance(row, dict) and isinstance(row.get("event"), dict) and row["event"].get("id") == eid:
                row["undone"] = {"by": by, "id": f"undo_{eid}"}
                return
        raise KeyError(f"event {eid} not found")

    def _current_task_chain(self, space: str, task: str, *, include_undone: bool = False) -> list[dict[str, Any]]:
        task_tag = f"task-{task}"
        out = []
        for r in self.events:
            if not isinstance(r, dict) or not isinstance(r.get("event"), dict):
                continue
            if not include_undone and r.get("undone"):
                continue
            ev = r["event"]
            if (
                ev["in"] == space
                and ev["by"] == self.scheduler_key
                and recovery.CONTRACT_TAG in ev["tags"]
                and task_tag in ev["tags"]
            ):
                out.append(ev)
        return out

    def _normalized_grants(self, agent: dict[str, Any]) -> list[tuple[str, bool, bool]]:
        aid = agent.get("id")
        out = []
        for s in agent.get("spaces") or []:
            sid = "journal" if s["id"] == aid else s["id"]
            out.append((sid, bool(s["read"]), bool(s["write"])))
        return sorted(set(out))

    def call(self, tool: str, args: dict[str, Any]) -> Any:
        if tool == "inspect":
            scope = args.get("scope")
            if scope == "agents":
                return {"agents": list(self.agents.values())}
            if scope == "schedules":
                return {"schedules": list(self.schedules)}
            if scope == "budget":
                return {"budget": dict(self.budget_state)}
            raise AssertionError(f"unexpected inspect args: {args}")

        if tool == "query":
            self.queries.append(dict(args))
            if "recovery" in args:
                assert set(args.keys()) == {"recovery"}, f"recovery query carried extra keys: {sorted(args)}"
                return self.recovery_strategy_view(args["recovery"])
            flt = args.get("filter", {})
            spaces = set(flt.get("in", []))
            want_undone = bool(args.get("undone", False))
            limit = min(int(args.get("limit", 500)), self.page_limit)
            cursor = args.get("cursor", "")
            start = int(cursor) if cursor else 0
            matching = []
            for r in self.events:
                if not isinstance(r, dict) or not isinstance(r.get("event"), dict):
                    matching.append(r)
                    continue
                if r["event"]["in"] not in spaces:
                    continue
                if not want_undone and r.get("undone"):
                    continue
                matching.append(r)
            batch = matching[start : start + limit]
            if self.stall_query_cursor and batch:
                return {"events": batch, "cursor": cursor}
            next_cursor = str(start + len(batch)) if batch else cursor
            return {"events": batch, "cursor": next_cursor}

        if tool == "subscribe":
            self.subscribes.append(dict(args))
            if args.get("repeat") and isinstance(args.get("filter"), dict):
                self.schedules.append(
                    {
                        "key": self.scheduler_key,
                        "stopped": False,
                        "has_filter": True,
                        "timer_ms": args.get("timer"),
                        "filter": dict(args["filter"]),
                    }
                )
            return {"ok": True}

        if tool == "emit":
            self.emits.append(dict(args))
            if "recovery" in args:
                assert set(args.keys()) == {"space", "recovery"}, (
                    f"recovery emit carried forbidden extra options: {sorted(args)}"
                )
                space = args["space"]
                validated = recovery.validate_recovery_strategy(args["recovery"])
                tags = self._strategy_tags(validated)
                head = self._strategy_head(space, coordinator=self.scheduler_key)
                if head and head["tags"] == tags:
                    return {"id": head["id"]}
                eid = self.append_raw(
                    space=space,
                    by=self.scheduler_key,
                    body=json.dumps(validated.to_emit_dict(), separators=(",", ":")),
                    tags=tags,
                    origin="internal",
                    stamped=True,
                )
                return {"id": eid}
            if "assignment" in args:
                # Contract v1: NO other emit options permitted.
                assert set(args.keys()) == {"space", "body", "assignment"}, (
                    f"assignment emit carried forbidden extra options: {sorted(args)}"
                )
                space = args["space"]
                body = args["body"]
                asgn = args["assignment"]
                assert set(asgn.keys()) <= {"task", "worker", "previous", "failed_wake", "strategy_revision"}, (
                    f"unexpected assignment fields: {sorted(asgn)}"
                )
                task = recovery.validate_task_name(asgn["task"])
                worker = asgn["worker"]
                previous = asgn.get("previous")
                failed_wake = asgn.get("failed_wake")
                strategy_revision = asgn.get("strategy_revision")
                recovery.validate_assignment_body(body)

                if self.fail_next_assignment == "rejected":
                    self.fail_next_assignment = None
                    raise recovery.RejectedError("unsupported assignment request")
                if self.fail_next_assignment == "conflict":
                    self.fail_next_assignment = None
                    raise recovery.ConflictError("assignment conflict; read the current owner")

                # Check withdrawn head (matching assignment.rs:39).
                all_rows = [
                    r
                    for r in self.events
                    if isinstance(r, dict)
                    and isinstance(r.get("event"), dict)
                    and r["event"]["in"] == space
                    and r["event"]["by"] == self.scheduler_key
                    and recovery.CONTRACT_TAG in r["event"]["tags"]
                    and f"task-{task}" in r["event"]["tags"]
                ]
                if all_rows and all_rows[-1].get("undone"):
                    raise recovery.RejectedError("assignment withdrawn; review required")

                idem_key = (space, task, worker, body, previous, failed_wake)
                if idem_key in self._idempotency:
                    return {"id": self._idempotency[idem_key]}

                chain = [r["event"] for r in all_rows]
                if previous is None:
                    if chain:
                        raise recovery.ConflictError("assignment conflict; read the current owner")
                    attempt = 1
                else:
                    if not chain or chain[-1]["id"] != previous:
                        raise recovery.ConflictError("assignment conflict; read the current owner")
                    if chain[-1]["body"] != body:
                        raise recovery.RejectedError("handoff body must be identical")
                    if not failed_wake:
                        raise recovery.RejectedError("handoff requires failed_wake")
                    attempt = len(chain) + 1

                # Enforce kernel recovery strategy at commit time (matches assignment.rs:172-188).
                sview = self.recovery_strategy_view(space)
                seff = sview["effective"]
                if seff.get("paused") is True:
                    raise recovery.RejectedError("recovery assignments paused")
                if strategy_revision is not None and strategy_revision != sview["revision"]:
                    raise recovery.RejectedError("recovery strategy changed; query again")
                if isinstance(seff.get("max_attempts"), int) and attempt > seff["max_attempts"]:
                    raise recovery.RejectedError("recovery attempt limit reached")

                next_agent = self.agents.get(worker)
                if not next_agent:
                    raise recovery.RejectedError("worker not registered")
                if (
                    next_agent.get("held") is not None
                    or next_agent.get("needs_review")
                    or next_agent.get("pending_wake")
                    or next_agent.get("stuck_gates")
                    or next_agent.get("last_how") != "ended"
                    or (next_agent.get("last_signal") or {}).get("reason") != "ended"
                ):
                    raise recovery.RejectedError("next worker is not ready")

                if previous is None:
                    tags = [recovery.CONTRACT_TAG, f"task-{task}", f"worker-{worker}", "attempt-1"]
                else:
                    prev_w = next(t[7:] for t in chain[-1]["tags"] if t.startswith("worker-"))
                    prev_agent = self.agents.get(prev_w, {})
                    if prev_w == worker or prev_agent.get("body") == next_agent.get("body"):
                        raise recovery.RejectedError("handoff requires distinct model bodies")
                    cd_ms = int(seff.get("cooldown_ms") or 0)
                    closed_at = getattr(self, "agent_closed_at", {}).get(prev_w)
                    if cd_ms > 0 and (closed_at is None or closed_at + cd_ms > self.now_ms):
                        raise recovery.RejectedError("recovery cooldown has not elapsed")
                    prev_sig = prev_agent.get("last_signal") or {}
                    retry_at = prev_sig.get("retry_at_ms")
                    if (
                        prev_agent.get("last_how") != "failed"
                        or prev_sig.get("wake") != failed_wake
                        or prev_sig.get("reason") != "provider_unavailable"
                        or prev_sig.get("source") != "provider"
                        or prev_sig.get("no_work") is not True
                        or (isinstance(retry_at, int) and retry_at > self.now_ms)
                    ):
                        raise recovery.RejectedError("handoff needs a confirmed, unused provider failure past its retry window")
                    if (
                        prev_agent.get("sealed") != next_agent.get("sealed")
                        or prev_agent.get("writes") != next_agent.get("writes")
                        or prev_agent.get("habitat") != next_agent.get("habitat")
                    ):
                        raise recovery.RejectedError("worker execution permissions differ")
                    if self._normalized_grants(prev_agent) != self._normalized_grants(next_agent):
                        raise recovery.RejectedError("worker grants differ")
                    tags = [
                        recovery.CONTRACT_TAG,
                        f"task-{task}",
                        f"worker-{worker}",
                        f"attempt-{attempt}",
                        f"after-{previous}",
                        f"failure-{failed_wake}",
                    ]

                eid = self.append_raw(space=space, by=self.scheduler_key, body=body, tags=tags)
                self._idempotency[idem_key] = eid
                if self.fail_next_assignment == "lost_ack":
                    self.fail_next_assignment = None
                    raise recovery.LostAckError("connection reset after write")
                return {"id": eid}

            # Plain emit (HQ decision record, never tagged ekip-assignment-v1)
            tags = list(args.get("tags") or [])
            assert recovery.CONTRACT_TAG not in tags, "legacy emit must NEVER forge ekip-assignment-v1!"
            eid = self.append_raw(space=args["space"], by=self.scheduler_key, body=args["body"], tags=tags)
            return {"id": eid}

        raise AssertionError(f"unexpected tool call: {tool}")


FIXTURE_A_POOL = [
    {"key": "codex_key", "body": "codex-astra", "provider": "openai", "permissions": "rw-worktree", "data_policy": "private-local"},
    {"key": "claude_key", "body": "claude-fable", "provider": "anthropic", "permissions": "rw-worktree", "data_policy": "private-local"},
]

FIXTURE_B_POOL = [
    {"key": "agy_key", "body": "agy-neon", "provider": "google", "permissions": "ro-verify", "data_policy": "sealed-zero-net"},
    {"key": "local_key", "body": "ollama-qwen", "provider": "local", "permissions": "ro-verify", "data_policy": "sealed-zero-net"},
]


def _make_body(rev: str = "a" * 40, ceiling: int = 500_000) -> str:
    return recovery.encode_assignment_body(
        revision=rev,
        budget_ceiling=ceiling,
        inputs={"area": "scheduler", "path": "state-model"},
        checkpoints=[],
    )


class RecoveryContractTests(unittest.TestCase):
    def _build(
        self,
        pool: list[dict[str, Any]],
        *,
        budget_remaining: int = 200_000,
        min_required: int = 50_000,
        page_limit: int = 500,
        verifier_keys: list[str] | None = None,
        owner_keys: list[str] | None = None,
        max_attempts: int | None = None,
        query_max_pages: int = 200,
    ) -> tuple[MockEkip022Kernel, recovery.RecoveryScheduler]:
        k = MockEkip022Kernel(page_limit=page_limit)
        for p in pool:
            k.set_agent(p["key"], p["body"])
        sched = recovery.RecoveryScheduler(
            call=k.call,
            clock=k.clock,
            space="work",
            scheduler_key=k.scheduler_key,
            pool=pool,
            budget={"remaining": budget_remaining, "min_required": min_required},
            verifier_keys=verifier_keys or ["verifier_pub"],
            owner_keys=owner_keys or ["owner_pub"],
            max_attempts=max_attempts,
            query_max_pages=query_max_pages,
        )
        return k, sched

    # =========================================================================
    # 1. Two distinct adapter fixtures: dispatch -> confirmed provider_unavailable
    #    -> exact Contract v1 handoff -> fenced completion.
    # =========================================================================

    def test_two_distinct_adapter_fixtures_handoff_and_fenced_completion(self):
        for name, pool in (("fixture_A_openai_anthropic", FIXTURE_A_POOL), ("fixture_B_google_local", FIXTURE_B_POOL)):
            with self.subTest(fixture=name):
                k, sched = self._build(pool)
                body = _make_body()
                w1, w2 = pool[0]["key"], pool[1]["key"]

                # Initial dispatch (records pre_dispatch_wake from bootstrap)
                d0 = sched.dispatch_initial("job_1", body)
                self.assertEqual(d0.decision, "dispatched")
                self.assertEqual(d0.worker, w1)
                self.assertEqual(d0.attempt, 1)
                self.assertEqual(d0.pre_dispatch_wake, f"boot_{w1}")
                a1 = d0.assignment_id
                self.assertIsNotNone(a1)
                self.assertEqual(len(k.subscribes), 1)
                self.assertTrue(
                    all(q.get("undone") is True for q in k.queries if "filter" in q)
                )
                self.assertTrue(any(q == {"recovery": "work"} for q in k.queries))

                # Confirmed provider_unavailable with source=provider, last_how=failed, no_work=True
                k.advance(1_000)
                k.set_agent(
                    w1,
                    pool[0]["body"],
                    last_how="failed",
                    last_signal={
                        "wake": "wk_101",
                        "reason": "provider_unavailable",
                        "source": "provider",
                        "no_work": True,
                        "retry_at_ms": None,
                    },
                )
                k.subscribes.clear()
                d1 = sched.reconcile_task("job_1")
                self.assertEqual(d1.decision, "handed_off")
                self.assertEqual(d1.worker, w2)
                self.assertEqual(d1.attempt, 2)
                self.assertEqual(d1.previous_assignment, a1)
                self.assertEqual(d1.failed_wake, "wk_101")
                self.assertEqual(d1.pre_dispatch_wake, f"boot_{w2}")
                self.assertEqual(len(k.subscribes), 1)
                a2 = d1.assignment_id

                # Verify kernel tags & byte-identical body
                asgn_events = k._current_task_chain("work", "job_1")
                self.assertEqual(len(asgn_events), 2)
                self.assertEqual(asgn_events[1]["body"], body)
                self.assertIn(f"after-{a1}", asgn_events[1]["tags"])
                self.assertIn("failure-wk_101", asgn_events[1]["tags"])
                self.assertIn(f"worker-{w2}", asgn_events[1]["tags"])

                # Ownership check: w1 is fenced out, w2 owns a2
                rows = recovery.query_space(k.call, "work")
                self.assertFalse(
                    recovery.check_worker_ownership(
                        rows, task="job_1", scheduler_key=k.scheduler_key, worker_key=w1, expected_assignment_id=a1
                    )
                )
                self.assertTrue(
                    recovery.check_worker_ownership(
                        rows, task="job_1", scheduler_key=k.scheduler_key, worker_key=w2, expected_assignment_id=a2
                    )
                )

                # w2 writes fenced result -> completed, 0 timers
                k.append_raw(
                    space="work",
                    by=w2,
                    body=json.dumps({"kind": "result", "task": "job_1", "assignment": a2, "outcome": "passed"}),
                )
                k.subscribes.clear()
                d2 = sched.reconcile_task("job_1")
                self.assertEqual(d2.decision, "completed")
                self.assertEqual(k.subscribes, [])

    # =========================================================================
    # 2. Outage to recovery, retry_at_ms window, fresh-wake requirement, & both-down
    # =========================================================================

    def test_outage_to_recovery_with_fresh_wake_and_single_timer(self):
        k, sched = self._build(FIXTURE_A_POOL)
        body = _make_body()
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        sched.dispatch_initial("job_outage", body)

        # w1 hits provider_unavailable (no Retry-After) -> hands off to ready w2
        k.advance(1_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_a1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d1 = sched.reconcile_task("job_outage")
        self.assertEqual((d1.decision, d1.worker, d1.attempt), ("handed_off", w2, 2))
        w1_ready_at = k.now_ms + sched.cooldown_base_ms

        # w2 ALSO goes provider_unavailable 2s later -> BOTH DOWN! Single timer set for w1 cooldown.
        k.advance(2_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_b1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        k.subscribes.clear()
        d2 = sched.reconcile_task("job_outage")
        self.assertEqual(d2.decision, "waiting_cooldown")
        self.assertEqual(len(k.subscribes), 1)
        self.assertEqual(k.subscribes[0]["timer"], w1_ready_at - k.now_ms)

        # At w1_ready_at, w1 STILL has not completed a fresh successful wake -> kernel would reject it!
        # Scheduler waits/blocks cleanly with `no_ready_worker_needs_fresh_wake` (ZERO failed emit).
        k.now_ms = w1_ready_at
        restarted = recovery.RecoveryScheduler(
            call=k.call,
            clock=k.clock,
            space="work",
            scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL,
            budget={"remaining": 200_000, "min_required": 50_000},
        )
        emits_before = len(k.emits)
        d_not_ready = restarted.reconcile_task("job_outage")
        self.assertEqual((d_not_ready.decision, d_not_ready.reason), ("blocked", "no_ready_worker_needs_fresh_wake"))
        self.assertEqual(sum(1 for e in k.emits[emits_before:] if "assignment" in e), 0)

        # Now w1 completes a fresh successful wake (last_how="ended", reason="ended") -> hands off!
        k.set_agent(
            w1,
            "codex-astra",
            last_how="ended",
            last_signal={"wake": "wk_a_recovered", "reason": "ended", "source": "kernel", "no_work": False, "retry_at_ms": None},
        )
        k.subscribes.clear()
        d3 = restarted.reconcile_task("job_outage")
        self.assertEqual((d3.decision, d3.worker, d3.attempt), ("handed_off", w1, 3))
        self.assertEqual(d3.failed_wake, "wk_b1")
        self.assertEqual(d3.pre_dispatch_wake, "wk_a_recovered")
        self.assertEqual(len(k.subscribes), 1)

        # w1 completes on attempt 3
        k.append_raw(
            space="work",
            by=w1,
            body=json.dumps({"kind": "result", "task": "job_outage", "assignment": d3.assignment_id, "outcome": "fixed"}),
        )
        d4 = restarted.reconcile_task("job_outage")
        self.assertEqual(d4.decision, "completed")

    def test_provider_retry_at_window_honored_and_fresh_approved_worker_selected(self):
        pool_3 = FIXTURE_A_POOL + [
            {"key": "agy_fresh", "body": "agy-neon", "provider": "google", "permissions": "rw-worktree", "data_policy": "private-local"},
        ]
        k, sched = self._build(pool_3)
        w1, w2, w3 = pool_3[0]["key"], pool_3[1]["key"], pool_3[2]["key"]
        sched.dispatch_initial("job_rwin", _make_body())

        # w1 fails with active retry_at_ms (Retry-After) and w2 is ALSO unavailable; w3 is freshly bootstrapped.
        k.advance(1_000)
        retry_at = k.now_ms + 30_000
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_rw1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": retry_at},
        )
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_old_fail", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        # While retry_at > now_ms, scheduler MUST wait (kernel rejects handoff before retry window elapses).
        k.subscribes.clear()
        d_wait = sched.reconcile_task("job_rwin")
        self.assertEqual((d_wait.decision, d_wait.reason), ("waiting_retry_window", "provider_retry_at_pending"))
        self.assertEqual(len(k.subscribes), 1)
        self.assertEqual(k.subscribes[0]["timer"], 30_000)

        # Once retry_at elapses, w2 still lacks a fresh wake -> picks freshly bootstrapped approved w3!
        k.now_ms = retry_at
        d_go = sched.reconcile_task("job_rwin")
        self.assertEqual((d_go.decision, d_go.worker, d_go.attempt), ("handed_off", w3, 2))

    def test_both_down_simultaneously_at_attempt_1_waits_then_bounds_handoffs(self):
        k, sched = self._build(FIXTURE_B_POOL, max_attempts=2)
        body = _make_body()
        w1, w2 = FIXTURE_B_POOL[0]["key"], FIXTURE_B_POOL[1]["key"]
        sched.dispatch_initial("job_both", body)

        k.advance(1_000)
        retry_w2 = k.now_ms + 120_000
        k.set_agent(
            w1,
            "agy-neon",
            last_how="failed",
            last_signal={"wake": "wk_1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        k.set_agent(
            w2,
            "ollama-qwen",
            last_how="failed",
            last_signal={"wake": "wk_0", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": retry_w2},
        )
        k.subscribes.clear()
        d1 = sched.reconcile_task("job_both")
        self.assertEqual(d1.decision, "waiting_cooldown")
        self.assertEqual(len(k.subscribes), 1)
        self.assertEqual(k.subscribes[0]["timer"], retry_w2 - k.now_ms)

        # At retry_w2, w2 finishes a fresh successful wake -> hands off to w2 (attempt 2 == max_attempts)
        k.now_ms = retry_w2
        k.set_agent(w2, "ollama-qwen")  # default bootstrapped ended/ended
        d2 = sched.reconcile_task("job_both")
        self.assertEqual((d2.decision, d2.worker, d2.attempt), ("handed_off", w2, 2))

        # If w2 fails at max_attempts -> hard stops blocked (`handoff_budget_exhausted`), 0 timers!
        k.advance(1_000)
        k.set_agent(
            w2,
            "ollama-qwen",
            last_how="failed",
            last_signal={"wake": "wk_2", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        k.subscribes.clear()
        d3 = sched.reconcile_task("job_both")
        self.assertEqual(d3.decision, "blocked")
        self.assertEqual(d3.reason, "handoff_budget_exhausted")
        self.assertEqual(k.subscribes, [])

    # =========================================================================
    # 3. Pre-dispatch bootstrap wake comparison & startup -> open -> ended flow
    # =========================================================================

    def test_pre_dispatch_bootstrap_wake_waits_for_startup_evidence(self):
        k, sched = self._build(FIXTURE_A_POOL)
        w1 = FIXTURE_A_POOL[0]["key"]
        d0 = sched.dispatch_initial("job_boot", _make_body())
        self.assertEqual(d0.pre_dispatch_wake, f"boot_{w1}")

        # Immediately after dispatch (+1s, even after scheduler restart!), inspect STILL shows
        # the worker's prior ended bootstrap wake -> MUST wait for evidence, NOT flag ended_without_result!
        k.advance(1_000)
        restarted = recovery.RecoveryScheduler(
            call=k.call, clock=k.clock, space="work", scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL, budget={"remaining": 200_000, "min_required": 50_000},
        )
        d1 = restarted.reconcile_task("job_boot")
        self.assertEqual((d1.decision, d1.reason), ("running", "waiting_worker_startup"))
        self.assertEqual(len(k._current_task_chain("work", "job_boot")), 1)

        # Worker actually opens its session: last_how=None, reason="open"
        k.advance(2_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how=None,
            last_signal={"wake": "wk_live_1", "reason": "open", "source": "kernel", "no_work": False, "retry_at_ms": None},
        )
        d2 = restarted.reconcile_task("job_boot")
        self.assertEqual((d2.decision, d2.reason), ("running", "in_flight"))

        # Worker ends new wake without writing a result -> NOW blocks on ended_without_result (not completed!)
        k.advance(2_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how="ended",
            last_signal={"wake": "wk_live_1", "reason": "ended", "source": "kernel", "no_work": False, "retry_at_ms": None},
        )
        d3 = restarted.reconcile_task("job_boot")
        self.assertEqual((d3.decision, d3.reason), ("blocked", "ended_without_result"))

    # =========================================================================
    # 4. Replay & restart BEFORE and AFTER handoff (with small query pagination)
    # =========================================================================

    def test_replay_and_restart_before_and_after_handoff_with_pagination(self):
        k, sched1 = self._build(FIXTURE_A_POOL, page_limit=2)
        body = _make_body()
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        d0 = sched1.dispatch_initial("job_restart", body)

        # Restart BEFORE handoff (fresh scheduler instance, zero in-memory state)
        sched2 = recovery.RecoveryScheduler(
            call=k.call, clock=k.clock, space="work", scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL, budget={"remaining": 200_000, "min_required": 50_000},
        )
        k.advance(5_000)
        # Re-calling dispatch_initial after restart must reconcile (NOT emit a duplicate attempt-1!)
        d_before = sched2.dispatch_initial("job_restart", body)
        self.assertEqual(d_before.decision, "running")
        self.assertEqual(d_before.assignment_id, d0.assignment_id)
        self.assertEqual(len(k._current_task_chain("work", "job_restart")), 1)

        # Trigger handoff
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_r1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_ho = sched2.reconcile_task("job_restart")
        self.assertEqual((d_ho.decision, d_ho.worker, d_ho.attempt), ("handed_off", w2, 2))

        # Restart AFTER handoff (brand-new scheduler instance over paginated space!)
        sched3 = recovery.RecoveryScheduler(
            call=k.call, clock=k.clock, space="work", scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL, budget={"remaining": 200_000, "min_required": 50_000},
        )
        k.advance(5_000)
        d_after = sched3.reconcile_task("job_restart")
        self.assertEqual(d_after.decision, "running")
        self.assertEqual(d_after.worker, w2)
        self.assertEqual(d_after.attempt, 2)
        self.assertEqual(len(k._current_task_chain("work", "job_restart")), 2)

    # =========================================================================
    # 5. Partial claims, prior verification preservation & duplicate/late results
    # =========================================================================

    def test_partial_claims_preserve_prior_verification_and_forbid_handoff(self):
        k, sched = self._build(FIXTURE_A_POOL, verifier_keys=["verifier_pub"])
        body = _make_body()
        w1 = FIXTURE_A_POOL[0]["key"]
        d0 = sched.dispatch_initial("job_partial", body)
        a1 = d0.assignment_id

        k.append_raw(space="work", by=w1, body=json.dumps({"kind": "claim", "task": "job_partial", "assignment": a1, "claim": "c1"}))
        k.append_raw(space="work", by="verifier_pub", body=json.dumps({"kind": "verification", "task": "job_partial", "assignment": a1, "claim": "c1", "verdict": "reproduced"}))
        k.append_raw(space="work", by=w1, body=json.dumps({"kind": "claim", "task": "job_partial", "assignment": a1, "claim": "c2"}))

        # Even if inspect reports provider_unavailable with no_work=True, partial claims FORBID handoff!
        k.advance(1_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_p1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d1 = sched.reconcile_task("job_partial")
        self.assertEqual(d1.decision, "draining_partial_claims")
        self.assertEqual(d1.preserved_verifications, 1)
        self.assertEqual(d1.open_partial_claims, 1)
        self.assertEqual(len(k._current_task_chain("work", "job_partial")), 1)

        # Drain c2 verification + completion result -> completed with BOTH verifications preserved
        k.append_raw(space="work", by="verifier_pub", body=json.dumps({"kind": "verification", "task": "job_partial", "assignment": a1, "claim": "c2", "verdict": "reproduced"}))
        k.append_raw(space="work", by=w1, body=json.dumps({"kind": "result", "task": "job_partial", "assignment": a1, "outcome": "settled"}))
        d2 = sched.reconcile_task("job_partial")
        self.assertEqual(d2.decision, "completed")
        self.assertEqual(d2.preserved_verifications, 2)
        self.assertEqual(d2.open_partial_claims, 0)

    def test_duplicate_late_stale_and_untrusted_events_are_ignored(self):
        k, sched = self._build(FIXTURE_A_POOL)
        body = _make_body()
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        d0 = sched.dispatch_initial("job_fence", body)
        a1 = d0.assignment_id

        # Rogue author tries to emit fake ekip-assignment-v1 -> ignored!
        k.append_raw(
            space="work",
            by="rogue_pub",
            body=body,
            tags=[recovery.CONTRACT_TAG, "task-job_fence", f"worker-{w2}", "attempt-2", f"after-{a1}", "failure-fake"],
        )

        # Legitimate handoff to w2
        k.advance(1_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_f1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d1 = sched.reconcile_task("job_fence")
        a2 = d1.assignment_id
        self.assertEqual((d1.worker, d1.attempt), (w2, 2))

        # Late stale result from w1 carrying old fence a1 -> IGNORED!
        stale_ev = {
            "id": "late_1",
            "by": w1,
            "at": [k.now_ms + 500, 0],
            "body": json.dumps({"kind": "result", "task": "job_fence", "assignment": a1, "outcome": "stale"}),
            "tags": [],
        }
        rows = recovery.query_space(k.call, "work")
        self.assertFalse(
            recovery.accept_fenced_result(rows, task="job_fence", scheduler_key=k.scheduler_key, candidate_event=stale_ev)
        )
        k.append_raw(space="work", by=w1, body=stale_ev["body"], eid="late_1")

        # Stale result must NOT complete job_fence!
        d2 = sched.reconcile_task("job_fence")
        self.assertEqual(d2.decision, "running")
        self.assertGreaterEqual(d2.ignored_stale_count, 2)

        # Legitimate result from w2 + duplicate second result from w2
        k.append_raw(space="work", by=w2, body=json.dumps({"kind": "result", "task": "job_fence", "assignment": a2, "outcome": "ok"}))
        k.append_raw(space="work", by=w2, body=json.dumps({"kind": "result", "task": "job_fence", "assignment": a2, "outcome": "dup"}))
        d3 = sched.reconcile_task("job_fence")
        self.assertEqual(d3.decision, "completed")
        self.assertGreaterEqual(d3.ignored_stale_count, 3)

    # =========================================================================
    # 6. CRITICAL REGRESSION (mirrors test_control_deadline.py):
    #    Every blocked / hold / stop / review state STILL PRESENT at 1s, 61s,
    #    and 121s (AND across scheduler restarts) — ZERO handoffs or overrides!
    # =========================================================================

    def test_blocked_and_control_states_persist_at_1s_61s_and_121s_including_after_restart(self):
        cases = [
            ("stuck_gate", dict(stuck_gates=[{"gate": "g1", "refused": 4}], last_how="ended", last_signal=None), "blocked", "stuck_gate"),
            ("needs_review", dict(needs_review=True, last_how="failed", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None}), "blocked", "needs_review"),
            ("capped_how", dict(last_how="capped", last_signal=None), "blocked", "capped"),
            ("capped_signal", dict(last_how="capped", last_signal={"wake": "w1", "reason": "capped", "source": "kernel", "no_work": True, "retry_at_ms": None}), "blocked", "capped"),
            ("held_with_retry_at", dict(held={"tries": 4, "why": "held", "retry_at": 1_200_000}, last_how="failed", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None}), "waiting_hold", "agent_held"),
            ("held_no_retry_at", dict(held={"tries": 4, "why": "held"}, last_how="failed", last_signal=None), "blocked", "agent_held"),
            ("policy_refusal", dict(last_how="ended", last_signal={"wake": "w1", "reason": "policy_refusal", "source": "provider", "no_work": True, "retry_at_ms": None}), "blocked", "policy_refusal"),
            ("authentication_required", dict(last_how="failed", last_signal={"wake": "w1", "reason": "authentication_required", "source": "harness", "no_work": True, "retry_at_ms": None}), "blocked", "authentication_required"),
            ("rate_limited_wait", dict(last_how="failed", last_signal={"wake": "w1", "reason": "rate_limited", "source": "provider", "no_work": True, "retry_at_ms": 1_200_000}), "waiting_rate_limit", "rate_limited"),
            ("rate_limited_no_retry", dict(last_how="failed", last_signal={"wake": "w1", "reason": "rate_limited", "source": "provider", "no_work": True, "retry_at_ms": None}), "blocked", "rate_limited"),
            ("unknown_reason", dict(last_how="failed", last_signal={"wake": "w1", "reason": "unknown", "source": "harness", "no_work": True, "retry_at_ms": None}), "blocked", "unknown"),
            ("failed_reason", dict(last_how="failed", last_signal={"wake": "w1", "reason": "failed", "source": "kernel", "no_work": True, "retry_at_ms": None}), "blocked", "failed"),
            ("lost_reason", dict(last_how="failed", last_signal={"wake": "w1", "reason": "lost", "source": "kernel", "no_work": True, "retry_at_ms": None}), "blocked", "lost"),
            ("ended_without_result", dict(last_how="ended", last_signal={"wake": "w1", "reason": "ended", "source": "kernel", "no_work": True, "retry_at_ms": None}), "blocked", "ended_without_result"),
            ("provider_unavail_partial_work", dict(last_how="failed", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": False, "retry_at_ms": None}), "blocked", "provider_unavailable_with_possible_work"),
            ("provider_unavail_harness_source", dict(last_how="failed", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "harness", "no_work": True, "retry_at_ms": None}), "blocked", "provider_unavailable_non_provider_source"),
            ("provider_unavail_non_failed_how", dict(last_how="ended", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None}), "blocked", "unclosed_or_non_failed_wake"),
        ]
        for label, fields, expected_dec, expected_reason in cases:
            with self.subTest(state=label):
                k, sched = self._build(FIXTURE_A_POOL)
                w1 = FIXTURE_A_POOL[0]["key"]
                d0 = sched.dispatch_initial("job_ctrl", _make_body())
                self.assertEqual((d0.worker, d0.attempt), (w1, 1))
                k.set_agent(w1, "codex-astra", **fields)

                # Probe at t = +1s, +61s, and +121s (restarting scheduler each time!)
                for offset_ms in (1_000, 61_000, 121_000):
                    k.now_ms = 1_000_000 + offset_ms
                    k.subscribes.clear()
                    fresh_sched = recovery.RecoveryScheduler(
                        call=k.call, clock=k.clock, space="work", scheduler_key=k.scheduler_key,
                        pool=FIXTURE_A_POOL, budget={"remaining": 200_000, "min_required": 50_000},
                    )
                    dec = fresh_sched.reconcile_task("job_ctrl")
                    self.assertEqual(dec.decision, expected_dec, f"{label} at +{offset_ms}ms")
                    self.assertEqual(dec.reason, expected_reason, f"{label} at +{offset_ms}ms")
                    self.assertEqual(dec.worker, w1)
                    self.assertEqual(dec.attempt, 1)
                    self.assertIsNone(dec.emitted_assignment_id)
                    self.assertEqual(len(k._current_task_chain("work", "job_ctrl")), 1)
                    self.assertLessEqual(len(k.subscribes), 1)

    def test_ambiguous_silence_and_explicit_stop_persist_at_1s_61s_121s(self):
        # 1. Ambiguous silence (session open / never closes): running at 1s, blocked at 61s & 121s, NEVER hands off!
        k, sched = self._build(FIXTURE_A_POOL)
        w1 = FIXTURE_A_POOL[0]["key"]
        sched.dispatch_initial("job_silent", _make_body())
        k.set_agent(w1, "codex-astra", last_how=None, last_signal={"wake": "w1", "reason": "open", "source": "kernel", "no_work": False, "retry_at_ms": None})
        for offset_ms, exp_dec in ((1_000, "running"), (61_000, "blocked"), (121_000, "blocked")):
            k.now_ms = 1_000_000 + offset_ms
            k.subscribes.clear()
            dec = sched.reconcile_task("job_silent")
            self.assertEqual(dec.decision, exp_dec)
            self.assertEqual((dec.worker, dec.attempt), (w1, 1))
            self.assertEqual(len(k._current_task_chain("work", "job_silent")), 1)

        # 2. Explicit owner stop precedes even confirmed provider_unavailable at 1s, 61s, 121s!
        k2, sched2 = self._build(FIXTURE_A_POOL, owner_keys=["owner_pub"])
        sched2.dispatch_initial("job_stop", _make_body())
        k2.append_raw(space="work", by="owner_pub", body=json.dumps({"kind": "stop", "task": "job_stop", "reason": "paused by owner"}))
        k2.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        for offset_ms in (1_000, 61_000, 121_000):
            k2.now_ms = 1_000_000 + offset_ms
            dec = sched2.reconcile_task("job_stop")
            self.assertEqual((dec.decision, dec.reason), ("blocked", "explicit_stop_or_hold"))
            self.assertEqual(len(k2._current_task_chain("work", "job_stop")), 1)

    # =========================================================================
    # 7. Withdrawn assignment head (`undone: true`), fail-closed pagination,
    #    grants/execution-perm checks, and concurrent-task avoidance.
    # =========================================================================

    def test_withdrawn_assignment_head_blocks_rollback_and_earlier_results(self):
        k, sched = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        d0 = sched.dispatch_initial("job_undo", _make_body())
        a1 = d0.assignment_id

        k.advance(1_000)
        k.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_u1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        d1 = sched.reconcile_task("job_undo")
        a2 = d1.assignment_id
        self.assertEqual((d1.decision, d1.worker, d1.attempt), ("handed_off", w2, 2))

        # Person withdraws attempt-2!
        assert a2 is not None
        k.mark_undone(a2, by="owner_pub")

        # Even if w1 submits a result for attempt-1, it MUST NOT be accepted!
        earlier_res = {
            "id": "res_old",
            "by": w1,
            "at": [k.now_ms + 500, 0],
            "body": json.dumps({"kind": "result", "task": "job_undo", "assignment": a1, "outcome": "old"}),
            "tags": [],
        }
        k.append_raw(space="work", by=w1, body=earlier_res["body"], eid="res_old")
        rows = recovery.query_space(k.call, "work")
        self.assertFalse(
            recovery.accept_fenced_result(rows, task="job_undo", scheduler_key=k.scheduler_key, candidate_event=earlier_res)
        )
        self.assertFalse(
            recovery.check_worker_ownership(rows, task="job_undo", scheduler_key=k.scheduler_key, worker_key=w1, expected_assignment_id=a1)
        )
        k.subscribes.clear()
        emits_before = len(k.emits)
        d2 = sched.reconcile_task("job_undo")
        self.assertEqual((d2.decision, d2.reason), ("blocked", "ambiguous_ownership"))
        self.assertEqual(k.subscribes, [])
        self.assertEqual(len(k.emits), emits_before)

    def test_incomplete_pagination_and_unreadable_head_fail_closed(self):
        # 7a. Stalled pagination cursor -> fails closed with zero side effects
        k, sched = self._build(FIXTURE_A_POOL, page_limit=1)
        sched.dispatch_initial("job_page", _make_body())
        k.stall_query_cursor = True
        k.subscribes.clear()
        emits_before = len(k.emits)
        d_stall = sched.reconcile_task("job_page")
        self.assertEqual((d_stall.decision, d_stall.reason), ("blocked", "incomplete_or_unreadable_history"))
        self.assertEqual(k.subscribes, [])
        self.assertEqual(len(k.emits), emits_before)

        # 7b. Exceeding max_pages -> fails closed
        k2, sched2 = self._build(FIXTURE_A_POOL, page_limit=1, query_max_pages=1)
        k2.append_raw(space="work", by="other", body="{}")
        k2.append_raw(space="work", by="other", body="{}")
        d_trunc = sched2.dispatch_initial("job_trunc", _make_body())
        self.assertEqual((d_trunc.decision, d_trunc.reason), ("blocked", "incomplete_or_unreadable_history"))

        # 7c. Unreadable row in space -> fails closed
        k3, sched3 = self._build(FIXTURE_A_POOL)
        sched3.dispatch_initial("job_corrupt", _make_body())
        k3.events.append({"event": {"id": "", "by": ""}})  # corrupted row
        d_bad = sched3.reconcile_task("job_corrupt")
        self.assertEqual((d_bad.decision, d_bad.reason), ("blocked", "incomplete_or_unreadable_history"))

    def test_grants_execution_permissions_bootstrap_and_concurrent_task_avoidance(self):
        # 7d. Differing execution permissions (`writes`) or extra space grant rejected,
        #     while distinct private journal IDs are normalized and ACCEPTED!
        k, sched = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        sched.dispatch_initial("job_perm", _make_body())
        k.advance(1_000)
        k.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_g1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})

        # Give w2 wider grant (extra space) -> rejected by scheduler before emit!
        k.set_agent(
            w2,
            "claude-fable",
            spaces=[
                {"id": "work", "name": "work", "read": True, "write": True},
                {"id": "secret_space", "name": "secret", "read": True, "write": False},
                {"id": f"ag_{w2}", "name": f"journal-ag_{w2}", "read": True, "write": True},
            ],
        )
        d_diff_grant = sched.reconcile_task("job_perm")
        self.assertEqual((d_diff_grant.decision, d_diff_grant.reason), ("blocked", "no_eligible_distinct_body"))

        # Give w2 matching grants (different journal id) but different `writes=True` -> rejected!
        k.set_agent(w2, "claude-fable", writes=True)
        d_diff_exec = sched.reconcile_task("job_perm")
        self.assertEqual((d_diff_exec.decision, d_diff_exec.reason), ("blocked", "no_eligible_distinct_body"))

        # Give w2 matching execution perms & journal-normalized grants, but unbootstrapped (`last_how=None`) -> rejected!
        k.set_agent(w2, "claude-fable", last_how=None, last_signal=None)
        d_unboot = sched.reconcile_task("job_perm")
        self.assertEqual((d_unboot.decision, d_unboot.reason), ("blocked", "no_eligible_distinct_body"))

        # Give w2 ready state, BUT assign w2 to another active task (`job_other`) -> avoided (no concurrent tasks)!
        k.set_agent(w2, "claude-fable")
        k.append_raw(
            space="work",
            by=k.scheduler_key,
            body=_make_body(),
            tags=[recovery.CONTRACT_TAG, "task-job_other", f"worker-{w2}", "attempt-1"],
        )
        d_busy = sched.reconcile_task("job_perm")
        self.assertEqual((d_busy.decision, d_busy.reason), ("blocked", "no_eligible_distinct_body"))

        # Complete `job_other` -> w2 is now free and gets handed off `job_perm`!
        other_id = k._current_task_chain("work", "job_other")[0]["id"]
        k.append_raw(
            space="work",
            by=w2,
            body=json.dumps({"kind": "result", "task": "job_other", "assignment": other_id, "outcome": "done"}),
        )
        d_ok = sched.reconcile_task("job_perm")
        self.assertEqual((d_ok.decision, d_ok.worker, d_ok.attempt), ("handed_off", w2, 2))

    # =========================================================================
    # 8. Idempotent retry after lost ack, conflict re-read, NO legacy fallback,
    #    ambiguous ownership, policy/budget gates, and subscription spec.
    # =========================================================================

    def test_lost_ack_retries_identically_conflict_rereads_and_rejected_never_falls_back(self):
        # 8a. Lost acknowledgement -> retries IDENTICAL request and succeeds with same event ID
        k, sched = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        sched.dispatch_initial("job_ack", _make_body())
        k.advance(1_000)
        k.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_ack", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        k.fail_next_assignment = "lost_ack"
        d = sched.reconcile_task("job_ack")
        self.assertEqual((d.decision, d.worker, d.attempt), ("handed_off", w2, 2))
        self.assertEqual(len(k._current_task_chain("work", "job_ack")), 2)

        # 8b. Rejected / unsupported -> NEVER falls back to legacy emit!
        k2, sched2 = self._build(FIXTURE_A_POOL)
        sched2.dispatch_initial("job_rej", _make_body())
        k2.advance(1_000)
        k2.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_rej", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        k2.fail_next_assignment = "rejected"
        emits_before = len(k2.emits)
        d_rej = sched2.reconcile_task("job_rej")
        self.assertEqual((d_rej.decision, d_rej.reason), ("blocked", "assignment_rejected"))
        self.assertEqual(len(k2._current_task_chain("work", "job_rej")), 1)
        new_emits = k2.emits[emits_before:]
        self.assertEqual(sum(1 for e in new_emits if "assignment" in e), 1)
        self.assertFalse(any(recovery.CONTRACT_TAG in (e.get("tags") or []) for e in new_emits))

        # 8c. Conflict -> re-reads space cleanly
        k3, sched3 = self._build(FIXTURE_A_POOL)
        sched3.dispatch_initial("job_conf", _make_body())
        k3.advance(1_000)
        k3.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_conf", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        k3.fail_next_assignment = "conflict"
        d_conf = sched3.reconcile_task("job_conf")
        self.assertEqual((d_conf.decision, d_conf.worker, d_conf.attempt), ("handed_off", w2, 2))

    def test_ambiguous_ownership_takes_zero_side_effects(self):
        k, sched = self._build(FIXTURE_A_POOL)
        body = _make_body()
        k.append_raw(space="work", by=k.scheduler_key, body=body, tags=[recovery.CONTRACT_TAG, "task-job_fork", "worker-codex_key", "attempt-1"])
        k.append_raw(space="work", by=k.scheduler_key, body=body, tags=[recovery.CONTRACT_TAG, "task-job_fork", "worker-claude_key", "attempt-1"])
        k.subscribes.clear()
        emits_before = len(k.emits)
        d = sched.reconcile_task("job_fork")
        self.assertEqual((d.decision, d.reason), ("blocked", "ambiguous_ownership"))
        self.assertIsNone(d.emitted_assignment_id)
        self.assertEqual(k.subscribes, [])
        self.assertEqual(len(k.emits), emits_before)

    def test_permissions_data_policy_distinct_body_and_budget_gates(self):
        bad_pool = [
            {"key": "w1", "body": "codex-a", "provider": "openai", "permissions": "rw", "data_policy": "private"},
            {"key": "w2", "body": "codex-b", "provider": "openai", "permissions": "rw", "data_policy": "private"},
            {"key": "w3", "body": "claude-a", "provider": "anthropic", "permissions": "ro", "data_policy": "private"},
            {"key": "w4", "body": "agy-a", "provider": "google", "permissions": "rw", "data_policy": "public"},
        ]
        k, sched = self._build(bad_pool)
        sched.dispatch_initial("job_pol", _make_body())
        k.advance(1_000)
        k.set_agent("w1", "codex-a", last_how="failed", last_signal={"wake": "wk_pol", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})
        d = sched.reconcile_task("job_pol")
        self.assertEqual((d.decision, d.reason), ("blocked", "no_eligible_distinct_body"))
        self.assertEqual(len(k._current_task_chain("work", "job_pol")), 1)

        k2, sched2 = self._build(FIXTURE_A_POOL, budget_remaining=10_000, min_required=50_000)
        d_b0 = sched2.dispatch_initial("job_bud", _make_body())
        self.assertEqual((d_b0.decision, d_b0.reason), ("blocked", "insufficient_budget"))

    def test_worker_subscription_and_validation_helpers(self):
        sub = recovery.worker_subscription("work", "sched_pub", "codex_key")
        self.assertEqual(
            sub,
            {
                "filter": {
                    "in": ["work"],
                    "by": ["sched_pub"],
                    "tags": ["worker-codex_key", "ekip-assignment-v1"],
                },
                "repeat": True,
            },
        )
        for forbidden in ("cursor", "timer", "count"):
            self.assertNotIn(forbidden, sub)

        with self.assertRaises(ValueError):
            recovery.validate_task_name("bad task!")
        with self.assertRaises(ValueError):
            recovery.validate_task_name("a" * 65)
        with self.assertRaises(ValueError):
            recovery.validate_assignment_body(json.dumps({"revision": "r1", "budget_ceiling": 100, "inputs": {"pad": "x" * 4100}}))
        with self.assertRaises(ValueError):
            recovery.validate_assignment_body(json.dumps({"revision": "r1", "budget_ceiling": 100, "inputs": {}, "secrets": "nope"}))
        with self.assertRaises(ValueError):
            recovery.validate_assignment_body(json.dumps({"revision": "r1", "budget_ceiling": 100, "inputs": {}, "transcript": "nope"}))

    def test_malformed_inspect_and_persistent_conflict_stay_conservative_without_crashing(self):
        for bad_row in (
            {"key": "codex_key", "body": "codex-astra", "held": "unexpected", "stuck_gates": [], "last_how": "failed", "last_signal": None},
            {"key": "codex_key", "body": "codex-astra", "held": None, "stuck_gates": "unexpected", "last_how": "failed", "last_signal": None},
            {"key": "codex_key", "body": "codex-astra", "held": None, "stuck_gates": [], "last_how": "failed", "last_signal": "not-an-object"},
            {"key": "codex_key", "body": "codex-astra", "held": None, "stuck_gates": [], "last_how": "failed", "last_signal": {"wake": "w1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": True}},
            {"key": "codex_key", "body": "codex-astra", "held": None, "stuck_gates": [], "needs_review": "bad", "last_how": "failed", "last_signal": None},
        ):
            k, sched = self._build(FIXTURE_A_POOL)
            sched.dispatch_initial("job_mal", _make_body())
            k.agents["codex_key"] = bad_row
            k.advance(1_000)
            dec = sched.reconcile_task("job_mal")
            self.assertEqual(dec.decision, "blocked")
            self.assertEqual(len(k._current_task_chain("work", "job_mal")), 1)

        # Persistent conflict must terminate cleanly (never RecursionError)
        k2, sched2 = self._build(FIXTURE_A_POOL)
        w1 = FIXTURE_A_POOL[0]["key"]
        sched2.dispatch_initial("job_pconf", _make_body())
        k2.advance(1_000)
        k2.set_agent(w1, "codex-astra", last_how="failed", last_signal={"wake": "wk_pc", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None})

        orig_call = k2.call

        def always_conflict(tool, args):
            if tool == "emit" and "assignment" in args:
                raise recovery.ConflictError("persistent conflict")
            return orig_call(tool, args)

        sched2.call = always_conflict
        dec2 = sched2.reconcile_task("job_pconf")
        self.assertEqual((dec2.decision, dec2.reason), ("blocked", "assignment_conflict"))

    # =========================================================================
    # 9. Shared kernel recovery preferences (`ekip-recovery-v1`):
    #    agent changes preferences, human overrides by field, revision conflicts,
    #    persistence across restart, operational outage recovery, and
    #    non-overridable kernel/scheduler invariants.
    # =========================================================================

    def test_agent_changes_recovery_preferences_at_runtime_without_restart(self):
        k, sched = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]

        # Coordinator sets its own swarm preferences via kernel `emit({"space", "recovery"})`.
        ev1 = sched.set_swarm_preferences(
            {
                "prefer": ["claude-fable", "codex-astra"],
                "max_attempts": 2,
                "cooldown_ms": 30_000,
                "target_parallelism": 1,
                "paused": False,
            }
        )
        # Writing identical preferences is idempotent (same event id).
        ev1_dup = sched.set_swarm_preferences(
            {
                "prefer": ["claude-fable", "codex-astra"],
                "max_attempts": 2,
                "cooldown_ms": 30_000,
                "target_parallelism": 1,
                "paused": False,
            }
        )
        self.assertEqual(ev1, ev1_dup)

        # Initial dispatch honors `prefer`: picks claude-fable (w2) first instead of default codex-astra (w1).
        d0 = sched.dispatch_initial("job_pref_1", _make_body())
        self.assertEqual((d0.decision, d0.worker, d0.attempt), ("dispatched", w2, 1))
        self.assertEqual(d0.strategy_revision, f"{ev1}:")

        # Second concurrent task is gated by `target_parallelism == 1`.
        d_cap = sched.dispatch_initial("job_pref_2", _make_body())
        self.assertEqual((d_cap.decision, d_cap.reason), ("blocked", "target_parallelism_reached"))

        # w2 hits confirmed provider_unavailable at +5s -> must honor cooldown_ms (30s after wake close)!
        k.advance(5_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_p_fail1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        k.subscribes.clear()
        d_wait = sched.reconcile_task("job_pref_1")
        self.assertEqual((d_wait.decision, d_wait.reason), ("waiting_cooldown", "recovery_cooldown_pending"))
        self.assertEqual(len(k.subscribes), 1)
        self.assertEqual(len(k._current_task_chain("work", "job_pref_1")), 1)

        # Advance past 30s cooldown from close -> hands off to codex-astra (w1, attempt 2).
        k.advance(30_000)
        d_ho = sched.reconcile_task("job_pref_1")
        self.assertEqual((d_ho.decision, d_ho.worker, d_ho.attempt), ("handed_off", w1, 2))
        self.assertEqual(d_ho.strategy_revision, f"{ev1}:")

        # Test kernel-enforced cooldown fallback when wake closes AFTER `cur.at_ms + cooldown_ms`
        # (and `inspect` does not expose `closed_at_ms`): kernel rejects with cooldown_pending ->
        # scheduler catches cleanly, arms single timer, and hands off once elapsed!
        k_late, sched_late = self._build(FIXTURE_A_POOL)
        sched_late.set_swarm_preferences({"cooldown_ms": 30_000, "max_attempts": 2})
        sched_late.dispatch_initial("job_late_close", _make_body())
        k_late.advance(40_000)  # cur.at_ms + 30s has passed, now wake closes at +40s
        k_late.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_late", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        k_late.advance(1_000)  # only 1s since close; kernel cooldown needs 29s more
        k_late.subscribes.clear()
        d_late_wait = sched_late.reconcile_task("job_late_close")
        self.assertEqual((d_late_wait.decision, d_late_wait.reason), ("waiting_cooldown", "recovery_cooldown_pending"))
        self.assertEqual(len(k_late.subscribes), 1)
        k_late.advance(30_000)
        d_late_go = sched_late.reconcile_task("job_late_close")
        self.assertEqual((d_late_go.decision, d_late_go.worker, d_late_go.attempt), ("handed_off", w2, 2))

        # If w1 also fails at attempt 2, `max_attempts == 2` (counting initial dispatch) stops handoff.
        k.advance(35_000)
        k.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_p_fail2", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_exhaust = sched.reconcile_task("job_pref_1")
        self.assertEqual((d_exhaust.decision, d_exhaust.reason), ("blocked", "handoff_budget_exhausted"))

        # Empty recovery object clears coordinator's own layer cleanly.
        sched.clear_swarm_preferences()
        sview, serr = sched.read_strategy()
        self.assertIsNone(serr)
        assert sview is not None
        self.assertEqual(sview.swarm.to_emit_dict(), {})
        self.assertEqual(sview.effective.to_emit_dict(), {})

    def test_human_overrides_swarm_preferences_by_field_and_wins_on_revision_conflict(self):
        k, sched = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]

        # 1. Swarm sets defaults.
        sched.set_swarm_preferences(
            {"prefer": ["codex-astra", "claude-fable"], "cooldown_ms": 10_000, "max_attempts": 2}
        )
        # 2. Human overrides ONLY `prefer` and `max_attempts`; `cooldown_ms` stays inherited from swarm!
        h1 = k.set_human_recovery("work", {"prefer": ["claude-fable", "codex-astra"], "max_attempts": 3})
        sv, err = sched.read_strategy()
        self.assertIsNone(err)
        assert sv is not None
        self.assertEqual(sv.effective.prefer, ("claude-fable", "codex-astra"))
        self.assertEqual(sv.effective.max_attempts, 3)
        self.assertEqual(sv.effective.cooldown_ms, 10_000)

        # 3. Swarm writes NEW defaults later -> human's overridden fields STILL win, un-overridden field updates!
        sched.set_swarm_preferences(
            {"prefer": ["codex-astra"], "cooldown_ms": 15_000, "max_attempts": 1}
        )
        sv2, _ = sched.read_strategy()
        assert sv2 is not None
        self.assertEqual(sv2.effective.prefer, ("claude-fable", "codex-astra"))
        self.assertEqual(sv2.effective.max_attempts, 3)
        self.assertEqual(sv2.effective.cooldown_ms, 15_000)

        # Dispatch follows human `prefer` (claude-fable = w2).
        d0 = sched.dispatch_initial("job_human", _make_body())
        self.assertEqual((d0.decision, d0.worker), ("dispatched", w2))

        # 4. Human pauses space via `/recovery work pause`: blocks new dispatches AND handoffs,
        #    while allowing already-assigned `job_human` to finish!
        h_pause = k.edit_human_recovery("work", paused=True)
        d_new_paused = sched.dispatch_initial("job_while_paused", _make_body())
        self.assertEqual((d_new_paused.decision, d_new_paused.reason), ("blocked", "recovery_paused"))

        # Even if w2 fails with confirmed provider_unavailable, `paused: true` blocks handoff.
        k.advance(20_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_h_fail", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_ho_paused = sched.reconcile_task("job_human")
        self.assertEqual((d_ho_paused.decision, d_ho_paused.reason), ("blocked", "recovery_paused"))

        # Work already assigned can still complete while paused!
        k.append_raw(
            space="work",
            by=w2,
            body=json.dumps({"kind": "result", "task": "job_human", "assignment": d0.assignment_id, "outcome": "ok"}),
        )
        d_done = sched.reconcile_task("job_human")
        self.assertEqual(d_done.decision, "completed")

        # 5. Undo on `h_pause` reveals preceding human override `h1` (no longer paused!).
        k.mark_undone(h_pause)
        sv3, _ = sched.read_strategy()
        assert sv3 is not None
        self.assertIsNone(sv3.effective.paused)
        self.assertTrue(sv3.revision.endswith(f":{h1}"))

        # 6. Intervening strategy_revision change between query and emit -> scheduler re-reads & obeys!
        k.set_agent(w2, "claude-fable")  # ready again
        orig_call = k.call
        intervened = {"done": False}

        def race_human_pause(tool: str, args: dict[str, Any]) -> Any:
            if tool == "emit" and "assignment" in args and not intervened["done"]:
                intervened["done"] = True
                # Human pauses right before commit!
                k.edit_human_recovery("work", paused=True)
            return orig_call(tool, args)

        sched.call = race_human_pause
        d_race = sched.dispatch_initial("job_race", _make_body())
        self.assertEqual((d_race.decision, d_race.reason), ("blocked", "recovery_paused"))
        self.assertEqual(len(k._current_task_chain("work", "job_race")), 0)

        # Clear human overrides -> swarm defaults (`prefer: ["codex-astra"]`) take effect cleanly.
        sched.call = orig_call
        k.set_human_recovery("work", {})
        d_after_clear = sched.dispatch_initial("job_race", _make_body())
        self.assertEqual((d_after_clear.decision, d_after_clear.worker), ("dispatched", w1))

    def test_preferences_and_human_overrides_persist_across_restart_with_auto_outage_recovery(self):
        k, sched1 = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]

        # Swarm sets defaults and human overrides worker priority + cooldown.
        sched1.set_swarm_preferences({"prefer": ["codex-astra", "claude-fable"], "max_attempts": 3, "cooldown_ms": 5_000})
        k.set_human_recovery("work", {"prefer": ["claude-fable", "codex-astra"], "cooldown_ms": 20_000})
        rev_before = k.recovery_strategy_view("work")["revision"]

        # Simulate full scheduler restart (brand-new instance, zero in-memory state).
        sched2 = recovery.RecoveryScheduler(
            call=k.call,
            clock=k.clock,
            space="work",
            scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL,
            budget={"remaining": 200_000, "min_required": 50_000},
            verifier_keys=["verifier_pub"],
            owner_keys=["owner_pub"],
        )
        sv, err = sched2.read_strategy()
        self.assertIsNone(err)
        assert sv is not None
        self.assertEqual(sv.revision, rev_before)
        self.assertEqual(sv.effective.prefer, ("claude-fable", "codex-astra"))
        self.assertEqual(sv.effective.cooldown_ms, 20_000)
        self.assertEqual(sv.effective.max_attempts, 3)

        # Dispatch after restart uses persisted human override (`claude-fable` = w2).
        d0 = sched2.dispatch_initial("job_persist", _make_body())
        self.assertEqual((d0.decision, d0.worker, d0.attempt), ("dispatched", w2, 1))

        # Operational outage on w2 at +1s -> waits for 20s cooldown, then restarts AGAIN and auto-recovers!
        k.advance(1_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_outage", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_wait = sched2.reconcile_task("job_persist")
        self.assertEqual((d_wait.decision, d_wait.reason), ("waiting_cooldown", "recovery_cooldown_pending"))

        # Advance 21s + fresh third scheduler instance -> automatic cross-provider handoff to w1!
        k.advance(21_000)
        sched3 = recovery.RecoveryScheduler(
            call=k.call,
            clock=k.clock,
            space="work",
            scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL,
            budget={"remaining": 200_000, "min_required": 50_000},
            verifier_keys=["verifier_pub"],
            owner_keys=["owner_pub"],
        )
        d_ho = sched3.reconcile_task("job_persist")
        self.assertEqual((d_ho.decision, d_ho.worker, d_ho.attempt), ("handed_off", w1, 2))
        self.assertEqual(d_ho.failed_wake, "wk_outage")
        self.assertEqual(d_ho.strategy_revision, rev_before)

        # Backup completes with fenced result -> completed!
        k.append_raw(
            space="work",
            by=w1,
            body=json.dumps({"kind": "result", "task": "job_persist", "assignment": d_ho.assignment_id, "outcome": "recovered"}),
        )
        d_done = sched3.reconcile_task("job_persist")
        self.assertEqual(d_done.decision, "completed")

    def test_non_overridable_kernel_and_scheduler_invariants_under_recovery_preferences(self):
        # 1. Coordinator subscription helper matches exact person-origin repeating filter.
        csub = recovery.coordinator_recovery_subscription("work")
        self.assertEqual(
            csub,
            {"repeat": True, "filter": {"in": ["work"], "tags": ["ekip-recovery-v1"], "origin": "person"}},
        )

        # 2. Unknown fields / invalid values in recovery strategy are strictly rejected.
        for bad in (
            {"bypass_permissions": True},
            {"skip_verification": True},
            {"max_attempts": 0},
            {"target_parallelism": 0},
            {"prefer": ["dup", "dup"]},
            {"prefer": ["bad body!"]},
            {"prefer": [f"body_{i:02d}" for i in range(25)]},  # exceeds 128-byte tag limit
        ):
            with self.assertRaises(ValueError):
                recovery.validate_recovery_strategy(bad)

        # 3. Unrelated writer / outside-origin ekip-recovery-v1 events are ignored by kernel strategy query.
        k, _ = self._build(FIXTURE_A_POOL)
        sched = recovery.RecoveryScheduler(
            call=k.call,
            clock=k.clock,
            space="work",
            scheduler_key=k.scheduler_key,
            pool=FIXTURE_A_POOL,
            budget={"remaining": 200_000, "min_required": 50_000},
            verifier_keys=["verifier_pub"],
            owner_keys=["owner_pub"],
            max_parallelism=1,
            max_attempts_ceiling=2,
            task_limits={"job_strict": {"max_attempts": 1}},
        )
        k.append_raw(
            space="work",
            by="rogue_worker",
            body='{"paused":true}',
            tags=[recovery.RECOVERY_TAG, "recovery:paused=true"],
            origin="internal",
        )
        k.append_raw(
            space="work",
            by="outside_adapter",
            body='{"paused":true}',
            tags=[recovery.RECOVERY_TAG, "recovery:paused=true"],
            origin="outside",
        )
        sv, _ = sched.read_strategy()
        assert sv is not None
        self.assertEqual(sv.effective.to_emit_dict(), {})

        # 4. Aggressive human/swarm settings NEVER expand pool, max_parallelism, max_attempts_ceiling,
        #    per-task stricter limits, budget, permissions, verification, or review stops!
        k.set_human_recovery(
            "work",
            {
                "paused": False,
                "prefer": ["unapproved-body", "claude-fable", "codex-astra"],
                "max_attempts": 10,
                "target_parallelism": 10,
            },
        )
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]

        # Unapproved body ignored -> picks approved claude-fable (w2).
        d0 = sched.dispatch_initial("job_strict", _make_body())
        self.assertEqual((d0.decision, d0.worker), ("dispatched", w2))

        # target_parallelism=10 NEVER expands stricter max_parallelism=1!
        d_par = sched.dispatch_initial("job_second", _make_body())
        self.assertEqual((d_par.decision, d_par.reason), ("blocked", "target_parallelism_reached"))

        # Explicit policy_refusal stays non-overridable even with human paused=False & max_attempts=10!
        k.advance(1_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="ended",
            last_signal={"wake": "wk_ref", "reason": "policy_refusal", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_ref = sched.reconcile_task("job_strict")
        self.assertEqual((d_ref.decision, d_ref.reason), ("blocked", "policy_refusal"))

        # Even on confirmed provider_unavailable, per-task stricter max_attempts=1 stays non-overridable!
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_strict", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_lim = sched.reconcile_task("job_strict")
        self.assertEqual((d_lim.decision, d_lim.reason), ("blocked", "handoff_budget_exhausted"))

        # Verification / partial-claim protection stays non-overridable under active human preferences!
        k2, sched2 = self._build(FIXTURE_A_POOL, verifier_keys=["verifier_pub"])
        k2.set_human_recovery("work", {"paused": False, "max_attempts": 5, "prefer": ["codex-astra", "claude-fable"]})
        d_pc0 = sched2.dispatch_initial("job_pc", _make_body())
        k2.append_raw(
            space="work",
            by=w1,
            body=json.dumps({"kind": "claim", "task": "job_pc", "assignment": d_pc0.assignment_id, "claim": "c_open"}),
        )
        k2.advance(1_000)
        k2.set_agent(
            w1,
            "codex-astra",
            last_how="failed",
            last_signal={"wake": "wk_pc_fail", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_pc1 = sched2.reconcile_task("job_pc")
        self.assertEqual((d_pc1.decision, d_pc1.reason), ("draining_partial_claims", "partial_claims_in_flight"))

        # Budget floor stays non-overridable even with human max_attempts=5!
        k3, sched3 = self._build(FIXTURE_A_POOL, budget_remaining=10_000, min_required=50_000)
        k3.set_human_recovery("work", {"paused": False, "max_attempts": 5})
        d_bud = sched3.dispatch_initial("job_low_bud", _make_body())
        self.assertEqual((d_bud.decision, d_bud.reason), ("blocked", "insufficient_budget"))

    # =========================================================================
    # 10. Playbook wake-path (`grid.wake`) & `pulse.signal` integration tests
    # =========================================================================

    def test_grid_wake_unchanged_without_approved_pool(self):
        k = MockEkip022Kernel()
        k.append_raw(
            space="grid",
            by="surveyor",
            body=json.dumps({"grid": 1, "kind": "area", "area": "billing", "signals": [], "files": ["src/**"], "risk": 2}),
        )
        opening = {
            "agent": k.scheduler_key,
            "mcp": {"url": "http://127.0.0.1:1/mcp", "token": "unused"},
            "digest": {"seed": {"body": json.dumps({"grid": "grid"})}},
        }
        decisions = grid.wake(opening, call=k.call, clock=k.clock)
        self.assertEqual(decisions, [])
        # Only the grid subscription was armed — NO ekip-recovery-v1 sub and NO query({"recovery": ...}).
        self.assertEqual(k.subscribes, [{"filter": {"in": ["grid"]}, "repeat": True}])
        self.assertFalse(any("recovery" in q for q in k.queries))
        self.assertTrue(any("next" in (e.get("tags") or []) for e in k.emits))

        # Second wake does not re-subscribe or emit duplicate next.
        k.subscribes.clear()
        k.emits.clear()
        grid.wake(opening, call=k.call, clock=k.clock)
        self.assertEqual(k.subscribes, [])
        self.assertEqual(k.emits, [])

    def test_grid_wake_opted_in_subscribes_once_coalesces_timers_and_honors_pulse_suppression(self):
        k, _ = self._build(FIXTURE_A_POOL)
        w1, w2 = FIXTURE_A_POOL[0]["key"], FIXTURE_A_POOL[1]["key"]
        k.append_raw(
            space="grid",
            by="surveyor",
            body=json.dumps({"grid": 1, "kind": "area", "area": "billing", "signals": [], "files": ["src/**"], "risk": 3}),
        )
        # Human sets preference for claude-fable (w2) first.
        k.set_human_recovery("work", {"prefer": ["claude-fable", "codex-astra"], "max_attempts": 2, "cooldown_ms": 5_000})

        opening = {
            "agent": k.scheduler_key,
            "mcp": {"url": "http://127.0.0.1:1/mcp", "token": "unused"},
            "digest": {
                "seed": {
                    "body": json.dumps(
                        {
                            "grid": "grid",
                            "recovery": {
                                "space": "work",
                                "pool": FIXTURE_A_POOL,
                                "search_timeout_ms": 10_000,
                            },
                        }
                    )
                }
            },
        }

        # Wake 1: arms grid sub + ONE person-authored ekip-recovery-v1 sub + ONE coalesced timer,
        # and dispatches dealt grid cell to preferred claude-fable (w2)!
        d_wake1 = grid.wake(opening, call=k.call, clock=k.clock)
        self.assertEqual(len(d_wake1), 1)
        self.assertEqual((d_wake1[0].decision, d_wake1[0].worker), ("dispatched", w2))
        filter_subs = [s for s in k.subscribes if "filter" in s]
        timer_subs = [s for s in k.subscribes if "timer" in s]
        self.assertEqual(len(filter_subs), 2)
        self.assertIn(recovery.coordinator_recovery_subscription("work"), filter_subs)
        self.assertEqual(len(timer_subs), 1)

        # Wake 2 (after pause): ZERO new repeating subscriptions; pauses cleanly!
        k.subscribes.clear()
        k.set_human_recovery("work", {"paused": True, "prefer": ["claude-fable", "codex-astra"]})
        k.advance(1_000)
        k.set_agent(
            w2,
            "claude-fable",
            last_how="failed",
            last_signal={"wake": "wk_gw1", "reason": "provider_unavailable", "source": "provider", "no_work": True, "retry_at_ms": None},
        )
        d_wake2 = grid.wake(opening, call=k.call, clock=k.clock)
        self.assertEqual([s for s in k.subscribes if "filter" in s], [])
        self.assertEqual((d_wake2[0].decision, d_wake2[0].reason), ("blocked", "recovery_paused"))

        # Verify `pulse.signal()` suppresses `reason="recover"` when an opted-in recovery task is paused/blocked,
        # while remaining unchanged when `ctx["recovery"]` is empty!
        board = {"head": "a" * 40, "areas": [{"area": "billing"}], "options": [{"area": "billing", "path": "history", "why": "empty", "risk": 3}]}
        prev_msg = pulse.signal(board, {"lead": "lead", "active": set(), "previous": None, "checkpoint": {}, "progress": 0, "survey": 0, "last": 0}, 5_000)
        ctx_plain = {"lead": "lead", "active": set(), "previous": prev_msg, "checkpoint": {}, "progress": 0, "survey": 0, "last": 5_000, "recovery": {}}
        self.assertEqual(pulse.signal(board, ctx_plain, 200_000)["reason"], "recover")
        ctx_paused = dict(ctx_plain, recovery={"grid-billing-history": {"decision": "blocked", "reason": "recovery_paused"}})
        self.assertEqual(pulse.signal(board, ctx_paused, 200_000), prev_msg)

        # Verify `read_live_budget` enforces token & USD ceilings and fails closed on errors.
        self.assertEqual(recovery.read_live_budget(k.call, min_required=50)["remaining"], 40_000_000)
        k.budget_state["used_tokens_today"] = 39_999_990
        self.assertEqual(recovery.read_live_budget(k.call, min_required=50)["remaining"], 10)
        k.budget_state["ceiling_usd"] = 1.0
        k.budget_state["spent_usd"] = 1.0
        self.assertEqual(recovery.read_live_budget(k.call, min_required=50)["remaining"], 0)


if __name__ == "__main__":
    unittest.main()
