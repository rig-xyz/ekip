# Smaller review items, left for later

One line each. Picked up when a step touches that code, or before anything is shown outside. See `COORDINATION.md` for the bar.

| From | Item | Where |
| --- | --- | --- |
| step-3a-part-1, S3A-F6 | A person's mention during a session is a steer and then always one more wake, with no rest | `src/agent.rs`, choice 102 |
| step-3a-part-1, S3A-F7 | `fetch` into a file holds the whole item in memory | `src/tools.rs` |
| step-3a-part-1, S3A-F4 | Only if not fixed with the indexed query: a full read of the log for every agent on every change, and a wake missed past 100,000 events | `src/agent.rs` |
| step-2b-round-2, view 5 | The library's default profile is an unsealed habitat | `src/node.rs`, owner's decision |
| step-2b, known limits | A body can copy a handed credential inside its habitat. A process can leave its group and outlive its session, still sealed. What the adapters depend on is not pinned | README, "known limits" |
| step-3a-part-2, after its fix | A body that reopens 64 connections every few seconds still delays other agents by seconds each time. A share of the connections per session would close it | `src/serve.rs` |
| step-3b | Each poll loads whole blobs to keep 4 KiB of each and works out triggers twice per agent. Needs a cache before large swarms | `src/views.rs` |
| step-4 | The reservation does not see image references or server-side tools as work done elsewhere, and prices a cache write at the five-minute rate | `src/meter.rs` |
| step-4 | The proxy writes its answer to a body in several pieces | `src/model.rs` |
| step-5 part 1 | A handle's size, a query that matches on what it does not return, and the cursor leak a little about tainted events | `src/kernel.rs` |
| step-5 part 2 | A failed adapter write is final: nothing retries it | `src/adapter.rs` |
| step-5 part 2 | Holds and claims re-read the whole log at every look | `src/outbox.rs`, `src/gate.rs` |
| step-5 part 2 | Delay and expiry are constants, not set per kind of action | `src/holds.rs` |
| step-5 part 2 | No command moves a swarm from format 2 to format 3 | `src/main.rs` |
| step-5 part 3 | The page rebuilds its whole content at every poll, so a click can land on an element that is gone | `src/surface/app.js` |
| step-5 part 2 | `/api/cards` answers without the cookie; put it behind the cookie once real drafts carry private text | `src/surface.rs` |
| step-5 part 2 | A person's admit of a blob event another node stamped leaves it unfetchable | `src/kernel.rs` |
| step-5 part 2 | In a gated outbox the hold is decided before the gate runs, and a typo in `ekip gate` fixes a space's first gate for good | `src/node.rs`, `src/gate.rs` |
| step-5 part 2 | A claim's size has no cap. (Two slow claims of one writer waiting together no longer fill both check slots; two already running still do until one ends) | `src/gate.rs`, `src/node.rs` |
| step-5 part 3 | A person cannot tighten a promoted kind except by a no or an undo of an action | `src/outbox.rs` |
| step-5 part 3 | The page's promote loosens a kind on one click and takes any looser tier without a proposal | `src/surface.rs`, `src/surface/app.js` |
| step-5 part 3 | The clean run counts actions, not distinct sessions or time | `src/holds.rs` |
| stage 1 set-up | `ekip body --check` says a Claude body is fine on a token the provider refuses: it checks that a session opens, not that the model answers. Seen 4 December with a stored value of 48 bytes | `src/main.rs`, `src/acp.rs` |
| step-5b | `Why::Count` names the subscription and the number, not the events; `waits_for` shows no progress k of N. Naming the events adds a field to the digest the node stores with each wake: a format change, so it waits for the owner's word | `src/lens.rs`, `src/views.rs` |
| step-5b | Raise the format number once a swarm leaves this machine: a build from before step 5b refuses a record with a label or a count | `src/kernel.rs` |
| step-6a | A check that starts a process in a session of its own can leave the node's reader thread blocked on the pipe; the node itself waits half a second at most | `src/gate.rs` |
| stage A | A seed is at most 4096 bytes, and a flow for one kind of work fills most of it. A playbook longer than that needs to be a file or a stored item the orchestrator reads | `starter/` |
| stage A | The starter's orchestrator reads the builder's notes and writes the outward action itself, so taint from a refusal's output reaches the action. A shipper that reads only admitted artifacts would keep delayed kinds from being held | `ekip-live/stage-a/starter.md` |

## From the owner

