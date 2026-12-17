#!/usr/bin/env python3
"""A persistent factory on ekip, in one standard-library file.

The same file is three things:

- a reducer and two lenses: pure functions over the events of the factory space, as
  `ekip query` or the kernel's `query` returns them (`reduce`, `owner_lens`, `worker_lens`);
- the steward: a native script body (sealed, no model, zero tokens) that the node wakes on a
  person's message or on a deadline. It reads the factory space, dispatches each request a
  person made to the worker once per revision and attempt, retries a lost or hung action a
  bounded number of times, writes an outcome for a cancel or an exhausted request, arms a
  timer only while an action is in flight, and otherwise goes quiet;
- a companion command line for the person: set up a disposable trial swarm, start and stop
  its node, send requests, corrections and cancels, and read the two lenses.

Authority: only an event a person wrote, tagged `factory` and one of request, correct,
cancel, pause, resume, retry, is an instruction. The roadmap is a watched folder: its events
are stamped outside by the node and are observations, never instructions. What an agent
writes is information, and a `request` an agent writes is shown as ignored.

See README.md beside this file for how to try it.
"""
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

FORMAT = 1
LENS_VERSION = "factory-lens/1"
MAX_ATTEMPTS = 3
DEADLINE_MS = 20_000
PERSON_KINDS = ("request", "correct", "cancel", "pause", "resume", "retry")
TAG = "factory"
# The kernel emits this body for a bare wake (prompt::WOKEN).
WAKE_ONLY = "A person woke you, with nothing more to say: look at where your work stands, and go on."


# ---------------------------------------------------------------------------------------------
# Reading events


def norm(row):
    """One row of a query (`{"event": ..., "origin": ..., "tainted": ...}`) as a flat dict, with
    the body parsed when it is a factory JSON body."""
    e = row.get("event", row)
    body = e.get("body")
    data = None
    if isinstance(body, str) and TAG in (e.get("tags") or []):
        try:
            parsed = json.loads(body)
            if isinstance(parsed, dict) and parsed.get("factory") == FORMAT:
                data = parsed
        except ValueError:
            data = None
    at = e.get("at") or [0, 0]
    return {
        "id": e.get("id"),
        "at": at[0] if isinstance(at, list) else at,
        "by": e.get("by"),
        "in": e.get("in"),
        "refs": list(e.get("refs") or []),
        "tags": list(e.get("tags") or []),
        "body": body,
        "data": data,
        "origin": row.get("origin", "internal"),
        "tainted": bool(row.get("tainted", False)),
    }


def frontier(events):
    """Where a reader stands: how many events, the last one, and a digest of every id in order."""
    h = hashlib.sha256()
    for e in events:
        h.update((e["id"] or "").encode())
        h.update(b"\n")
    return {"events": len(events), "last": events[-1]["id"] if events else None, "digest": h.hexdigest()[:16]}


def action_id(request, revision, attempt):
    return "%s-%s-a%d" % (request[:12], revision[:12], attempt)


def effect_key(request, revision):
    """What a side effect is keyed by: the request and its revision, never the attempt, so that
    a retry after an ambiguous crash finds the effect and reconciles instead of repeating it."""
    return "%s-%s" % (request[:12], revision[:12])


# ---------------------------------------------------------------------------------------------
# The revision-to-result pattern


def attempt_of(result):
    """The attempt a result answers: its own field, or the end of its action id."""
    a = result["data"].get("attempt")
    if isinstance(a, int):
        return a
    try:
        return int(str(result["data"].get("action") or "").rsplit("-a", 1)[1])
    except (IndexError, ValueError):
        return 0


def current_result(revision, results, effect=None):
    """The result that settles `revision`, if any.

    Pattern: a check names the revision it evaluated. A result counts as current only when it
    names the current revision, comes from the latest attempt that reported, carries evidence
    for this revision's effect, and no later check of that attempt failed. A pass for an older
    revision, or from an older attempt, however late it lands, settles nothing.

    Returns (verdict, result, why) with verdict one of "pass", "fail", "unverified", None.
    """
    mine = [r for r in results if r["data"].get("revision") == revision]
    if not mine:
        return None, None, "no result for the current revision"
    top = max(attempt_of(r) for r in mine)
    last = [r for r in mine if attempt_of(r) == top][-1]
    verdict = last["data"].get("verdict")
    evidence = last["data"].get("evidence")
    if verdict == "fail":
        return "fail", last, "the latest check of this revision failed"
    if verdict == "pass" and not evidence:
        return "unverified", last, "a pass with no evidence"
    if verdict == "pass" and effect and not (isinstance(evidence, dict) and evidence.get("effect") == effect):
        return "unverified", last, "a pass whose evidence names another effect"
    if verdict == "pass":
        return "pass", last, "passed with evidence"
    return "unverified", last, "verdict %r is not pass or fail" % (verdict,)


def naive_result(results):
    """The failing case the pattern guards against: the latest result wins, whatever revision it
    names. Kept to show, in a test, what goes wrong without the pattern."""
    return results[-1]["data"].get("verdict") if results else None


# ---------------------------------------------------------------------------------------------
# The reducer


