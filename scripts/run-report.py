#!/usr/bin/env python3
"""The measures of a factory run, read from a swarm's log (docs/ROADMAP.md, "How we know").

Reads the writers' files of a swarm and nothing else, and never writes to them: safe on a copy
or on the folder of a swarm that is running. Standard library only; run it with `python3 -I`.

    python3 -I scripts/run-report.py <swarm folder> [--from T] [--to T] [--request T] [--prs FILE] [--json]

The folder is the project the swarm was started in (it holds .ekip), the .ekip folder itself,
or a folder of writers' files (*.jsonl). T is a local time, such as 2026-12-08T16:52, or a
date. Pull requests are not in the log: save them with

    gh pr list --state all --limit 200 --json number,title,headRefName,author,createdAt,mergedAt,closedAt,state,commits,statusCheckRollup > prs.json

and pass --prs prs.json. This script calls nothing outside.
"""

import argparse
import datetime
import json
import math
import os
import sys

GH_COMMAND = "gh pr list --state all --limit 200 --json number,title,headRefName,author,createdAt,mergedAt,closedAt,state,commits,statusCheckRollup > prs.json"

# events a person's own set-up writes, which are no message of theirs
SETUP_TAGS = {"reference", "example", "script"}
GREEN = {"SUCCESS", "NEUTRAL", "SKIPPED"}


def log_folder(folder):
    for candidate in (os.path.join(folder, ".ekip", "log"), os.path.join(folder, "log"), folder):
        if os.path.isdir(candidate) and any(name.endswith(".jsonl") for name in os.listdir(candidate)):
            return candidate
    raise SystemExit(f"no writers' files (*.jsonl) in {folder}, its .ekip/log or its log")


