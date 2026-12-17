"""Tests for scripts/mention-replay.py, on synthetic schema-18 snapshots made in temporary folders.

    python3 -I -m unittest discover -s scripts -p 'test_mention_replay.py'
"""

import importlib.util
import io
import json
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import test_run_evidence as base  # noqa: E402  the synthetic Run builder

spec = importlib.util.spec_from_file_location("mention_replay", os.path.join(HERE, "mention-replay.py"))
mr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mr)

h, PERSON, SECRET = base.h, base.PERSON, base.SECRET


class World(base.Run):
    """A Run with grants, undone and replay hints, as the snapshots carry them."""

    def __init__(self, folder, hints=True, grants=True):
        super().__init__(folder)
        if grants:
            self.db.execute("CREATE TABLE grants(id TEXT PRIMARY KEY, giver TEXT NOT NULL, holder TEXT NOT NULL, what TEXT NOT NULL, space TEXT, "
                            "pass INTEGER NOT NULL, bodies TEXT, scripts INTEGER NOT NULL DEFAULT 0, spaces INTEGER, sealed_only INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL)")
            self.db.execute("CREATE TABLE undone(undid TEXT PRIMARY KEY, id TEXT NOT NULL, by TEXT NOT NULL, seq INTEGER NOT NULL)")
            self.db.execute("CREATE TABLE unsubs(of TEXT PRIMARY KEY, id TEXT NOT NULL, by TEXT NOT NULL, seq INTEGER NOT NULL)")
        self.grants = grants
        if hints:
            self.db.execute("CREATE TABLE replay_hints(seq integer primary key, kind text, last_words_prefix integer)")
        self.hints = hints

    def reader(self, label, ms=0, space=None):
        gid = self.event(PERSON, "kernel", ms, "grant")
        self.db.execute("INSERT INTO grants VALUES (?,?,?,?,?,0,NULL,0,NULL,0,?)", (gid, PERSON, self.keys[label], "read", space or self.work, self.seq))
        return gid

    def undo(self, what, by_label, ms):
        uid = self.event(self.keys[by_label], "kernel", ms, "undo")
        self.db.execute("INSERT INTO undone VALUES (?,?,?,?)", (what, uid, self.keys[by_label], self.seq))
        return uid

    def hint(self, seq, kind, last_words=0):
        self.db.execute("INSERT INTO replay_hints VALUES (?,?,?)", (seq, kind, last_words))


