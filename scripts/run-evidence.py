#!/usr/bin/env python3
"""Questions about a finished run, asked of a frozen copy of its SQLite index (schema 18).

Reads one copy of a swarm's index (`.ekip/index.sqlite`, or a reduced snapshot of it) and
nothing else, and never writes to it: the file is opened read-only and immutable, through the
views in scripts/run-evidence.sql. Standard library only; run it with `python3 -I`.

    python3 -I scripts/run-evidence.py summary run.sqlite [--manifest manifest.json]
    python3 -I scripts/run-evidence.py concurrency run.sqlite ...
    python3 -I scripts/run-evidence.py agents run.sqlite         # who joined when, and overlap
    python3 -I scripts/run-evidence.py usage run.sqlite          # cache reads/writes, uncached, gaps
    python3 -I scripts/run-evidence.py handoffs run.sqlite       # mentions, and the ones that stalled
    python3 -I scripts/run-evidence.py handoff run.sqlite EVENT  # one handoff, with its event ids
    python3 -I scripts/run-evidence.py replay run.sqlite --threshold 1000000
    python3 -I scripts/run-evidence.py limits run.sqlite --manifest manifest.json
    python3 -I scripts/run-evidence.py coverage run.sqlite
    python3 -I scripts/run-evidence.py requests run.sqlite       # was each request answered, what it woke
    python3 -I scripts/run-evidence.py wakes run.sqlite ... [--cursor-facts f.json ...]  # repeat wakes
    python3 -I scripts/run-evidence.py check-labels run.sqlite --labels labels.json
    python3 -I scripts/run-evidence.py compare a.sqlite b.sqlite c.sqlite [--manifest manifest.json]
    python3 -I scripts/run-evidence.py sql run.sqlite "SELECT * FROM v_concurrency"
    python3 -I scripts/run-evidence.py verify --manifest manifest.json

The snapshot contract: a regular file, no -wal, -shm or -journal beside it (a live index has
them, and an immutable read would silently miss what they hold), PRAGMA user_version 18, and at
least the tables events, wakes, closes and agents. Other schema-18 tables may be missing; each
one that is shows up in the coverage section. Never point it at the index of a running node:
copy it first with `sqlite3 .ekip/index.sqlite ".backup run.sqlite"` once the node is stopped.

Nothing here reads a message body, a seed, a rule, a cursor or a filter, and `sql` refuses
queries that would. Cursor comparisons come only from a sidecar bound to the snapshot by its
sha256, checked against the snapshot before use. Missing counters are reported as missing, never as zero.
"""

import argparse
import datetime
import hashlib
import json
import os
import sqlite3
import statistics
import sys
import urllib.parse

SCHEMA = 18
REQUIRED = ("events", "wakes", "closes", "agents")
# Tables the views use that a reduced snapshot may lack, with the shape an empty stand-in takes.
OPTIONAL = {
    "persons": "id TEXT, key TEXT, seq INTEGER",
    "spaces": "id TEXT, name TEXT, rule TEXT, owner TEXT",
    "proofs": "id TEXT, by TEXT, agent TEXT, seq INTEGER",
    "tags": "tag TEXT, seq INTEGER",
    "refs": "ref TEXT, seq INTEGER",
    "subs": "id TEXT, by TEXT, filter TEXT, timer INTEGER, cursor TEXT, repeat INTEGER, count INTEGER",
    "judged": "id TEXT, by TEXT, claim TEXT, gate TEXT, admitted INTEGER, why TEXT, output TEXT, score TEXT, seq INTEGER",
}
# Other schema-18 tables whose absence limits what can be said.
MEANING = {
    "grants": "who could read which space, so whether a mentioned agent could see a post",
    "undone": "whether any agent, budget or other record was undone",
    "holds": "approvals asked of the person",
    "answers": "how the person answered approvals",
    "ceilings": "daily ceilings in force",
    "budgets": "the daily budget records",
    "lost": "writers' files the index could not read",
    "rejected": "events the index refused",
    "unknown": "events of a kind the index did not know",
    "subs": "what each agent subscribed to",
    "judged": "which claims a gate judged, so whether a refusal or an admission woke an agent",
}
# Columns that carry bodies, seeds, rules or filters. `sql` will not read them.
PRIVATE = {("events", "event"), ("events", "blob"), ("agents", "seed"), ("spaces", "rule"),
           ("wakes", "cursor"), ("wakes", "digest"), ("subs", "filter"), ("subs", "cursor"),
           ("lenses", "lens"), ("judged", "output"), ("judged", "why"), ("dones", "outside"), ("dones", "error"),
           ("answers", "shown"), ("files", "by")}
VIEWS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "run-evidence.sql")
# One cursor comparison in a sidecar, in the order of the cursor_facts table.
FACT_FIELDS = ("wake_seq", "post_seq", "subscription_seq", "previous_wake_seq", "explicit_cursor",
               "subscription_cursor_past_post", "previous_wake_cursor_past_post")
VERDICTS = ("new-work", "verified-repeat", "answered-here", "candidate-repeat", "unknown")
CANDIDATE_STRENGTHS = ("by-reference", "mention-back", "shared-mention-back", "seen-only")


class Refused(SystemExit):
    pass


# ---------------------------------------------------------------- opening a snapshot

def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def open_snapshot(path, facts=None):
    """A read-only, immutable connection with the views loaded, and what the snapshot lacks.
    `facts`: cursor comparisons already checked against this snapshot (`check_cursor_facts`)."""
    name = os.path.basename(path)
    if not os.path.isfile(path):
        raise Refused(f"{name}: not a file")
    for side in ("-wal", "-shm", "-journal"):
        if os.path.exists(path + side):
            raise Refused(f"{name}: has a {side} file beside it, so it may be live or not checkpointed. "
                          f"Copy it with sqlite3's .backup from a stopped node and read the copy.")
    with open(path, "rb") as f:
        if f.read(16) != b"SQLite format 3\x00":
            raise Refused(f"{name}: not an SQLite database")
    uri = "file:" + urllib.parse.quote(os.path.abspath(path)) + "?mode=ro&immutable=1"
    conn = sqlite3.connect(uri, uri=True)
    conn.row_factory = sqlite3.Row
    version = conn.execute("PRAGMA user_version").fetchone()[0]
    if version != SCHEMA:
        conn.close()
        raise Refused(f"{name}: index schema {version}, this tool reads schema {SCHEMA}")
    tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
    missing = [t for t in REQUIRED if t not in tables]
    if missing:
        conn.close()
        raise Refused(f"{name}: lacks the table(s) {', '.join(missing)}")
    for table, shape in OPTIONAL.items():
        if table not in tables:
            conn.execute(f"CREATE TEMP TABLE {table}({shape})")
    absent = sorted(set(t for t in list(OPTIONAL) + list(MEANING) if t not in tables))
    conn.execute("CREATE TEMP TABLE absent_tables(name TEXT PRIMARY KEY)")
    conn.executemany("INSERT INTO absent_tables VALUES (?)", [(t,) for t in absent])
    with open(VIEWS, "r", encoding="utf-8") as f:
        conn.executescript(f.read())
    for c in facts or []:
        conn.execute("INSERT INTO cursor_facts VALUES (?,?,?,?,?,?,?)", tuple(c[k] for k in FACT_FIELDS))
    conn.execute("PRAGMA query_only = 1")
    return conn, absent


def guard(conn):
    """From here on the connection reads no private column and writes nothing."""
    def authorize(action, a, b, db, view):
        # no exception for reads inside a view: SQLite names a CTE as the view, so a query could
        # call its own CTE v_anything. No view reads a private column (run-evidence.sql).
        if action == sqlite3.SQLITE_READ and (a, b) in PRIVATE:
            return sqlite3.SQLITE_DENY
        if action in (sqlite3.SQLITE_SELECT, sqlite3.SQLITE_READ, sqlite3.SQLITE_FUNCTION, sqlite3.SQLITE_RECURSIVE):
            return sqlite3.SQLITE_OK
        if action == sqlite3.SQLITE_PRAGMA and a in ("table_info", "table_xinfo", "user_version"):
            return sqlite3.SQLITE_OK
        return sqlite3.SQLITE_DENY
    conn.set_authorizer(authorize)


def rows(conn, sql, *args):
    return [dict(r) for r in conn.execute(sql, args)]


def one(conn, sql, *args):
    r = conn.execute(sql, args).fetchone()
    return dict(r) if r else None


def utc(ms):
    if ms is None:
        return None
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")[:-4] + "Z"


def dur(ms):
    if ms is None:
        return "n/a"
    s = ms / 1000
    if s < 60:
        return f"{s:.1f} s"
    m, s = divmod(int(round(s)), 60)
    return f"{m // 60} h {m % 60:02d} min" if m >= 60 else f"{m} min {s:02d} s"


