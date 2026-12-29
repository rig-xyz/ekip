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

## [0.2.4] - 2026-12-29

Format: 4 (opens 2, 3, 4).

Teams that hold: a role cut off when ekip stops is woken again by `ekip up`, a spent budget says which roles wait for it, and `ekip teams` shows what each team used. This version also fixes defects in undo, settings requests and the GitHub connector that could widen what a body reads or publish commits you had not meant to send. If you already have a swarm, read "Upgrading" below first, and that of 0.2.3 too if you come from an older version.

### Added

- When the day's token budget is spent, `ekip teams` says which roles wait for it and how to raise it, and the screen says what each held wake was for. When permitted, the screen quotes the latest post behind a held wake. In `ekip budget`, `used_with_open_sessions` adds the latest available estimates for open sessions. Use the same --budget-basis as up or serve: ekip says so when they differ, and when the node that runs is an earlier build that does not say what it counts. `ekip teams --json` gains `budget_spent` for a team and `held_by_budget` for a role.
- `ekip teams` shows what each team and each role used since the team was last added, with the helpers they started, finished ones too, as the harnesses reported it. Sessions that are still open or reported nothing are counted apart. `--json` gains `tokens` and `open_sessions`. It is a report, not a bill and not a limit.

### Changed

- The debate pages now ask both sides to argue before conceding, and the side that gives way to name the point that decided it. The second side used to be free to agree in its first answer.

### Security

- Undo used to restore all bodies or limits from a snapshot, which could reopen a body you had since sealed. It now compares each changed body and each changed limit with its values before and after the request. If any matches neither, the adapter names it and restores none of the settings. A later request can block restoration even if it repeated the same value. A manual edit back to the same value can go undetected.
- Earlier versions could publish local commits when a branch or tag shadowed the remote branch name. A push to a pull request (`pr_push`) started from the short name `origin/<branch>`, so a local branch or tag you had called that was taken instead, and your unpushed commits on it went to the remote with the push. The branch is now fetched first and read by its full name, and the push fails when it cannot be.
- The GitHub connector checks that the remote branch still points to its last recorded commit before pushing an update or undo. If the branch has moved or disappeared, the connector refuses to update it. A new pull request requires an unused remote branch name. If Git rejects a push because the branch changed during publication, fetch the branch again to see where it is.
- The GitHub connector works on the repository you gave it whatever `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` or `GIT_COMMON_DIR` say. Started from a git hook, or with one of them set, a push could send files or commits of your checkout, or change its branch or its index. The adapter now passes none of the five to any connector.
- A settings request to add a body no longer replaces one you have. Asked for under a name that was taken, it put a new body in its place: the turns or token cap you had set was gone, and the body could read the extra folders you had given another one. Such a request is now refused and says the name is taken.
- A body added by a settings request no longer gets folders you gave another body. It took the extra read folders, and the project folder, of your first worker body by name, or of the orchestrator, and the request you approved did not say so. It now reads what its harness needs, and the swarm's own folder when that body has it as its project. To let it read more, use `ekip body`.

### Fixed

- When a failed session leaves a harness message, `ekip teams` can show an excerpt after the terminal closes. Signed-out sessions omit that detail. Before keeping or showing the excerpt, ekip tries to remove credentials it handed to the session, text after labels such as `password=`, `token:` or `Bearer`, and other text that resembles a credential. It can miss secrets and remove ordinary words. See Known issues. The excerpt can hide long identifiers, including commit IDs and hashes, and paths that contain them.
- An agent whose session was cut off because ekip stopped or crashed is woken again by `ekip up`, with nobody typing `ekip wake`. This closes the known issue of 0.2.3 about a team's role. What to know:
  - It is a fresh attempt, not the old process going on. An agent that runs on a harness is told that it was cut off, given the ids of up to 20 of its most recent non-kernel events per listed interruption, and told to do only what is missing. What it was shown is built again within today's limits and permissions, so it can differ.
  - Scripts and plain commands run again without that warning, and can repeat what they did outside ekip. Write them so that a second run does no harm.
  - It waits its turn and the day's budget like any other wake. A stopped team stays stopped. An agent cut off three times in a row waits for you. At startup, ekip reports live agents with local keys whose latest session was lost and is due for another attempt or needs your help. Earlier losses are reported only on first upgrade. This notice comes before budget checks and does not mean a session opened.
  - Automatic retries begin when a 0.2.4 node first starts serving this swarm on this state folder. Earlier interruptions wait for you. If you go back to 0.2.3 and return, what was cut off in between is woken again.
  - A session that finishes just as ekip stops can still be taken as cut off, and be woken once more.
  - An agent waiting for another attempt counts toward the active-agent limit only if it still has a live subscription. If another agent takes its place, the count can exceed the limit when it wakes.
