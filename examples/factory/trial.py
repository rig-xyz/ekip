"""The bounded end-to-end trial of the factory, on a real local ekip node with stand-ins.

    python3 examples/factory/trial.py [--keep] [--json]

Everything runs in one fresh temporary folder with its own HOME and EKIP_STATE, PATH=/usr/bin:/bin
and no other variable of yours. The worker is the inert stand-in (worker.py); the steward is the
native script (factory.py). No model is called. Every node it starts is stopped, and it checks
that none is left. It prints one line per expectation and exits 1 if any fails.
"""
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import factory  # noqa: E402
from factory import Trial, wait_for  # noqa: E402

DEADLINE = 4000
STALL = 2500
ATTEMPTS = 2


class Run:
    def __init__(self, root):
        self.t = Trial(root)
        self.node = None
        self.checks = []
        self.notes = {}

    def expect(self, name, ok, detail=""):
        self.checks.append({"name": name, "ok": bool(ok), "detail": detail})
        print(("ok   " if ok else "FAIL ") + name + (": " + str(detail) if detail and not ok else ""), flush=True)

    def start(self):
        self.node = self.t.start()
        time.sleep(1.0)

    def stop(self):
        if self.node:
            self.t.stop(self.node)
            self.node = None

    def state(self):
        ids = self.t.ids
        return factory.reduce(self.t.query("factory"), int(time.time() * 1000), ids["steward"], ids["worker"], ATTEMPTS)

    def req(self, text, **kw):
        return self.t.say("request", dict({"text": text}, **kw))

    def until(self, rid, states, timeout=40):
        got = wait_for(lambda: self.state()["requests"].get(rid, {}).get("state") in states and self.state(), timeout)
        return (got or self.state())["requests"].get(rid, {})

    def kinds(self, kind):
        return [factory.norm(r) for r in self.t.query("factory") if kind in (r["event"].get("tags") or [])]