def num(n):
    return "missing" if n is None else f"{n:,}"


def fmt(x, spec, unit=""):
    return "n/a" if x is None else f"{x:{spec}}{unit}"


# ---------------------------------------------------------------- the questions

def concurrency(conn):
    c = one(conn, "SELECT * FROM v_concurrency")
    dist = rows(conn, "SELECT open_sessions, SUM(ms) AS ms FROM v_open_segments GROUP BY 1 ORDER BY 1")
    span = c["span_ms"] or 0
    c["time_by_open_sessions"] = [{"open": d["open_sessions"], "ms": d["ms"], "pct": 100.0 * d["ms"] / span if span else None} for d in dist]
    c["excluded_sessions"] = one(conn, "SELECT COUNT(*) AS n FROM v_sessions WHERE is_script OR wake_ms IS NULL OR close_ms IS NULL")["n"]
    return c


def agents(conn):
    first = one(conn, "SELECT MIN(wake_ms) AS ms FROM v_sessions")["ms"]
    out = rows(conn, "SELECT agent_id, agent, body, model, effort, is_script, spawner, spawn_event_id, spawn_ms, answered, "
                     "first_wake_id, first_wake_ms, last_close_ms, sessions, open_sessions, sessions_open_at_spawn "
                     "FROM v_agents ORDER BY spawn_ms, agent")
    for a in out:
        a["spawn_to_first_wake_ms"] = a["first_wake_ms"] - a["spawn_ms"] if a["first_wake_ms"] is not None and a["spawn_ms"] is not None else None
        a["joined_after_run_start_ms"] = a["first_wake_ms"] - first if a["first_wake_ms"] is not None and first is not None else None
    return {"agents": out, "overlap": rows(conn, "SELECT * FROM v_agent_overlap ORDER BY overlap_ms DESC")}


def usage(conn):
    per = rows(conn, """SELECT agent, COUNT(*) AS sessions,
        SUM(usage_status = 'reported') AS reported, SUM(usage_status != 'reported' OR usage_status IS NULL) AS without_report,
        SUM(total) AS total, SUM(cache_read) AS cache_read, SUM(cache_write) AS cache_write,
        SUM(cache_write IS NULL AND usage_status = 'reported') AS no_cache_write_field,
        SUM(CASE WHEN split_status = 'split' THEN uncached_reported - COALESCE(cache_write, 0) - output END) AS fresh_input,
        SUM(output) AS output, SUM(uncached_reported) AS uncached_reported, SUM(uncached_charged) AS uncached_charged,
        SUM(cost_millionths) AS cost_millionths, SUM(cost_millionths IS NOT NULL) AS cost_reports,
        SUM(split_status LIKE 'unsplit:%') AS unsplit
        FROM v_sessions GROUP BY agent ORDER BY uncached_reported DESC""")
    keys = ("sessions", "reported", "without_report", "total", "cache_read", "cache_write", "no_cache_write_field", "fresh_input",
            "output", "uncached_reported", "uncached_charged", "cost_millionths", "cost_reports", "unsplit")
    tot = {k: (sum(r[k] for r in per if r[k] is not None) if any(r[k] is not None for r in per) else None) for k in keys}
    tot["cached_read_share"] = tot["cache_read"] / tot["total"] if tot["total"] else None
    statuses = rows(conn, "SELECT COALESCE(usage_status, 'open') AS status, COUNT(*) AS n FROM v_sessions GROUP BY 1 ORDER BY 1")
    disagree = rows(conn, """SELECT wake_id, agent, split_status, total, input, output, cache_read, cache_write, wall_ms, harness_ms
        FROM v_sessions WHERE split_status LIKE 'unsplit:%' OR bad_fields IS NOT NULL OR closes > 1""")
    clock = rows(conn, "SELECT wake_id, agent, wall_ms, harness_ms, harness_ms - wall_ms AS diff_ms FROM v_sessions "
                       "WHERE harness_ms IS NOT NULL AND wall_ms IS NOT NULL AND harness_ms > wall_ms ORDER BY diff_ms DESC")
    return {"per_agent": per, "total": tot, "status": statuses, "disagreements": disagree, "harness_time_exceeds_wall": clock}


def replay(conn, threshold, basis="reported"):
    """When cumulative uncached usage first reached `threshold`, what was still in flight, and
    how far past it the run went. Usage lands only when a session closes."""
    col = "cum_reported" if basis == "reported" else "cum_charged"
    each = "uncached_reported" if basis == "reported" else "uncached_charged"
    closes = rows(conn, f"SELECT nth, wake_id, close_id, agent, close_ms, usage_status, {each} AS uncached, {col} AS cum, others_open FROM v_cumulative_usage ORDER BY nth")
    final = closes[-1]["cum"] if closes else 0
    unknown = [c for c in closes if c["uncached"] is None]
    still_open = rows(conn, "SELECT wake_id, agent, wake_ms FROM v_sessions WHERE close_ms IS NULL AND wake_ms IS NOT NULL")
    out = {"threshold": threshold, "basis": basis, "closes": len(closes), "final_cumulative": final,
           "closes_without_reported_usage": len(unknown), "sessions_never_closed": still_open, "crossed": None}
    prev = 0
    for c in closes:
        if c["cum"] is not None and c["cum"] >= threshold:
            t = c["close_ms"]
            close_event = one(conn, "SELECT e.id FROM closes cl JOIN events e ON e.seq = cl.seq WHERE cl.id = ?", c["close_id"])
            flight = rows(conn, f"""SELECT wake_id, agent, wake_ms, close_ms, {each} AS uncached FROM v_sessions
                WHERE wake_id != ? AND wake_ms <= ? AND (close_ms IS NULL OR close_ms > ?) ORDER BY wake_ms""", c["wake_id"], t, t)
            later = rows(conn, f"SELECT wake_id, agent, wake_ms, close_ms, {each} AS uncached FROM v_sessions WHERE wake_ms > ? ORDER BY wake_ms", t)
            in_flight = sum(f["uncached"] or 0 for f in flight)
            out["crossed"] = {
                "nth_close": c["nth"], "close_id": c["close_id"], "close_event_id": close_event["id"] if close_event else None,
                "wake_id": c["wake_id"], "agent": c["agent"], "at": utc(t), "at_ms": t,
                "before": prev, "after": c["cum"], "overshoot_at_crossing": c["cum"] - threshold,
                "in_flight": flight, "in_flight_uncached": in_flight,
                "in_flight_unknown": sum(1 for f in flight if f["uncached"] is None),
                "with_in_flight": c["cum"] + in_flight, "overshoot_with_in_flight": c["cum"] + in_flight - threshold,
                "woken_after": len(later), "woken_after_uncached": sum(f["uncached"] or 0 for f in later),
                "overshoot_to_end": final - threshold,
            }
            break
        prev = c["cum"]
    return out


def mentions(conn):
    return rows(conn, "SELECT * FROM v_mentions ORDER BY ms, event_id, target")


def handoffs(conn):
    """Mentions of agents, how long each waited for its target's next wake, and the stalled ones:
    no wake of the target came after them. A mention made while the target's session was open,
    with no wake after, is counted apart: that session could have read it, or not."""
    ms = mentions(conn)
    agent_ms = [m for m in ms if m["target_kind"] == "agent" and m["status"] != "self"]
    waits = [m["wait_ms"] for m in agent_ms if m["status"] == "later-wake"]
    stalled, open_only = {}, {}
    for m in agent_ms:
        if m["status"] == "open-session-only":
            open_only[m["target"]] = open_only.get(m["target"], 0) + 1
        if m["status"] != "no-later-wake":
            continue
        s = stalled.setdefault(m["target"], {"target": m["target"], "posts": set(), "mentions": 0, "review_request": 0,
                                             "first_ms": m["ms"], "last_ms": m["ms"], "after_last_close": 0,
                                             "after_last_close_review_request": 0,
                                             "target_last_close": utc(m["target_last_close_ms"]), "event_ids": []})
        after = m["target_last_close_ms"] is not None and m["ms"] > m["target_last_close_ms"]
        s["mentions"] += 1
        s["posts"].add(m["event_id"])
        s["event_ids"].append(m["event_id"])
        s["review_request"] += m["review_request"]
        s["after_last_close"] += after
        s["after_last_close_review_request"] += after and m["review_request"]
        s["last_ms"] = max(s["last_ms"], m["ms"])
    for s in stalled.values():
        s["posts"] = len(s["posts"])
        s["first"], s["last"] = utc(s.pop("first_ms")), utc(s.pop("last_ms"))
    by_status = {}
    for m in ms:
        by_status[m["status"]] = by_status.get(m["status"], 0) + 1
    return {"mentions": len(ms), "by_status": by_status,
            "wait_to_next_wake_ms": {"n": len(waits), "median": statistics.median(waits) if waits else None, "max": max(waits) if waits else None},
            "stalled": sorted(stalled.values(), key=lambda s: -s["mentions"]), "open_session_only": open_only}


