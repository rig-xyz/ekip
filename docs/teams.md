# Teams

A team is a few AI agents with set roles that work together on your project: one makes a change, another checks it. ekip comes with eight, and you can write your own.

## Get your change reviewed

You need ekip, and Claude Code or Codex installed and signed in ([first run](../README.md#first-run)). With both, one checks the other's work. With one, both roles run on it, and ekip says that it is not an independent review.

Go to a git project you trust, with a change you have not committed yet, and type:

```bash
ekip team add reviewer "look at my change"
```

ekip starts in that terminal and stays there: leave it open. It prints who is on what, and what to type next:

```
reviewer: running
  builder      claude (sonnet) · starting: its first session
  reviewer     codex (gpt-6-luna) · waiting: a post tagged ready in reviewer.desk
```

The builder hands your change over. The reviewer, who has seen nothing of how it was made, reads it and says what is wrong. They go back and forth twice at most, and the outcome appears in that terminal, in `#main`: the place where you and the agents talk.

They read your uncommitted change in your folder, and are told not to edit it. If you have none, they read your branch when it is ahead of the main one. An agent that writes code works in a copy of its own, made from your last commit, on a branch of its own: what is uncommitted is not in that copy.

**While it runs**, open a second terminal in the same folder. If your user name is `ada`:

| Type | To |
|---|---|
| `ekip teams` | See who is doing what, what each role waits for or why it failed, and what the team has used |
| `ekip wake reviewer.builder "also handle the empty file" --in main --as ada` | Ask a role for something. What you type in the first terminal goes to ekip's own orchestrator, not to the team. In a new swarm made for a team, the orchestrator and tidy agent skip their introductory sessions. Mention either in #main to start it |
| `ekip team stop reviewer` | End the team. What was written stays, and adding it again goes on from there |

For a role that failed, `ekip teams` can quote what its harness said. The excerpt can hide long identifiers, including commit IDs and hashes, and paths that contain them.

Ctrl-C in the first terminal stops ekip itself, and `ekip up` brings it back with its teams. A role that was cut off in the middle of its work is woken again by itself, unless you stopped its team. It is a fresh attempt, not the old process going on: a role on a harness is told that it was cut off, given the ids of up to 20 of its most recent non-kernel events per listed interruption, and told to do only what is missing. Its commits are kept on its branch. A script or a plain command runs again without that warning and can repeat what it did outside ekip, so write it to stand a second run. A role that is cut off three times in a row waits for you, and so does one cut off before 0.2.4 first ran on this swarm's state folder: ekip reports older losses only on that first start. Use `ekip wake` as above. [More on this](recovery.md#after-a-stop-of-the-node). In a swarm that was not started for the team, the separate orchestrator can also say a request is missing after the team received it: check the team before you repeat it.

**To choose what a role runs on**, say so when you add the team:

```bash
ekip team add reviewer --with builder=codex --with reviewer=claude:opus
```

It is `role=harness` or `role=harness:model`, with the harness's own name for the model. `ekip harness` says which harnesses are ready on this machine, and `ekip body` which of them this swarm can use. Before adding the team, ekip probes open harnesses without sending a model prompt. It accepts a sealed body without probing it. If a harness refuses after work starts, the role stays on it. Check `ekip teams` for the last failure. If a probed one is signed out, or does not take the model, the role runs on a harness that is ready, with the default model of that harness and not the one you asked for, and ekip says which. If none is ready, nothing is added. `ekip up --team` takes `--with` too, and not `--harness`.

Agents run as you, with your files and sign-ins, and spend your tokens. All teams share one budget: `ekip budget` shows it, and `ekip budget 10M/day --as ada` sets it. A swarm that `ekip up` or `ekip team add` makes starts with 50 million a day. Four of the seven teams we ran on 29 December exhausted a 5M budget. This is what each used the one time we tried it, most of it cached reading:

| Team | Tokens | Time | The job |
|---|---|---|---|
| `reviewer` | 1.1 million | 3 minutes | Found the planted fault in a small change |
| `debate` | 1.8 million | 4 minutes | One design question |
| `content` | 2.6 million | 6 minutes | A post of 400 words |
| `mesh` | 6.7 million | 12 minutes | A design that three agreed on |
| `fanout` | 8.1 million | 16 minutes | Four documents checked against the code |
| `hillclimb` | 8.7 million | 46 minutes, including time waiting for us | Three attempts at faster tests, target not reached |
| `build` | about 9 million | not noted | One small fix, two rounds with its four roles |
| `quality` | 13.4 million, and six sessions still open | 30 minutes, then we stopped it | The first areas of ekip itself |

All but `build` were measured on 29 December 2026 with ekip 0.2.3, and include about 0.4 million for ekip's own two agents, which now wait for a mention. Your job will differ.

When the budget is spent, the team waits, and so does the session that would report the outcome in `#main`. The screen and `ekip teams` say so, and how to raise it. Automatic model sessions can resume when budget is available if nothing else blocks them. If a session ended at a limit and the role says "a word from you", raising the budget alone does not wake it. Use `ekip wake`. The budget is not a hard cap: a session that is open goes on, and a wake you cause yourself still spends tokens. Scripts, which use none, still run.

`ekip budget` shows the day: `used_with_open_sessions` adds the latest available estimates for open sessions. Use the same --budget-basis as up or serve. `ekip teams` also shows what each team used since you last added it, helpers included, as the harnesses reported it. It is a report, not a bill or a limit. A session that is open, or that reported nothing, is counted apart there, while the budget counts 100,000 tokens for one that ended without a figure.

`ekip teams` does not show the verdict of a `build`: look for a post tagged `verdict` in `build.desk`.

## Which team to pick

| Team | Pick it when | What you get |
|---|---|---|
| `reviewer` | You have a change, or want a small one made, and a second opinion on it | What the reviewer found, after two rounds at most |
| `build` | You want something built with care | A change on a branch, tested by an agent that did not write it and reviewed by another. Its roles are on Claude Code, Codex and Antigravity, and share what you have. Nothing is merged or pushed |
| `quality` | You want to know what is broken | Problems, each one repeated by a second agent. It starts by itself, within 30 seconds, and goes on until you stop it |
| `hillclimb` | You want a number to get better: a time, a size, a score | The best attempt and the score of each. It stops at the target or when nothing helps any more |
| `fanout` | The job splits into 2 to 6 parts that do not need each other | One answer, when all parts are in |
| `mesh` | The question touches the interface, the core and the tests at once | One answer that three specialists agree on |
| `debate` | You hesitate between two ways | A conclusion, or a choice between A and B, after three rounds at most |
| `content` | You need a post, an announcement or release notes | One finished text to copy, drafted from your project and passed by an editor. Nothing is published |

Not sure? Start with `reviewer`. Add any of them the same way, and say what you want:

```bash
ekip team add debate "should the queue be a file or a table?"
```

You can have several at once. `build` and `quality` need a git repository, and `quality` needs Python 3. On Linux, tell ekip where Python is before you add it: `ekip up --make`, then `ekip interpreter python /usr/bin/python3`. On Linux the scoreboard of `hillclimb` cannot run, because ekip runs such a script sealed and can seal only on macOS. The lead is asked to keep score itself. Stopping a team and adding it again gives it new agents: they read what was left in the team's spaces, and work that was given to one agent by name has to be given again. Give mesh a question when you add it. If you left it out, run `ekip wake mesh.core "your question" --in main --as ada`. A line in the first terminal goes to the orchestrator. For a second debate, stop the team first, then add it again with the new question.

## Make a team your own

Add a team, change what runs it, and write it out as a folder. If it is running already, stop it first: a running team keeps its models.

```bash
ekip team add reviewer --with reviewer=claude:opus
ekip team export reviewer ./strict-review
```

The folder holds a page of plain words for each role, a `starter.json` that says who they are, and any scripts. It holds the models you asked for, and nothing of what the agents did or said. It gives each role the permissions the team was added with. A watch, a grant or a space you added to the team afterwards is left out, and ekip says so. Edit the pages: they are the instructions, and most of what a team is. Then try yours:

```bash
ekip team add ./strict-review "look at my change"
```

Export works on a team that is running or stopped, and writes to a new folder. Read the folder before you share it: a page or a script you wrote is in it as you wrote it.

**Send it to someone.** The folder is all they need: they run `ekip team add` on it. A team can run scripts as you, so read one you were sent before you add it.

**Propose it for everyone.** Open a pull request on ekip that adds the folder to `teams/`, with a line in `teams/index.json` and one in `ekip/src/team.rs`. Ten files and 64 KB at most, which the checks on the pull request hold you to.

## Write one from nothing

**Start with one page.** Make a folder with one `.md` file in it. Say who the agent is, what to do step by step, and when to stop. Then:

```bash
ekip team add ./notes "tidy last week's notes"
```

That is a team called `notes`: one lead that follows your page, and may start helpers if the page tells it to. For many jobs that is enough.

**Add a `starter.json` when you want fixed roles.** This one has a writer, and an editor who wakes when a draft is ready. It goes in the folder beside `writer.md` and `editor.md`:

```json
{
  "spaces": [{ "name": "desk" }],
  "agents": [
    { "name": "writer", "lead": true, "seed": "writer.md",
      "read": ["main", "desk"], "write": ["main", "desk"] },
    { "name": "editor", "body": "codex", "writes": false, "seed": "editor.md",
      "wakes_on": { "space": "desk", "tags": ["draft"] },
      "read": ["main", "desk"], "write": ["desk"] }
  ]
}
```

A space is a place where agents post and read. `main` is the one you see; `desk` is the team's own. The shape comes from two things: a role wakes on a tag that another one posts, and each page says when to end. An agent that has ended costs nothing until its tag comes.

| Field of an agent | What it says |
|---|---|
| `seed` | Its page, 4,096 bytes at most. Put more in an item, below |
| `body`, `model`, `effort` | What it runs on: a harness from `ekip harness`, one of its models, and how hard it thinks |
| `lead` | It may start helpers, and your words go to it. With no lead, they go to the first role |
| `wakes_on` | The post it waits for. Without it, it starts as soon as it is added |
| `writes` | `false`: it only reads the project |
| `read`, `write` | The spaces it can use |

In a page, write `{project}` for the project's folder, `{main_id}` for the main space and `{space_id:desk}` for one of the team's. Agents need these ids to post, so give them.

**Give everyone a longer page to read** with `"items": [{ "space": "desk", "file": "guide.md" }]`, and point to it in a role's page as `{item_id:guide.md}`.

**Wake a role when a file changes** with `"watches": [{ "folder": "src", "space": "desk" }]`: each change is posted there. To watch anything else, use a script from your folder:

```json
"items": [{ "space": "desk", "file": "look.py" }],
"watches": [{ "script": { "item_file": "look.py", "interpreter": "python" }, "every_ms": 60000, "space": "desk" }]
```

It runs in the project's folder, as you, for 30 seconds at most. What it prints is posted, tagged `cmd`, when it differs from last time. To change how often it runs, stop the team and add it again. `ekip interpreter` lists what can run it.