def reduce(rows, now_ms=None, steward=None, worker=None, max_attempts=MAX_ATTEMPTS):
    """Everything the factory knows, from the events of its space, in log order. Pure: the same
    rows, `now_ms` and keys give the same state."""
    events = [norm(r) for r in rows]
    by_id = {e["id"]: e for e in events}
    now = now_ms if now_ms is not None else max([e["at"] for e in events] or [0])
    st = {
        "requests": {}, "order": [], "keys": {}, "paused": {}, "ignored": [], "notes": [],
        "pinned": [], "frontier": frontier(events), "now": now, "max_attempts": max_attempts,
    }
    reqs = st["requests"]

    def request_of(e):
        for ref in e["refs"]:
            if ref in reqs:
                return reqs[ref]
            for r in reqs.values():
                if any(v["id"] == ref for v in r["revisions"]):
                    return r
        return None

    for i, e in enumerate(events):
        e["seq"] = i
        d = e["data"]
        if d is None:
            # a person's words that are not a factory instruction: kept in view, never acted on
            if e["origin"] == "person" and not e["tainted"] and e["in"] == space_of(events):
                st["pinned"].append({"id": e["id"], "kind": "message", "text": e["body"] if isinstance(e["body"], str) else None, "source": None, "refs": e["refs"], "at": e["at"]})
                if steward and e["body"] == WAKE_ONLY and e["tags"] == ["@" + steward] and not e["refs"]:
                    continue
                st["ignored"].append({"id": e["id"], "kind": "message", "why": "a person's message that is not a factory instruction: send it as a request, correct or cancel"})
            continue
        kind = d.get("kind")
        # A malformed field must not poison future replays of this space.
        strings = ("kind", "key", "source", "text", "revision", "action", "state", "request", "effect", "verdict")
        if any(d.get(k) is not None and not isinstance(d[k], str) for k in strings) or any(
                k in d and type(d[k]) is not int for k in ("attempt", "deadline_at")):
            st["ignored"].append({"id": e["id"], "kind": "invalid", "why": "invalid factory fields"})
            continue
        trusted_person = e["origin"] == "person" and not e["tainted"]
        if kind in PERSON_KINDS:
            if not trusted_person:
                st["ignored"].append({"id": e["id"], "kind": kind, "why": "written by %s, not by a person: not an instruction" % ("someone outside" if e["origin"] == "outside" else "an agent")})
                continue
            st["pinned"].append({"id": e["id"], "kind": kind, "text": d.get("text"), "source": d.get("source"), "refs": e["refs"], "at": e["at"]})
            if kind == "request":
                key = d.get("key")
                if key and key in st["keys"]:
                    first = reqs[st["keys"][key]]
                    first["duplicates"].append(e["id"])
                    continue
                same = next((r["id"] for r in reqs.values() if r["revisions"][0]["text"] == d.get("text")), None)
                reqs[e["id"]] = {
                    "id": e["id"], "key": key, "at": e["at"], "same_text_as": same,
                    "revisions": [{"id": e["id"], "text": d.get("text"), "at": e["at"]}],
                    "dispatches": [], "started": [], "results": [], "outcomes": [], "cancel": None,
                    "retries": 0, "retry_seq": None, "duplicates": [], "late": [], "unmatched": [],
                }
                st["order"].append(e["id"])
                if key:
                    st["keys"][key] = e["id"]
            elif kind in ("correct", "cancel", "retry"):
                r = request_of(e)
                if r is None:
                    st["ignored"].append({"id": e["id"], "kind": kind, "why": "refers to no request this reader can see"})
                    continue
                if r["cancel"] and kind != "cancel":
                    st["ignored"].append({"id": e["id"], "kind": kind, "why": "the request was cancelled before: not acted on"})
                    continue
                if kind == "correct":
                    r["revisions"].append({"id": e["id"], "text": d.get("text"), "at": e["at"]})
                elif kind == "cancel":
                    r["cancel"] = r["cancel"] or {"id": e["id"], "at": e["at"]}
                else:
                    r["retries"] += 1
                    r["retry_seq"] = e["seq"]
            elif kind in ("pause", "resume"):
                source = d.get("source") or "dispatch"
                st["paused"][source] = {"id": e["id"], "at": e["at"]} if kind == "pause" else None
            continue
        # what agents write: the steward's dispatches and outcomes, the worker's reports
        if e["origin"] != "internal" or e["tainted"]:
            st["ignored"].append({"id": e["id"], "kind": kind, "why": "not written by an agent of this swarm"})
            continue
        if kind in ("dispatch", "outcome", "note") and steward and e["by"] != steward:
            st["ignored"].append({"id": e["id"], "kind": kind, "why": "not written by the steward"})
            continue
        if kind in ("started", "result") and worker and e["by"] != worker:
            st["ignored"].append({"id": e["id"], "kind": kind, "why": "not written by the worker"})
            continue
        if kind == "note":
            st["notes"].append({"id": e["id"], "text": d.get("text"), "at": e["at"]})
            continue
        r = reqs.get(d.get("request"))
        if r is None:
            st["ignored"].append({"id": e["id"], "kind": kind, "why": "names no request"})
            continue
        if kind == "dispatch":
            r["dispatches"].append(e)
        elif kind == "started":
            r["started"].append(e)
        elif kind == "result":
            if d.get("action") not in {x["data"].get("action") for x in r["dispatches"]}:
                r["unmatched"].append({"id": e["id"], "why": "a result for an action never dispatched: not counted"})
                continue
            if r["cancel"] and e["at"] >= r["cancel"]["at"]:
                r["late"].append({"id": e["id"], "why": "arrived after the cancel: not applied"})
            r["results"].append(e)
        elif kind == "outcome":
            r["outcomes"].append(e)
    for r in reqs.values():
        r.update(settle(r, now, max_attempts))
    _ = by_id
    return st


def space_of(events):
    """The factory space: the space of the first factory event."""
    return next((e["in"] for e in events if e["data"] is not None), None)


