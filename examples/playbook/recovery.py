#!/usr/bin/env python3
"""Ekip 0.2.2 Contract v1 recovery scheduler for opted-in playbook work.

Standard library only. Zero text parsing. Zero live model calls.

Callable with injected `call(tool, args)`, `clock()`, `budget`, and approved
worker `pool`, so it runs offline in a clean v0.2.1 checkout before the Rust
kernel 0.2.2 branch or the live playbook checkout merges.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from typing import Any, Callable

CONTRACT_TAG = "ekip-assignment-v1"
RECOVERY_TAG = "ekip-recovery-v1"
DECISION_TAG = "ekip-recovery-decision-v1"
TASK_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
BODY_NAME_RE = re.compile(r"^[A-Za-z0-9._-]+$")
MAX_BODY_BYTES = 4096
MAX_TAG_BYTES = 128
MAX_SAFE_INT = (1 << 53) - 1
MIN_TIMER_MS = 1000
DEFAULT_SEARCH_TIMEOUT_MS = 60_000
DEFAULT_COOLDOWN_BASE_MS = 300_000
DEFAULT_COOLDOWN_MAX_MS = 3_600_000
DEFAULT_QUERY_LIMIT = 500
DEFAULT_QUERY_PAGES = 200
STRATEGY_FIELDS = frozenset({"paused", "prefer", "max_attempts", "cooldown_ms", "target_parallelism"})

VALID_REASONS = frozenset(
    {
        "open",
        "ended",
        "failed",
        "provider_unavailable",
        "rate_limited",
        "authentication_required",
        "policy_refusal",
        "capped",
        "lost",
        "unknown",
    }
)
VALID_SOURCES = frozenset({"kernel", "harness", "provider"})
WORK_KINDS = frozenset({"checkpoint", "claim", "proposal", "partial", "effect"})
STOP_KINDS = frozenset({"stop", "hold", "pause", "review_required"})


class AssignmentError(RuntimeError):
    """Base error raised by call('emit', ...) for assignment operations."""


class LostAckError(AssignmentError):
    """Emit may have landed on the node, but acknowledgement was lost."""


class ConflictError(AssignmentError):
    """Assignment conflict (stale previous fence, duplicate attempt, or causal mismatch)."""


class RejectedError(AssignmentError):
    """Kernel rejected or does not support the assignment request (never fall back to legacy emit)."""


class IncompleteHistoryError(RuntimeError):
    """Raised by `query_space` when pagination is incomplete or an event row is unreadable."""


def _is_int_ms(val: Any) -> bool:
    return isinstance(val, int) and not isinstance(val, bool) and val >= 0


def _is_nonempty_str(val: Any) -> bool:
    return isinstance(val, str) and bool(val.strip())


def validate_task_name(task: str) -> str:
    if not isinstance(task, str) or not TASK_RE.fullmatch(task):
        raise ValueError(
            f"task must be 1..64 ASCII alphanumerics, underscore, or hyphen; got {task!r}"
        )
    return task


def validate_assignment_body(body_str: str) -> dict[str, Any]:
    """Validate an immutable Contract v1 assignment body JSON string (<= 4096 UTF-8 bytes)."""
    if not isinstance(body_str, str):
        raise ValueError("assignment body must be a JSON string")
    raw_bytes = body_str.encode("utf-8")
    if len(raw_bytes) > MAX_BODY_BYTES:
        raise ValueError(f"assignment body exceeds {MAX_BODY_BYTES} UTF-8 bytes ({len(raw_bytes)})")
    try:
        parsed = json.loads(body_str)
    except ValueError as exc:
        raise ValueError(f"assignment body must be valid JSON: {exc}") from exc
    if not isinstance(parsed, dict):
        raise ValueError("assignment body must be a JSON object")
    if not _is_nonempty_str(parsed.get("revision")):
        raise ValueError("assignment body must include non-empty string 'revision'")
    ceiling = parsed.get("budget_ceiling")
    if not _is_int_ms(ceiling) or ceiling <= 0:
        raise ValueError("assignment body must include positive integer 'budget_ceiling'")
    has_inputs = isinstance(parsed.get("inputs"), (dict, list))
    has_checkpoints = isinstance(parsed.get("checkpoints"), (dict, list))
    if not (has_inputs or has_checkpoints):
        raise ValueError("assignment body must include 'inputs' or 'checkpoints' references")
    for forbidden in ("secrets", "secret", "token", "api_key", "transcript", "transcripts"):
        if forbidden in parsed:
            raise ValueError(f"assignment body must not carry {forbidden!r}")
    return parsed


def encode_assignment_body(
    *,
    revision: str,
    budget_ceiling: int,
    inputs: dict[str, Any] | list[Any] | None = None,
    checkpoints: dict[str, Any] | list[Any] | None = None,
    extra: dict[str, Any] | None = None,
) -> str:
    """Build and validate a canonical immutable assignment body JSON string."""
    payload: dict[str, Any] = {
        "revision": revision,
        "budget_ceiling": budget_ceiling,
    }
    if inputs is not None:
        payload["inputs"] = inputs
    if checkpoints is not None:
        payload["checkpoints"] = checkpoints
    if extra:
        for k, v in extra.items():
            if k not in payload:
                payload[k] = v
    body_str = json.dumps(payload, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    validate_assignment_body(body_str)
    return body_str


def worker_subscription(space: str, scheduler_key: str, worker_key: str) -> dict[str, Any]:
    """Contract v1 worker subscription args: scheduler author, space, worker-<key> and
    ekip-assignment-v1 tags, repeat true, and NO explicit cursor, timer, or count."""
    if not _is_nonempty_str(space) or not _is_nonempty_str(scheduler_key) or not _is_nonempty_str(worker_key):
        raise ValueError("space, scheduler_key, and worker_key must be non-empty strings")
    return {
        "filter": {
            "in": [space],
            "by": [scheduler_key],
            "tags": [f"worker-{worker_key}", CONTRACT_TAG],
        },
        "repeat": True,
    }


def coordinator_recovery_subscription(space: str) -> dict[str, Any]:
    """Kernel 0.2.2 coordinator subscription for human recovery overrides in `space`.

    Wakes the coordinator when a person updates `ekip-recovery-v1` without creating
    a feedback loop when the coordinator writes its own defaults.
    """
    if not _is_nonempty_str(space):
        raise ValueError("space must be a non-empty string")
    return {
        "repeat": True,
        "filter": {
            "in": [space],
            "tags": [RECOVERY_TAG],
            "origin": "person",
        },
    }


@dataclass(frozen=True)
class RecoveryStrategy:
    """Sparse kernel `ekip-recovery-v1` strategy layer (`swarm`, `human`, or `effective`)."""

    paused: bool | None = None
    prefer: tuple[str, ...] | None = None
    max_attempts: int | None = None
    cooldown_ms: int | None = None
    target_parallelism: int | None = None

    def to_emit_dict(self) -> dict[str, Any]:
        """Serialize non-None fields for `emit({'space': ..., 'recovery': ...})`."""
        out: dict[str, Any] = {}
        if self.paused is not None:
            out["paused"] = self.paused
        if self.prefer is not None:
            out["prefer"] = list(self.prefer)
        if self.max_attempts is not None:
            out["max_attempts"] = self.max_attempts
        if self.cooldown_ms is not None:
            out["cooldown_ms"] = self.cooldown_ms
        if self.target_parallelism is not None:
            out["target_parallelism"] = self.target_parallelism
        return out


@dataclass(frozen=True)
class StrategyView:
    """Result of `query({'recovery': space})` from the Ekip 0.2.2 kernel."""

    revision: str
    swarm: RecoveryStrategy
    human: RecoveryStrategy
    effective: RecoveryStrategy


def validate_recovery_strategy(raw: RecoveryStrategy | dict[str, Any]) -> RecoveryStrategy:
    """Validate a sparse kernel `ekip-recovery-v1` strategy object (matches `strategy.rs`)."""
    if isinstance(raw, RecoveryStrategy):
        data = raw.to_emit_dict()
    elif isinstance(raw, dict):
        data = raw
    else:
        raise ValueError("recovery strategy must be a RecoveryStrategy or dict")

    unknown = set(data.keys()) - STRATEGY_FIELDS
    if unknown:
        raise ValueError(f"unknown recovery strategy fields: {sorted(unknown)}")

    paused: bool | None = None
    if "paused" in data and data["paused"] is not None:
        if not isinstance(data["paused"], bool):
            raise ValueError("recovery.paused must be a boolean")
        paused = data["paused"]

    prefer: tuple[str, ...] | None = None
    if "prefer" in data and data["prefer"] is not None:
        if not isinstance(data["prefer"], list):
            raise ValueError("recovery.prefer must be a list of distinct body names")
        seen_names: set[str] = set()
        cleaned: list[str] = []
        for name in data["prefer"]:
            if not isinstance(name, str) or not BODY_NAME_RE.fullmatch(name) or name in seen_names:
                raise ValueError(f"recovery.prefer needs distinct ASCII body names; bad entry {name!r}")
            seen_names.add(name)
            cleaned.append(name)
        prefer = tuple(cleaned)

    max_attempts: int | None = None
    if "max_attempts" in data and data["max_attempts"] is not None:
        val = data["max_attempts"]
        if not _is_int_ms(val) or val < 1 or val > 0xFFFFFFFF:
            raise ValueError("recovery.max_attempts must be a positive integer")
        max_attempts = val

    cooldown_ms: int | None = None
    if "cooldown_ms" in data and data["cooldown_ms"] is not None:
        val = data["cooldown_ms"]
        if not _is_int_ms(val) or val > MAX_SAFE_INT:
            raise ValueError("recovery.cooldown_ms must be a non-negative safe integer in ms")
        cooldown_ms = val

    target_parallelism: int | None = None
    if "target_parallelism" in data and data["target_parallelism"] is not None:
        val = data["target_parallelism"]
        if not _is_int_ms(val) or val < 1 or val > 0xFFFFFFFF:
            raise ValueError("recovery.target_parallelism must be a positive integer")
        target_parallelism = val

    strat = RecoveryStrategy(
        paused=paused,
        prefer=prefer,
        max_attempts=max_attempts,
        cooldown_ms=cooldown_ms,
        target_parallelism=target_parallelism,
    )
    # Enforce kernel tag length bound (`recovery:<field>=<json>` <= 128 bytes).
    for field_name, field_val in strat.to_emit_dict().items():
        tag = f"recovery:{field_name}={json.dumps(field_val, separators=(',', ':'))}"
        if len(tag.encode("utf-8")) > MAX_TAG_BYTES:
            raise ValueError(f"recovery preference tag exceeds {MAX_TAG_BYTES} bytes: {field_name}")
    return strat


def parse_strategy_view(raw: Any) -> StrategyView | None:
    """Conservatively parse the kernel response to `query({'recovery': space})`."""
    if not isinstance(raw, dict):
        return None
    rev = raw.get("revision")
    if not isinstance(rev, str):
        return None
    try:
        swarm = validate_recovery_strategy(raw.get("swarm") if raw.get("swarm") is not None else {})
        human = validate_recovery_strategy(raw.get("human") if raw.get("human") is not None else {})
        effective = validate_recovery_strategy(raw.get("effective") if raw.get("effective") is not None else {})
    except ValueError:
        return None
    return StrategyView(revision=rev, swarm=swarm, human=human, effective=effective)


def query_recovery_strategy(
    call: Callable[[str, dict[str, Any]], Any],
    space: str,
) -> tuple[StrategyView | None, str | None]:
    """Query the kernel's space-scoped recovery preferences via `query({'recovery': space})`."""
    try:
        raw = call("query", {"recovery": space})
    except Exception as exc:  # noqa: BLE001 - fail closed on query failure
        return None, f"recovery_query_error: {exc}"
    view = parse_strategy_view(raw)
    if view is None:
        return None, "malformed_recovery_strategy"
    return view, None


