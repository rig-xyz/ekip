# Ekip 0.2.2 Playbook Recovery Scheduler (`recovery.py`)

`examples/playbook/recovery.py` is an optional reference implementation and deterministic executor for **Contract v1** cross-provider recovery on opted-in playbook work. It is standard-library-only Python, performs zero free-text parsing, and takes injected `call(tool, args)`, `clock()`, `budget`, and approved `pool` dependencies so it runs deterministically offline in a clean `v0.2.1` checkout before the Rust 0.2.2 kernel branch (`astra/ekip-022-recovery`) or the live playbook checkout merges.

## Shared Recovery Preferences (Kernel `ekip-recovery-v1`, No Second Policy Store)

Live recovery preferences live in the Ekip 0.2.2 kernel's space-scoped strategy — **no second mandatory policy store, no Python edits, and no node restart required**:

- **Read live preferences before selecting a worker:** `RecoveryScheduler.read_strategy()` calls `query({"recovery": space})` and receives `{revision, swarm, human, effective}` (each a sparse object with optional `paused`, `prefer`, `max_attempts`, `cooldown_ms`, `target_parallelism`). Decisions always use `effective`, where human overrides win by field.
- **Coordinator (orchestrator) self-steering:** `set_swarm_preferences({...})` calls `emit({"space": space, "recovery": {...}})` to replace the coordinator's own `swarm` defaults; `clear_swarm_preferences()` emits `{}` to clear that layer. Unrelated writers and outside imports are ignored by the kernel.
- **Human steering at runtime:** A person edits overrides via `/recovery <space> ...` or `ekip recovery --in <space> ...` (`origin: "person"`, tagged `ekip-recovery-v1`). Coordinators subscribe via `coordinator_recovery_subscription(space)` (`{"repeat": True, "filter": {"in": [space], "tags": ["ekip-recovery-v1"], "origin": "person"}}`) to wake on human edits without looping on their own writes.
- **Optimistic revision fencing:** Both initial dispatch and handoff pass the opaque `revision` in `assignment.strategy_revision` without changing the immutable assignment body. If a person or coordinator changed preferences mid-flight (`"recovery strategy changed; query again"`), the scheduler re-reads `query({"recovery": space})` and the space log and reconsiders cleanly.
- **Playbook-specific narrowing choices only:** The scheduler may hold stricter local caps (`max_parallelism`, `max_attempts_ceiling`, `min_cooldown_ms`, per-task `task_limits`) and per-task verification/drain logic. `prefer` ranks only approved `pool` bodies (unapproved body names are ignored), `target_parallelism` is a target that never expands limits, `paused` blocks new assignments and handoffs while allowing already-assigned work to finish, `max_attempts` counts the initial dispatch, and `cooldown_ms` enforces a minimum wait after the failed wake closes before handoff.

## Non-Overridable Invariants

Neither swarm preferences nor human recovery overrides can weaken:
1. **Kernel-enforced ownership:** Single trusted `scheduler_key` chain (`ekip-assignment-v1`), `query(..., undone=True)` fail-closed pagination, withdrawn (`undone`) head refusal with zero side effects, and fenced worker output checks (`check_worker_ownership`, `accept_fenced_result`).
2. **Permissions & data policy:** Approved worker `pool` allowlist, distinct body/provider requirement, identical `permissions`, `data_policy`, `sealed`/`writes`/`habitat`, and journal-normalized `spaces` grants.
3. **Budgets:** Remaining budget and immutable `budget_ceiling` floor (`insufficient_budget`).
4. **Verification requirements:** Preserved verifier receipts across handoffs/restarts, partial-claims draining (`draining_partial_claims`), and `ended` never certifying completion without a fenced `result`.
5. **Explicit review stops & controls:** `explicit_stop`, `stuck_gates`, `held` (+ `held.retry_at`), `needs_review`, `capped`, `policy_refusal`, `authentication_required`, `rate_limited` (+ `retry_at_ms`), ambiguous silence/timeout, `source != "provider"`, `last_how != "failed"`, and `no_work != True`.

## Reconciliation Precedence (`reconcile_task`)

Hold, stop, and review controls strictly precede every retry, timeout, degradation, and preference path — at `1s`, `61s`, `121s`, and after restart:

