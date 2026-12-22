# Ekip 0.2.2 Playbook Recovery Scheduler (`recovery.py`)

`examples/playbook/recovery.py` implements the **Contract v1** cross-provider recovery scheduler for opted-in playbook work. It is standard-library-only Python, performs zero free-text parsing, and takes injected `call(tool, args)`, `clock()`, `budget`, and approved `pool` dependencies so it runs deterministically offline in a clean `v0.2.1` checkout before the Rust 0.2.2 kernel branch or the live playbook checkout merges.

## Contract v1 Guarantees

- **Typed kernel evidence only:** Calls `inspect({"scope": "agents"})` and validates `last_signal` (`{wake, reason, source, no_work, retry_at_ms}`), `last_how`, `held`, `stuck_gates`, `needs_review`, `pending_wake`, execution permissions (`sealed`, `writes`, `habitat`), and journal-normalized `spaces` grants conservatively. Unknown or malformed fields fail closed.
- **Single-writer signed assignment chain:** One trusted `scheduler_key` per plain coordination space (`work`). Queries with `undone: true` and full pagination (500/page) and fails closed on incomplete pagination, stalled cursors, unreadable rows, forks, gaps, mutated bodies, or withdrawn (`undone`) assignment heads with **zero side effects**.
- **Strict assignment emits:** Initial dispatch and handoff pass **only** `{"space", "body", "assignment"}` to `emit` — no extra options. Immutable JSON body `<= 4096` UTF-8 bytes carrying `revision`, `budget_ceiling`, and `inputs`/`checkpoints` (rejecting secrets/transcript keys). Retries the identical request once on `LostAckError`, re-reads once on `ConflictError`, and **never** falls back to legacy `emit` on `RejectedError`/unsupported.
- **Dedicated bootstrapped worker pool:** `worker_subscription(space, scheduler_key, worker_key)` produces the exact repeating, cursorless, timerless, countless filter pinned to `["worker-<key>", "ekip-assignment-v1"]`. Target workers must have completed bootstrap (`last_how == "ended"`, `last_signal.reason == "ended"`), have no pending wake, no `needs_review`, no hold/stuck gate, and no concurrent unfinished task in the space.
- **Pre-dispatch wake comparison:** Records `pre_dispatch_wake` in the HQ decision event when dispatching/handing off. Between dispatch and worker startup, an unchanged wake id waits for evidence (`running`/`waiting_worker_startup`) instead of misclassifying the prior bootstrap wake as `ended_without_result`.
- **Fresh wake required after cooldown:** A previously failed worker is never targeted again while its `last_signal.reason` is still `provider_unavailable` even after cooldown expires; it requires a fresh successful wake (`ended`/`ended`), or the scheduler selects another freshly bootstrapped approved worker from `pool`, or stops with `no_ready_worker_needs_fresh_wake`.
- **Fencing & prior verification preservation:** `check_worker_ownership` and `accept_fenced_result` enforce the active assignment id and owner key (and reject earlier results if the latest head was withdrawn). Prior verified claims are preserved across handoffs/restarts; open partial claims drain (`draining_partial_claims`) and forbid handoff.

## Reconciliation Precedence (`reconcile_task`)

Hold, stop, and review controls strictly precede every retry, timeout, and degradation path — at `1s`, `61s`, `121s`, and after scheduler restart:

| Priority | Condition | Decision / Reason | Side effects |
| --- | --- | --- | --- |
| 0 | Incomplete pagination / unreadable row / ambiguous or withdrawn (`undone`) chain | `blocked` / `incomplete_or_unreadable_history` or `ambiguous_ownership` | **None** (0 emits, 0 timers) |
| 1 | Explicit `stop`/`hold`/`pause`/`review_required` from owner or scheduler | `blocked` / `explicit_stop_or_hold` | Deduplicated HQ emit only |
| 2 | Fenced `result` from current owner & 0 open partial claims | `completed` / `fenced_result_accepted` | Deduplicated HQ emit only |
| 3 | `stuck_gates`, `held`, `needs_review`, `capped`, `policy_refusal`, `authentication_required`, `rate_limited` | `blocked` or `waiting_hold` / `waiting_rate_limit` (honoring `held.retry_at` / `retry_at_ms`) | At most 1 timer when future retry timestamp exists; never hands off |
| 4 | Partial work or open partial claims on current assignment | `draining_partial_claims` or `blocked` (`partial_work_present`) | Never hands off |
| 5 | Missing/malformed `inspect`, unchanged `pre_dispatch_wake`, or `open` session | `running` (until `search_timeout_ms`), then `blocked` (`ambiguous_silence_or_timeout`) | At most 1 timer while `< deadline`; silence/timeout never hands off |
| 6 | Non-`provider_unavailable` close (`ended`, `failed`, `lost`, `unknown`) | `blocked` (`ended_without_result` or signal reason) | Never hands off |
| 7 | Confirmed `provider_unavailable` **and** `source == "provider"` **and** `last_how == "failed"` **and** `no_work is True` **and** unused `wake` **and** `retry_at_ms` elapsed **and** within `max_attempts` & remaining budget **and** ready approved distinct body/provider with identical `permissions`, `data_policy`, `sealed`/`writes`/`habitat`, and journal-normalized grants | `handed_off` / `provider_unavailable_handoff` (or `waiting_retry_window` / `waiting_cooldown` / `blocked`) | Exact Contract v1 `emit` + 1 timer + deduplicated HQ emit |