def rank_pool_by_prefer(
    pool: list[WorkerSpec],
    prefer: tuple[str, ...] | None,
) -> list[WorkerSpec]:
    """Rank approved pool entries using body names in `prefer`.

    Unapproved body names in `prefer` are ignored; pool membership, permissions,
    and data policies remain non-overridable.
    """
    if not prefer:
        return list(pool)
    order = {body: idx for idx, body in enumerate(prefer)}
    fallback = len(order)
    return [
        spec
        for _, spec in sorted(
            enumerate(pool),
            key=lambda pair: (order.get(pair[1].body, fallback), pair[0]),
        )
    ]


@dataclass(frozen=True)
class WorkerSpec:
    """Approved worker entry in an ordered pool."""

    key: str
    body: str
    provider: str
    permissions: str
    data_policy: str

    @classmethod
    def from_obj(cls, obj: WorkerSpec | dict[str, Any]) -> WorkerSpec:
        if isinstance(obj, cls):
            spec = obj
        elif isinstance(obj, dict):
            spec = cls(
                key=str(obj.get("key") or ""),
                body=str(obj.get("body") or ""),
                provider=str(obj.get("provider") or ""),
                permissions=str(obj.get("permissions") or ""),
                data_policy=str(obj.get("data_policy") or ""),
            )
        else:
            raise ValueError("worker pool entry must be a WorkerSpec or dict")
        for fname in ("key", "body", "provider", "permissions", "data_policy"):
            if not _is_nonempty_str(getattr(spec, fname)):
                raise ValueError(f"WorkerSpec.{fname} must be a non-empty string")
        return spec


@dataclass(frozen=True)
class AgentSignal:
    """Parsed and conservatively validated `inspect(scope='agents')` entry."""

    key: str
    body: str | None
    held: dict[str, Any] | None
    held_retry_at: int | None
    stuck_gates: tuple[dict[str, Any], ...]
    last_how: str | None
    has_signal: bool
    wake: str | None
    reason: str | None
    source: str | None
    no_work: bool | None
    retry_at_ms: int | None
    closed_at_ms: int | None = None
    agent_id: str | None = None
    needs_review: bool = False
    pending_wake: bool = False
    sealed: bool | None = None
    writes: bool | None = None
    habitat: str | None = None
    normalized_grants: tuple[tuple[str, bool, bool], ...] | None = None
    malformed: bool = False


def _normalize_spaces(
    raw_spaces: Any,
    agent_id: str | None,
) -> tuple[tuple[tuple[str, bool, bool], ...] | None, bool]:
    """Normalize a worker's `spaces` grant list, mapping its own journal id to `'journal'`."""
    if raw_spaces is None:
        return None, False
    if not isinstance(raw_spaces, list):
        return None, True
    grants: list[tuple[str, bool, bool]] = []
    for item in raw_spaces:
        if not isinstance(item, dict):
            return None, True
        sid = item.get("id")
        rd = item.get("read")
        wr = item.get("write")
        if not _is_nonempty_str(sid) or not isinstance(rd, bool) or not isinstance(wr, bool):
            return None, True
        # Normalize the worker's own private journal (by id or standard journal-<id> name).
        name = item.get("name")
        is_journal = (agent_id is not None and sid == agent_id) or (
            isinstance(name, str) and agent_id is not None and name == f"journal-{agent_id}"
        )
        norm_space = "journal" if is_journal else sid
        grants.append((norm_space, rd, wr))
    return tuple(sorted(set(grants))), False