| Priority | Condition | Decision / Reason | Side effects |
| --- | --- | --- | --- |
| 0 | Incomplete pagination / unreadable row / unreadable strategy / ambiguous or withdrawn (`undone`) chain | `blocked` / `incomplete_or_unreadable_history`, `recovery_strategy_unavailable`, or `ambiguous_ownership` | **None** (0 emits, 0 timers) |
| 1 | Explicit `stop`/`hold`/`pause`/`review_required` from owner or scheduler | `blocked` / `explicit_stop_or_hold` | Deduplicated HQ emit only |
| 2 | Fenced `result` from current owner & 0 open partial claims (even while `paused: true`) | `completed` / `fenced_result_accepted` | Deduplicated HQ emit only |
| 3 | `stuck_gates`, `held`, `needs_review`, `capped`, `policy_refusal`, `authentication_required`, `rate_limited` | `blocked` or `waiting_hold` / `waiting_rate_limit` (honoring `held.retry_at` / `retry_at_ms`) | At most 1 timer when future retry timestamp exists; never hands off |
| 4 | Partial work or open partial claims on current assignment | `draining_partial_claims` or `blocked` (`partial_work_present`) | Never hands off |
| 5 | Missing/malformed `inspect`, unchanged `pre_dispatch_wake`, or `open` session | `running` (until `search_timeout_ms`), then `blocked` (`ambiguous_silence_or_timeout`) | At most 1 timer while `< deadline`; silence/timeout never hands off |
| 6 | Non-`provider_unavailable` close (`ended`, `failed`, `lost`, `unknown`) | `blocked` (`ended_without_result` or signal reason) | Never hands off |
| 7 | Confirmed `provider_unavailable` (`source == "provider"`, `last_how == "failed"`, `no_work is True`, unused `wake`, elapsed `retry_at_ms`) → check `effective.paused`, effective `max_attempts` (counting initial dispatch), remaining budget, `effective.cooldown_ms` wait after close, then select highest-ranked ready (`ended`/`ended`) approved distinct body by `effective.prefer` with equal permissions/grants | `handed_off` / `provider_unavailable_handoff` (or `waiting_retry_window` / `waiting_cooldown` / `blocked`) | Exact Contract v1 `emit` with `strategy_revision` + 1 timer + deduplicated HQ emit |

## Exact Integration Hooks for `grid.py` and `pulse.py`

In the live `examples/playbook` checkout (`~/code/personal/ekip-rel/examples/playbook/`):

### 1. `grid.py` (`wake()` at lines 365–400, reusing `_mcp_caller()` at line 328)

`grid.py::wake(opening)` already receives the script-agent opening payload (`opening["mcp"]`, `opening["agent"]["key"]`, and space bindings) and constructs `call = _mcp_caller(opening["mcp"])`.

1. Register `recovery.coordinator_recovery_subscription("work")` on the coordinator so human `/recovery` edits wake it immediately.
2. Reconcile opted-in tasks right after `reduce_grid` / `deal` (or in a dedicated script coordinator holding the trusted `scheduler_key` on `work`):

```python
import time
import recovery

def _reconcile_opted_in_tasks(opening: dict, call) -> list[recovery.RecoveryDecision]:
    cfg = opening.get("recovery") or {}
    if not cfg.get("enabled"):
        return []
    sched = recovery.RecoveryScheduler(
        call=call,
        clock=lambda: int(time.time() * 1000),
        space=cfg.get("space", "work"),
        scheduler_key=opening["agent"]["key"],
        pool=cfg["pool"],  # ordered approved WorkerSpec dicts
        budget=lambda: _read_remaining_budget(call, cfg),  # {"remaining": int, "min_required": int}
        verifier_keys=cfg.get("verifier_keys", ()),
        owner_keys=cfg.get("owner_keys", ()),
        hq_space=cfg.get("hq_space", "work"),
        max_attempts=cfg.get("max_attempts"),
        max_attempts_ceiling=cfg.get("max_attempts_ceiling"),
        max_parallelism=cfg.get("max_parallelism"),
        task_limits=cfg.get("task_limits"),
    )
    decisions = []
    for item in cfg.get("tasks", ()):
        task_name = item["task"]
        if item.get("body"):
            dec = sched.dispatch_initial(task_name, item["body"])
        else:
            dec = sched.reconcile_task(task_name)
        decisions.append(dec)
    return decisions
```

