#!/usr/bin/env python3
"""The dealer: reads the grid of areas by paths and says which cells to work on next.

Standard library only. It calls no model.

As a script agent inside an ekip swarm (no arguments, the opening on standard input) it reads the
grid space, posts one event tagged `next` when the list of open cells changed, and goes back to
sleep.

By hand, over the output of `ekip query --in grid --limit 100000`:

    ... | python3 grid.py show     the grid as a table
    ... | python3 grid.py next     what it would deal now, as JSON
    ... | python3 grid.py state    every area and cell, as JSON

The records it reads are described in `survey.md` (areas) and `paths/README.md` (cells). The
third kind is the event of a command watch on the repository's log, which tells it which files
changed and so which settled cells to reopen:

    ekip watch --in grid --every 60000 -- /usr/bin/git -C <repo> log -40 --first-parent -m \
        --name-only --format=@%H
"""
from __future__ import annotations

import hashlib
import json
import re
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

FORMAT = 1

# Path, and the signal an area must carry for the path to apply (None: every area). The order is
# the order cells are dealt in when nothing else separates them.
PATHS: list[tuple[str, str | None]] = [
    ("history", None),
    ("advisories", "lockfile"),
    ("tests-that-bite", "tests"),
    ("properties", "pure"),
    ("every-small-input", "pure"),
    ("state-model", "state"),
    ("order-and-faults", "queue"),
    ("permissions", "permissions"),
    ("step-back", "hotspot"),
]
PATH_ORDER = {name: i for i, (name, _) in enumerate(PATHS)}

SETTLING = {"fixed", "holds", "nothing", "blocked", "skip"}
VERDICTS = {"found", "refuted"}
PRIORITY = {"replay": 5, "fix": 4, "changed": 3, "stalled": 2, "empty": 1}

DEFAULT_DEAL = 6
DEFAULT_STARTED_MS = 2 * 60 * 60 * 1000


# ---------------------------------------------------------------------------------------------
# Reading events


def norm_event(row: dict[str, Any]) -> dict[str, Any]:
    e = row.get("event", row) if isinstance(row, dict) else {}
    body = e.get("body")
    data: dict[str, Any] | None = None
    if isinstance(body, dict):
        data = body
    elif isinstance(body, str):
        try:
            parsed = json.loads(body)
            if isinstance(parsed, dict):
                data = parsed
        except ValueError:
            data = None
    at = e.get("at") or 0
    if isinstance(at, list):
        at = at[0] if at else 0
    try:
        ms = int(at)
    except (TypeError, ValueError):
        ms = 0
    return {"id": str(e.get("id") or ""), "at": ms, "by": str(e.get("by") or ""), "data": data}


def glob_regex(glob: str) -> re.Pattern[str]:
    """`**` crosses folders, `*` and `?` do not. A plain folder name matches everything below."""
    g = glob.strip().removeprefix("./").lstrip("/").rstrip("/")
    if not any(ch in g for ch in "*?"):
        return re.compile("^" + re.escape(g) + "(?:/.*)?$")
    out = []
    i = 0
    while i < len(g):
        if g.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif g.startswith("**", i):
            out.append(".*")
            i += 2
        elif g[i] == "*":
            out.append("[^/]*")
            i += 1
        elif g[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(g[i]))
            i += 1
    return re.compile("^" + "".join(out) + "$")


def parse_log(output: str) -> list[tuple[str, list[str]]]:
    """Commits, newest first, each with the files it changed, from `--name-only --format=@%H`."""
    commits: list[tuple[str, list[str]]] = []
    for line in output.splitlines():
        line = line.strip()
        if not line:
            continue
        if line.startswith("@"):
            commits.append((line[1:].split()[0] if line[1:].split() else "", []))
        elif commits:
            commits[-1][1].append(line)
    return [(h, files) for h, files in commits if h]


def _risk(value: Any) -> int:
    try:
        return max(1, min(3, int(value)))
    except (TypeError, ValueError):
        return 1


def is_log_event(data: dict[str, Any] | None) -> bool:
    return bool(data) and "watch" in data and isinstance(data.get("output"), str) and "@" in data["output"]


# ---------------------------------------------------------------------------------------------
# Reducing the grid


