"""The pulse of the quality team: reads the log, and says when there is something to decide.

The node runs it every 30 seconds in the project's folder, with the id of the team's grid as its
argument, and posts what it prints in the grid when that changed. It calls no model, writes
nothing, and changes nothing in the repository.
"""

import hashlib
import json
import re
import subprocess
import sys
import time
from pathlib import Path

SHA = re.compile("[0-9a-f]{40}")
# each path, and the signal an area must carry for it to apply; dealt in this order
PATHS = {
    "history": None,
    "tests-that-bite": "tests",
    "properties": "pure",
    "every-small-input": "pure",
    "state-model": "state",
    "order-and-faults": "queue",
    "step-back": "hotspot",
}
ORDER = ("review", "fix", "changed", "stalled", "empty")
STARTED_MS = 2 * 60 * 60 * 1000
RECOVER_MS = 3 * 60 * 1000


# --- reading ---------------------------------------------------------------------------------


def parse(body):
    try:
        x = json.loads(body)
        return x if isinstance(x, dict) else {}
    except (ValueError, TypeError, RecursionError):
        return {}


def text(row, *keys):
    return all(isinstance(row.get(k), str) and row[k].strip() for k in keys)


def git(repo, *args):
    return subprocess.check_output(
        ["/usr/bin/git", "--no-replace-objects", "-C", str(repo), *args],
        text=True,
        errors="replace",
        timeout=8,
        stderr=subprocess.DEVNULL,
    ).strip()


def read(repo):
    """What the log holds and nobody undid. An agent that was undone stays: the team was stopped,
    or its lead let it go, and what it had written still stands."""
    rows = {}
    for path in (repo / ".ekip/log").glob("*.jsonl"):
        with path.open() as f:
            for line in f:
                if not line.endswith("\n"):
                    break  # being written now
                e = json.loads(line)["event"]
                rows.setdefault(e["id"], e)
    ops = {k: parse(e["body"]) for k, e in rows.items() if e["in"] == "kernel"}
    undone = {o.get("of") for o in ops.values() if o.get("op") == "undo"}
    kept = (e for k, e in rows.items() if k not in undone or ops.get(k, {}).get("op") == "agent")
    return sorted(kept, key=lambda e: (e["at"], e["id"]))


def main_branch(repo):
    for ref in ("refs/heads/main", "refs/heads/master", "HEAD"):
        try:
            return git(repo, "rev-parse", "--verify", "--quiet", ref)
        except subprocess.SubprocessError:
            pass
    raise SystemExit("quality needs a git repository with at least one commit, and this folder is none")


def glob_regex(glob):
    """`**` crosses folders, `*` and `?` do not. A plain folder name matches everything below."""
    g = glob.strip().removeprefix("./").strip("/")
    if not any(ch in g for ch in "*?"):
        return re.compile("^" + re.escape(g) + "(?:/.*)?$")
    said = {"**/": "(?:.*/)?", "**": ".*", "*": "[^/]*", "?": "[^/]"}
    parts = re.split(r"(\*\*/|\*\*|\*|\?)", g)
    return re.compile("^" + "".join(said.get(p, re.escape(p)) for p in parts) + "$")


# --- one review ------------------------------------------------------------------------------


def preserved(repo, change, path):
    """Is the test the same file in the failing commit and in the repair that follows it?"""
    red, green = change.get("test_commit"), change.get("fix_commit")
    if not all(isinstance(s, str) and SHA.fullmatch(s) for s in (red, green)) or red == green:
        return False
    if not re.fullmatch(r"[a-zA-Z0-9_./-]+", path) or any(p in ("", ".", "..") for p in path.split("/")):
        return False
    try:
        git(repo, "merge-base", "--is-ancestor", red, green)
        blobs = [git(repo, "ls-tree", rev, "--", path) for rev in (red, green)]
        return blobs[0] == blobs[1] and blobs[0].startswith(("100644 blob ", "100755 blob "))
    except (OSError, subprocess.SubprocessError):
        return False


ENUMS = {
    "reproduction": ("reproduced", "passed", "contradicted", "blocked"),
    "intent": ("documented", "inferred", "conflicting", "unknown"),
    "diagnosis": ("supported", "refuted", "unresolved"),
    "repair": ("untested", "verified", "failed", "blocked"),
}


