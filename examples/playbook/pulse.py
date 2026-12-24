"""One local command watch. Project observations, then wake only for actionable work."""

import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import grid
import review

SHA = re.compile("[0-9a-f]{40}")
FUNCTIONAL = {
    "history",
    "tests-that-bite",
    "properties",
    "every-small-input",
    "state-model",
    "order-and-faults",
    "step-back",
}


def parse(body):
    try:
        x = json.loads(body)
        return x if isinstance(x, dict) else {}
    except (ValueError, TypeError, RecursionError):
        return {}


def read(repo):
    rows = {}
    for path in (repo / ".ekip/log").glob("*.jsonl"):
        with path.open() as f:
            for line in f:
                e = json.loads(line)["event"]
                rows.setdefault(e["id"], e)
    undone = {
        parse(e["body"]).get("of")
        for e in rows.values()
        if e["in"] == "kernel" and parse(e["body"]).get("op") == "undo"
    }
    return sorted(
        (e for k, e in rows.items() if k not in undone),
        key=lambda e: (e["at"], e["id"]),
    )


def git(repo, *args):
    return subprocess.check_output(
        ["/usr/bin/git", "--no-replace-objects", "-C", repo, *args],
        text=True,
        errors="replace",
        timeout=8,
        stderr=subprocess.DEVNULL,
    ).strip()


def status(c, label, tone="amber", bucket="needs"):
    c.update(status={"label": label, "tone": tone}, bucket=bucket)


def valid_change(r):
    return (
        review.text(
            r,
            "id",
            "title",
            "area",
            "path",
            "branch",
            "base",
            "revision",
            "test_commit",
            "command",
        )
        and (r.get("stage") == "test" or review.text(r, "test_path"))
        and r["branch"].startswith("qf/")
        and r["path"] in FUNCTIONAL
        and all(SHA.fullmatch(r[k]) for k in ("base", "revision", "test_commit"))
        and (
            (
                r.get("stage") in ("test", "claim")
                and r["test_commit"] == r["revision"]
                and not r.get("fix_commit")
            )
            or (
                r.get("stage") == "repair"
                and r.get("fix_commit") == r["revision"]
                and review.text(r, "parent")
            )
        )
    )