- 4 December, setting up the first live run: storing credentials takes three manual commands and two pastes. "We'll have to do better for this flow for users eventually." Candidate: one `ekip login <harness>` that runs the provider's own sign-in and stores the result without showing it, offered by `ekip up` when a credential is missing.
- 4 December, the owner (forwarding the reviewer's idea): let a sealed Antigravity body run on his existing Antigravity sign-in, through the model proxy, as Claude Code's subscription token will. Seen in an unsealed run: `agy acp` signs in from the keyring with no `authenticate` call, and reaches `cloudcode-pa.googleapis.com` and `aiplatform.googleapis.com`, not `generativelanguage.googleapis.com`. `agy acp --help` lists `--cloud_code_endpoint`; an `AGY_ADC_AUTH` variable was suggested and is not confirmed.

## Closed since 4 December

- S3A-F5 (bridge address): closed by `e6d4a39`, a diff the swarm wrote on 7 December and the owner approved.
- step-6c, `ekip check --read` and linked roots: closed by `e6d4a39`, same run.
- step-5b, `waits_for` shows no progress k of N: closed by `434a15e`, built by the stage A swarm. The first half of that line (`Why::Count` names no events) stays open.
- stage A, a script that fails tells its spawner nothing: closed by `fd6da68` (a failed or capped child wakes its spawner). A script the node holds back before any session opens writes no close, and so wakes no one; since 12 December its spawner can read why in `inspect` (`held`).
- step-6d, run a Python script with `-I`: tried by the swarm on 7 December and left disputed. The reviewer showed that matching the interpreter by name passes `-I` to a non-Python binary declared as `python` (`tests/cli6b.rs:391`). Done again on 12 December by the interpreter's file name, not its declared name (`is_python` in `src/node.rs`), so `/bin/sh` declared as `python` gets no `-I`. It is still a guess from the file name: a binary named `python3` that is not one would be given `-I` (Python 2 names and wrapper names are not). Declaring the kind would settle it, and that is a format change.

## Steps 6f, 6g and the terminal UI

Seven major findings and the smaller items are in `step-6f-6g/FINDINGS.md`.

## Fixes for steps 6f and 6g, merged 7 December

All seven findings and the four later gaps (R1 to R4) are in `main` (`cf9b62d`, then `b4fcfa9`). Left open from the three reads, one line each:
- `answer`'s shown hash covers the body only, not the items an action refers to; `ekip answer` fills it in itself.
- `cards_inner` resolves every ref of every card at each look; refs are not capped.
- Every connector still receives the adapter's key, the swarm folder and the binary's path.
- The smaller items of the first read are in `step-6f-6g/FINDINGS.md`.
- No outside review (Gemini) has read steps 6e to 6i or these fixes.

## Shared rooms and the cockpit (`d6db11d`), read 7 December

Four major findings on the share bridge (F1 to F4) and four on the terminal UI (U1 to U4) are in `zero-trust-invites/FINDINGS.md`; the builder's brief is `zero-trust-invites/FIX-BRIEF.md`. Until F1 to F3 are merged, `ekip share` is not to be pointed at a real swarm. Smaller, one line each:
- An outbox kind (`do:share`) so an agent can send to the room behind a hold, on the host and on the guest. The fix round sends only what a person wrote.
- Quotas are counted when a patch is bridged, not when it is accepted, and per guest, not per invite: a zero-install guest can grow the room's log and blob store without limit.
- The link does not name the room (M8).
- A guest's token never expires; the invite's expiry stops new claims only.
- With `--open`, a stranger's diff is run by the host's check, and nothing on the page says so.
- If the host has no `patches` space the bridge creates it open, with no check, so every patch stays pending.
- The landing and `join.txt` handlers take the bridge's lock on the async threads and stall while a pass runs.
- One mouse press approves (U4): the owner has not decided between keeping it and having the click fill in `/approve <id>`.

### After the fix round (`fix-share-tui`, `c00a482`), read 7 December

F1 to F4 and U1 to U3 are closed on the branch, and U4 has its test; see `zero-trust-invites/FINDINGS-2.md`. Open there: N1 (a pass that fails once drops what it had read), N2 (a revoke that matches nobody says "revoked"), N3 (a share started again carries on where the last one stopped; the owner's call). Smaller, one line each:
- `room_read` and `room_status` read the whole room space on every call, under the bridge's lock.
- A `state.json` written by `d6db11d` loads with empty cursors and without its `revoked` flags.
- `ShareOptions::default()` in the library still names `work`; only the command line requires `--space`.

### After the third read (`fix-share-tui`, `b0ee85c`), 8 December

N1 and N2 are closed; see `zero-trust-invites/FINDINGS-3.md`. First thing to do before a demo over a real network:
- An event that fails every time now holds back everything behind it in its direction (it is reported, not dropped).

## Open by default, slice 2 (`5958d35`), read 8 December

From `open-by-default/slice-2/REVIEW.md`. The four major findings are fixed in `247be16`.
Smaller, one line each:
- Closed in `247be16`: `registered()` missed a worktree whose path came through a link (`/var` against `/private/var`).
- The node's git calls, retries included (up to about 1.5 s each), run while the node's lock is held, so every running agent's calls wait during a slow `worktree add` or a held lock.


## Open by default, slice 3 (`84508dc`), read 8 December

From `open-by-default/slice-3/REVIEW.md`. The three major findings are fixed in round 2 on `open-slice-3`, as are two of the smaller items: a configure request given as a file is now refused at emit, and the format 2 refusal names `sealed` and `writes`.
Smaller, one line each:
- `SCHEMA = 17` is also taken by `modes-hillclimb`: whichever merges second takes 18.
- Bump `FORMAT` to 4 once, with `kinds`, `sealed` and `writes`, and the admission fields of `modes-hillclimb`, so an older build refuses the swarm at open instead of stopping at the first new record.

## Seen on the local `main` at `56be042`, 8 December

- `starter/orchestrator.md` was shortened to fit the 4,096-byte seed limit and no longer lists the effort levels by name. The limit is the real problem (the owner, 8 December: "we can prob update this").

## Run 2 prep (`run-2-prep`), 9 December

Seen while building `review/run-2-prep/BRIEF.md`. One line each:
- `ekip up` counts a project as on GitHub when a remote URL contains `github.com`: GitHub Enterprise hosts are not seen, and no pull request guide is stored for them.
- The bound on a pull request owner's timer wakes (five, doubling from 10 minutes) is in words only: the kernel has no per-agent cap on wakes that would make it hold if a model ignores it.
- `run-report.py` approximates "first push green" as one commit with every check passed, since `gh pr list` shows only the last commit's checks; per-commit check runs (`gh api`) would make it exact.
- An owner armed on mentions keeps its worktree until it ends: many open pull requests run into the worktree cap (`max_running`) rather than a limit of their own.
- From `run-2-prep/REVIEW.md`: undoing an agent (`forget_undone`, `forget: true`) drops its record, kept branches included, so after the undo neither `inspect` nor `ekip habitat` can say where its rescued work is; the guide has the spawner read them before it undoes.

## Preparing the open factory run, 9 December

- `ekip up` has no way to leave a ready harness out of a new swarm, and `ekip body` cannot remove one. On an open swarm every installed harness the person is signed in to becomes a worker body, whichever account that sign-in is. The factory's start script edits the node's `bodies.json` to drop one.
- `ekip up` sets Haiku for the orchestrator on every swarm (`ekip/src/main.rs`, `orchestrator.model = Some("haiku")`). The outside reviewer asks for Sonnet or the harness's default on an open swarm, where the orchestrator has to follow the pull request guide. The factory's start script sets the model in the node's `bodies.json` for now; the default itself is the owner's call, since the harness's default may be the person's most expensive model.

## Seen in factory run 2, 9 December

- A day's token figure is each session's reported total, else the context size added up at every step, else a flat 100,000. The screen and the budget use all three and mark none; `run-report.py` counts the second and third as nothing.
- Codex sessions report far fewer tokens than Claude Code's and no cost.
- A reader spawned with `writes: false` works in the project folder on the default branch: it cannot see the change it reviews, and a test it runs there runs inside a live swarm's folder.
- `CHANGELOG.md` is appended to at one place by every change, so each merge puts every other open pull request in conflict.
- The half-hourly check by tidy (the gardener, renamed on 10 December) costs about 135,000 tokens when nothing has changed.

## Making CI manual, 10 December

- ekip's suite has never passed on Linux, and nothing sealed has run there (ekip itself ran unsealed in the benchmark's Linux containers on 7 and 8 December). In a container on 10 December: clippy clean, 443 tests pass, 22 fail in 11 files (`cli`, `gates`, `gates6c`, `modes_hillclimb`, `review2a`, `step5b_count`, `step6a`, `step6e`, `step6f`, `step6h`, `taint_sealed`), and five more files are macOS only by `cfg`. Most of the 22 are a gate's check, which runs sealed, and sealing is macOS Seatbelt. Not looked into: `review2a` item 7 (stopping a body stops what it started), `step6f` r3 (fetch at a terminal), `step6e` (login flags in `up`), `step6h` (the starter at `up`), `cli` (a node and two agents from the command line). CI stays on macOS until these are sorted into "needs sealing" and "broken on Linux".
- `review2b`'s test of a token cap counted turn after turn failed once on CI, on `main` after the price-warning change merged (10 December, 00:45), and passes on the same code locally. Not explained. Nothing in the swarm noticed `main` was red.

## Seen in the first quality run, 21 December

- A share pass killed between an emit and its save delivers the same event again after a restart. Two ignored tests in `tests/share_order_faults.rs` replay it. A pass that fails without dying is fixed.
- Six `step6f` tests that make a bare remote fail on a machine with `safe.bareRepository=explicit`. At least two fail in the tests' own git calls; whether the gh_pr path also fails there is not checked.
- `cargo mutants` gets no passing baseline here: its copy of the tree misses `connectors/gh_pr.py`.
- Finished agents that are still armed hold slots under `--max-agents`: the lead could not start fixes until they were undone.
- The quality playbook's launcher sets up no backup workers, so a provider outage still stops its work. `examples/playbook/RECOVERY.md` lists what is missing.

## Seen while fixing the order of a rebuilt index, 24 December

- An accepted record dated more than five minutes ahead (`CLOCK_AHEAD_MS`) stays last in the order, so `admit` (`src/index.rs`) finds a later event and reads all files again on each write that falls before it. The next local time moves past an accepted event once it is within five minutes, and always past the writer's own last record, so those writes stop reading again then; a refused space or promotion is counted by the reread but not by the clock, so it can force the reread right up to its own time. A timer with no filter and a lens take no grant, so a writer who holds none can cause it. So does a refused space or promotion from a writer who holds the grant it takes; no other refused record does. Writes get slower and nothing is lost, but what names the record, and its writer's later records, come after it: an older budget can win over a newer one, live and rebuilt alike. To repeat: `an_allowed_record_dated_far_ahead_slows_writes_and_holds_back_what_names_it` in `tests/order_live.rs`. Not reading again is no fix: live and rebuilt would then give different budgets.

## Seen while preparing 0.2.3, 24 December

- On Linux with the system's Python, `python_here` (`src/main.rs`) finds no interpreter: its `sys.base_prefix` is `/usr`, which `seal::wide` refuses. So `ekip team add quality` is refused until a person runs `ekip interpreter python /usr/bin/python3`. Naming `sysconfig.get_path('stdlib')` when the prefix is too wide makes it work (tried), but then the starter's page tells agents that script agents work, and these run sealed, which Linux cannot do. Since 0.2.4 both are answered where nothing can be sealed: a spawn of a script is refused in words that say so, and the starter's page says that a command can be watched and a script agent not spawned. What is left is to find the system's Python by itself. To repeat: `teams/check/run.py` in a `rust:1-bookworm` container, eight failures.

## Seen while preparing 0.2.4, 29 December 2026

- Teams restart on shared storage: hold a conflicting advisory lock on the swarm's state folder in another process, then start the node. Check whether `folder.lock()` (`src/node.rs`) delays startup, and consider `try_lock` with the unknown-unit fallback.
- The GitHub connector can publish a commit twice when retries reach it out of order. `own_tip` (`ekip/connectors/gh_pr.py`) takes a pending push that landed as the branch's tip but does not fill `pushes` for its action, and `sending` has one slot a branch, so the next push replaces it. To repeat, on a bare remote and calling the connector directly: stop it at the last save of its state, after action X changed `one` to `two`; send Y, which changes `two` back to `one`; send X again with its own action id. The branch then has X, Y, X. The single follower sorts its work by sequence (`Follower::step`, `src/adapter.rs`), and the order was not reached through it. Before interleaved retries are supported: finish the pending action that was seen to land before its slot is used again, and test X, Y, X.
- The cleaning of a failed session's words hides honest ones, and with them often the reason. To repeat: `guard::clean` (`src/guard.rs`) with nothing handed over turns `error: max tokens: 200000 is over the limit of this model, choose a smaller one` into `error: max tokens: [taken out: it may be a credential]`, and a commit's id in a path goes too. With the secret `model is a` handed over, `a model that is not a known one` keeps little more than `not` and `known one`. Any narrower rule has to keep `tests/teams.rs` and the tests of `src/guard.rs` passing as they are.