- In a new swarm made for a team, the orchestrator and tidy agent skip their introductory sessions. Mention either in #main to start it. Those sessions used about 180,000 tokens each before the team had done anything.
- A team whose script runs on Python, such as `quality`, says that no Python is declared before a swarm is made or a harness is opened, and gives the commands that declare it.
- On systems without sealing, a request to spawn a script agent now fails immediately and tells the caller to do the work itself. The starter's page there no longer offers script agents.
- The help of `ekip share` and what guests are told no longer promise that `#patches` is gated: checks run there only if the host configured a gate.
- An agent is no longer lost when the index is rebuilt. It could vanish, with its journal, when the key that started it had first been proposed as a sealed agent, was given the right to start agents, and only then was named a person.
- Approving a pull request no longer moves a branch you already have. When the request named a local branch that was never pushed, the branch jumped to the new pull request, and your commits on it were left on no branch. Such a request is now refused. A push to a pull request ekip opened also leaves your local branch, and any commit you added to it, where it was.
- When ekip rejects a settings request during validation or the log refuses a spending change, the daily budget and dollar ceiling stay as they were. Previously an earlier change could survive a later refusal, for example when a positive ceiling rounded to zero millionths of a dollar or a budget exceeded the log's range.

### Upgrading

- Stop serving on all nodes and upgrade them together. The first open rebuilds the index. A previously lost agent may reappear with its work and grants and may wake and spend when service resumes. Check `ekip map` first and undo unwanted spawns with `ekip undo`. A 0.2.3 node can lose the agent again on rebuild.
- For a new `pr_open`, choose a local branch name that is free even ignoring case. After `pr_push`, your local branch stays put. Fetch and inspect the remote branch before integrating it, especially if you have local commits. Update any separately copied `gh_pr.py` and check which copy your node runs. Before approving `pr_open`, inspect the connector's `--base`, which defaults to local HEAD. Its unpushed history goes to the remote with the diff. Choose a commit you intend to publish. Review earlier remote history for unintended files and commits.
- The connector takes no `pr_push`, and no undo of one, on a pull request it opened before the upgrade: it has no record of the last commit it put there. Finish such a pull request by hand, or open another. The same goes for one that someone else pushed to, until the branch is back at the connector's commit. A `pr_push` refused this way is asked for again as a new request. An undo cannot be retried, so check the branch before you undo a push. Keep the connector's `gh_pr_state.json` with the node that opened the pull requests. If it is lost, damaged or restored from an old backup, inspect the remote history and finish affected pull requests by hand. After a connection failure, check whether the commit landed before asking again.
- Undo overlapping body and limit changes newest first. Wait for each to show as reverted in `ekip holds --json` before continuing. If you see `revert_failed`, stop. You cannot retry that undo, and it can block earlier restores. Undoing a newer request can bring back the value you failed to undo. Set the desired values explicitly. To restore an unset limit or remove an added body, stop serving, back up the node's state and restore only the affected entry in `limits.json` or `bodies.json` from the corresponding pre-request backup in `config-backups`. Preserve later edits. For requests applied before the upgrade, any difference in a saved map blocks restoration, as does a still-standing 0.2.4 request naming any entry in that map. Budget-only and ceiling-only undo work as before.
- Upgrading does not repair previously replaced bodies. Check caps and read folders with `ekip body <name>` for every body added or replaced through settings. Check the project as well as extra read folders. Reconfigure affected bodies with only the access you intend and inspect them again. Changing the harness through settings can preserve inherited access.

### Known issues