def parse_agent_signal(raw: Any) -> AgentSignal | None:
    """Conservatively parse one `agents[]` row from `inspect({'scope':'agents'})`."""
    if not isinstance(raw, dict) or not _is_nonempty_str(raw.get("key")):
        return None
    key = raw["key"]
    agent_id = raw["id"] if _is_nonempty_str(raw.get("id")) else None
    body = raw["body"] if _is_nonempty_str(raw.get("body")) else None
    held_raw = raw.get("held")
    held: dict[str, Any] | None = None
    held_retry_at: int | None = None
    malformed = False
    if held_raw is not None:
        if isinstance(held_raw, dict):
            held = held_raw
            ra = held_raw.get("retry_at")
            if ra is not None:
                if _is_int_ms(ra):
                    held_retry_at = ra
                else:
                    malformed = True
        else:
            held = {"raw": True}
            malformed = True
    sg_raw = raw.get("stuck_gates")
    stuck_gates: tuple[dict[str, Any], ...] = ()
    if sg_raw is not None:
        if isinstance(sg_raw, list):
            stuck_gates = tuple(g if isinstance(g, dict) else {"raw": True} for g in sg_raw)
        else:
            stuck_gates = ({"raw": True},)
            malformed = True

    nr_raw = raw.get("needs_review")
    if nr_raw is None:
        needs_review = False
    elif isinstance(nr_raw, bool):
        needs_review = nr_raw
    else:
        needs_review = True
        malformed = True

    pw_raw = raw.get("pending_wake") if "pending_wake" in raw else raw.get("pending")
    if pw_raw is None:
        pending_wake = False
    elif isinstance(pw_raw, bool):
        pending_wake = pw_raw
    elif isinstance(pw_raw, int) and not isinstance(pw_raw, bool):
        pending_wake = pw_raw > 0
    else:
        pending_wake = True
        malformed = True

    sealed_raw = raw.get("sealed")
    sealed = sealed_raw if isinstance(sealed_raw, bool) else None
    if sealed_raw is not None and sealed is None:
        malformed = True
    writes_raw = raw.get("writes")
    writes = writes_raw if isinstance(writes_raw, bool) else None
    if writes_raw is not None and writes is None:
        malformed = True
    hab_raw = raw.get("habitat")
    habitat = hab_raw if _is_nonempty_str(hab_raw) else None
    if hab_raw is not None and habitat is None:
        malformed = True

    norm_grants, grants_bad = _normalize_spaces(raw.get("spaces"), agent_id)
    if grants_bad:
        malformed = True

    lh_raw = raw.get("last_how")
    if lh_raw is None:
        last_how = None
    elif isinstance(lh_raw, str):
        last_how = lh_raw
    else:
        last_how = None
        malformed = True

    sig = raw.get("last_signal")
    if sig is None:
        return AgentSignal(
            key=key,
            body=body,
            held=held,
            held_retry_at=held_retry_at,
            stuck_gates=stuck_gates,
            last_how=last_how,
            has_signal=False,
            wake=None,
            reason=None,
            source=None,
            no_work=None,
            retry_at_ms=None,
            agent_id=agent_id,
            needs_review=needs_review,
            pending_wake=pending_wake,
            sealed=sealed,
            writes=writes,
            habitat=habitat,
            normalized_grants=norm_grants,
            malformed=malformed,
        )
    if not isinstance(sig, dict):
        return AgentSignal(
            key=key,
            body=body,
            held=held,
            held_retry_at=held_retry_at,
            stuck_gates=stuck_gates,
            last_how=last_how,
            has_signal=True,
            wake=None,
            reason="unknown",
            source=None,
            no_work=None,
            retry_at_ms=None,
            agent_id=agent_id,
            needs_review=needs_review,
            pending_wake=pending_wake,
            sealed=sealed,
            writes=writes,
            habitat=habitat,
            normalized_grants=norm_grants,
            malformed=True,
        )
    wake = sig["wake"] if _is_nonempty_str(sig.get("wake")) else None
    reason_raw = sig.get("reason")
    reason = reason_raw if isinstance(reason_raw, str) and reason_raw in VALID_REASONS else "unknown"
    if reason_raw not in VALID_REASONS:
        malformed = True
    source_raw = sig.get("source")
    source = source_raw if isinstance(source_raw, str) and source_raw in VALID_SOURCES else None
    if source is None:
        malformed = True
    nw_raw = sig.get("no_work")
    no_work = nw_raw if isinstance(nw_raw, bool) else None
    if nw_raw is not None and not isinstance(nw_raw, bool):
        malformed = True
    rt_raw = sig.get("retry_at_ms")
    retry_at_ms: int | None = None
    if rt_raw is not None:
        if _is_int_ms(rt_raw):
            retry_at_ms = rt_raw
        else:
            malformed = True
    ca_raw = sig.get("closed_at_ms") if "closed_at_ms" in sig else raw.get("closed_at_ms")
    closed_at_ms: int | None = None
    if ca_raw is not None:
        if _is_int_ms(ca_raw):
            closed_at_ms = ca_raw
        else:
            malformed = True
    return AgentSignal(
        key=key,
        body=body,
        held=held,
        held_retry_at=held_retry_at,
        stuck_gates=stuck_gates,
        last_how=last_how,
        has_signal=True,
        wake=wake,
        reason=reason,
        source=source,
        no_work=no_work,
        retry_at_ms=retry_at_ms,
        closed_at_ms=closed_at_ms,
        agent_id=agent_id,
        needs_review=needs_review,
        pending_wake=pending_wake,
        sealed=sealed,
        writes=writes,
        habitat=habitat,
        normalized_grants=norm_grants,
        malformed=malformed,
    )


def _execution_and_grants_match(cur: AgentSignal, cand: AgentSignal) -> bool:
    """Verify execution permissions (`sealed`, `writes`, `habitat`) and normalized grants match."""
    for attr in ("sealed", "writes", "habitat"):
        cv = getattr(cur, attr)
        nv = getattr(cand, attr)
        if (cv is not None or nv is not None) and cv != nv:
            return False
    if cur.normalized_grants is not None or cand.normalized_grants is not None:
        if cur.normalized_grants != cand.normalized_grants:
            return False
    return True


@dataclass(frozen=True)
class AssignmentRecord:
    """One signed scheduler assignment event in the coordination space."""

    id: str
    at_ms: int
    task: str
    worker: str
    attempt: int
    body: str
    body_data: dict[str, Any]
    previous: str | None = None
    failed_wake: str | None = None


@dataclass
class TaskView:
    """Reconciled view of one task in the coordination space."""

    task: str
    assignments: list[AssignmentRecord] = field(default_factory=list)
    current: AssignmentRecord | None = None
    ambiguous: bool = False
    ambiguity_reason: str | None = None
    used_failed_wakes: set[str] = field(default_factory=set)
    pre_dispatch_wakes: dict[str, str] = field(default_factory=dict)
    explicit_stop: dict[str, Any] | None = None
    partial_work: list[dict[str, Any]] = field(default_factory=list)
    claims: dict[str, dict[str, Any]] = field(default_factory=dict)
    verifications: dict[tuple[str, str], dict[str, Any]] = field(default_factory=dict)
    completion: dict[str, Any] | None = None
    ignored_stale: list[str] = field(default_factory=list)
    worker_cooldowns: dict[str, int] = field(default_factory=dict)
    worker_outage_counts: dict[str, int] = field(default_factory=dict)
    wake_cooldowns: dict[str, int] = field(default_factory=dict)
    last_hq_signature: str | None = None


@dataclass(frozen=True)
class RecoveryDecision:
    """Readable decision returned by `RecoveryScheduler.reconcile_task` and surfaced to HQ."""

    task: str
    decision: str
    reason: str
    assignment_id: str | None = None
    worker: str | None = None
    attempt: int = 0
    previous_assignment: str | None = None
    failed_wake: str | None = None
    pre_dispatch_wake: str | None = None
    strategy_revision: str | None = None
    timer_ms: int | None = None
    preserved_verifications: int = 0
    open_partial_claims: int = 0
    ignored_stale_count: int = 0
    emitted_assignment_id: str | None = None

    def to_hq_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "kind": "recovery_decision",
            "contract": "ekip-recovery-v1",
            "task": self.task,
            "decision": self.decision,
            "reason": self.reason,
            "assignment": self.assignment_id,
            "worker": self.worker,
            "attempt": self.attempt,
            "preserved_verifications": self.preserved_verifications,
            "open_partial_claims": self.open_partial_claims,
        }
        if self.previous_assignment:
            out["previous"] = self.previous_assignment
        if self.failed_wake:
            out["failed_wake"] = self.failed_wake
        if self.pre_dispatch_wake:
            out["pre_dispatch_wake"] = self.pre_dispatch_wake
        if self.strategy_revision is not None:
            out["strategy_revision"] = self.strategy_revision
        if self.timer_ms is not None:
            out["timer_ms"] = self.timer_ms
        return out


def _norm_row(row: Any) -> dict[str, Any] | None:
    if not isinstance(row, dict):
        return None
    undone_outer = bool(row.get("undone"))
    ev = row.get("event", row)
    if not isinstance(ev, dict):
        return None
    eid = ev.get("id")
    by = ev.get("by")
    if not _is_nonempty_str(eid) or not _is_nonempty_str(by):
        return None
    at = ev.get("at", 0)
    if isinstance(at, list):
        at = at[0] if at else 0
    at_ms = at if _is_int_ms(at) else 0
    tags_raw = ev.get("tags")
    if tags_raw is None:
        tags: list[str] = []
    elif isinstance(tags_raw, list) and all(isinstance(t, str) for t in tags_raw):
        tags = list(tags_raw)
    else:
        return None
    return {
        "id": eid,
        "by": by,
        "at": at_ms,
        "body": ev.get("body"),
        "tags": tags,
        "undone": undone_outer or bool(ev.get("undone")),
    }


def query_space_checked(
    call: Callable[[str, dict[str, Any]], Any],
    space: str,
    *,
    limit: int = DEFAULT_QUERY_LIMIT,
    max_pages: int = DEFAULT_QUERY_PAGES,
) -> tuple[list[dict[str, Any]], str | None]:
    """Read a coordination space via normal paginated `query` with `undone: true`.

    Fails closed (returns `(rows, error_reason)`) on query exceptions, malformed pages,
    unreadable event rows, stalled cursors, or hitting `max_pages` before an empty page.
    """
    seen: set[str] = set()
    rows: list[dict[str, Any]] = []
    cursor = ""
    for _ in range(max_pages):
        try:
            page = call(
                "query",
                {"filter": {"in": [space]}, "cursor": cursor, "limit": limit, "undone": True},
            )
        except Exception as exc:  # noqa: BLE001 - fail closed on any query error
            return rows, f"query_error: {exc}"
        if not isinstance(page, dict):
            return rows, "malformed_query_page"
        batch = page.get("events")
        if not isinstance(batch, list):
            return rows, "malformed_query_events"
        if not batch:
            return rows, None
        for raw in batch:
            norm = _norm_row(raw)
            if norm is None:
                return rows, "unreadable_event_row"
            if norm["id"] not in seen:
                seen.add(norm["id"])
                rows.append(norm)
        next_cursor = page.get("cursor")
        if not isinstance(next_cursor, str) or next_cursor == cursor:
            return rows, "incomplete_pagination_stalled_cursor"
        cursor = next_cursor
    return rows, "incomplete_pagination_max_pages"


