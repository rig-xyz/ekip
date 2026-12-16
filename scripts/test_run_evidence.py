"""Tests for scripts/run-evidence.py, on synthetic schema-18 snapshots made in temporary folders.

    python3 -I -m unittest discover -s scripts -p 'test_run_evidence.py'
"""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import sqlite3
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("run_evidence", os.path.join(HERE, "run-evidence.py"))
ev = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ev)

# The schema-18 tables the tool reads, as ekip/src/index.rs writes them.
TABLES = {
    "events": "seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, by TEXT NOT NULL, n INTEGER NOT NULL, ms INTEGER NOT NULL, c INTEGER NOT NULL, "
              "via TEXT, space TEXT NOT NULL, weight INTEGER, blob TEXT, origin TEXT NOT NULL, tainted INTEGER NOT NULL, stamped INTEGER NOT NULL, event TEXT NOT NULL",
    "tags": "tag TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(tag, seq)",
    "refs": "ref TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(ref, seq)",
    "spaces": "id TEXT PRIMARY KEY, name TEXT NOT NULL, rule TEXT NOT NULL, owner TEXT",
    "persons": "id TEXT PRIMARY KEY, key TEXT NOT NULL, seq INTEGER NOT NULL",
    "agents": "id TEXT PRIMARY KEY, by TEXT NOT NULL, key TEXT NOT NULL, body TEXT NOT NULL, seed TEXT NOT NULL, label TEXT, script TEXT, model TEXT, "
              "effort TEXT, sealed INTEGER NOT NULL DEFAULT 0, writes INTEGER, seq INTEGER NOT NULL",
    "proofs": "id TEXT PRIMARY KEY, by TEXT NOT NULL, agent TEXT NOT NULL, seq INTEGER NOT NULL",
    "wakes": "id TEXT PRIMARY KEY, by TEXT NOT NULL, agent TEXT NOT NULL, digest TEXT NOT NULL, cursor TEXT NOT NULL, seq INTEGER NOT NULL",
    "closes": "id TEXT PRIMARY KEY, by TEXT NOT NULL, wake TEXT NOT NULL, how TEXT NOT NULL, usage TEXT, metered TEXT, seq INTEGER NOT NULL",
    "subs": "id TEXT PRIMARY KEY, by TEXT NOT NULL, filter TEXT, timer INTEGER, cursor TEXT, repeat INTEGER NOT NULL, count INTEGER",
    "budgets": "id TEXT PRIMARY KEY, per_day INTEGER NOT NULL, seq INTEGER NOT NULL",
}
SECRET = "SECRET-BODY-do-not-print"
NODE = "n" * 64
PERSON = "p" * 64


def h(text):
    return hashlib.sha256(text.encode()).hexdigest()


class Run:
    """A small swarm's index, written by hand."""

    def __init__(self, folder, name="run.sqlite", skip=(), version=18):
        self.path = os.path.join(folder, name)
        self.db = sqlite3.connect(self.path)
        for t, cols in TABLES.items():
            if t not in skip:
                self.db.execute(f"CREATE TABLE {t}({cols})")
        self.db.execute(f"PRAGMA user_version = {version}")
        self.skip = skip
        self.seq = 0
        self.seqs = {}
        self.keys = {}
        self.ids = {}
        self.event(PERSON, "kernel", 0, "person")
        if "persons" not in skip:
            self.db.execute("INSERT INTO persons VALUES (?, ?, ?)", (h("person"), PERSON, self.seq))
        self.work = self.space("work")

    def event(self, by, space, ms, tag, blob=None, tainted=0, origin="internal"):
        self.seq += 1
        eid = h(f"{tag}-{self.seq}")
        self.db.execute("INSERT INTO events VALUES (?,?,?,?,?,0,NULL,?,NULL,?,?,?,1,?)",
                        (self.seq, eid, by, self.seq, ms, space, blob, origin, tainted, json.dumps({"body": SECRET})))
        self.seqs[eid] = self.seq
        return eid

    def space(self, name, owner=None):
        sid = self.event(PERSON, "kernel", 0, "space-" + name)
        self.db.execute("INSERT INTO spaces VALUES (?, ?, ?, ?)", (sid, name, SECRET, owner))
        return sid

    def agent(self, label, ms=0, by=PERSON, script=None, model=None):
        key = h("key-" + label)
        aid = self.event(by, "kernel", ms, "agent-" + label)
        self.db.execute("INSERT INTO agents VALUES (?,?,?,?,?,?,?,?,NULL,0,NULL,?)", (aid, by, key, "claude", SECRET, label, script, model, self.seq))
        self.db.execute("INSERT INTO proofs VALUES (?,?,?,?)", (h("proof-" + label), key, aid, self.seq))
        self.keys[label], self.ids[label] = key, aid
        return key

    def wake(self, label, ms, causes=(), subs=(), digest=True):
        """A wake record names, as the kernel's does, the agent's record, its digest, the live
        subscriptions and the events that caused it."""
        wid = self.event(NODE, "kernel", ms, "wake")
        self.db.execute("INSERT INTO wakes VALUES (?,?,?,?,?,?)", (wid, NODE, self.ids[label], h("digest"), SECRET, self.seq))
        for r in ([self.ids[label]] + ([h(f"digest-{self.seq}")] if digest else []) + list(subs) + list(causes)) if "refs" not in self.skip else []:
            self.db.execute("INSERT INTO refs VALUES (?, ?)", (r, self.seq))
        return wid

    def sub(self, label, ms, cursor=None, timer=None, count=None):
        sid = self.event(self.keys[label], "kernel", ms, "sub")
        self.db.execute("INSERT INTO subs VALUES (?,?,?,?,?,0,?)", (sid, self.keys[label], SECRET, timer, SECRET if cursor else None, count))
        return sid

    def seq_of(self, eid):
        return self.seqs[eid]

    def close(self, wake, ms, usage="default", how="ended"):
        if usage == "default":
            usage = {"reported_tokens": 1000, "reported_input": 100, "reported_output": 50, "reported_cached_read": 800, "reported_cached_write": 50}
        cid = self.event(NODE, "kernel", ms, "close")
        text = usage if isinstance(usage, str) or usage is None else json.dumps(usage)
        self.db.execute("INSERT INTO closes VALUES (?,?,?,?,?,NULL,?)", (cid, NODE, wake, how, text, self.seq))
        return cid

    def session(self, label, start, end, usage="default", how="ended"):
        w = self.wake(label, start)
        return w, self.close(w, end, usage, how)

    def post(self, by_label, ms, mentions=(), tags=(), refs=(), space=None):
        by = PERSON if by_label == "person" else self.keys[by_label]
        eid = self.event(by, space or self.work, ms, "post")
        for m in mentions:
            key = PERSON if m == "person" else self.keys.get(m, m)
            self.db.execute("INSERT INTO tags VALUES (?, ?)", ("@" + key, self.seq))
        for t in tags:
            self.db.execute("INSERT INTO tags VALUES (?, ?)", (t, self.seq))
        for r in refs:
            self.db.execute("INSERT INTO refs VALUES (?, ?)", (r, self.seq))
        return eid

    def done(self):
        self.db.commit()
        self.db.close()
        return self.path


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def conn(self, path):
        c, absent = ev.open_snapshot(path)
        ev.guard(c)
        self.addCleanup(c.close)
        return c

    def cli(self, *argv):
        out = io.StringIO()
        code = ev.main(list(argv), out=out)
        return code, out.getvalue()


