# A persistent factory on ekip

One project that keeps running across days. You send work while it is busy, it can follow
a roadmap, it goes quiet between events, and when you come back it gives you a clear
result. It is built from what ekip already has: the signed log, spaces, a watched folder,
a script body, a command body, grants and subscriptions. It needs no new record in the log.

This is a starter. Its worker is an inert stand-in. Swap in a real body when you want real
work done.

## Try it

From a clean checkout:

```sh
cargo build                              # the trial uses target/debug/ekip, or $EKIP_BIN
python3 examples/factory/trial.py        # about 90 s; exits 1 if a check fails
python3 -I examples/factory/test_factory.py   # unit tests, then the same trial
```

The trial makes one fresh temporary folder with its own `HOME` and `EKIP_STATE`, and
`PATH=/usr/bin:/bin`. None of your other variables reach it. It calls no model and opens
no network beyond loopback. It stops every node it starts, and deletes the folder unless you
pass `--keep`. Use a real Python (for example Homebrew's). On macOS, `/usr/bin/python3` is a
shim that a sealed script cannot run.

## Run one by hand

```sh
F=examples/factory/factory.py
python3 $F init /tmp/my-factory          # a disposable swarm: home, state, swarm, project, roadmap
# Optional daily limit. The example starts without a cap.
HOME=/tmp/my-factory/home EKIP_STATE=/tmp/my-factory/state target/debug/ekip --dir /tmp/my-factory/swarm budget 3000000 --as owner
python3 $F start /tmp/my-factory         # node in the background: node.pid, node.log
python3 $F ask /tmp/my-factory "add a changelog line"        # prints the request's id
python3 $F correct /tmp/my-factory <request id> "add it under Unreleased"
python3 $F cancel /tmp/my-factory <request id>
python3 $F status /tmp/my-factory        # the view for you, with the budget and sessions
python3 $F lens /tmp/my-factory worker   # the view for the next worker (--json for all of it)
python3 $F pause /tmp/my-factory roadmap # hold roadmap observations; `dispatch` holds new work
python3 $F resume /tmp/my-factory roadmap
python3 $F stop /tmp/my-factory          # SIGINT to the node; `start` again resumes
python3 $F simulate-day                  # 24 clock-simulated hours through the same reducer
```

To inspect it with ekip itself, run as the trial's person:
`HOME=/tmp/my-factory/home EKIP_STATE=/tmp/my-factory/state ekip --dir /tmp/my-factory/swarm query --in factory --as owner`.
Use `sessions` the same way to see each wake and what it cost, and `budget --as owner` to see
the day's count. Use the same executable to start and stop. Stop checks the process group and command including the project path. If it cannot verify the running node, it leaves the PID file in place. Remove the folder when you are done: no service is installed.

Start with a fresh `init` if you tried an earlier development copy. It installs repeat
subscriptions before the first session. On subsequent starts the launcher records an owner
wake for the zero-token steward to check pending work and deadlines. Leave `node.log` in place
between runs, as the launcher uses it to recognize a restart.

## How it is put together

| Part | ekip piece | What it does |
|---|---|---|
| `factory` space | a space | Your requests, corrections, cancels, pauses and retries, and the agents' reports |
| `roadmap` space | a watched folder (`ekip watch`) | Each change to the read-only roadmap becomes an event that the node stamps as outside and tainted. Observations only. |
| steward | a script body (`factory.py`, sealed, no model) | Woken by a person's message, a worker report or a deadline. It dispatches, retries within a bound, writes outcomes, and goes quiet. |
| worker | a command body (`worker.py`, the stand-in) | Woken by a mention in a dispatch. It does the action once and reports a result that names the revision it checked. |
| views | `factory.py lens` | Two read-only projections of the same events: one for you, one for the next worker |

**Authority.** Only an event a person wrote in `factory` is an instruction: tagged `factory`
and one of `request`, `correct`, `cancel`, `pause`, `resume`, `retry`. The roadmap's text has
no authority. A hostile line in it is inert. A `request` written by an agent or from outside
is listed as "not an instruction" and starts nothing. The steward subscribes only to what
persons and the worker write, so its own events never wake it. The steward and the worker
read only clean events. An outside or tainted event in the factory space would taint their
sessions and everything they write, so they never read it. The owner view still lists it as
not an instruction. A person's plain message there is pinned in the owner view and marked as
not acted on.

**Stable ids and no duplicate side effects.** Each action is `<request>-<revision>-a<attempt>`.
The steward plans from the whole log on every wake. An action whose id the log already holds
is never written again, so a restart, a replayed wake or a corrupt checkpoint repeats nothing.
The worker keys its side effect by request and revision, not by attempt. A retry after an
ambiguous crash (the effect was made, no report came) is marked `reconcile`. The worker then
finds the effect in its ledger and checks the result again. An existing effect alone cannot
turn a failed check into a pass. Only one job is dispatched at a time. Queued jobs have no
deadline until dispatch.

**Bounded recovery.** Each dispatch carries a deadline and the attempt bound. When the
deadline passes with no result (a lost wake, a hung checker the node ended at the body's
stall limit, or a node stopped mid-action), the steward dispatches the next attempt. After
the last attempt it writes an `exhausted` outcome with the reason, and it does not try again
until you send `retry`. A cancel writes one `cancelled` outcome. A result that arrives after
a cancel is kept and not applied.

**Quiet.** The steward arms a timer only while an action is in flight. Once it is caught up,
nothing runs until a person writes in `factory`. The steward's sessions report no usage and
are not counted. Each stand-in worker session is charged 100k tokens, ekip's conservative
count for a session that reports nothing. Once the day's budget is spent, no worker session opens, and
neither does the steward on its own timer. A line you write still opens the steward (ekip lets
a person's wake through). The steward then holds dispatch, spends no attempt, and writes one
note a day saying why. `status` explains the stop from the node's own count.

**Offline changes.** The node keeps the last look at a watched folder in its state folder.
A roadmap change made while the node was down is reported on return, tagged `offline`. Only
the sum of the changes is known: intermediate versions are lost, and the owner view says so.
If the folder cannot be read, the node writes one `gap` event and keeps the last look.

## The two lenses

Both are pure functions of the events the reader can read, at one frontier. The frontier is
the count of events, the last id and a digest of every id. The same frontier always gives the
same bytes. Reading a lens writes nothing, acknowledges nothing and consumes no request.

- **Owner** (`status`): what waits on you, what is owed and by whom (steward, worker or you),
  results with the revision they settled, gaps, the durable position (log frontier, last
  roadmap hash), pauses, attempts used, and the next trigger, or "quiet". Every person
  instruction is pinned verbatim, corrections and cancels included. A reference to a record
  the reader cannot read is listed as unavailable and is not followed. The view says when it
  is built on tainted input.
- **Worker** (`lens worker`): the actions dispatched to it that still lack a result. Each one
  carries the current revision's text, the earlier revisions, earlier failures and whether to
  reconcile first. Outside text is left out and only counted.

## The revision-to-result pattern

A check names the revision it evaluated. A result counts only when it names the current
revision, comes from the latest attempt that reported, answers a dispatch, and carries
evidence for that revision's effect (`factory.current_result`). A failed check stands until
you correct or retry. The failing case is kept as `factory.naive_result`, where the
latest result wins. There, a slow pass for revision A that lands after you corrected the
request to B settles B. The tests and the trial show both. Under the pattern, B stays
outstanding and A's pass is listed as stale.

## Limits

- The trial is a short, real run with stand-ins. `simulate-day` is a clock simulation through
  the same reducer. Neither is a day of uptime, and nothing here has run for 24 hours. While
  the machine sleeps, nothing happens.
- The worker handles its queue one action at a time, so a hung action delays the ones behind
  it until the node ends the session.
- The steward is a single script. It can read only its own folder and the kernel, so it cannot
  read the roadmap's text. The views show the roadmap's hashes and changes, not its items.
- A change that leaves a file's size and modification time unchanged while no node looked is
  not seen.
- Pausing the roadmap holds its observations in the view. The node still records them.
