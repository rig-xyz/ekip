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
| `ekip teams` | See who is doing what |
| `ekip wake reviewer.builder "also handle the empty file" --in main --as ada` | Ask a role for something. What you type in the first terminal goes to ekip's own orchestrator, not to the team |
| `ekip team stop reviewer` | End the team. What was written stays, and adding it again goes on from there |

Ctrl-C in the first terminal stops ekip itself, and `ekip up` brings it back with its teams. A role that was cut off in the middle of its work is woken again by itself, unless you stopped its team. It is a fresh attempt, not the old process going on: a role on a harness is told that it was cut off, given the ids of up to 20 of its most recent non-kernel events per listed interruption, and told to do only what is missing. Its commits are kept on its branch. A script or a plain command runs again without that warning and can repeat what it did outside ekip, so write it to stand a second run. A role that is cut off three times in a row waits for you, and so does one cut off before 0.2.4 first ran on this swarm's state folder: ekip reports older losses only on that first start. Use `ekip wake` as above. [More on this](recovery.md#after-a-stop-of-the-node). The separate orchestrator can also say a request is missing after the team received it: check the team before you repeat it.

**To choose what a role runs on**, say so when you add the team:

```bash
ekip team add reviewer --with builder=codex --with reviewer=claude:opus
```

It is `role=harness` or `role=harness:model`, with the harness's own name for the model. `ekip harness` lists the harnesses you have. Before the team is added, ekip opens a session on each and sends its model nothing. If one is signed out, or does not take the model, the role runs on another that does, and ekip says which. If none does, nothing is added. A sealed body is not asked, and a harness may still refuse once work starts: `ekip teams` then shows the role as failed. `ekip up --team` takes `--with` too, and not `--harness`.

Agents run as you, with your files and sign-ins, and spend your tokens. All teams share one budget: `ekip budget` shows it, and `ekip budget 10M/day --as ada` sets it. A team that builds and runs tests uses a lot: one small fix through `build`, two rounds with its four roles, took about 9 million tokens the one time we tried it, much of it cached reading, and `reviewer` on a one-line change under 1 million. The daily token budget is not a hard cap. Once it is spent, ekip blocks automatic model sessions, including one that would report the outcome in `#main`. A wake you cause yourself can still spend tokens. Zero-token scripts can still run. `ekip teams` shows what each role waits for, not the verdict: for `build`, look for a post tagged `verdict` in `build.desk`.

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

You can have several at once. `build` and `quality` need a git repository, and `quality` needs Python 3. On Linux, tell ekip where Python is before you add it: `ekip up --make`, then `ekip interpreter python /usr/bin/python3`. On Linux `hillclimb` has no scoreboard and its lead keeps the score; do not add it to a swarm that has a Python set, or it will wait for a scoreboard that cannot run. Stopping a team and adding it again gives it new agents: they read what was left in the team's spaces, and work that was given to one agent by name has to be given again. For a second debate, stop the team first, then add it again with the new question.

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

**Propose it for everyone.** Open a pull request on ekip that adds the folder to `teams/`, with a line in `teams/index.json` and one in `ekip/src/team.rs`. Ten files and 64 KB at most.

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
