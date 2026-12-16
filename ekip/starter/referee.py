# A referee: a script body that, after N events in a space, writes one line there and waits
# for N more. No model and no network but the kernel: it is woken by its count, says so, and
# subscribes again. Its seed, as JSON: {"space": "<id of the space>", "count": N}.
#
# Spawn it with the hash of an item holding this file, and an interpreter this node declares:
#   spawn {"seed": "{\"space\": \"<id>\", \"count\": 3}", "script": "<hash>", "interpreter": "python",
#          "grants": [{"what": "read", "space": "<id>"}, {"what": "write", "space": "<id>"}]}
import json, sys, urllib.request

opening = json.load(sys.stdin)                      # what every body is handed: the kernel, a token, the digest
mcp, digest = opening["mcp"], opening["digest"]
seed = json.loads(digest["seed"]["body"])

def call(tool, arguments):
    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
    headers = {"Authorization": "Bearer " + mcp["token"], "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    with urllib.request.urlopen(urllib.request.Request(mcp["url"], json.dumps(request).encode(), headers)) as answer:
        return json.load(answer)

counted = [why for why in digest["why"] if why.get("kind") == "count"]
if counted:
    call("emit", {"space": seed["space"], "body": "referee: %d more events" % counted[0]["n"]})
call("subscribe", {"filter": {"in": [seed["space"]]}, "count": seed["count"]})