def handoff(conn, event_id=None):
    """One mention, followed: the post, the target's state, its next wake, what it posted in
    reply by reference, and the close. Every step names its event."""
    if event_id is None:
        pick = one(conn, """SELECT m.event_id, m.target_key FROM v_mentions m JOIN v_sessions s ON s.wake_id = m.next_wake_id
            WHERE m.status = 'later-wake' AND EXISTS (SELECT 1 FROM refs r JOIN events e ON e.seq = r.seq
              WHERE r.ref = m.event_id AND e.by = m.target_key AND e.ms >= s.wake_ms AND (s.close_ms IS NULL OR e.ms <= s.close_ms))
            ORDER BY m.review_request DESC, m.ms LIMIT 1""")
        if not pick:
            raise Refused("no mention in this snapshot has a later wake of its target and a reply that refers to it")
        event_id = pick["event_id"]
    post = one(conn, "SELECT event_id, seq, ms, writer, writer_key, space, origin, tainted, has_file, tags FROM v_posts WHERE event_id = ?", event_id)
    if not post:
        raise Refused("that event is not a post in this snapshot")
    post["at"] = utc(post["ms"])
    post["refs_out"] = rows(conn, "SELECT r.ref, r.ref IN (SELECT id FROM events) AS in_snapshot FROM refs r WHERE r.seq = ?", post["seq"])
    writer_session = one(conn, "SELECT wake_id FROM v_sessions WHERE agent_key = ? AND wake_ms <= ? AND (close_ms IS NULL OR close_ms >= ?) ORDER BY wake_ms DESC LIMIT 1",
                         post["writer_key"], post["ms"], post["ms"])
    out = {"post": post, "writer_session_wake_id": writer_session["wake_id"] if writer_session else None, "targets": []}
    for m in rows(conn, "SELECT * FROM v_mentions WHERE event_id = ? ORDER BY target", event_id):
        step = {"target": m["target"], "status": m["status"], "review_request": bool(m["review_request"]),
                "open_session_wake_id": m["open_wake_id"], "previous_close_id": m["prev_close_id"],
                "next_wake_id": m["next_wake_id"], "next_wake_at": utc(m["next_wake_ms"]), "wait_ms": m["wait_ms"]}
        session = m["next_wake_id"] or m["open_wake_id"]
        if session:
            s = one(conn, "SELECT wake_ms, close_ms, close_id FROM v_sessions WHERE wake_id = ?", session)
            hi = s["close_ms"] if s["close_ms"] is not None else 1 << 62
            step["session_close_id"] = s["close_id"]
            step["session_close_at"] = utc(s["close_ms"])
            step["replies_by_reference"] = [{"event_id": r["id"], "at": utc(r["ms"]), "space": r["space"]} for r in rows(conn,
                """SELECT e.id, e.ms, p.space FROM refs r JOIN events e ON e.seq = r.seq JOIN v_posts p ON p.event_id = e.id
                   WHERE r.ref = ? AND e.by = ? AND e.ms BETWEEN ? AND ? ORDER BY e.ms""", event_id, m["target_key"], s["wake_ms"], hi)]
            step["posts_back_to_writer"] = [{"event_id": r["event_id"], "at": utc(r["ms"])} for r in rows(conn,
                """SELECT p.event_id, p.ms FROM v_posts p JOIN tags t ON t.seq = p.seq AND t.tag = '@' || ?
                   WHERE p.writer_key = ? AND p.ms BETWEEN ? AND ? ORDER BY p.ms""", post["writer_key"], m["target_key"], s["wake_ms"], hi)]
        out["targets"].append(step)
    out["cannot_establish"] = ["what the post asked: bodies are not read",
                               "that the wake delivered this post: a wake's digest is a hash, and a later wake is only the earliest chance",
                               "that a reply by reference answers the post: a reference only names it"]
    return out


def coverage(conn, absent):
    items = rows(conn, "SELECT item, n FROM v_coverage")
    return {"items": items, "absent_tables": [{"table": t, "so_unknown": MEANING.get(t, "nothing the views need: an empty stand-in is used")} for t in absent]}


# ---------------------------------------------------------------- requests and repeat wakes

def check_cursor_facts(path, sidecars):
    """The cursor comparisons of the sidecars bound to this snapshot, each checked against it.
    A sidecar is bound by the snapshot's sha256; one bound elsewhere is not used. A comparison
    is used only when its wake is a wake, its post and subscription are among what that wake
    names, its previous wake is the same agent's previous wake, and its fields agree with each
    other. What is not used is said, with why: missing evidence stays unknown."""
    digest = sha256(path)
    out = {"bound": [], "accepted": [], "rejected": []}
    mine = [s for s in sidecars or [] if isinstance(s.get("data"), dict) and s["data"].get("snapshot_sha256") == digest]
    if not mine:
        return out
    conn, absent = open_snapshot(path)
    guard(conn)
    try:
        wakes = {r["wake_seq"]: r for r in rows(conn, "SELECT wake_seq, agent_id, prev_wake_seq FROM v_wake_history")}
        named = {}
        for r in rows(conn, "SELECT wake_seq, ref_seq, role FROM v_wake_refs WHERE ref_seq IS NOT NULL"):
            named.setdefault(r["wake_seq"], {})[r["ref_seq"]] = r["role"]
        seen = {}
        conflicts = set()
        said = {}
        whole = lambda v: isinstance(v, int) and not isinstance(v, bool)
        for s in mine:
            out["bound"].append(s["name"])
            for i, c in enumerate(s["data"].get("comparisons") or []):
                why = None
                if not isinstance(c, dict) or any(k not in c for k in FACT_FIELDS):
                    why = "a field is missing"
                elif not all(whole(c[k]) for k in ("wake_seq", "post_seq")) or \
                        not all(c[k] is None or whole(c[k]) for k in ("subscription_seq", "previous_wake_seq")):
                    why = "a sequence number is not a whole number"
                elif c["subscription_seq"] is None and c["explicit_cursor"] is not False:
                    why = "a subscription cursor compared with no subscription named"
                elif c["wake_seq"] not in wakes:
                    why = "its wake is not a wake in this snapshot"
                elif named.get(c["wake_seq"], {}).get(c["post_seq"]) != "trigger":
                    why = "its wake does not name the post as a cause"
                elif c["subscription_seq"] is not None and named.get(c["wake_seq"], {}).get(c["subscription_seq"]) not in \
                        (("subscription", "kernel-record-unsure") if "subs" in absent else ("subscription",)):
                    why = "its wake does not name the subscription"
                elif c["previous_wake_seq"] != wakes[c["wake_seq"]]["prev_wake_seq"]:
                    why = "its previous wake is not that agent's previous wake here"
                elif not isinstance(c["explicit_cursor"], bool):
                    why = "explicit_cursor is not true or false"
                elif c["explicit_cursor"] and not isinstance(c["subscription_cursor_past_post"], bool):
                    why = "an explicit cursor without a comparison"
                elif not c["explicit_cursor"] and c["subscription_cursor_past_post"] is not None:
                    why = "a comparison for a subscription with no explicit cursor"
                elif c["previous_wake_cursor_past_post"] is not None and not isinstance(c["previous_wake_cursor_past_post"], bool):
                    why = "previous_wake_cursor_past_post is not true, false or null"
                else:
                    key = (c["wake_seq"], c["post_seq"], c["subscription_seq"])
                    values = tuple(c[k] for k in FACT_FIELDS)
                    if c["previous_wake_cursor_past_post"] is not None:
                        said.setdefault(key[:2], set()).add(c["previous_wake_cursor_past_post"])
                    if key not in seen:
                        seen[key] = values
                    elif seen[key] == values:
                        why = "a second comparison of the same wake, post and subscription"
                    else:
                        conflicts.add(key)
                        why = "conflicting comparisons of the same wake, post and subscription"
                if why:
                    out["rejected"].append({"sidecar": s["name"], "index": i, "why": why})
                else:
                    out["accepted"].append(dict({k: (int(c[k]) if isinstance(c[k], bool) else c[k]) for k in FACT_FIELDS}, _at=(s["name"], i)))
        # a wake has one previous-wake cursor: comparisons that disagree on it are all set aside
        torn = {k for k, v in said.items() if len(v) > 1}
        kept = []
        for c in out["accepted"]:
            at = c.pop("_at")
            if (c["wake_seq"], c["post_seq"], c["subscription_seq"]) in conflicts:
                out["rejected"].append({"sidecar": at[0], "index": at[1], "why": "conflicting comparisons of the same wake, post and subscription"})
            elif (c["wake_seq"], c["post_seq"]) in torn:
                out["rejected"].append({"sidecar": at[0], "index": at[1], "why": "comparisons of one wake and post disagree on the previous wake's cursor"})
            else:
                kept.append(c)
        out["accepted"] = kept
    finally:
        conn.close()
    return out