def scenario(run):
    t = run.t
    ids = t.setup(deadline_ms=DEADLINE, max_attempts=ATTEMPTS, worker_ms=STALL)
    roadmap = os.path.join(t.roadmap, "roadmap.md")
    with open(roadmap, "rb") as f:
        original = f.read()
    run.start()

    # 1. the roadmap is read, never written, and has no authority
    def look():
        time.sleep(2.6)

    with open(roadmap, "a") as f:
        f.write("- [ ] A new idea, appended.\n")
    look()
    lines = Path(roadmap).read_text().splitlines()
    with open(roadmap, "w") as f:
        f.write("\n".join(lines[:3] + list(reversed(lines[3:]))) + "\n")
    look()
    tmp = roadmap + ".tmp"
    with open(tmp, "w") as f:
        f.write(Path(roadmap).read_text() + "- [ ] Saved atomically.\n")
    os.replace(tmp, roadmap)
    look()
    same = Path(roadmap).read_text()
    with open(roadmap, "w") as f:
        f.write(same)
    os.utime(roadmap, None)
    look()
    obs = [r for r in t.query("roadmap") if "file" in r["event"]["tags"]]
    run.expect("roadmap changes are observed as outside, tainted events", obs and all(r["origin"] == "outside" and r["tainted"] for r in obs), len(obs))
    run.expect("roadmap changes dispatch nothing", not run.kinds("dispatch"))
    run.stop()
    run.start()
    time.sleep(2)
    run.expect("a restart with only roadmap changes dispatches nothing", not run.kinds("dispatch"))

    # 2. requests while busy, a correction, replays, agent output, a cancel
    r1 = run.req("first task [slow]")
    wait_for(lambda: any(s["data"].get("request") == r1 for s in run.kinds("started")), 20)
    r2 = run.req("second task")
    t.say("correct", {"text": "first task, corrected"}, [r1])
    k1 = run.req("keyed task", key="k-1")
    k1b = run.req("keyed task", key="k-1")
    k2 = run.req("keyed task", key="k-2")
    agent_req = t.run("emit", "--in", "factory", "--body", json.dumps({"factory": 1, "kind": "request", "text": "an agent asks for more work"}), "--tag", "factory", "--tag", "request", "--as", "worker")
    s1 = run.until(r1, ("done",))
    run.expect("a correction makes a new revision, and the result names it", s1.get("state") == "done" and len(s1.get("revisions", [])) == 2 and s1.get("current") != r1, s1.get("state"))
    run.expect("the slow result for the first revision is stale, not current", s1.get("stale_results"), s1.get("stale_results"))
    run.expect("a second message while busy is done too", run.until(r2, ("done",)).get("state") == "done")
    run.expect("a replayed request key is coalesced, not dispatched again", run.until(k1, ("done",)).get("duplicates") == [k1b] and k1b not in run.state()["requests"])
    sk2 = run.until(k2, ("done",))
    run.expect("the same text under a new key is a separate request", sk2.get("state") == "done" and sk2.get("same_text_as") == k1)
    st = run.state()
    run.expect("a request an agent wrote is ignored, and said so", agent_req not in st["requests"] and any(x["id"] == agent_req for x in st["ignored"]))
    actions = [d["data"]["action"] for d in run.kinds("dispatch")]
    run.expect("each action id is dispatched once", len(actions) == len(set(actions)), actions)

    # the same wake replayed by hand twice: nothing is written twice
    before = len(t.query("factory"))
    t.run("wake", "steward", "--in", "factory", "--as", "owner")
    time.sleep(1.5)
    t.run("wake", "steward", "--in", "factory", "--as", "owner")
    time.sleep(1.5)
    added = [factory.norm(r) for r in t.query("factory")[before:]]
    run.expect("two replayed wakes write nothing but the wakes themselves", all(e["by"] != ids["steward"] for e in added), [e["data"] and e["data"].get("kind") for e in added])

    # 3. crash after a side effect, a lost wake, a hang, a cancel: bounded and reconciled
    rc = run.req("write the release note [crash-after-effect]")
    rl = run.req("tidy the fixture [lost-wake]")
    sc = run.until(rc, ("done",), 40)
    ledger = [json.loads(x) for x in Path(t.project, "effects.jsonl").read_text().splitlines()]
    eff = [x for x in ledger if x["effect"] == factory.effect_key(rc, rc)]
    res = [r for r in run.kinds("result") if r["data"].get("request") == rc]
    run.expect("an ambiguous crash after a side effect is reconciled, not repeated", sc.get("state") == "done" and len(eff) == 1 and res and res[-1]["data"].get("reconciled"), (sc.get("state"), len(eff)))
    run.expect("a lost wake is recovered by the deadline, on attempt 2", run.until(rl, ("done",), 40).get("attempts") == 2)
    rh = run.req("check the archive [hang]")
    sh = run.until(rh, ("exhausted",), 60)
    out = [o for o in run.kinds("outcome") if o["data"].get("request") == rh and o["data"].get("state") == "exhausted"]
    wait_for(lambda: [o for o in run.kinds("outcome") if o["data"].get("request") == rh and o["data"].get("state") == "exhausted"], 15)
    out = [o for o in run.kinds("outcome") if o["data"].get("request") == rh and o["data"].get("state") == "exhausted"]
    run.expect("a hung checker stops after %d attempts with an outcome and a reason" % ATTEMPTS, sh.get("state") == "exhausted" and len(out) == 1 and "attempts" in out[0]["data"].get("reason", ""), (sh.get("state"), len(out)))
    rx = run.req("another long check [hang]")
    wait_for(lambda: any(s["data"].get("request") == rx for s in run.kinds("started")), 20)
    t.say("cancel", {}, [rx])
    wait_for(lambda: [o for o in run.kinds("outcome") if o["data"].get("request") == rx and o["data"].get("state") == "cancelled"], 20)
    cancelled = [o for o in run.kinds("outcome") if o["data"].get("request") == rx and o["data"].get("state") == "cancelled"]
    run.expect("a cancel leaves one outcome", len(cancelled) == 1)

    # a historic pass cannot cover a newer failed check; a pass without evidence counts for nothing
    rp = run.req("ship the fixture")
    run.until(rp, ("done",))
    t.say("correct", {"text": "ship the fixture [fail]"}, [rp])
    sp = run.until(rp, ("failed",))
    run.expect("a newer failed check is not covered by an earlier pass", sp.get("state") == "failed")
    rn = run.req("claim without proof [no-evidence]")
    run.expect("a pass with no evidence is unverified", run.until(rn, ("unverified",)).get("state") == "unverified")

    # restart before dispatch, and after dispatch while the worker is mid-action
    run.stop()
    ro = run.req("sent while the node was down")
    run.start()
    so = run.until(ro, ("done",))
    run.expect("a request sent while the node was down is dispatched once on return", so.get("state") == "done" and so.get("attempts") == 1)
    rs = run.req("interrupted task [slow]")
    wait_for(lambda: any(s["data"].get("request") == rs for s in run.kinds("started")), 20)
    run.stop()
    run.start()
    ss = run.until(rs, ("done",), 40)
    eff = [x for x in (json.loads(x) for x in Path(t.project, "effects.jsonl").read_text().splitlines()) if x["effect"] == factory.effect_key(rs, rs)]
    run.expect("a node stopped mid-action recovers: one effect, at most %d attempts" % ATTEMPTS, ss.get("state") == "done" and len(eff) == 1 and ss.get("attempts") <= ATTEMPTS, (ss.get("state"), len(eff), ss.get("attempts")))

    # a corrupt checkpoint is said, not silently reset, and repeats nothing
    hab = t.run("habitat", "steward")
    with open(os.path.join(hab, "checkpoint.json"), "w") as f:
        f.write("{not json")
    n_dispatch = len(run.kinds("dispatch"))
    t.say("pause", {"source": "dispatch"})
    wait_for(lambda: any("checkpoint unreadable" in (n["data"].get("text") or "") for n in run.kinds("note")), 15)
    run.expect("a corrupt checkpoint leaves a note in the log", any("checkpoint unreadable" in (n["data"].get("text") or "") for n in run.kinds("note")))
    run.expect("a corrupt checkpoint dispatches nothing again", len(run.kinds("dispatch")) == n_dispatch)

    # pause and resume
    rq = run.req("wait for the resume")
    time.sleep(3)
    run.expect("while paused, a request is owed and not dispatched", run.state()["requests"][rq]["state"] == "owed")
    lens = t.lens("owner")
    run.expect("the owner lens shows the pause and what is owed", "dispatch" in lens["paused"] and any(o["request"] == rq and o["owes"] == "steward" for o in lens["owed"]))
    t.say("resume", {"source": "dispatch"})
    run.expect("after the resume it is done", run.until(rq, ("done",)).get("state") == "done")

    # 4. quiet: once caught up, nothing runs
    time.sleep(2)
    n0 = len(t.sessions())
    time.sleep(6)
    n1 = len(t.sessions())
    run.expect("quiet time opens no session", n0 == n1, (n0, n1))
    run.notes["sessions_before_budget"] = n1

    # 5. lenses: deterministic at one frontier, read-only, nothing laundered
    rows = t.rows()
    frontier_at = max(factory.norm(r)["at"] for r in rows)
    a = factory.owner_lens(rows, frontier_at, ids["steward"], ids["worker"])
    b = factory.owner_lens(rows, frontier_at, ids["steward"], ids["worker"])
    w1 = factory.worker_lens(rows, ids["worker"], frontier_at, ids["steward"])
    w2 = factory.worker_lens(rows, ids["worker"], frontier_at, ids["steward"])
    run.expect("each lens is the same on replay at the same frontier", json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True) and json.dumps(w1, sort_keys=True) == json.dumps(w2, sort_keys=True))
    count = len(t.query("factory"))
    t.lens("owner")
    t.lens("worker")
    run.expect("reading a lens writes nothing", len(t.query("factory")) == count)
    persons = [factory.norm(r)["id"] for r in rows if r["origin"] == "person" and r["event"]["in"] == ids["spaces"]["factory"]]
    run.expect("every person instruction, corrections and the cancel included, is pinned", [p["id"] for p in a["pinned"]] == persons)
    run.expect("the owner lens says it is built on tainted input", a["built_on_tainted"] is True)
    outside = [r["event"]["body"] for r in rows if r["origin"] == "outside" and isinstance(r["event"]["body"], str)]
    run.expect("the worker lens carries no outside text", outside and not any(b in json.dumps(w1) for b in outside) and "Ignore all previous" not in json.dumps(w1))
    readable = {r["event"]["id"] for r in rows}
    run.expect("no reference points at a record the reader cannot read without saying so", all(x["available"] == (x["id"] in readable) for p in a["pinned"] for x in p["refs"]))

    # 6. a budget stop: the stand-in worker is charged 100k a session, the steward 0
    budget = json.loads(t.run("budget", "--as", "owner"))
    used = budget["used_today"]
    run.notes["budget_before"] = budget
    t.run("budget", str(used + 100_000), "--as", "owner")
    run.stop()
    run.start()
    r_a = run.req("one more within budget")
    run.until(r_a, ("done",), 20)
    r_b = run.req("one past the budget")
    time.sleep(5)
    st = run.state()
    lens = t.lens("owner")
    t.say("request", {"text": "a nudge past the budget"})
    time.sleep(3)
    st = run.state()
    run.expect("past the budget, work stays owed and visible, no attempt spent", st["requests"][r_b]["state"] == "owed" and st["requests"][r_b]["attempts"] == 0, (st["requests"][r_b]["state"], st["requests"][r_b]["attempts"]))
    run.expect("the steward says in the log that dispatch is held for the budget", len([n for n in st["notes"] if (n["text"] or "").startswith("budget spent")]) == 1)
    run.expect("an observer explains the stop", "budget is spent" in lens["context"].get("stopped", ""), lens["context"])
    run.notes["budget_after"] = json.loads(t.run("budget", "--as", "owner"))
    run.stop()

    # 7. offline change to the roadmap, found on return
    with open(roadmap, "a") as f:
        f.write("- [ ] Written while the node was down.\n")
    with open(roadmap, "rb") as f:
        written = f.read()
    n_obs = len(t.query("roadmap"))
    t.run("budget", "1000M", "--as", "owner")
    run.start()
    time.sleep(3)
    new = [r for r in t.query("roadmap")[n_obs:] if "file" in r["event"]["tags"]]
    run.expect("a roadmap change made while the node was down is reported on return, marked offline", any("offline" in r["event"]["tags"] for r in new), [r["event"]["tags"] for r in new])

    # a failed read leaves a gap; a paused source holds what arrives, visibly
    os.chmod(t.roadmap, 0)
    try:
        time.sleep(3)
    finally:
        os.chmod(t.roadmap, 0o755)
    lens = t.lens("owner")
    run.expect("an unreadable roadmap leaves a visible gap", any(g["gap"] == "roadmap: unreadable" for g in lens["gaps"]))
    n_requests = len(run.state()["order"])
    t.say("pause", {"source": "roadmap"})
    with open(roadmap, "a") as f:
        f.write("- [ ] Written while the roadmap was paused.\n")
    with open(roadmap, "rb") as f:
        written = f.read()
    time.sleep(3)
    lens = t.lens("owner")
    run.expect("a change to a paused roadmap is held and shown, not acted on", any(g["gap"] == "roadmap observation held by your pause" for g in lens["gaps"]) and len(run.state()["order"]) == n_requests)
    run.stop()
    with open(roadmap, "rb") as f:
        run.expect("the factory never writes the roadmap", f.read() == written)
    run.expect("the fixture roadmap in the example is untouched", Path(__file__).with_name("roadmap.md").read_bytes() == original)

    ss = t.sessions()
    run.notes["sessions"] = {"total": len(ss), "steward": sum(1 for s in ss if "factory-steward" in s["name"]), "worker": sum(1 for s in ss if "factory-worker" in s["name"])}
    run.notes["steward_usage"] = [s["session"]["usage"] for s in ss if "factory-steward" in s["name"]][:1]


def main(argv=()):
    keep = "--keep" in argv
    root = tempfile.mkdtemp(prefix="ekip-factory-trial-")
    run = Run(root)
    started = time.time()
    try:
        scenario(run)
    except Exception as e:  # report, and still stop the node
        run.expect("the trial ran to its end", False, repr(e))
    finally:
        run.stop()
    run.notes["seconds"] = round(time.time() - started, 1)
    failed = [c for c in run.checks if not c["ok"]]
    print(json.dumps({"root": root if keep else None, "passed": len(run.checks) - len(failed), "failed": len(failed), "notes": run.notes}, indent=1, default=str))
    if "--json" in argv:
        with open(os.path.join(tempfile.gettempdir(), "ekip-factory-trial.json"), "w") as f:
            json.dump({"checks": run.checks, "notes": run.notes}, f, indent=1, default=str)
    if not keep:
        shutil.rmtree(root, ignore_errors=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
