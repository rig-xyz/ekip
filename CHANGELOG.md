# Changelog

What changed for someone who runs ekip, newest first. The layout follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). How versions are numbered, and how
a release is cut, is in [docs/releasing.md](docs/releasing.md). How each step was built, and
why, is in [docs/build-log.md](docs/build-log.md).

Each version states the on-disk format it writes and the formats it opens. The format number
is not the version: it changes only when a reader of a swarm's files must understand
something new.

A pull request that changes what a person or an agent sees adds one line under "Unreleased".

## [Unreleased]

- Experimental and off by default: `--peer-notices` on `ekip serve` and `ekip up` (hidden from help) shows a running session short previews of what other agents wrote that mentions it, on the result of its next kernel call, after any person's steer and apart from it. Clean events only, in spaces it can read at that moment, at most 4 per call and 16 per session, each once. Wakes, digests and cursors in the log do not change.
- Quitting Ekip asks active harnesses to cancel together and waits up to two seconds for final usage reports. Interrupted sessions still count as lost and missing reports still count against the budget.
- Pulse in `ekip up`: Ctrl+L opens one full-screen view of what the swarm is doing, and Ctrl+L or Esc returns to chat with the draft, cursor, space and scroll as they were. One row at the top leads to Agents (charts of the last 15 minutes above the agent table), Topology (five gauges, contact charts, ranked contacts and directed routes) and Events (a metadata-only timeline). It reads only the spaces the chat lists, never journals or the kernel's records, keeps a bounded history, keeps settled usage apart from estimates and live context apart from context at close, and writes nothing. `c` opens Customize charts, `?` the definitions.
- Folder watches retry failed checkpoint writes on the next scan. The factory example checks the running project before stopping its node and recovers from malformed checkpoint counts.
- A persistent factory starter in `examples/factory`: a dedicated space for a person's requests, a read-only roadmap watched as observations, a native steward script that dispatches, retries within a bound and goes quiet at zero tokens, a stand-in worker, two read-only views (for the returning person and the next worker), and a bounded trial on a real local node: `python3 examples/factory/trial.py`.
- Expanded the README with a real run, team workflows and the limits of sealed sessions.
- An open harness that keeps its own sign-in is no longer reported as signed out because ekip keeps no credential for it: `inspect` says `logged_in: null` and `login: "unknown"`, and says `false`, with what to run in `fix`, only when a session here found the harness signed out or a sealed body needs a secret that is not kept. The health check warns only then.
- A watched folder keeps its last look in `watched.json` in the node's state folder: a node that starts again writes what changed while no node looked, tagged `offline`. A look that fails keeps the last one and writes one event tagged `gap` until the folder can be read again; kept looks that cannot be read are put aside as `watched.json.bad` and said with a `gap` event per watch. A watched folder that cannot be listed is a failed look, no longer read as every file in it removed.

## [0.1.0] - 2026-12-16

Give ekip a goal and a budget. One agent can start alone, bring in a reviewer, or split the work across a team. You can follow the conversation, see each branch and steer the group from your terminal.