def collect(events, repo):
    """Only the lead's spawn can bind a fresh reviewer to a specific authored change."""
    names, scripts, spaces, agents, running, closed = {}, set(), {}, {}, {}, set()
    changes, rules, by_event, plans, reviews, recovery_decisions = {}, {}, {}, {}, {}, {}
    rows, invalid = [], []
    lead = previous = checkpoint = None
    last_progress = survey = last = 0
    for e in events:
        name, who, eid, stamp = spaces.get(e["in"]), e["by"], e["id"], e["at"][0]
        tags = e.get("tags", [])
        r = parse(e.get("body"))
        kind = r.get("kind")
        if e["in"] == "kernel":
            op = r.get("op")
            if op == "space":
                spaces[eid] = r["name"]
            elif op == "agent" and r.get("script"):
                if isinstance(r.get("key"), str):
                    scripts.add(r["key"])
            elif op == "agent" and not r.get("script"):
                key = r["key"]
                if key in names:
                    continue
                names[key] = r.get("label") or key[:8]
                agents[eid] = key
                if lead is None and r.get("label") == "orchestrator":
                    lead = key
                seed = r.get("seed")
                parts = seed.split("\n", 1)[0].split() if isinstance(seed, str) else []
                if who != lead or len(parts) != 3 or parts[0] != "REVIEW":
                    continue
                c = by_event.get(parts[1])
                if not c or parts[2] != c["revision"] or key in (c["_by"], lead):
                    continue
                old = c.get("validator", {})
                if old and (
                    old["attempt"] >= 2
                    or old["verdict"] != "pending"
                    or old["key"] not in closed
                    or old["key"] in running.values()
                ):
                    continue
                reviews[key] = c
                c["validator"] = {
                    "v": 2,
                    "key": key,
                    "attempt": old.get("attempt", 0) + 1,
                    "agent": names[key],
                    "event": eid,
                    "request": c["_event"],
                    "verdict": "pending",
                    "commit": c["revision"],
                }
                c["validation_event"] = eid
            elif op == "wake" and r.get("agent") in agents:
                running[eid] = agents[r["agent"]]
            elif op == "close" and r.get("wake") in running:
                closed.add(running.pop(r["wake"]))
            continue
        if name == "grid" and "cmd" in tags and r.get("exit_code") == 0:
            prior = parse(r.get("output"))
            if prior.get("playbook") == 2:
                previous, last = prior, stamp
            continue
        if (
            name == "work"
            and "ekip-recovery-decision-v1" in tags
            and kind == "recovery_decision"
            and (who in names or who in scripts)
            and isinstance(r.get("task"), str)
            and r["task"]
        ):
            recovery_decisions[r["task"]] = dict(r, _by=who, _event=eid, _ms=stamp)
            continue
        if who not in names:
            continue
        if name == "work" and who == lead and "mission" in tags and kind == "mission":
            checkpoint = r
        elif name == "grid" and r.get("grid") == 1:
            if kind == "survey" and review.text(r, "revision"):
                survey = stamp
            if (
                kind == "area"
                and review.text(r, "area")
                and isinstance(r.get("signals", []), list)
                and isinstance(r.get("files", []), list)
            ) or (
                kind == "cell"
                and review.text(r, "area", "path", "commit", "evidence")
                and SHA.fullmatch(r["commit"])
                and r.get("result") in ("started", "nothing", "blocked", "skip")
            ):
                rows.append(e)
                if kind == "cell" and r["result"] != "started":
                    last_progress = stamp
        elif name == "map" and "invariant" in tags:
            if not review.text(
                r, "id", "text", "revision", "source"
            ) or not SHA.fullmatch(r["revision"]):
                invalid.append(eid)
                continue
            rules[r["id"]] = dict(r, _by=who, _event=eid, _ms=stamp)
        elif name == "changes" and "change" in tags:
            if (
                not review.text(r, "path")
                or not valid_change(r)
                or (r["id"] in changes and changes[r["id"]]["_by"] != who)
            ):
                invalid.append(eid)
                continue
            if changes.get(r["id"], {}).get("revision") == r["revision"]:
                continue
            c = {
                k: r[k]
                for k in (
                    "id",
                    "title",
                    "area",
                    "path",
                    "stage",
                    "revision",
                    "base",
                    "test_commit",
                    "test_path",
                    "fix_commit",
                    "branch",
                    "invariant",
                    "command",
                    "before",
                    "after",
                    "control",
                    "parent",
                    "undo",
                    "added",
                    "removed",
                )
                if k in r
            }
            c.update(
                _by=who,
                _event=eid,
                _ms=stamp,
                author={"name": names[who], "kind": "agent"},
                repo=repo.name,
            )
            changes[r["id"]] = by_event[eid] = c
            last_progress = stamp
        elif (
            name == "work"
            and who in reviews
            and kind in ("expectation", "validation")
            and kind in tags
        ):
            c = reviews[who]
            v = c["validator"]
            if (
                v["key"] != who
                or v["verdict"] != "pending"
                or r.get("request") != c["_event"]
                or r.get("commit") != c["revision"]
            ):
                continue
            if kind == "expectation":
                fields = ("source", "expected", "alternative", "probe")
                if who not in plans and review.text(r, *fields):
                    plan = dict(event=eid, **{k: r[k] for k in fields})
                    if who in closed:
                        plan["timing"] = (
                            "Retrospective · a prior reviewer session already ended"
                        )
                    v["plan"] = plans[who] = plan
                continue
            verdict = review.assess(r, plans.get(who), repo, c)
            if not verdict:
                invalid.append(eid)
                continue
            v.update(verdict, assignment=v["event"], event=eid)
            c.update(validation_event=eid, _ms=stamp)
            last_progress = stamp
    if not lead:
        raise ValueError("Missing orchestrator")
    # the newest change of each id, and every defect that was confirmed: its author cannot take one
    # away by using its id again. Each waits for its own repair
    for c in by_event.values():
        c["kept"] = (
            changes[c["id"]] is not c
            and c["stage"] == "claim"
            and c.get("validator", {}).get("verdict") == "reproduced"
        )
    return (
        {
            "changes": [
                c for c in by_event.values() if c["kept"] or changes[c["id"]] is c
            ],
            "invariants": list(rules.values()),
            "invalid": invalid,
        },
        rows,
        {
            "lead": lead,
            "active": set(running.values()),
            "closed": closed,
            "previous": previous,
            "checkpoint": checkpoint,
            "progress": last_progress,
            "survey": survey,
            "last": last,
            "recovery": recovery_decisions,
        },
    )


