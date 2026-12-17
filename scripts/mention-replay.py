#!/usr/bin/env python3
"""Could a peer's @mention have reached its recipient while the recipient was still working?

A read-only replay over frozen schema-18 snapshots, through the same opening, views and guard as
scripts/run-evidence.py: nothing here reads a body, a seed, a filter or a cursor, and the
connection refuses any query that would. Standard library only; run it with `python3 -I`.

    python3 -I scripts/mention-replay.py run.sqlite [more.sqlite ...] [--manifest manifest.json] [--json]

For every direct @mention of one agent by another, it asks, in this order:

  1. was the recipient in a session when the mention was appended (by sequence number, never
     by milliseconds alone);
  2. in that session, after the mention, did the recipient make an Ekip call the log can see:
     a write (post, subscription, grant, spawn, undo, space). Its reply is the first place a
     notice could ride. Reads (query, fetch, inspect) leave no event and are invisible here;
  3. after that write, did the recipient make another write: a later decision a notice could
     still have informed. "strict" asks that the later write not be wrap-up (a subscription or
     a journal entry).

Each mention lands in one class: call-then-write, terminal-only, no-evidence, or not while
working, with every flag that weakens it beside it. An opportunity is only that: the snapshot
holds no per-call trace, so it shows neither delivery, nor that a notice would have been read,
nor that work would have changed, nor any time saved. Lead time is from the opportunity to the
recipient's next wake, a reference point even when the next digest omits it. Tool-call totals in a
close have no timestamps and are never used to place anything in time.
"""

import argparse
import importlib.util
import json
import os
import sys
from statistics import median

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("run_evidence", os.path.join(HERE, "run-evidence.py"))
ev = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ev)

CLASSES = ("call-then-write", "terminal-only", "no-evidence")
WRAP_UP = ("subscribe", "unsubscribe", "journal")
FLAGS = ("automatic", "scripted", "journal-space", "tainted-or-outside", "undone", "undo-unknown", "recipient-undone",
         "no-read-grant", "grants-unknown", "revoked-before-opportunity", "same-ms", "session-not-closed", "person-steer-first",
         "seen-in-session", "spawner-or-child", "hint-disagrees")
# the flags under which an opportunity is doubtful: the "clean" sensitivity drops them
DOUBT = ("automatic", "scripted", "tainted-or-outside", "undone", "undo-unknown", "recipient-undone", "no-read-grant", "grants-unknown",
         "revoked-before-opportunity", "same-ms", "session-not-closed")


def write_kind(conn, seq, space, owner, present):
    """What an event by the recipient is, from relational tables only: replay_hints is not needed.
    A table the snapshot lacks is skipped, and what it would have named stays "other"."""
    if space != "kernel":
        return "journal" if owner is not None else "post"
    for kind, sql in (("subscribe", "SELECT 1 FROM subs s JOIN events e ON e.id = s.id WHERE e.seq = ?"),
                      ("unsubscribe", "SELECT 1 FROM unsubs WHERE seq = ?"),
                      ("grant", "SELECT 1 FROM grants WHERE seq = ?"),
                      ("spawn", "SELECT 1 FROM agents WHERE seq = ?"),
                      ("undo", "SELECT 1 FROM undone WHERE seq = ?"),
                      ("space", "SELECT 1 FROM spaces s JOIN events e ON e.id = s.id WHERE e.seq = ?")):
        table = sql.split(" FROM ")[1].split()[0]
        if table in present and conn.execute(sql, (seq,)).fetchone():
            return kind
    return "other"


HINT_OF = {"post": "post", "journal": "post", "subscribe": "subscribe", "unsubscribe": "unsubscribe", "grant": "grant",
           "spawn": "agent", "undo": "undo", "space": "space"}


def has_table(conn, name):
    return ev.one(conn, "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = ?", name)["n"] > 0


def can_read(conn, key, space, at_seq, present):
    """A read grant on the space (or root) held by the key and recorded before `at_seq`, not
    undone before it, the holder's own record not undone. Ownership of a journal comes with a
    grant in the log, so it needs no case of its own. None: the snapshot has no grants table."""
    if "grants" not in present:
        return None
    if space == "kernel":
        return False
    if "undone" not in present:
        return ev.one(conn, """SELECT COUNT(*) AS n FROM grants g WHERE g.holder = ? AND g.seq < ?
            AND (g.what = 'root' OR (g.what = 'read' AND g.space = ?))""", key, at_seq, space)["n"] > 0
    return ev.one(conn, """SELECT COUNT(*) AS n FROM grants g WHERE g.holder = ? AND g.seq < ?
        AND (g.what = 'root' OR (g.what = 'read' AND g.space = ?))
        AND NOT EXISTS (SELECT 1 FROM undone u WHERE u.undid = g.id AND u.seq < ?)""", key, at_seq, space, at_seq)["n"] > 0


