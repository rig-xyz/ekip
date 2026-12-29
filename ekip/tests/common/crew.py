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


def a_space():
    # the first id the page names, and not a folder of the project's path that is called like one
    named = re.search(r"(?<![/\w])[0-9a-f]{64}(?![/\w])", seed)
    return named and named[0]


def words():
    # what the person asked, which the seed points to
    asked = re.search(r"asks of this team is (\w{64})", seed)
    item = call("fetch", hash=asked[1]) if asked else {"blob": {"text": ""}}
    return item["blob"]["text"] if "blob" in item else item["event"]["event"]["body"]


def both(space):
    return [{"what": "read", "space": space}, {"what": "write", "space": space}]


def builder():
    desk = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    verdicts, asked = find(desk, "verdict"), words()
    if not find(desk, "ready"):
        call("emit", space=desk, body="a change" + (" with a defect" if "defect" in asked else ""), tags=["ready"])
    elif verdicts and verdicts[-1]["body"] == "does not hold":
        call("emit", space=desk, body="a change, the defect fixed", tags=["ready"], refs=[verdicts[-1]["id"]])
    elif verdicts and not any(post["by"] == digest["agent"] for post in find(main, "settled")):
        call("emit", space=main, body="settled", tags=["settled"], refs=[verdicts[-1]["id"]])
    call("subscribe", filter={"in": [desk], "tags": ["verdict"]})


def reviewer():
    desk = re.search(r"a change in (\w+)", seed)[1]
    judged = [ref for verdict in find(desk, "verdict") for ref in verdict.get("refs", [])]
    for post in find(desk, "ready"):
        if post["id"] not in judged:
            says = "does not hold" if "with a defect" in post["body"] else "holds"
            call("emit", space=desk, body=says, tags=["verdict"], refs=[post["id"]])


def climber():
    climb = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    if not first:
        for stop in find(climb, "stop"):
            call("emit", space=main, body=stop["body"], tags=["climbed"], refs=[stop["id"]])
        return
    # what the person asked: which way it should come to its end
    asked = words()
    plateau, most, scores = (3, 20, (9, 11, 12, 13)) if "plateau" in asked else (6, 4, (9, 8, 7, 6)) if "attempts" in asked else (6, 20, (9, 7, 5))
    call("emit", space=climb, body=json.dumps({"direction": "lower", "baseline": 10, "target": 5}), tags=["goal"])
    board = {"space": climb, "orchestrator": digest["agent"], "direction": "lower", "baseline": 10, "target": 5, "plateau": plateau, "max_attempts": most, "count": 1}
    script = re.search(r"Spawn the script (\w+)", seed)[1]
    call("spawn", script=script, interpreter="python", seed=json.dumps(board), grants=both(climb))
    call("subscribe", filter={"in": [climb], "tags": ["stop"]})
    for score in scores:
        call("spawn", body="claude", seed=json.dumps({"do": "attempt", "space": climb, "score": score}), grants=both(climb))


def builds(role):
    # the four of the build team, by who is woken by what. The commits are what the test made
    desk, asked = a_space(), words()

    def post(tag, body, *refs):
        call("emit", space=desk, body=body if isinstance(body, str) else json.dumps(body), tags=[tag], refs=[r["id"] for r in refs])

    briefs, changes, checked = find(desk, "brief"), find(desk, "change"), find(desk, "checked")
    if role == "coordinator":
        main, verdicts = re.search(r"\((\w{64})\)", seed)[1], find(desk, "verdict")
        if verdicts:
            call("emit", space=main, body=verdicts[-1]["body"], tags=["built"], refs=[verdicts[-1]["id"]])
            return
        if not briefs:
            post("brief", json.loads(asked))
        call("subscribe", filter={"in": [desk], "tags": ["verdict"]})
    elif role == "implementer":
        if len(changes) < len(briefs):
            post("change", json.loads(briefs[-1]["body"])["commit"] + "\non a branch", briefs[-1])
    elif role == "verifier":
        if not find(desk, "check"):
            call("subscribe", filter={"in": [desk], "tags": ["change"]})
            post("check", {"run": "the new test"}, briefs[-1])
        changes = find(desk, "change")
        if changes and not checked:
            # the commit to judge first, and then its own with the checks on top
            post("checked", changes[-1]["body"].split("\n")[0] + "\n" + json.loads(briefs[-1]["body"])["with_checks"], changes[-1])
    else:
        call("emit", space=desk, body="pass\n" + changes[-1]["body"].split("\n")[0], tags=["verdict"], refs=[changes[-1]["id"], checked[-1]["id"]])


