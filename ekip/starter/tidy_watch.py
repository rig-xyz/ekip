# The swarm's health check, as a script body: no model turns while all is well.
# On each wake it reads `inspect`, and posts in the main space only when the set of problems
# changed since it last posted: a harness seen to be signed out, an agent whose last
# sessions failed or were capped, a gate stuck. Then it arms its next timer and ends.
#
# Seed JSON: {"main": "<space id>", "every_ms": 1800000}
import json, sys, urllib.request

MARK = "signature: "


def main():
    opening = json.load(sys.stdin)
    mcp, digest = opening["mcp"], opening["digest"]
    seed = json.loads(digest["seed"]["body"])
    main_space = seed["main"]
    every = int(seed.get("every_ms") or 1800000)

    def call(tool, arguments):
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        headers = {"Authorization": "Bearer " + mcp["token"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        with urllib.request.urlopen(urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers)) as answer:
            raw = json.load(answer)
        content = raw.get("result", {}).get("content", [])
        if content and isinstance(content[0].get("text"), str):
            return json.loads(content[0]["text"])
        return raw

    state = call("inspect", {})
    items = []
    for h in state.get("harnesses", []):
        # false only when a sign-in was seen to fail; null is unknown: an open harness signs
        # in as its own program does, which the kernel does not see, and that is no problem
        if h.get("kind") == "builtin" and h.get("logged_in") is False:
            what = "lacks a credential a sealed body needs" if h.get("login") == "missing" else "is signed out"
            fix = h.get("fix")
            key = "harness:" + str(h.get("id")) + ":" + str(h.get("login") or "signed_out")
            msg = "harness " + str(h.get("id")) + " " + what + (": " + str(fix) if fix else "")
            items.append((key, msg))
    for a in state.get("agents", []):
        # Finished unarmed agents are no longer running or retrying; ignore stale gate/failure flags.
        if a.get("unarmed"):
            continue
        aid = str(a.get("id") or a.get("key") or "")
        name = a.get("label") or aid[:8]
        if (a.get("recent_failures") or 0) >= 2:
            items.append((
                "failures:" + (aid or str(name)),
                "agent " + str(name) + " failed its last " + str(a["recent_failures"]) + " sessions",
            ))
        if a.get("stuck_gates"):
            items.append((
                "stuck:" + (aid or str(name)),
                "agent " + str(name) + " has a stuck gate",
            ))
    items.sort(key=lambda pair: pair[0])
    keys = [k for k, _ in items]
    problems = [m for _, m in items]

    last, cursor = None, ""
    for _ in range(20):
        page = call("query", {"filter": {"in": [main_space], "tags": ["tidy-watch"]}, "cursor": cursor, "limit": 100})
        batch = page.get("events", [])
        for found in batch:
            body = found.get("event", {}).get("body", "")
            if MARK in body:
                try:
                    last = json.loads(body.rsplit(MARK, 1)[1])
                except ValueError:
                    pass
        nxt = page.get("cursor", "")
        if not batch or len(batch) < 100 or nxt == cursor:
            break
        cursor = nxt

    if keys != (last or []):
        text = "[ekip] " + ("; ".join(problems) if problems else "all clear again: nothing needs care now")
        call("emit", {"space": main_space, "tags": ["tidy-watch"], "body": text + "\n" + MARK + json.dumps(keys)})
    call("subscribe", {"timer": every})


if __name__ == "__main__":
    main()
