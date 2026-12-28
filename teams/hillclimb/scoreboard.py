# A scoreboard: a script body for hill-climbing / autoresearch swarms.
# Watches a space, ranks attempts by numeric score (preferring kernel-verified gate `score`
# on admitted claims, falling back to JSON `attempt` bodies in open/un-gated spaces), tracks
# the incumbent and non-improving plateau streak, and mentions the orchestrator with STOP
# when target, plateau, or max_attempts is reached.
#
# Seed JSON:
#   {"space": "<space id>", "orchestrator": "<64-hex key>", "direction": "lower"|"higher",
#    "baseline": 42.0, "target": 15.0, "plateau": 6, "max_attempts": 20, "count": 1,
#    "goal": "<id of the event tagged goal>"}
# An attempt counts for the goal it names in `refs`, or else for the last one posted before it.
# Without "goal" in the seed, the board keeps score for the last goal in the space.
import json, math, sys, urllib.request


def finite_number(v):
    if isinstance(v, bool) or v is None:
        return None
    try:
        n = float(v)
    except (TypeError, ValueError):
        return None
    return n if math.isfinite(n) else None


def better(direction, candidate, incumbent):
    return candidate < incumbent if direction == "lower" else candidate > incumbent


def target_met(direction, score, target):
    if target is None:
        return False
    return score <= target if direction == "lower" else score >= target


def extract_attempt(found):
    event = found.get("event", {})
    tags = event.get("tags") or []
    if "scoreboard" in tags or "goal" in tags:
        return None
    body_text = event.get("body") if isinstance(event.get("body"), str) else ""
    parsed = None
    if body_text.strip().startswith("{"):
        try:
            obj = json.loads(body_text)
            if isinstance(obj, dict):
                parsed = obj
        except ValueError:
            parsed = None

    # Prefer the kernel-verified gate score on admitted events.
    kernel_score = finite_number(found.get("score"))
    if kernel_score is not None:
        return {
            "id": event.get("id", ""),
            "by": event.get("by", ""),
            "score": kernel_score,
            "verified": True,
            "hypothesis": (parsed or {}).get("hypothesis", ""),
            "ref": (parsed or {}).get("ref", ""),
        }
    if "attempt" in tags and parsed is not None:
        reported = finite_number(parsed.get("score"))
        if reported is not None:
            return {
                "id": event.get("id", ""),
                "by": event.get("by", ""),
                "score": reported,
                "verified": False,
                "hypothesis": parsed.get("hypothesis", ""),
                "ref": parsed.get("ref", ""),
            }
    return None


def of_goal(events, goal):
    """The goal the board is for, and the events that belong to it."""
    ids = [f["event"].get("id") for f in events if "goal" in (f.get("event", {}).get("tags") or [])]
    goal = goal or (ids[-1] if ids else None)
    if goal not in ids:
        return goal, events
    mine, last = [], None
    for found in events:
        event = found.get("event", {})
        if event.get("id") in ids:
            last = event["id"]
        named = [ref for ref in event.get("refs") or [] if ref in ids]
        if (named[-1] if named else last) == goal:
            mine.append(found)
    return goal, mine


def evaluate(events, seed):
    goal, events = of_goal(events, seed.get("goal"))
    direction = seed.get("direction", "lower")
    if direction not in ("lower", "higher"):
        direction = "lower"
    baseline = finite_number(seed.get("baseline"))
    target = finite_number(seed.get("target"))
    plateau_cap = int(seed.get("plateau") or 6)
    max_attempts = int(seed.get("max_attempts") or 20)

    extracted = [item for f in events if (item := extract_attempt(f)) is not None]
    # Once a scored gate is present (either declared via `require_verified: true` or observed on
    # any admitted event in the space), unverified worker-reported attempts are listed for
    # visibility only and never become the best result, advance the stall count, or stop the run.
    require_verified = bool(seed.get("require_verified")) or any(x["verified"] for x in extracted)

    best_score = baseline
    incumbent = None
    streak = 0
    attempts = []
    unverified = []
    for item in extracted:
        if require_verified and not item["verified"]:
            unverified.append(item)
            continue
        attempts.append(item)
        if best_score is None or better(direction, item["score"], best_score):
            best_score = item["score"]
            incumbent = item
            streak = 0
        else:
            streak += 1

    stop_reason = None
    if best_score is not None and incumbent is not None and target_met(direction, best_score, target):
        stop_reason = f"target reached ({best_score:g} vs target {target:g})"
    elif len(attempts) >= max_attempts:
        stop_reason = f"max_attempts reached ({len(attempts)}/{max_attempts})"
    elif plateau_cap > 0 and streak >= plateau_cap:
        stop_reason = f"stalled ({streak} attempts in a row without beating {best_score:g})"

    ranked = sorted(attempts, key=lambda x: x["score"], reverse=(direction == "higher"))[:5]
    return {
        "goal": goal,
        "direction": direction,
        "require_verified": require_verified,
        "baseline": baseline,
        "target": target,
        "best": best_score,
        "incumbent": incumbent,
        "attempts": len(attempts),
        "unverified": unverified[-5:],
        "max_attempts": max_attempts,
        "plateau_streak": streak,
        "plateau_cap": plateau_cap,
        "top": ranked,
        "stop": stop_reason,
    }


def main():
    opening = json.load(sys.stdin)
    mcp, digest = opening["mcp"], opening["digest"]
    seed = json.loads(digest["seed"]["body"])
    space = seed["space"]
    orchestrator = seed.get("orchestrator")
    step_count = max(1, int(seed.get("count") or 1))

    def call(tool, arguments):
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        headers = {"Authorization": "Bearer " + mcp["token"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        with urllib.request.urlopen(urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers)) as answer:
            raw = json.load(answer)
        content = raw.get("result", {}).get("content", [])
        if content and isinstance(content[0].get("text"), str):
            return json.loads(content[0]["text"])
        return raw

    events = []
    cursor = ""
    for _ in range(20):
        page = call("query", {"filter": {"in": [space]}, "cursor": cursor, "limit": 100})
        batch = page.get("events", [])
        events.extend(batch)
        next_cursor = page.get("cursor", "")
        if not batch or len(batch) < 100 or next_cursor == cursor:
            break
        cursor = next_cursor

    summary = evaluate(events, seed)
    tags = ["scoreboard"]
    if summary["stop"]:
        tags.append("stop")
        if orchestrator:
            tags.append("@" + orchestrator)

    if summary["attempts"] > 0 or summary["stop"]:
        call("emit", {"space": space, "tags": tags, "body": json.dumps(summary)})

    if not summary["stop"]:
        flt = {"in": [space]}
        if seed.get("tag"):
            flt["tags"] = [str(seed["tag"])]
        call("subscribe", {"filter": flt, "count": step_count})


if __name__ == "__main__":
    main()