- Pull requests that the GitHub connector opened before the upgrade take no more pushes from it, and no undo of a push. Finish them by hand, or open others. See "Upgrading" above.
- If retries reach the GitHub connector out of order, it can publish a commit twice: when it stops after a push landed and before it noted that, and another push to the same branch goes first, the retry of the first is pushed again. We saw this only by calling the connector directly, not through `ekip adapter`, which sends actions in order. After a failed push, look at the branch before you ask again.
- The cleaning of a failed session's message is not complete. A credential that ekip handed to the session is looked for as it was written and in some common JSON forms, not in URL encoding, base64 or uppercase Unicode escapes. Do not rely on it finding JSON member names, booleans, null, values inside a string containing JSON, or parts of broken JSON. One that ekip did not hand over can stay when it is short and no credential's name stands before it on its line, when it follows a name in a sentence with no sign ("the token rosebud was refused"), when it goes on over lines that are not indented, or when it is encoded or split. Read a message before you share it.
- The same cleaning takes out honest words. A line that names a token loses what follows the sign, so "max tokens: 200000 is over the limit" keeps only "max tokens:". A very short stored secret can remove ordinary words wherever they hold it.
- In the plain recovery sentence, a space that an agent created cannot be selected by name. Use its ID in agent tools and `/recovery`, or `ekip recovery --in <name>`.
- The plain interactive terminal has no slash commands: `/config` typed there is sent as a chat message. Use it in the cockpit.
- A sealed body is accepted for a role without being probed. If a harness refuses after work starts, the role stays on it and is not moved to another. Check `ekip teams` for the last failure.
- If a session ended at a limit and its role says "a word from you", raising the budget alone does not wake it. Use `ekip wake`.
- The daily token budget is not a hard cap: a session that is open goes on, and a wake you cause yourself can still spend tokens. Once it is spent, ekip blocks automatic model sessions, including one that would report the outcome in `#main`. Zero-token scripts can still run. `ekip teams` shows what each role waits for, not the verdict: for `build`, look for a post tagged `verdict` in `build.desk`.
- Each of the eight teams has run with real models once or twice, on one machine, with ekip 0.2.3 or a build shortly before it. With this version `debate` and `reviewer` ran once more, on the same machine: the debate went three rounds, a spent budget named the role that waited and the work went on when it was raised, and a reviewer cut off by a killed node was woken by `ekip up` and finished. The other six teams have had offline checks only with this version. So has a team with a single harness signed in.
- The lead of a `fanout` team is woken by the number of reports, so a helper that reports twice can wake it before another is done. It checks that each piece has a report, and starts its answer with "Incomplete:" when one is missing.
- On Linux, a team that needs Python (`quality`) is refused until you declare the Python that came with the system: run `ekip up --make`, then `ekip interpreter python /usr/bin/python3`, and add it again. `hillclimb` has no scoreboard there, since script agents run sealed and sealing needs macOS: its lead is asked to keep the score.
- The programs for Intel Macs and for Linux are tried under Rosetta and in Docker only, not on such machines.
- A record dated ahead can make ekip read all of the swarm's files again on writes that fall before it, so those writes are slower, most of all in a large swarm. Local writes normally catch up with an accepted record once it is within five minutes. A new space or a promotion that ekip refused, from a writer who may make them, can slow writes right up to its own time. A timer takes no permission, so a writer who holds none can cause it, as can a machine whose clock is wrong. Nothing is lost, and the timer itself grants no permission. But what refers to it, and what the same writer does next, is counted as after it, so an older change of a limit can win over a newer one. If writes turn slow, check the clocks of the machines that write, then `ekip budget`, `ekip ceiling` and `ekip holds`.
- If a node stops or crashes between writing a shared room post and saving its cursor, that post can be delivered twice when the bridge starts again.
- In an outbox that is also gated, how long an action is held is decided before the gate's check has run. Do not rely on a gate to stop an action from leaving: hold that kind for approval.
- The page of `ekip surface` asks for its cookie to answer, undo or loosen, and not to read. Any program or person with an account on the same machine can read the cards of held actions while it runs. Keep private drafts off a shared machine.

## [0.2.3] - 2026-12-28

Format: 4 (opens 2, 3, 4).

Teams: ask for a known shape of multi-agent work by name, and it runs. Try `ekip team add reviewer "look at my change"` in a project with a change you have not committed. If you already have a swarm, read "Upgrading" below first.

### Added

