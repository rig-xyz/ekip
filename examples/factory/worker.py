"""The factory's stand-in worker: a command body, no model. Inert by default.

Each wake it reads the worker lens (factory.py), and for each action dispatched to it:
says it started, then, unless the effect is already in the project's ledger (reconcile:
an earlier attempt did it and crashed before reporting), appends one line to
$FACTORY_PROJECT/effects.jsonl, keyed by request and revision, and reports a result that
names the revision it evaluated and the evidence. It subscribes to its mentions first, so that a crash leaves it armed.

Markers in a request's text make it misbehave, for tests and the trial, as a person asked:
  [slow]                 sleeps 1.5 s before reporting (under the trial's stall limit)
  [hang]                 never reports: the node ends the session at the body's stall limit
  [lost-wake]            on attempt 1, does nothing at all, as if the wake were lost
  [crash-after-effect]   on attempt 1, writes the effect and exits before reporting
  [fail]                 reports a failed check
  [no-evidence]          reports a pass with no evidence
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import factory  # noqa: E402


def ledger(project):
    path = os.path.join(project, "effects.jsonl")
    try:
        with open(path) as f:
            return [json.loads(line) for line in f if line.strip()]
    except FileNotFoundError:
        return []


def main():
    opening = json.load(sys.stdin)
    call = factory.kernel(opening["mcp"])
    me = opening["agent"]
    seed = json.loads(opening["digest"]["seed"]["body"])
    space = seed["factory"]
    project = os.environ["FACTORY_PROJECT"]
    rows, cursor = factory.read_all(call, space)
    # armed first: a session that crashes or is ended still wakes on the next dispatch
    call("subscribe", {"filter": {"in": [space], "tags": ["@" + me]}, "cursor": cursor})
    lens = factory.worker_lens(rows, me, int(time.time() * 1000))
    for act in lens["queue"]:
        text = act["text"] or ""
        first = act["attempt"] == 1
        if "[lost-wake]" in text and first:
            continue
        factory.emit_factory(call, space, "started", {"request": act["request"], "revision": act["revision"], "action": act["action"]}, [act["dispatch"]])
        done = [i for i, line in enumerate(ledger(project)) if line.get("effect") == act["effect"]]
        if done:
            evidence = {"effect": act["effect"], "file": "effects.jsonl", "line": done[0] + 1}
            factory.emit_factory(call, space, "result", {"request": act["request"], "revision": act["revision"], "action": act["action"], "verdict": "pass", "evidence": evidence, "reconciled": True}, [act["dispatch"], act["revision"]])
            continue
        if "[hang]" in text:
            time.sleep(3600)
        if "[slow]" in text:
            time.sleep(1.5)
        with open(os.path.join(project, "effects.jsonl"), "a") as f:
            f.write(json.dumps({"effect": act["effect"], "action": act["action"], "text": text}, sort_keys=True) + "\n")
        n = len(ledger(project))
        if "[crash-after-effect]" in text and first:
            os._exit(1)
        verdict = "fail" if "[fail]" in text else "pass"
        evidence = None if "[no-evidence]" in text else {"effect": act["effect"], "file": "effects.jsonl", "line": n}
        factory.emit_factory(call, space, "result", {"request": act["request"], "revision": act["revision"], "action": act["action"], "verdict": verdict, "evidence": evidence, "reconciled": False}, [act["dispatch"], act["revision"]])


if __name__ == "__main__":
    main()