def outcome(c, heads, original, ctx):
    """Return one scheduling decision and an independent HQ summary for this branch."""
    v = c.get("validator")
    head = heads.get(c["branch"])
    if v:
        v.update(
            current_head=head,
            ref_state="missing"
            if not head
            else "current"
            if head == c["revision"]
            else "moved",
        )
    if head != c["revision"] and not c["kept"]:
        status(c, "Recheck revision")
        return "stale"
    if c["stage"] == "repair" and (
        not original
        or original.get("decision") != "fix"
        or original["test_commit"] != c["test_commit"]
        or original["base"] != c["base"]
        or original["command"] != c["command"]
        or original["test_path"] != c["test_path"]
        or (original["area"], original["path"]) != (c["area"], c["path"])
        or original["validator"]["key"] == c["_by"]
        or (v and v["key"] in (original["_by"], original["validator"]["key"]))
    ):
        status(c, "Missing independent red check")
        return "blocked"
    if not v:
        status(c, "Awaiting review", "blue", "checking")
        return "review"
    if v["verdict"] == "pending":
        if v["key"] in ctx["closed"] and v["key"] not in ctx["active"]:
            status(c, "Incomplete review")
            return "review" if v["attempt"] == 1 else "blocked"
        status(c, "Review running", "blue", "checking")
        return "waiting"
    if v["verdict"] in ("blocked", "rejected", "question") or v["plan"].get("timing"):
        status(
            c,
            {
                "blocked": "Review blocked",
                "rejected": "Check failed",
                "question": "Intent unresolved",
            }.get(v["verdict"], "Retrospective review"),
        )
        return "blocked"
    if c["stage"] == "test" and v["verdict"] == "passed":
        status(c, "Check passed", "green")
        return "holds"
    if (
        c["stage"] == "claim"
        and v["verdict"] == "reproduced"
        and v["diagnosis"] == "supported"
    ):
        status(c, "Mismatch reproduced", "red")
        return "fix"
    if (
        c["stage"] == "repair"
        and v["verdict"] == "repaired"
        and v.get("preserved")
        and v["diagnosis"] == "supported"
    ):
        status(c, "Repair replayed", "green")
        return "repaired"
    status(c, "Needs investigation")
    return "blocked"


def project(repo, events, now):
    data, rows, ctx = collect(events, repo)
    main = git(repo, "rev-parse", "refs/heads/main")
    heads = dict(
        line.rsplit(" ", 1)
        for line in git(
            repo,
            "for-each-ref",
            "--format=%(refname:strip=2) %(objectname)",
            "refs/heads/qf/",
        ).splitlines()
    )
    state = grid.reduce_grid(rows, now)
    areas = {a["area"]: a for a in state["areas"]}
    cells = {
        (c["area"], c["path"]): c for c in state["cells"] if c["path"] in FUNCTIONAL
    }
    bases = {}
    for e in rows:
        r = parse(e["body"])
        if r["kind"] == "cell":
            bases[r["area"], r["path"]] = (r["commit"], e["at"][0])
    diffs = {}

    def changed(area, base):
        if main == base:
            return False
        if base not in diffs:
            try:
                diffs[base] = git(
                    repo, "diff", "--name-only", base, main, "--"
                ).splitlines()
            except subprocess.SubprocessError:
                diffs[base] = None
        files = diffs[base]
        return files is None or any(
            grid.glob_regex(g).match(f) for g in areas[area]["files"] for f in files
        )

    for k, (base, stamp) in bases.items():
        if k in cells and changed(k[0], base):
            cells[k].update(state="changed", why="changed")
    for rule in data["invariants"]:
        area = rule.get("area")
        if (
            isinstance(area, str)
            and area in areas
            and rule.get("state") == "holds"
            and changed(area, rule["revision"])
        ):
            rule["state"] = "drifted"
    changes = sorted(data["changes"], key=lambda c: c["stage"] == "repair")
    original = {c["_event"]: c for c in changes if c["stage"] == "claim"}
    proposals = {}
    for c in changes:
        parent = (
            original.get(c.get("parent")) if isinstance(c.get("parent"), str) else None
        )
        result = c["decision"] = outcome(c, heads, parent, ctx)
        key = c["area"], c["path"]
        if key not in cells:
            continue
        if changed(key[0], c["base"]):
            status(c, "Base changed")
            if c.get("validator"):
                c["validator"]["ref_state"] = "moved"
            c["decision"] = "stale"
            if key not in bases or changed(key[0], bases[key][0]):
                cells[key].update(why="changed", state="changed")
            continue
        if c["stage"] == "repair" and parent and result not in ("blocked", "stale"):
            proposals.pop(parent["_event"], None)
        if (
            result == "fix"
            and key in bases
            and bases[key][1] > c["_ms"]
            and cells[key]["state"] == "in hand"
        ):
            continue
        if result in ("review", "fix"):
            proposals[c["_event"]] = {
                "area": key[0],
                "path": key[1],
                "why": result,
                "attempt": c.get("validator", {}).get("attempt", 0) + 1,
                "event": c["_event"],
                "commit": c["revision"],
                "risk": cells[key]["risk"],
            }
        cells[key].update(why=None, state=result, change=c["id"])
    options = list(proposals.values())
    for k, cell in cells.items():
        if cell.get("why"):
            options.append({key: cell[key] for key in ("area", "path", "risk", "why")})
    order = ("review", "fix", "changed", "stalled", "empty")
    options.sort(
        key=lambda c: (
            order.index(c["why"]),
            -c["risk"],
            grid.PATH_ORDER[c["path"]],
            c["area"],
        )
    )
    data.update(source="live", repo=str(repo), sampledAt=now, brokenByDay=None)
    board = {
        "areas": list(areas.values()),
        "cells": list(cells.values()),
        "options": options,
        "head": main,
    }
    if ctx.get("recovery"):
        board["recovery"] = {
            t: {k: v for k, v in d.items() if not k.startswith("_")}
            for t, d in sorted(ctx["recovery"].items())
        }
    return data, board, ctx


