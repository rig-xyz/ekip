# A stand-in for the harness of a team's agents: it does what the page it was given says, as far
# as a test needs, and calls no model. Which page it is, it reads from its seed.
import json, re, sys, urllib.request

opening = json.load(sys.stdin)
mcp, digest = opening["mcp"], opening["digest"]
seed = digest["seed"]["body"]
first = any(w["kind"] == "spawn" for w in digest["why"])


def call(tool, **arguments):
    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
    headers = {"Authorization": "Bearer " + mcp["token"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    with urllib.request.urlopen(urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers)) as answer:
        result = json.load(answer)["result"]
    if result.get("isError"):
        sys.exit(tool + ": " + result["content"][0]["text"])
    return json.loads(result["content"][0]["text"])


def find(space, tag):
    return [found["event"] for found in call("query", filter={"in": [space], "tags": [tag]}, limit=100)["events"]]


def both(space):
    return [{"what": "read", "space": space}, {"what": "write", "space": space}]


def builder():
    desk = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    verdicts = find(desk, "verdict")
    if not find(desk, "ready"):
        call("emit", space=desk, body="a change", tags=["ready"])
    elif verdicts and not any(post["by"] == digest["agent"] for post in find(main, "settled")):
        call("emit", space=main, body="settled", tags=["settled"], refs=[verdicts[-1]["id"]])
    call("subscribe", filter={"in": [desk], "tags": ["verdict"]})


def reviewer():
    desk = re.search(r"a change in (\w+)", seed)[1]
    judged = [ref for verdict in find(desk, "verdict") for ref in verdict.get("refs", [])]
    for post in find(desk, "ready"):
        if post["id"] not in judged:
            call("emit", space=desk, body="holds", tags=["verdict"], refs=[post["id"]])


def climber():
    climb = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    if not first:
        for stop in find(climb, "stop"):
            call("emit", space=main, body=stop["body"], tags=["climbed"], refs=[stop["id"]])
        return
    call("emit", space=climb, body=json.dumps({"direction": "lower", "baseline": 10, "target": 5}), tags=["goal"])
    board = {"space": climb, "orchestrator": digest["agent"], "direction": "lower", "baseline": 10, "target": 5, "plateau": 6, "max_attempts": 20, "count": 1}
    script = re.search(r"Spawn the script (\w+)", seed)[1]
    call("spawn", script=script, interpreter="python", seed=json.dumps(board), grants=both(climb))
    call("subscribe", filter={"in": [climb], "tags": ["stop"]})
    for score in (9, 7, 5):
        call("spawn", body="claude", seed=json.dumps({"do": "attempt", "space": climb, "score": score}), grants=both(climb))


def busy(page):
    # one that starts a helper, keeps a schedule and listens for a poke, as its helper does
    call("emit", space=page["space"], body=json.dumps(page), tags=[page["do"]])
    if first:
        call("subscribe", filter={"in": [page["space"]], "tags": ["poke"]}, repeat=True)
        if page["do"] == "busy":
            call("subscribe", timer=500, repeat=True)
            call("spawn", body="claude", seed=json.dumps({"do": "helper", "space": page["space"]}), grants=both(page["space"]))


if seed.startswith("You are the builder"):
    builder()
elif seed.startswith("You are the reviewer"):
    reviewer()
elif seed.startswith("You lead a hill climb"):
    climber()
elif seed.startswith("{"):
    page = json.loads(seed)
    if page["do"] == "attempt":
        call("emit", space=page["space"], body=json.dumps({"score": page["score"], "hypothesis": "a stand-in's"}), tags=["attempt"])
    else:
        busy(page)
else:
    # a page of words: it shows what it was told
    space = re.search(r"\b[0-9a-f]{64}\b", seed)
    if space:
        call("emit", space=space[0], body=seed, tags=["told"])