def reduce_grid(rows: list[dict[str, Any]], now_ms: int, started_ms: int = DEFAULT_STARTED_MS) -> dict[str, Any]:
    events = sorted((norm_event(r) for r in rows), key=lambda e: (e["at"], e["id"]))

    areas: dict[str, dict[str, Any]] = {}
    cells: dict[tuple[str, str], dict[str, Any]] = {}
    touches: list[tuple[int, list[str] | None]] = []  # (when, files); None means everything
    seen_commits: set[str] | None = None
    last_next: dict[str, Any] | None = None

    for ev in events:
        d = ev["data"]
        if not d:
            continue
        if is_log_event(d):
            commits = parse_log(d["output"])
            hashes = {h for h, _ in commits}
            if seen_commits is not None:
                if hashes and not (hashes & seen_commits):
                    touches.append((ev["at"], None))  # history jumped past the window
                else:
                    files = [f for h, fs in commits if h not in seen_commits for f in fs]
                    if files:
                        touches.append((ev["at"], files))
            seen_commits = hashes if seen_commits is None else (seen_commits | hashes)
            continue
        if d.get("grid") != FORMAT:
            continue
        kind = d.get("kind")
        if kind == "area" and isinstance(d.get("area"), str) and d["area"]:
            areas[d["area"]] = {
                "area": d["area"],
                "files": [f for f in d.get("files") or [] if isinstance(f, str)],
                "risk": _risk(d.get("risk")),
                "signals": [s for s in d.get("signals") or [] if isinstance(s, str)],
                "why": str(d.get("why") or ""),
                "goal": str(d.get("goal") or ""),
                "rules": [r for r in d["rules"] if isinstance(r, str)] if isinstance(d.get("rules"), list) else [],
                "gone": bool(d.get("gone")),
            }
        elif kind == "cell" and isinstance(d.get("area"), str) and isinstance(d.get("path"), str):
            key = (d["area"], d["path"])
            c = cells.setdefault(key, {"claim": None, "confirmed": [], "settled": None, "taken": None, "self_checked": 0})
            rec = {
                "result": str(d.get("result") or ""),
                "at": ev["at"],
                "by": ev["by"],
                "commit": str(d.get("commit") or ""),
                "evidence": str(d.get("evidence") or ""),
                "change": str(d.get("change") or ""),
                "rung": str(d.get("rung") or ""),
            }
            r = rec["result"]
            if r == "started":
                c["taken"] = rec
            elif r == "claimed":
                c["claim"], c["settled"], c["taken"] = rec, None, None
            elif r in VERDICTS:
                # Nobody settles their own claim: a verdict counts only from another writer. With
                # no claim waiting, "refuted" withdraws the confirmed defect that is dealt, by the
                # same rule. Confirmed defects wait in line, each with its finder: the first is
                # dealt until it is fixed or withdrawn, then the next.
                waiting = c["claim"] or (c["confirmed"][0] if c["confirmed"] and r == "refuted" else None)
                if waiting is None:
                    continue
                if rec["by"] == waiting.get("finder", waiting["by"]):
                    c["self_checked"] += 1
                    continue
                if r == "found":
                    c["confirmed"].append({**rec, "finder": waiting["by"]})
                elif c["claim"] is None:
                    c["confirmed"].pop(0)
                # a later claim that is refuted leaves the defects confirmed before it as they were
                c["settled"], c["claim"], c["taken"] = (c["confirmed"] or [rec])[0], None, None
            elif r in SETTLING:
                if c["claim"] is not None or (c["confirmed"] and r != "fixed"):
                    # A claim is closed only by another writer's verdict, and a confirmed defect
                    # only by a fix or by being withdrawn. Any other result, such as a second run
                    # of the path that found nothing, leaves it: otherwise a later "holds" would
                    # silently drop a defect.
                    c["passed_over"] = c.get("passed_over", 0) + 1
                    c["taken"] = None
                    continue
                # a fix closes the one defect that was dealt; another confirmed one is dealt next
                c["confirmed"] = c["confirmed"][1:]
                c["settled"], c["taken"] = (c["confirmed"] or [rec])[0], None
        elif kind == "next":
            last_next = d

    def touched_after(area: dict[str, Any], when: int) -> bool:
        patterns = [glob_regex(g) for g in area["files"]]
        for at, files in touches:
            if at <= when:
                continue
            if files is None:
                return True
            if any(p.match(f) for f in files for p in patterns):
                return True
        return False

    grid: list[dict[str, Any]] = []
    for name in sorted(areas):
        area = areas[name]
        if area["gone"]:
            continue
        for path, signal in PATHS:
            if signal is not None and signal not in area["signals"]:
                continue
            c = cells.get((name, path))
            entry: dict[str, Any] = {"area": name, "path": path, "risk": area["risk"], "state": "", "why": None}
            taken = c["taken"] if c else None
            in_hand = bool(taken) and (now_ms - taken["at"]) < started_ms
            if c is None or (c["claim"] is None and c["settled"] is None and taken is None):
                entry["state"], entry["why"] = "empty", "empty"
            elif in_hand:
                entry["state"] = "in hand"
                entry["until"] = taken["at"] + started_ms
            elif c["claim"] is not None:
                entry["state"], entry["why"] = "claimed", "replay"
                entry["claimed_by"] = c["claim"]["by"]
                entry["evidence"] = c["claim"]["evidence"]
            elif c["settled"] is None:
                entry["state"], entry["why"] = "stalled", "stalled"
            else:
                s = c["settled"]
                entry["state"] = s["result"]
                for k in ("commit", "evidence", "change", "rung"):
                    if s[k]:
                        entry[k] = s[k]
                if s["result"] == "found":
                    entry["why"] = "fix"
                elif s["result"] != "skip" and touched_after(area, s["at"]):
                    entry["why"] = "changed"
            if c and c["self_checked"]:
                entry["self_checked"] = c["self_checked"]
            if c and c.get("passed_over"):
                entry["passed_over"] = c["passed_over"]
            grid.append(entry)

    return {"areas": [a for a in areas.values() if not a["gone"]], "cells": grid, "last_next": last_next}