def signal(board, ctx, now):
    # A heartbeat, a new checkpoint, and a bigger running count are not work.
    previous = ctx["previous"]
    options = board["options"]
    night = (now // 3600000 - 2) // 24
    key = [board["head"], night, options, ctx["progress"], ctx["survey"]]
    digest = hashlib.sha256(json.dumps(key, sort_keys=True).encode()).hexdigest()[:20]
    cp = ctx["checkpoint"] or {}
    msg = {
        "playbook": 2,
        "head": board["head"],
        "cursor": digest,
        "open": len(options),
        "next": options[:6],
        "reason": "review the map and choose useful work"
        if board["areas"]
        else "survey",
    }
    if not previous:
        return msg
    if ctx["lead"] in ctx["active"]:
        return previous
    if previous.get("cursor") == digest:
        # Never nudge around an opted-in recovery pause, hold, review stop, cooldown, or claim drain.
        held_decisions = {
            "blocked",
            "waiting_hold",
            "waiting_rate_limit",
            "waiting_retry_window",
            "waiting_cooldown",
            "draining_partial_claims",
        }
        if any(
            isinstance(d, dict) and d.get("decision") in held_decisions
            for d in (ctx.get("recovery") or {}).values()
        ):
            return previous
        # A stopped worker or a lost handoff gets one recovery decision per snapshot.
        if (
            not ctx["active"]
            and cp.get("state") not in ("idle", "blocked")
            and (options or not board["areas"])
            and previous.get("reason") != "recover"
            and now - ctx["last"] >= 180000
        ):
            return dict(msg, reason="recover")
        return previous
    if ctx["active"] and (
        not options
        or ctx["progress"] <= ctx["last"]
        and ctx["survey"] <= ctx["last"]
        and previous.get("head") == board["head"]
    ):
        return previous
    return msg


def save(path, value):
    temp = path.with_suffix(".partial")
    temp.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temp.replace(path)


def sync(repo, now):
    cache = repo.parent / "sync.json"
    previous = parse(cache.read_text()) if cache.exists() else {}
    if now - previous.get("at", 0) < 300000:
        return previous

    def invoke(*args):
        return subprocess.check_output(
            ["/usr/bin/git", "-C", repo, "-c", "core.hooksPath=/dev/null", *args],
            text=True,
            timeout=12,
            stdin=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env={
                **os.environ,
                "GIT_TERMINAL_PROMPT": "0",
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            },
        ).strip()

    def clean():
        return invoke("branch", "--show-current") == "main" and not invoke(
            "status", "--porcelain"
        )

    state = "checkout changed, sync paused"
    ref = "refs/remotes/upstream/main"
    try:
        if clean():
            invoke(
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "https://github.com/rig-xyz/ekip.git",
                "refs/heads/main:" + ref,
            )
            if clean():
                invoke("merge", "--ff-only", ref)
                state = (
                    "current"
                    if invoke("rev-parse", "HEAD") == invoke("rev-parse", ref)
                    else "diverged"
                )
    except subprocess.SubprocessError:
        state = "sync unavailable"
    result = {"at": now, "state": state}
    save(cache, result)
    return result


def run(repo, follow=False):
    now = int(time.time() * 1000)
    freshness = sync(repo, now) if follow else {"state": "local"}
    data, board, ctx = project(repo, read(repo), now)
    board["sync"] = freshness
    save(repo.parent / "quality.json", data)
    save(repo.parent / "grid.json", board)
    return signal(board, ctx, now)


if __name__ == "__main__":
    print(
        json.dumps(
            run(Path(sys.argv[1]).resolve(), sys.argv[2:] == ["--follow-ekip"]),
            sort_keys=True,
            separators=(",", ":"),
        )
    )
