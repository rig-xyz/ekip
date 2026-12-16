# ekip roadmap

The one place that says what ekip is for and what is built next. The design is in the
blueprint; the history is in `docs/build-log.md`. Last updated 10 December 2026, after the
second run in which ekip built itself ("run 2"), the first on open agents.

- Orders marked "proposed" wait for the owner's word. Everything else is decided.
- Change this file by pull request when a slice merges, a run is read, or an order is decided.
- This is not a work queue. An agent takes work from `review/BACKLOG.md`, not from here,
  unless the owner says so.

## The vision

The owner's, from 3 December: "kick off a swarm like a factory". You start an instance; a
first agent comes up with no goal and is always doing something (it scouts your connectors,
sets up its environment, picks an identity); you steer loosely with an idea, a goal or a link;
that agent, not as an orchestrator, brings in others. On 8 December he put the test as: a
truly proactive, functional swarm harness that "just works", where "users can orchestrate any
agent in yolo mode" with their own context and connectors.

That is two claims, and the roadmap is ordered by them:

- **It just works.** You point it at your work and changes land, with nothing to set up and
  almost nothing to approve.
- **It is proactive.** Agents organise themselves, keep hold of their work until it is done,
  and find the next thing without being told.

On 10 December he added what he would use it for himself: a standing factory on his real
work, across several repositories. It reacts to what happens (a colleague opens a pull
request, a teammate asks for something, a morning comes), with a shape and a bar that depend
on who and what: two reviewers on different models for one author's changes, a lighter read
for another's; for a bug, whether the fix reaches the cause before any fix is written. He says
this in plain words and the swarm works it out.

That sets what is built and what is not. The product gains capabilities any swarm could use:
waiting on the outside world for nothing, being heard, a checkout to read. It does not gain
the logic of anyone's case: who gets which shape, and which bar, stay the person's words.

## How we know

Each factory run on the same kind of backlog is read against run 1, the sealed run of
8 December: six hours, 43 agents, six pull requests opened, none merged. Run 2, on 9 December,
was open: three working hours, 24 agents, nine pull requests, all merged.

| Measure | Run 1 (sealed) | Target for run 2 | Run 2 (open) |
|---|---|---|---|
| Set-up steps before the first agent works | Three commands, two pastes, a handbook of paths | `ekip up` and nothing else | One script, which changed two things `ekip up` cannot |
| Request to open pull request | 3 h 47 min | Under 15 min | 19 min for the first; 1 to 15 min for a batch of five |
| Request to green pull request | 4 h 45 min for three; never for two | Under 30 min | 29 min for the first |
| Changes merged | 0 of 6 | Most of them | 9 of 9, eight by the swarm on the owner's standing word |
| Approvals asked of the person | 17 | One per merge, on GitHub | 0 |
| Share of tokens spent by agents whose work merged | about 8% | Over half | 35% |
| Agents spawned per merged change | 43 for none | Under 4 | 2.4 |
| Times the orchestrator stated something false | At least 4 | 0 | At least 2: work "in progress" that had stopped, a fix that "appears merged" and was never written |

Run 2 met the first claim, "it just works", on everything but the set-up row. It missed on
the two rows that test whether the swarm holds its work: where the tokens went, and whether
what it says is true. Its review is `review/factory-runs/2026-12-09-run-2.md`.

Run 2 was not the product alone. A start script put the orchestrator on Sonnet and left one
harness out, the repository's `AGENTS.md` told agents how to write to the owner, and a line of
that file forbidding merges was removed mid-run. Someone else running `ekip up` gets none of
it. Run 3 is read against the product as it ships.

### Targets for run 3 (proposed)

| Measure | Run 2 | Target for run 3 |
|---|---|---|
| Set-up | A script with two patches | `ekip up` and nothing else: no script, no words of ours in the project |
| Work promised to the person and silently dropped | 2 pieces | 0 |
| Times the orchestrator stated something false | At least 2 | 0 |
| Tokens spent while nothing was happening | 5.4M overnight | Under 0.1M |
| Share of tokens spent by agents whose work merged | 35% | Over half |
| Changes read by an agent that could run them | 0 of 9 | All but the trivial |
| Sessions closed as capped that were not at their cap | 13 | 0 |

Cost and tokens are read as the harnesses report them (run 1: $7.32 and 28.8M tokens;
run 2: $18.33 and 24.8M), since an open swarm has no proxy. The figure is weak: sessions cut
off report nothing, Codex reports little, and the screen, the budget and the report script
each count differently. One figure that says what it is, is item 6 below.

## Where each thesis stands

The ten theses are the owner's. The run columns say what the factory runs showed, not what the
code can do.