def assess(row, plan, repo, change):
    """The verdict of a reviewer's record, or None when the record is not whole. Git checks which
    commit it is of; what the tests did is the reviewer's word."""
    if not plan or row.get("v") != 2 or row.get("expectation") != plan:
        return None
    if not text(row, "scope", "command", "result", "control", "reason") or row["command"] != change["command"]:
        return None
    if change["stage"] != "test" and row.get("test_path") != change["test_path"]:
        return None
    if any(row.get(k) not in choices for k, choices in ENUMS.items()):
        return None
    count, repro, repair = row.get("tests"), row["reproduction"], row["repair"]
    if type(count) is not int or count < 0 or (not count and repro != "blocked"):
        return None
    open_question = row["intent"] in ("conflicting", "unknown")
    if open_question and not text(row, "question"):
        return None
    if repair in ("verified", "failed"):
        if repro != "reproduced" or not text(row, "test_path", "red", "green"):
            return None
        if not preserved(repo, change, row["test_path"]):
            return "blocked"
    if "blocked" in (repro, repair):
        return "blocked"
    if repair == "failed" or repro == "contradicted":
        return "rejected"
    if open_question:
        return "question"
    if repair == "verified":
        return "repaired" if row["diagnosis"] == "supported" else "blocked"
    if repro == "reproduced":
        return "reproduced" if row["diagnosis"] == "supported" else "blocked"
    return "passed"


# --- from the log to what is known -----------------------------------------------------------


def valid_change(r):
    named = ("id", "title", "area", "path", "branch", "base", "revision", "test_commit", "command")
    if not text(r, *named) or not (r.get("stage") == "test" or text(r, "test_path")):
        return False
    if not r["branch"].startswith("qf/") or r["path"] not in PATHS:
        return False
    if not all(SHA.fullmatch(r[k]) for k in ("base", "revision", "test_commit")):
        return False
    if r.get("stage") in ("test", "claim"):
        return r["test_commit"] == r["revision"] and not r.get("fix_commit")
    return r.get("stage") == "repair" and r.get("fix_commit") == r["revision"] and text(r, "parent")


def valid_grid(r):
    if r.get("kind") == "area":
        return text(r, "area") and all(isinstance(r.get(k, []), list) for k in ("signals", "files"))
    return (
        text(r, "area", "path", "commit", "evidence")
        and SHA.fullmatch(r["commit"])
        and r.get("result") in ("started", "nothing", "blocked", "skip")
    )