def load_sidecars(paths):
    out = []
    for p in paths or []:
        with open(p, "r", encoding="utf-8") as f:
            out.append({"name": os.path.basename(p), "data": json.load(f)})
    return out


def open_with_facts(path, sidecars):
    checked = check_cursor_facts(path, sidecars)
    conn, absent = open_snapshot(path, checked["accepted"])
    guard(conn)
    return conn, absent, checked


def requests(conn):
    """Every mention of an agent, as a request: when it was made, whether the recipient was
    running, what the recipient posted after it, what it woke, and when the recipient woke next.
    A reply by reference names the request; a mention back names only its writer, and may be
    about something else, so it is a candidate. A notice the node posted is never a reply."""
    out = rows(conn, "SELECT * FROM v_requests ORDER BY seq, target")
    for r in out:
        r["at"] = utc(r["ms"])
        r["recipient_running"] = r["running_wake_id"] is not None
        r["response"] = "by-reference" if r["reply_by_ref"] else ("candidate-mention-back" if r["mention_back"] else "none-recorded")
        r["woke_wake_ids"] = r["woke_wake_ids"].split(" ") if r["woke_wake_ids"] else []
        r["woke_wake_seqs"] = [int(x) for x in r["woke_wake_seqs"].split(" ")] if r["woke_wake_seqs"] else []
    return out


def wake_verdicts(conn):
    """One verdict per wake that names a cause, the causes with their evidence, and the
    timing-only baseline beside it."""
    ws = rows(conn, """SELECT v.*, b.all_in_previous AS baseline_all_in_previous FROM v_wake_verdicts v
                       LEFT JOIN v_timing_baseline b ON b.wake_id = v.wake_id ORDER BY v.wake_seq""")
    causes = {}
    for c in rows(conn, "SELECT * FROM v_wake_causes ORDER BY wake_seq, trigger_seq"):
        causes.setdefault(c["wake_id"], []).append(c)
    for w in ws:
        w["at"] = utc(w["wake_ms"])
        w["causes_detail"] = causes.get(w["wake_id"], [])
        w.pop("cause_ids", None)
    return ws


def tally(ws):
    """Counts and uncached usage per verdict, each wake once. Usage that was not reported is
    counted apart, never as zero."""
    out = {}
    for v in VERDICTS:
        these = [w for w in ws if w["verdict"] == v]
        known = [w["uncached_reported"] for w in these if w["uncached_reported"] is not None]
        out[v] = {"wakes": len(these), "uncached_reported": sum(known), "without_reported_usage": len(these) - len(known),
                  "still_open": sum(1 for w in these if w["close_id"] is None)}
    base = [w for w in ws if w["baseline_all_in_previous"]]
    known = [w["uncached_reported"] for w in base if w["uncached_reported"] is not None]
    out["baseline"] = {"event_wakes": sum(1 for w in ws if w["baseline_all_in_previous"] is not None), "all_in_previous": len(base),
                       "uncached_reported": sum(known), "without_reported_usage": len(base) - len(known),
                       "by_verdict": {v: sum(1 for w in base if w["verdict"] == v) for v in VERDICTS}}
    # bounds on what repeat wakes cost: at least the verified ones, at most every wake not shown
    # to have had new work or to have answered something
    out["repeat_cost"] = {"event_wakes_uncached": sum(out[v]["uncached_reported"] for v in VERDICTS),
                          "at_least": out["verified-repeat"]["uncached_reported"],
                          "at_most": sum(out[v]["uncached_reported"] for v in ("verified-repeat", "candidate-repeat", "unknown")),
                          "unreported_wakes_in_range": sum(out[v]["without_reported_usage"] for v in ("verified-repeat", "candidate-repeat", "unknown"))}
    cands = [w for w in ws if w["verdict"] == "candidate-repeat"]
    out["candidate_by_strength"] = {k: {"wakes": sum(1 for w in cands if w["candidate_strength"] == k),
                                        "uncached_reported": sum(w["uncached_reported"] or 0 for w in cands if w["candidate_strength"] == k)}
                                    for k in CANDIDATE_STRENGTHS}
    out["answered_in_the_wake"] = sum(1 for w in ws if w["answered_here"])
    out["baseline_flagged_but_answered_in_the_wake"] = sum(1 for w in base if w["answered_here"])
    return out


def wakes_report(path, sidecars=None, manifest=None):
    conn, absent, checked = open_with_facts(path, sidecars)
    try:
        name, entry = manifest_entry(manifest, path)
        ws = wake_verdicts(conn)
        return {"run": name or os.path.basename(path), "sha256": sha256(path),
                "sha256_matches_manifest": (entry.get("sha256") == sha256(path)) if entry and entry.get("sha256") else None,
                "cursor_facts": {"sidecars": checked["bound"], "accepted": len(checked["accepted"]), "rejected": checked["rejected"]},
                "absent_tables": absent, "tally": tally(ws), "wakes": ws}
    finally:
        conn.close()


def check_labels(path, labels, sidecars=None):
    """Hold the tool's own findings for one snapshot against independent labels: a JSON list of
    {"seq": N, "what": "wake"|"request"|"post", "expect": {field: value or {"approx": x, "tol": t}}}.
    The labels are read only here: nothing else in the tool sees them."""
    conn, _, _ = open_with_facts(path, sidecars)
    try:
        ws = {w["wake_seq"]: w for w in wake_verdicts(conn)}
        sess = {s["wake_seq"]: s for s in rows(conn, "SELECT wake_seq, wake_id, close_seq, uncached_reported, how FROM v_sessions")}
        reqs = {}
        for r in requests(conn):
            reqs.setdefault(r["seq"], []).append(r)
        posts = {p["seq"]: p for p in rows(conn, """SELECT p.seq, p.event_id, a.kind AS automatic_notice,
                 (SELECT s.wake_seq FROM v_sessions s WHERE s.wake_id = ps.in_wake_id) AS in_wake_seq
                 FROM v_posts p LEFT JOIN v_post_sessions ps ON ps.event_id = p.event_id LEFT JOIN v_auto_notices a ON a.event_id = p.event_id""")}
        seq_of = {r["id"]: r["seq"] for r in rows(conn, "SELECT id, seq FROM events")}
        out = []
        for lab in labels:
            seq, what = lab["seq"], lab["what"]
            got = None
            if what == "wake" and seq in ws:
                w = ws[seq]
                delays = [None if c["delay_ms"] is None else c["delay_ms"] / 1000 for c in w["causes_detail"]]
                got = {"verdict": w["verdict"], "causes": [c["trigger_seq"] for c in w["causes_detail"]],
                       # one cause: its delay; several: every delay, so a label for one does not pass by luck
                       "delay_s": delays[0] if len(delays) == 1 else delays,
                       "uncached_reported": w["uncached_reported"], "session_posts": w["session_posts"],
                       "subscription_cursor_past": [c["all_subscription_cursors_past"] for c in w["causes_detail"]],
                       "cause_path": [c["path"] for c in w["causes_detail"]]}
            elif what == "wake" and seq in sess:
                got = {"verdict": None, "causes": [], "uncached_reported": sess[seq]["uncached_reported"]}
            elif what == "request" and seq in reqs and len(these := [r for r in reqs[seq] if lab.get("target") in (None, r["target"])]) != 1:
                # a post that mentions several agents is a request to each: the label names its
                # target with "target", and is never matched to one of them by chance
                got = {k: f"{len(these)} targets match: name one with \"target\"" for k in lab["expect"]}
            elif what == "request" and seq in reqs:
                r = these[0]
                got = {"writer_is_spawner": bool(one(conn, "SELECT a.by = ? AS k FROM agents a WHERE a.key = ?", r["writer_key"], r["target_key"])["k"]),
                       "review_request": bool(r["review_request"]), "running_wake_seq": r["running_wake_seq"],
                       "response": r["response"], "mention_back_seq": seq_of.get(r["mention_back"]),
                       "mention_back_after_s": None if r["mention_back_after_ms"] is None else r["mention_back_after_ms"] / 1000,
                       "woke_wake_seqs": r["woke_wake_seqs"]}
            elif what == "post" and seq in posts:
                p = posts[seq]
                got = {"automatic_notice": p["automatic_notice"], "in_wake_seq": p["in_wake_seq"]}
            for field, want in lab["expect"].items():
                have = got.get(field, "absent") if got is not None else "not found"
                if isinstance(want, dict) and "approx" in want:
                    ok = isinstance(have, (int, float)) and abs(have - want["approx"]) <= want.get("tol", 0)
                else:
                    ok = have == want
                out.append({"seq": seq, "what": what, "field": field, "label": want, "tool": have, "agree": ok, "note": lab.get("note")})
        return out
    finally:
        conn.close()


