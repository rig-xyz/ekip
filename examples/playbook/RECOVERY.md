# Ekip 0.2.2 Playbook Recovery Scheduler (`recovery.py`)

`examples/playbook/recovery.py` is an optional reference implementation and deterministic executor for **Contract v1** cross-provider recovery on opted-in playbook work, wired directly into the actual playbook script-agent wake path (`examples/playbook/grid.py::wake`) and HQ pulse projection (`examples/playbook/pulse.py`).

It is standard-library-only Python, performs zero free-text parsing, uses **no second policy store**, and preserves 100% unchanged behavior when no approved `recovery.pool` is configured.

## Shared Recovery Preferences (Kernel `ekip-recovery-v1`)

Live recovery preferences live in the Ekip 0.2.2 kernel's space-scoped strategy (`astra/ekip-022-recovery`):

- **Read before each decision:** `RecoveryScheduler` calls `query({"recovery": space})` before every dispatch and handoff decision, receiving `{revision, swarm, human, effective}` (sparse objects with optional `paused`, `prefer`, `max_attempts`, `cooldown_ms`, `target_parallelism`), and always executes against `effective` (human overrides win by field).
- **Coordinator self-steering:** `set_swarm_preferences({...})` emits `{"space": space, "recovery": {...}}`; `clear_swarm_preferences()` emits `{}`.
- **One-time person-steering subscription:** Before reading outside grid events (taint-safe), `grid.py::_ensure_subscriptions` arms `recovery.coordinator_recovery_subscription(coord_space)` (`{"repeat": True, "filter": {"in": [coord_space], "tags": ["ekip-recovery-v1"], "origin": "person"}}`) **once** when an approved pool is configured.
- **Optimistic revision fencing:** Both initial dispatch and handoff pass the opaque `revision` as `assignment.strategy_revision` without altering the immutable assignment payload. On `"recovery strategy changed; query again"`, the scheduler re-reads and reconsiders cleanly.
- **Playbook narrowing only:** Local caps (`max_parallelism`, `max_attempts_ceiling`, `min_cooldown_ms`, per-task `task_limits`) can only narrow. Unapproved body names in `prefer` are ignored, `target_parallelism` never expands limits, `paused` blocks new assignments and handoffs while allowing in-flight work to finish, `max_attempts` counts initial dispatch, and `cooldown_ms` enforces a minimum wait after the failed wake closes.

## Non-Overridable Invariants

Neither swarm preferences nor human overrides can weaken:
1. **Kernel-enforced ownership:** Single trusted coordinator key (`opening["agent"]`), `query(..., undone=True)` fail-closed pagination, withdrawn (`undone`) head refusal with zero side effects, and fenced ownership/result checks (`check_worker_ownership`, `accept_fenced_result`).
2. **Permissions & data policy:** Approved `pool` allowlist, distinct body/provider requirement, identical `permissions`, `data_policy`, `sealed`/`writes`/`habitat`, and journal-normalized `spaces` grants.
3. **Budgets:** Live budget read via `recovery.read_live_budget` (`inspect({"scope": "budget"})`), enforcing both daily token headroom (`budget_tokens_per_day - used_tokens_today - open_estimate`) and USD ceilings (`spent_usd < ceiling_usd`), failing closed on errors.
4. **Verification requirements:** Preserved verifier receipts across handoffs/restarts, partial-claims draining (`draining_partial_claims`), and `ended` never certifying completion without a fenced `result`.
5. **Explicit review stops & controls:** `explicit_stop`, `stuck_gates`, `held` (+ `held.retry_at`), `needs_review`, `capped`, `policy_refusal`, `authentication_required`, `rate_limited` (+ `retry_at_ms`), ambiguous silence/timeout, `source != "provider"`, `last_how != "failed"`, and `no_work != True`.

## Wired Playbook Hooks (`grid.py` and `pulse.py`)

### 1. `examples/playbook/grid.py` (`wake()`, `_ensure_subscriptions()`, `_reconcile_recovery()`)

