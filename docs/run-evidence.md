# Asking a finished run questions

`scripts/run-evidence.py` reads a frozen copy of a swarm's SQLite index (schema 18) and answers
questions about the run: who was running when, when each agent joined, what usage was reported,
which handoffs stalled, what a budget threshold would have done, and what the snapshot cannot
tell you. `scripts/run-report.py` still reads the writers' files and is unchanged.

The tool only reads. It opens the file read-only and immutable, loads the TEMP views in
`scripts/run-evidence.sql` into the connection, and never writes to the file. It does not read
message bodies, seeds, rules, cursors or filters. Standard library only.

## Peer mentions during a session

Could an update have reached a working agent before its next decision? From the source
checkout, use a stopped, frozen index that meets the [snapshot contract](#the-snapshot-contract).

```sh
python3 -I scripts/mention-replay.py run.sqlite
python3 -I scripts/mention-replay.py first.sqlite second.sqlite --manifest manifest.json --json
```

The optional manifest maps run names to objects containing the snapshot basename in
`index` and its SHA-256 digest in `sha256`. Every supplied snapshot must match.
Keep the output private. It can contain local labels, IDs and timing information.

Read the columns from left to right. A direct mention between agents can land while the
recipient has a session open. A later write in that session is a proxy for an ekip call
whose reply might carry a [peer preview](peer-mentions.md). A second write suggests a
decision it could influence. **Strict** excludes cases where all later writes were journal
entries or subscription changes. **Strict, clean** also drops doubtful cases such as likely
automatic messages, ambiguous timestamps or unknown grants.

Several mentions can share a possible reply. The counts precede preview limits. A single
write is labelled terminal only. Zero writes means there is no evidence from writes.
Reads leave no event, so the recipient may already have seen the message. The interval
to the next wake measures potential lead time. It cannot establish delivery or time saved.

## The snapshot contract

- A regular SQLite file with `PRAGMA user_version` 18 and at least `events`, `wakes`,
  `closes` and `agents`. Other tables may be missing; the coverage section names each one and
  what its absence hides.
- No `-wal`, `-shm` or `-journal` file beside it. A running node's index has them, and an
  immutable read would miss what they hold. Stop the node and copy the index first:
  `sqlite3 .ekip/index.sqlite ".backup run.sqlite"`. Never point the tool at a live node.
- An optional manifest (JSON) per run gives what the index does not hold: the file's sha256,
  launch flags, launcher start, deadline and close, and the run threshold.

## Example

```
$ python3 -I scripts/run-evidence.py verify --manifest inputs/manifest.json
- renew (renew.sqlite): unchanged
...
$ python3 -I scripts/run-evidence.py summary inputs/reach.sqlite --manifest inputs/manifest.json
$ python3 -I scripts/run-evidence.py agents inputs/reach.sqlite          # who joined when, overlap
$ python3 -I scripts/run-evidence.py handoffs inputs/renew.sqlite        # mentions, stalled ones
$ python3 -I scripts/run-evidence.py handoff inputs/renew.sqlite         # one handoff, every event id
$ python3 -I scripts/run-evidence.py replay inputs/reach.sqlite --threshold 1000000
# Replay of a 1,000,000 reported threshold

- 19 closes, final cumulative 1,882,372; 0 close(s) without reported usage counted as nothing
- Reached at close 10 (neon-peer, ...): 868,622 to 1,223,874, 223,874 over
- In flight at that moment: 1 session(s), which later reported 484; with them 1,224,358, 224,358 over
- Woken after: 8 session(s), 658,014; to the end of the run 882,372 over
$ python3 -I scripts/run-evidence.py compare inputs/*.sqlite --manifest inputs/manifest.json
```

Every command takes `--json`. Add `--manifest` to `summary`, `limits` and `compare` for launch
limits and the launcher. Use `replay --basis charged` to replay what the kernel's budget charges,
with 100,000 tokens for a session that reported nothing.

## Querying the views

From the tool, read-only. Queries that read a private column or write anything are refused:

```
python3 -I scripts/run-evidence.py sql run.sqlite "SELECT * FROM v_concurrency"
```

From the sqlite3 shell, on a copy:

```
sqlite3 -readonly 'file:run.sqlite?mode=ro&immutable=1' -cmd '.read scripts/run-evidence.sql' \
  "SELECT agent, status, COUNT(*) FROM v_mentions GROUP BY 1, 2"
```

| View | One row per |
|---|---|
| `v_sessions` | wake: agent, wake and close times, usage status, the kernel's split, uncached reported and charged |
| `v_close_usage` | close record, its usage read field by field |
| `v_open_segments`, `v_concurrency` | piece of time between wakes and closes; the concurrency table, unrounded |
| `v_cumulative_usage` | close in order, with running uncached totals and how many others were open |
| `v_agents`, `v_agent_overlap` | agent: who spawned it, when, first wake, sessions; pair of agents: time open together |
| `v_posts`, `v_mentions` | post (metadata only); @mention, with the target's next wake and a status |
| `v_coverage` | thing the snapshot holds or lacks, counted |
| `v_wake_history`, `v_wake_refs` | wake with the agent's previous wake; reference of a wake record and what it is |
| `v_wake_causes`, `v_wake_verdicts` | cause a wake names, with timing, path, running session, replies and cursor facts; wake with one verdict |
| `v_requests`, `v_auto_notices` | mention of an agent as a request; post the node wrote for an agent |
| `v_timing_baseline` | wake with a cause, as the earlier timing-only check saw it |

## How to read the numbers

- **Concurrency** runs from the first wake to the last close of closed model sessions, gaps
  included. Sessions that never closed, or that run a script, are counted and left out.
- **Usage** is what each harness reported at close. Missing is never zero. A session's status
  is `reported`, `reported-zero`, `estimate-only` (a context sum only), `no-counts`, `no-usage`
  or `unreadable-usage`. Uncached follows `ekip/src/usage.rs`: fresh input plus cache writes
  plus output. When the parts do not add up, the whole total counts and the session is listed
  as a disagreement, not corrected. A missing cache-write field is shown as missing.
- **Cost** is the harness's own report on the sessions that gave one. It is not verified, and
  neither cost nor productivity can be inferred from these counters.
- **Mentions** have a status: `later-wake` (the target woke after the post, which was its
  earliest chance to read it, though that does not prove it did), `open-session-only` (posted
  while the target's session ran, with no wake after), `no-later-wake` (stalled), `to-person`,
  `self` or `unknown-target`. A stalled mention may have been a request, delivered or dropped:
  the snapshot cannot tell which.
- **Replay** adds usage at each close in order. Usage only arrives when a session closes, so
  when a threshold is crossed some sessions are still in flight. The replay shows them, their
  eventual usage, and how far past the threshold the run went. It shows what the threshold would
  have seen. It does not show that a stop happened.
- **Session cap** is a stall limit (`--session-cap` in docs/build-log.md), not a limit on length.
  A session longer than the cap broke nothing. A close as `capped` is the node ending it.

## Three runs compared

Generated by `compare` over the three Day 1 snapshots with their manifest:

| Run | Sessions | Span | Mean open | All open | Uncached | Cache read share | Stalled (+open only) | Median wait | Nobody open before launcher close |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| renew | 25 | 3 h 30 min | 2.03 | 22.05% | 6,497,188 | 97.4% | 7 (+1) of 85 | 9 min 19 s | 1 h 29 min |
| reach | 19 | 34 min 40 s | 2.60 | 66.44% | 1,882,372 | 92.6% | 0 (+2) of 37 | 1 min 59 s | 16 min 03 s |
| usage | 13 | 34 min 41 s | 2.26 | 48.13% | 1,147,138 | 94.2% | 4 (+4) of 37 | 3 min 28 s | 1 h 25 min |

In renew and usage, the launcher ran to its deadline long after the last session closed, with
nothing open. reach closed 69 minutes before its deadline, 16 minutes after its last session.
The snapshots do not say why.

## Did anyone handle a request, and was another wake worth it?

```
$ python3 -I scripts/run-evidence.py requests run.sqlite
$ python3 -I scripts/run-evidence.py wakes a.sqlite b.sqlite --cursor-facts a.cursor-facts.json b.cursor-facts.json
$ python3 -I scripts/run-evidence.py check-labels run.sqlite --labels labels.json --cursor-facts run.cursor-facts.json
```

`requests` lists every mention of an agent as a request. `wakes` gives one verdict to each wake
that names a cause. The two keep five things apart, and each names the event it rests on:

1. **When the request was posted.**
2. **Whether the recipient was running then**: the wake whose session was open.
3. **Evidence of a response**: a later post by the recipient that *refers* to the request
   (`by-reference`), or one that only *names the request's writer* (`candidate-mention-back`, which
   may be about anything). A post the node wrote for the agent is never a response. These are its
   last words (`send_last_words`): a post by the agent's key, after its session closed, that
   mentions its spawner. The views list them in `v_auto_notices`.
4. **What actually woke it**: the events the wake record names as causes. A wake record also
   names every live subscription, because a wake spends them all. A named subscription did not
   necessarily fire, and none is taken to have fired.
5. **When it woke next**, which can be for another reason.

How the kernel decides (ekip/src/agent.rs, `triggers_seen`). A mention by a person, by the
agent's spawner or by an agent it spawned is looked for from the cursor of the agent's **last
wake**, whatever cursor its subscriptions carry. Anything else wakes it only through a
subscription, from that subscription's cursor. So when a spawner asks a running child and the
child answers in that session and subscribes with an explicit cursor past the request, the child
is woken for the request again. The cursor was set, but this kind of trigger does not read it.

Two kinds of sign are kept apart for each cause. **Seen** is where the cursors stood: the cursors
of all subscriptions the wake names were past it (`all-cursors-past`), the previous wake's cursor
was past it (`in-previous-digest`), one was short of it (`a-cursor-short`), or the facts do not
cover every subscription (`facts-incomplete`, `no-facts`). A subscription with no explicit cursor
is matched from the previous wake's cursor, so that comparison stands for it. **Handled** is what
the agent posted after the cause and before this wake: a post that refers to it
(`reply-by-reference`), one that names its writer while no other mention by that writer was
waiting (`sole-mention-back`), or one that names its writer while others were waiting too
(`shared-mention-back`), which may have answered any of them.

A cursor alone shows nothing was read. A query's cursor passes every indexed event when its page
is not full, whatever its filter left out (`query` in ekip/src/kernel.rs). So a child that
queries only for review requests carries a cursor past a question it never saw.

Verdicts, one per wake, so no cost is counted twice. In this order:

| Verdict | Means |
|---|---|
| `new-work` | a cause was posted after the previous session closed |
| `unknown` (gap) | a cause not in the snapshot, no subs table, 64 causes named, a previous session that never closed |
| `unknown` (not an event) | a due timer, a reached count, a child's failed or capped session, or a gate's judgement of the agent's claim since its last wake. The wake record names none of these as causes, so the wake may be for them |
| `answered-here` | this session gave the first reply by reference to one of its causes |
| `verified-repeat` | every cause came before the previous close, and for each one the cursors of all its subscriptions were past it **and** an earlier post referred to it directly (`reply-by-reference`) |
| `candidate-repeat` | every cause came before the previous close, with some sign for each. `candidate_strength`: `by-reference`, `mention-back` (each cause answered by reference or sole mention back), `shared-mention-back`, `seen-only` |
| `unknown` | anything else, such as a cause no post answered and no cursor passed |

Verification applies to the recorded references and cursors. A direct reference can be a
progress report. It does not establish completion or prove that skipping the wake was safe.
A mention of the writer alone remains a candidate even if only one request was outstanding.
Where a subscription's cursor stood says nothing of when the agent last looked. An agent may
subscribe from an older cursor on purpose, so a short cursor does not discount a post.

Sessions are placed by sequence number, never by millisecond: two events can share a
millisecond, never a sequence number. A session whose close is not in the snapshot ends at the
agent's next wake. Only last words count as an automatic notice (`automatic_notice`). Any other
post by an agent's key outside its sessions is shown as `notice_kind = outside-a-session`, and is
never a reply.

Not covered: the snapshot has no `judged` table in reduced copies, and then a gate's judgement
cannot be seen. Admissions and refusals are counted from `judged` by the claim's writer.

Cursor facts come from an optional sidecar (`*.cursor-facts.json`). It is bound to one snapshot
by its sha256. Each comparison is used only if its wake is a wake, its post is a cause that wake
names, its subscription is one that wake names, its previous wake is that agent's previous wake,
its sequence numbers are whole numbers (not `true`, not `37.0`), and its fields agree with each
other. A subscription cursor compared with no subscription named is refused. Comparisons of one
wake and post that disagree on the previous wake's cursor are all refused. Conflicting values for the same subscription comparison are discarded in either order. Rejected comparisons
are listed with the reason. Without a sidecar nothing is known of cursors, and the verdicts say so.

`check-labels` holds the tool's findings for one snapshot against labels made independently. The
labels file is a JSON list of `{"seq", "what": "wake"|"request"|"post", "expect": {field: value or
{"approx", "tol"}}}`. Only that command reads it. A request that mentions several agents needs
`"target"` (the recipient's label), else it does not match. A wake with several causes reports
`delay_s` as a list, one per cause.

`v_timing_baseline` keeps the earlier check: a wake whose every named cause was posted during
the previous session. It is kept to compare against, not to use.

### On the four Day 1 inputs

```
$ I=<input folder>
$ python3 -I scripts/run-evidence.py wakes $I/renew.sqlite $I/reach.sqlite $I/usage.sqlite $I/self/day1.sqlite \
    --cursor-facts $I/renew.cursor-facts.json $I/reach.cursor-facts.json $I/usage.cursor-facts.json \
    $I/self/day1.cursor-facts.json --manifest $I/manifest.json
```

Over renew, reach, usage and the Day 1 build: 49 wakes with a cause, uncached as reported, every
session reported, every one of the 91 cursor comparisons accepted.

| Verdict | Wakes | Uncached |
|---|---:|---:|
| new-work | 17 | 3,688,132 |
| verified-repeat | 0 | 0 |
| answered-here | 10 | 1,926,379 |
| candidate-repeat, each mention back the only one waiting | 6 | 853,910 |
| candidate-repeat, other mentions by that writer were waiting | 5 | 325,749 |
| unknown | 11 | 985,612 |

No wake had a due timer, a reached count, a failed child or a judged claim. The timing-only
baseline flags 32 of the 49 wakes, 4,091,650 uncached. Of those 32, 10 gave the
first reply by reference, 11 are candidates and 11 are unknown. None meets the automatic
verification rule. The `repeat_cost` fields `at_least` and `at_most` count reported tokens
in the verified group alone and with candidates and unknowns included, respectively. Here
those totals are 0 and 2,165,271 (27.8% of 7,779,782). They describe classification scenarios.
Actual savings require a comparison run. Timing alone would flag 52.6%, including 1,926,379
tokens in sessions that produced first replies.

The independent Day 1 review identified a repeat costing 35,986 uncached tokens. The
reviewer sent a patch about 227 seconds after the request. The same request triggered
another session after about 298 seconds. The patch names the requester without referencing
the request, so the tool correctly leaves this case among the 11 candidates. The other three
runs lack independent confirmation. Use these numbers to pick cases for review before
changing how agents recruit or wake.

## Tests

```
python3 -I -m unittest discover -s scripts -p 'test_run_evidence.py'
```

The tests build synthetic schema-18 snapshots in temporary folders, including partial and
malformed records. They never read real runs.