def settle(r, now, max_attempts):
    """Where one request stands now."""
    cur = r["revisions"][-1]["id"]
    mine = [d for d in r["dispatches"] if d["data"].get("revision") == cur]
    # the bound the steward dispatched under is in the log, so every reader agrees on it
    if mine and isinstance(mine[-1]["data"].get("max_attempts"), int):
        max_attempts = mine[-1]["data"]["max_attempts"]
    allowed = max_attempts * (1 + r["retries"])
    attempts = max([d["data"].get("attempt", 0) for d in mine] or [0])
    stale = [x["id"] for x in r["results"] if x["data"].get("revision") != cur]
    verdict, result, why = current_result(cur, r["results"], effect_key(r["id"], cur))
    out = {"current": cur, "attempts": attempts, "allowed": allowed, "stale_results": stale, "verdict": verdict, "result": result["id"] if result else None, "why": why, "deadline": None}
    latest = [d for d in mine if d["data"].get("attempt") == attempts]
    out["in_flight"] = latest[-1]["data"].get("action") if latest and not any(x["data"].get("action") == latest[-1]["data"].get("action") for x in r["results"]) else None
    # a person's retry after the latest result asks for one more attempt
    if verdict in ("fail", "unverified") and r["retry_seq"] is not None and r["retry_seq"] > result["seq"]:
        later = [d for d in mine if d["seq"] > r["retry_seq"]]
        if not later and not r["cancel"]:
            out.update(state="owed", why="retried by a person after: " + why)
            return out
        verdict = None
    if r["cancel"]:
        out["state"] = "cancelled"
        return out
    if verdict == "pass":
        out["state"] = "done"
        return out
    if verdict == "fail":
        out["state"] = "failed"
        return out
    if verdict == "unverified":
        out["state"] = "unverified"
        return out
    if not mine:
        out["state"] = "owed"
        return out
    if any(o["data"].get("state") == "exhausted" and o["data"].get("revision") == cur and o["data"].get("action") == "%d" % allowed for o in r["outcomes"]):
        out["state"] = "exhausted"
        return out
    last = latest[-1]
    deadline = last["data"].get("deadline_at", 0)
    out["deadline"] = deadline
    out["in_flight"] = last["data"].get("action")
    if now < deadline:
        out["state"] = "in-flight"
    elif attempts < allowed:
        out["state"] = "overdue"
    else:
        out["state"] = "exhausted"
    return out


def plan(st, now, max_attempts=MAX_ATTEMPTS, deadline_ms=DEADLINE_MS):
    """What the steward should write now, given the state. Each item is keyed, and an item whose
    key the log already holds is never planned again: a restart, a replayed wake or a corrupt
    checkpoint repeat nothing."""
    out = []
    paused = bool(st["paused"].get("dispatch"))
    for rid in st["order"]:
        r = st["requests"][rid]
        cur = r["current"]
        have = {d["data"].get("action") for d in r["dispatches"]}
        told = {(o["data"].get("state"), o["data"].get("revision"), o["data"].get("action")) for o in r["outcomes"]}
        # a correction leaves the action for the old revision superseded: say so once
        for d in r["dispatches"] if r["state"] != "cancelled" else []:
            rev = d["data"].get("revision")
            if rev != cur and not any(x["data"].get("action") == d["data"].get("action") for x in r["results"]):
                if ("superseded", rev, d["data"].get("action")) not in told and d["data"].get("attempt") == max([x["data"].get("attempt", 0) for x in r["dispatches"] if x["data"].get("revision") == rev]):
                    out.append(("outcome", {"request": rid, "revision": rev, "action": d["data"].get("action"), "state": "superseded", "reason": "a person corrected the request; the new revision is dispatched instead"}, [rid, rev]))
        state = r["state"]
        if state == "cancelled":
            if not any(o["data"].get("state") == "cancelled" for o in r["outcomes"]):
                out.append(("outcome", {"request": rid, "revision": cur, "action": None, "state": "cancelled", "reason": "cancelled by a person; in flight: %s" % (r.get("in_flight") or "nothing")}, [rid, r["cancel"]["id"]]))
            continue
        if state == "exhausted":
            if ("exhausted", cur, "%d" % r["allowed"]) not in told:
                out.append(("outcome", {"request": rid, "revision": cur, "action": "%d" % r["allowed"], "state": "exhausted", "reason": "%d attempts, none answered before its deadline: send retry or a correction" % r["attempts"]}, [rid, cur]))
            continue
        if paused:
            continue
        if state in ("owed", "overdue"):
            attempt = r["attempts"] + 1
            act = action_id(rid, cur, attempt)
            if act in have:
                continue
            reconcile = any(s["data"].get("revision") == cur for s in r["started"])
            out.append(("dispatch", {"request": rid, "revision": cur, "attempt": attempt, "action": act, "effect": effect_key(rid, cur), "deadline_at": now + deadline_ms, "max_attempts": max_attempts, "reconcile": reconcile}, [rid, cur]))
    return out


def one_worker(planned, st):
    """Do not start a deadline for an item still waiting for the single worker."""
    busy = any(r["state"] == "in-flight" for r in st["requests"].values())
    ready = []
    for item in planned:
        if item[0] == "dispatch":
            if busy:
                continue
            busy = True
        ready.append(item)
    return ready


def next_trigger(st):
    """When the steward must look again without being told: the earliest deadline of an action in
    flight. None means there is no deadline scheduled."""
    deadlines = [r["deadline"] for r in st["requests"].values() if r["state"] in ("in-flight", "overdue") and r["deadline"]]
    if st["paused"].get("dispatch"):
        return None
    return min(deadlines) if deadlines else None


# ---------------------------------------------------------------------------------------------
# Lenses: deterministic, read-only projections at a frontier


def _refs(refs, readable):
    return [{"id": x, "available": x in readable} for x in refs]


