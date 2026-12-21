#!/usr/bin/env python3
"""Zero-token Quality Factory script steward, reducer, and mechanical trust checks.

Standard-library only. Works both as:
1. A native sealed ekip script agent (when invoked with no CLI args: reads `opening` JSON on stdin,
   queries the `quality` + gated `claims` spaces via MCP, emits dispatches tagged `@<worker>`,
   re-wakes workers that stopped early while obligations stay open, arms a deadline timer only
   while work is in flight, and goes quiet at 0 tokens when all obligations settle).
2. An offline reducer & CLI (`recurring-fixes`, `owed`).

Mechanical trust invariants (never trusted to agent-typed JSON body fields):
1. Revision-pinned obligations: stale receipts for older revisions settle nothing.
2. Signed identity + kernel body lookup: finder & validator identities come strictly from the
   Ed25519-signed event writer (`event["by"]`), never from JSON body fields. Optional cross-vendor
   checking resolves each writer's body/model from the kernel's `inspect(scope: "agents")` registry.
3. Gated admission + steward-computed repro hash: `claim` and `fix` events must be kernel-admitted
   (`origin == "admitted"` from `ekip gate` running `gate_check.py`), and the steward computes
   `sha256(repro_test)` directly from the admitted claim and fix bytes.
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

TAG = "quality"
FORMAT = 1
DEFAULT_MAX_ATTEMPTS = 4
DEFAULT_DEADLINE_MS = 10_000
DEFAULT_HUMAN_CAP = 5

LOCAL_HOST_RE = re.compile(
    r"^(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\]|(.+\.)?example\.(com|org|net)|.+\.(example|test|invalid|localhost))$",
    re.IGNORECASE,
)
URL_HOST_RE = re.compile(r"\bhttps?://([^\s/\"'`$<>{}\\)\\]+)", re.IGNORECASE)
RISKY_CMD_RE = re.compile(
    r"\|\s*(sudo\s+)?(ba|z|da|k)?sh\b|\b(ba|z)?sh\s+<\(|\beval\b|\bbase64\s+(-d|-D|--decode)\b|\brm\s+-[a-zA-Z]*[rR]|\bsudo\b|\bchmod\s+\+x\b"
)
FIX_SUBJECT_RE = re.compile(
    r"\b(fix(?:es|ed)?|bug|regression|refuse|reject|prevent|guard|saturate|overflow|race|panic|leak|bypass|conflict|recover(?:y|ed)?|stabilize|backoff|stale|error)\b",
    re.IGNORECASE,
)
IGNORED_SENSOR_FILES = ("CHANGELOG.md", "README.md", "Cargo.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock")
IGNORED_SENSOR_PREFIXES = ("docs/",)
ALIAS_RE = re.compile(r"^#?\s*[Ff]?\s*(\d{1,4})$")


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def reconcile_alias(ref: str, ordered_ids: list[str]) -> str | None:
    """Resolve an obligation ID or short prompt alias (`F1`, `f1`, `#1`, `1`) deterministically."""
    cleaned = ref.strip()
    if cleaned in ordered_ids:
        return cleaned
    m = ALIAS_RE.match(cleaned)
    if m:
        idx = int(m.group(1)) - 1
        if 0 <= idx < len(ordered_ids):
            return ordered_ids[idx]
    return None


def verify_evidence_span(repo_root: str | Path, rel_path: str, line: int, end_line: int, excerpt: str) -> str | None:
    """Verify a cited source excerpt exists verbatim at `rel_path:line..=end_line` inside `repo_root`."""
    root = Path(repo_root).resolve()
    target = (root / rel_path).resolve()
    try:
        target.relative_to(root)
    except ValueError:
        return "cited file escapes repository root"
    if not target.is_file():
        return f"cited file does not exist: {rel_path}"
    lines = target.read_text(encoding="utf-8", errors="replace").splitlines()
    if line < 1 or end_line < line or end_line > len(lines) or (end_line - line) > 160:
        return f"invalid line range {line}..={end_line} (file has {len(lines)} lines)"
    block = "\n".join(lines[line - 1 : end_line])
    needle = excerpt.strip()
    if not needle or needle not in block:
        return f"cited excerpt does not match {rel_path}:{line}..={end_line}"
    return None


def scan_poc_warnings(script: str) -> list[str]:
    """Scan a model-written PoC script for external hardcoded hosts or destructive shell commands."""
    warnings: list[str] = []
    hosts: list[str] = []
    for match in URL_HOST_RE.finditer(script):
        raw = match.group(1)
        host = raw.rsplit("@", 1)[-1]
        if host.startswith("["):
            host = host.split("]", 1)[0] + "]"
        else:
            host = host.split(":", 1)[0]
        host = host.lower()
        if host and not LOCAL_HOST_RE.match(host) and host not in hosts:
            hosts.append(host[:48])
    if hosts:
        shown = ", ".join(hosts[:4]) + (" and others" if len(hosts) > 4 else "")
        warnings.append(f"PoC contacts external host(s) directly instead of BASE_URL: {shown}")
    if RISKY_CMD_RE.search(script):
        warnings.append("PoC contains risky shell operations (pipe-to-shell, eval, sudo, rm -r, chmod +x, or base64 decode)")
    return warnings


def norm_event(row: dict[str, Any]) -> dict[str, Any]:
    e = row.get("event", row)
    body = e.get("body")
    data = None
    if isinstance(body, dict):
        data = body
    elif isinstance(body, str):
        try:
            parsed = json.loads(body)
            if isinstance(parsed, dict) and parsed.get("quality") == FORMAT:
                data = parsed
        except ValueError:
            data = None
    at = e.get("at") or [0, 0]
    ms = at[0] if isinstance(at, list) else int(at or 0)
    return {
        "id": str(e.get("id") or ""),
        "at": ms,
        "by": str(e.get("by") or ""),
        "tags": list(e.get("tags") or []),
        "origin": str(row.get("origin") or e.get("origin") or "internal"),
        "tainted": bool(row.get("tainted", False)),
        "data": data,
    }


def reduce_obligations(
    raw_events: list[dict[str, Any]],
    *,
    max_attempts: int = DEFAULT_MAX_ATTEMPTS,
    human_queue_cap: int = DEFAULT_HUMAN_CAP,
    require_cross_vendor: bool = False,
    require_gate_admission: bool = True,
    agent_bodies: dict[str, str] | None = None,
    persons: set[str] | None = None,
    deadline_ms: int = DEFAULT_DEADLINE_MS,
    now_ms: int = 0,
) -> dict[str, Any]:
    """Pure reducer over quality-factory + gated-claims events.

    Security & trust model:
    - Obligation openings and human resolutions respect `persons` when supplied (agents cannot
      resolve human queues on a person's behalf).
    - Finder and validator identities come strictly from the kernel-signed `ev["by"]` key.
    - When `require_cross_vendor=True`, vendor/body is resolved strictly from `agent_bodies[key]`
      (populated from the kernel's `inspect(scope: "agents")`), never from JSON body fields.
    - When `require_gate_admission=True` (default), bug `claim` and `fix` events MUST carry
      kernel-stamped `origin == "admitted"` (admitted by `gate_check.py` on a gated space),
      and the steward hashes `repro_test` directly from the admitted event bytes.
    """
    bodies = agent_bodies or {}
    obligations: dict[str, dict[str, Any]] = {}
    ordered_ids: list[str] = []
    stale_receipts: list[dict[str, Any]] = []
    trust_violations: list[dict[str, Any]] = []

    normed = [norm_event(r) for r in raw_events]
    normed.sort(key=lambda e: (e["at"], e["id"]))

    for ev in normed:
        d = ev["data"]
        if not isinstance(d, dict):
            continue
        kind = d.get("kind")
        raw_oid = str(d.get("obligation") or "")
        if not raw_oid:
            continue

        if kind == "obligation":
            if persons is not None and ev["origin"] != "person" and ev["by"] not in persons:
                trust_violations.append({"obligation": raw_oid, "why": "non-person attempted to open obligation"})
                continue
            rev = str(d.get("revision") or "")
            existing = obligations.get(raw_oid)
            if existing is None or existing["revision"] != rev:
                if raw_oid not in ordered_ids:
                    ordered_ids.append(raw_oid)
                obligations[raw_oid] = {
                    "id": raw_oid,
                    "target": str(d.get("target") or ""),
                    "revision": rev,
                    "topology": str(d.get("topology") or "solo-plus-validator"),
                    "state": "open",
                    "opened_at": ev["at"],
                    "updated_at": ev["at"],
                    "attempts": {"search": 0, "validate": 0, "fix": 0},
                    "in_flight": None,
                    "finder_by": None,
                    "claim": None,
                    "validation": None,
                    "fix": None,
                    "human_resolved": False,
                    "repro_sha256": None,
                    "prose_deleted": 0,
                    "notes": [],
                }
            continue

        oid = reconcile_alias(raw_oid, ordered_ids) or raw_oid
        ob = obligations.get(oid)
        if ob is None:
            continue

        receipt_rev = d.get("revision")
        if receipt_rev is not None and str(receipt_rev) != ob["revision"]:
            stale_receipts.append({"obligation": oid, "kind": kind, "got": receipt_rev, "expected": ob["revision"]})
            continue

        ob["updated_at"] = max(ob["updated_at"], ev["at"])

        if kind == "dispatch":
            stage = str(d.get("stage") or "search")
            attempt = int(d.get("attempt") or (ob["attempts"].get(stage, 0) + 1))
            ob["attempts"][stage] = max(ob["attempts"].get(stage, 0), attempt)
            ob["in_flight"] = {"stage": stage, "attempt": attempt, "at": ev["at"], "worker": d.get("worker")}

        elif kind == "worker_stopped":
            # An agent ending unarmed early does NOT settle an open obligation.
            ob["in_flight"] = None
            ob["notes"].append(f"worker {ev['by'][:12]} stopped early at {ev['at']}")

        elif kind == "claim":
            if ob["state"] not in ("open", "refuted"):
                continue
            if d.get("outcome") == "clean":
                ob["in_flight"] = None
                ob["state"] = "clean"
                ob["claim"] = d
                ob["finder_by"] = ev["by"]
                continue
            if require_gate_admission and ev["origin"] != "admitted":
                trust_violations.append({"obligation": oid, "why": f"claim not admitted by kernel gate (origin={ev['origin']})"})
                continue
            repro_test = d.get("repro_test")
            if not isinstance(repro_test, str) or not repro_test.strip():
                trust_violations.append({"obligation": oid, "why": "claim missing inline repro_test bytes"})
                continue
            ob["in_flight"] = None
            ob["claim"] = d
            ob["finder_by"] = ev["by"]  # Strictly Ed25519-signed writer key!
            ob["repro_sha256"] = sha256_text(repro_test)  # Computed by steward itself!
            ob["state"] = "awaiting_validation"

        elif kind == "validation":
            if ob["state"] != "awaiting_validation" or not ob["claim"]:
                continue
            finder_key = ob["finder_by"] or ""
            validator_key = ev["by"]  # Strictly Ed25519-signed writer key, NEVER body["validator"]!
            if not validator_key or validator_key == finder_key:
                trust_violations.append({"obligation": oid, "why": "self-validation refused: signed writer matches claim finder"})
                continue
            if require_cross_vendor:
                f_body = bodies.get(finder_key, "")
                v_body = bodies.get(validator_key, "")
                if not f_body or not v_body or f_body == v_body:
                    trust_violations.append(
                        {"obligation": oid, "why": f"cross-vendor validation required (finder body={f_body!r}, validator body={v_body!r})"}
                    )
                    continue
            verdict = str(d.get("verdict") or "")
            if verdict == "confirmed" and not d.get("control_checked", False):
                trust_violations.append({"obligation": oid, "why": "confirmed verdict missing control_checked"})
                continue
            ob["in_flight"] = None
            ob["validation"] = {**d, "validator_by": validator_key}
            if verdict == "confirmed":
                ob["state"] = "confirmed"
            elif verdict == "spec_ambiguity":
                ob["state"] = "spec_ambiguity"
            elif verdict in ("refuted", "not_reproduced"):
                ob["state"] = "refuted"
            else:
                trust_violations.append({"obligation": oid, "why": f"unknown validation verdict: {verdict}"})

        elif kind == "fix":
            if ob["state"] != "confirmed":
                continue
            if require_gate_admission and ev["origin"] != "admitted":
                trust_violations.append({"obligation": oid, "why": f"fix not admitted by kernel gate (origin={ev['origin']})"})
                ob["in_flight"] = None
                continue
            repro_test_after = d.get("repro_test")
            if not isinstance(repro_test_after, str) or not repro_test_after.strip():
                trust_violations.append({"obligation": oid, "why": "fix missing inline repro_test bytes"})
                ob["in_flight"] = None
                continue
            after_hash = sha256_text(repro_test_after)
            if after_hash != ob["repro_sha256"]:
                trust_violations.append(
                    {
                        "obligation": oid,
                        "why": f"Vault TCB failure: repro_test bytes changed ({ob['repro_sha256'][:12]} -> {after_hash[:12]})",
                    }
                )
                ob["in_flight"] = None
                continue
            ob["in_flight"] = None
            ob["fix"] = {**d, "fixer_by": ev["by"]}
            ob["prose_deleted"] = int(d.get("prose_deleted") or 0)
            ob["state"] = "prevented"

        elif kind == "human_resolve":
            if persons is not None and ev["origin"] != "person" and ev["by"] not in persons:
                trust_violations.append({"obligation": oid, "why": "non-person attempted human_resolve"})
                continue
            ob["human_resolved"] = True
            ob["in_flight"] = None
            if d.get("resolution") == "cancelled":
                ob["state"] = "cancelled"

    for ob in obligations.values():
        inf = ob["in_flight"]
        if inf and now_ms > 0 and (now_ms - int(inf["at"])) >= deadline_ms:
            ob["in_flight"] = None
            ob["notes"].append(f"stage {inf['stage']} attempt {inf['attempt']} timed out")
        stage = next_stage_for(ob)
        if stage and ob["in_flight"] is None and ob["attempts"].get(stage, 0) >= max_attempts:
            ob["state"] = "exhausted"

    human_pending = [
        ob["id"]
        for ob in obligations.values()
        if ob["state"] in ("prevented", "spec_ambiguity") and not ob["human_resolved"]
    ]
    backpressure = len(human_pending) >= human_queue_cap

    return {
        "obligations": obligations,
        "order": ordered_ids,
        "stale_receipts": stale_receipts,
        "trust_violations": trust_violations,
        "human_pending": human_pending,
        "human_queue_cap": human_queue_cap,
        "backpressure": backpressure,
    }


def next_stage_for(ob: dict[str, Any]) -> str | None:
    if ob["state"] == "open":
        return "search"
    if ob["state"] == "awaiting_validation":
        return "validate"
    if ob["state"] == "confirmed":
        return "fix"
    return None


def plan_dispatches(
    state: dict[str, Any],
    *,
    max_concurrent: int = 4,
    workers: dict[str, str] | None = None,
) -> list[dict[str, Any]]:
    """Compute idempotent next dispatches without duplicating in-flight or terminal work."""
    obligations = state["obligations"]
    currently_running = sum(1 for ob in obligations.values() if ob["in_flight"] is not None)
    slots = max(0, max_concurrent - currently_running)
    if slots == 0:
        return []

    role_map = workers or {}
    priority = {"fix": 0, "validate": 1, "search": 2}
    candidates: list[tuple[int, int, dict[str, Any], str]] = []
    for ob in obligations.values():
        if ob["in_flight"] is not None:
            continue
        stage = next_stage_for(ob)
        if not stage:
            continue
        if stage == "search" and state["backpressure"]:
            continue
        candidates.append((priority[stage], ob["opened_at"], ob, stage))

    candidates.sort(key=lambda item: (item[0], item[1], item[2]["id"]))
    planned: list[dict[str, Any]] = []
    for _, _, ob, stage in candidates[:slots]:
        next_attempt = ob["attempts"].get(stage, 0) + 1
        worker_key = role_map.get(stage) or role_map.get("default")
        disp: dict[str, Any] = {
            "quality": FORMAT,
            "kind": "dispatch",
            "obligation": ob["id"],
            "revision": ob["revision"],
            "target": ob["target"],
            "stage": stage,
            "attempt": next_attempt,
            "topology": ob["topology"],
        }
        if worker_key:
            disp["worker"] = worker_key
        planned.append(disp)
    return planned


def render_owed_view(state: dict[str, Any]) -> str:
    """Crisp operator view answering in <30s what is owed, running, blocked, or ready for human review."""
    obs = list(state["obligations"].values())
    counts = collections.Counter(ob["state"] for ob in obs)
    running = [ob["id"] for ob in obs if ob["in_flight"] is not None]
    owed = [ob["id"] for ob in obs if next_stage_for(ob) is not None]
    lines = [
        f"Obligations: {len(obs)} total | open={counts['open']} validate={counts['awaiting_validation']} "
        f"confirmed={counts['confirmed']} prevented={counts['prevented']} clean={counts['clean']} "
        f"refuted={counts['refuted']} ambiguity={counts['spec_ambiguity']} exhausted={counts['exhausted']}",
        f"In-flight: {len(running)} | Still owed: {len(owed)} | Human pending: {len(state['human_pending'])}/{state['human_queue_cap']}"
        + (" [BACKPRESSURE ACTIVE]" if state["backpressure"] else ""),
    ]
    if state["trust_violations"]:
        lines.append(f"Trust violations blocked: {len(state['trust_violations'])}")
    if not owed and not running:
        lines.append("Status: QUIET (0 obligations owed — safe to scale to 0 sessions).")
    else:
        for ob in obs:
            st = next_stage_for(ob)
            if st:
                inf = f" [running {ob['in_flight']['stage']}#a{ob['in_flight']['attempt']}]" if ob["in_flight"] else " [WAITING]"
                lines.append(f"  - {ob['id']} ({ob['target']} @ {ob['revision'][:8]}): next={st}{inf}")
    return "\n".join(lines)


def compute_metrics(
    state: dict[str, Any],
    *,
    merged_prs: int,
    loc_changed: int,
    uncached_tokens: int,
    human_triage_minutes: float,
    agent_bodies: dict[str, str] | None = None,
    quiet_ratio: float = 0.0,
    cold_start_tokens_per_session: int = 0,
) -> dict[str, Any]:
    """Compute multi-projection Output x Issues divergence metrics (per PR, per kLOC, per 1M tokens)."""
    obs = list(state["obligations"].values())
    bodies = agent_bodies or {}
    confirmed = sum(1 for ob in obs if ob["state"] in ("confirmed", "prevented"))
    prevented = sum(1 for ob in obs if ob["state"] == "prevented")
    refuted = sum(1 for ob in obs if ob["state"] == "refuted")
    ambiguities = sum(1 for ob in obs if ob["state"] == "spec_ambiguity")
    prose_deleted = sum(int(ob.get("prose_deleted") or 0) for ob in obs)

    vendors = collections.Counter(
        bodies.get(str(ob.get("finder_by") or ""), "unknown")
        for ob in obs
        if ob["state"] in ("confirmed", "prevented")
    )
    kloc = max(loc_changed / 1000.0, 1e-6)
    mtok = max(uncached_tokens / 1_000_000.0, 1e-6)
    prs = max(merged_prs, 1)

    return {
        "output": {
            "merged_prs": merged_prs,
            "loc_changed": loc_changed,
            "fixes_prevented": prevented,
            "prose_rules_deleted": prose_deleted,
        },
        "issues_projections": {
            "confirmed_total": confirmed,
            "confirmed_per_pr": round(confirmed / prs, 3),
            "confirmed_per_kloc": round(confirmed / kloc, 3),
            "confirmed_per_1m_tokens": round(confirmed / mtok, 3),
            "human_triage_min_per_confirmed": round(human_triage_minutes / max(confirmed, 1), 2),
            "refuted_false_positives": refuted,
            "spec_ambiguities": ambiguities,
        },
        "swarm_levers": {
            "confirmed_by_body": dict(vendors),
            "quiet_time_ratio": round(quiet_ratio, 3),
            "cold_start_tokens_per_session": cold_start_tokens_per_session,
        },
    }


def scan_recurring_fixes(
    repo_root: str | Path,
    *,
    window_days: int = 30,
    threshold: int = 3,
    path_depth: int = 3,
    max_commits: int = 300,
) -> list[dict[str, Any]]:
    """Zero-token sensor: find modules with >= `threshold` fix commits in the recent git window."""
    cmd = [
        "git",
        "-C",
        str(repo_root),
        "log",
        f"-n{max_commits}",
        f"--since={window_days}.days.ago",
        "--pretty=format:===COMMIT===%H|%ct|%s",
        "--name-only",
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"git log failed: {res.stderr.strip()}")

    buckets: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)
    cur_sha = ""
    cur_subject = ""
    cur_is_fix = False
    cur_seen_modules: set[str] = set()

    def flush_commit() -> None:
        if not cur_is_fix:
            return
        for mod in sorted(cur_seen_modules):
            buckets[mod].append({"sha": cur_sha[:10], "subject": cur_subject})

    for raw_line in res.stdout.splitlines():
        line = raw_line.strip()
        if line.startswith("===COMMIT==="):
            flush_commit()
            payload = line[len("===COMMIT===") :]
            parts = payload.split("|", 2)
            cur_sha = parts[0] if len(parts) > 0 else ""
            cur_subject = parts[2] if len(parts) > 2 else ""
            cur_is_fix = bool(FIX_SUBJECT_RE.search(cur_subject))
            cur_seen_modules = set()
        elif line and cur_is_fix:
            base = line.rsplit("/", 1)[-1]
            if (
                line in IGNORED_SENSOR_FILES
                or line.startswith(IGNORED_SENSOR_PREFIXES)
                or line.endswith(".md")
                or "/tests/" in f"/{line}"
                or base.startswith("test_")
                or base.endswith("_test.go")
            ):
                continue
            parts = line.split("/")
            mod = "/".join(parts[: min(path_depth, len(parts))])
            cur_seen_modules.add(mod)
    flush_commit()

    hits = [
        {"module": mod, "fix_count": len(commits), "commits": commits}
        for mod, commits in buckets.items()
        if len(commits) >= threshold
    ]
    hits.sort(key=lambda item: (-item["fix_count"], item["module"]))
    return hits


# ---------------------------------------------------------------------------------------------
# Live ekip native script agent (runs sealed, 0 model tokens, MCP over HTTP)


def _mcp_caller(mcp: dict[str, Any]):
    def call(tool: str, arguments: dict[str, Any]) -> Any:
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        headers = {
            "Authorization": "Bearer " + mcp["token"],
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        req = urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers)
        with urllib.request.urlopen(req, timeout=20) as answer:
            raw = json.load(answer)
        content = raw.get("result", {}).get("content", [])
        if raw.get("result", {}).get("isError"):
            raise RuntimeError(f"{tool} refused: {content[0].get('text') if content else raw}")
        if content and isinstance(content[0].get("text"), str):
            try:
                return json.loads(content[0]["text"])
            except ValueError:
                return content[0]["text"]
        return raw

    return call


def _read_space(call, space: str, limit: int = 500, pages: int = 200) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    cursor = ""
    for _ in range(pages):
        page = call("query", {"filter": {"in": [space]}, "cursor": cursor, "limit": limit})
        batch = page.get("events", [])
        rows.extend(batch)
        cursor = page.get("cursor", cursor)
        if len(batch) < limit:
            break
    return rows


def _agent_bodies_map(call) -> dict[str, str]:
    try:
        info = call("inspect", {"scope": "agents"})
    except (OSError, ValueError, RuntimeError):
        return {}
    out: dict[str, str] = {}
    for row in info.get("agents", []) if isinstance(info, dict) else []:
        key = row.get("key")
        body = row.get("body")
        if isinstance(key, str) and isinstance(body, str):
            out[key] = body
    return out


def steward_wake(opening: dict[str, Any]) -> None:
    """One wake of the zero-token quality steward inside an ekip swarm."""
    call = _mcp_caller(opening["mcp"])
    seed = json.loads(opening["digest"]["seed"]["body"])
    quality_space = seed["quality"]
    claims_space = seed.get("claims")
    max_attempts = int(seed.get("max_attempts", DEFAULT_MAX_ATTEMPTS))
    deadline_ms = int(seed.get("deadline_ms", DEFAULT_DEADLINE_MS))
    human_cap = int(seed.get("human_queue_cap", DEFAULT_HUMAN_CAP))
    require_cross_vendor = bool(seed.get("require_cross_vendor", False))
    require_gate_admission = bool(seed.get("require_gate_admission", True))
    persons = set(seed.get("persons") or []) or None
    workers = dict(seed.get("workers") or {})

    rows = _read_space(call, quality_space)
    if claims_space and claims_space != quality_space:
        rows.extend(_read_space(call, claims_space))

    now_ms = int(time.time() * 1000)
    agent_bodies = _agent_bodies_map(call)
    state = reduce_obligations(
        rows,
        max_attempts=max_attempts,
        human_queue_cap=human_cap,
        require_cross_vendor=require_cross_vendor,
        require_gate_admission=require_gate_admission,
        agent_bodies=agent_bodies,
        persons=persons,
        deadline_ms=deadline_ms,
        now_ms=now_ms,
    )

    planned = plan_dispatches(state, max_concurrent=int(seed.get("max_concurrent", 4)), workers=workers)
    for disp in planned:
        target_worker = disp.get("worker")
        tags = [TAG, "dispatch", disp["stage"]]
        if target_worker:
            tags.append("@" + target_worker)
        call("emit", {"space": quality_space, "body": json.dumps(disp, sort_keys=True), "refs": [], "tags": tags})

    if planned:
        rows = _read_space(call, quality_space)
        if claims_space and claims_space != quality_space:
            rows.extend(_read_space(call, claims_space))
        now_ms = int(time.time() * 1000)
        state = reduce_obligations(
            rows,
            max_attempts=max_attempts,
            human_queue_cap=human_cap,
            require_cross_vendor=require_cross_vendor,
            require_gate_admission=require_gate_admission,
            agent_bodies=agent_bodies,
            persons=persons,
            deadline_ms=deadline_ms,
            now_ms=now_ms,
        )

    # Arm a deadline timer ONLY while work is in flight; otherwise stay silent at 0 tokens.
    next_deadline: int | None = None
    for ob in state["obligations"].values():
        inf = ob["in_flight"]
        if inf is not None:
            due = int(inf["at"]) + deadline_ms
            next_deadline = due if next_deadline is None else min(next_deadline, due)

    with open("checkpoint.tmp", "w", encoding="utf-8") as f:
        json.dump(
            {
                "at": now_ms,
                "dispatched": len(planned),
                "owed": sum(1 for ob in state["obligations"].values() if next_stage_for(ob) is not None),
                "next_deadline": next_deadline,
            },
            f,
        )
    os.replace("checkpoint.tmp", "checkpoint.json")

    # Ensure this standing steward holds a repeating filter subscription on its spaces so it
    # self-arms cleanly when launched via `ekip up --starter examples/quality` (never going deaf).
    agent_field = opening.get("agent")
    my_key = agent_field if isinstance(agent_field, str) else (agent_field.get("key") if isinstance(agent_field, dict) else None)
    has_repeat = False
    try:
        sched_info = call("inspect", {"scope": "schedules"})
        for row in sched_info.get("schedules", []) if isinstance(sched_info, dict) else []:
            if isinstance(row, dict) and my_key and row.get("key") == my_key and not row.get("stopped"):
                has_repeat = True
                break
    except (OSError, ValueError, RuntimeError):
        pass
    if not has_repeat:
        watch_spaces = [quality_space]
        if claims_space and claims_space not in watch_spaces:
            watch_spaces.append(claims_space)
        call("subscribe", {"filter": {"in": watch_spaces}, "repeat": True})

    if next_deadline is not None:
        wait_ms = max(250, next_deadline - int(time.time() * 1000) + 250)
        call("subscribe", {"timer": wait_ms})


def main(argv: list[str] | None = None) -> int:
    # No CLI args -> native ekip script agent invocation (opening JSON on stdin).
    if argv is None:
        argv = sys.argv[1:]
    if not argv:
        steward_wake(json.load(sys.stdin))
        return 0

    parser = argparse.ArgumentParser(description="Quality Factory 0-token steward & sensors")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_rec = sub.add_parser("recurring-fixes", help="Scan git history for recurring fix clusters")
    p_rec.add_argument("--repo", default=".")
    p_rec.add_argument("--window-days", type=int, default=30)
    p_rec.add_argument("--threshold", type=int, default=3)
    p_rec.add_argument("--depth", type=int, default=3)
    p_rec.add_argument("--max-commits", type=int, default=300)

    p_owed = sub.add_parser("owed", help="Reduce a JSONL file of quality events and print the owed view")
    p_owed.add_argument("events_jsonl")
    p_owed.add_argument("--human-cap", type=int, default=DEFAULT_HUMAN_CAP)
    p_owed.add_argument("--cross-vendor", action="store_true")
    p_owed.add_argument("--no-gate", action="store_true")

    args = parser.parse_args(argv)
    if args.cmd == "recurring-fixes":
        hits = scan_recurring_fixes(
            args.repo,
            window_days=args.window_days,
            threshold=args.threshold,
            path_depth=args.depth,
            max_commits=args.max_commits,
        )
        print(json.dumps(hits, indent=2))
        return 0
    if args.cmd == "owed":
        events = [json.loads(line) for line in Path(args.events_jsonl).read_text().splitlines() if line.strip()]
        st = reduce_obligations(
            events,
            human_queue_cap=args.human_cap,
            require_cross_vendor=args.cross_vendor,
            require_gate_admission=not args.no_gate,
        )
        print(render_owed_view(st))
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