- **Opt-in trigger:** `_approved_recovery_config(seed)` activates recovery **only** when `seed["recovery"]["pool"]` is a non-empty list. Without an approved pool, `grid.wake()` executes its exact pre-existing path (single `grid` subscription, zero `ekip-recovery-v1` subscription, zero `query({"recovery": ...})` calls).
- **Pre-read subscriptions:** `_ensure_subscriptions()` runs before `_read_space(call, space)` and registers the repeating `grid` filter plus a single repeating person-authored `ekip-recovery-v1` subscription on `coord_space` (default `"work"`).
- **Reconciliation & dispatch:** After `reduce_grid` and `deal`, `_reconcile_recovery()` constructs `RecoveryScheduler` with the real coordinator key (`opening["agent"]`), `coord_space`, live `read_live_budget`, and `arm_timers=False`:
  1. Reconciles all existing coordinator-authored `ekip-assignment-v1` tasks in `coord_space` (`known_tasks_in_space`) — preserving ownership and pending handoffs across restarts.
  2. Dispatches newly opted-in explicit `seed["recovery"]["tasks"]` or dealt grid cells (`grid-<area>-<path>`, when `from_grid` is enabled).
- **Coalesced single timer:** `wake()` combines any grid `in hand` deadline and all recovery `dec.timer_ms` values into at most **one** `subscribe({"timer": min(timers)})` call.

### 2. `examples/playbook/pulse.py` (`collect()`, `project()`, `signal()`)

- **`collect()` / `project()`:** Tracks script coordinator keys alongside agent keys and captures latest `ekip-recovery-decision-v1` events from `work` into `ctx["recovery"]`, exposing `board["recovery"]` only when non-empty (leaving non-opted-in boards unchanged).
- **`signal()`:** Suppresses `reason="recover"` whenever any opted-in task in `ctx["recovery"]` is in `{"blocked", "waiting_hold", "waiting_rate_limit", "waiting_retry_window", "waiting_cooldown", "draining_partial_claims"}` so Pulse never nudges the lead around a pause, hold, gate, refusal, cap, cooldown, or partial-claim drain.

## Offline Tests

Run all unit suites offline (no live node, no models, stdlib only):

```bash
python3 -IB examples/playbook/test_grid.py -v
python3 -IB examples/playbook/test_playbook.py -v
python3 -IB -m unittest discover -s examples/playbook -p 'test_recovery.py' -v
```

Run the real temporary Ekip 0.2.2 node wake-path rehearsal (local loopback HTTP stand-in providers + ACP stand-in workers + actual `grid.py`, zero external network, zero paid models):

```bash
EKIP_BIN=/path/to/ekip-0.2.2 python3 -IB examples/playbook/test_wake_recovery.py -v
```

`test_wake_recovery.py` proves end-to-end on a real temporary Ekip 0.2.2 node:
- Unchanged `grid.py` behavior without `recovery.pool` (1 grid sub, `next` dealt, zero recovery events).
- One-time person-authored `ekip-recovery-v1` subscription (stays at 2 repeating filter subs across restart and all wakes).
- Live preference change via `ekip recovery --set` routing initial dispatch to `codex` with `strategy_revision`.
- Pause (`paused: true`) blocking dispatch, persisting across a real `SIGINT` + `ekip serve` restart, and resuming on `paused: false`.
- One eligible operational outage handoff (real proxy HTTP 503 → kernel `provider_unavailable` / `no_work: true` → kernel `ekip-assignment-v1` `attempt-2` transfer to `codex` → fenced completion).
- Zero transfers on structured provider refusal (real proxy `{"stop_reason":"refusal"}` → kernel `policy_refusal` / `needs_review` → zero handoffs).

## Remaining Integration Gaps

1. **Launcher & starter provisioning (`launch.py`, `starter.json`):** `launch.py` and `starter.json` are copied verbatim to preserve existing 0.2.1 behavior; adding an optional CLI flag / starter template to register dedicated pool workers (each with `worker_subscription`) and spawn `grid.py` with `seed.recovery.pool` belongs to the 0.2.2 starter rollout once `astra/ekip-022-recovery` and the playbook branch merge.
2. **Real-harness model worker bootstrap prompt:** Dedicated model workers (`claude`, `codex`, `agy`) need a brief bootstrap instruction in the 0.2.2 starter to arm `worker_subscription` once on creation, recheck `check_worker_ownership` before acting, and attach `assignment` to checkpoints/results.
3. **Optional kernel polish (`closed_at_ms` on `inspect`):** `inspect({"scope": "agents"})` does not currently include `closed_at_ms`; `recovery.py` safely handles this via `cur.at_ms + cooldown_ms` pre-checking plus catching `"recovery cooldown has not elapsed"` into `waiting_cooldown`.
4. **Post-cooldown fresh-wake policy:** Decide at the operator/playbook layer how a cooled-down failed worker receives a fresh healthy wake before re-entering the ready pool.
5. **`launch.py::fingerprint()`:** When `recovery.py` becomes part of the installed starter, include `recovery.py` in `launch.fingerprint()` if desired (left unchanged for now so existing installations keep identical fingerprints).