- `ekip team add <name or folder> [words]` adds a team to a swarm while it runs, with its own agents and spaces, and starts a swarm when there is none. `ekip up --team` starts with one. The words may be a page long. A folder with one page of words is a team of one lead.
- Eight teams come with ekip. [How teams work](docs/teams.md), and how to write your own.
  - `reviewer`: a builder and a cold reviewer, on another harness when you have one.
  - `build`: a coordinator, an implementer, a verifier and a reviewer, spread over the harnesses you have.
  - `quality`: the quality playbook as a team, with no launcher.
  - `hillclimb`: the hill-climbing mode as a team.
  - `fanout`: a lead splits a job into independent pieces, a helper does each at the same time, and one answer comes from the reports, marked incomplete if pieces are missing after an hour or a duplicate report.
  - `mesh`: three specialists with no lead, who ask each other directly, seek agreement, and put a remaining disagreement to you after three proposals.
  - `debate`: two debaters on opposite sides of a question, three rounds at most, then a conclusion or a choice for you.
  - `content`: a writer drafts from the project's own material, an editor sends it back or passes it, and the finished piece comes in `#main`. It publishes nothing.
- `ekip teams` (`--json`) shows each team's roles, what each runs on, and what each is doing or waiting for, in words. A role whose last session failed is shown as failed, with why. It says so when two roles share a model, and when a reviewer runs on the builder's own.
- `--with reviewer=codex` chooses what a role runs on. When its body is not ready, is signed out, or does not take the model (one you named, or the default), the role runs on another, the one the fewest other roles of the team are on, and ekip says so on screen and in `#main`. When no harness is ready nothing is added, and no swarm is left behind. Sealed bodies are not asked.
- `ekip team stop <name>` ends a team's agents, all they started, its schedules and its watches, and keeps what it wrote. Adding it again picks up from there. Leave names like `reviewer.*` and labels like `reviewer-*` to the team: a person who gives an agent both and posts a team addition naming it can replace the team that `ekip teams` and `ekip team stop` see. Undo that post to restore the listing.
- `ekip team export <name> <folder>` writes a team, running or stopped, as a folder of its own: its pages, its scripts, and a config with what each role was asked to run on. Each role has the permissions the team was added with. What you added since is left out, and it says so. Adding that folder, here or in another project, gives the same team.
- A starter folder can watch a command: `watches` takes a script of the folder, with an interpreter this node has and how often to run it.
- An agent in a starter folder can say what it waits for, before its first session too (`wakes_on`), that it only reads the project (`writes: false`), and that it leads (`lead: true`).

### Changed

- The error for a machine with no harness says how to install one, sign in and try again.
- When a swarm was written by a newer ekip than yours, the refusal now says to install the latest release, and how.

### Security

- A record that makes a script agent, written into the log around ekip, is refused unless it shows that its writer could read the script. For swarms started with this version.
- A permission an agent passes on after reading outside content now gives nothing. `ekip holds` lists it with the `ekip grant` command that gives exactly the same, if you want it given: your own grant is what counts. Where no command can (a grant that allows no body, or one limited to sealed agents), it says so and what to do instead. An agent spawned in such a session still gets its permissions, and starts tainted as before. This holds for permissions already passed on this way in an existing swarm too.

### Fixed

- `ekip undo` of a first dollar ceiling, set through a `configure` request, takes it away again. It used to say it was undone and leave the ceiling. In a swarm started before 0.2.3 the ceiling cannot be taken away: that undo now fails, says so, and leaves everything else the request changed as it is.
- `ekip undo` of an older change to the budget or the dollar ceiling leaves a newer one in place. It used to put the old value back over it. (A change made by an older build is still undone the old way.)
- The day's budget, and anything else decided by the last record written, no longer changes when the index is rebuilt after a line that was not allowed, dated ahead, was named by one that was. The first open with this version can change it once more: see "Upgrading" below.
- An agent whose wakes keep failing before the model does anything (its harness is signed out, its model name is wrong) stops after 13 in a row, about 24 minutes, and waits for you. The cockpit says so, and `ekip schedules` and `inspect` show `needs_review`. Wake it with `ekip wake` once the cause is put right. Only ordinary failures count: when the provider says when to try again, the agent waits until then, an hour at most, and tries again, however often that happens. This closes the first known issue of 0.2.2.
- An agent that waits for you after its model refused is no longer opened again by a message it was already shown.
- `ekip grant space --pass` lets the receiver pass the right on. It used to drop `--pass` without a word.
- The two-tier recipe agents are given says what its grants do, and to give a new sub-lead its permissions when it is spawned.
- A starter folder applied to a running swarm appears all at once. Its first agents could wake before its last agents and its watches were there.
- A starter folder that is refused leaves nothing behind. A folder to watch that was too large was found only after the watches before it had been added, and on a new swarm after the swarm was made. This closes the second known issue of 0.2.2.
- Watches added at the same moment by two commands are all kept. One could be lost.
- The hill-climbing scoreboard counts only the attempts made for its goal. A second goal in the same project was stopped at once by the best score of the first.
- The quality playbook keeps offering a confirmed defect until it is fixed or refuted. It used to drop one when a later run of the same path said "holds", when a second defect was confirmed in the same cell, or when its author used its id again.