def mentions(conn, hints):
    out = []
    present = {r["name"] for r in ev.rows(conn, "SELECT name FROM sqlite_master WHERE type = 'table'")}
    present |= {"subs", "spaces"}  # open_snapshot stands in an empty one when absent
    base = ev.rows(conn, """SELECT m.event_id, m.seq, m.ms, m.writer_key, m.writer, m.target_key, m.target, m.target_agent, m.target_kind,
            m.status, m.journal, m.origin, m.tainted, m.open_wake_id, m.next_wake_id, m.next_wake_ms, p.space_id, m.space
        FROM v_mentions m JOIN v_posts p ON p.event_id = m.event_id ORDER BY m.seq, m.target_key""")
    autos = {r["event_id"]: r["kind"] for r in ev.rows(conn, "SELECT event_id, kind FROM v_auto_notices")}
    scripts = {r["key"] for r in ev.rows(conn, "SELECT key FROM agents WHERE script IS NOT NULL")}
    persons = {r["key"] for r in ev.rows(conn, "SELECT key FROM persons")}
    spawner = {r["key"]: r["by"] for r in ev.rows(conn, "SELECT key, by FROM agents")}
    for m in base:
        r = {k: m[k] for k in ("event_id", "seq", "ms", "writer", "target", "space", "status")}
        if m["target_kind"] != "agent":
            r["class"] = "not-a-peer:" + (m["status"] if m["status"] in ("to-person", "unknown-target") else "unknown-target")
            out.append(r)
            continue
        if m["writer_key"] == m["target_key"]:
            r["class"] = "not-a-peer:self"
            out.append(r)
            continue
        if m["origin"] == "person" or m["writer_key"] in persons:
            # a person's post already rides on the next call as a steer (node.rs, `steers`)
            r["class"] = "not-a-peer:person"
            out.append(r)
            continue
        if m["writer_key"] not in spawner:
            r["class"] = "not-a-peer:unknown-writer"
            out.append(r)
            continue
        flags = set()
        hint = hints.get(m["seq"]) if hints else None
        if autos.get(m["event_id"]) == "last-words" or (hint and hint["last_words_prefix"]):
            flags.add("automatic")
        if m["writer_key"] in scripts or m["target_key"] in scripts:
            flags.add("scripted")
        if m["journal"]:
            flags.add("journal-space")
        if m["tainted"] or m["origin"] == "outside":
            flags.add("tainted-or-outside")
        if "undone" not in present:
            flags.add("undo-unknown")
        elif ev.one(conn, "SELECT COUNT(*) AS n FROM undone WHERE undid = ?", m["event_id"])["n"]:
            flags.add("undone")
        if spawner.get(m["target_key"]) == m["writer_key"] or spawner.get(m["writer_key"]) == m["target_key"]:
            flags.add("spawner-or-child")
        readable = can_read(conn, m["target_key"], m["space_id"], m["seq"], present)
        if readable is None:
            flags.add("grants-unknown")
        elif not readable:
            flags.add("no-read-grant")
        r["next_wake_ms"] = m["next_wake_ms"]
        if m["open_wake_id"] is None:
            r["class"] = "not-while-working"
            r["flags"] = sorted(flags)
            out.append(r)
            continue
        s = ev.one(conn, "SELECT wake_seq, wake_ms, close_seq, close_ms, end_seq FROM t_sessions WHERE wake_id = ?", m["open_wake_id"])
        if s["close_seq"] is None:
            flags.add("session-not-closed")
        end = s["end_seq"] if s["end_seq"] is not None else 1 << 62
        # its record undone before this session ended: it may have been cut off mid-way
        if "undone" in present and ev.one(conn, """SELECT COUNT(*) AS n FROM undone u JOIN agents a ON a.id = u.undid
                WHERE a.key = ? AND u.seq < ?""", m["target_key"], end)["n"]:
            flags.add("recipient-undone")
        writes = ev.rows(conn, """SELECT e.seq, e.ms, e.space, sp.owner FROM events e LEFT JOIN spaces sp ON sp.id = e.space
            WHERE e.by = ? AND e.seq > ? AND e.seq < ? AND e.seq NOT IN (SELECT seq FROM proofs) ORDER BY e.seq""",
                             m["target_key"], m["seq"], end)
        for w in writes:
            w["kind"] = write_kind(conn, w["seq"], w["space"], w["owner"], present)
            h = hints.get(w["seq"]) if hints else None
            if h and h["kind"] not in (HINT_OF.get(w["kind"]), "other") and w["kind"] != "other":
                flags.add("hint-disagrees")
        writes = [w for w in writes if w["kind"] != "other"]
        r["session"] = {"wake_ms": s["wake_ms"], "close_ms": s["close_ms"]}
        r["writes_after"] = [{"kind": w["kind"], "ms": w["ms"]} for w in writes]
        if any(w["ms"] == m["ms"] for w in writes[:1]):
            flags.add("same-ms")
        if writes:
            first = writes[0]
            if readable and can_read(conn, m["target_key"], m["space_id"], first["seq"], present) is False:
                flags.add("revoked-before-opportunity")
            # a person's post in between would be shown first, as a steer
            if ev.one(conn, "SELECT COUNT(*) AS n FROM v_posts WHERE origin = 'person' AND seq > ? AND seq < ?", m["seq"], first["seq"])["n"]:
                flags.add("person-steer-first")
            r["opportunity_ms"] = first["ms"]
            r["lead_to_next_wake_ms"] = (m["next_wake_ms"] - first["ms"]) if m["next_wake_ms"] is not None else None
            r["left_in_session_ms"] = (s["close_ms"] - first["ms"]) if s["close_ms"] is not None else None
            later = writes[1:]
            r["class"] = "call-then-write" if later else "terminal-only"
            r["strict"] = any(w["kind"] not in WRAP_UP for w in later)
            r["carrier_kind"] = first["kind"]
            r["carrier_seq"] = first["seq"]
            if later:
                r["to_next_decision_ms"] = later[0]["ms"] - first["ms"]
        else:
            r["class"] = "no-evidence"
            r["strict"] = False
        # A later reference is evidence of the id only. It may come after the decision.
        if ev.one(conn, "SELECT COUNT(*) AS n FROM refs x JOIN events e ON e.seq = x.seq WHERE x.ref = ? AND e.by = ? AND e.seq > ? AND e.seq < ?",
                  m["event_id"], m["target_key"], m["seq"], end)["n"]:
            flags.add("seen-in-session")
        r["recipient_session"] = m["open_wake_id"]
        r["flags"] = sorted(flags)
        out.append(r)
    return out