def collect(events, repo, grid):
    """Read the team's records in order. Only the lead's own spawn binds a reviewer to a change."""
    spaces = {e["id"]: parse(e["body"])["name"] for e in events if e["in"] == "kernel" and parse(e["body"]).get("op") == "space"}
    prefix = spaces[grid].removesuffix("grid")  # `quality.`: the team's name, before its own spaces
    lead_label = (prefix[:-1] + "-" if prefix else "") + "lead"
    agents, keys, leads, running, closed = {}, set(), set(), {}, set()
    areas, cells, changes, by_event, reviews, unreadable = {}, {}, {}, {}, {}, []
    ctx = {"previous": None, "last": 0, "progress": 0, "survey": 0, "mission": {}}
    for e in events:
        who, eid, stamp, tags = e["by"], e["id"], e["at"][0], e.get("tags", [])
        r = parse(e.get("body"))
        kind = r.get("kind")
        if e["in"] == "kernel":
            op = r.get("op")
            if op == "agent" and r["key"] not in keys:
                key = agents[eid] = r["key"]
                keys.add(key)
                if who not in keys and r.get("label") == lead_label:
                    leads.add(key)  # one after each time the team is added again
                    ctx["lead"] = key
                seed = str(r.get("seed") or "").split("\n", 1)[0].split()
                c = by_event.get(seed[1]) if who in leads and len(seed) == 3 and seed[0] == "REVIEW" else None
                if not c or seed[2] != c["revision"] or key == c["by"]:
                    continue
                old = c.get("review")
                if old and (old["attempt"] >= 2 or old["verdict"] != "pending" or old["key"] not in closed or old["key"] in running.values()):
                    continue
                reviews[key] = c
                c["review"] = {"key": key, "attempt": old["attempt"] + 1 if old else 1, "verdict": "pending", "plan": None, "late": False}
            elif op == "wake" and r.get("agent") in agents:
                running[eid] = agents[r["agent"]]
            elif op == "close" and r.get("wake") in running:
                closed.add(running.pop(r["wake"]))
            continue
        name = spaces.get(e["in"], "")
        name = name[len(prefix):] if name.startswith(prefix) else ""
        if name == "grid" and "cmd" in tags and who not in keys and r.get("exit_code") == 0:
            said = parse(r.get("output"))
            if said.get("pulse") == 1:
                ctx.update(previous=said, last=stamp)
        if who not in keys:
            continue
        if name == "desk" and who in leads and kind == "mission" and "mission" in tags:
            ctx["mission"] = r
        elif name == "grid" and r.get("grid") == 1:
            if kind == "survey" and text(r, "revision"):
                ctx["survey"] = stamp
            elif kind not in ("area", "cell"):
                continue
            elif not valid_grid(r):
                unreadable.append(eid)
            elif kind == "area":
                areas[r["area"]] = r
            else:
                cells[r["area"], r["path"]] = dict(r, at=stamp)
                if r["result"] != "started":
                    ctx["progress"] = stamp
        elif name == "map" and "invariant" in tags:
            if not text(r, "id", "text", "revision", "source") or not SHA.fullmatch(r["revision"]):
                unreadable.append(eid)
        elif name == "changes" and "change" in tags:
            old = changes.get(r.get("id")) if isinstance(r.get("id"), str) else None
            if not valid_change(r) or (old and old["by"] != who):
                unreadable.append(eid)
            elif not old or old["revision"] != r["revision"]:
                changes[r["id"]] = by_event[eid] = dict(r, by=who, event=eid, at=stamp)
                ctx["progress"] = stamp
        elif name == "desk" and who in reviews and kind in ("expectation", "validation") and kind in tags:
            c = reviews[who]
            v = c["review"]
            if v["key"] != who or v["verdict"] != "pending" or r.get("request") != c["event"] or r.get("commit") != c["revision"]:
                continue
            if kind == "expectation":
                if not v["plan"] and text(r, "source", "expected", "alternative", "probe"):
                    v.update(plan=eid, late=who in closed)
                continue
            verdict = assess(r, v["plan"], repo, c)
            if not verdict:
                unreadable.append(eid)
                continue
            v["verdict"] = verdict
            c["at"] = ctx["progress"] = stamp
    if "lead" not in ctx:
        raise SystemExit("the team's lead is not in the log")
    ctx.update(active=set(running.values()), closed=closed, unreadable=unreadable[-3:])
    # the newest change of each id, and every defect that was confirmed: its author cannot take one
    # away by using its id again. Each waits for its own repair
    for c in by_event.values():
        c["kept"] = changes[c["id"]] is not c and c["stage"] == "claim" and (c.get("review") or {}).get("verdict") == "reproduced"
    return areas, cells, [c for c in by_event.values() if c["kept"] or changes[c["id"]] is c], ctx


def outcome(c, heads, original, ctx):
    """Where one proposed change stands."""
    v = c.get("review")
    if heads.get(c["branch"]) != c["revision"] and not c["kept"]:
        return "stale"
    if c["stage"] == "repair":
        # a repair rests on a defect somebody else reproduced, with the same test, on the same base
        same = ("test_commit", "base", "command", "test_path", "area", "path")
        if not original or original.get("decision") != "fix" or any(original[k] != c[k] for k in same):
            return "blocked"
        if original["review"]["key"] == c["by"] or (v and v["key"] in (original["by"], original["review"]["key"])):
            return "blocked"
    if not v:
        return "review"
    if v["verdict"] == "pending":
        if v["key"] in ctx["closed"] and v["key"] not in ctx["active"]:
            return "review" if v["attempt"] == 1 else "blocked"
        return "waiting"
    if v["late"]:
        return "blocked"  # it said what it expected only after it had looked
    return {("test", "passed"): "holds", ("claim", "reproduced"): "fix", ("repair", "repaired"): "repaired"}.get((c["stage"], v["verdict"]), "blocked")