def query_space(
    call: Callable[[str, dict[str, Any]], Any],
    space: str,
    *,
    limit: int = DEFAULT_QUERY_LIMIT,
    max_pages: int = DEFAULT_QUERY_PAGES,
) -> list[dict[str, Any]]:
    """Read a coordination space completely with `undone: true`, raising on incomplete/unreadable history."""
    rows, err = query_space_checked(call, space, limit=limit, max_pages=max_pages)
    if err is not None:
        raise IncompleteHistoryError(err)
    return rows


def _extract_single_prefixed(tags: list[str], prefix: str) -> tuple[str | None, bool]:
    matches = [t[len(prefix) :] for t in tags if t.startswith(prefix) and len(t) > len(prefix)]
    if len(matches) == 0:
        return None, True
    if len(matches) == 1:
        return matches[0], True
    return None, False


def fold_task(
    rows: list[dict[str, Any]],
    *,
    task: str,
    scheduler_key: str,
    verifier_keys: set[str] | frozenset[str] = frozenset(),
    owner_keys: set[str] | frozenset[str] = frozenset(),
    cooldown_base_ms: int = DEFAULT_COOLDOWN_BASE_MS,
    cooldown_max_ms: int = DEFAULT_COOLDOWN_MAX_MS,
) -> TaskView:
    """Fold signed events for `task` from the coordination space log.

    Ignores assignment events authored by anyone other than `scheduler_key`.
    Flags ambiguous ownership (withdrawn/undone assignments, forks, missing/duplicate
    tags, mutated body, broken `after-<previous>` chain) so callers take ZERO side effects.
    """
    validate_task_name(task)
    view = TaskView(task=task)
    task_tag = f"task-{task}"
    stop_authors = set(owner_keys) | {scheduler_key}

    # Pass 1: Collect and verify signed scheduler assignment chain (including withdrawn/undone rows).
    by_id: dict[str, AssignmentRecord] = {}
    by_attempt: dict[int, list[AssignmentRecord]] = {}
    for raw in rows:
        row = _norm_row(raw) if "undone" not in raw else raw
        if row is None:
            view.ambiguous = True
            view.ambiguity_reason = "unreadable event row"
            return view
        tags = row["tags"]
        if CONTRACT_TAG not in tags or task_tag not in tags:
            continue
        if row["by"] != scheduler_key:
            if not row["undone"]:
                view.ignored_stale.append(row["id"])
            continue
        if row["undone"]:
            # Never roll back to an earlier assignment or accept an earlier result after withdrawal!
            view.ambiguous = True
            view.ambiguity_reason = f"withdrawn assignment {row['id']}"
            return view
        worker, ok_w = _extract_single_prefixed(tags, "worker-")
        att_s, ok_a = _extract_single_prefixed(tags, "attempt-")
        prev_id, ok_p = _extract_single_prefixed(tags, "after-")
        fail_wake, ok_f = _extract_single_prefixed(tags, "failure-")
        if not (ok_w and ok_a and ok_p and ok_f and worker and att_s and att_s.isdigit()):
            view.ambiguous = True
            view.ambiguity_reason = f"malformed assignment tags on {row['id']}"
            return view
        attempt = int(att_s)
        if attempt < 1:
            view.ambiguous = True
            view.ambiguity_reason = f"invalid attempt {attempt} on {row['id']}"
            return view
        if attempt == 1 and (prev_id is not None or fail_wake is not None):
            view.ambiguous = True
            view.ambiguity_reason = f"attempt-1 carries handoff tags on {row['id']}"
            return view
        if attempt > 1 and (prev_id is None or fail_wake is None):
            view.ambiguous = True
            view.ambiguity_reason = f"attempt-{attempt} missing after-/failure- tags on {row['id']}"
            return view
        if not isinstance(row["body"], str):
            view.ambiguous = True
            view.ambiguity_reason = f"non-string assignment body on {row['id']}"
            return view
        try:
            body_data = validate_assignment_body(row["body"])
        except ValueError as exc:
            view.ambiguous = True
            view.ambiguity_reason = f"invalid assignment body on {row['id']}: {exc}"
            return view
        rec = AssignmentRecord(
            id=row["id"],
            at_ms=row["at"],
            task=task,
            worker=worker,
            attempt=attempt,
            body=row["body"],
            body_data=body_data,
            previous=prev_id,
            failed_wake=fail_wake,
        )
        view.assignments.append(rec)
        by_id[rec.id] = rec
        by_attempt.setdefault(attempt, []).append(rec)

    if view.assignments:
        # Verify strictly linear chain attempt 1..N with immutable body & causal links.
        max_att = max(by_attempt)
        if set(by_attempt.keys()) != set(range(1, max_att + 1)):
            view.ambiguous = True
            view.ambiguity_reason = "gap in assignment attempt sequence"
            return view
        for att in range(1, max_att + 1):
            if len(by_attempt[att]) != 1:
                view.ambiguous = True
                view.ambiguity_reason = f"forked assignment at attempt-{att}"
                return view
        ordered = [by_attempt[att][0] for att in range(1, max_att + 1)]
        root_body = ordered[0].body
        for i in range(1, len(ordered)):
            cur = ordered[i]
            prev = ordered[i - 1]
            if cur.previous != prev.id:
                view.ambiguous = True
                view.ambiguity_reason = f"broken after- link at attempt-{cur.attempt}"
                return view
            if cur.body != root_body:
                view.ambiguous = True
                view.ambiguity_reason = f"mutated assignment body at attempt-{cur.attempt}"
                return view
            if cur.failed_wake in view.used_failed_wakes:
                view.ambiguous = True
                view.ambiguity_reason = f"duplicate failed_wake {cur.failed_wake!r}"
                return view
            assert cur.failed_wake is not None
            view.used_failed_wakes.add(cur.failed_wake)
            cnt = view.worker_outage_counts.get(prev.worker, 0) + 1
            view.worker_outage_counts[prev.worker] = cnt
            backoff = min(cooldown_max_ms, cooldown_base_ms * (2 ** min(cnt - 1, 6)))
            view.worker_cooldowns[prev.worker] = max(
                view.worker_cooldowns.get(prev.worker, 0), cur.at_ms + backoff
            )
        view.assignments = ordered
        view.current = ordered[-1]

    # Pass 2: Fold fenced worker outputs, checkpoints, claims, verifications, stops, and HQ state.
    current = view.current
    for raw in rows:
        row = _norm_row(raw) if "undone" not in raw else raw
        if row is None or row["undone"]:
            continue
        tags = row["tags"]
        if CONTRACT_TAG in tags:
            continue
        raw_body = row["body"]
        if isinstance(raw_body, str):
            try:
                data = json.loads(raw_body)
            except ValueError:
                continue
        elif isinstance(raw_body, dict):
            data = raw_body
        else:
            continue
        if not isinstance(data, dict):
            continue
        if data.get("task") != task:
            continue

        # Scheduler-authored HQ decision records (preserve cooldowns, pre-dispatch wakes & dedup).
        if DECISION_TAG in tags and row["by"] == scheduler_key:
            sig = data.get("signature")
            if isinstance(sig, str):
                view.last_hq_signature = sig
            aid = data.get("assignment")
            pdw = data.get("pre_dispatch_wake")
            if _is_nonempty_str(aid) and _is_nonempty_str(pdw):
                view.pre_dispatch_wakes[aid] = pdw
            cd_map = data.get("cooldowns")
            if isinstance(cd_map, dict):
                for wk, until_ms in cd_map.items():
                    if _is_nonempty_str(wk) and _is_int_ms(until_ms):
                        view.worker_cooldowns[wk] = max(
                            view.worker_cooldowns.get(wk, 0), until_ms
                        )
            wcd_map = data.get("wake_cooldowns")
            if isinstance(wcd_map, dict):
                for wake_id, until_ms in wcd_map.items():
                    if _is_nonempty_str(wake_id) and _is_int_ms(until_ms):
                        view.wake_cooldowns[wake_id] = max(
                            view.wake_cooldowns.get(wake_id, 0), until_ms
                        )
            continue

        kind = data.get("kind")
        if kind in STOP_KINDS and row["by"] in stop_authors:
            view.explicit_stop = {
                "id": row["id"],
                "by": row["by"],
                "kind": kind,
                "reason": data.get("reason"),
            }
            continue

        # Verifier receipts: preserved across handoffs/restarts when bound to a real assignment.
        if kind in ("verification", "verdict") and row["by"] in verifier_keys:
            aid = data.get("assignment")
            cid = data.get("claim")
            if _is_nonempty_str(aid) and aid in by_id and _is_nonempty_str(cid):
                vkey = (aid, cid)
                if vkey not in view.verifications:
                    view.verifications[vkey] = {
                        "id": row["id"],
                        "by": row["by"],
                        "assignment": aid,
                        "claim": cid,
                        "verdict": data.get("verdict"),
                    }
            else:
                view.ignored_stale.append(row["id"])
            continue

        # Worker outputs: strictly fenced by current assignment ID and current worker key.
        if kind in WORK_KINDS or kind == "result":
            aid = data.get("assignment")
            if current is None or aid != current.id or row["by"] != current.worker:
                view.ignored_stale.append(row["id"])
                continue
            if kind == "result":
                if view.completion is None:
                    view.completion = {
                        "id": row["id"],
                        "by": row["by"],
                        "assignment": aid,
                        "outcome": data.get("outcome"),
                    }
                else:
                    view.ignored_stale.append(row["id"])
            else:
                entry = {
                    "id": row["id"],
                    "by": row["by"],
                    "kind": kind,
                    "assignment": aid,
                    "claim": data.get("claim"),
                }
                view.partial_work.append(entry)
                if kind in ("claim", "proposal") and _is_nonempty_str(data.get("claim")):
                    view.claims.setdefault(data["claim"], entry)
    return view