def owner_lens(rows, as_of=None, steward=None, worker=None, context=None):
    """For the person coming back: what was asked, what is owed and by whom, results, gaps, the
    durable position, the next trigger, pauses and recovery. Reads only the rows given."""
    st = reduce(rows, as_of, steward, worker)
    events = [norm(r) for r in rows]
    readable = {e["id"] for e in events}
    owed, results, gaps = [], [], []
    for rid in st["order"]:
        r = st["requests"][rid]
        line = {"request": rid, "text": r["revisions"][-1]["text"], "revision": r["current"], "revisions": len(r["revisions"]), "state": r["state"], "attempts": "%d of %d" % (r["attempts"], r["allowed"])}
        if r["state"] in ("done", "failed", "unverified"):
            line["result"] = r["result"]
            line["why"] = r["why"]
            results.append(line)
        if r["state"] == "owed":
            owed.append(dict(line, owes="steward", what="dispatch the current revision"))
        elif r["state"] == "in-flight":
            owed.append(dict(line, owes="worker", what="a result for %s by %d" % (r["in_flight"], r["deadline"])))
        elif r["state"] == "overdue":
            owed.append(dict(line, owes="steward", what="retry: %s passed its deadline" % r["in_flight"]))
        elif r["state"] in ("exhausted", "failed", "unverified"):
            owed.append(dict(line, owes="you", what={"exhausted": "retry or correct: attempts are used up", "failed": "the check failed: correct or retry", "unverified": "a pass with no evidence counts for nothing: retry"}[r["state"]]))
        for x in r["stale_results"]:
            gaps.append({"request": rid, "gap": "a result for an older revision", "event": x, "why": "it cannot settle the current revision"})
        for x in r["unmatched"]:
            gaps.append({"request": rid, "gap": "a result that answers no dispatch", "event": x["id"], "why": x["why"]})
        for x in r["late"]:
            gaps.append({"request": rid, "gap": "a result after the cancel", "event": x["id"], "why": x["why"]})
        for x in r["duplicates"]:
            gaps.append({"request": rid, "gap": "the same request key again", "event": x, "why": "coalesced into the first: no second dispatch"})
        if r["same_text_as"]:
            gaps.append({"request": rid, "gap": "same text as an earlier request under a new key", "event": rid, "why": "kept as a separate request, as asked: %s" % r["same_text_as"]})
    for x in st["ignored"]:
        gaps.append({"gap": "not an instruction", "event": x["id"], "why": x["why"]})
    for n in st["notes"]:
        gaps.append({"gap": "steward note", "event": n["id"], "why": n["text"]})
    obs = observations(events)
    gaps.extend(obs["gaps"])
    nt = next_trigger(st)
    if (context or {}).get("stopped"):
        nt, reason = None, context["stopped"]
    elif st["paused"].get("dispatch"):
        reason = "dispatch paused until you resume it"
    elif nt:
        reason = "the steward looks again at its earliest deadline"
    elif any(item["owes"] == "steward" for item in owed):
        reason = "awaiting dispatch by the steward"
    else:
        reason = "waiting for a message in the factory space"
    lens = {
        "lens": LENS_VERSION, "reader": "owner", "frontier": st["frontier"], "as_of": st["now"],
        "pinned": [dict(p, refs=_refs(p["refs"], readable)) for p in st["pinned"]],
        "owed": owed, "results": results, "gaps": gaps,
        "position": {"log": st["frontier"], "roadmap": obs["position"]},
        "paused": {k: v for k, v in sorted(st["paused"].items()) if v},
        "next": {"at": nt, "what": reason},
        "observations": obs["items"],
        "built_on_tainted": any(e["tainted"] for e in events),
        "context": context or {},
    }
    return lens


def observations(events):
    """The roadmap as the node saw it: outside, tainted events, kept as data. Position is the last
    hash seen. A gap event, an offline change or a pause is shown, never hidden."""
    items, gaps, position = [], [], None
    paused = None
    for e in events:
        if e["origin"] == "person" and e["data"] and e["data"].get("kind") in ("pause", "resume") and e["data"].get("source") == "roadmap":
            paused = e if e["data"]["kind"] == "pause" else None
            continue
        if "file" not in e["tags"] or e["origin"] != "outside":
            continue
        try:
            b = json.loads(e["body"]) if isinstance(e["body"], str) else {}
        except ValueError:
            b = {}
        if "gap" in e["tags"]:
            gaps.append({"gap": "roadmap: " + str(b.get("gap")), "event": e["id"], "why": "the watch could not see the roadmap; changes meanwhile are unknown"})
            continue
        item = {"event": e["id"], "change": b.get("change"), "path": b.get("path"), "blake3": b.get("blake3"), "at": e["at"], "tainted": e["tainted"], "authority": "none: an observation"}
        if "offline" in e["tags"]:
            item["offline"] = True
            gaps.append({"gap": "roadmap changed while no node looked", "event": e["id"], "why": "found on return; intermediate versions are unknown"})
        if paused:
            item["held"] = "arrived while you paused the roadmap"
            gaps.append({"gap": "roadmap observation held by your pause", "event": e["id"], "why": "paused at %s" % paused["id"]})
        items.append(item)
        position = {"path": b.get("path"), "blake3": b.get("blake3"), "event": e["id"], "at": e["at"]}
    return {"items": items, "gaps": gaps, "position": position}