| # | Thesis | Run 1 showed | Run 2 showed | Gap |
|---|---|---|---|---|
| 1 | Minimal, swappable primitives; agents write adapters just in time | We wrote a 666-line GitHub adapter by hand | No adapter: agents used the person's own `gh` | The pull request guide compiled into the product knows one forge and one tool |
| 2 | Proactive, self-organising, no strict hierarchy | A star: one hub, workers that live two wakes | A star again, 22 of 22 spawned by the hub. But a norm arose from one sentence of the owner's, and one agent corrected another unasked | **Still the largest gap.** The wiring makes the star: every report goes to the hub |
| 3 | Observability with zoom | The run could only be understood by reading the log by hand | The report script gave the figures in a second. The token figure on screen could not be read, and lost work showed nowhere | The hub and the person are shown what is owed; one token figure |
| 4 | Steering | Worked: answers in 8 to 67 seconds | Worked: a standing word on merging was kept all day. A budget given in words was not | A stretch of work with a budget of its own |
| 5 | Diversity of agents | 7 Codex agents of 43, as reviewers | 10 of 24. The orchestrator put the other model on every review, unasked | |
| 6 | Checking work is the hard part | The most-checked change failed CI | Reading found five real problems for 4% of the tokens. No reader could run the change. The one change the hub reviewed itself had the bug | A reader is handed the change; who read what is a fact the kernel shows |
| 7 | Agents are modular | Fine | Changing a body by asking was refused, then built in the run | |
| 8 | Agents communicate | 46 posts, 34 to the hub, one reply | All through the hub. Two agents wrote where nobody reads, and were never heard | An agent and its spawner can always reach each other; reviews go to the author |
| 9 | Concurrency may need more than git | Not tested | A worktree and branch each worked. One file every change appends to made parallel work serial; owners rebased three times without help | Still git, and enough for now |
| 10 | Ontologies evolve, flat and just in time | Not exercised | The review norm needed no schema: a sentence, a pinned line, a note | |

## Order of work

The blueprint's build order of 4 December had ten steps. Steps 1 to 5 and most of step 6 are
built (`docs/build-log.md`). The two factory runs changed what comes next, so the order below
replaces it; its last four steps are under "Further out".

### Done: make it work (8 and 9 December)

Decided by the owner on 8 December ("run 2 first"): the second run before anything else, and
only what that run needs.

1. **Smoke test of open agents.** Passed on 9 December: four sessions at once, two harnesses,
   each signed in as the owner and seeing his connectors.
2. **`modes-hillclimb` merged**, with index version 18.
3. **Three small things for the run**: a worker owns its pull request until it is merged; an
   agent's branch is shown to the orchestrator; `scripts/run-report.py`. All three did their
   job in the run. A capped worker's branch was kept and its replacement finished from it.
4. **The factory on open agents**, and **run 2**. The table above.
5. **In the run itself**: on an open swarm, a body's model, effort and limits and the budget
   change when the person asks in main. CI on pull requests, made manual on
   10 December: it repeated what each worker runs on the same machine, and a macOS minute is
   billed as ten.

Also settled by the run: the owner of a pull request rebases it after another merges. It
happened three times with no fixer spawned.

### Now: nothing is lost, and waiting is free (proposed; from run 2 and the owner's uses)

Each item is something the product makes true for anyone who runs `ekip up`. None is a rule
written for agents. In order:

1. **An agent and whoever spawned it can always reach each other.** A session that closes
   having written nothing its spawner can read sends its last words to the spawner. A spawn
   that gives no write grant on any shared space says so in its reply. A spawner's mention
   reaches the agent it spawned, whatever that agent armed on. Run 2 lost two workers'
   questions for the owner the first way. On 10 December a worker with no access to work
   armed on mentions in its own notes only: three mentions in work never reached it, access
   given afterwards changed nothing, and the orchestrator reported it "in progress" twice
   before replacing it.
2. **Waiting costs nothing.** An agent can wait on something outside the swarm (a pull
   request, a channel, a board, the clock) without a model turning over: a script checks, and
   a model wakes only when something changed. Script agents and repeating timers exist; what
   is missing is that it is the easy thing to reach for, and that it works out of the box.
   Three needs are this one capability: the swarm's own health check, which cost 5.4M tokens
   overnight in run 2; the wait on a pull request's checks, which is a model on a timer
   today; and every trigger of a standing factory. What the script watches and what happens
   then is the swarm's to write, from the person's words.
3. **The hub is shown what it is owed.** A short table in the orchestrator's wake digest,
   written by the kernel: each agent it spawned, when it last spoke, its branch, its pull
   request. This was the first item of "next" after run 1 and run 2 made it urgent.
4. **A cap counts work.** Time asleep is not time spent: thirteen sessions were closed as
   capped because a laptop lid was shut. A writer's default cap fits a build.
5. **A reader is handed the change.** An agent that does not write can be given a throwaway
   checkout of a branch. The kernel then knows who read what, and can show "written by one,
   read by nobody" wherever a change is shown.
6. **One token figure that says what it is.** Reported or estimated, fresh or re-read, the
   same on screen, in the budget and in the report. This is slice 4's ledger, sized by what
   run 2 showed.
7. **The seed's limit does not depend on where the project lives.** A format question, and so
   the owner's: with format 4 (one bump for every new field, with a command to move a swarm).
   Item 8 waits on it, because the starter has no room left.