def tally(ms):
    peer = [m for m in ms if not m["class"].startswith("not-a-peer")]
    working = [m for m in peer if m["class"] in CLASSES]
    t = {"mentions": len(ms), "direct_peer": len(peer), "while_working": len(working),
         "not_a_peer": {}, "classes": {c: sum(1 for m in working if m["class"] == c) for c in CLASSES},
         "flags": {f: sum(1 for m in peer if f in m.get("flags", [])) for f in FLAGS}}
    for m in ms:
        if m["class"].startswith("not-a-peer"):
            k = m["class"].split(":", 1)[1]
            t["not_a_peer"][k] = t["not_a_peer"].get(k, 0) + 1
    opp = [m for m in working if m["class"] == "call-then-write"]
    clean = [m for m in opp if not set(m["flags"]) & set(DOUBT)]
    t["sensitivity"] = {
        "lenient: any later write": len(opp),
        "strict: a later write that is not wrap-up": sum(1 for m in opp if m["strict"]),
        "lenient, doubtful dropped": len(clean),
        "strict, doubtful dropped": sum(1 for m in clean if m["strict"]),
        "strict, doubtful and referenced in session dropped": sum(1 for m in clean if m["strict"] and "seen-in-session" not in m["flags"]),
        "terminal-only counted as an opportunity": len(opp) + t["classes"]["terminal-only"],
    }
    # one notice per carrying reply: a burst on the same reply is one opportunity
    t["unique_carriers"] = len({(m["recipient_session"], m["carrier_seq"]) for m in opp})
    leads = sorted(m["lead_to_next_wake_ms"] for m in opp if m.get("lead_to_next_wake_ms") is not None)
    t["lead_to_next_wake_ms"] = {"n": len(leads), "no_later_wake": sum(1 for m in opp if m.get("lead_to_next_wake_ms") is None),
                                 "min": leads[0] if leads else None, "median": median(leads) if leads else None,
                                 "max": leads[-1] if leads else None}
    gaps = sorted(m["to_next_decision_ms"] for m in opp if m.get("to_next_decision_ms") is not None)
    t["to_next_decision_ms"] = {"n": len(gaps), "median": median(gaps) if gaps else None, "max": gaps[-1] if gaps else None}
    return t