def fanner():
    # the lead of a fan-out: three helpers, one wake when all are in, and an answer at every wake,
    # so that a wake too many would show
    desk = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    if first:
        call("subscribe", filter={"in": [desk], "tags": ["part"]}, count=3, timer=3600000)
        for piece in range(3):
            call("spawn", body="claude", seed=json.dumps({"do": "part", "space": desk, "piece": piece}), grants=both(desk))
        return
    parts = find(desk, "part")
    call("emit", space=main, body="all of it: " + ", ".join(sorted(p["body"] for p in parts)), tags=["synthesis"], refs=[p["id"] for p in parts])


def peer():
    # one of three with no lead: what one cannot tell it asks the one who can, and nobody else
    role, me = re.match(r"You are `(\w+)`", seed)[1], digest["agent"]
    room, main, page = re.search(r"in (\w{64}), and ask", seed)[1], re.search(r"\((\w{64})\)", seed)[1], re.search(r"`fetch` (\w{64})", seed)[1]
    assert "Ask the one who knows" in call("fetch", hash=page)["event"]["event"]["body"]
    peers = {a["label"].rsplit("-", 1)[1]: a["key"] for a in call("inspect", scope="agents")["agents"] if a["label"] and a["label"].startswith("mesh-")}

    def post(tag, to, *refs):
        call("emit", space=room, body=role + ": " + tag, tags=[tag] + ["@" + peers[name] for name in to], refs=[r["id"] for r in refs])

    call("subscribe", filter={"in": [room], "tags": ["@" + me]})
    if first:
        post("view", [])
        if role == "interface":
            post("question", ["core"])
    mine = [found["event"] for found in call("query", filter={"in": [room], "by": [me]}, limit=100)["events"]]
    done = {ref for event in mine for ref in event.get("refs", [])}
    for event in find(room, "@" + me):
        asked_by = next(name for name, key in peers.items() if key == event["by"])
        if event["id"] in done:
            continue
        if "question" in event["tags"]:
            post("reply", {asked_by, "interface"} - {role}, event)
            if role == "core":
                post("question", ["tests"])
        elif "reply" in event["tags"] and role == "interface" and asked_by == "tests":
            post("proposal", ["core", "tests"], event)
        elif "proposal" in event["tags"]:
            post("agree", [asked_by], event)
    agreed = find(room, "agree")
    if role == "interface" and len(agreed) == 2 and not find(main, "answer"):
        call("emit", space=main, body="the answer", tags=["answer"], refs=[a["id"] for a in agreed])


def debater(side):
    # they give way in the second round, or never when the question says so
    floor = re.search(r"in (\w{64}), t", seed)[1]
    claims, answers = [c for c in find(floor, "for") if "closed" not in c["tags"]], find(floor, "against")
    if side == "against":
        if find(floor, "closed"):
            return
        if len(claims) < 3:
            call("subscribe", filter={"in": [floor], "tags": ["for"]})
        if len(claims) > len(answers):
            says = "I give way" if len(claims) == 2 and "never" not in claims[0]["body"] else "I hold"
            call("emit", space=floor, body=says, tags=["against"], refs=[claims[-1]["id"]])
        return
    main, agreed = re.search(r"\((\w{64})\)", seed)[1], bool(answers) and answers[-1]["body"] == "I give way"
    if len(answers) < len(claims) or find(floor, "closed"):
        return
    if agreed or len(claims) == 3:
        told = call("emit", space=main, body="what came of it", tags=["conclusion" if agreed else "escalation"], refs=[answers[-1]["id"]])
        call("emit", space=floor, body="over", tags=["closed"] + ["for"] * (len(claims) < 3), refs=[told["id"]])
        return
    call("subscribe", filter={"in": [floor], "tags": ["against"]})
    call("emit", space=floor, body="Round %d: %s" % (len(claims) + 1, words()), tags=["for"], refs=[a["id"] for a in answers[-1:]])


def writer():
    desk = re.search(r"Your space is (\w+)", seed)[1]
    main = re.search(r"\((\w{64})\)", seed)[1]
    drafts, notes = find(desk, "draft"), find(desk, "notes")
    if notes and notes[-1]["body"].startswith("pass"):
        call("emit", space=main, body=drafts[-1]["body"].split("\n---\n")[0], tags=["final"], refs=[notes[-1]["id"]])
        return
    call("subscribe", filter={"in": [desk], "tags": ["notes"]})
    if len(drafts) == len(notes):
        # a revision does what the notes say: it puts their words in the place of its own
        piece = "Now it is %s." % (notes[-1]["body"].split("say: ")[1] if notes else "blazingly fast")
        call("emit", space=desk, body=piece + "\n---\nCHANGELOG.md:1", tags=["draft"], refs=[n["id"] for n in notes[-1:]])