def active_tasks_in_space(
    rows: list[dict[str, Any]],
    *,
    scheduler_key: str,
    exclude_task: str,
    verifier_keys: set[str] | frozenset[str] = frozenset(),
    owner_keys: set[str] | frozenset[str] = frozenset(),
) -> tuple[set[str], int]:
    """Return `(busy_worker_keys, active_task_count)` across all other unfinished tasks in `rows`."""
    tasks: set[str] = set()
    for raw in rows:
        row = _norm_row(raw) if "undone" not in raw else raw
        if not row or row["by"] != scheduler_key or CONTRACT_TAG not in row["tags"]:
            continue
        tname, ok_t = _extract_single_prefixed(row["tags"], "task-")
        if ok_t and tname and tname != exclude_task and TASK_RE.fullmatch(tname):
            tasks.add(tname)
    busy: set[str] = set()
    active_count = 0
    for tname in tasks:
        tv = fold_task(
            rows,
            task=tname,
            scheduler_key=scheduler_key,
            verifier_keys=verifier_keys,
            owner_keys=owner_keys,
        )
        if tv.current is None:
            continue
        open_claims = [c for c in tv.claims if (tv.current.id, c) not in tv.verifications]
        if tv.completion is None or open_claims:
            busy.add(tv.current.worker)
            active_count += 1
    return busy, active_count


def active_workers_in_space(
    rows: list[dict[str, Any]],
    *,
    scheduler_key: str,
    exclude_task: str,
    verifier_keys: set[str] | frozenset[str] = frozenset(),
    owner_keys: set[str] | frozenset[str] = frozenset(),
) -> set[str]:
    """Return worker keys currently assigned to any other unfinished task in `rows`."""
    busy, _ = active_tasks_in_space(
        rows,
        scheduler_key=scheduler_key,
        exclude_task=exclude_task,
        verifier_keys=verifier_keys,
        owner_keys=owner_keys,
    )
    return busy


def known_tasks_in_space(
    rows: list[dict[str, Any]],
    *,
    scheduler_key: str,
) -> list[str]:
    """Return sorted Contract v1 task names authored by `scheduler_key` in `rows`."""
    tasks: set[str] = set()
    for raw in rows:
        row = _norm_row(raw) if "undone" not in raw else raw
        if not row or row["by"] != scheduler_key or CONTRACT_TAG not in row["tags"]:
            continue
        tname, ok_t = _extract_single_prefixed(row["tags"], "task-")
        if ok_t and tname and TASK_RE.fullmatch(tname):
            tasks.add(tname)
    return sorted(tasks)


def read_live_budget(
    call: Callable[[str, dict[str, Any]], Any],
    *,
    min_required: int = 1,
    default_remaining: int = 1_000_000_000,
) -> dict[str, int]:
    """Read live remaining budget via `inspect({'scope': 'budget'})`, failing closed on errors."""
    req = max(1, int(min_required))
    try:
        raw = call("inspect", {"scope": "budget"})
    except Exception:  # noqa: BLE001 - fail closed when budget cannot be inspected
        return {"remaining": 0, "min_required": req}
    if not isinstance(raw, dict) or not isinstance(raw.get("budget"), dict):
        return {"remaining": 0, "min_required": req}
    b = raw["budget"]
    ceiling_usd = b.get("ceiling_usd")
    spent_usd = b.get("spent_usd", 0.0)
    if ceiling_usd is not None:
        if not isinstance(ceiling_usd, (int, float)) or not isinstance(spent_usd, (int, float)):
            return {"remaining": 0, "min_required": req}
        if spent_usd >= ceiling_usd:
            return {"remaining": 0, "min_required": req}
    per_day = b.get("budget_tokens_per_day")
    if per_day is None:
        return {"remaining": max(0, int(default_remaining)), "min_required": req}
    if not _is_int_ms(per_day):
        return {"remaining": 0, "min_required": req}
    used = b.get("used_tokens_today")
    open_est = b.get("open_estimate", 0)
    if used is None:
        used = 0
    if not _is_int_ms(used) or not _is_int_ms(open_est):
        return {"remaining": 0, "min_required": req}
    return {"remaining": max(0, per_day - used - open_est), "min_required": req}


def check_worker_ownership(
    rows: list[dict[str, Any]],
    *,
    task: str,
    scheduler_key: str,
    worker_key: str,
    expected_assignment_id: str,
) -> bool:
    """Recheck current owner and assignment fence before working or accepting output."""
    view = fold_task(rows, task=task, scheduler_key=scheduler_key)
    if view.ambiguous or view.current is None:
        return False
    return view.current.id == expected_assignment_id and view.current.worker == worker_key


def accept_fenced_result(
    rows: list[dict[str, Any]],
    *,
    task: str,
    scheduler_key: str,
    candidate_event: dict[str, Any],
) -> bool:
    """Return True iff `candidate_event` is authored by the current owner for the current fence."""
    view = fold_task(rows, task=task, scheduler_key=scheduler_key)
    if view.ambiguous or view.current is None:
        return False
    norm = _norm_row(candidate_event)
    if not norm or norm["undone"]:
        return False
    body = norm["body"]
    if isinstance(body, str):
        try:
            body = json.loads(body)
        except ValueError:
            return False
    if not isinstance(body, dict):
        return False
    return (
        norm["by"] == view.current.worker
        and body.get("task") == task
        and body.get("assignment") == view.current.id
    )


def _classify_emit_error(exc: Exception) -> str:
    if isinstance(exc, LostAckError) or isinstance(exc, (TimeoutError, OSError)):
        return "lost_ack"
    if isinstance(exc, ConflictError):
        return "conflict"
    msg = str(exc).lower()
    if any(
        tok in msg
        for tok in ("strategy changed", "query again", "conflict", "stale", "already exists", "already handed off")
    ):
        return "conflict"
    if "cooldown has not elapsed" in msg:
        return "cooldown_pending"
    if "assignments paused" in msg:
        return "paused"
    if isinstance(exc, RejectedError):
        return "rejected"
    if any(tok in msg for tok in ("timeout", "timed out", "connection reset", "broken pipe", "lost ack")):
        return "lost_ack"
    return "rejected"