def deal(state: dict[str, Any], limit: int = DEFAULT_DEAL) -> dict[str, Any]:
    cells = state["cells"]
    open_cells = [c for c in cells if c["why"]]
    open_cells.sort(key=lambda c: (-PRIORITY[c["why"]], -c["risk"], PATH_ORDER[c["path"]], c["area"]))
    dealt = []
    for c in open_cells[: max(0, limit)]:
        item = {"area": c["area"], "path": c["path"], "why": c["why"], "risk": c["risk"]}
        if c["why"] == "replay":
            item["claimed_by"] = c.get("claimed_by", "")
        dealt.append(item)
    in_hand = sum(1 for c in cells if c["state"] == "in hand")
    return {
        "grid": FORMAT,
        "kind": "next",
        "cells": dealt,
        "open": len(open_cells),
        "in_hand": in_hand,
        "settled": len(cells) - len(open_cells) - in_hand,
        "areas": len(state["areas"]),
    }


MARKS = {
    "empty": "o",
    "in hand": "~",
    "claimed": "?",
    "stalled": "o",
    "found": "!",
    "refuted": "r",
    "fixed": "F",
    "holds": "H",
    "nothing": "0",
    "blocked": "x",
    "skip": "s",
}


def render(state: dict[str, Any]) -> str:
    areas = sorted(state["areas"], key=lambda a: (-a["risk"], a["area"]))
    if not areas:
        return "No areas yet: the survey has not written the map.\n"
    by_key = {(c["area"], c["path"]): c for c in state["cells"]}
    width = max(len(a["area"]) for a in areas)
    lines = []
    for i, (path, _) in enumerate(PATHS):
        lines.append(" " * (width + 6) + "| " * i + path)
    for a in areas:
        marks = []
        for path, _ in PATHS:
            c = by_key.get((a["area"], path))
            if c is None:
                marks.append(".")
            else:
                mark = MARKS.get(c["state"], "?")
                marks.append(mark + "*" if c["why"] == "changed" else mark)
        row = "".join(m.ljust(2) for m in marks).rstrip()
        lines.append(f"{a['area'].ljust(width)}  r{a['risk']}  {row}")
    lines.append("")
    lines.append(". does not apply   o open   ~ in hand   ? claimed, needs a replay   ! found, needs a fix")
    lines.append("F fix proposed   H holds   0 nothing   r refuted   x blocked   s skipped   * changed since")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------------------------
# Inside a swarm: one wake of the script agent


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


def _load_recovery():
    here = str(Path(__file__).resolve().parent)
    if here not in sys.path:
        sys.path.insert(0, here)
    import recovery

    return recovery


def _grid_task_name(area: str, path: str) -> str:
    raw = re.sub(r"[^A-Za-z0-9_-]+", "-", f"grid-{area}-{path}").strip("-")
    if not raw:
        raw = "grid-cell"
    if len(raw) <= 64:
        return raw
    digest = hashlib.sha256(f"{area}:{path}".encode("utf-8")).hexdigest()[:8]
    return f"{raw[:55]}-{digest}"


def _approved_recovery_config(seed: Any) -> dict[str, Any] | None:
    """Return opted-in recovery config iff `seed['recovery']` declares a non-empty approved `pool`."""
    if not isinstance(seed, dict):
        return None
    rec = seed.get("recovery")
    if not isinstance(rec, dict):
        return None
    pool = rec.get("pool")
    if not isinstance(pool, list) or not pool:
        return None
    return rec