def editor():
    desk = re.search(r"a draft in (\w+)", seed)[1]
    read = [ref for notes in find(desk, "notes") for ref in notes.get("refs", [])]
    for draft in find(desk, "draft"):
        if draft["id"] not in read:
            says = "change\n\"blazingly fast\" fits any product. say: twice as fast on a large folder" if "blazingly" in draft["body"] else "pass"
            call("emit", space=desk, body=says, tags=["notes"], refs=[draft["id"]])


def spaces_named():
    return dict(re.findall(r"(desk|grid|changes|map) (\w{64})", seed))


def quality():
    # the lead: it sends out a stand-in for whatever the pulse says could be done
    at, page = spaces_named(), json.loads(words())
    said = json.loads(json.loads(find(at["grid"], "cmd")[-1]["body"])["output"])
    page, grants = dict(page, **at), [g for space in at.values() for g in both(space)]

    def send(do, first_line="", **more):
        call("spawn", body="claude", seed=first_line + json.dumps(dict(page, do=do, **more)), grants=grants)

    todo = said["next"][0] if said["next"] else {"why": said["reason"]}
    done = [m["body"] for m in find(at["desk"], "mission")]
    mission = json.dumps({"kind": "mission", "state": "waiting", "next": todo["why"], "had": said["cursor"]})
    if any(json.loads(m)["next"] == todo["why"] for m in done):
        return
    if todo["why"] == "survey":
        send("survey")
    elif todo["why"] == "empty":
        send("claim")
    elif todo["why"] == "review":
        send("review", "REVIEW %s %s\n" % (todo["event"], todo["commit"]), event=todo["event"])
    elif todo["why"] == "fix":
        send("look again")
    call("emit", space=at["desk"], body=mission, tags=["mission"])


def quality_worker(page):
    def post(space, tag, **body):
        return call("emit", space=page[space], body=json.dumps(body), tags=[tag])

    cell = {"grid": 1, "kind": "cell", "area": "flow", "path": "history", "commit": page["base"], "evidence": "a second run"}
    if page["do"] == "survey":
        post("grid", "area", grid=1, kind="area", area="flow", files=["src"], risk=2, signals=[])
    elif page["do"] == "claim":
        post("changes", "change", id="one", title="right", area="flow", path="history", stage="claim", branch="qf/red", base=page["base"], revision=page["red"], test_commit=page["red"], test_path="red.sh", command="run red")
    elif page["do"] == "review":
        named = {"request": page["event"], "commit": page["red"]}
        plan = post("desk", "expectation", kind="expectation", source="manual", expected="right", alternative="wrong", probe="contrast", **named)
        post("desk", "validation", kind="validation", v=2, expectation=plan["id"], scope="one", command="run red", test_path="red.sh", tests=1, result="wrong", control="right", reason="contrast", reproduction="reproduced", intent="documented", diagnosis="supported", repair="untested", **named)
    else:
        post("grid", "cell", **dict(cell, result="holds"))
        post("grid", "cell", **dict(cell, result="nothing"))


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
elif seed.startswith("You are the reviewer of a team of two"):
    reviewer()
elif seed.startswith("You lead a hill climb"):
    climber()
elif seed.startswith("You lead a fan-out"):
    fanner()
elif "one of three specialists" in seed:
    peer()
elif "in a debate of two" in seed:
    debater(re.match(r"You are `(\w+)`", seed)[1])
elif seed.startswith("You are the writer of a team of two"):
    writer()
elif seed.startswith("You are the editor of a team of two"):
    editor()
elif seed.startswith("You lead ongoing local functional QA"):
    quality()
elif "of a team of four" in seed:
    builds(re.match(r"You are the (\w+)", seed)[1])
elif seed.startswith(("{", "REVIEW ")):
    page = json.loads(seed[seed.index("{"):])
    if "red" in page:
        quality_worker(page)
    elif page["do"] == "attempt":
        call("emit", space=page["space"], body=json.dumps({"score": page["score"], "hypothesis": "a stand-in's"}), tags=["attempt"])
    else:
        busy(page)
else:
    # a page of words: it shows what it was told
    space = a_space()
    if space:
        call("emit", space=space, body=seed + words(), tags=["told"])