### Upgrading

**Check your limits after upgrading.** This version reads the files of a swarm in the order a running node always used. An index built again by an older version could use another. So the first time you open an existing swarm, its daily budget, its dollar ceiling or a permission can differ from what you saw before, and a limit can be higher. Run `ekip budget` and `ekip ceiling` after upgrading, and set them again if they are not what you want. Check permissions too before you let the swarm go on: `ekip holds` lists the grants that now wait for you.

**A new on-disk format in a patch release, as an exception.** Two of the fixes above change what the log may say: a record that takes a dollar ceiling away, and what a script agent's record must name. An older ekip does not know them, so the format number moves. The rule in `docs/releasing.md` would make that 0.3.0. The owner chose to ship them now, in 0.2.3, and not hold two fixes back for a minor version. A swarm you already have still opens, and stays in its format. A swarm started with this version needs ekip 0.2.3 or later: 0.2.2 and older refuse to open it and say "this swarm is written in format 4, and this build reads formats 2 and 3".

### Known issues

- A record dated ahead can make ekip read all of the swarm's files again on writes that fall before it, so those writes are slower, most of all in a large swarm. Local writes normally catch up with an accepted record once it is within five minutes. A new space or a promotion that ekip refused, from a writer who may make them, can slow writes right up to its own time. A timer takes no permission, so a writer who holds none can cause it, as can a machine whose clock is wrong. Nothing is lost, and the timer itself grants no permission. But what refers to it, and what the same writer does next, is counted as after it, so an older change of a limit can win over a newer one. If writes turn slow, check the clocks of the machines that write, then `ekip budget`, `ekip ceiling` and `ekip holds`.
- If a node stops or crashes between writing a shared room post and saving its cursor, that post can be delivered twice when the bridge starts again.
- In an outbox that is also gated, how long an action is held is decided before the gate's check has run. Do not rely on a gate to stop an action from leaving: hold that kind for approval.
- The page of `ekip surface` asks for its cookie to answer, undo or loosen, and not to read. Any program or person with an account on the same machine can read the cards of held actions while it runs. Keep private drafts off a shared machine.
- The lead of a `fanout` team is woken by the number of reports, so a helper that reports twice can wake it before another is done. It checks that each piece has a report, and starts its answer with "Incomplete:" when one is missing.
- (Fixed after 0.2.3, see above.) In 0.2.3, a team's role that was cut off when ekip stopped is not started again by `ekip up` alone. Check `ekip teams`: if the role is still waiting for a brief it already received, wake it with a reminder, `ekip wake <team>.<role> "..." --in main --as <you>`. Its commits are kept on its branch.
- The daily token budget is not a hard cap. Once it is spent, ekip blocks automatic model sessions, including one that would report the outcome in `#main`. A wake you cause yourself can still spend tokens. Zero-token scripts can still run. `ekip teams` shows what each role waits for, not the verdict: for `build`, look for a post tagged `verdict` in `build.desk`.
- We tried `reviewer` and `build` with real models, on one machine. `build` needed a wake by hand after an interruption, and its final verdict stayed in the team's space when the budget ran out. `hillclimb`, `content`, `quality`, `fanout`, `mesh` and `debate` have had offline checks only.
- When a harness accepts a model as the team is added and refuses it at work, `ekip teams` shows the role as failed, and the exact reason only in the terminal where ekip runs.
- On Linux, a team that needs Python (`quality`) is refused when Python came with the system. Run `ekip up --make`, then `ekip interpreter python /usr/bin/python3`, and add it again. `hillclimb` has no scoreboard there, since script agents run sealed and sealing needs macOS: its lead keeps the score. Do not run it in a swarm that has a Python set, whether you declared it or ekip found one, or it will wait for a scoreboard that cannot run.

## [0.2.2] - 2026-12-24