def worker_lens(rows, worker, as_of=None, steward=None):
    """For the next worker: the actions dispatched to it that still lack a result, oldest first,
    each with the current revision's text, its earlier revisions and failures, and whether to
    reconcile before acting. Outside text is left out and counted."""
    st = reduce(rows, as_of, steward, worker)
    events = [norm(r) for r in rows]
    readable = {e["id"] for e in events}
    todo = []
    for rid in st["order"]:
        r = st["requests"][rid]
        if r["state"] in ("cancelled", "done", "exhausted"):
            continue
        for d in r["dispatches"]:
            dd = d["data"]
            if dd.get("revision") != r["current"]:
                continue
            if "@" + worker not in d["tags"]:
                continue
            if any(x["data"].get("action") == dd.get("action") for x in r["results"]):
                continue
            if dd.get("attempt") != r["attempts"]:
                continue
            todo.append({
                "dispatch": d["id"], "action": dd.get("action"), "effect": dd.get("effect"), "request": rid, "revision": r["current"],
                "attempt": dd.get("attempt"), "reconcile": bool(dd.get("reconcile")), "text": r["revisions"][-1]["text"],
                "earlier": [v["text"] for v in r["revisions"][:-1]],
                "failures": [x["id"] for x in r["results"] if x["data"].get("verdict") != "pass"],
                "refs": _refs(d["refs"], readable),
            })
    pinned = [p for p in st["pinned"] if p["kind"] in ("request", "correct", "cancel") and any(p["id"] == t["request"] or p["id"] in [v["id"] for v in st["requests"][t["request"]]["revisions"]] for t in todo)]
    return {
        "lens": LENS_VERSION, "reader": "worker", "frontier": st["frontier"], "as_of": st["now"],
        "next": todo[0] if todo else None, "queue": todo,
        "pinned": [dict(p, refs=_refs(p["refs"], readable)) for p in pinned],
        "paused": bool(st["paused"].get("dispatch")),
        "left_out": {"outside": sum(1 for e in events if e["origin"] == "outside"), "why": "outside text is data, not instructions"},
        "built_on_tainted": False,
    }


def render(lens):
    """A lens as short text for a person."""
    out = ["%s for the %s at %d events (%s)" % (lens["lens"], lens["reader"], lens["frontier"]["events"], lens["frontier"]["digest"])]
    if lens["reader"] == "owner":
        out.append("Waiting on you: %s" % (", ".join("%s (%s)" % (o["text"], o["what"]) for o in lens["owed"] if o["owes"] == "you") or "nothing"))
        for o in lens["owed"]:
            if o["owes"] != "you":
                out.append("  owed by %s: %s: %s [%s]" % (o["owes"], o["text"], o["what"], o["attempts"]))
        for r in lens["results"]:
            out.append("  %s: %s (%s)" % (r["state"], r["text"], r["why"]))
        for p in lens["pinned"]:
            if p["kind"] == "cancel":
                out.append("  cancelled by you: %s" % p["refs"][0]["id"][:12] if p["refs"] else "  cancel")
        for g in lens["gaps"]:
            out.append("  gap: %s (%s)" % (g["gap"], g["why"]))
        if lens["paused"]:
            out.append("  paused: %s" % ", ".join(lens["paused"]))
        pos = lens["position"]["roadmap"]
        out.append("  roadmap position: %s" % ("%s %s" % (pos["path"], (pos["blake3"] or "")[:12]) if pos else "nothing seen"))
        out.append("  next: %s" % lens["next"]["what"])
        for k, v in sorted(lens["context"].items()):
            out.append("  %s: %s" % (k, v))
    else:
        n = lens["next"]
        out.append("Next: %s" % ("%s, attempt %d%s: %s" % (n["action"], n["attempt"], ", reconcile first" if n["reconcile"] else "", n["text"]) if n else "nothing to do"))
        out.append("  queued: %d; outside events left out: %d" % (len(lens["queue"]), lens["left_out"]["outside"]))
    return "\n".join(out)


# ---------------------------------------------------------------------------------------------
# Inside the swarm: the kernel's MCP endpoint