def manifest_entry(manifest, path):
    if not manifest:
        return None, None
    base = os.path.basename(path)
    for name, entry in manifest.items():
        if isinstance(entry, dict) and entry.get("index") == base:
            return name, entry
    return None, None


def limits(conn, entry):
    c = one(conn, "SELECT * FROM v_concurrency")
    out = {"from_manifest": entry is not None}
    budgets = rows(conn, "SELECT b.per_day, b.seq, e.ms FROM budgets b LEFT JOIN events e ON e.seq = b.seq ORDER BY b.seq") \
        if one(conn, "SELECT COUNT(*) AS n FROM sqlite_master WHERE name = 'budgets'")["n"] else None
    out["budget_records"] = [{"per_day": b["per_day"], "at": utc(b["ms"])} for b in budgets] if budgets is not None else None
    days = rows(conn, "SELECT date(close_ms / 1000, 'unixepoch') AS day, SUM(uncached_reported) AS reported, SUM(uncached_charged) AS charged, "
                      "COUNT(*) AS closes FROM v_sessions WHERE close_ms IS NOT NULL GROUP BY 1 ORDER BY 1")
    out["uncached_by_utc_day"] = days
    over = rows(conn, "SELECT wake_id, agent, wall_ms, harness_ms FROM v_sessions ORDER BY COALESCE(wall_ms, 0) DESC")
    out["longest_session"] = over[0] if over else None
    out["peak_open_sessions"] = c["peak_open"]
    out["closed_by_how"] = {r["how"]: r["n"] for r in rows(conn, "SELECT how, COUNT(*) AS n FROM closes GROUP BY how ORDER BY how")}
    out["agents"] = one(conn, "SELECT COUNT(*) AS n FROM agents")["n"]
    if entry is None:
        out["note"] = "no manifest entry: launch flags, the launcher's deadline and the run threshold are not in the index"
        return out
    flags = entry.get("launch_flags") or {}
    launcher = entry.get("launcher") or {}
    cap = flags.get("session_cap_ms")
    out["launch_flags"] = flags
    if cap is not None:
        # the session cap is a stall limit (docs/build-log.md, "--session-cap"), not a length:
        # a longer session broke nothing, and the snapshot holds no stall times
        out["sessions_longer_than_cap"] = sum(1 for o in over if o["wall_ms"] is not None and o["wall_ms"] > cap)
    if flags.get("max_sessions") is not None:
        out["peak_vs_max_sessions"] = f"{c['peak_open']} of {flags['max_sessions']}"
    if flags.get("max_agents") is not None:
        out["agents_vs_max_agents"] = f"{out['agents']} of {flags['max_agents']}"
    if launcher:
        start, deadline, closed = (launcher.get(k) for k in ("start", "deadline", "closed"))
        last_close = c["to_ms"]
        out["launcher"] = {"basis": launcher.get("basis"), "start": utc(start * 1000) if start else None,
                           "deadline": utc(deadline * 1000) if deadline else None, "closed": utc(closed * 1000) if closed else None,
                           "closed_minus_deadline_s": closed - deadline if closed is not None and deadline is not None else None,
                           "last_session_close_to_launcher_close_s": closed - last_close / 1000 if closed is not None and last_close else None,
                           "first_wake_after_start_s": c["from_ms"] / 1000 - start if start is not None and c["from_ms"] else None}
    if entry.get("run_threshold") is not None:
        r = replay(conn, entry["run_threshold"])
        out["run_threshold"] = {"threshold": entry["run_threshold"], "basis": launcher.get("basis"),
                                "final_uncached_reported": r["final_cumulative"], "crossed": r["crossed"] is not None}
    return out


def cannot_establish(conn, absent, entry):
    out = ["what any post or message said: bodies, seeds and filters are not read",
           "that a mention was delivered or acted on: a wake's digest is a hash, and a reference only names an event",
           "cost or productivity: the counters are what each harness reported, unverified"]
    if one(conn, "SELECT COUNT(*) AS n FROM closes WHERE metered IS NOT NULL")["n"] == 0:
        out.append("a metered count: no close was counted by the model proxy")
    n = one(conn, "SELECT COUNT(*) AS n FROM agents WHERE model IS NULL AND script IS NULL")["n"]
    if n:
        out.append(f"the effective model of {n} agent(s): none recorded")
    if "grants" in absent:
        out.append("whether a mentioned agent could read the space it was mentioned in: no grants table")
    if "undone" in absent:
        out.append("whether any record was undone: no undone table")
    if "budgets" not in absent and one(conn, "SELECT COUNT(*) AS n FROM budgets")["n"] > 1:
        out.append("which budget record was in force at a given moment beyond their order: several budget records")
    n = one(conn, "SELECT COUNT(*) AS n FROM refs WHERE ref NOT IN (SELECT id FROM events)")["n"]
    if n:
        out.append(f"what {n} reference(s) point to: their events are not in the snapshot")
    if entry is None:
        out.append("launch flags, the launcher's deadline and whether a stop fired: they are not in the index")
    else:
        out.append("whether a stop fired: kernel records are placeholders here, the manifest gives only the threshold")
    n = one(conn, "SELECT COUNT(*) AS n FROM v_sessions WHERE usage_status IS NULL OR usage_status != 'reported'")["n"]
    if n:
        out.append(f"the usage of {n} session(s): open, unreported or estimate only")
    return out


def summary(path, manifest=None):
    conn, absent = open_snapshot(path)
    guard(conn)
    name, entry = manifest_entry(manifest, path)
    digest = sha256(path)
    out = {"snapshot": os.path.basename(path), "run": name, "sha256": digest,
           "sha256_matches_manifest": (entry.get("sha256") == digest) if entry and entry.get("sha256") else None,
           "concurrency": concurrency(conn), "agents": agents(conn), "usage": usage(conn), "handoffs": handoffs(conn),
           "limits": limits(conn, entry), "coverage": coverage(conn, absent),
           "cannot_establish": cannot_establish(conn, absent, entry)}
    conn.close()
    return out


# ---------------------------------------------------------------- markdown

def md_concurrency(c):
    lines = [f"- Closed model sessions: {c['closed_sessions']} by {c['agents']} agents, {utc(c['from_ms'])} to {utc(c['to_ms'])} ({dur(c['span_ms'])}, gaps included)",
             f"- Mean open: {c['mean_open']!r}; peak {c['peak_open']}; all {c['agents']} agents open {c['all_agents_open_pct']!r}% of the time; none open {c['none_open_pct']!r}%"]
    lines.append("- Time by sessions open: " + ", ".join(f"{d['open']}: {d['pct']:.2f}%" for d in c["time_by_open_sessions"]))
    if c["excluded_sessions"]:
        lines.append(f"- Left out: {c['excluded_sessions']} session(s) that are scripts, never closed, or lack their wake event")
    return lines


def md_agents(a):
    lines = ["| Agent | Body | Model | Spawned by | Spawned | First wake | Wait | Sessions | Open at spawn |", "|---|---|---|---|---|---|---:|---:|---:|"]
    for r in a["agents"]:
        lines.append(f"| {r['agent']} | {r['body']} | {r['model'] or 'unknown'} | {r['spawner']} | {utc(r['spawn_ms'])} | {utc(r['first_wake_ms']) or 'never'} | "
                     f"{dur(r['spawn_to_first_wake_ms'])} | {r['sessions']} | {r['sessions_open_at_spawn']} |")
    if a["overlap"]:
        lines += ["", "Overlap: " + "; ".join(f"{o['agent_a']} and {o['agent_b']} {dur(o['overlap_ms'])}" for o in a["overlap"])]
    return lines


def md_usage(u):
    t = u["total"]
    lines = ["| Agent | Sessions | Reported | Total | Cache read | Cache write | Uncached | Cost reports |", "|---|---:|---:|---:|---:|---:|---:|---:|"]
    for r in u["per_agent"]:
        lines.append(f"| {r['agent']} | {r['sessions']} | {r['reported']} | {num(r['total'])} | {num(r['cache_read'])} | {num(r['cache_write'])}"
                     f"{' (' + str(r['no_cache_write_field']) + ' without field)' if r['no_cache_write_field'] else ''} | {num(r['uncached_reported'])} | {r['cost_reports']} |")
    share = "n/a" if t["cached_read_share"] is None else f"{t['cached_read_share']:.1%}"
    lines += ["", f"- Reported total {num(t['total'])}, cache reads {num(t['cache_read'])} ({share}), cache writes {num(t['cache_write'])}, "
                  f"uncached {num(t['uncached_reported'])} (fresh input {num(t['fresh_input'])} + cache writes + output {num(t['output'])})",
              f"- What the kernel's budget would charge: {num(t['uncached_charged'])} (unreported sessions at 100,000, estimates at their context sum)",
              f"- Harness cost reports on {t['cost_reports']} of {t['sessions']} sessions" + (f", summing ${t['cost_millionths'] / 1e6:.2f} as reported, not verified" if t["cost_millionths"] else ""),
              "- Sessions by usage: " + ", ".join(f"{s['status']} {s['n']}" for s in u["status"])]
    if u["disagreements"]:
        lines.append(f"- Kept as reported, parts disagree: {len(u['disagreements'])} session(s): " + ", ".join(f"{d['agent']} {d['split_status']}" for d in u["disagreements"]))
    if u["harness_time_exceeds_wall"]:
        lines.append(f"- Harness-reported time exceeds wall time between wake and close on {len(u['harness_time_exceeds_wall'])} session(s), by up to {dur(u['harness_time_exceeds_wall'][0]['diff_ms'])}")
    return lines