class RecoveryScheduler:
    """Contract v1 callable recovery scheduler and deterministic executor.

    Reads live space-scoped recovery preferences directly from the Ekip 0.2.2
    kernel via `query({'recovery': space})` (no second policy store) and enforces
    playbook-specific narrowing limits plus non-overridable kernel ownership,
    permissions, budgets, verification requirements, and explicit review stops.
    """

    def __init__(
        self,
        *,
        call: Callable[[str, dict[str, Any]], Any],
        clock: Callable[[], int],
        space: str,
        scheduler_key: str,
        pool: list[WorkerSpec | dict[str, Any]],
        budget: dict[str, Any] | Callable[[], dict[str, Any]],
        verifier_keys: set[str] | list[str] | None = None,
        owner_keys: set[str] | list[str] | None = None,
        hq_space: str | None = None,
        search_timeout_ms: int = DEFAULT_SEARCH_TIMEOUT_MS,
        cooldown_base_ms: int = DEFAULT_COOLDOWN_BASE_MS,
        cooldown_max_ms: int = DEFAULT_COOLDOWN_MAX_MS,
        min_cooldown_ms: int = 0,
        max_attempts: int | None = None,
        max_attempts_ceiling: int | None = None,
        max_parallelism: int | None = None,
        task_limits: dict[str, dict[str, Any]] | None = None,
        emit_hq_decisions: bool = True,
        arm_timers: bool = True,
        query_limit: int = DEFAULT_QUERY_LIMIT,
        query_max_pages: int = DEFAULT_QUERY_PAGES,
    ):
        if not _is_nonempty_str(space) or not _is_nonempty_str(scheduler_key):
            raise ValueError("space and scheduler_key must be non-empty strings")
        specs = [WorkerSpec.from_obj(p) for p in pool]
        if not specs:
            raise ValueError("approved worker pool must not be empty")
        keys = [s.key for s in specs]
        if len(set(keys)) != len(keys) or scheduler_key in set(keys):
            raise ValueError("worker keys must be distinct from each other and scheduler_key")
        self.call = call
        self.clock = clock
        self.space = space
        self.scheduler_key = scheduler_key
        self.pool = specs
        self.pool_by_key = {s.key: s for s in specs}
        self._budget = budget
        self.verifier_keys = frozenset(verifier_keys or ())
        self.owner_keys = frozenset(owner_keys or ())
        self.hq_space = hq_space or space
        self.search_timeout_ms = int(search_timeout_ms)
        self.cooldown_base_ms = int(cooldown_base_ms)
        self.cooldown_max_ms = int(cooldown_max_ms)
        self.min_cooldown_ms = max(0, int(min_cooldown_ms))
        self.max_attempts = max_attempts if max_attempts is not None else max(3, len(specs) + 2)
        self.max_attempts_ceiling = int(max_attempts_ceiling) if max_attempts_ceiling is not None else None
        self.max_parallelism = int(max_parallelism) if max_parallelism is not None else None
        self.task_limits = dict(task_limits or {})
        self.emit_hq_decisions = emit_hq_decisions
        self.arm_timers = bool(arm_timers)
        self.query_limit = int(query_limit)
        self.query_max_pages = int(query_max_pages)

    def read_strategy(self) -> tuple[StrategyView | None, str | None]:
        """Read current `{revision, swarm, human, effective}` via `query({'recovery': space})`."""
        return query_recovery_strategy(self.call, self.space)

    def set_swarm_preferences(self, strategy: RecoveryStrategy | dict[str, Any]) -> str:
        """Replace this coordinator's swarm recovery defaults via `emit({'space', 'recovery'})`.

        An empty object clears the coordinator's layer. Person overrides always win by field.
        """
        validated = validate_recovery_strategy(strategy)
        res = self.call("emit", {"space": self.space, "recovery": validated.to_emit_dict()})
        if not isinstance(res, dict) or not _is_nonempty_str(res.get("id")):
            raise RejectedError("recovery preference emit rejected")
        return res["id"]

    def clear_swarm_preferences(self) -> str:
        """Clear this coordinator's own swarm recovery defaults (`emit({'space', 'recovery': {}})`)."""
        return self.set_swarm_preferences({})

    def _effective_attempt_cap(self, task: str, effective: RecoveryStrategy) -> int:
        cap = effective.max_attempts if effective.max_attempts is not None else self.max_attempts
        if self.max_attempts_ceiling is not None:
            cap = min(cap, self.max_attempts_ceiling)
        tlim = self.task_limits.get(task)
        if isinstance(tlim, dict) and _is_int_ms(tlim.get("max_attempts")) and tlim["max_attempts"] >= 1:
            cap = min(cap, int(tlim["max_attempts"]))
        return max(1, cap)

    def _effective_parallelism_limit(self, effective: RecoveryStrategy) -> int | None:
        # Parallelism is a target, never permission to expand pool or scheduler caps.
        limit: int | None = effective.target_parallelism
        if self.max_parallelism is not None:
            limit = self.max_parallelism if limit is None else min(limit, self.max_parallelism)
        if limit is not None:
            limit = min(limit, len(self.pool))
        return limit

    def _effective_cooldowns(self, effective: RecoveryStrategy) -> tuple[int, int, int]:
        # Returns (transfer_wait_ms, worker_backoff_base_ms, worker_backoff_max_ms).
        transfer_wait = max(effective.cooldown_ms or 0, self.min_cooldown_ms)
        base = effective.cooldown_ms if effective.cooldown_ms is not None else self.cooldown_base_ms
        base = max(base, self.min_cooldown_ms)
        mx = max(self.cooldown_max_ms, base)
        return transfer_wait, base, mx

    def _read_budget(self) -> tuple[int, int]:
        raw = self._budget() if callable(self._budget) else self._budget
        if not isinstance(raw, dict):
            return 0, 1
        rem = raw.get("remaining", 0)
        req = raw.get("min_required", 1)
        if not _is_int_ms(rem) or not _is_int_ms(req) or req <= 0:
            return 0, 1
        return rem, req

    def _inspect_agents(self) -> dict[str, AgentSignal]:
        raw = self.call("inspect", {"scope": "agents"})
        if not isinstance(raw, dict) or not isinstance(raw.get("agents"), list):
            return {}
        out: dict[str, AgentSignal] = {}
        for entry in raw["agents"]:
            sig = parse_agent_signal(entry)
            if sig is not None:
                out[sig.key] = sig
        return out

    def _arm_single_timer(self, wait_ms: int | None) -> int | None:
        if wait_ms is None:
            return None
        clamped = max(MIN_TIMER_MS, int(wait_ms))
        if self.arm_timers:
            self.call("subscribe", {"timer": clamped})
        return clamped

    def _emit_hq(
        self,
        view: TaskView,
        decision: RecoveryDecision,
        cooldowns: dict[str, int],
        wake_cooldowns: dict[str, int] | None = None,
    ) -> None:
        if not self.emit_hq_decisions:
            return
        sig = json.dumps(
            [
                decision.decision,
                decision.reason,
                decision.assignment_id,
                decision.worker,
                decision.attempt,
                decision.strategy_revision,
            ],
            separators=(",", ":"),
        )
        if sig == view.last_hq_signature:
            return
        payload = decision.to_hq_dict()
        payload["signature"] = sig
        if cooldowns:
            payload["cooldowns"] = dict(cooldowns)
        if wake_cooldowns:
            payload["wake_cooldowns"] = dict(wake_cooldowns)
        self.call(
            "emit",
            {
                "space": self.hq_space,
                "body": json.dumps(payload, sort_keys=True, separators=(",", ":")),
                "refs": [],
                "tags": [DECISION_TAG, f"task-{decision.task}"],
            },
        )

    def _emit_assignment(self, request: dict[str, Any]) -> tuple[str | None, str | None]:
        """Emit an exact Contract v1 assignment request.

        - Retries the IDENTICAL request once on lost acknowledgement.
        - On conflict returns `(None, 'conflict')` so caller re-reads.
        - On rejection/unsupported returns `(None, 'rejected')` and NEVER falls back to legacy emit.
        """
        for attempt_idx in range(2):
            try:
                res = self.call("emit", request)
            except Exception as exc:  # noqa: BLE001 - classify transport vs conflict vs reject
                kind = _classify_emit_error(exc)
                if kind == "lost_ack" and attempt_idx == 0:
                    continue
                return None, kind
            if isinstance(res, dict) and _is_nonempty_str(res.get("id")):
                return res["id"], None
            return None, "rejected"
        return None, "lost_ack"

    def _is_candidate_ready(
        self,
        sig: AgentSignal | None,
        now_ms: int,
        *,
        is_busy: bool = False,
    ) -> tuple[bool, int | None, str | None]:
        """Return `(ready, retry_at_ms, why_not)` for a target worker.

        Matches kernel readiness rules (`assignment.rs` & `docs/recovery.md`):
        - Bootstrap complete: `last_how == "ended"` AND `last_signal.reason == "ended"`.
        - No pending wake, not assigned to another unfinished task, `needs_review` false,
          no active hold, no stuck gate, and not malformed.
        - A previously failed worker needs a fresh successful wake (`ended`/`ended`) before
          it can become a target again, even after its cooldown has elapsed.
        """
        if is_busy:
            return False, None, "worker_has_concurrent_task"
        if sig is None:
            return False, None, "missing_inspect"
        if sig.malformed:
            return False, None, "malformed_inspect"
        if sig.stuck_gates:
            return False, None, "stuck_gate"
        if sig.needs_review:
            return False, None, "needs_review"
        if sig.pending_wake:
            return False, None, "pending_wake"
        if sig.held is not None:
            retry_at = sig.held_retry_at if sig.held_retry_at is not None and sig.held_retry_at > now_ms else None
            return False, retry_at, "held"
        if sig.last_how == "capped" or (sig.has_signal and sig.reason == "capped"):
            return False, None, "capped"
        if sig.has_signal and sig.reason in ("policy_refusal", "authentication_required", "unknown", "open"):
            return False, None, sig.reason
        if sig.has_signal and sig.reason == "rate_limited":
            retry_at = sig.retry_at_ms if sig.retry_at_ms is not None and sig.retry_at_ms > now_ms else None
            return False, retry_at, "rate_limited"
        if sig.has_signal and sig.reason == "provider_unavailable":
            retry_at = sig.retry_at_ms if sig.retry_at_ms is not None and sig.retry_at_ms > now_ms else None
            return False, retry_at, "needs_fresh_wake"
        if sig.last_how != "ended" or not sig.has_signal or sig.reason != "ended":
            return False, None, "not_bootstrapped_or_not_ended"
        return True, None, None

    def dispatch_initial(self, task: str, body_str: str, *, _allow_retry: bool = True) -> RecoveryDecision:
        """Issue an initial Contract v1 dispatch if `task` has no assignment yet."""
        validate_task_name(task)
        body_data = validate_assignment_body(body_str)
        now_ms = int(self.clock())
        rows, q_err = query_space_checked(
            self.call, self.space, limit=self.query_limit, max_pages=self.query_max_pages
        )
        if q_err is not None:
            return RecoveryDecision(task=task, decision="blocked", reason="incomplete_or_unreadable_history")
        strat, s_err = self.read_strategy()
        if s_err is not None or strat is None:
            return RecoveryDecision(task=task, decision="blocked", reason="recovery_strategy_unavailable")
        effective = strat.effective
        _, cd_base, cd_max = self._effective_cooldowns(effective)

        view = fold_task(
            rows,
            task=task,
            scheduler_key=self.scheduler_key,
            verifier_keys=self.verifier_keys,
            owner_keys=self.owner_keys,
            cooldown_base_ms=cd_base,
            cooldown_max_ms=cd_max,
        )
        if view.ambiguous:
            # Ambiguous or withdrawn ownership: strictly ZERO side effects (no emits, no timers).
            return RecoveryDecision(
                task=task,
                decision="blocked",
                reason="ambiguous_ownership",
                strategy_revision=strat.revision,
                ignored_stale_count=len(view.ignored_stale),
            )
        if view.current is not None:
            return self.reconcile_task(task, _allow_retry=_allow_retry)
        if view.explicit_stop is not None:
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="explicit_stop_or_hold",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec
        if effective.paused is True:
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="recovery_paused",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        rem, min_req = self._read_budget()
        if rem < min_req or body_data["budget_ceiling"] < min_req:
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="insufficient_budget",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        busy_workers, active_task_count = active_tasks_in_space(
            rows,
            scheduler_key=self.scheduler_key,
            exclude_task=task,
            verifier_keys=self.verifier_keys,
            owner_keys=self.owner_keys,
        )
        par_limit = self._effective_parallelism_limit(effective)
        if par_limit is not None and active_task_count >= par_limit:
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="target_parallelism_reached",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        agents = self._inspect_agents()
        ranked_pool = rank_pool_by_prefer(self.pool, effective.prefer)
        chosen: WorkerSpec | None = None
        chosen_sig: AgentSignal | None = None
        earliest_retry: int | None = None
        needs_fresh_wake = False
        for spec in ranked_pool:
            cd_until = view.worker_cooldowns.get(spec.key, 0)
            if cd_until > now_ms:
                earliest_retry = cd_until if earliest_retry is None else min(earliest_retry, cd_until)
                continue
            spec_sig = agents.get(spec.key)
            ready, retry_at, why_not = self._is_candidate_ready(
                spec_sig, now_ms, is_busy=(spec.key in busy_workers)
            )
            if not ready:
                if retry_at is not None and retry_at > now_ms:
                    earliest_retry = retry_at if earliest_retry is None else min(earliest_retry, retry_at)
                if why_not == "needs_fresh_wake":
                    needs_fresh_wake = True
                continue
            chosen = spec
            chosen_sig = spec_sig
            break

        if chosen is None:
            if earliest_retry is not None and earliest_retry > now_ms:
                timer = self._arm_single_timer(earliest_retry - now_ms)
                dec = RecoveryDecision(
                    task=task,
                    decision="waiting_cooldown",
                    reason="no_worker_ready_now",
                    strategy_revision=strat.revision,
                    timer_ms=timer,
                )
            else:
                reason = "no_ready_worker_needs_fresh_wake" if needs_fresh_wake else "no_eligible_worker"
                dec = RecoveryDecision(
                    task=task,
                    decision="blocked",
                    reason=reason,
                    strategy_revision=strat.revision,
                )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # Exact Contract v1 initial dispatch with opaque strategy_revision — NO other emit options.
        req = {
            "space": self.space,
            "body": body_str,
            "assignment": {
                "task": task,
                "worker": chosen.key,
                "strategy_revision": strat.revision,
            },
        }
        eid, err = self._emit_assignment(req)
        if err in ("conflict", "lost_ack"):
            if _allow_retry:
                return self.dispatch_initial(task, body_str, _allow_retry=False)
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason=f"assignment_{err}",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec
        if err == "paused":
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="recovery_paused",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec
        if err or not eid:
            dec = RecoveryDecision(
                task=task,
                decision="blocked",
                reason="assignment_rejected",
                strategy_revision=strat.revision,
            )
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        timer = self._arm_single_timer(self.search_timeout_ms)
        dec = RecoveryDecision(
            task=task,
            decision="dispatched",
            reason="initial_dispatch",
            assignment_id=eid,
            worker=chosen.key,
            attempt=1,
            pre_dispatch_wake=chosen_sig.wake if chosen_sig else None,
            strategy_revision=strat.revision,
            timer_ms=timer,
            emitted_assignment_id=eid,
        )
        self._emit_hq(view, dec, view.worker_cooldowns)
        return dec

    def reconcile_task(self, task: str, *, _allow_retry: bool = True) -> RecoveryDecision:
        """Reconcile current ownership, hold/stop/review controls, partial claims, and
        strictly gated cross-provider handoff on confirmed `provider_unavailable`."""
        validate_task_name(task)
        now_ms = int(self.clock())
        rows, q_err = query_space_checked(
            self.call, self.space, limit=self.query_limit, max_pages=self.query_max_pages
        )
        if q_err is not None:
            # Fail closed on incomplete pagination or unreadable head — ZERO side effects.
            return RecoveryDecision(task=task, decision="blocked", reason="incomplete_or_unreadable_history")
        strat, s_err = self.read_strategy()
        if s_err is not None or strat is None:
            return RecoveryDecision(task=task, decision="blocked", reason="recovery_strategy_unavailable")
        effective = strat.effective
        transfer_wait_ms, cd_base, cd_max = self._effective_cooldowns(effective)

        view = fold_task(
            rows,
            task=task,
            scheduler_key=self.scheduler_key,
            verifier_keys=self.verifier_keys,
            owner_keys=self.owner_keys,
            cooldown_base_ms=cd_base,
            cooldown_max_ms=cd_max,
        )

        # 0. Ambiguous or withdrawn ownership: strictly ZERO side effects.
        if view.ambiguous:
            return RecoveryDecision(
                task=task,
                decision="blocked",
                reason="ambiguous_ownership",
                strategy_revision=strat.revision,
                ignored_stale_count=len(view.ignored_stale),
            )

        if view.current is None:
            return RecoveryDecision(
                task=task,
                decision="unassigned",
                reason="no_assignment",
                strategy_revision=strat.revision,
                ignored_stale_count=len(view.ignored_stale),
            )

        cur = view.current
        open_claims = [
            cname
            for cname in view.claims
            if (cur.id, cname) not in view.verifications
        ]
        preserved_v = len(view.verifications)
        stale_cnt = len(view.ignored_stale)

        def make_dec(
            decision: str,
            reason: str,
            *,
            timer_ms: int | None = None,
            assignment_id: str | None = cur.id,
            worker: str | None = cur.worker,
            attempt: int = cur.attempt,
            previous: str | None = None,
            failed_wake: str | None = None,
            pre_dispatch_wake: str | None = None,
            emitted_id: str | None = None,
        ) -> RecoveryDecision:
            return RecoveryDecision(
                task=task,
                decision=decision,
                reason=reason,
                assignment_id=assignment_id,
                worker=worker,
                attempt=attempt,
                previous_assignment=previous,
                failed_wake=failed_wake,
                pre_dispatch_wake=pre_dispatch_wake,
                strategy_revision=strat.revision,
                timer_ms=timer_ms,
                preserved_verifications=preserved_v,
                open_partial_claims=len(open_claims),
                ignored_stale_count=stale_cnt,
                emitted_assignment_id=emitted_id,
            )

        # 1. Explicit stop/hold precedes ALL other paths (including after restart).
        if view.explicit_stop is not None:
            dec = make_dec("blocked", "explicit_stop_or_hold")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # 2. Already completed (fenced completion result & no open partial claims).
        #    Work already assigned can finish even when recovery assignments are paused.
        if view.completion is not None and not open_claims:
            dec = make_dec("completed", "fenced_result_accepted")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # 3. Inspect current worker signal conservatively.
        agents = self._inspect_agents()
        sig = agents.get(cur.worker)
        cur_spec = self.pool_by_key.get(cur.worker)

        # 4. HOLD / STOP / REVIEW PRECEDENCE (non-overridable; overrides ALL timeout/retry/
        #    degradation/strategy paths at 1s, 61s, 121s, and after restart).
        if sig is not None:
            if sig.stuck_gates:
                dec = make_dec("blocked", "stuck_gate")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.held is not None:
                if sig.held_retry_at is not None and sig.held_retry_at > now_ms:
                    timer = self._arm_single_timer(sig.held_retry_at - now_ms)
                    dec = make_dec("waiting_hold", "agent_held", timer_ms=timer)
                else:
                    dec = make_dec("blocked", "agent_held")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.needs_review:
                dec = make_dec("blocked", "needs_review")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.last_how == "capped" or (sig.has_signal and sig.reason == "capped"):
                dec = make_dec("blocked", "capped")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.has_signal and sig.reason == "policy_refusal":
                dec = make_dec("blocked", "policy_refusal")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.has_signal and sig.reason == "authentication_required":
                dec = make_dec("blocked", "authentication_required")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec
            if sig.has_signal and sig.reason == "rate_limited":
                if sig.retry_at_ms is not None and sig.retry_at_ms > now_ms:
                    timer = self._arm_single_timer(sig.retry_at_ms - now_ms)
                    dec = make_dec("waiting_rate_limit", "rate_limited", timer_ms=timer)
                else:
                    dec = make_dec("blocked", "rate_limited")
                self._emit_hq(view, dec, view.worker_cooldowns)
                return dec

        # 5. Partial work / partial claims protection: NEVER hand off once work started.
        if view.partial_work or open_claims:
            if open_claims:
                dec = make_dec("draining_partial_claims", "partial_claims_in_flight")
            else:
                dec = make_dec("blocked", "partial_work_present")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # 6. Missing inspect data, pre-dispatch startup window, or running session.
        if sig is None or sig.malformed:
            dec = make_dec("blocked", "missing_or_malformed_inspect")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        pre_wake = view.pre_dispatch_wakes.get(cur.id)
        unchanged_pre_wake = pre_wake is not None and sig.wake == pre_wake
        is_open_session = (not sig.has_signal) or (sig.reason == "open") or (sig.last_how is None and sig.reason == "open")

        if unchanged_pre_wake or is_open_session:
            deadline = cur.at_ms + self.search_timeout_ms
            if now_ms < deadline:
                timer = self._arm_single_timer(deadline - now_ms)
                reason = "waiting_worker_startup" if unchanged_pre_wake else "in_flight"
                dec = make_dec("running", reason, timer_ms=timer)
            else:
                # Ambiguous silence / timeout NEVER triggers cross-provider handoff.
                dec = make_dec("blocked", "ambiguous_silence_or_timeout")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        if sig.reason != "provider_unavailable":
            # "ended" does NOT certify completion; "failed", "lost", "unknown" never route.
            reason = "ended_without_result" if sig.reason == "ended" else sig.reason
            dec = make_dec("blocked", reason)
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # 7. Confirmed `provider_unavailable` ONLY: check EVERY strict kernel + policy requirement.
        if sig.source != "provider":
            dec = make_dec("blocked", "provider_unavailable_non_provider_source")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        if sig.last_how != "failed" or not sig.wake:
            dec = make_dec("blocked", "unclosed_or_non_failed_wake")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        if sig.no_work is not True:
            dec = make_dec("blocked", "provider_unavailable_with_possible_work")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        if sig.wake in view.used_failed_wakes:
            dec = make_dec("blocked", "stale_failed_wake")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # Paused blocks new assignments including handoffs.
        if effective.paused is True:
            dec = make_dec("blocked", "recovery_paused")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # Kernel rejects handoff while the failed session's retry_at_ms window is still active.
        if sig.retry_at_ms is not None and sig.retry_at_ms > now_ms:
            timer = self._arm_single_timer(sig.retry_at_ms - now_ms)
            dec = make_dec("waiting_retry_window", "provider_retry_at_pending", timer_ms=timer)
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        if cur_spec is None:
            dec = make_dec("blocked", "current_worker_not_in_approved_pool")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # Check attempt cap (counting initial dispatch) & remaining budget BEFORE waiting/selecting.
        attempt_cap = self._effective_attempt_cap(task, effective)
        if cur.attempt >= attempt_cap:
            dec = make_dec("blocked", "handoff_budget_exhausted")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        rem, min_req = self._read_budget()
        if rem < min_req or cur.body_data["budget_ceiling"] < min_req:
            dec = make_dec("blocked", "insufficient_budget")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec

        # Honor strategy cooldown_ms: minimum wait after the failed wake closes before handoff.
        if transfer_wait_ms > 0:
            if sig.closed_at_ms is not None:
                wait_until = sig.closed_at_ms + transfer_wait_ms
            else:
                wait_until = max(cur.at_ms + transfer_wait_ms, view.wake_cooldowns.get(sig.wake, 0))
            if wait_until > now_ms:
                timer = self._arm_single_timer(wait_until - now_ms)
                dec = make_dec("waiting_cooldown", "recovery_cooldown_pending", timer_ms=timer)
                self._emit_hq(view, dec, view.worker_cooldowns, {sig.wake: wait_until})
                return dec

        # Compute bounded cooldown for the failed current worker (honoring retry_at_ms).
        cooldowns = dict(view.worker_cooldowns)
        prior_cnt = view.worker_outage_counts.get(cur.worker, 0) + 1
        backoff = min(cd_max, cd_base * (2 ** min(prior_cnt - 1, 6)))
        cur_cd = now_ms + backoff
        if sig.retry_at_ms is not None:
            cur_cd = max(cur_cd, min(now_ms + cd_max, sig.retry_at_ms))
        cooldowns[cur.worker] = max(cooldowns.get(cur.worker, 0), cur_cd)

        busy_workers = active_workers_in_space(
            rows,
            scheduler_key=self.scheduler_key,
            exclude_task=task,
            verifier_keys=self.verifier_keys,
            owner_keys=self.owner_keys,
        )

        # Find highest-priority eligible approved distinct body (ranked by `effective.prefer`)
        # with IDENTICAL permissions, data_policy, execution habitat/sealed/writes, and grants.
        ranked_pool = rank_pool_by_prefer(self.pool, effective.prefer)
        candidate: WorkerSpec | None = None
        candidate_sig: AgentSignal | None = None
        earliest_retry: int | None = None
        saw_needs_fresh_wake = False
        for spec in ranked_pool:
            if spec.key == cur_spec.key:
                continue
            if spec.body == cur_spec.body or spec.provider == cur_spec.provider:
                continue
            if spec.permissions != cur_spec.permissions or spec.data_policy != cur_spec.data_policy:
                continue
            spec_sig = agents.get(spec.key)
            if spec_sig is not None and not _execution_and_grants_match(sig, spec_sig):
                continue
            cd_until = cooldowns.get(spec.key, 0)
            if cd_until > now_ms:
                earliest_retry = cd_until if earliest_retry is None else min(earliest_retry, cd_until)
                continue
            ready, retry_at, why_not = self._is_candidate_ready(
                spec_sig, now_ms, is_busy=(spec.key in busy_workers)
            )
            if not ready:
                if retry_at is not None and retry_at > now_ms:
                    earliest_retry = retry_at if earliest_retry is None else min(earliest_retry, retry_at)
                elif why_not == "needs_fresh_wake":
                    saw_needs_fresh_wake = True
                    if spec.key not in cooldowns:
                        c_cd = now_ms + cd_base
                        cooldowns[spec.key] = c_cd
                        earliest_retry = c_cd if earliest_retry is None else min(earliest_retry, c_cd)
                continue
            candidate = spec
            candidate_sig = spec_sig
            break

        if candidate is None:
            if earliest_retry is not None and earliest_retry > now_ms:
                timer = self._arm_single_timer(earliest_retry - now_ms)
                dec = make_dec("waiting_cooldown", "all_eligible_providers_unavailable", timer_ms=timer)
            elif saw_needs_fresh_wake:
                dec = make_dec("blocked", "no_ready_worker_needs_fresh_wake")
            else:
                dec = make_dec("blocked", "no_eligible_distinct_body")
            self._emit_hq(view, dec, cooldowns)
            return dec

        # Exact Contract v1 handoff emit with opaque strategy_revision — NO other options.
        req = {
            "space": self.space,
            "body": cur.body,
            "assignment": {
                "task": task,
                "worker": candidate.key,
                "previous": cur.id,
                "failed_wake": sig.wake,
                "strategy_revision": strat.revision,
            },
        }
        new_id, err = self._emit_assignment(req)
        if err in ("conflict", "lost_ack"):
            if _allow_retry:
                return self.reconcile_task(task, _allow_retry=False)
            dec = make_dec("blocked", f"assignment_{err}")
            self._emit_hq(view, dec, cooldowns)
            return dec
        if err == "cooldown_pending":
            wait_ms = max(MIN_TIMER_MS, transfer_wait_ms)
            wait_until = now_ms + wait_ms
            timer = self._arm_single_timer(wait_ms)
            dec = make_dec("waiting_cooldown", "recovery_cooldown_pending", timer_ms=timer)
            self._emit_hq(view, dec, view.worker_cooldowns, {sig.wake: wait_until})
            return dec
        if err == "paused":
            dec = make_dec("blocked", "recovery_paused")
            self._emit_hq(view, dec, view.worker_cooldowns)
            return dec
        if err or not new_id:
            dec = make_dec("blocked", "assignment_rejected")
            self._emit_hq(view, dec, cooldowns)
            return dec

        timer = self._arm_single_timer(self.search_timeout_ms)
        dec = make_dec(
            "handed_off",
            "provider_unavailable_handoff",
            timer_ms=timer,
            assignment_id=new_id,
            worker=candidate.key,
            attempt=cur.attempt + 1,
            previous=cur.id,
            failed_wake=sig.wake,
            pre_dispatch_wake=candidate_sig.wake if candidate_sig else None,
            emitted_id=new_id,
        )
        self._emit_hq(view, dec, cooldowns)
        return dec