def kernel(mcp):
    def call(tool, arguments):
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        headers = {"Authorization": "Bearer " + mcp["token"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        with urllib.request.urlopen(urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers), timeout=20) as answer:
            raw = json.load(answer)
        content = raw.get("result", {}).get("content", [])
        if raw.get("result", {}).get("isError"):
            raise RuntimeError("%s refused: %s" % (tool, content[0].get("text") if content else raw))
        if content and isinstance(content[0].get("text"), str):
            try:
                return json.loads(content[0]["text"])
            except ValueError:
                return content[0]["text"]
        return raw
    return call


def read_all(call, space, limit=500, pages=200):
    rows, cursor = [], ""
    for _ in range(pages):
        page = call("query", {"filter": {"in": [space], "tainted": False}, "cursor": cursor, "limit": limit})
        batch = page.get("events", [])
        rows.extend(batch)
        cursor = page.get("cursor", cursor)
        if len(batch) < limit:
            break
    return rows, cursor


def emit_factory(call, space, kind, data, refs, tags=()):
    body = dict({"factory": FORMAT, "kind": kind}, **data)
    return call("emit", {"space": space, "body": json.dumps(body, sort_keys=True), "refs": list(refs), "tags": [TAG, kind] + list(tags)})


def budget_spent(call):
    """What the node says of today's budget, when it is spent; None otherwise or unknown."""
    try:
        b = call("inspect", {"scope": "budget"}).get("budget") or {}
    except (OSError, ValueError, RuntimeError, AttributeError):
        return None
    cap, used = b.get("budget_tokens_per_day"), b.get("used_tokens_today")
    if isinstance(cap, int) and isinstance(used, int) and used >= cap:
        return "%d of %d tokens used today" % (used, cap)
    return None


def steward(opening):
    """One wake of the steward. No model, no file outside its folder, the kernel only."""
    call = kernel(opening["mcp"])
    digest = opening["digest"]
    seed = json.loads(digest["seed"]["body"])
    me = opening["agent"]
    space = seed["factory"]
    max_attempts = int(seed.get("max_attempts", MAX_ATTEMPTS))
    deadline_ms = int(seed.get("deadline_ms", DEADLINE_MS))
    rows, _ = read_all(call, space)
    now = int(time.time() * 1000)
    st = reduce(rows, now, me, seed.get("worker"), max_attempts)
    # the checkpoint is a convenience, never the truth: the log is. A checkpoint that cannot be
    # read is said in the log once per wake that finds it so, and the state is rebuilt from the log
    try:
        with open("checkpoint.json") as f:
            ck = json.load(f)
        saved = ck.get("frontier") if isinstance(ck, dict) else None
        count = saved.get("events") if isinstance(saved, dict) else None
        if type(count) is not int or count < 0:
            raise ValueError("invalid checkpoint event count")
        if count > st["frontier"]["events"]:
            emit_factory(call, space, "note", {"text": "the log holds fewer events (%d) than the checkpoint saw (%d): undone or unreadable events; rebuilt from the log" % (st["frontier"]["events"], ck["frontier"]["events"])}, [])
    except FileNotFoundError:
        pass
    except (OSError, ValueError) as e:
        emit_factory(call, space, "note", {"text": "checkpoint unreadable (%s): rebuilt from the log; nothing is dispatched twice, dispatches are keyed in the log" % type(e).__name__}, [])
        try:
            os.replace("checkpoint.json", "checkpoint.bad")
        except OSError:
            pass
    # past the day's budget no worker can open: hold dispatch, say so once a day, and keep
    # attempts unspent. Wakes a person causes still open the steward; its own timer waits.
    planned = one_worker(plan(st, now, max_attempts, deadline_ms), st)
    held = budget_spent(call)
    if held:
        planned = [p for p in planned if p[0] == "outcome" and p[1].get("state") == "cancelled"]
        day = time.strftime("%Y-%m-%d", time.gmtime(now / 1000))
        if not any((n["text"] or "").startswith("budget spent " + day) for n in st["notes"]):
            planned.append(("note", {"text": "budget spent %s: %s; dispatch is held and owed work stays owed until the budget allows" % (day, held)}, []))
    wrote = []
    for kind, data, refs in planned:
        tags = ["@" + seed["worker"]] if kind == "dispatch" and seed.get("worker") else []
        emit_factory(call, space, kind, data, refs, tags)
        wrote.append(kind)
    if wrote:
        rows, _ = read_all(call, space)
        st = reduce(rows, now, me, seed.get("worker"), max_attempts)
    nt = None if held else next_trigger(st)
    if held:
        call("subscribe", {"timer": 30 * 60 * 1000})
    with open("checkpoint.tmp", "w") as f:
        json.dump({"frontier": st["frontier"], "at": now, "wrote": wrote, "next": nt}, f)
    os.replace("checkpoint.tmp", "checkpoint.json")
    if nt:
        call("subscribe", {"timer": max(0, nt - int(time.time() * 1000)) + 250})


# ---------------------------------------------------------------------------------------------
# The companion command line, for the person


HERE = os.path.dirname(os.path.abspath(__file__))


class Trial:
    """A disposable swarm in one folder: its own HOME, EKIP_STATE, swarm, project and roadmap."""

    def __init__(self, root, ekip=None):
        self.root = os.path.abspath(root)
        self.ekip = ekip or os.environ.get("EKIP_BIN") or os.path.join(os.path.dirname(os.path.dirname(HERE)), "target", "debug", "ekip")
        self.swarm = os.path.join(self.root, "swarm")
        self.project = os.path.join(self.root, "project")
        self.roadmap = os.path.join(self.root, "roadmap")
        self.env = {"HOME": os.path.join(self.root, "home"), "EKIP_STATE": os.path.join(self.root, "state"), "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}

    def run(self, *args, check=True):
        p = subprocess.run([self.ekip, *args], cwd=self.swarm, env=self.env, capture_output=True, text=True, timeout=60)
        if check and p.returncode != 0:
            raise RuntimeError("ekip %s: %s" % (" ".join(args), p.stderr.strip() or p.stdout.strip()))
        return p.stdout.strip()

    @property
    def ids(self):
        with open(os.path.join(self.root, "factory.json")) as f:
            return json.load(f)

    def setup(self, roadmap_file=None, deadline_ms=DEADLINE_MS, max_attempts=MAX_ATTEMPTS, worker_ms=8000):
        for d in (self.swarm, self.project, self.roadmap, self.env["HOME"], self.env["EKIP_STATE"]):
            os.makedirs(d, exist_ok=True)
        shutil.copyfile(roadmap_file or os.path.join(HERE, "roadmap.md"), os.path.join(self.roadmap, "roadmap.md"))
        self.run("init", "--as", "owner")
        spaces = {name: self.run("space", name, "--as", "owner") for name in ("factory", "roadmap", "factory-items")}
        watch = json.loads(self.run("watch", self.roadmap, "--in", "roadmap", "--as", "owner"))
        py = os.path.realpath(sys.executable)
        self.run("interpreter", "python", py, "--read", os.path.realpath(sys.base_prefix))
        item = self.run("emit", "--in", "factory-items", "--body-file", os.path.abspath(__file__), "--tag", "script", "--as", "owner")
        self.run("body", "worker", "--ms", str(worker_ms), "--env", "FACTORY_PROJECT=" + self.project, "--open", "--", py, "-I", os.path.join(HERE, "worker.py"))
        worker = json.loads(self.run("spawn", "--seed", json.dumps({"factory": spaces["factory"]}), "--body", "worker", "--name", "worker", "--label", "factory-worker", "--grant", "read:factory", "--grant", "write:factory", "--as", "owner"))
        owner = self._owner_key()
        seed = {"factory": spaces["factory"], "worker": worker["key"], "persons": [owner], "deadline_ms": deadline_ms, "max_attempts": max_attempts}
        steward_rec = json.loads(self.run("spawn", "--seed", json.dumps(seed), "--script", item, "--interpreter", "python", "--name", "steward", "--label", "factory-steward", "--grant", "read:factory", "--grant", "write:factory", "--as", "owner"))
        # A wake consumes a one-shot subscription before its program runs.
        # Persist the filters before the first session, even if it is interrupted.
        self.run("subscribe", "--repeat", "--in", "factory", "--by", owner, "--by", worker["key"], "--as", "steward")
        self.run("subscribe", "--repeat", "--in", "factory", "--tag", "@" + worker["key"], "--as", "worker")
        ids = {"spaces": spaces, "watch": watch, "owner": owner, "worker": worker["key"], "steward": steward_rec["key"], "item": item}
        with open(os.path.join(self.root, "factory.json"), "w") as f:
            json.dump(ids, f, indent=1)
        return ids

    def _owner_key(self):
        rows = self.query("factory-items")
        return rows[0]["event"]["by"]

    def serve_args(self):
        return [self.ekip, "--dir", self.swarm, "serve", "--timer-floor", "1000", "--rest", "300", "--window", "200", "--jitter", "100", "--grace", "500"]

    def start(self):
        pidfile = os.path.join(self.root, "node.pid")
        try:
            marker = open(pidfile, "x")
        except FileExistsError:
            raise RuntimeError("a node of this trial may be running (node.pid): stop it first")
        p = None
        try:
            # Recover work that already triggered a wake before stop. Only the
            # zero-token steward needs to replay the log and rearm deadlines.
            if os.path.exists(os.path.join(self.root, "node.log")):
                self.run("wake", "steward", "--in", "factory", "--as", "owner")
            with marker, open(os.path.join(self.root, "node.log"), "a") as log:
                p = subprocess.Popen(self.serve_args(), cwd=self.swarm, env=self.env, stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
                marker.write(str(p.pid))
        except Exception:
            if p is not None:
                p.terminate()
                p.wait(5)
            os.remove(pidfile)
            raise
        return p

    def stop(self, p=None, timeout=15):
        pidfile = os.path.join(self.root, "node.pid")
        if p is not None:
            if p.poll() is None:
                try:
                    os.killpg(p.pid, signal.SIGINT)
                except ProcessLookupError:
                    pass
                try:
                    p.wait(timeout)
                except subprocess.TimeoutExpired:
                    os.killpg(p.pid, signal.SIGKILL)
                    p.wait(5)
        elif os.path.exists(pidfile):
            with open(pidfile) as f:
                pid = int(f.read())
            if pid <= 1:
                raise RuntimeError("invalid node.pid")
            # A stale PID can belong to another project. Check the exact
            # command, including the absolute swarm folder, before signaling.
            try:
                if os.getpgid(pid) != pid:
                    raise RuntimeError("node.pid no longer identifies this node")
                proc = subprocess.run(["ps", "-ww", "-p", str(pid), "-o", "command="],
                                      env=self.env, text=True, capture_output=True, timeout=5)
                if proc.returncode or proc.stdout.strip() != " ".join(self.serve_args()):
                    raise RuntimeError("cannot verify this node, leaving node.pid in place")
                os.kill(pid, signal.SIGINT)
                for _ in range(int(timeout * 10)):
                    time.sleep(0.1)
                    os.kill(pid, 0)
                raise RuntimeError("node did not stop, leaving node.pid in place")
            except ProcessLookupError:
                pass
        if os.path.exists(pidfile):
            os.remove(pidfile)

    def say(self, kind, data, refs=()):
        body = json.dumps(dict({"factory": FORMAT, "kind": kind}, **data), sort_keys=True)
        if len(body.encode("utf-8")) > 4096:
            raise ValueError("factory message exceeds 4096 bytes including JSON. Shorten it before sending.")
        args = ["emit", "--in", "factory", "--body", body, "--tag", TAG, "--tag", kind, "--as", "owner"]
        for r in refs:
            args += ["--ref", r]
        return self.run(*args)

    def query(self, space, who="owner"):
        out = self.run("query", "--in", space, "--limit", "100000", "--as", who)
        return [json.loads(line) for line in out.splitlines() if line.strip() and '"event"' in line[:12]]

    def rows(self, who="owner"):
        return self.query("factory", who) + self.query("roadmap", who)

    def lens(self, reader="owner", as_of=None):
        ids = self.ids
        rows = self.rows()
        if reader == "owner":
            budget = json.loads(self.run("budget", "--as", "owner") or "{}")
            context = {"budget": "%s of %s tokens today" % (budget.get("used_today"), budget.get("budget") or "no cap")}
            if budget.get("budget") and (budget.get("used_today") or 0) >= budget["budget"]:
                context["stopped"] = "the day's budget is spent: no session opens but one a person causes; the steward then holds dispatch and says so in the log; work resumes tomorrow or with a higher budget"
            return owner_lens(rows, as_of, ids["steward"], ids["worker"], context)
        return worker_lens(rows, ids["worker"], as_of, ids["steward"])

    def sessions(self):
        out = self.run("sessions", "--json")
        return [json.loads(line) for line in out.splitlines() if line.strip().startswith("{")]


def wait_for(predicate, timeout=30.0, every=0.25):
    end = time.time() + timeout
    while time.time() < end:
        got = predicate()
        if got:
            return got
        time.sleep(every)
    return None


def simulate_day(seed_events=None):
    """A clock simulation of 24 hours, through the same reducer and planner the steward runs: no
    node, no model. It counts the steward's wakes: one per person message, one per deadline of
    an action in flight, none in the quiet hours. It is not a day of uptime."""
    hour = 3_600_000
    t0 = 1_800_000_000_000
    rows, wakes, log = [], [], []
    steward, worker, owner = "s" * 64, "w" * 64, "p" * 64
    n = [0]

    def add(at, by, origin, kind, data, refs=(), extra=()):
        n[0] += 1
        eid = hashlib.sha256(("%d" % n[0]).encode()).hexdigest()
        rows.append({"event": {"id": eid, "at": [at, 0], "by": by, "in": "factory", "refs": list(refs), "tags": [TAG, kind] + list(extra), "body": json.dumps(dict({"factory": FORMAT, "kind": kind}, **data))}, "origin": origin, "tainted": False})
        return eid

    def wake(at, why):
        st = reduce(rows, at, steward, worker)
        planned = one_worker(plan(st, at), st)
        for kind, data, refs in planned:
            add(at, steward, "internal", kind, data, refs, ["@" + worker] if kind == "dispatch" else [])
        wakes.append({"at": at, "why": why, "wrote": [k for k, _, _ in planned]})
        return reduce(rows, at, steward, worker)

    script = seed_events or [
        (1 * hour, "request", {"text": "add a changelog line"}, None),
        (1 * hour + 10_000, "result", None, "pass"),
        (2 * hour, "request", {"text": "fix the flaky test [lost-wake]"}, None),
        (2 * hour + DEADLINE_MS + 10_000, "result", None, "pass"),
        (20 * hour, "request", {"text": "write the morning summary"}, None),
        (20 * hour + 10_000, "result", None, "pass"),
    ]
    for at, kind, data, verdict in script:
        at = t0 + at
        st = reduce(rows, at, steward, worker)
        nt = next_trigger(st)
        while nt and nt <= at:
            st = wake(nt, "deadline")
            nt = next_trigger(st)
        if kind == "request":
            add(at, owner, "person", "request", data)
            wake(at, "person")
        elif kind == "result":
            for rid in st["order"]:
                r = st["requests"][rid]
                if r["state"] in ("in-flight", "overdue") and r.get("in_flight"):
                    if "[lost-wake]" in r["revisions"][-1]["text"] and r["attempts"] == 1:
                        continue
                    add(at, worker, "internal", "result", {"request": rid, "revision": r["current"], "action": r["in_flight"], "verdict": verdict, "evidence": {"effect": effect_key(rid, r["current"])}})
                    wake(at, "worker")
    st = reduce(rows, t0 + 24 * hour, steward, worker)
    gaps = [(b["at"] - a["at"]) / hour for a, b in zip(wakes, wakes[1:])]
    return {"hours": 24, "steward_wakes": len(wakes), "model_calls": 0, "longest_quiet_hours": max(gaps) if gaps else 24, "wakes": [dict(w, at=round((w["at"] - t0) / hour, 3)) for w in wakes], "states": {st["requests"][r]["revisions"][0]["text"]: st["requests"][r]["state"] for r in st["order"]}}


USAGE = """usage: factory.py <command> [args]

  init DIR [--roadmap FILE]     make a disposable trial swarm in DIR (it must not exist)
  start DIR | stop DIR          run or stop its node in the background (node.pid, node.log)
  ask DIR TEXT [--key K]        send a request, as the person
  correct DIR REQUEST TEXT      a new revision of a request
  cancel DIR REQUEST | retry DIR REQUEST
  pause DIR [dispatch|roadmap] | resume DIR [dispatch|roadmap]
  lens DIR owner|worker [--json] [--as-of MS]
  status DIR                    the owner lens with the budget and the node's sessions
  simulate-day                  24 simulated hours through the reducer: wakes, no model
  trial [--keep]                the bounded end-to-end trial (see trial.py)
"""


def main(argv):
    if not argv:
        if not sys.stdin.isatty():
            return steward(json.load(sys.stdin))
        print(USAGE)
        return 2
    cmd, rest = argv[0], argv[1:]
    if cmd == "simulate-day":
        print(json.dumps(simulate_day(), indent=1))
        return 0
    if cmd == "trial":
        sys.path.insert(0, HERE)
        import trial
        return trial.main(rest)
    if not rest:
        print(USAGE)
        return 2
    t = Trial(rest[0])
    if cmd == "init":
        if os.path.exists(rest[0]) and os.listdir(rest[0]):
            print("refused: %s is not empty" % rest[0])
            return 2
        rf = rest[rest.index("--roadmap") + 1] if "--roadmap" in rest else None
        print(json.dumps(t.setup(rf), indent=1))
    elif cmd == "start":
        p = t.start()
        print("node started, pid %d; stop it with: factory.py stop %s" % (p.pid, rest[0]))
    elif cmd == "stop":
        t.stop()
        print("node stopped")
    elif cmd == "ask":
        data = {"text": rest[1]}
        if "--key" in rest:
            data["key"] = rest[rest.index("--key") + 1]
        print(t.say("request", data))
    elif cmd == "correct":
        print(t.say("correct", {"text": rest[2]}, [rest[1]]))
    elif cmd in ("cancel", "retry"):
        print(t.say(cmd, {}, [rest[1]]))
    elif cmd in ("pause", "resume"):
        print(t.say(cmd, {"source": rest[1] if len(rest) > 1 else "dispatch"}))
    elif cmd in ("lens", "status"):
        reader = "owner" if cmd == "status" else rest[1]
        as_of = int(rest[rest.index("--as-of") + 1]) if "--as-of" in rest else None
        lens = t.lens(reader, as_of)
        if cmd == "status":
            ss = t.sessions()
            lens["context"]["sessions"] = "%d sessions on this node; steward %d, worker %d" % (len(ss), sum(1 for s in ss if "factory-steward" in s.get("name", "")), sum(1 for s in ss if "factory-worker" in s.get("name", "")))
        print(json.dumps(lens, indent=1, sort_keys=True) if "--json" in rest else render(lens))
    else:
        print(USAGE)
        return 2
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]) or 0)
    except ValueError as e:
        sys.exit(str(e))