def md_handoffs(h):
    w = h["wait_to_next_wake_ms"]
    lines = [f"- Mentions: {h['mentions']} (" + ", ".join(f"{k} {v}" for k, v in sorted(h["by_status"].items())) + ")",
             f"- Mention to the target's next wake: median {dur(w['median'])}, longest {dur(w['max'])}, over {w['n']}"]
    for s in h["stalled"]:
        lines.append(f"- Stalled at {s['target']}: {s['mentions']} mention(s) on {s['posts']} post(s) with no later wake of it, {s['review_request']} tagged review-request; "
                     f"{s['after_last_close']} after its last close at {s['target_last_close']} ({s['after_last_close_review_request']} tagged review-request). "
                     "Not shown: whether they were requests, delivered or dropped.")
    for target, n in sorted(h["open_session_only"].items()):
        lines.append(f"- Only an open session could have seen it: {n} mention(s) of {target} made while its session ran, with no wake after")
    return lines


def md_limits(l):
    lines = []
    if l.get("launch_flags"):
        lines.append("- Launch flags: " + ", ".join(f"{k} {v}" for k, v in l["launch_flags"].items()))
    if "peak_vs_max_sessions" in l:
        lines.append(f"- Peak open sessions {l['peak_vs_max_sessions']}; agents {l['agents_vs_max_agents']}")
    lines.append("- Closes by how: " + (", ".join(f"{k} {v}" for k, v in l["closed_by_how"].items()) or "none") + " (capped: the node ended it)")
    if "sessions_longer_than_cap" in l:
        lines.append(f"- Sessions longer than the session cap: {l['sessions_longer_than_cap']}. The cap is a stall limit, not a length, and the snapshot has no stall times")
    if l.get("longest_session"):
        s = l["longest_session"]
        lines.append(f"- Longest session: {s['agent']}, {dur(s['wall_ms'])} wall, {dur(s['harness_ms'])} reported by the harness")
    if l.get("budget_records") is not None:
        lines.append("- Budget records (per day): " + ", ".join(f"{num(b['per_day'])} at {b['at']}" for b in l["budget_records"]))
    for d in l["uncached_by_utc_day"]:
        lines.append(f"- {d['day']} UTC: {d['closes']} closes, uncached reported {num(d['reported'])}, charged {num(d['charged'])}")
    if l.get("launcher"):
        x = l["launcher"]
        lines.append(f"- Launcher: start {x['start']}, deadline {x['deadline']}, closed {x['closed']} ({fmt(x['closed_minus_deadline_s'], '+.1f', ' s')} from the deadline; "
                     f"{fmt(x['last_session_close_to_launcher_close_s'], '.0f', ' s')} after the last session closed)")
    if l.get("run_threshold"):
        r = l["run_threshold"]
        lines.append(f"- Run threshold {num(r['threshold'])} {r['basis']}: final {num(r['final_uncached_reported'])}, {'reached' if r['crossed'] else 'not reached'}")
    if l.get("note"):
        lines.append(f"- {l['note']}")
    return lines


def md_coverage(c):
    lines = ["- " + ", ".join(f"{i['item']} {i['n']}" for i in c["items"] if i["n"])]
    for t in c["absent_tables"]:
        lines.append(f"- No {t['table']} table: {t['so_unknown']}")
    return lines


def md_replay(r):
    lines = [f"# Replay of a {num(r['threshold'])} {r['basis']} threshold", "",
             f"- {r['closes']} closes, final cumulative {num(r['final_cumulative'])}; {r['closes_without_reported_usage']} close(s) without reported usage counted as nothing"]
    if r["sessions_never_closed"]:
        lines.append(f"- {len(r['sessions_never_closed'])} session(s) never closed: their usage is unknown")
    x = r["crossed"]
    if not x:
        lines.append("- Never reached.")
        return lines
    lines += [f"- Reached at close {x['nth_close']} ({x['agent']}, {x['at']}): {num(x['before'])} to {num(x['after'])}, {num(x['overshoot_at_crossing'])} over",
              f"  - close event {x['close_event_id']}",
              f"- In flight at that moment: {len(x['in_flight'])} session(s), which later reported {num(x['in_flight_uncached'])}"
              + (f" ({x['in_flight_unknown']} unknown)" if x["in_flight_unknown"] else "") + f"; with them {num(x['with_in_flight'])}, {num(x['overshoot_with_in_flight'])} over"]
    for f in x["in_flight"]:
        lines.append(f"  - {f['agent']}, woke {utc(f['wake_ms'])}, closed {utc(f['close_ms']) or 'never'}, {num(f['uncached'])}: wake {f['wake_id']}")
    lines.append(f"- Woken after: {x['woken_after']} session(s), {num(x['woken_after_uncached'])}; to the end of the run {num(x['overshoot_to_end'])} over")
    lines.append("- This is a replay. Usage lands only at a close, so a stop at the threshold could not have seen the in-flight sessions' usage.")
    return lines


def md_handoff(h):
    p = h["post"]
    lines = [f"# Handoff from post {p['event_id']}", "",
             f"- Posted {p['at']} by {p['writer']} in {p['space']} (origin {p['origin']}, tainted {bool(p['tainted'])}); tags: {p['tags'] or 'none'}",
             f"- Writer's session: wake {h['writer_session_wake_id'] or 'none found'}"]
    for r in p["refs_out"]:
        lines.append(f"- Refers to {r['ref']}" + ("" if r["in_snapshot"] else " (not in the snapshot)"))
    for t in h["targets"]:
        lines.append(f"- To {t['target']}: {t['status']}" + (", review-request" if t["review_request"] else ""))
        if t["previous_close_id"]:
            lines.append(f"  - its previous close: {t['previous_close_id']}")
        if t["open_session_wake_id"]:
            lines.append(f"  - a session open when posted: wake {t['open_session_wake_id']}")
        if t["next_wake_id"]:
            lines.append(f"  - next wake {t['next_wake_id']} at {t['next_wake_at']}, {dur(t['wait_ms'])} later")
        for r in t.get("replies_by_reference", []):
            lines.append(f"  - in that session it posted {r['event_id']} at {r['at']} in {r['space']}, referring to the post")
        for r in t.get("posts_back_to_writer", []):
            lines.append(f"  - in that session it mentioned the writer in {r['event_id']} at {r['at']}")
        if t.get("session_close_id"):
            lines.append(f"  - that session closed: {t['session_close_id']} at {t['session_close_at']}")
    lines += ["", "Cannot establish: " + "; ".join(h["cannot_establish"]) + "."]
    return lines


def md_summary(s):
    head = f"# {s['run'] or s['snapshot']}"
    lines = [head, "", f"- Snapshot {s['snapshot']}, sha256 {s['sha256'][:16]}…" +
             ("" if s["sha256_matches_manifest"] is None else (", matches the manifest" if s["sha256_matches_manifest"] else ", DOES NOT match the manifest")), ""]
    lines += ["## Concurrency", ""] + md_concurrency(s["concurrency"]) + [""]
    lines += ["## Agents", ""] + md_agents(s["agents"]) + [""]
    lines += ["## Usage", ""] + md_usage(s["usage"]) + [""]
    lines += ["## Handoffs", ""] + md_handoffs(s["handoffs"]) + [""]
    lines += ["## Limits", ""] + md_limits(s["limits"]) + [""]
    lines += ["## Coverage", ""] + md_coverage(s["coverage"]) + [""]
    lines += ["## What this cannot establish", ""] + [f"- {c}" for c in s["cannot_establish"]] + [""]
    return "\n".join(lines)