def _ensure_subscriptions(
    call,
    *,
    me: str | None,
    grid_space: str,
    recovery_space: str | None,
) -> None:
    """Ensure repeating subscriptions are armed ONCE before reading outside content."""
    live_rows: list[dict[str, Any]] = []
    try:
        info = call("inspect", {"scope": "schedules"})
        for row in info.get("schedules", []) if isinstance(info, dict) else []:
            if isinstance(row, dict) and me and row.get("key") == me and not row.get("stopped"):
                live_rows.append(row)
    except (OSError, ValueError, RuntimeError):
        pass

    if recovery_space is None:
        if not live_rows:
            call("subscribe", {"filter": {"in": [grid_space]}, "repeat": True})
        return

    recovery = _load_recovery()
    rec_sub = recovery.coordinator_recovery_subscription(recovery_space)

    if any(isinstance(r.get("filter"), dict) for r in live_rows):
        has_grid = any(
            r.get("filter", {}).get("in") == [grid_space] and not r.get("filter", {}).get("tags")
            for r in live_rows
        )
        has_rec = any(r.get("filter") == rec_sub["filter"] for r in live_rows)
        if not has_grid:
            call("subscribe", {"filter": {"in": [grid_space]}, "repeat": True})
        if not has_rec:
            call("subscribe", rec_sub)
        return

    live_filters = [r for r in live_rows if r.get("has_filter") and r.get("timer_ms") is None]
    if len(live_filters) == 0:
        call("subscribe", {"filter": {"in": [grid_space]}, "repeat": True})
        call("subscribe", rec_sub)
    elif len(live_filters) == 1:
        call("subscribe", rec_sub)