class Concurrency(Base):
    def test_mean_open_counts_gaps_and_is_unrounded(self):
        r = Run(self.dir)
        for a in "abc":
            r.agent(a)
        r.session("a", 0, 10_000)
        r.session("b", 5_000, 15_000)
        r.session("c", 20_000, 30_001)
        c = ev.concurrency(self.conn(r.done()))
        self.assertEqual((c["closed_sessions"], c["span_ms"]), (3, 30_001))
        self.assertEqual(c["mean_open"], 30_001 / 30_001)
        self.assertEqual(c["none_open_pct"], 100.0 * 5_000 / 30_001)
        self.assertEqual(c["all_agents_open_pct"], 0.0)
        self.assertEqual({d["open"]: d["ms"] for d in c["time_by_open_sessions"]}, {0: 5_000, 1: 20_001, 2: 5_000})

    def test_all_agents_open_share(self):
        r = Run(self.dir)
        for a in "abc":
            r.agent(a)
        r.session("a", 0, 10_000)
        r.session("b", 0, 10_000)
        r.session("c", 5_000, 10_000)
        c = ev.concurrency(self.conn(r.done()))
        self.assertEqual((c["mean_open"], c["all_agents_open_pct"], c["peak_open"]), (2.5, 50.0, 3))

    def test_open_and_script_sessions_are_left_out_and_said(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("s", script=h("script"))
        r.session("a", 0, 10_000)
        r.wake("a", 20_000)  # never closed
        r.session("s", 0, 50_000)
        conn = self.conn(r.done())
        c = ev.concurrency(conn)
        self.assertEqual((c["closed_sessions"], c["span_ms"], c["excluded_sessions"]), (1, 10_000, 2))
        cov = {i["item"]: i["n"] for i in ev.coverage(conn, [])["items"]}
        self.assertEqual(cov["wakes without a close"], 1)
        self.assertEqual(cov["script sessions (not model sessions)"], 1)

    def test_empty_snapshot(self):
        r = Run(self.dir)
        c = ev.concurrency(self.conn(r.done()))
        self.assertEqual(c["closed_sessions"], 0)
        self.assertIsNone(c["mean_open"])


class Usage(Base):
    def statuses(self, *usages):
        r = Run(self.dir)
        r.agent("a")
        for i, u in enumerate(usages):
            r.session("a", i * 10, i * 10 + 5, usage=u)
        conn = self.conn(r.done())
        return ev.rows(conn, "SELECT usage_status, split_status, uncached_reported, uncached_charged, cache_write, bad_fields FROM v_sessions ORDER BY wake_ms"), conn

    def test_missing_is_never_zero(self):
        got, conn = self.statuses(None, {}, {"reported_tokens": 0}, {"context_sum": 777}, "not json", {"reported_tokens": "12"})
        self.assertEqual([g["usage_status"] for g in got], ["no-usage", "no-counts", "reported-zero", "estimate-only", "unreadable-usage", "no-counts"])
        self.assertTrue(all(g["uncached_reported"] is None for g in got))
        self.assertEqual([g["uncached_charged"] for g in got], [100_000, 100_000, 100_000, 777, 100_000, 100_000])
        self.assertEqual(got[5]["bad_fields"], "reported_tokens")
        u = ev.usage(conn)
        self.assertEqual(u["total"]["total"], 0)  # the one that reported zero
        self.assertIsNone(u["total"]["uncached_reported"])  # nobody reported a split
        self.assertEqual(u["total"]["without_report"], 6)

    def test_kernel_split_cases(self):
        # the four cases of ekip/src/usage.rs: uncached is total less cache reads
        cases = [(6_104_149, 102, 145_588, 5_923_087, 35_372), (5_122_285, 252_464, 0, 4_833_374, 36_447),
                 (117_827, 709, 0, 116_736, 382), (117_827, 117_445, 0, 116_736, 382)]
        got, _ = self.statuses(*[{"reported_tokens": t, "reported_input": i, "reported_cached_write": w, "reported_cached_read": r,
                                  "reported_output": o, "reported_thought": 323} for t, i, w, r, o in cases])
        self.assertEqual([g["split_status"] for g in got], ["split"] * 4)
        self.assertEqual([g["uncached_reported"] for g in got], [t - r for t, _, _, r, _ in cases])

    def test_disagreements_are_kept_not_fixed(self):
        got, conn = self.statuses({"reported_tokens": 100, "reported_input": 4, "reported_output": 1, "reported_cached_read": 10},
                                  {"reported_tokens": 20, "reported_input": 3, "reported_output": 2, "reported_cached_read": 21},
                                  {"reported_tokens": 12, "reported_cost": 23000},
                                  {"reported_tokens": 900, "reported_input": 100, "reported_output": 0, "reported_cached_read": 800})
        self.assertEqual([g["split_status"] for g in got], ["unsplit:input-disagrees", "unsplit:parts-exceed-total", "unsplit:missing-part", "split"])
        self.assertEqual([g["uncached_reported"] for g in got], [100, 20, 12, 100])
        self.assertIsNone(got[3]["cache_write"])  # absent, not zero
        u = ev.usage(conn)
        self.assertEqual(len(u["disagreements"]), 3)
        self.assertEqual((u["total"]["cost_reports"], u["total"]["cost_millionths"]), (1, 23000))
        self.assertEqual(u["total"]["no_cache_write_field"], 4)

    def test_harness_time_over_wall_time_is_shown(self):
        got, conn = self.statuses({"reported_tokens": 10, "reported_input": 10, "reported_output": 0, "reported_cached_read": 0, "ms": 99})
        self.assertEqual(ev.usage(conn)["harness_time_exceeds_wall"][0]["diff_ms"], 94)

    def test_a_wake_closed_twice_uses_the_first(self):
        r = Run(self.dir)
        r.agent("a")
        w = r.wake("a", 0)
        r.close(w, 10, {"reported_tokens": 5, "reported_input": 5, "reported_output": 0, "reported_cached_read": 0})
        r.close(w, 20, {"reported_tokens": 7, "reported_input": 7, "reported_output": 0, "reported_cached_read": 0})
        r.close(h("ghost"), 30)
        conn = self.conn(r.done())
        s = ev.one(conn, "SELECT close_ms, total, closes FROM v_sessions")
        self.assertEqual((s["close_ms"], s["total"], s["closes"]), (10, 5, 2))
        cov = {i["item"]: i["n"] for i in ev.coverage(conn, [])["items"]}
        self.assertEqual((cov["wakes closed more than once"], cov["closes of a wake not in the snapshot"]), (1, 1))


class Replay(Base):
    def fixture(self):
        r = Run(self.dir)
        for a in "abc":
            r.agent(a)
        u = lambda n: {"reported_tokens": n + 1000, "reported_input": n, "reported_output": 0, "reported_cached_read": 1000}
        r.session("a", 0, 100, u(400))
        self.flight = r.wake("b", 150)
        self.cross = r.session("a", 120, 200, u(700))
        r.close(self.flight, 300, u(50))
        r.session("c", 250, 400, u(10))
        self.never = r.wake("c", 500)
        return self.conn(r.done())

    def test_crossing_in_flight_and_overshoot(self):
        x = ev.replay(self.fixture(), 1000)
        c = x["crossed"]
        self.assertEqual((c["nth_close"], c["before"], c["after"], c["overshoot_at_crossing"]), (2, 400, 1100, 100))
        self.assertEqual([f["wake_id"] for f in c["in_flight"]], [self.flight])
        self.assertEqual((c["in_flight_uncached"], c["with_in_flight"], c["overshoot_with_in_flight"]), (50, 1150, 150))
        self.assertEqual((c["woken_after"], c["woken_after_uncached"], c["overshoot_to_end"]), (2, 10, 160))
        self.assertEqual(c["wake_id"], self.cross[0])
        self.assertEqual(len(x["sessions_never_closed"]), 1)

    def test_never_reached(self):
        x = ev.replay(self.fixture(), 10**9)
        self.assertIsNone(x["crossed"])
        self.assertEqual(x["final_cumulative"], 1160)

    def test_charged_basis_counts_silence(self):
        r = Run(self.dir)
        r.agent("a")
        r.session("a", 0, 10, None)
        x = ev.replay(self.conn(r.done()), 100_000, "charged")
        self.assertEqual(x["crossed"]["after"], 100_000)
        x = ev.replay(self.conn(r.path), 1, "reported")
        self.assertIsNone(x["crossed"])
        self.assertEqual(x["closes_without_reported_usage"], 1)


    def test_script_sessions_are_not_charged(self):
        # the kernel's budget leaves script sessions out (ekip/src/agent.rs, usage_today)
        r = Run(self.dir)
        r.agent("a")
        r.agent("s", script=h("script"))
        r.session("s", 0, 5, None)
        r.session("a", 10, 20, None)
        conn = self.conn(r.done())
        x = ev.replay(conn, 150_000, "charged")
        self.assertEqual((x["closes"], x["final_cumulative"]), (1, 100_000))
        self.assertIsNone(x["crossed"])
        self.assertEqual(ev.usage(conn)["total"]["uncached_charged"], 100_000)


class Handoffs(Base):
    def test_a_person_recorded_twice_is_one_name(self):
        r = Run(self.dir)
        r.agent("a")
        r.db.execute("INSERT INTO persons VALUES (?, ?, ?)", (h("person-again"), PERSON, r.seq))
        r.session("a", 0, 100)
        r.post("person", 10, ["a"])
        r.post("a", 20, ["person"])
        conn = self.conn(r.done())
        self.assertEqual(ev.one(conn, "SELECT COUNT(*) AS n FROM v_posts")["n"], 2)
        self.assertEqual(ev.handoffs(conn)["mentions"], 2)

    def fixture(self):
        r = Run(self.dir)
        for a in ("lead", "peer"):
            r.agent(a)
        lw = r.wake("lead", 0)                              # open until 1000: closed last, in the log's order too
        self.early = r.post("lead", 100, ["peer"], ["review-request"])
        self.w2, self.c2 = r.wake("peer", 200), None
        self.reply = r.post("peer", 250, ["lead"], refs=[self.early])
        self.c2 = r.close(self.w2, 300)
        self.during = r.post("lead", 500, ["peer"])          # peer not open, wakes later
        self.w3, _ = r.session("peer", 600, 700)
        self.late = r.post("lead", 800, ["peer"], ["review-request"])   # after peer's last close
        self.late2 = r.post("lead", 900, ["peer", "person", h("stranger")])
        r.close(lw, 1000)
        return self.conn(r.done())

    def test_statuses_and_stall(self):
        conn = self.fixture()
        got = {(m["event_id"], m["target"]): m["status"] for m in ev.mentions(conn)}
        self.assertEqual(got[(self.early, "peer")], "later-wake")
        self.assertEqual(got[(self.reply, "lead")], "open-session-only")
        self.assertEqual(got[(self.during, "peer")], "later-wake")
        self.assertEqual(got[(self.late, "peer")], "no-later-wake")
        self.assertEqual(got[(self.late2, "person " + PERSON[:8])], "to-person")
        self.assertEqual(got[(self.late2, "unknown " + h("stranger")[:8])], "unknown-target")
        hs = ev.handoffs(conn)
        self.assertEqual([s["target"] for s in hs["stalled"]], ["peer"])  # lead's mention was made in its open session
        self.assertEqual(hs["open_session_only"], {"lead": 1})
        peer = hs["stalled"][0]
        self.assertEqual((peer["mentions"], peer["after_last_close"], peer["after_last_close_review_request"]), (2, 2, 1))
        self.assertEqual(sorted(peer["event_ids"]), sorted([self.late, self.late2]))
        self.assertEqual(hs["wait_to_next_wake_ms"]["n"], 2)
        self.assertEqual(hs["wait_to_next_wake_ms"]["max"], 100)

    def test_one_handoff_names_its_events(self):
        conn = self.fixture()
        h1 = ev.handoff(conn)  # with no id: the first mention answered by reference
        self.assertEqual(h1["post"]["event_id"], self.early)
        t = h1["targets"][0]
        self.assertEqual((t["next_wake_id"], t["session_close_id"]), (self.w2, self.c2))
        self.assertEqual([r["event_id"] for r in t["replies_by_reference"]], [self.reply])
        self.assertEqual([r["event_id"] for r in t["posts_back_to_writer"]], [self.reply])
        with self.assertRaises(SystemExit):
            ev.handoff(conn, h("nothing"))

    def test_no_handoff_to_follow(self):
        r = Run(self.dir)
        r.agent("a")
        with self.assertRaises(SystemExit):
            ev.handoff(self.conn(r.done()))


def usage_of(n):
    return {"reported_tokens": n, "reported_input": n, "reported_output": 0, "reported_cached_read": 0}


def sidecar(path, *comparisons):
    return [{"name": "s.json", "data": {"snapshot_sha256": ev.sha256(path), "comparisons": list(comparisons)}}]


def fact(r, wake, post, sub, prev, past, explicit=True, prev_past=False):
    return {"wake_seq": r.seq_of(wake), "post_seq": r.seq_of(post), "subscription_seq": r.seq_of(sub) if sub else None,
            "previous_wake_seq": r.seq_of(prev), "explicit_cursor": explicit,
            "subscription_cursor_past_post": past if explicit else None, "previous_wake_cursor_past_post": prev_past}


class RepeatWakes(Base):
    """A child is asked by its parent while it runs, answers, marks the request read with an
    explicit cursor, and is woken for it again: the Day 1 shape, on synthetic data."""

    def day1(self, facts=True, past=True, direct=False):
        r = Run(self.dir)
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        self.lw1 = r.wake("lead", 0)
        self.rw1 = r.wake("rev", 100)
        self.req = r.post("lead", 110, ["rev"], ["review-request"])
        r.close(self.lw1, 150, usage_of(500))
        self.patch = r.post("rev", 300, ["lead"], refs=[self.req] if direct else [])
        self.lw2 = r.wake("lead", 302, causes=[self.patch])
        self.verdict = r.post("rev", 320, ["lead"], refs=[self.patch])
        self.rsub = r.sub("rev", 330, cursor=True)
        r.close(self.rw1, 340, usage_of(700))
        self.rw2 = r.wake("rev", 400, causes=[self.req], subs=[self.rsub])
        r.post("rev", 405, space=r.space("journal-rev", owner=r.ids["rev"]))
        c2 = r.close(self.rw2, 410, usage_of(36))
        self.notice = r.post("rev", 410, ["lead"])                      # last words, after the close
        r.close(self.lw2, 500, usage_of(900))
        p = r.done()
        self.r = r
        side = {"snapshot_sha256": ev.sha256(p), "comparisons": [
            {"wake_seq": r.seq_of(self.rw2), "post_seq": r.seq_of(self.req), "subscription_seq": r.seq_of(self.rsub),
             "previous_wake_seq": r.seq_of(self.rw1), "explicit_cursor": True, "subscription_cursor_past_post": past,
             "previous_wake_cursor_past_post": False}]}
        return p, [{"name": "s.json", "data": side}] if facts else []

    def verdicts(self, p, sidecars):
        rep = ev.wakes_report(p, sidecars)
        return rep, {w["wake_id"]: w for w in rep["wakes"]}

    def test_verified_repeat_with_its_evidence(self):
        p, side = self.day1(direct=True)
        rep, ws = self.verdicts(p, side)
        self.assertEqual(ws[self.rw2]["verdict"], "verified-repeat")
        self.assertEqual(ws[self.lw2]["verdict"], "new-work")
        c = ws[self.rw2]["causes_detail"][0]
        self.assertEqual((c["timing"], c["path"], c["running_wake_id"], c["prev_mention_back"], c["seen"], c["handled"]),
                         ("during-previous-session", "spawner-mention", self.rw1, self.patch, "all-cursors-past", "reply-by-reference"))
        self.assertEqual(c["delay_ms"], 290)
        self.assertEqual(ws[self.rw2]["session_posts"], 0)              # its journal entry and the node's notice are not its posts
        t = rep["tally"]
        self.assertEqual((t["verified-repeat"]["wakes"], t["verified-repeat"]["uncached_reported"]), (1, 36))
        self.assertEqual((t["baseline"]["event_wakes"], t["baseline"]["all_in_previous"]), (2, 1))
        self.assertEqual(t["repeat_cost"], {"event_wakes_uncached": 936, "at_least": 36, "at_most": 36, "unreported_wakes_in_range": 0})

    def test_without_the_sidecar_it_is_only_a_candidate(self):
        p, _ = self.day1(facts=False)
        _, ws = self.verdicts(p, [])
        self.assertEqual((ws[self.rw2]["verdict"], ws[self.rw2]["candidate_strength"]), ("candidate-repeat", "mention-back"))

    def test_a_cursor_short_of_the_request_is_not_verified_and_does_not_discount_a_post(self):
        # an agent may subscribe from an older cursor on purpose: that says nothing of when it looked
        p, side = self.day1(past=False)
        _, ws = self.verdicts(p, side)
        self.assertEqual((ws[self.rw2]["verdict"], ws[self.rw2]["candidate_strength"]), ("candidate-repeat", "mention-back"))
        self.assertEqual(ws[self.rw2]["causes_detail"][0]["seen"], "a-cursor-short")

    def test_requests_and_the_nodes_notice(self):
        p, side = self.day1()
        conn = ev.open_with_facts(p, side)[0]
        self.addCleanup(conn.close)
        rq = {(r["event_id"], r["target"]): r for r in ev.requests(conn)}
        req = rq[(self.req, "rev")]
        self.assertEqual((req["running_wake_id"], req["response"], req["mention_back"], req["woke_wake_ids"], req["next_wake_id"]),
                         (self.rw1, "candidate-mention-back", self.patch, [self.rw2], self.rw2))
        self.assertEqual(req["mention_back_after_ms"], 190)
        self.assertTrue(rq[(self.notice, "lead")]["automatic_notice"])
        self.assertFalse(rq[(self.patch, "lead")]["automatic_notice"])
        notices = ev.rows(conn, "SELECT event_id, kind FROM v_auto_notices")
        self.assertEqual(notices, [{"event_id": self.notice, "kind": "last-words"}])

    def test_an_unrelated_post_is_not_a_response(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("b", 0)
        req = r.post("a", 10, ["b"])
        r.post("b", 20, ["person"])                                     # about something else
        r.post("b", 25, refs=[h("elsewhere")])
        r.close(w1, 30)
        w2 = r.wake("b", 40, causes=[req])
        r.close(w2, 50)
        conn = self.conn(r.done())
        rq = ev.requests(conn)[0]
        self.assertEqual(rq["response"], "none-recorded")
        w = ev.wake_verdicts(conn)[0]
        self.assertEqual((w["verdict"], w["causes_detail"][0]["handled"]), ("unknown", "none"))

    def test_new_and_old_causes_in_one_wake_count_once_as_new_work(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("b", 0)
        old = r.post("a", 10, ["b"])
        r.post("b", 15, refs=[old])
        r.close(w1, 20, usage_of(10))
        new = r.post("a", 30, ["b"])
        w2 = r.wake("b", 40, causes=[old, new])
        r.close(w2, 50, usage_of(99))
        rep = ev.wakes_report(r.done())
        self.assertEqual([w["verdict"] for w in rep["wakes"]], ["new-work"])
        self.assertEqual(rep["tally"]["new-work"], {"wakes": 1, "uncached_reported": 99, "without_reported_usage": 0, "still_open": 0})

    def test_reply_by_reference_and_answered_here(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("b", 0)
        x = r.post("a", 10, ["b"])
        y = r.post("a", 11, ["b"])
        r.post("b", 15, refs=[x])
        r.close(w1, 20)
        w2 = r.wake("b", 40, causes=[x])
        r.close(w2, 50, None)                                           # no usage: counted apart
        w3 = r.wake("b", 60, causes=[y])
        r.post("b", 65, refs=[y])
        r.close(w3, 70)
        rep = ev.wakes_report(r.done())
        ws = {w["wake_id"]: w for w in rep["wakes"]}
        self.assertEqual((ws[w2]["verdict"], ws[w2]["candidate_strength"]), ("candidate-repeat", "by-reference"))
        self.assertEqual(rep["tally"]["candidate-repeat"]["without_reported_usage"], 1)
        # y was posted in w1 too: the baseline calls w3 a repeat, but w3 gave the first reply to it
        self.assertEqual(ws[w3]["prev_wake_id"], w2)
        self.assertEqual(ws[w3]["causes_detail"][0]["timing"], "before-previous-wake")
        self.assertEqual(ws[w3]["verdict"], "answered-here")

    def test_gaps_stay_unknown(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("b", 0)                                             # never closed
        x = r.post("a", 10, ["b"])
        w2 = r.wake("b", 40, causes=[x, h("not in the snapshot")])
        r.close(w2, 50)
        w3 = r.wake("b", 60, causes=[x])
        r.close(w3, 70)
        ws = {w["wake_id"]: w for w in ev.wakes_report(r.done())["wakes"]}
        self.assertEqual((ws[w2]["verdict"], ws[w2]["reason"]), ("unknown", "a cause is not in the snapshot"))
        self.assertEqual(ws[w3]["verdict"], "unknown")
        self.assertNotIn(w1, ws)

    def test_no_subs_table_leaves_kernel_records_unsure(self):
        r = Run(self.dir, skip=("subs",))
        r.agent("b")
        w1 = r.wake("b", 0)
        s = r.event(r.keys["b"], "kernel", 5, "sub")
        r.close(w1, 10)
        w2 = r.wake("b", 20, subs=[s])
        r.close(w2, 30)
        ws = ev.wakes_report(r.done())["wakes"]
        self.assertEqual([(w["verdict"], w["reason"]) for w in ws], [("unknown", "no subs table: a kernel record may be a subscription or a cause")])

    def test_spent_subscriptions_are_not_causes_and_a_timer_wake_has_no_verdict(self):
        r = Run(self.dir)
        r.agent("b")
        w1 = r.wake("b", 0)
        s1, s2 = r.sub("b", 5), r.sub("b", 6, cursor=True)
        r.close(w1, 10)
        r.wake("b", 20, subs=[s1, s2])
        conn = self.conn(r.done())
        self.assertEqual(ev.wake_verdicts(conn), [])
        roles = sorted(x["role"] for x in ev.rows(conn, "SELECT role FROM v_wake_refs"))
        self.assertEqual(roles, ["agent-record", "agent-record", "not-in-snapshot", "not-in-snapshot", "subscription", "subscription"])

    def answered_child(self, subs=1, timer=None, child_fails=False):
        """A child answers its spawner's one question by reference, sets cursors past it, and
        is woken for it again."""
        self.n = getattr(self, "n", 0) + 1
        r = Run(self.dir, name=f"child{self.n}.sqlite")
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        w1 = r.wake("rev", 0)
        q = r.post("lead", 10, ["rev"])
        r.post("rev", 15, ["lead"], refs=[q])
        ss = [r.sub("rev", 20 + i, cursor=True, timer=timer if i == 0 else None) for i in range(subs)]
        if child_fails:
            r.agent("kid", by=r.keys["rev"])
            r.session("kid", 22, 25, how="failed")
        r.close(w1, 30)
        w2 = r.wake("rev", 40, causes=[q], subs=ss)
        r.close(w2, 50)
        return r, r.done(), w1, w2, q, ss

    def test_naming_the_sender_is_not_proof_even_with_all_cursors_past(self):
        p, side = self.day1()
        rep, ws = self.verdicts(p, side)
        w = ws[self.rw2]
        self.assertEqual((w["verdict"], w["candidate_strength"]), ("candidate-repeat", "mention-back"))
        self.assertEqual(rep["tally"]["repeat_cost"]["at_least"], 0)

    def test_conflicting_comparisons_never_depend_on_file_order(self):
        r, p, w1, w2, q, (s,) = self.answered_child()
        good = fact(r, w2, q, s, w1, True)
        bad = dict(good, subscription_cursor_past_post=False)
        for a, b in [(good, bad), (bad, good)]:
            files = sidecar(p, a) + sidecar(p, b)
            checked = ev.check_cursor_facts(p, files)
            self.assertEqual(checked["accepted"], [])
            self.assertEqual(len(checked["rejected"]), 2)
            self.assertEqual(ev.wakes_report(p, files)["tally"]["verified-repeat"]["wakes"], 0)

    def test_a_cursor_past_a_question_it_never_answered_is_not_verified(self):
        # a query for something else carries a cursor past every event indexed, read or not; the
        # spawner's question then wakes the child through the path that ignores that cursor
        r = Run(self.dir)
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        w1 = r.wake("rev", 0)
        q = r.post("lead", 10, ["rev"])
        s = r.sub("rev", 20, cursor=True)
        r.close(w1, 30)
        w2 = r.wake("rev", 40, causes=[q], subs=[s])
        r.close(w2, 50)
        p = r.done()
        ws = {w["wake_id"]: w for w in ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["wakes"]}
        self.assertEqual((ws[w2]["verdict"], ws[w2]["candidate_strength"]), ("candidate-repeat", "seen-only"))
        self.assertEqual(ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["tally"]["repeat_cost"]["at_least"], 0)

    def test_a_first_reply_in_the_wake_outranks_a_cursor(self):
        r = Run(self.dir)
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        w1 = r.wake("rev", 0)
        q = r.post("lead", 10, ["rev"])
        r.post("rev", 15, ["lead"])
        s = r.sub("rev", 20, cursor=True)
        r.close(w1, 30)
        w2 = r.wake("rev", 40, causes=[q], subs=[s])
        r.post("rev", 45, refs=[q])
        r.close(w2, 50)
        p = r.done()
        ws = {w["wake_id"]: w for w in ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["wakes"]}
        self.assertEqual(ws[w2]["verdict"], "answered-here")

    def test_a_mention_back_with_two_requests_waiting_answers_neither_for_sure(self):
        r = Run(self.dir)
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        w1 = r.wake("rev", 0)
        a = r.post("lead", 10, ["rev"], ["review-request"])
        b = r.post("lead", 11, ["rev"])
        r.post("rev", 15, ["lead"])
        s = r.sub("rev", 20, cursor=True)
        r.close(w1, 30)
        w2 = r.wake("rev", 40, causes=[a, b], subs=[s])
        r.close(w2, 50)
        p = r.done()
        rep = ev.wakes_report(p, sidecar(p, fact(r, w2, a, s, w1, True), fact(r, w2, b, s, w1, True)))
        w = rep["wakes"][0]
        self.assertEqual((w["verdict"], w["candidate_strength"]), ("candidate-repeat", "shared-mention-back"))
        self.assertEqual([c["handled"] for c in w["causes_detail"]], ["shared-mention-back", "shared-mention-back"])
        self.assertEqual(rep["tally"]["candidate_by_strength"]["shared-mention-back"]["wakes"], 1)

    def test_every_subscription_must_be_past(self):
        r, p, w1, w2, q, (s1, s2) = self.answered_child(subs=2)
        cases = [((True, True), "verified-repeat", "all-cursors-past"),
                 ((True, False), "candidate-repeat", "a-cursor-short"),
                 ((True,), "candidate-repeat", "facts-incomplete")]
        for pasts, verdict, seen in cases:
            facts = [fact(r, w2, q, sub, w1, past) for sub, past in zip((s1, s2), pasts)]
            w = ev.wakes_report(p, sidecar(p, *facts))["wakes"][0]
            self.assertEqual((w["verdict"], w["causes_detail"][0]["seen"]), (verdict, seen), pasts)
        # a subscription with no explicit cursor is matched from the previous wake's cursor
        facts = [fact(r, w2, q, s1, w1, True), fact(r, w2, q, s2, w1, None, explicit=False, prev_past=False)]
        self.assertEqual(ev.wakes_report(p, sidecar(p, *facts))["wakes"][0]["causes_detail"][0]["seen"], "a-cursor-short")

    def test_a_due_timer_or_a_failed_child_may_be_why_it_woke(self):
        r, p, w1, w2, q, (s,) = self.answered_child(timer=10)
        w = ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["wakes"][0]
        self.assertEqual((w["verdict"], w["timers_due"]), ("unknown", 1))
        self.assertIn("timer", w["reason"])
        r, p, w1, w2, q, (s,) = self.answered_child(timer=10_000)        # not yet due: no excuse
        self.assertEqual(ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["wakes"][0]["verdict"], "verified-repeat")
        r, p, w1, w2, q, (s,) = self.answered_child(child_fails=True)
        w = {x["wake_id"]: x for x in ev.wakes_report(p, sidecar(p, fact(r, w2, q, s, w1, True)))["wakes"]}[w2]
        self.assertEqual((w["verdict"], w["children_failed"]), ("unknown", 1))

    def test_sidecar_values_are_checked_for_type_and_agreement(self):
        r, p, w1, w2, q, (s1, s2) = self.answered_child(subs=2)
        good = fact(r, w2, q, s1, w1, True)
        bad = [dict(good, subscription_seq=None), dict(good, subscription_seq=True),
               dict(good, previous_wake_seq=float(good["previous_wake_seq"])), dict(good, wake_seq=float(good["wake_seq"]))]
        got = ev.check_cursor_facts(p, sidecar(p, *bad))
        self.assertEqual(got["accepted"], [])
        self.assertEqual([x["why"] for x in got["rejected"]], [
            "a subscription cursor compared with no subscription named", "a sequence number is not a whole number",
            "a sequence number is not a whole number", "a sequence number is not a whole number"])
        # one previous-wake cursor, two answers about it: neither is used
        torn = [dict(good, previous_wake_cursor_past_post=False), dict(fact(r, w2, q, s2, w1, True), previous_wake_cursor_past_post=True)]
        got = ev.check_cursor_facts(p, sidecar(p, *torn))
        self.assertEqual((got["accepted"], [x["index"] for x in got["rejected"]]), ([], [0, 1]))
        self.assertTrue(all("disagree" in x["why"] for x in got["rejected"]))
        # a comparison of the previous wake's cursor alone, with no subscription, is allowed
        alone = dict(good, subscription_seq=None, explicit_cursor=False, subscription_cursor_past_post=None)
        self.assertEqual(len(ev.check_cursor_facts(p, sidecar(p, alone))["accepted"]), 1)

    def test_a_missing_close_ends_the_session_at_the_next_wake(self):
        r = Run(self.dir)
        lead = r.agent("lead")
        r.agent("rev", by=lead)
        r.wake("rev", 0)                                                # its close is not in the snapshot
        w2 = r.wake("rev", 10)
        r.close(w2, 20)
        late = r.post("rev", 30, ["lead"])                              # the node's notice after w2, not a post of the first session
        conn = self.conn(r.done())
        self.assertIsNone(ev.one(conn, "SELECT in_wake_id FROM v_post_sessions WHERE event_id = ?", late)["in_wake_id"])
        self.assertEqual(ev.rows(conn, "SELECT event_id, kind FROM v_auto_notices"), [{"event_id": late, "kind": "last-words"}])
        self.assertTrue(ev.requests(conn)[0]["automatic_notice"])

    def test_requests_and_wakes_place_events_by_sequence_not_by_millisecond(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("b", 100)
        x = r.post("a", 200, ["b"])
        r.close(w1, 200)                                                # same millisecond, after it in the log
        y = r.post("a", 300, ["b"])
        w2 = r.wake("b", 300, causes=[x, y])                            # same millisecond, after it in the log
        r.close(w2, 400)
        conn = self.conn(r.done())
        rq = {q["event_id"]: q for q in ev.requests(conn)}
        self.assertEqual((rq[x]["running_wake_id"], rq[y]["running_wake_id"], rq[y]["next_wake_id"]), (w1, None, w2))
        causes = {c["trigger_id"]: c for c in ev.wake_verdicts(conn)[0]["causes_detail"]}
        self.assertEqual((causes[x]["running_wake_id"], causes[y]["running_wake_id"]), (w1, None))

    def test_only_last_words_are_automatic_in_both_views(self):
        r = Run(self.dir)
        r.agent("a")
        r.agent("b")
        w1 = r.wake("a", 0)
        r.close(w1, 10)
        stray = r.post("a", 20, ["b"])                                  # outside a session, not to its spawner
        w2 = r.wake("b", 30, causes=[stray])
        r.close(w2, 40)
        conn = self.conn(r.done())
        q = ev.requests(conn)[0]
        self.assertEqual((q["automatic_notice"], q["notice_kind"]), (0, "outside-a-session"))
        c = ev.wake_verdicts(conn)[0]["causes_detail"][0]
        self.assertEqual((c["automatic_notice"], c["notice_kind"]), (0, "outside-a-session"))

    def test_labels_with_several_targets_or_causes_are_not_matched_by_chance(self):
        r = Run(self.dir)
        for a in ("a", "b", "c"):
            r.agent(a)
        wb = r.wake("b", 0)
        x = r.post("a", 10, ["b", "c"])
        y = r.post("a", 20, ["b"])
        r.close(wb, 30)
        w2 = r.wake("b", 1000, causes=[x, y])
        r.close(w2, 1100)
        p = r.done()
        sx, sw = r.seq_of(x), r.seq_of(w2)
        labels = [{"seq": sx, "what": "request", "expect": {"running_wake_seq": r.seq_of(wb)}},
                  {"seq": sx, "what": "request", "target": "b", "expect": {"running_wake_seq": r.seq_of(wb)}},
                  {"seq": sx, "what": "request", "target": "c", "expect": {"running_wake_seq": None}},
                  {"seq": sw, "what": "wake", "expect": {"delay_s": {"approx": 0.99, "tol": 0.001}}},
                  {"seq": sw, "what": "wake", "expect": {"delay_s": [0.99, 0.98]}}]
        self.assertEqual([x["agree"] for x in ev.check_labels(p, labels)], [False, True, True, False, True])

    def test_sidecar_binding_and_relations_are_checked(self):
        p, side = self.day1()
        good = side[0]["data"]["comparisons"][0]
        other = {"name": "other.json", "data": {"snapshot_sha256": "0" * 64, "comparisons": [good]}}
        self.assertEqual(ev.check_cursor_facts(p, [other])["accepted"], [])
        bad = [dict(good, post_seq=self.r.seq_of(self.patch)), dict(good, subscription_seq=self.r.seq_of(self.req)),
               dict(good, previous_wake_seq=self.r.seq_of(self.lw1)), dict(good, explicit_cursor=False),
               dict(good, explicit_cursor=True, subscription_cursor_past_post=None), {"wake_seq": good["wake_seq"]},
               dict(good, wake_seq=self.r.seq_of(self.req)), good, good]
        side[0]["data"]["comparisons"] = bad
        got = ev.check_cursor_facts(p, side)
        self.assertEqual(len(got["accepted"]), 1)
        self.assertEqual([x["why"] for x in got["rejected"]], [
            "its wake does not name the post as a cause", "its wake does not name the subscription",
            "its previous wake is not that agent's previous wake here", "a comparison for a subscription with no explicit cursor",
            "an explicit cursor without a comparison", "a field is missing", "its wake is not a wake in this snapshot",
            "a second comparison of the same wake, post and subscription"])

    def test_cli_wakes_requests_labels_and_privacy(self):
        p, side = self.day1()
        sp = os.path.join(self.dir, "s.cursor-facts.json")
        with open(sp, "w") as f:
            json.dump(side[0]["data"], f)
        stray = os.path.join(self.dir, "stray.json")
        with open(stray, "w") as f:
            json.dump({"snapshot_sha256": "0" * 64, "comparisons": []}, f)
        lp = os.path.join(self.dir, "labels.json")
        with open(lp, "w") as f:
            json.dump([{"seq": self.r.seq_of(self.rw2), "what": "wake", "expect": {"verdict": "candidate-repeat", "delay_s": {"approx": 0.29, "tol": 0.001}}},
                       {"seq": self.r.seq_of(self.req), "what": "request", "expect": {"response": "by-reference"}}], f)
        outs = []
        for argv in (["wakes", p, p, "--cursor-facts", sp, stray], ["requests", p], ["check-labels", p, "--labels", lp, "--cursor-facts", sp]):
            for extra in ([], ["--json"]):
                code, out = self.cli(*argv, *extra)
                self.assertEqual(code, 0, argv)
                outs.append(out)
        self.assertIn("stray.json is bound to none", outs[0])
        labels = json.loads(outs[5])
        self.assertEqual([x["agree"] for x in labels], [True, True, False])   # a mention back is not a reply
        both = json.loads(outs[1])["all"]
        self.assertEqual(both["candidate-repeat"]["wakes"], 2)
        for o in outs:
            self.assertNotIn(SECRET, o)
            self.assertNotIn(self.dir, o)
        _, data = ev.run_sql(p, "SELECT verdict FROM v_wake_verdicts ORDER BY wake_seq")
        self.assertEqual(data, [["new-work"], ["candidate-repeat"]])    # no sidecar through sql: not verified
        for q in ("SELECT cursor FROM subs", "SELECT filter FROM subs", "DELETE FROM cursor_facts", "INSERT INTO cursor_facts VALUES (1,1,1,1,1,1,1)"):
            with self.assertRaises(SystemExit, msg=q):
                ev.run_sql(p, q)


class Recruitment(Base):
    def test_who_joined_when(self):
        r = Run(self.dir)
        lead = r.agent("lead", ms=0)
        r.session("lead", 10, 1000)
        r.agent("helper", ms=400, by=lead)
        r.session("helper", 450, 900)
        a = {x["agent"]: x for x in ev.agents(self.conn(r.done()))["agents"]}
        self.assertEqual(a["helper"]["spawner"], "lead")
        self.assertEqual((a["helper"]["spawn_to_first_wake_ms"], a["helper"]["sessions_open_at_spawn"], a["helper"]["joined_after_run_start_ms"]), (50, 1, 440))
        self.assertEqual(a["lead"]["spawner"], "person " + PERSON[:8])
        self.assertIsNone(a["lead"]["model"])
        ov = ev.agents(self.conn(r.path))["overlap"]
        self.assertEqual(ov[0]["overlap_ms"], 450)


class Contract(Base):
    def test_refuses_other_schema(self):
        p = Run(self.dir, version=17).done()
        with self.assertRaisesRegex(SystemExit, "schema 17"):
            ev.open_snapshot(p)

    def test_refuses_a_live_index(self):
        p = Run(self.dir).done()
        open(p + "-wal", "wb").close()
        with self.assertRaisesRegex(SystemExit, "-wal"):
            ev.open_snapshot(p)

    def test_refuses_missing_required_table_and_non_sqlite(self):
        p = Run(self.dir, skip=("closes",)).done()
        with self.assertRaisesRegex(SystemExit, "closes"):
            ev.open_snapshot(p)
        junk = os.path.join(self.dir, "junk.sqlite")
        with open(junk, "w") as f:
            f.write("hello")
        with self.assertRaisesRegex(SystemExit, "not an SQLite"):
            ev.open_snapshot(junk)
        with self.assertRaisesRegex(SystemExit, "not a file"):
            ev.open_snapshot(os.path.join(self.dir, "nope.sqlite"))

    def test_partial_snapshot_still_reads_and_says_what_is_absent(self):
        r = Run(self.dir, skip=("tags", "refs", "proofs", "budgets", "subs"))
        r.agent = lambda label, ms=0, by=PERSON: None
        key = h("key-a")
        aid = r.event(PERSON, "kernel", 0, "agent-a")
        r.db.execute("INSERT INTO agents VALUES (?,?,?,?,?,?,?,?,NULL,0,NULL,?)", (aid, PERSON, key, "claude", SECRET, "a", None, None, r.seq))
        r.ids["a"], r.keys["a"] = aid, key
        r.session("a", 0, 10)
        p = r.done()
        s = ev.summary(p)
        self.assertEqual(s["concurrency"]["closed_sessions"], 1)
        absent = {a["table"] for a in s["coverage"]["absent_tables"]}
        self.assertTrue({"tags", "refs", "proofs", "budgets", "grants"} <= absent)
        self.assertIsNone(s["limits"]["budget_records"])
        self.assertIn("launch flags, the launcher's deadline and whether a stop fired: they are not in the index", s["cannot_establish"])

    def test_file_is_never_changed(self):
        r = Run(self.dir)
        r.agent("a")
        r.session("a", 0, 10)
        p = r.done()
        before = (ev.sha256(p), os.stat(p).st_mtime_ns, sorted(os.listdir(self.dir)))
        for cmd in (["summary"], ["usage"], ["handoffs", "--json"], ["coverage"], ["limits"], ["agents"], ["replay", "--threshold", "1"]):
            self.cli(cmd[0], p, *cmd[1:])
        self.assertEqual(before, (ev.sha256(p), os.stat(p).st_mtime_ns, sorted(os.listdir(self.dir))))

    def test_sql_reads_views_and_refuses_private_columns_and_writes(self):
        r = Run(self.dir)
        r.agent("a")
        r.session("a", 0, 10)
        r.post("a", 5)
        p = r.done()
        cols, data = ev.run_sql(p, "SELECT closed_sessions FROM v_concurrency")
        self.assertEqual(data, [[1]])
        for q in ("SELECT event FROM events", "SELECT seed FROM agents", "SELECT rule FROM spaces", "SELECT cursor FROM wakes",
                  "SELECT * FROM events", "CREATE TABLE x(a)", "INSERT INTO tags VALUES ('x', 1)", "DELETE FROM tags",
                  "ATTACH DATABASE ':memory:' AS other", "PRAGMA query_only = 0", "CREATE TEMP VIEW v_x AS SELECT event FROM events"):
            with self.assertRaises(SystemExit, msg=q):
                ev.run_sql(p, q)

    def test_compare_and_limits_print_with_nothing_closed_and_a_partial_launcher(self):
        r = Run(self.dir)
        r.agent("a")
        r.wake("a", 0)  # never closed: no mean, no read share
        p = r.done()
        manifest = os.path.join(self.dir, "manifest.json")
        with open(manifest, "w") as f:
            json.dump({"run": {"index": "run.sqlite", "launcher": {"start": 1.0}}}, f)
        for argv in (["compare", p], ["limits", p, "--manifest", manifest], ["summary", p, "--manifest", manifest]):
            code, out = self.cli(*argv)
            self.assertEqual(code, 0, argv)
            self.assertIn("n/a", out, argv)

    def test_sql_refuses_private_columns_behind_a_name_like_a_view(self):
        # a CTE or a subquery named like one of the views must not unlock a private column
        r = Run(self.dir)
        r.agent("a")
        r.post("a", 5)
        r.event(PERSON, r.work, 6, "file", blob=h("file"))
        p = r.done()
        for q in ("WITH v_x AS (SELECT event FROM events) SELECT * FROM v_x",
                  "WITH v_posts AS (SELECT blob FROM events) SELECT * FROM v_posts",
                  "WITH v_s AS MATERIALIZED (SELECT seed FROM agents) SELECT * FROM v_s",
                  "WITH v_w AS (SELECT cursor, digest FROM wakes) SELECT * FROM v_w"):
            with self.assertRaises(SystemExit, msg=q):
                ev.run_sql(p, q)
        _, data = ev.run_sql(p, "SELECT SUM(has_file) FROM v_posts")
        self.assertEqual(data, [[1]])

    def test_no_body_seed_rule_or_filter_in_any_output(self):
        r = Run(self.dir)
        lead = r.agent("lead")
        r.session("lead", 0, 100)
        r.post("lead", 50, ["lead"], ["review-request"])
        r.db.execute("INSERT INTO subs VALUES (?,?,?,NULL,?,0,NULL)", (h("sub"), lead, SECRET, SECRET))
        p = r.done()
        outs = [self.cli(c, p, "--json")[1] for c in ("summary", "usage", "handoffs", "agents", "coverage", "limits")]
        outs += [self.cli(c, p)[1] for c in ("summary", "handoffs")]
        outs.append(self.cli("compare", p, p)[1])
        for o in outs:
            self.assertNotIn(SECRET, o)
            self.assertNotIn(self.dir, o)  # no local paths


class Manifest(Base):
    def make(self, sha=None, closed_offset=0.2):
        r = Run(self.dir)
        r.agent("a")
        r.session("a", 1_000_000, 2_000_000, how="capped")
        r.session("a", 2_100_000, 2_200_000)
        p = r.done()
        m = {"one": {"index": "run.sqlite", "sha256": sha or ev.sha256(p),
                     "launcher": {"basis": "uncached", "start": 999.0, "deadline": 2500.0, "closed": 2500.0 + closed_offset},
                     "launch_flags": {"max_sessions": 6, "max_agents": 12, "session_cap_ms": 900_000}, "run_threshold": 1000}}
        mp = os.path.join(self.dir, "manifest.json")
        with open(mp, "w") as f:
            json.dump(m, f)
        return p, mp, m

    def test_limits_from_the_manifest(self):
        p, mp, m = self.make()
        s = ev.summary(p, m)
        self.assertTrue(s["sha256_matches_manifest"])
        l = s["limits"]
        self.assertEqual(l["closed_by_how"], {"capped": 1, "ended": 1})
        self.assertEqual(l["sessions_longer_than_cap"], 1)
        self.assertAlmostEqual(l["launcher"]["closed_minus_deadline_s"], 0.2)
        self.assertAlmostEqual(l["launcher"]["last_session_close_to_launcher_close_s"], 300.2)
        self.assertEqual(l["run_threshold"], {"threshold": 1000, "basis": "uncached", "final_uncached_reported": 400, "crossed": False})
        row = ev.compare([p], m)[0]
        self.assertEqual((row["run"], row["sessions"], row["uncached_reported"], row["launcher_closed_minus_deadline_s"]), ("one", 2, 400, l["launcher"]["closed_minus_deadline_s"]))

    def test_verify_catches_a_changed_file(self):
        p, mp, _ = self.make(sha="0" * 64)
        code, out = self.cli("verify", "--manifest", mp)
        self.assertEqual(code, 1)
        self.assertIn("CHANGED", out)
        with open(mp) as f:
            self.assertFalse(ev.summary(p, json.load(f))["sha256_matches_manifest"])

    def test_every_command_runs(self):
        p, mp, _ = self.make()
        for argv in (["summary", p, "--manifest", mp], ["concurrency", p, p], ["agents", p], ["usage", p], ["handoffs", p],
                     ["replay", p, "--threshold", "100"], ["limits", p, "--manifest", mp], ["coverage", p], ["compare", p, p],
                     ["sql", p, "SELECT * FROM v_sessions"], ["views"], ["verify", "--manifest", mp],
                     ["wakes", p, "--manifest", mp], ["requests", p]):
            for extra in ([], ["--json"]) if argv[0] != "views" else ([],):
                code, out = self.cli(*argv, *extra)
                self.assertEqual(code, 0, argv)
                self.assertTrue(out.strip(), argv)
                if extra:
                    json.loads(out)


if __name__ == "__main__":
    unittest.main()