class Replay(base.Base):
    def world(self, **kw):
        w = World(self.dir, **kw)
        for a in ("a", "b"):
            w.agent(a)
            if w.grants:
                w.reader(a)
        return w

    def one(self, w):
        rep = mr.replay(w.done())
        peer = [m for m in rep["mentions"] if not m["class"].startswith("not-a-peer")]
        self.assertEqual(len(peer), 1, rep["mentions"])
        return peer[0], rep

    def test_call_then_write_is_an_opportunity_with_lead_time(self):
        w = self.world()
        b = w.wake("b", 1_000)
        m = w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000)              # the reply to this write could carry a notice
        w.post("b", 9_000)              # a later decision it could still inform
        w.close(b, 10_000)
        w.session("b", 40_000, 50_000)  # today the mention reaches it here
        r, rep = self.one(w)
        self.assertEqual((r["class"], r["strict"], r["carrier_kind"]), ("call-then-write", True, "post"))
        self.assertEqual((r["opportunity_ms"], r["to_next_decision_ms"], r["lead_to_next_wake_ms"], r["left_in_session_ms"]), (3_000, 6_000, 37_000, 7_000))
        self.assertEqual(rep["tally"]["sensitivity"]["strict, doubtful dropped"], 1)
        self.assertEqual(r["event_id"], m)

    def test_only_wrap_up_after_the_carrier_is_lenient_not_strict(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000)
        w.sub("b", 4_000)
        w.close(b, 5_000)
        r, rep = self.one(w)
        self.assertEqual((r["class"], r["strict"]), ("call-then-write", False))
        self.assertEqual(rep["tally"]["sensitivity"]["lenient: any later write"], 1)
        self.assertEqual(rep["tally"]["sensitivity"]["strict: a later write that is not wrap-up"], 0)

    def test_terminal_only_and_no_evidence(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.sub("b", 3_000)
        w.close(b, 4_000)
        r, _ = self.one(w)
        self.assertEqual((r["class"], r["carrier_kind"]), ("terminal-only", "subscribe"))
        self.tearDown(); self.setUp()
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.close(b, 4_000)
        r, _ = self.one(w)
        self.assertEqual(r["class"], "no-evidence")

    def test_mention_after_the_close_is_not_while_working(self):
        w = self.world()
        w.session("b", 1_000, 2_000)
        w.post("a", 3_000, mentions=["b"])
        r, _ = self.one(w)
        self.assertEqual(r["class"], "not-while-working")

    def test_self_and_person_mentions_are_not_peer_mentions(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("b", 2_000, mentions=["b"])
        w.event(PERSON, w.work, 2_500, "steer", origin="person")
        w.db.execute("INSERT INTO tags VALUES (?, ?)", ("@" + w.keys["b"], w.seq))
        w.post("b", 3_000)
        w.post("b", 4_000)
        w.close(b, 5_000)
        rep = mr.replay(w.done())
        self.assertEqual(sorted(m["class"] for m in rep["mentions"]), ["not-a-peer:person", "not-a-peer:self"])
        self.assertEqual(rep["tally"]["direct_peer"], 0)

    def test_ordering_is_by_sequence_and_a_shared_millisecond_is_flagged(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("b", 2_000)                   # before the mention in the log: carries nothing
        w.post("a", 2_000, mentions=["b"])
        w.post("b", 2_000)                   # same millisecond, after in the log
        w.post("b", 3_000)
        w.close(b, 4_000)
        r, rep = self.one(w)
        self.assertEqual(r["class"], "call-then-write")
        self.assertEqual(len(r["writes_after"]), 2)
        self.assertIn("same-ms", r["flags"])
        self.assertEqual(rep["tally"]["sensitivity"]["lenient, doubtful dropped"], 0)

    def test_no_read_grant_and_revoked_before_the_opportunity(self):
        w = World(self.dir)
        w.agent("a"); w.agent("b"); w.reader("a")
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        r, _ = self.one(w)
        self.assertIn("no-read-grant", r["flags"])
        self.tearDown(); self.setUp()
        w = World(self.dir)
        w.agent("a"); w.agent("b"); w.reader("a")
        g = w.reader("b")
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.undo(g, "a", 2_500)
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        r, _ = self.one(w)
        self.assertNotIn("no-read-grant", r["flags"])
        self.assertIn("revoked-before-opportunity", r["flags"])

    def test_snapshot_without_grants_says_unknown(self):
        w = self.world(grants=False, hints=False)
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        r, rep = self.one(w)
        self.assertIn("grants-unknown", r["flags"])
        self.assertIn("undo-unknown", r["flags"])
        self.assertFalse(rep["hints"])

    def test_undone_tainted_and_automatic_are_flagged(self):
        w = self.world()
        b = w.wake("b", 1_000)
        m = w.post("a", 2_000, mentions=["b"])
        w.hint(w.seq, "post", last_words=1)
        w.undo(m, "a", 2_100)
        t = w.event(w.keys["a"], w.work, 2_200, "outside", tainted=1)
        w.db.execute("INSERT INTO tags VALUES (?, ?)", ("@" + w.keys["b"], w.seq))
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        rep = mr.replay(w.done())
        by = {x["event_id"]: x for x in rep["mentions"]}
        self.assertIn("automatic", by[m]["flags"])
        self.assertIn("undone", by[m]["flags"])
        self.assertIn("tainted-or-outside", by[t]["flags"])
        self.assertEqual(rep["tally"]["sensitivity"]["lenient, doubtful dropped"], 0)

    def test_a_burst_on_one_reply_is_one_carrier(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.post("a", 2_100, mentions=["b"])
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        rep = mr.replay(w.done())
        self.assertEqual((rep["tally"]["classes"]["call-then-write"], rep["tally"]["unique_carriers"]), (2, 1))

    def test_already_seen_in_session(self):
        w = self.world()
        b = w.wake("b", 1_000)
        m = w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000, refs=[m]); w.post("b", 4_000)
        w.close(b, 5_000)
        r, rep = self.one(w)
        self.assertIn("seen-in-session", r["flags"])
        self.assertEqual(rep["tally"]["sensitivity"]["strict, doubtful and referenced in session dropped"], 0)

    def test_proofs_are_not_calls(self):
        w = self.world()
        w.post("a", 500, mentions=["b"])
        b = w.wake("b", 1_000)          # the mention is before: not while working
        w.close(b, 2_000)
        r, _ = self.one(w)
        self.assertEqual(r["class"], "not-while-working")

    def test_never_reads_a_body_and_writes_nothing(self):
        w = self.world()
        b = w.wake("b", 1_000)
        w.post("a", 2_000, mentions=["b"])
        w.post("b", 3_000); w.post("b", 4_000)
        w.close(b, 5_000)
        path = w.done()
        before = base.ev.sha256(path)
        out = io.StringIO()
        self.assertEqual(mr.main([path, "--json"], out=out), 0)
        self.assertNotIn(SECRET, out.getvalue())
        json.loads(out.getvalue())
        out = io.StringIO()
        mr.main([path], out=out)
        self.assertNotIn(SECRET, out.getvalue())
        self.assertEqual(base.ev.sha256(path), before)

    def test_unlisted_input_fails_before_any_report(self):
        path = self.world().done()
        manifest = os.path.join(self.dir, "manifest.json")
        with open(manifest, "w") as f:
            json.dump({}, f)
        out = io.StringIO()
        self.assertEqual(mr.main([path, "--manifest", manifest], out=out), 1)
        self.assertEqual(out.getvalue(), "")

    def test_a_writer_without_an_agent_record_is_not_a_peer(self):
        w = self.world()
        w.event(h("unregistered"), w.work, 1000, "post")
        w.db.execute("INSERT INTO tags VALUES (?, ?)", ("@" + w.keys["b"], w.seq))
        rep = mr.replay(w.done())
        self.assertEqual(rep["tally"]["mentions"], 1)
        self.assertEqual(rep["tally"]["direct_peer"], 0)

    def test_even_number_of_leads_uses_both_middle_values(self):
        w = self.world()
        b = w.wake("b", 1000)
        w.post("a", 2000, mentions=["b"])
        w.post("b", 3000)
        w.post("a", 4000, mentions=["b"])
        w.post("b", 5000)
        w.post("b", 6000)
        w.close(b, 7000)
        w.session("b", 10000, 15000)
        tally = mr.replay(w.done())["tally"]
        self.assertEqual(tally["lead_to_next_wake_ms"]["median"], 6000)
        self.assertEqual(tally["to_next_decision_ms"]["median"], 1500)

    def test_a_manifest_mismatch_fails(self):
        w = self.world()
        path = w.done()
        manifest = os.path.join(self.dir, "manifest.json")
        with open(manifest, "w") as f:
            json.dump({"run": {"index": os.path.basename(path), "sha256": "0" * 64}}, f)
        self.assertEqual(mr.main([path, "--manifest", manifest], out=io.StringIO()), 1)


if __name__ == "__main__":
    unittest.main()