**Worker bootstrap wiring:** Each dedicated pool worker registers `recovery.worker_subscription("work", scheduler_key, my_key)` during bootstrap and exits cleanly (`last_how == "ended"`, `last_signal.reason == "ended"`). Before acting on a wake, a worker calls `recovery.check_worker_ownership(...)`; before accepting a result, the lead/verifier calls `recovery.accept_fenced_result(...)`. If a separate model proposes new defaults to a script coordinator, the script verifies the author and writes accepted defaults under its own signing key via `sched.set_swarm_preferences(...)`.

### 2. `pulse.py` (`collect()` line 102, `project()` line 360, `signal()` lines 473–505)

1. **`collect(events, repo)` / `project(repo, events, now)`:** Project latest scheduler-authored `ekip-recovery-decision-v1` events (including `strategy_revision`, `preserved_verifications`, `open_partial_claims`) into `board["recovery"]` for HQ.
2. **`signal(board, ctx, now)` (around lines 495–505):** Suppress `reason="recover"` whenever any opted-in task in `board["recovery"]` is in `{"blocked", "waiting_hold", "waiting_rate_limit", "waiting_retry_window", "waiting_cooldown", "draining_partial_claims"}` so Pulse never nudges the lead around a pause, hold, gate, refusal, cap, cooldown, or partial-claim drain.

## Offline Tests & What Is Mocked

Run offline in any clean checkout (stdlib only, no live node or model calls):

```bash
python3 -IB -m unittest discover -s examples/playbook -p 'test_recovery.py' -v
```

`MockEkip022Kernel` in `examples/playbook/test_recovery.py` mocks Astra's 0.2.2 MCP surface (`inspect`, `query`, `emit`, `subscribe`) against `assignment.rs`, `strategy.rs`, `recovery.rs`, `node.rs`, and `tools.rs`:
- Kernel `query({"recovery": space})` and `emit({"space", "recovery"})` (`ekip-recovery-v1` signed tag layers, `origin: "person"` vs coordinator `internal` separation, field-level human override precedence, undo revealing prior settings, idempotent writes, 128-byte tag bound, and ignoring unrelated/outside writers).
- Kernel `emit({"space", "body", "assignment"})` with `strategy_revision` conflict enforcement (`"recovery strategy changed; query again"`), `paused`, `max_attempts`, `cooldown_ms` after `closed_at`, target readiness, causal/grants/execution-permission transfer checks, withdrawn-head rejection, and idempotent lost-ack retry.
- Paginated `query(..., undone=True)` with fault injection for stalled cursors, page-limit truncation, and corrupted rows across two distinct adapter fixtures (`FIXTURE_A_POOL` and `FIXTURE_B_POOL`).

## Remaining Integration Work (Post-Merge)

1. **Wire into live `examples/playbook` (`grid.py`, `pulse.py`, starter manifest):** Hook `_reconcile_opted_in_tasks` and `coordinator_recovery_subscription` into `grid.py::wake`, surface `ekip-recovery-decision-v1` and suppress `reason="recover"` in `pulse.py`, and declare dedicated pool workers + `worker_subscription(...)` bootstrap in the starter.
2. **Live budget provider:** Connect the injected `budget` callback to the 0.2.2 kernel's live metered remaining budget / run ceiling.
3. **End-to-end live-node rehearsal (no paid models):** Run `RecoveryScheduler` as the real script coordinator inside an offline Ekip 0.2.2 node test (alongside `ekip/tests/step4_node.rs` with stand-in providers and fake ACP) to verify live `query({"recovery": ...})`, `emit({"space", "recovery"})`, `strategy_revision` conflicts, and timer wakes end-to-end.
4. **Optional kernel polish (`closed_at_ms` on `inspect`):** `node.rs` does not currently include `closed_at_ms` in `inspect(scope="agents")`. `recovery.py` handles this cleanly via `cur.at_ms + cooldown_ms` pre-check plus catching `"recovery cooldown has not elapsed"` into `waiting_cooldown`, and will use exact `closed_at_ms` automatically if the kernel exposes it later.
5. **Post-cooldown fresh-wake & multi-task timer coalescing:** Decide how cooled-down failed workers get their fresh successful wake before re-entering the ready pool, and coalesce `timer_ms` across multiple opted-in tasks into one `subscribe({"timer": min(...)})` call in `grid.py`.