def read_events(folder):
    """Every event of every writer's file, and how many lines could not be read."""
    events, unread = [], 0
    for name in sorted(os.listdir(folder)):
        if not name.endswith(".jsonl"):
            continue
        with open(os.path.join(folder, name), "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    event = json.loads(line)["event"]
                    event["_ms"] = int(event["at"][0])
                    events.append(event)
                except (ValueError, KeyError, TypeError, IndexError):
                    unread += 1
    events.sort(key=lambda e: (e["_ms"], e["id"]))
    return events, unread


def op_of(event):
    if event.get("in") != "kernel":
        return None
    try:
        op = json.loads(event.get("body") or "")
    except ValueError:
        return None
    return op if isinstance(op, dict) and "op" in op else None


def local_ms(text, end=False):
    """A local time, or a date, as milliseconds since the epoch. As the end of a window, a time
    given to the minute holds the whole of that minute, and a date the whole of that day."""
    try:
        when = datetime.datetime.fromisoformat(text)
    except ValueError:
        raise SystemExit(f"not a time: {text} (use 2026-12-08T16:52, or a date)")
    if when.tzinfo is None:
        when = when.astimezone()
    ms = int(when.timestamp() * 1000)
    if end and len(text) == 10:
        ms += 86_400_000 - 1
    elif end and len(text) == 16:
        ms += 60_000 - 1
    return ms


def iso_ms(text):
    if not text:
        return None
    return int(datetime.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp() * 1000)


def shown_time(ms):
    return datetime.datetime.fromtimestamp(ms / 1000).astimezone().strftime("%Y-%m-%d %H:%M")


def span(ms):
    if ms is None:
        return "never"
    minutes = round(ms / 60000)
    return f"{minutes // 60} h {minutes % 60:02d} min" if minutes >= 60 else f"{minutes} min"


def percentile(values, share):
    """Nearest rank: the smallest value with at least `share` of them at or below it."""
    if not values:
        return None
    ordered = sorted(values)
    return ordered[max(0, math.ceil(share * len(ordered)) - 1)]


def median(values):
    if not values:
        return None
    ordered = sorted(values)
    middle = len(ordered) // 2
    return ordered[middle] if len(ordered) % 2 else (ordered[middle - 1] + ordered[middle]) / 2


def session_tokens(close):
    """Tokens of one session, cached tokens among them, and where the count comes from.

    The model proxy's count when it counted the session (sealed bodies), else what the
    harness reported."""
    metered = close.get("metered") or {}
    usage = close.get("usage") or {}
    parts = ("input", "output", "cache_read", "cache_write")
    if any(metered.get(p) for p in parts):
        return sum(metered.get(p, 0) for p in parts), metered.get("cache_read", 0), "proxy"
    if usage.get("reported_tokens"):
        return usage["reported_tokens"], usage.get("reported_cached_read", 0), "harness"
    return 0, 0, "none"


def session_cost(close):
    """Millionths of a dollar: the proxy's count at list price, else the harness's report."""
    metered = (close.get("metered") or {}).get("cost")
    if metered:
        return metered, "proxy"
    reported = (close.get("usage") or {}).get("reported_cost")
    if reported:
        return reported, "harness"
    return 0, "none"


def build(events, start, end):
    inside = lambda ms: (start is None or ms >= start) and (end is None or ms <= end)
    persons, spaces, agents, by_key, answered = set(), {}, {}, {}, set()
    wakes, closes, holds, answers, messages = {}, {}, {}, {}, []
    for e in events:
        op = op_of(e)
        if op is None:
            continue
        kind = op["op"]
        if kind == "root":
            persons.add(e["by"])
        elif kind == "person":
            persons.add(op.get("key"))
        elif kind == "space":
            spaces[e["id"]] = op.get("name")
        elif kind == "agent":
            agents[e["id"]] = {"id": e["id"], "key": op.get("key"), "body": op.get("body"), "label": op.get("label"), "by": e["by"], "ms": e["_ms"]}
        elif kind == "key":
            answered.add((op.get("agent"), e["by"]))
        elif kind == "wake":
            wakes[e["id"]] = {"agent": op.get("agent"), "ms": e["_ms"]}
        elif kind == "close":
            closes[op.get("wake")] = dict(op, ms=e["_ms"])
        elif kind == "hold":
            holds[e["id"]] = {"kind": op.get("kind"), "tier": op.get("tier"), "ms": e["_ms"]}
        elif kind == "answer":
            answers[op.get("hold")] = {"say": op.get("say"), "ms": e["_ms"]}
    # a key is named by its first record that it answered, as the kernel names it, else its first
    for a in sorted(agents.values(), key=lambda a: ((a["id"], a["key"]) not in answered, a["ms"])):
        by_key.setdefault(a["key"], a["id"])
    for e in events:
        if e.get("in") != "kernel" and e["by"] in persons and inside(e["_ms"]) and not SETUP_TAGS & set(e.get("tags") or []):
            messages.append({"space": spaces.get(e["in"], e["in"][:12]), "ms": e["_ms"]})

    def name(key):
        if key in persons:
            return "person " + key[:8]
        record = agents.get(by_key.get(key))
        if record:
            return record["label"] or ("agent " + key[:8])
        return key[:8]

    spawned = [a for a in agents.values() if inside(a["ms"])]
    sessions = []
    for wake_id, wake in wakes.items():
        if not inside(wake["ms"]):
            continue
        close = closes.get(wake_id)
        tokens, cached, counted = session_tokens(close or {})
        cost, priced = session_cost(close or {})
        usage = (close or {}).get("usage") or {}
        sessions.append({"agent": wake["agent"], "from": wake["ms"], "to": close["ms"] if close else None, "how": close["how"] if close else "open",
                         "tokens": tokens, "cached": cached, "counted": counted, "cost": cost, "priced": priced,
                         "reported": usage.get("reported_tokens", 0), "reported_cached": usage.get("reported_cached_read", 0), "reported_cost": usage.get("reported_cost", 0)})
    return {"persons": persons, "agents": agents, "spawned": spawned, "sessions": sessions, "holds": holds, "answers": answers, "messages": messages, "name": name}


def idle_minutes(sessions, start, end):
    """Whole minutes of the window in which no session was open."""
    if start is None or end is None or end <= start:
        return None, 0
    spans = sorted((s["from"], s["to"] if s["to"] is not None else end) for s in sessions)
    minutes = (end - start) // 60000
    idle = 0
    for m in range(minutes):
        lo, hi = start + m * 60000, start + (m + 1) * 60000
        if not any(a < hi and b > lo for a, b in spans):
            idle += 1
    return idle, minutes


def report(folder, start, end, prs_file, request_at=None):
    events, unread = read_events(log_folder(folder))
    if not events:
        raise SystemExit("the log holds no event")
    # the window runs from its first event to its last, within what was asked
    within = [e["_ms"] for e in events if (start is None or e["_ms"] >= start) and (end is None or e["_ms"] <= end)]
    if not within:
        raise SystemExit("no event of the log is in that window")
    window_from, window_to = within[0], within[-1]
    d = build(events, start, end)
    name, spawned, sessions = d["name"], d["spawned"], d["sessions"]

    by_body, by_spawner, by_label = {}, {}, {}
    for a in spawned:
        by_body[a["body"]] = by_body.get(a["body"], 0) + 1
        spawner = name(a["by"])
        by_spawner[spawner] = by_spawner.get(spawner, 0) + 1
        label = a["label"] or "(no label)"
        by_label[label] = by_label.get(label, 0) + 1
    largest = max(by_spawner.items(), key=lambda kv: kv[1]) if by_spawner else (None, 0)

    wakes_of = {}
    for s in sessions:
        wakes_of[s["agent"]] = wakes_of.get(s["agent"], 0) + 1
    closed = {}
    for s in sessions:
        closed[s["how"]] = closed.get(s["how"], 0) + 1

    total = sum(s["tokens"] for s in sessions)
    cached = sum(s["cached"] for s in sessions)
    cost = sum(s["cost"] for s in sessions)
    reported = sum(s["reported"] for s in sessions)
    reported_cached = sum(s["reported_cached"] for s in sessions)
    reported_cost = sum(s["reported_cost"] for s in sessions)
    per_agent = {}
    for s in sessions:
        record = d["agents"].get(s["agent"])
        who = name(record["key"]) if record else s["agent"][:8]
        row = per_agent.setdefault(who, {"agent": who, "wakes": 0, "tokens": 0, "cost": 0})
        row["wakes"] += 1
        row["tokens"] += s["tokens"]
        row["cost"] += s["cost"]
    per_agent = sorted(per_agent.values(), key=lambda r: -r["tokens"])
    for row in per_agent:
        row["share"] = row["tokens"] / total if total else 0

    holds = [dict(h, id=k, answer=d["answers"].get(k)) for k, h in d["holds"].items() if (start is None or h["ms"] >= start) and (end is None or h["ms"] <= end)]
    hold_rows = {}
    for h in holds:
        said = h["answer"]["say"] if h["answer"] else "unanswered"
        key = (h["tier"], said)
        hold_rows[key] = hold_rows.get(key, 0) + 1
    asked = [h for h in holds if h["tier"] == "approval"]

    idle, minutes = idle_minutes(sessions, window_from, window_to)
    messages_by_space = {}
    for m in d["messages"]:
        messages_by_space[m["space"]] = messages_by_space.get(m["space"], 0) + 1

    out = {
        "window": {"from": shown_time(window_from), "to": shown_time(window_to), "minutes": minutes},
        "unreadable_lines": unread,
        "agents": {"spawned": len(spawned), "by_body": by_body, "by_spawner": by_spawner, "by_label": by_label,
                   "largest_spawner": largest[0], "largest_spawner_share": largest[1] / len(spawned) if spawned else 0},
        "wakes": {"sessions": len(sessions), "per_agent_median": median(list(wakes_of.values())), "per_agent_p90": percentile(list(wakes_of.values()), 0.9), "closed": closed},
        "tokens": {"total": total, "cached": cached, "cached_share": cached / total if total else 0,
                   "counted_by": {k: sum(1 for s in sessions if s["counted"] == k) for k in ("proxy", "harness", "none")},
                   "harness_reported": reported, "harness_reported_cached_share": reported_cached / reported if reported else 0,
                   "harness_reported_cost_dollars": reported_cost / 1e6,
                   "cost_dollars": cost / 1e6, "per_agent": per_agent},
        "holds": {"asked_of_the_person": len(asked), "all": len(holds), "by_tier_and_answer": [{"tier": t, "answer": a, "count": n} for (t, a), n in sorted(hold_rows.items())]},
        "person_messages": {"total": len(d["messages"]), "by_space": messages_by_space},
        "idle_minutes": idle,
    }
    if prs_file:
        out["pull_requests"] = pull_requests(prs_file, window_from, window_to, d["messages"], len(spawned), request_at=request_at)
    return out


def pull_requests(path, start, end, messages, spawned, request_at=None):
    with open(path, "r", encoding="utf-8") as f:
        prs = json.load(f)
    if request_at is not None:
        request = request_at
        request_from = "from --request"
    elif messages:
        request = messages[0]["ms"]
        request_from = "the person's first message in the window"
    else:
        request = start
        request_from = "the start of the window"
    rows = []
    for pr in prs:
        opened = iso_ms(pr.get("createdAt"))
        if opened is None or opened < start or opened > end:
            continue
        checks = pr.get("statusCheckRollup") or []
        conclusions = [(c.get("conclusion") or c.get("state") or "").upper() for c in checks]
        green = bool(checks) and all(c in GREEN for c in conclusions)
        # a status (no completedAt) has only when it was set; with no time known, none is given
        times = [iso_ms(c.get("completedAt") or c.get("createdAt")) for c in checks]
        green_at = max((t for t in times if t), default=None) if green else None
        rows.append({"number": pr.get("number"), "branch": pr.get("headRefName"), "state": pr.get("state"), "opened": opened, "green_at": green_at,
                     "merged": bool(pr.get("mergedAt")), "commits": len(pr.get("commits") or []), "green": green})
    merged = sum(1 for r in rows if r["merged"])
    first_push = [r for r in rows if r["commits"] == 1 and r["green"]]
    with_checks = [r for r in rows if r["green"] or r["commits"]]
    return {
        "request_at": shown_time(request),
        "request_from": request_from,
        "opened": len(rows),
        "request_to_first_open": span(min((r["opened"] - request for r in rows), default=None)),
        "request_to_open_median": span(median([r["opened"] - request for r in rows])),
        "request_to_green": {str(r["number"]): span(r["green_at"] - request) if r["green_at"] else ("green, at a time not known" if r["green"] else "never") for r in rows},
        "merged": merged,
        "first_push_green_share": len(first_push) / len(with_checks) if with_checks else None,
        "agents_per_merged_change": spawned / merged if merged else None,
    }


def markdown(r):
    lines = [f"# Run report: {r['window']['from']} to {r['window']['to']}", ""]
    if r["unreadable_lines"]:
        lines += [f"{r['unreadable_lines']} lines of the log could not be read, and are left out.", ""]
    a = r["agents"]
    lines += ["## Agents", "", f"- Spawned: {a['spawned']}",
              f"- By body: " + ", ".join(f"{k} {v}" for k, v in sorted(a["by_body"].items(), key=lambda kv: -kv[1])),
              f"- By spawner: " + ", ".join(f"{k} {v}" for k, v in sorted(a["by_spawner"].items(), key=lambda kv: -kv[1])),
              f"- Largest spawner: {a['largest_spawner']}, {a['largest_spawner_share']:.0%} of the agents spawned",
              f"- By label: " + ", ".join(f"{k} {v}" for k, v in sorted(a["by_label"].items(), key=lambda kv: (-kv[1], kv[0]))), ""]
    w = r["wakes"]
    lines += ["## Wakes", "", f"- Sessions: {w['sessions']}", f"- Wakes per agent: median {w['per_agent_median']}, 90th percentile {w['per_agent_p90']}",
              "- How they closed: " + ", ".join(f"{k} {v}" for k, v in sorted(w["closed"].items())), ""]
    t = r["tokens"]
    lines += ["## Tokens and cost", "", f"- Tokens: {t['total']:,}, of which cached {t['cached']:,} ({t['cached_share']:.0%})",
              f"- Counted by the model proxy for {t['counted_by']['proxy']} sessions, by the harness's own report for {t['counted_by']['harness']}, not at all for {t['counted_by']['none']}. A session counts in the window it started in",
              f"- What the harnesses reported, for comparison: {t['harness_reported']:,} tokens, {t['harness_reported_cached_share']:.0%} cached, ${t['harness_reported_cost_dollars']:.2f}",
              f"- Cost: ${t['cost_dollars']:.2f} (the proxy's count where it counted, else the harness's)", "", "| Agent | Wakes | Tokens | Share | Cost |", "|---|---:|---:|---:|---:|"]
    for row in t["per_agent"]:
        lines.append(f"| {row['agent']} | {row['wakes']} | {row['tokens']:,} | {row['share']:.0%} | ${row['cost'] / 1e6:.2f} |")
    h = r["holds"]
    lines += ["", "## The person", "", f"- Approvals asked: {h['asked_of_the_person']} (holds of every tier: {h['all']})"]
    for row in h["by_tier_and_answer"]:
        lines.append(f"  - {row['tier']}, {row['answer']}: {row['count']}")
    p = r["person_messages"]
    lines += [f"- Messages the person sent: {p['total']}" + (" (" + ", ".join(f"{k} {v}" for k, v in sorted(p["by_space"].items())) + ")" if p["by_space"] else ""),
              f"- Minutes with nobody live: {r['idle_minutes']} of {r['window']['minutes']}", ""]
    if "pull_requests" in r:
        q = r["pull_requests"]
        share = "n/a" if q["first_push_green_share"] is None else f"{q['first_push_green_share']:.0%}"
        per = "n/a (none merged)" if q["agents_per_merged_change"] is None else f"{q['agents_per_merged_change']:.1f}"
        request_from = q.get("request_from", "the person's first message in the window")
        lines += ["## Pull requests", "", f"- Request at {q['request_at']} ({request_from})", f"- Opened: {q['opened']}",
                  f"- Request to first open: {q['request_to_first_open']}; median {q['request_to_open_median']}",
                  "- Request to green: " + (", ".join(f"#{k} {v}" for k, v in q["request_to_green"].items()) or "none"),
                  f"- Merged: {q['merged']}", f"- First push green: {share} (one commit, every check passed)", f"- Agents per merged change: {per}", ""]
    return "\n".join(lines)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], epilog="Pull requests: " + GH_COMMAND, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("folder", help="the swarm's project folder, its .ekip folder, or a folder of writers' files")
    parser.add_argument("--from", dest="start", help="local time the window starts, such as 2026-12-08T10:00")
    parser.add_argument("--to", dest="end", help="local time the window ends, such as 2026-12-08T16:52")
    parser.add_argument("--request", dest="request", help="local time the request was given, instead of the person's first message in the window")
    parser.add_argument("--prs", help="pull requests saved with: " + GH_COMMAND)
    parser.add_argument("--json", action="store_true", help="print JSON instead of markdown")
    args = parser.parse_args(argv)
    start = local_ms(args.start) if args.start else None
    end = local_ms(args.end, end=True) if args.end else None
    request_at = local_ms(args.request) if args.request else None
    r = report(args.folder, start, end, args.prs, request_at=request_at)
    print(json.dumps(r, indent=2, sort_keys=True) if args.json else markdown(r))


if __name__ == "__main__":
    main(sys.argv[1:])
