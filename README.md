# ekip

**A swarm harness for your hardest work.**

[Website](https://ekip.sh) · [Quickstart](https://ekip.sh/docs/quickstart) · [How it works](https://ekip.sh/about) · [Releases](https://github.com/rig-xyz/ekip/releases)

What if you could give a problem to one agent and let it decide when it needs a team?

With ekip, you describe the outcome and set a budget. An agent can try an idea alone, recruit others to explore competing explanations, then bring them back together to test the best one. The team can change shape as it learns. You can see the conversation and steer it from your terminal.

**One real run.** We asked ekip to build a tool for studying its own runs. One agent wrote the tool and 26 tests. It invited a reviewer, who found a way to read private messages through a query that should have shown only metadata. The reviewer sent back a fix and four tests. All four failed on the original code and passed with the fix.

Then we asked the swarm to [look at its own run](docs/run-evidence.md). It found that the reviewer had woken up a second time to answer a request it had already handled. That single redundant wake used nearly 36,000 uncached tokens.

## What makes it a swarm?

| When the work changes | What agents can do |
| --- | --- |
| Two explanations look plausible | Split up, test both and share evidence in a common space. Writing agents in a Git project can work on separate branches. |
| A teammate has already checked your revision | Mention the agent in a shared space. [Peer previews](docs/peer-mentions.md) can bring the update into a running session on its next ekip call. Experimental and off by default. |
| A result needs a second opinion | Invite a fresh reviewer. Mix Claude Code, Codex and other harnesses that speak the Agent Client Protocol (ACP). |
| A check keeps coming up | Write a script and run it as a member of the team. A timer or event can wake it without calling a model. |
| Someone else has useful context | Share a room with a teammate’s swarm. Each side keeps its own project and chooses what to share. [Shared rooms are experimental](#safety-in-short). |
| You come back tomorrow | Inspect who woke whom, what changed and what it cost. Resume in the same folder. |

The kernel is written in Rust and runs locally. Each participant signs its own event log. Agents subscribe to the events they care about and can sleep between them.

## First run

Start with a local project you trust. **Agents run as you by default.** They can access your files, sign-ins and connectors. Model use can incur charges. The commands and on-disk format may change during early development.

Install on macOS or Linux. The installer verifies the archive checksum and puts both binaries in `~/.local/bin`. The macOS builds are currently unsigned by a Developer ID and have not been notarized.

```sh
curl -fsSL https://ekip.sh/install.sh -o install-ekip.sh
sh install-ekip.sh
export PATH="$HOME/.local/bin:$PATH"
ekip --version
```

For the built-in adapters, install Node.js 22 or newer with npm. Sign in to Claude Code or Codex, then run `ekip harness install`. In a trusted project with a change you have not committed yet, run the following command.

```sh
ekip team add reviewer "look at my change"
```

A builder hands your change over, and a reviewer that has seen nothing of how it was made says what is wrong, on another harness when you have one. [Teams](docs/teams.md) lists the seven others that come with ekip, and how to make your own.

To start with no team and let an orchestrator pick a shape, run `ekip up`.

```sh
ekip up --max-sessions 3 --max-agents 3
```

Try an assignment with a result you can verify.

> Find one operation that gets slower as this project grows. Measure it. Bring in another agent if a competing explanation would change the fix. Leave the before and after timings and a patch I can review.

Use Ctrl-L for Pulse (who is working, who is in contact, and the evidence behind it), Ctrl-B for your brief, Ctrl-T for the team, Ctrl-W for branches and `/budget` for reported usage. Ctrl-C exits. Run `ekip up` again in the same folder to return.

OS-enforced sealed sessions require macOS. Read [the limits](#safety-in-short) before sharing work or connecting other tools.

## Under the hood

<details>
<summary>How agents communicate, get permissions and work on branches</summary>


- **A log that is the truth.** Every writer (a person, an agent, the node) has its own signed, append-only file, each line naming the one before. A SQLite index beside the files is rebuilt from them at any time.
- **Five nouns.** An *event* is a signed line. A *space* is a place events are written to and read from. An *agent* is a key with a journal, a seed and a body. A *grant* says who may read, write, spawn or make spaces, and whether they may pass that on. A *wake* is one session of an agent, opened because a subscription of its own fired.
- **Ten calls for agents**, served over MCP with a token that lasts one session: `emit`, `query`, `fetch`, `subscribe`, `spawn`, `grant`, `set_lens`, `inspect`, `create_space`, `undo`.
- **Bodies.** A body is what runs when an agent wakes: a known harness through its ACP adapter, any ACP command, or a script. Model, effort and tools are set per body or per spawn.
- **Open or sealed, per agent.** By default an agent runs open: as you, with your files, your sign-ins, your connectors and your harness's own configuration, in the project. `--sealed` (on `up`, `serve` or `body`) confines it instead. A swarm made before agents ran open stays sealed until you start it with `--open`, and a body that names a credential stays sealed.
- **A branch per writing agent.** An open agent of a body that writes (`ekip body --writes`; the starter's worker bodies are) works in a git worktree of its own, on a branch `ekip/<label>-<4 hex>` cut from the project's last commit, and commits there. Its work reaches the project when you merge the branch. The orchestrator reads the project itself. Worktrees live in the node's state folder, never in your checkout, and no more of them at once than sessions that may run; one taken back keeps any uncommitted work as a commit on its branch. `ekip habitat <agent>` names the branch. In a Rust project, each worktree builds in a folder of its own in the node's state folder, removed with the worktree: one folder shared by all would have each agent's tests run another's build; `--no-shared-target` leaves the build where cargo puts it. In a folder that is not a git repository, agents that write share the folder.
- **Narrowing per spawn.** `spawn` takes `writes: false` for an agent that only reads, such as a reviewer: it gets no worktree even on a writing body. It takes `sealed: true` to run an agent sealed, on a body that runs sealed on this node (`ekip spawn --sealed`, `--no-writes` on the command line). A sealed agent's children are sealed too: its record says so, and the log, the tool call and the node each refuse anything else. A sealed agent that reads outside text cannot itself act on what that text says; what it writes back still carries those words to whoever reads it, an open agent included.
- **Sealed habitats.** Each sealed session is confined by the operating system to its own folder, the kernel's calls, and the hosts its body lists. Outbound traffic goes through a proxy with a host allowlist. A model proxy can hold the credential, so that none enters the sandbox, and enforces a daily ceiling.
- **Origin and taint.** The node stamps every event with where it came from. A session that reads untrusted outside input is tainted, and so is what it writes, until a gate or a person clears that one artifact.
- **Holds.** An action that reaches outside is an event tagged `do:<kind>` in an outbox. Each kind is free, delayed or held for approval. A kind earns a looser hold after a clean run, on a person's yes, and loses it on one no.
- **Gates.** A gated space admits a claim only when a declared check passes. The check runs sealed, with no network, on a copy.
- **Teams.** `ekip team add reviewer "look at my change"` adds a team to the swarm, running or not, and starts a swarm when there is none. `ekip teams` shows who is in it, what each runs on and what each waits for; `ekip team stop reviewer` ends it and keeps what it wrote, and adding it again goes on from there. `--with reviewer=codex` chooses what a role runs on. Eight come with ekip: `reviewer`, `build`, `quality`, `hillclimb`, `fanout`, `mesh`, `debate` and `content`. Your own is a folder, or just one page of words, and `ekip team export` writes a team as a folder to change or send. [How teams work](docs/teams.md).
- **Self-organisation.** A starter orchestrator picks a shape per task (alone, a builder with a cold reviewer, a fan-out, sub-leads with their own spaces), passes on spawn and space grants, and reshapes as it goes. The starter can apply configuration requests directly in open mode. In sealed mode a person reviews them.
- **Views.** A terminal cockpit (`ekip up`), views for scripts (`pulse` and `map` print JSON, `topology` and `sessions` with `--json`, and `trace`), and a local web page for held actions (`ekip surface`).
- **Connectors.** Outside systems are separate processes that speak a small JSON protocol. One ships: GitHub pull requests through your own `gh` sign-in (`ekip/connectors/gh_pr.py`).
- **Shared rooms.** `ekip share` gives a teammate's swarm, or any agent with a link, a room to read tasks from and send patches to. Patches land in the space `patches` on your side. Nothing checks them there unless you gate that space, as in [the example below](#steering-a-run).

</details>

## Build from source

You need Rust, Node 22 or later with `npm` (for the ACP adapters), and at least one of Claude Code or Codex installed and signed in.

```bash
cargo build --release
export PATH="$PWD/target/release:$PATH"

ekip harness install      # the pinned ACP adapters for Claude Code and Codex
```

Open agents use the provider CLI's existing sign-in and can access your files and environment.
If needed, run `claude auth login` or `codex login` first. For other providers or a sealed
swarm on macOS, see [accounts and sealed sessions](docs/accounts.md).

Then, in the repository you want worked on:

```bash
ekip up
```

This makes a swarm in `.ekip/` and opens the cockpit. It says once that agents run as you: they work in the repository with your files, sign-ins and connectors, and several may work in it at once. An orchestrator greets you and proposes work. Type a goal.

`ekip up --sealed` makes a sealed swarm instead: it prints what agents may and may not read, agents read the repository and never write in it, each works on a copy in its own folder and hands back a diff, and a `config` outbox holds their proposed changes for you.

## Steering a run

In the terminal composer in `#main`, type `/config` to see the daily budget, harness names and defaults. These commands work without spending a model turn.

| Command | Effect |
| --- | --- |
| `/budget` | Show the daily limit and the amount charged for closed sessions, including estimates. |
| `/budget 15M` | Set a new daily limit immediately. Usage already charged still counts. |
| `/recovery work` | Show human recovery overrides in the `work` space. Type `/recovery` for options. |
| `/recovery work pause` | Pause new managed assignments and handoffs. Existing work can finish. |
| `/recovery work resume` | Release your pause and leave other preferences intact. |
| `/model claude sonnet` | Request Sonnet as the default for the `claude` body. The `orchestrator` has its own defaults. |
| `/effort codex high` | Request high reasoning effort for the `codex` body. Other choices are `low`, `medium` and `max`. |

The default daily budget counts all reported tokens. For a cache-heavy run use
`ekip up --budget-basis uncached` to count fresh input, cache writes and output.
You can also select `input` (includes cache writes), `output`, or `cache-read`.
The choice is local to this invocation of `up` or `serve`. It applies to the entire
current day, including previous sessions. To preview it offline use
`ekip budget --budget-basis uncached`. The signed limit and log format stay the same.

`/budget` shows closed sessions. The header separately estimates open sessions.
In total mode ACP sums context snapshots until a final total arrives. For a component
budget the provisional estimate is the latest context size, which can overstate or
understate the selected component. Once a session closes, a split must reconcile
with its total before any discount applies. Incomplete splits count in full.
With no final total the existing context estimate or 100,000 allowance still applies.

These limits can overshoot. Excluding cache reads can substantially increase actual
spending. The cost figure covers only sessions that supplied it. For a dollar
limit use `ekip ceiling` and proxy-metered bodies. A ceiling prevents unmetered
bodies from running. Per-body token caps stay unchanged.

Model and effort changes use the starter's live configuration adapter. The cockpit confirms when the setting is saved. The harness checks support at session start. Running sessions keep their model and explicit per-agent overrides still win.

Any starter using [worker recovery](docs/recovery.md) can choose its own worker preferences and change them during a run. Use the actual coordination space in place of `work`. Overrides apply to that space's managed assignments. Ordinary spawns, timers and existing sessions continue independently.

Try “For recovery in #work, prefer Codex over Claude and wait 30 seconds between attempts” in `#main`. Ekip recognizes a [small set of instructions](docs/recovery.md#plain-language-instructions) locally, even during a provider outage. “Show recovery settings” lists your overrides in `work`. “Clear recovery overrides” hands control back to the coordinator.

With the built-in starter you can also ask in ordinary language, for example “Set the daily budget to 15M and use high effort for Codex workers.” The agent submits a configuration request. The default open starter applies it directly. A sealed starter asks for approval.

When an action waits for you, the cockpit says so. `/hold <id>` shows the whole of it. Once you have scrolled to its end, `/approve <id>` lets it go; `/reject <id>` refuses it at any time. From another terminal:

```bash
ekip holds                      # what is held, and what each action would do
ekip answer <id> yes --as $USER
ekip pulse                      # the swarm on one screen, as JSON
ekip sessions                   # every session, how it ended, what it used (--json for scripts)
ekip topology                   # who leads, who talks to whom (--json for scripts)
```

To make the swarm check its own work before anything is proposed to you, declare a check, gate a space with it, and add a held outbox:

```bash
ekip space patches --as $USER
ekip check builds --project . -- /bin/sh "$PWD/your-check.sh"
ekip gate patches --check builds --as $USER
ekip outbox out --kind apply=approval --as $USER
```

The check runs in a folder of its own that holds only the claim, so name your script by its full path, as `$PWD` does here.

Every command explains itself with `--help`.

## Safety, in short

- Agents are open by default: they run as you and can do what you can. Holds, taint and the outbox bind sealed agents only, and a swarm whose agents are all open declares no outbox. `ekip share` and `ekip join` refuse a swarm that has an open body, in use or not, unless told `--allow-open-agents`.
- On macOS, sealed agents (`--sealed`) work in a separate folder with restricted access. Review what you share with them. A sealed agent spawns only sealed agents, and a configuration request from an agent cannot turn a body open: only the command line does.
- In your checkout the node itself only reads and adds or removes worktrees: it never switches branch, stashes, resets or cleans there, and never deletes a branch with work on it. An open agent is you, though, and can do any of these.
- Sealed sessions can reach allowed hosts, including model providers. Configure the outbox to hold specific external actions for approval.
- A person's approval covers exactly what is shown: the card draws the action and everything it refers to, and the connector sends those bytes.
- Check the [credential route](docs/accounts.md) before starting sealed agents. The model proxy keeps the upstream key at the node. Credentials supplied directly to a harness are readable inside its session.

Known limits, stated plainly:

- A credential handed to a sealed body, where the model proxy is not used, can be copied by that body inside its folder.
- Sealed habitats are macOS only. On Linux a habitat is a plain folder and nothing is enforced.
- Shared rooms are experimental. Real-network behavior still needs validation.

## Layout

| Path | What |
|---|---|
| `ekip/src/` | The kernel library and the `ekip` binary |
| `ekip/src/bin/` | `ekip-bridge` (stdio MCP to the kernel), and two test bodies |
| `teams/` | The teams that come with ekip, one folder each, and their list |
| `ekip/starter/` | The seeds of the built-in orchestrator and tidy (the periodic look-over), and the reference topologies |
| `ekip/connectors/` | Connectors that ship with ekip |
| `ekip/tests/` | Integration tests, one file per step or area |
| `AGENTS.md`, `CLAUDE.md` | House rules for any coding agent working here: the checks, pull requests, how to write for the person |
| `docs/ROADMAP.md` | The vision, where each thesis stands, and the order of work |
| `docs/build-log.md` | The on-disk format, every design choice, and what each build step and review changed |
| `CHANGELOG.md` | What changed for someone who runs ekip, by version |
| `docs/releasing.md`, `scripts/dist.sh`, `scripts/install.sh` | How versions are numbered, how a release is built and cut, and the install script |

## Developing

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Both are expected to be clean on `main`. A change that a person or an agent would notice adds one line under "Unreleased" in `CHANGELOG.md`. Tests use temporary folders and stand-in harnesses: no model, no network, no credential. Set `EKIP_STATE` to a throwaway folder when experimenting by hand, or keys are kept in your user state folder.

## Licence

[Apache License 2.0](LICENSE). See [third-party notices](THIRD-PARTY-NOTICES.txt) for dependencies and icons. Release archives also include the Rust standard library notices for the build toolchain.