def _reconcile_recovery(
    call,
    *,
    me: str,
    rec_cfg: dict[str, Any],
    next_body: dict[str, Any],
    clock,
) -> list[Any]:
    """Run RecoveryScheduler for opted-in tasks in `rec_cfg['space']` (default `'work'`).

    Uses the real coordinator key (`me`), reads live preferences from kernel
    `query({'recovery': coord_space})` before each decision, passes `strategy_revision`,
    and returns decisions so `wake()` can coalesce timers into at most one subscribe call.
    """
    recovery = _load_recovery()
    coord_space = rec_cfg.get("space") or "work"
    budget_cfg = rec_cfg.get("budget")
    if isinstance(budget_cfg, dict):
        budget_source: Any = budget_cfg
    else:
        min_req = int(rec_cfg.get("min_required_budget", 1))
        default_rem = int(rec_cfg.get("default_remaining_budget", 1_000_000_000))
        budget_source = lambda: recovery.read_live_budget(  # noqa: E731
            call, min_required=min_req, default_remaining=default_rem
        )

    sched = recovery.RecoveryScheduler(
        call=call,
        clock=clock,
        space=coord_space,
        scheduler_key=me,
        pool=rec_cfg["pool"],
        budget=budget_source,
        verifier_keys=rec_cfg.get("verifier_keys"),
        owner_keys=rec_cfg.get("owner_keys"),
        hq_space=rec_cfg.get("hq_space") or coord_space,
        search_timeout_ms=int(rec_cfg.get("search_timeout_ms", recovery.DEFAULT_SEARCH_TIMEOUT_MS)),
        cooldown_base_ms=int(rec_cfg.get("cooldown_base_ms", recovery.DEFAULT_COOLDOWN_BASE_MS)),
        cooldown_max_ms=int(rec_cfg.get("cooldown_max_ms", recovery.DEFAULT_COOLDOWN_MAX_MS)),
        min_cooldown_ms=int(rec_cfg.get("min_cooldown_ms", 0)),
        max_attempts=rec_cfg.get("max_attempts"),
        max_attempts_ceiling=rec_cfg.get("max_attempts_ceiling"),
        max_parallelism=rec_cfg.get("max_parallelism"),
        task_limits=rec_cfg.get("task_limits"),
        emit_hq_decisions=bool(rec_cfg.get("emit_hq_decisions", True)),
        arm_timers=False,
    )

    rows, q_err = recovery.query_space_checked(call, coord_space)
    if q_err is not None:
        return []

    decisions: list[Any] = []
    seen_tasks: set[str] = set()

    # 1. Reconcile all existing coordinator-authored assignments first (persists across restarts).
    for task_name in recovery.known_tasks_in_space(rows, scheduler_key=me):
        seen_tasks.add(task_name)
        decisions.append(sched.reconcile_task(task_name))

    # 2. Dispatch newly opted-in explicit tasks (structured config, zero free-text parsing).
    explicit_tasks = rec_cfg.get("tasks")
    if isinstance(explicit_tasks, list):
        for item in explicit_tasks:
            if not isinstance(item, dict):
                continue
            tname = item.get("task")
            raw_body = item.get("body")
            if not isinstance(tname, str) or tname in seen_tasks:
                continue
            if isinstance(raw_body, dict):
                body_str = json.dumps(raw_body, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
            elif isinstance(raw_body, str):
                body_str = raw_body
            else:
                continue
            seen_tasks.add(tname)
            decisions.append(sched.dispatch_initial(tname, body_str))

    # 3. Optionally dispatch dealt grid cells when opted in (default True iff no explicit tasks list).
    from_grid = rec_cfg.get("from_grid", not isinstance(explicit_tasks, list))
    if from_grid and isinstance(next_body.get("cells"), list):
        revision = str(rec_cfg.get("revision") or "HEAD")
        ceiling = int(rec_cfg.get("budget_ceiling", 500_000))
        for cell in next_body["cells"]:
            if not isinstance(cell, dict):
                continue
            area = str(cell.get("area") or "")
            path = str(cell.get("path") or "")
            if not area or not path:
                continue
            tname = _grid_task_name(area, path)
            if tname in seen_tasks:
                continue
            body_str = recovery.encode_assignment_body(
                revision=revision,
                budget_ceiling=ceiling,
                inputs={
                    "area": area,
                    "path": path,
                    "why": cell.get("why"),
                    "risk": cell.get("risk"),
                },
                checkpoints=[],
            )
            seen_tasks.add(tname)
            decisions.append(sched.dispatch_initial(tname, body_str))

    return decisions


def wake(opening: dict[str, Any], *, call=None, clock=None) -> list[Any]:
    call = _mcp_caller(opening["mcp"]) if call is None else call
    clock = (lambda: int(time.time() * 1000)) if clock is None else clock
    seed = json.loads(opening["digest"]["seed"]["body"])
    space = seed["grid"]
    limit = int(seed.get("deal", DEFAULT_DEAL))
    started_ms = int(seed.get("started_ms", DEFAULT_STARTED_MS))

    agent = opening.get("agent")
    me = agent if isinstance(agent, str) else (agent.get("key") if isinstance(agent, dict) else None)
    rec_cfg = _approved_recovery_config(seed)
    recovery_space = (rec_cfg.get("space") or "work") if (rec_cfg is not None and me) else None

    # Stay subscribed to the grid (and, when opted into recovery, once to person-authored
    # ekip-recovery-v1 changes). This comes before any read: the grid holds events from outside
    # (the watch on the repository's log), and a session that has read outside content may no
    # longer set a repeating subscription.
    _ensure_subscriptions(call, me=me, grid_space=space, recovery_space=recovery_space)

    now_ms = int(clock())
    state = reduce_grid(_read_space(call, space), now_ms, started_ms)
    body = deal(state, limit)
    if state["areas"] and body != state["last_next"]:
        call("emit", {"space": space, "body": json.dumps(body, sort_keys=True), "refs": [], "tags": ["grid", "next"]})

    timers: list[int] = []
    # A taken cell that nobody finishes is dealt again: wake when the oldest one runs out.
    untils = [c["until"] for c in state["cells"] if c["state"] == "in hand"]
    if untils:
        timers.append(max(1000, min(untils) - int(clock()) + 1000))

    decisions: list[Any] = []
    if rec_cfg is not None and me:
        decisions = _reconcile_recovery(call, me=me, rec_cfg=rec_cfg, next_body=body, clock=clock)
        for dec in decisions:
            if getattr(dec, "timer_ms", None) is not None:
                timers.append(max(1000, int(dec.timer_ms)))

    if timers:
        call("subscribe", {"timer": max(1000, min(timers))})

    return decisions


def read_rows(stream) -> list[dict[str, Any]]:
    rows = []
    for line in stream:
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict) and ("event" in row or "body" in row):
            rows.append(row)
    return rows


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if not argv:
        wake(json.load(sys.stdin))
        return 0
    if argv[0] not in ("show", "next", "state"):
        sys.stderr.write("usage: grid.py [show|next|state] < events.jsonl\n")
        return 2
    state = reduce_grid(read_rows(sys.stdin), int(time.time() * 1000))
    if argv[0] == "show":
        sys.stdout.write(render(state))
    elif argv[0] == "next":
        limit = int(argv[1]) if len(argv) > 1 else DEFAULT_DEAL
        sys.stdout.write(json.dumps(deal(state, limit), indent=2, sort_keys=True) + "\n")
    else:
        sys.stdout.write(json.dumps({"areas": state["areas"], "cells": state["cells"]}, indent=2, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