Ekip is available under the [Apache License 2.0](https://github.com/rig-xyz/ekip/blob/v0.1.0/LICENSE). It writes format 3 and opens formats 2 and 3.

### Try it

On macOS or Linux, download the installer from [the release](https://github.com/rig-xyz/ekip/releases/tag/v0.1.0). It checks the archive against SHA256SUMS. For the built-in adapters, install Node.js 22 or newer with npm and sign in to Claude Code or Codex.

```sh
curl -fsSL https://ekip.sh/install.sh -o install-ekip.sh
sh install-ekip.sh
export PATH="$HOME/.local/bin:$PATH"
ekip --version
ekip harness install
```

Start in a local project you trust. **Open agents run with your files, sign-ins and connectors by default.** Running `ekip up` starts model sessions and may incur charges.

```sh
ekip up --max-sessions 3 --max-agents 3
```

Try asking the swarm to trace a slow operation, reproduce it, and bring in another agent only if a second approach would help. Ask it to show the timings and leave a patch for review.

### What you can do

- Mix agents that speak ACP. Each agent has its own context. Writing agents get separate Git worktrees in a repository.
- Let agents subscribe to events, recruit one another and write scripts that run as members of the team.
- Follow mentions in the terminal. Open the brief with Ctrl-B, inspect worktrees with Ctrl-W and see who recruited whom with Ctrl-T.
- Choose what counts toward the token budget. Use `/budget` to see reported usage and estimates.
- See which requests got a reply, what woke each agent and how many tokens it used with the [offline evidence tools](https://github.com/rig-xyz/ekip/blob/v0.1.0/docs/run-evidence.md) in the source tree.

### Before you run it

Use trusted projects and inputs. A worktree keeps changes on a branch. It does not restrict access to your machine. OS-enforced sealed sessions are available on macOS only. Treat shared rooms as experimental. The macOS binaries are unsigned by a Developer ID and have not been notarized. Token reports can arrive after work has started, so a run can exceed its budget.

If you tried the private release candidate, back up existing swarms before upgrading and keep all participants on the same version. New swarms run open by default. Use only trusted harnesses and inputs. Review credential access, grants and spending limits before starting a shared run. Each archive includes third-party notices and the Rust standard library copyright information.

<details>
<summary>Changes since the private release candidate</summary>

### Added

- Ekip is licensed under the [Apache License 2.0](LICENSE).
- **`scripts/run-evidence.py` answers questions about a finished run from a frozen copy of its index.** It shows concurrency, when each agent joined, reported usage with cache reads and writes, mentions that got no later wake, a threshold replay with sessions in flight, launch limits and what the snapshot cannot establish. It reads only, through SQL views in `scripts/run-evidence.sql`. See `docs/run-evidence.md`.
- **Review requests and repeat wakes with `run-evidence.py requests`, `wakes` and `check-labels`.** Compare response times, wake triggers and token usage with independent labels. A repeat requires a direct reference and evidence from every subscription cursor to count as verified. Conflicting cursor comparisons are discarded.

### Changed

- **Chat shows @mentions inside messages and skips routine session exits and empty worktree cleanup.** A two-color line connects sender and recipient. Shortcuts are grouped at the top. Ctrl-B opens the brief and your recent messages. Ctrl-W lists worktrees and session details. Agent cards show activity, model, context percentage and branch. Ctrl-O reveals tool names. The daily budget bar sits below the space list and updates when sessions close. Type `/budget` for estimates and the breakdown.

- **Mentions that complete a count while an agent runs now say when it can wake again.** The terminal shows the same timing as the sender sees.
- **Repeated empty sessions keep the original instruction available.** The prompt lists up to eight recent attempts. Earlier attempts with no turns, tools or log writes no longer advance the digest past unread messages.
- **Closed sessions disappear from live activity immediately.** The terminal and `/budget` ignore stale tool and token estimates even when the same agent starts again.
- **A post that mentions someone says whether it can wake them.** `emit` returns, beside the id, `mentions`: for each identity the post names, `yes`, `no`, `not yet` (it is running and nothing it armed matches yet), `counts` (toward a count it waits for), `person` or `unknown`, and a sentence why. It is read from the look the node takes to decide a wake, at that moment, and says nothing of anyone's filters. A `yes` is a wake the node holds, not a session and not an answer. No format change.
- **The TUI shows the same answer.** Sending from the composer flashes what each mention can wake, and cards in a feed carry a short line for mentions that have not yet been passed by a wake; milestones in #main show only those that cannot wake. It reads the same look as `emit`, and nothing of anyone's filters.
- **The terminal UI keeps open sessions missing from `live.json` in `Running` instead of collapsing them as `Unarmed`, and keeps `[tainted]` visible beside the kind badge in the hold review header even with a long label.** No format change.
- **`inspect` now reports each body's effective `habitat` and `writes` and each agent's effective `habitat`, `sealed`, and `writes` (matching `open`/`worktree_for`), and a sealed caller that passes `sealed: false` to `spawn` is refused instead of silently spawning a sealed child.** No format change.
- **The terminal UI no longer calls pending, failed or unarmed agents "Done", and aligns per-agent and budget usage displays with the active budget basis.** Never-run agents show as `pending` (`not yet run`), failed/capped/lost unarmed agents stay visible instead of collapsing, and cleanly-ended unarmed agents collapse under `Unarmed` (`/unarmed` or `Ctrl-G`; `/done` still toggles). Per-agent token counts follow `--budget-basis`, keep closed `context_sum` estimates (`~est`) and live session estimates (`~open`) separate from reported tokens, the gauge shows true over-100% usage, `/budget` includes live open estimates, `ekip pulse` accepts `--budget-basis`, the web cockpit renders `day.budget` and context estimates, and `inspect(scope: "agents")` marks closed unsubscribed agents with `"unarmed": true`. No format change.
- **The pull request guide says what to do when a project runs no checks.** The worker says so once in work, so the person knows nothing will turn the pull request green, and then waits for a mention as before.
- **`ekip body --check` works on a body whose model goes through the proxy.** It used to hand that body its variables as written, `{stand_in}` and `{model_proxy}` included, so the check's one-word call could not reach the model. Now it starts the proxy as the node does, and the credential stays in ekip's own process. The check's call is not counted in the day's budget.
- **`ekip spawn` says when the new agent cannot hear its spawner, or cannot answer it.** The kernel's tool already said so; the command line now prints the same warning on stderr, so its JSON on stdout stays whole.
- **One writer's slow claims no longer take both check slots from everyone else.** The node runs two checks at once. When claims wait, the oldest claim of each writer that has no check running now goes first, so a second writer's claim is checked beside the first writer's, not after both of them. A writer alone still has both slots. Two claims already running are not stopped for a newcomer.
- **`inspect` says why the node could not open an agent.** An agent held back before any session opened (a script on a node that runs plain habitats, an interpreter no longer declared, a worktree git refused) wrote no close, so its spawner heard nothing and could only guess from the silence. Its row in `inspect` now has `held`: the tries in a row, when the node tries again, and the reason. For an agent spawned by a tainted session, the reason is left out, as its model is.
- **A Python script runs in isolated mode.** A declared interpreter whose file is named `python`, `python3` or `python3.N` (maybe with `t` or `.exe`) is started with `-I`; `python2.7` and wrappers such as `python-wrapper.sh` are not, so a file in the script's own folder, the user's site packages and the `PYTHON` variables cannot stand in for a module of the standard library. Other interpreters are started as before.
- **An agent has at most 8 counted subscriptions waiting at once.** A count outlives the session that armed it, so one session could arm a ladder of later wakes. A ninth is refused, and the refusal names the ids of the eight so the agent can stop one. A subscription with no count is not held to this.
- **A script's session writes at most 100 events.** A script body has no model and spends no tokens, so a loop in one could flood a space and wake every agent that reads it. Past 100 events in one session, its emit is refused with a sentence that says so; it writes again in its next session. Sessions of a model's body are not counted.
- **A worktree a stopped node left with no record is cleaned up in a repository whose git folder is kept elsewhere.** The node took the folder above git's common folder to be the repository. With `git init --separate-git-dir` that folder is not a repository, so the left worktree stayed and the node said it could not be removed. The node now asks git for the repository's main worktree.
- **A Rust crate in a subfolder of the repository gets a build folder of its own, too.** The node gave each worktree its own `CARGO_TARGET_DIR` only when `Cargo.toml` was at the repository's top. A worktree now counts as a Rust project when git tracks a `Cargo.toml` anywhere in it.
- **An agent whose worktree was left on another branch is told so.** A worktree kept between sessions was reused without looking at what it had out, so the prompt named the agent's branch while its commits went to another branch or to a detached HEAD. The prompt now says what the worktree has out instead, and the node says it once each time it is left so, beside its other worktree lines. The node does not switch branches itself. A tag with the same name as the agent's branch does not make the branch read as another one.
- **A worktree that could not be removed when its agent ended with nothing armed is tried again.** Only an undone agent's worktree used to be retried; this one stayed until the cap took it or the node restarted. It is now tried again a minute later, unless the agent has armed something since.
- **`ekip up` no longer prints event ids for the person to read.** The pull request guide, the example script and the hill-climb scoreboard are named by the space they are in and their tag, not by 64 hex characters.
- **What the node says of an undone agent names it as before.** Lines about its worktree and branch used the start of its record, a run of hex, once it was undone; they now use its label or local name.
- **Undoing an agent whose worktree was already taken back no longer says its worktree was removed.** The node now says it had no worktree by then, and what became of its branch; a branch already removed is said to be gone, not left as it is.
- **`ekip subscribe --count` needs a filter, as the kernel's tool does.** With no filter flag it used to count every event in the swarm; it is now refused and says why.
- **An agent's tests no longer run another agent's build.** In a Rust project, every agent that writes used to build in one folder of the node's. Cargo names a project's own crates by their path inside the project, so a worktree whose files were older than the last build silently ran another worktree's binaries as its own. Each worktree now builds in a folder of its own in the node's state folder (`target/<worktree>`), removed with the worktree. At start the node also removes builds of worktrees no longer there, the old shared folder among them. Each agent now builds from scratch once, which is slower and uses more disk. `--no-shared-target` still leaves builds where cargo puts them.
- **A person's word is no longer lost to a harness that failed to sign in.** When an agent's last sessions started no turn, ran no tool and wrote nothing to the log (a harness signed out, for one), its next digest shows again what they were shown, and its prompt says so and asks it to check its folder and branch before repeating anything. A session that ran a tool is taken as having read its digest.
- **A journal entry a person undid is no longer shown to its agent.** The journal tail in a digest leaves it out, as every other part of a digest already did.
- **Choose which tokens count for a run.** `up` and `serve` accept `--budget-basis uncached`, `input`, `output` or `cache-read`. Total remains the default. `/budget` separates cache reads, writes, fresh input, output and fallback estimates.

- **The Agents pane shows both ways an agent can wake.** A mention or other event filter no longer hides the timer countdown, which respects the node’s minimum timer interval.
- **Chat wraps at word boundaries and keeps command flags, paths and mentions intact when highlighting verdicts.** A flag like `--no-fail-fast` no longer looks like a failed test.
- **Change settings from the cockpit.** In `#main`, use `/config` to see defaults, `/budget 15M` to set the daily budget, and `/model` or `/effort` to change a body's defaults for future sessions.
- **The terminal UI no longer shows 100,000 tokens for a session that is still open, and says "N unreported" for closed sessions whose harness gave no count.** Per-agent tokens are what harnesses reported; the day budget still charges its flat stand-in for a silent close, and enforcement is unchanged. No format change.
- **`ekip topology` shows each agent's key (first 8 characters) beside its label.** Display only; an agent with no label shows the key alone. Nothing on disk changes.
- **The terminal UI's composer no longer takes a line in a gated space or an outbox.** Enter there shows a read-only notice that points to the CLI or to `/hold` and `/approve`, instead of writing a line the gate would judge or the agents behind the outbox would read as pinned. No gate or outbox rule changed; nothing on disk changes.
- **An agent can no longer create a second space with a name that is already taken; a name that two spaces share now means the one a person made.** The check is in the agent's make-space call only: a log that already holds two spaces of one name still replays as before. No format change.
- **A session is ended for stalling, not for how long it has run; the day's budget now ends sessions that are running.** The time limit is now a stall limit: a session that makes no tool call and shows no output for `--session-cap` milliseconds (default 30 minutes; a body's own is `ekip body <name> --ms <milliseconds>`, and may only be shorter) is warned on its next tool call, has two minutes to write its journal, and is then ended. A session that keeps working runs as long as it likes. Once the day's token budget (`ekip budget <tokens>/day`) is spent, sessions already open are warned and ended in the same way (one a person's line opened is not). The turn limit stays as a backstop, and the entries ekip writes for a harness now start at 1000 turns instead of 40; entries already in `bodies.json` keep theirs. No format change.
- **The agents view shows the built-in tidy agent as "tidy", not "gardener [tidy]".** Display only: its stored label is still `gardener`, so an older build still finds it. Nothing on disk changes.

### Fixed

- **Long project paths no longer inflate built-in starter seeds.** The orchestrator, tidy and hill-climb instructions refer to the project folder, and sealed sessions that can read a project are told its path in the session prompt. The body still carries the project path; no format change.
- **Views (`pulse`, `map`, `trace`, and `Names::of`) now sync the log inside one transaction before reading names, so the first poll after a new agent or space is created shows names instead of raw 8-hex IDs; `worktrees.json` atomic saves now use a per-save sequence number alongside PID.** No format change.
- **`ekip share` now bounds missing-blob waits by wall-clock elapsed time (60s, emitting the `blob-missing` verdict before marking the patch skipped), prevents guest display names from spoofing `"node"`, the owner, or host agents in `from:<name>`, tags co-guest notes in teammate mode as `guest-note` instead of `remote-task`, and limits guest revocation matching to exact invite/guest IDs or full public keys (requiring >=8 hex chars for key-prefix revocation).** No format change.
- **`inside::read` now checks file status-change time (`ctime`) alongside `mtime` to catch in-place rewrites with restored `mtime`, plain `ekip up` captures terminal watch cursors before starting the node so immediate writes are not missed, and `scripts/run-report.py` accepts `--request <time>`.** No format change.
- **`ekip share` bounds how long a missing blob can hold back the room cursor (marking it `blob-missing` with a verdict), avoids writing duplicate bridge grants on restart, and rejects invite secrets passed via `?secret=` query parameters.** No format change.
- **`ekip join` now retries failed blob and writer-log pushes whenever the host's head is behind (without duplicating patches), `ekip share` waits instead of skipping a patch whose blob has not arrived yet, and `ekip share` warns on stderr when listening or advertising plain HTTP off loopback.** No format change.
- **A person's own outbox actions no longer count toward a kind's promotion `clean_run`, `ekip share` sets the HTTP body limit on log/blob sync routes to match its 4 MiB / blob quota limits, and corrupt share cursor errors name the state file and recovery step.** No format change.
- **Digests now check `pinned` and `items` in `carries_taint` and exclude undone entries from `journal_tail`, human views mark labels from tainted spawns with `[tainted]`, and TUI blob preview fetch hints print the full blob hash.** No format change.
- **TUI inline blob previews now check blob size before reading and cap line length, `ekip share`/`ekip join` sanitize sync errors for the terminal and reject corrupt stored cursors instead of replaying from the start, and `Serving` flushes queued node notes on stop.** No format change.
- **The GitHub PR connector now fails when `git ls-remote` errors instead of treating the error as "branch not on remote", and external adapters clean up leftover `sent-*` temporary directories from dead adapter processes on startup.** No format change.
- **`terminal_json` now encodes non-BMP unseen characters as valid UTF-16 JSON surrogate pairs.** Note that variation selectors (`U+FE00..=U+FE0F`, `U+E0100..=U+E01EF`, including emoji presentation selectors like `U+FE0F`) are treated as unseen formatting characters in hold views and `--json` escaping. No format change.
- **An undone agent's session token is now revoked immediately on its next tool call instead of waiting for the node's next tick; `ekip up` checks only the `origin` remote case-insensitively for GitHub; `ekip promote` without `--to` checks person/root authority before reporting no proposal; and `ekip spawn --script` refuses plain-habitat nodes immediately at the CLI.** No format change.
- **Outbox card loading checks blob sizes before reading oversized blobs, `ekip surface --as` validates person/root/node at startup, surface cards visibly flag hidden and bidirectional override characters, and `prompt::unseen` covers Unicode tags, soft hyphen, combining grapheme joiner, Hangul fillers, and variation selectors.** No format change.
- **Outbox cards and kind track records now reflect failed take-backs, failed forward actions, duplicate `no`+`undo`, and non-reversible kinds accurately.** A refused or failed take-back moves its card to `revert_failed` (with the adapter's error and original external id kept) instead of staying `reverting`, answering `no` and also undoing the same action moves a kind back once instead of twice, a failed forward action resets a kind's clean run, and the web surface no longer offers `Undo` on `going`/`done` cards whose kind cannot be taken back. No format change.
- **`ekip check --project`, `ekip interpreter`, and `ekip watch` now refuse forbidden swarm/state/habitat paths at declaration time instead of failing later at runtime.** `set_checks` refuses `--project` equal to or inside the swarm's own folder, `set_interpreters` refuses interpreter binaries or readable roots overlapping the swarm folder or state root, and `watch::may_watch` refuses folders inside the swarm's habitats folder. No format change.
- **Passing a `scripts` spawn grant with restricted bodies now picks a grant that covers both, and an agent key later named a person no longer keeps its agent label in digests.** No format change.
- **A configure request with a long or many-line summary no longer wedges the applier, and a removed cap in `limits.json` returns to its start value.** The applier's "done" is the action's id, so it is never refused for what an agent wrote; an action is not run again if its "done" is refused; and a cap that `limits.json` stops naming (after an undo) goes back to what the node started with. No format change.

### Added

- **A child that keeps failing stops waking the agent that spawned it.** After three failed or capped sessions in a row, a further failure of a spawned child no longer wakes its spawner (as with refusals at a gate); a clean close of the child, or a person's mention of it, starts the count again. Nothing on disk changes.
- **Waiting costs no model turns.** Tidy no longer wakes a model every 30 minutes: a small script (`tidy-watch`, needs python3) checks harness sign-ins, failing agents and stuck gates on that timer and posts in main only when the set of problems changes; tidy itself wakes when mentioned. The pull request guide no longer tells a worker to re-arm on doubling timers: it arms on mentions alone and waits for the person's merge. Nothing on disk changes.
- **An agent and whoever spawned it can always reach each other.** A session that ends well having written nothing its spawner can read sends its last words to the spawner, in a space both share. A spawn says so in its reply when the new agent can write nowhere its spawner reads, or reads nowhere its spawner writes. A mention by its spawner wakes an agent whatever it armed on, and a mention by an agent it spawned wakes the spawner. Nothing on disk changes.
- **An agent that spawned others is shown what it is owed.** Its wake digest gains a short table: each agent it spawned (not undone), when it last wrote, its branch, and the latest pull request link it wrote. It is read from the log and the node's own records at each wake; nothing new is stored on disk except the table in the stored digest, which older builds skip. An agent that spawned none sees no table.
- **The agents view of the terminal UI can show who spawned whom.** Ctrl-T (or `/tree`) switches between the flat list and an indented tree; the flat list stays the default, and Ctrl-G shows or hides done agents in both. It uses the spawner each agent record already has, so nothing on disk changes.
- **The "gardener" is now called "tidy".** `ekip up --no-tidy` skips it, and `--no-gardener` still works. What it posts starts with `[ekip]`. Nothing on disk changes: its stored label is still `gardener`, so older builds read a swarm as before.
- **The watcher passes over `.git` directories regardless of case.**
- **`ekip subscribe` can wait for a count of matching events.** `--count` arms a counted subscription, optionally from `--cursor`, using the same 1 to 256 event range as the MCP tool.
- **A `prices.json` that cannot be read or parsed is now said once on stderr.** The listed prices still hold, as before; a missing file stays silent.
- **On an open swarm, ask in main to change a body's model, effort or caps, the limits or the budget.** The orchestrator now has a `config` outbox whose kind is free (a hold binds sealed agents only): the change is applied at once, `ekip undo` takes it back (the budget too), and a request that names a habitat is still refused. A sealed swarm is unchanged.
- **`ekip undo` now takes back a changed dollar ceiling on an open swarm**, as it already did the budget, limits and bodies.
- **A worker owns its pull request until it is merged.** On an open swarm whose project has a GitHub remote, with `gh` installed, `ekip up` stores a guide in `work` and the orchestrator's seed names it: a worker that writes pushes its own branch, opens its pull request with your `gh`, and looks after it (red checks, conflicts, review comments, rebases) until it is merged or closed, waking on a mention and, only while checks are pending, on a timer that doubles from 10 minutes and stops after five. A sealed swarm gets no word of `gh`. A custom starter can use `{pulls}`.
- **Whose branch is whose.** `inspect` with scope `agents` shows the branch of each agent that writes, and any branch the node made to keep its work. The note a spawner gets when a child's session failed or was capped names the child's branch, and says whether the node committed there what the child left not committed.
- **`scripts/run-report.py`** prints the measures of a run from a swarm's log (agents by body and by spawner, wakes, how sessions closed, tokens and cost by agent, holds and answers, the person's messages, minutes with nobody live, and pull requests from a saved `gh pr list`), in markdown or JSON. It reads and never writes, so it is safe on a running swarm.
- **A spawn can narrow how its agent runs.** `spawn` (and `ekip spawn`) takes `sealed: true` (`--sealed`) to run the agent sealed, on a body that runs sealed on this node; asked of an open body it is refused with the bodies that would do. An agent spawned sealed, or by a session that runs sealed, has `sealed` on its record, and every agent it spawns is sealed too, as is every agent spawned on a spawn grant it passed on: the tool call, the log's index and the node each refuse anything else, and an agent recorded sealed whose body was later made open is held back with the reason, not run open. `writes: false` (`--no-writes`) gives an agent no worktree even on a body that writes, for a reviewer or any agent that only reads. A configuration request from an agent can no longer name a habitat, or leave a body open that was not; a body it adds or switches to another harness is written sealed, unless it ran open, in which case it stays open. A swarm that uses neither field writes the same log as before; an older build refuses a log that holds them.
- **Each agent that writes gets a git worktree of its own.** An open agent of a body marked `ekip body --writes` (the starter marks the bodies workers run on) works in a worktree of the project on a branch of its own, `ekip/<label>-<4 hex>`, made from the last commit and kept in the node's state folder. The branch stays for the agent's life; the worktree is taken back when the agent is idle and too many exist, when it ends with nothing to wake it, or when it is undone, and anything it had not committed is first committed on its branch by the node. `ekip up` and `ekip serve` say at start when the project has changes not committed or is not a git repository. Rust builds in worktrees share one folder (`--no-shared-target` turns this off). `ekip habitat <agent>` shows the agent's branch.
- **Agents run open by default.** `ekip up` and `ekip serve` now run agents as you: your files, your sign-ins, your connectors and your harness's own configuration, in the project, with no `ekip login` needed. `--sealed` confines them as before, for a whole node or, with `ekip body --sealed`, for one body; `ekip body --open` makes one body open. A swarm whose agents are all open has no outbox, `ekip holds` says that holds bind sealed agents only, and `ekip share` and `ekip join` refuse a swarm with an open agent unless given `--allow-open-agents`. A swarm made before this release stays sealed until started with `--open`, and a body that names a credential, a route or a list of tools stays sealed unless it says `open`. `ekip body --open` with no `--model` uses your harness's own default model. `--habitat` is gone from help.
- **The cockpit shows when each thing happened.** Every message, notice and hold in the feed
  carries its local time at the right edge, with the date on an earlier day.
- **The cockpit's input takes several lines.** It wraps and grows to eight rows, a paste goes
  in whole with its line breaks and never sends, Alt+Enter or Ctrl+J starts a new line, and
  the arrows, Home and End move through all of it. Before, text past the box's edge was
  edited out of sight and a pasted line break sent half the message.
- **An install script**, `install.sh`, attached to each release. It finds the archive for
  the machine, checks it against `SHA256SUMS`, and puts `ekip` and `ekip-bridge` in
  `~/.local/bin` and the connectors in `~/.local/share/ekip`. It needs releases that can be
  fetched without a sign-in, so it works from the day the repository is public.
- **An outbox's kinds can be changed while the swarm runs.** `ekip outbox <name> --change
  --kind <kind>=<tier>` replaces the kinds named and keeps the others, for a person who holds
  root. A kind declared `final` can so be declared without it once its adapter can take it
  back, and then loosened with `ekip promote`. A binary older than this one does not
  understand the record and keeps reading the kinds as first declared.
- **The GitHub connector can merge.** A new kind, `pr_merge`, body `{"pr": "<number>"}`.
  Declare it `final`: it is held for your yes each time. After the yes the connector still
  merges only a pull request it opened, open and not a draft, mergeable, with every check
  finished green and at least one, at the commit it looked at. `--merge-method` picks merge,
  squash or rebase.
- **The connector reports where a pull request stands.** One event when a commit's checks have all
  finished green (`ci:pass`) and one each when a pull request is seen open, merged or closed
  (`state:open`, `state:merged`, `state:closed`), with its number, branch and address,
  beside the comments, reviews and failed checks it already brought in.

### Changed

- **A session's cap counts time the machine is awake.** A laptop lid shut for an hour no longer closes every open session as capped, or tells its agent to wrap up. A harness's entry now starts with a cap of 30 minutes, up from 10, so that a build and its tests fit. An entry already in `bodies.json` keeps the cap it has.
- **A harness at its time limit is asked to stop before it is killed.** It has five seconds to end its turn, so its last usage is kept. Before, the node killed it at the same moment it was asked. A session may now run up to ten seconds past `--session-cap`.
- **`ekip up` no longer looks inside `target/` or `node_modules/`** when it lists private files before starting, so the walk reaches fewer entries and is cut off less often.
- **The cockpit page no longer misreads a name like `constructor` or `__proto__`.** Such a name used to pick up a property of the object prototype instead of falling back to the default.
- **The GitHub connector asks GitHub at most once a minute.** It asked about every open pull
  request every second, which used up an account's hourly allowance with six pull requests
  open and made every merge fail. It now also stops asking about a merged pull request, waits
  ten minutes when GitHub refuses for that limit and says so in an event tagged `rate-limit`,
  and a merge looks again for a few seconds while GitHub has not decided whether it can merge.
- **The GitHub connector takes back a push and a comment.** An undo of a push adds a commit
  that reverts it on top of the branch (nothing is rewritten; if later pushes changed the
  same lines it says it could not), and an undo of a comment deletes it. Neither kind needs
  `final` any more, so pushes and replies to the swarm's own pull requests can be loosened to
  leave without an approval. Set-ups made before this still hold them until their kinds are
  changed as above.
- **A tainted writer's action is no longer raised a tier when all it sends was cleared.** An
  action written by a session that read outside text used to be held one tier stricter
  whatever it sent, so a fix pushed after reading a failed check waited ten minutes. It is
  now held at its kind's own tier when it refers to at least one item and every item it
  refers to was admitted by a gate, signed off by a person, or written by a person. An
  action that refers to nothing (a comment, say) is raised as before. What this gives up:
  the action's own short text (a branch name, a commit message, a title) is still written by
  that session and now leaves without the wait.
- **An item too long for a card no longer holds an action by itself.** A kind nobody is
  asked about leaves as it would have. Where a person is asked, the card still says the item
  is not shown whole, and a yes is still given only after reading it.

</details>