## Exact Integration Hooks for `grid.py` and `pulse.py`

In the live `examples/playbook` checkout (`~/code/personal/ekip-rel/examples/playbook/`):

### 1. `grid.py` (`wake()` at lines 365–400, reusing `_mcp_caller()` at line 328)

`grid.py::wake(opening)` already receives the script-agent opening payload (`opening["mcp"]`, `opening["agent"]["key"]`, and space bindings) and constructs `call = _mcp_caller(opening["mcp"])`.

Add an opt-in recovery pass right after `reduce_grid` / `deal` (or in a dedicated script agent sharing the trusted `scheduler_key` on `work`):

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

**Worker bootstrap wiring:** Each dedicated pool worker in the starter registers `recovery.worker_subscription("work", scheduler_key, my_key)` during bootstrap and exits cleanly (`last_how == "ended"`, `last_signal.reason == "ended"`). Before acting on a wake, a worker calls `recovery.check_worker_ownership(...)`; before accepting a result, the lead/verifier calls `recovery.accept_fenced_result(...)`.

### 2. `pulse.py` (`collect()` line 102, `project()` line 360, `signal()` lines 473–505)

1. **`collect(events, repo)` / `project(repo, events, now)`:** Capture latest scheduler-authored events tagged `ekip-recovery-decision-v1` (filtered to `ev["by"] == scheduler_key`) into a `recovery` map keyed by `task`, and expose `board["recovery"]` in `quality.json` / `grid.json` so HQ renders readable decisions (`dispatched`, `handed_off`, `waiting_hold`, `waiting_rate_limit`, `waiting_retry_window`, `waiting_cooldown`, `draining_partial_claims`, `blocked`, `completed`) alongside `preserved_verifications` and `open_partial_claims`.
2. **`signal(board, ctx, now)` (around lines 495–505):** Before emitting `reason="recover"` after 180 s of inactivity, check whether any opted-in task in `board["recovery"]` is in a hold/stop/review state (`decision in {"blocked", "waiting_hold", "waiting_rate_limit", "waiting_retry_window", "waiting_cooldown", "draining_partial_claims"}`). When true, suppress `reason="recover"` so Pulse does not nudge the lead to route around a kernel hold, gate, refusal, cap, or partial-claim drain.

## Offline Tests & What Is Mocked

Run offline in any clean checkout (stdlib only, no live node or model calls):

```bash
python3 -IB -m unittest discover -s examples/playbook -p 'test_recovery.py' -v
```

`MockEkip022Kernel` in `examples/playbook/test_recovery.py` mocks the Ekip 0.2.2 MCP surface (`inspect`, `query`, `emit`, `subscribe`) against Astra's kernel rules (`assignment.rs`, `recovery.rs`, `node.rs`, `tools.rs`):
- Strict `emit` key enforcement (`{"space", "body", "assignment"}` only), kernel tag generation (`ekip-assignment-v1`, `task-*`, `worker-*`, `attempt-*`, `after-*`, `failure-*`), idempotent retry on lost acknowledgement, and conflict/rejection error injection.
- Target worker readiness (`last_how == "ended"`, `last_signal.reason == "ended"`, no hold/gate/`needs_review`/`pending_wake`), transfer causal check (`last_how == "failed"`, `source == "provider"`, `no_work is True`, elapsed `retry_at_ms`, distinct body, matching `sealed`/`writes`/`habitat`, and journal-normalized `spaces` grants).
- Paginated `query` with `undone: true` (marking withdrawn heads with `{"by", "id"}`), plus fault injection for stalled cursors, page-limit truncation, and corrupted rows.
- Two distinct adapter fixtures (`FIXTURE_A_POOL`: OpenAI/Anthropic `rw-worktree`; `FIXTURE_B_POOL`: Google/Local `ro-verify`).

## Remaining Integration Work (Post-Merge)

1. **Wire into live `examples/playbook` (`grid.py`, `pulse.py`, starter manifest):** Hook `_reconcile_opted_in_tasks` into `grid.py::wake`, surface `ekip-recovery-decision-v1` and suppress `reason="recover"` in `pulse.py`, and declare dedicated pool workers + `worker_subscription(...)` bootstrap in the playbook starter.
2. **Live budget provider:** Implement `_read_remaining_budget(call, cfg)` against the 0.2.2 kernel's `inspect(scope="budget")` / run-ceiling state so `remaining` reflects real metered token headroom rather than an injected dict.
3. **End-to-end live-node rehearsal (no paid models):** Run `RecoveryScheduler` as the real script scheduler inside an offline Ekip 0.2.2 node test (similar to `ekip/tests/step4_node.rs::two_provider_handoff_through_real_proxy_and_mcp` with stand-in providers and fake ACP) to verify live MCP error strings, `inspect(scope="agents")` serialization, `query(..., undone=True)` pagination, and timer wakeups end-to-end.
4. **Fresh-wake recovery trigger policy:** Decide at the playbook/operator layer how a cooled-down previously failed worker receives its fresh health/bootstrap wake (person-triggered vs. scheduled health ping) before becoming eligible again.
5. **Single-task vs. multi-task timer coalescing:** When `grid.py` reconciles multiple opted-in tasks in one wake, coalesce their `timer_ms` values into a single `subscribe({"timer": min(...)})` call at the wrapper level (or disable per-task timer arming inside the loop and arm the minimum once).