def replay(path, manifest=None):
    conn, absent = ev.open_snapshot(path)
    ev.guard(conn)
    try:
        hints = {}
        if has_table(conn, "replay_hints"):
            hints = {r["seq"]: r for r in ev.rows(conn, "SELECT seq, kind, last_words_prefix FROM replay_hints")}
        name, entry = ev.manifest_entry(manifest, path)
        digest = ev.sha256(path)
        ms = mentions(conn, hints)
        sessions = ev.one(conn, "SELECT COUNT(*) AS n FROM v_sessions")["n"]
        return {"run": name or os.path.basename(path), "sha256_matches_manifest": (entry.get("sha256") == digest) if entry else None,
                "sessions": sessions, "absent_tables": absent, "hints": bool(hints), "tally": tally(ms), "mentions": ms}
    finally:
        conn.close()


def combine(reps):
    """All runs as one: counted again from every mention, so medians are over all of them."""
    allm = [dict(m, recipient_session=(r["run"], m.get("recipient_session"))) for r in reps for m in r["mentions"]]
    t = tally(allm)
    t["sessions"] = sum(r["sessions"] for r in reps)
    return t


def dur(ms):
    return ev.dur(ms)


def md(reps):
    lines = ["# Peer mentions while the recipient was working", "",
             "| Run | Sessions | Mentions | Direct peer | While working | Call then write | Terminal only | No evidence | Strict | Strict, clean |",
             "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for r in reps + ([{"run": "all", "tally": combine(reps), "sessions": sum(x["sessions"] for x in reps)}] if len(reps) > 1 else []):
        t = r["tally"]
        c, s = t["classes"], t["sensitivity"]
        lines.append(f"| {r['run']} | {r['sessions']} | {t['mentions']} | {t['direct_peer']} | {t['while_working']} | {c['call-then-write']} | "
                     f"{c['terminal-only']} | {c['no-evidence']} | {s['strict: a later write that is not wrap-up']} | {s['strict, doubtful dropped']} |")
    tot = combine(reps)
    lines += ["", "## Sensitivity (all runs)", ""] + [f"- {k}: {v}" for k, v in tot["sensitivity"].items()]
    lead, gap = tot["lead_to_next_wake_ms"], tot["to_next_decision_ms"]
    lines += [f"- distinct first writes (possible carrying replies before preview limits): {tot['unique_carriers']}",
              f"- potential lead over the next wake, from the first write: median {dur(lead['median'])}, range {dur(lead['min'])} to {dur(lead['max'])} "
              f"over {lead['n']}; {lead['no_later_wake']} with no later wake at all",
              f"- first write to the next write: median {dur(gap['median'])}, longest {dur(gap['max'])}, over {gap['n']}",
              "", "## Flags on direct peer mentions (all runs)", "", "- " + ", ".join(f"{k} {v}" for k, v in tot["flags"].items()),
              "- not a peer mention: " + (", ".join(f"{k} {v}" for k, v in sorted(tot["not_a_peer"].items())) or "none"), ""]
    lines += ["## Opportunities", ""]
    for r in reps:
        for m in r["mentions"]:
            if m["class"] not in CLASSES:
                continue
            extra = ""
            if m["class"] != "no-evidence":
                extra = (f"; first write was {m['carrier_kind']}, {dur(m['left_in_session_ms'])} left in the session, "
                         f"next wake {dur(m['lead_to_next_wake_ms']) + ' later' if m['lead_to_next_wake_ms'] is not None else 'never'}")
                if m.get("to_next_decision_ms") is not None:
                    extra += f", next write {dur(m['to_next_decision_ms'])} after it ({'strict' if m['strict'] else 'wrap-up only'})"
            lines.append(f"- {r['run']}: {m['writer']} to {m['target']} in {m['space']}: {m['class']}{extra}"
                         + (f" [{', '.join(m['flags'])}]" if m["flags"] else "") + f" (event {m['event_id']})")
    lines += ["", "What this cannot show: that a notice would have been delivered, read, acknowledged, changed work or saved "
                  "time. Reads leave no event, so a recipient that queried the log may have seen the post already; "
                  "\"no-evidence\" means no write after it, not that no call was made."]
    return "\n".join(lines)


def main(argv, out=sys.stdout):
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("snapshots", nargs="+")
    p.add_argument("--manifest")
    p.add_argument("--json", action="store_true")
    a = p.parse_args(argv)
    manifest = ev.load_manifest(a.manifest)
    if a.manifest:
        for path in a.snapshots:
            _, entry = ev.manifest_entry(manifest, path)
            if not entry or entry.get("sha256") != ev.sha256(path):
                print(f"Missing or mismatched snapshot in manifest: {os.path.basename(path)}", file=sys.stderr)
                return 1
    reps = [replay(s, manifest) for s in a.snapshots]
    if a.json:
        print(json.dumps({"runs": reps, "all": combine(reps)}, indent=2, sort_keys=True), file=out)
    else:
        print(md(reps), file=out)
    return 0 if all(r["sha256_matches_manifest"] is not False for r in reps) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