def options(repo, events, now, grid):
    """Everything that could be worked on now, the most pressing first."""
    areas, records, changes, ctx = collect(events, repo, grid)
    head = main_branch(repo)
    listed = git(repo, "for-each-ref", "--format=%(refname:strip=2) %(objectname)", "refs/heads/qf/")
    heads = dict(line.rsplit(" ", 1) for line in listed.splitlines())
    areas = {name: a for name, a in areas.items() if not a.get("gone")}
    diffs = {head: []}

    def changed(area, base):
        if base not in diffs:
            try:
                diffs[base] = git(repo, "diff", "--name-only", base, head, "--").splitlines()
            except subprocess.SubprocessError:
                diffs[base] = None
        files = diffs[base]
        return files is None or any(glob_regex(g).match(f) for g in areas[area].get("files", []) if isinstance(g, str) for f in files)

    cells = {}
    for name, a in areas.items():
        for path, signal in PATHS.items():
            if signal is not None and signal not in a.get("signals", []):
                continue
            r = records.get((name, path))
            if not r:
                why = "empty"
            elif changed(name, r["commit"]):
                why = "changed"
            elif r["result"] == "started":
                why = None if now - r["at"] < STARTED_MS else "stalled"
            else:
                why = None
            cells[name, path] = why
    proposed = {}
    claims = {c["event"]: c for c in changes if c["stage"] == "claim"}
    for c in sorted(changes, key=lambda c: c["stage"] == "repair"):
        parent = claims.get(c.get("parent")) if c["stage"] == "repair" else None
        c["decision"] = outcome(c, heads, parent, ctx)
        key = c["area"], c["path"]
        if key not in cells:
            continue
        r = records.get(key)
        if changed(key[0], c["base"]):
            c["decision"] = "stale"
            if not r or changed(key[0], r["commit"]):
                cells[key] = "changed"
            continue
        if parent and c["decision"] not in ("blocked", "stale"):
            proposed.pop(parent["event"], None)
        # a confirmed defect stays here until a repair of it is under way or the code moved: a
        # later run that found nothing does not close it. While somebody is on it, it waits
        if c["decision"] == "fix" and r and r["at"] > c["at"] and r["result"] == "started" and now - r["at"] < STARTED_MS:
            continue
        if c["decision"] in ("review", "fix"):
            attempt = c["review"]["attempt"] + 1 if c.get("review") else 1
            proposed[c["event"]] = {"area": key[0], "path": key[1], "why": c["decision"], "attempt": attempt, "event": c["event"], "commit": c["revision"]}
        cells[key] = None
    out = list(proposed.values()) + [{"area": a, "path": p, "why": why} for (a, p), why in cells.items() if why]
    for o in out:
        risk = areas[o["area"]].get("risk")
        o["risk"] = risk if risk in (1, 2, 3) else 1
    names = list(PATHS)
    out.sort(key=lambda o: (ORDER.index(o["why"]), -o["risk"], names.index(o["path"]), o["area"]))
    return {"areas": areas, "options": out, "head": head, "changes": changes}, ctx


# --- when to speak ---------------------------------------------------------------------------


def signal(board, ctx, now):
    """What to print. The same as last time is silence: the node posts only what changed. A
    heartbeat, a new mission and a bigger running count are not work."""
    previous, found = ctx["previous"], board["options"]
    night = (now // 3600000 - 2) // 24  # 02:00 UTC: one look a day even when nothing moved
    key = [board["head"], night, found, ctx["progress"], ctx["survey"], ctx["unreadable"]]
    cursor = hashlib.sha256(json.dumps(key, sort_keys=True).encode()).hexdigest()[:20]
    reason = "review the map and choose useful work" if board["areas"] else "survey"
    msg = {"pulse": 1, "head": board["head"], "cursor": cursor, "open": len(found), "next": found[:6], "reason": reason}
    if ctx["unreadable"]:
        msg["unreadable"] = ctx["unreadable"]
    if not previous:
        return msg
    if ctx["lead"] in ctx["active"]:
        return previous
    if previous.get("cursor") == cursor:
        # a worker that stopped, or a handoff that was lost, gets one more wake of the lead
        parked = ctx["mission"].get("state") in ("idle", "blocked")
        waiting = found or not board["areas"]
        if not ctx["active"] and not parked and waiting and previous.get("reason") != "recover" and now - ctx["last"] >= RECOVER_MS:
            return dict(msg, reason="recover")
        return previous
    news = ctx["progress"] > ctx["last"] or ctx["survey"] > ctx["last"] or previous.get("head") != board["head"] or ctx["unreadable"] != previous.get("unreadable", [])
    if ctx["active"] and not (found and news):
        return previous
    return msg


def main(repo, grid):
    now = int(time.time() * 1000)
    board, ctx = options(repo, read(repo), now, grid)
    print(json.dumps(signal(board, ctx, now), sort_keys=True, separators=(",", ":")))


if __name__ == "__main__":
    main(Path.cwd(), sys.argv[1])