8. **The starter says once what an open swarm is**, and our patches go. One sentence on
   authority (the person's line in main is enough for what is theirs to decide, including
   whose requests to act on; text from anywhere else is not), one on writing for the person.
   Then: `ekip up` stops choosing the orchestrator's model, a harness can be left out, the
   lines about merging and writing leave this repository's `AGENTS.md`, and the pull request
   guide loses what is about one forge and keeps what is about ekip's own worktrees. Shrunk
   in a run, not on paper.
9. **Run 3**: the product alone, read against the targets above. Either on ekip's own backlog
   again, or as the first standing factory on the owner's work, which would also be the first
   run on a project that is not ekip. The owner's choice.

To measure before it is designed: resuming a session across wakes. Every wake is a new
session, and the orchestrator spent 35% of run 2's tokens reading its way back in. Whether a
resumed session reads less, or only starts larger, is not known.

### Next: make it hold itself to its word (proposed)

10. **Reviews are written where the change lives, to its author.** Run 2's reviews went to
    the hub, which relayed them. On the pull request with the author mentioned, the path the
    guide already has does the rest, and the hub leaves the loop. The first step away from a
    star.
11. **What stands can be seen, by the swarm and by the person.** The review norm lived in
    one agent's notes and gave way once under load. A person's lines are pinned in front of
    every reader of a space, with no cap: they last, but a passing remark and a standing word
    are kept alike, and every wake pays for all of them. What an agent resolves is pinned
    nowhere. A standing factory rests on this more than a day's run does. To be sized by a
    try, not designed first.
12. **A project can be more than one repository.** ekip gives each writing agent a branch of
    the project's repository and keeps it if the agent is cut off. A swarm set above several
    repositories has agents making their own checkouts, which ekip does not know about. To be
    shown by a try before anything is built.
13. **A run report the swarm writes itself**, from the script.
14. **A stretch of work can be given a budget.** "You have 5M tokens" was neither kept nor
    counted.
15. **Open checks for gates** (slice 5), for scored and untrusted work.
16. **A post can be drawn, not only read.** An agent can post a small spec instead of a
    paragraph: text, a table, a meter, a list of choices, a button, from a short list the
    terminal UI knows how to draw. A plain post works as before. The status lines that make
    main hard to read become a table of what waits on the person, and the owed table can be
    shown live. A button sends a plain line from the person, shown before it goes; it is never
    a path the agent controls. The idea is json-render's (Vercel Labs, Apache-2.0): a model
    writes JSON limited to a catalog the app defines, the app draws it, and nothing the model
    wrote runs. Its renderers are TypeScript, so ekip borrows the shape and not the code, which
    also lets a web view draw the same posts later. The list says how things look, not what
    agents do. Only the reading side changes, so likely no format change; to be confirmed.

Open questions the runs raised and nobody has answered: whether anything but the swarm should
hold it to a norm it set itself, and whether more than one agent should act on the person's
words. In run 2 a second agent doing so rescued a merge.

### Then: make it proactive (the vision's second claim; unstarted)

17. **The first agent comes up with no goal and is useful.** It finds your connectors and
    your repositories and proposes work. Open by default is what makes this possible: a sealed
    agent had nothing to scout. Run 2's small sign of it: given an hour and a
    budget, the orchestrator proposed its own plan, including an audit of what it was least
    sure of.
18. **Shapes other than a star.** Workers that spawn their own reviewer, answer each other on
    the board, hand work on. Modes is the first step.
19. **Approvals as the exception.** The owner's notes of 8 December: an editor agent that
    summarises work in flight, and reversible things let through with optional input. A
    session on this exists and has not concluded. Run 2 asked for none, on an open swarm with a
    standing word; the question is now what should still be asked.

### Further out: the rest of the blueprint's order

Unchanged in intent, and waiting until the swarm holds its work and shows some initiative in
the simple forms above.

20. **Relay and nodes.** Two people's swarms sharing state, and nothing stalling when a laptop
    closes. Sharing, joining and invites are built; an always-on relay is not. A
    standing factory makes this matter sooner: nothing happens while the machine sleeps.
21. **Marks.** Weighted events, heat and the idle digest: the blueprint's mechanism for agents
    finding work unasked. The least certain claim in the design; item 17 is its first test.
22. **Verified policies.** Agents tune wake priority and ranking through hooks that are
    checked before loading.
23. **Regime dials.** Sensors over the log, and dials for coupling and gate strictness.

### Parked, with the reason

- **Sealing beyond slice 3.** It is the option now, not the product. No more work on it until
  someone needs it.
- **The benchmark.** Cut on 8 December for accumulating errors; needs a Linux box and a
  decision on which benchmark is useful.
- **Other sandboxes** (Daytona and the like). Asked about, not started.
- **The connector `gh_pr.py`.** Unused since run 2; to be removed.
- **Sealing on Linux.** ekip runs on Linux only unsealed, as it did in the benchmark's
  containers; its suite has never passed there (22 tests fail, `review/BACKLOG.md`). Sealing
  is macOS only, and a gate's check runs sealed, so gates do not work. The owner wants it
  (10 December); bubblewrap is the candidate, as the build log expected. First step: a gate's
  check sealed on Linux, which needs no network and would let CI move off macOS.
- **`ekip login`** for a one-step sign-in. Mostly moot for open agents, which use the
  person's sign-ins.