def md_requests(rs):
    lines = ["| Request | Posted | From | To | Recipient running | Response | After | Woke | Next wake |", "|---|---|---|---|---|---|---:|---|---|"]
    for r in rs:
        resp = r["reply_by_ref"] or r["mention_back"]
        after = r["reply_by_ref_after_ms"] if r["reply_by_ref"] else r["mention_back_after_ms"]
        lines.append(f"| {r['event_id']}{' (review-request)' if r['review_request'] else ''}{' (node notice)' if r['automatic_notice'] else ''} | {r['at']} | {r['writer']} | {r['target']} | "
                     f"{('wake ' + r['running_wake_id']) if r['running_wake_id'] else 'no'} | {r['response']}{(' ' + resp) if resp else ''} | {dur(after) if resp else 'n/a'} | "
                     f"{', '.join(r['woke_wake_ids']) or 'nothing'} | {utc(r['next_wake_ms']) or 'none'} |")
    lines += ["", "A mention back names only the request's writer: it is a candidate reply, not proof. "
                  "\"Woke\" lists the wakes that name the request as a cause; the next wake may have had other causes."]
    return lines


def md_wakes(rep):
    t = rep["tally"]
    lines = [f"## {rep['run']}", ""]
    cf = rep["cursor_facts"]
    lines.append(f"- Cursor facts: {cf['accepted']} used from {', '.join(cf['sidecars']) or 'no sidecar bound to this snapshot'}"
                 + (f"; {len(cf['rejected'])} not used: " + "; ".join(f"#{x['index']} {x['why']}" for x in cf["rejected"]) if cf["rejected"] else ""))
    if rep["sha256_matches_manifest"] is False:
        lines.append("- The snapshot DOES NOT match its manifest")
    lines += ["", "| Verdict | Wakes | Uncached reported | Without reported usage |", "|---|---:|---:|---:|"]
    for v in VERDICTS:
        lines.append(f"| {v} | {t[v]['wakes']} | {num(t[v]['uncached_reported'])} | {t[v]['without_reported_usage']} |")
    b = t["baseline"]
    lines += ["", f"- Timing-only baseline: {b['all_in_previous']} of {b['event_wakes']} event wakes had every cause posted in the previous session "
                  f"({num(b['uncached_reported'])} uncached); of these, " + ", ".join(f"{v} {n}" for v, n in b["by_verdict"].items()),
              f"- Wakes whose own session replied by reference to a cause: {t['answered_in_the_wake']} ({t['baseline_flagged_but_answered_in_the_wake']} of them flagged by the baseline)",
              "- Candidates by strength: " + ", ".join(f"{k} {v['wakes']} ({num(v['uncached_reported'])})" for k, v in t["candidate_by_strength"].items()),
              md_repeat_cost(t["repeat_cost"]), ""]
    for w in rep["wakes"]:
        if w["verdict"] == "new-work":
            continue
        lines.append(f"- {w['verdict']}: {w['agent']}, wake {w['wake_id']} at {w['at']}, {num(w['uncached_reported'])} uncached, "
                     f"{w['session_posts']} post(s) of its own; {w['reason']}")
        for c in w["causes_detail"]:
            ev = [f"posted {c['timing']}", f"by {c['writer']} ({c['path']})"]
            if c["automatic_notice"]:
                ev.append("a notice the node posted")
            if c["running_wake_id"]:
                ev.append(f"recipient running in wake {c['running_wake_id']}")
            if c["prev_reply_by_ref"]:
                ev.append(f"replied by reference in {c['prev_reply_by_ref']}")
            elif c["prev_mention_back"]:
                ev.append(f"writer named back in {c['prev_mention_back']} after {dur(c['prev_mention_back_after_ms'])} "
                          + ("(another mention by that writer was waiting too)" if c["mention_back_shared"] else "(the only mention by that writer waiting)"))
            ev.append({"all-cursors-past": f"the cursors of all {c['subscriptions_named']} subscription(s) it names were past it",
                       "in-previous-digest": "the previous wake's cursor was past it",
                       "a-cursor-short": "a subscription cursor had not passed it",
                       "facts-incomplete": f"cursor facts for {c['subscriptions_compared']} of {c['subscriptions_named']} subscription(s)",
                       "no-facts": "no cursor fact"}[c["seen"]])
            if c["this_reply_by_ref"]:
                ev.append(f"this session replied by reference in {c['this_reply_by_ref']}")
            lines.append(f"  - cause {c['trigger_id']} {dur(c['delay_ms'])} before the wake: " + "; ".join(ev))
    return lines


def md_repeat_cost(r):
    share = lambda n: "n/a" if not r["event_wakes_uncached"] else f"{n / r['event_wakes_uncached']:.1%}"
    return (f"- Wakes meeting the repeat criteria used {num(r['at_least'])} ({share(r['at_least'])}). "
            f"Including candidates and unknowns gives {num(r['at_most'])} ({share(r['at_most'])}) "
            f"of {num(r['event_wakes_uncached'])} reported uncached tokens. Actual savings are unknown."
            + (f" {r['unreported_wakes_in_range']} wake(s) in that range reported nothing." if r["unreported_wakes_in_range"] else ""))


def md_wakes_all(reps):
    lines = ["# Repeat wakes", ""]
    for r in reps:
        lines += md_wakes(r) + [""]
    if len(reps) > 1:
        tot = combined_tally(reps)
        lines += ["## All runs", "", "| Verdict | Wakes | Uncached reported | Without reported usage |", "|---|---:|---:|---:|"]
        for v in VERDICTS:
            lines.append(f"| {v} | {tot[v]['wakes']} | {num(tot[v]['uncached_reported'])} | {tot[v]['without_reported_usage']} |")
        b = tot["baseline"]
        lines += ["", f"- Timing-only baseline: {b['all_in_previous']} of {b['event_wakes']} event wakes, {num(b['uncached_reported'])} uncached; "
                      + ", ".join(f"{v} {n}" for v, n in b["by_verdict"].items()),
                  "- Candidates by strength: " + ", ".join(f"{k} {v['wakes']} ({num(v['uncached_reported'])})" for k, v in tot["candidate_by_strength"].items()),
                  md_repeat_cost(tot["repeat_cost"])]
    lines += ["", "Each wake has one verdict, so no cost is counted twice. A subscription a wake names was spent by it; it did not "
                  "necessarily fire. A cursor fact says where a cursor was, not that the agent read or did anything."]
    return "\n".join(lines)


def combined_tally(reps):
    tot = {v: {"wakes": 0, "uncached_reported": 0, "without_reported_usage": 0, "still_open": 0} for v in VERDICTS}
    tot["baseline"] = {"event_wakes": 0, "all_in_previous": 0, "uncached_reported": 0, "without_reported_usage": 0, "by_verdict": {v: 0 for v in VERDICTS}}
    for r in reps:
        for v in VERDICTS:
            for k in tot[v]:
                tot[v][k] += r["tally"][v][k]
        for k in ("event_wakes", "all_in_previous", "uncached_reported", "without_reported_usage"):
            tot["baseline"][k] += r["tally"]["baseline"][k]
        for v in VERDICTS:
            tot["baseline"]["by_verdict"][v] += r["tally"]["baseline"]["by_verdict"][v]
    tot["repeat_cost"] = {k: sum(r["tally"]["repeat_cost"][k] for r in reps) for k in reps[0]["tally"]["repeat_cost"]} if reps else {}
    tot["candidate_by_strength"] = {k: {f: sum(r["tally"]["candidate_by_strength"][k][f] for r in reps) for f in ("wakes", "uncached_reported")}
                                    for k in CANDIDATE_STRENGTHS}
    return tot


def compare(paths, manifest=None):
    out = []
    for p in paths:
        s = summary(p, manifest)
        c, u, h = s["concurrency"], s["usage"]["total"], s["handoffs"]
        lim = s["limits"]
        out.append({"run": s["run"] or s["snapshot"], "sessions": c["closed_sessions"], "agents": c["agents"], "span_ms": c["span_ms"],
                    "mean_open": c["mean_open"], "all_agents_open_pct": c["all_agents_open_pct"], "peak_open": c["peak_open"],
                    "total": u["total"], "cache_read": u["cache_read"], "cache_write": u["cache_write"], "cached_read_share": u["cached_read_share"],
                    "uncached_reported": u["uncached_reported"], "without_report": u["without_report"], "cost_reports": u["cost_reports"],
                    "mentions": h["mentions"], "stalled_mentions": sum(x["mentions"] for x in h["stalled"]),
                    "open_session_only_mentions": sum(h["open_session_only"].values()),
                    "median_wait_ms": h["wait_to_next_wake_ms"]["median"],
                    "launcher_closed_minus_deadline_s": (lim.get("launcher") or {}).get("closed_minus_deadline_s"),
                    "last_close_to_launcher_close_s": (lim.get("launcher") or {}).get("last_session_close_to_launcher_close_s"),
                    "sha256_matches_manifest": s["sha256_matches_manifest"]})
    return out