Format: 3 (opens 2, 3).

### Added

- In `#main`, say “Pause recovery” or “For recovery, prefer Codex over Claude and use two workers”. Ekip applies recognized instructions locally as one edit. The CLI accepts the same instructions with `ekip recovery --in work --say`.
- Any starter can [steer recovery live](docs/recovery.md#steer-a-running-swarm). Coordinators keep their own defaults across restarts. A person's `/recovery` overrides win field by field. New assignments check pauses, attempt limits and cooldowns before committing.
- [Worker recovery](docs/recovery.md) exposes structured wake outcomes in inspect and Pulse. A scheduler can hand off an unused assignment after a confirmed upstream outage, preserving the checkpoint and rejecting duplicate or stale transfers. Explicit refusals stop reassignment.
- An agent whose model refused before it did anything now waits for a person instead of asking again. A rate limit's retry time is kept, for an hour at most.

### Security

- **The model proxy refuses a call whose body it cannot check** (compressed, not a JSON object, or naming a member twice). It used to pass such a call to the provider with the credential on it, past the checks on uncounted work and with too little held against the day's ceiling.
- **A guest's agents can no longer post to the host.** `ekip join` now sends on only what a person writes in the guest's `#patches`, as `ekip share` already did in the other direction. A patch an agent writes there stays with the guest until a person posts it.
- A guest can no longer claim an invite with the shared room's own host key.
- A longer credential no longer leaves its tail in what a session leaves behind when a shorter credential begins the same way.
- Installing an ACP Registry agent from npm refuses a package that is not pinned to an exact version (a scope with no version, a tag, a range) before anything is installed.

### Fixed

- A model call still being read when its session ends is turned away, and not sent to the provider after the end.
- An action a person undoes after it was released, but before the adapter ran it, is no longer run outside: the adapter records it as failed.
- A guest patch bridged into a gated `#patches` space is now checked by the gate. It used to be refused every time, for the tags the bridge put on it. In a gated space the patch therefore no longer carries the guest's name as a tag.
- A guest is told a patch was admitted when a person admits it after the check refused it.
- A share room no longer loses a guest patch to a failed write on the host, and no longer delivers a task or patch twice after a pass that failed midway.
- A worktree left by a node that stopped is cleaned up in a repository with a separate git folder when `safe.bareRepository` is `explicit`.
- The meter no longer overflows on extreme counts, prices or times. A model with no price is never charged less than a priced one, and an answer whose usage names no count is charged what was held, not nothing.

### Known issues

- A model wake that fails before it does anything is still retried with no upper bound unless the model refused it. An agent whose harness is signed out, or whose model name is wrong, reopens every five minutes until you sign in, fix the body or stop its schedule (`ekip subscribe --stop <id> --as <person>`; `ekip schedules` lists the ids).
- A starter folder that watches a folder of more than 10,000 files stops partway through `ekip up --starter <dir>`, after its spaces, items and budget are written, and stops the same way when run again. Point the watch at a smaller folder.
- If a node stops or crashes between writing a shared room post and saving its cursor, that post can be delivered twice when the bridge starts again.

## [0.2.1] - 2026-12-21

**A changed limit.** `--max-agents` now counts only agents that can still wake (waiting, running or armed). A swarm may therefore create more agents over time than the number you gave; `--max-sessions` and the daily budget still bound what runs and what is spent. Nothing else needs a change on your side. The node writes format 3 and reads formats 2 and 3.

### Added

- The [quality factory example](examples/quality/README.md) provides a zero-token script steward with revision-pinned obligations, kernel-signed validation & gated repro-hash checks, a pull-on-demand persona prompt library, living saved states, and a local disposable-node trial (`examples/quality/trial.py`).
- `ekip watch --in <space> [--every <ms>] [--cwd <dir>] [--timeout <ms>] -- <program> [args...]` watches a command (named by full path, run unsealed asynchronously in its own process group) on a schedule, keeping baselines in `cmd_watched.json` across restarts. The first successful run emits one `outside` event tagged `cmd`, `initial` (so an already-failing check is never silently swallowed); thereafter it emits one `outside` event tagged `cmd` (and `offline` across restarts, or `cmd`/`gap` on error/timeout) only when the command's exit code or output changes—costing zero tokens and zero sessions while unchanged. Remove any folder or command watch with `ekip watch --stop <id-or-folder>`.
- `ekip schedules` now reports each live repeating subscription's agent label, last fire time, last close outcome (`ended`, `failed`, `capped`, `lost`, or `open`), overdue duration (with a 5 s grace margin), and attention status—and flags any standing agent that stopped its own repeating schedule and ended unarmed (`stopped: true`), while excluding undone agents. Supports `--table` for a human-readable summary, and surfaces the same fields in Pulse JSON, `inspect` (`scope: "schedules"`), and the `ekip up` TUI via `/owed` (or `/schedules`) plus a top-strip `▲ N owed` alert badge.
- `ekip up --starter <dir>` now accepts a declarative starter folder containing `starter.json` (spaces including gated spaces, items, project-relative folder watches, lower-only budget and node limits printed explicitly, and standing model or sealed script agents with `{space_id:<name>}` and `{item_id:<file>}` template expansion), applied additively on resume without overwriting user edits while preserving single-file `--starter <file.md>` support. An item may not carry an action tag (`do:<kind>`): a starter folder cannot ask the node to act.

### Changed

- `--max-agents` now counts agents that can wake on their own (pending, live, or armed) in a single SQL query rather than finished unarmed agents, so ephemeral pods recycle slots while `max_running` and the token budget continue to bound concurrency and spend.
- The default Antigravity body now runs `gemini-4-neon` at effort high. It ran `gemini-3.6-flash` before, so a session on it costs more.
- In `inspect`, a row of `schedules` can now have `"agent": null` (a schedule held by a person) and can be marked `stopped`.

### Fixed

- `tidy-watch` now deduplicates alerts by stable problem keys instead of display text (so incrementing `recent_failures` counts no longer spam `#main` on every retry) and ignores stale stuck-gate or failure flags on finished unarmed agents.
- A model wake that fails before starting a turn, calling a tool, or writing any event (e.g. a transient TLS or API transport error) no longer spends a one-shot subscription or leaves the agent unarmed; the node holds it back with exponential backoff and retries.
- Zero-token script bodies are no longer blocked or ended by the daily token budget (they remain bounded by `scripts/day` and `SCRIPT_MS`), while new model sessions now count tokens already spent by running sessions against the daily budget.
- ACP turn counting now starts a new turn after a `tool_call` announced already `completed` or `failed` in a single message.
- An external connector that prints several lines, or more than 256 bytes, on success no longer leaves its action Going and carried out again: the first line (up to 256 bytes) is kept as what the outside called it.
- An adapter now carries out released actions in the order of their go records in the log, not in hash order, so two `configure` actions on one setting end with the later value.
- A `configure` batch refused at a later step no longer leaves an earlier budget or ceiling change applied: every step is checked before any is written.
- The MCP `undo` tool now accepts either an agent's spawn record (`journal`) id or its public key (`agent`, as returned by `spawn`), while preserving the rule that an agent may undo only spawns it created itself.
- A standing agent that once replaced its own repeating schedule is no longer flagged `stopped` in `ekip schedules` (and Pulse, `inspect`, `/owed`) after a person stops its newer schedule: only the most recent stop decides.
- A watched command that writes more than 4 MiB of output is no longer killed by `SIGPIPE`: the extra output is discarded, the event is marked `truncated`, and the command's real exit code is recorded.
- Re-running `ekip up --starter <dir>` on an unchanged swarm no longer warns that the orchestrator's or a standing agent's seed changed when the seeds use `{bodies}`, `{scoreboard}`, `{hillclimb}` or another documented placeholder, and an agent added on resume gets those placeholders filled instead of left as written: the start now keeps the values it used in `<state>/starter-fill.json`.
- A starter agent's `seed_json` stays valid JSON when a placeholder expands to text with quotes, backslashes or newlines (such as a project path with a `"` or a `{bodies}` list of two or more harnesses): placeholders are now expanded inside each string value before the seed is serialized.
- `ekip up --starter <dir>` on an existing swarm that lacks a built-in space the starter folder uses (`main`, `work` or `config`, e.g. one made with `ekip init`) now stops with a plain error before changing anything, instead of crashing partway through.
- Re-running `ekip up --starter <dir>` with an unchanged item file no longer emits a duplicate of it once that item has 50 or more earlier versions in the log.
- `ekip up --starter <dir>` now refuses a starter whose orchestrator seed grows past 4096 bytes through `{space_id:main}`, `{space_id:work}` or `{space_id:config}` before it writes anything, instead of failing halfway and leaving a half-made `.ekip` folder behind.
- An adapter's failed action whose error is long and not plain ASCII is now recorded Failed and not run again: the error is cut to 1024 bytes on a character boundary, not to 1024 characters, which the log refused.
- `ekip body <name> --check` now respects the body's resolved habitat via `assumed_habitat` (checking open bodies open instead of forcing `--sealed`).
- ACP model selection now splits CLI-style combined `<model>-<effort>` names (such as `gemini-4-neon-high`) when the harness offers the base model and effort separately via `configOptions`.
- A guest can no longer claim an invite with a public key another guest already holds, which let them take over that guest's name on bridged patches.
- Usage metering saturates token totals instead of overflowing when provider counts exceed `u64`.
- On macOS a sealed habitat now holds the swarm's and the node's folders by the name the sandbox matches, even when they were given under `/System/Volumes/Data`. A readable root that holds one of them is refused, and the deny rule works. `ekip seal` also shows the profile a session would get before the habitats folder exists under a linked path such as `/tmp`.
- When a file in a habitat cannot be removed, for example because a body locked its folder, the node now reports an error. It used to report that nothing was there, so a reverted write looked done while the file stayed.
- Format 2 swarms now refuse format-3 Step 6d agent self-child undo and space-maker `via` space grants on both write and replay.
- A teammate guest posting through the room's MCP or REST endpoint now gets the full `max_posts_per_hour`; each post used to be counted twice, once when written and again when bridged into the host, so the guest got half. The note sent with a patch now counts once, when it is written.
- A guest's `room_status` now reports `blob_missing` for a patch the host gave up on because its blob never arrived. It used to report `queued` for it forever.
- A guest running `ekip join` keeps syncing when a co-guest's note in the room names a blob the host does not have. Every sync used to fail on it, so the guest's own patches stopped reaching the host. The note is now waited for up to a minute, like on the host side, then skipped.

### Known issues

- A model wake that fails before it does anything is retried with no upper bound. An agent whose harness is signed out, or whose model name is wrong, reopens every five minutes until you sign in, fix the body or stop its schedule (`ekip subscribe --stop <id> --as <person>`; `ekip schedules` lists the ids).
- A starter folder that watches a folder of more than 10,000 files stops partway through `ekip up --starter <dir>`, after its spaces, items and budget are written, and stops the same way when run again. Point the watch at a smaller folder.

## [0.2.0] - 2026-12-17

**Migration for health checks.** In the harnesses response from `inspect`, `logged_in` now accepts `null` for unknown status. In Python, test `h.get("logged_in") is False` before warning and show `login` and `fix` for context. A saved credential alone does not prove it still works. The node writes format 3 and reads formats 2 and 3.

### Added

- Press Ctrl+L in `ekip up` to see Pulse. Explore agents, contact patterns and event metadata. Press Esc to return to your draft. History loads only while the view is open, in pages of up to 500 rows per space and 2,000 across a poll. An undo can trigger a reload.
- The [persistent factory example](examples/factory/README.md) includes a local trial, a script steward and a stand-in worker. Repeat subscriptions survive interrupted sessions. Status keeps routine steward wakes in history without flagging them as rejected instructions. Restarts ask the steward to check for unfinished work. Only dispatched work gets a deadline. A retry checks evidence again while preserving any existing effect.
- The experimental `--peer-notices` flag on `ekip up` and `ekip serve` lets a running agent see clean mentions on its next ekip tool reply. Up to four previews per call and 16 per session. It is hidden from help and off by default. The default session prompt is unchanged. See [peer mentions](docs/peer-mentions.md) for the replay and its limits.

### Changed

- Watches persist their baseline across restarts and mark changes observed on return as `offline`. Inaccessible paths keep their last known state while readable siblings continue reporting. A gap marks incomplete coverage. New watches above 10,000 files require a smaller folder. Existing watches above that limit continue checking known paths. A watch upgraded without a saved list starts with the first 10,000 files it sees. On recovery, it silently records previously unseen files because their creation times are unknown.
- Quitting requests cancellation from active harnesses together and waits up to two seconds for final usage reports. Interrupted sessions still count as lost and missing reports still count against the budget.
- Open harnesses with no known login failure can now show unknown sign-in status. See [accounts and sealed sessions](docs/accounts.md).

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