def md_compare(rs):
    lines = ["| Run | Sessions | Span | Mean open | All open | Peak | Uncached | Cache read | Cache write | Read share | Unreported | Stalled (+open only) | Median wait | Launcher vs deadline | Nobody open before launcher close |",
             "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for r in rs:
        dl, tail = r["launcher_closed_minus_deadline_s"], r["last_close_to_launcher_close_s"]
        lines.append(f"| {r['run']} | {r['sessions']} | {dur(r['span_ms'])} | {fmt(r['mean_open'], '.2f')} | {fmt(r['all_agents_open_pct'], '.2f', '%')} | {r['peak_open']} | {num(r['uncached_reported'])} | "
                     f"{num(r['cache_read'])} | {num(r['cache_write'])} | {fmt(r['cached_read_share'], '.1%')} | {r['without_report']} | {r['stalled_mentions']} (+{r['open_session_only_mentions']}) of {r['mentions']} | "
                     f"{dur(r['median_wait_ms'])} | {'n/a' if dl is None else f'{dl:+.0f} s'} | {'n/a' if tail is None else dur(tail * 1000)} |")
    return "\n".join(lines)


def verify(manifest_path):
    with open(manifest_path, "r", encoding="utf-8") as f:
        manifest = json.load(f)
    folder = os.path.dirname(os.path.abspath(manifest_path))
    out = []
    for name, entry in manifest.items():
        if not isinstance(entry, dict) or "index" not in entry:
            continue
        path = os.path.join(folder, os.path.basename(entry["index"]))
        got = sha256(path) if os.path.isfile(path) else None
        out.append({"run": name, "index": os.path.basename(path), "expected": entry.get("sha256"), "actual": got,
                    "ok": got is not None and got == entry.get("sha256")})
    return out


def run_sql(path, query):
    conn, _ = open_snapshot(path)
    try:
        guard(conn)
        cur = conn.execute(query)
        cols = [d[0] for d in cur.description or []]
        return cols, [list(r) for r in cur.fetchall()]
    except sqlite3.DatabaseError as e:
        raise Refused(f"refused or failed: {e}")
    finally:
        conn.close()


# ---------------------------------------------------------------- command line

def load_manifest(path):
    if not path:
        return None
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def main(argv, out=sys.stdout):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter, epilog=__doc__.split("\n\n", 1)[1])
    sub = parser.add_subparsers(dest="cmd", required=True)

    def cmd(name, many=False, **kw):
        p = sub.add_parser(name, **kw)
        p.add_argument("snapshots" if many else "snapshot", nargs="+" if many else None, help="a frozen copy of an index (schema 18)")
        p.add_argument("--manifest", help="a JSON manifest naming each index with its sha256, launch flags and launcher times")
        p.add_argument("--json", action="store_true", help="print JSON instead of markdown")
        return p

    cmd("summary", help="every section")
    cmd("concurrency", many=True, help="sessions open over time")
    cmd("agents", help="who joined when, and overlap")
    cmd("usage", help="cache reads, writes, uncached and what is missing")
    cmd("handoffs", help="mentions and the ones that stalled")
    p = cmd("handoff", help="one handoff with its event ids")
    p.add_argument("event", nargs="?", help="the post's event id; with none, the first mention with a later wake and a reply by reference")
    p = cmd("replay", help="replay a threshold over the closes")
    p.add_argument("--threshold", type=int, required=True)
    p.add_argument("--basis", choices=("reported", "charged"), default="reported",
                   help="reported: uncached as reported; charged: as the kernel's budget charges, with 100,000 for an unreported session")
    cmd("limits", help="launch limits, budgets and the launcher")
    cmd("coverage", help="what the snapshot holds and lacks")
    cmd("compare", many=True, help="one row per run")
    p = cmd("requests", help="every mention of an agent as a request: running, response, what it woke")
    p.add_argument("--cursor-facts", nargs="+", default=[], help="cursor-fact sidecars; each is used only for the snapshot its sha256 names")
    p = cmd("wakes", many=True, help="one verdict per wake with a cause: new work, verified or candidate repeat, unknown")
    p.add_argument("--cursor-facts", nargs="+", default=[], help="cursor-fact sidecars; each is used only for the snapshot its sha256 names")
    p = cmd("check-labels", help="the tool's findings against independent labels")
    p.add_argument("--labels", required=True, help="a JSON list of {seq, what, expect}")
    p.add_argument("--cursor-facts", nargs="+", default=[])
    p = sub.add_parser("sql", help="a read-only query over the views")
    p.add_argument("snapshot")
    p.add_argument("query")
    p.add_argument("--json", action="store_true")
    p = sub.add_parser("verify", help="check every index in a manifest against its sha256")
    p.add_argument("--manifest", required=True)
    p.add_argument("--json", action="store_true")
    sub.add_parser("views", help="print the SQL of the views")
    args = parser.parse_args(argv)

    def emit(obj, md):
        print(json.dumps(obj, indent=2, sort_keys=True, default=str) if getattr(args, "json", False) else md(obj), file=out)

    if args.cmd == "views":
        with open(VIEWS, "r", encoding="utf-8") as f:
            print(f.read(), file=out)
        return 0
    if args.cmd == "verify":
        res = verify(args.manifest)
        emit(res, lambda rs: "\n".join(f"- {r['run']} ({r['index']}): {'unchanged' if r['ok'] else 'CHANGED OR MISSING'}" for r in rs))
        return 0 if all(r["ok"] for r in res) else 1
    if args.cmd == "sql":
        cols, data = run_sql(args.snapshot, args.query)
        emit({"columns": cols, "rows": data}, lambda o: "\n".join(["|".join(cols)] + ["|".join("" if v is None else str(v) for v in r) for r in data]))
        return 0
    manifest = load_manifest(args.manifest)
    if args.cmd == "wakes":
        sidecars = load_sidecars(args.cursor_facts)
        reps = [wakes_report(p, sidecars, manifest) for p in args.snapshots]
        bound = {n for r in reps for n in r["cursor_facts"]["sidecars"]}
        unbound = [s["name"] for s in sidecars if s["name"] not in bound]
        res = {"runs": reps, "all": combined_tally(reps), "unbound_sidecars": unbound}
        emit(res, lambda o: md_wakes_all(o["runs"]) + "".join(f"\n- Not used: {n} is bound to none of these snapshots" for n in o["unbound_sidecars"]))
        return 0
    if args.cmd == "requests":
        conn, _, _ = open_with_facts(args.snapshot, load_sidecars(args.cursor_facts))
        emit(requests(conn), lambda o: "\n".join(md_requests(o)))
        conn.close()
        return 0
    if args.cmd == "check-labels":
        with open(args.labels, "r", encoding="utf-8") as f:
            labels = json.load(f)
        res = check_labels(args.snapshot, labels, load_sidecars(args.cursor_facts))
        emit(res, lambda rs: "\n".join(["| Seq | What | Field | Label | Tool | Agree |", "|---:|---|---|---|---|---|"] +
                                        [f"| {r['seq']} | {r['what']} | {r['field']} | {r['label']} | {r['tool']} | {'yes' if r['agree'] else 'NO'} |" for r in rs]))
        return 0
    if args.cmd == "compare":
        emit(compare(args.snapshots, manifest), md_compare)
        return 0
    if args.cmd == "concurrency":
        res = []
        for p in args.snapshots:
            conn, _ = open_snapshot(p)
            guard(conn)
            res.append(dict(concurrency(conn), snapshot=os.path.basename(p)))
            conn.close()
        emit(res, lambda rs: "\n".join(f"## {r['snapshot']}\n\n" + "\n".join(md_concurrency(r)) + "\n" for r in rs))
        return 0
    if args.cmd == "summary":
        emit(summary(args.snapshot, manifest), md_summary)
        return 0
    conn, absent = open_snapshot(args.snapshot)
    guard(conn)
    _, entry = manifest_entry(manifest, args.snapshot)
    if args.cmd == "agents":
        emit(agents(conn), lambda o: "\n".join(md_agents(o)))
    elif args.cmd == "usage":
        emit(usage(conn), lambda o: "\n".join(md_usage(o)))
    elif args.cmd == "handoffs":
        res = handoffs(conn)
        if args.json:
            res["all"] = mentions(conn)
        emit(res, lambda o: "\n".join(md_handoffs(o)))
    elif args.cmd == "handoff":
        emit(handoff(conn, args.event), lambda o: "\n".join(md_handoff(o)))
    elif args.cmd == "replay":
        emit(replay(conn, args.threshold, args.basis), lambda o: "\n".join(md_replay(o)))
    elif args.cmd == "limits":
        emit(limits(conn, entry), lambda o: "\n".join(md_limits(o)))
    elif args.cmd == "coverage":
        emit(coverage(conn, absent), lambda o: "\n".join(md_coverage(o)))
    conn.close()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
