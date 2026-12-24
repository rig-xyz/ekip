# Teams

A swarm needs a shape: who does what, who hands work to whom, and when it stops. A **team** is one such shape, ready to use. It is a folder with a page of plain words for each role and a small config that names the roles. You can add a team to a swarm while it runs, have several at once, stop one, and try another on the same work.

## Three commands

In your project's folder:

```bash
ekip team add reviewer "look at my last change"
ekip teams
ekip team stop reviewer
```

- `ekip team add <name or folder> [words]` adds a team. The words are what you ask of it, a line or a page: they are posted in the team's space, and its lead reads them first, or its first role when none leads. With no swarm in the folder, it starts one. A team that is already running is left as it is.
- `ekip teams` lists each role, what it runs on, and what it is doing or waiting for. It says so when no node is running. With no team here, it lists the ones that come with ekip.
- `ekip team stop <name>` ends the team's agents, everything they started, its schedules and its watches. What it wrote stays readable. Add it again and it goes on from there.

To tell a role something while it runs: `ekip wake build.coordinator "also cover the empty file" --in main --as <you>`. A role's full name is `<team>.<role>`, and `--in` names a space it reads: most read several.

## The teams that come with ekip

| Team | What it does |
|---|---|
| `build` | A coordinator briefs an implementer and a verifier, who writes the checks alongside the change; a reviewer then judges the exact commit. You get a reviewed change on a branch. Nothing is merged or pushed |
| `reviewer` | A builder takes your change, uncommitted or on a branch ahead of the main one, and a cold reviewer on another model reads it. Ask for something and the builder makes it first. What was found comes in `#main`. Two rounds at most |
| `quality` | A lead maps what your project promises, sends out questions about one area at a time, and has every finding repeated by an agent that did not make it. It goes on until you stop it |
| `hillclimb` | A lead measures a number, sends out attempts to better it, keeps the score, and stops on a target, a plateau or the last attempt |
| `fanout` | A lead cuts a job into 2 to 6 pieces that do not need each other, a helper does each at the same time, and you get one answer in `#main` when all are in |
| `mesh` | Three specialists, for the interface, the core and the tests, with no lead: they ask each other directly, and tell you in `#main` once they agree |
| `debate` | Two debaters take opposite sides of a question, on different models. After three rounds at most you get a conclusion, or a choice between A and B, in `#main` |
| `content` | A writer drafts from your brief and the project's own changelog and documents; an editor on another model sends it back or passes it. The finished piece is one post in `#main`, to copy out. Nothing is published |

`quality` and `build` need a git repository. `quality` also needs Python 3, for the script that tells its lead when there is something to decide. The team works in the folder you add it in: for a separate checkout, clone one and add the team there.

These agents run on your own sign-ins and spend your own tokens. All teams share the swarm's one budget: see it with `ekip budget`, and set it with `ekip budget 10M/day --as <you>`.

## Choose who runs on what

A role runs on the harness its folder names. To choose another, and a model if you like:

```bash
ekip team add reviewer --with reviewer=codex
ekip team add build --with implementer=claude:opus --with verifier=codex
```

It is `role=body` or `role=body:model`. A body is a harness ekip knows on this machine (`ekip harness` lists them), and a model goes by the harness's own name for it.

When what you asked for is not ready here, is signed out, or does not take that model, the role runs on another and says so, on your screen and in `#main`. It takes the harness that the fewest other roles of the team are on. `ekip teams` shows both, and shows a role whose last session failed as failed, with why. It also says when two roles share a model: a reviewer on the model that wrote the change is not an independent review.

## Write your own in an afternoon

**Start with one page.** Make a folder with one `.md` file in it and nothing else. Say who the agent is, what it should do, step by step, and when it should stop. Then:

```bash
ekip team add ./notes "tidy last week's notes"
```

That is a team called `notes`, with one lead that has your page, a space of its own called `desk`, and the right to start helpers. For many shapes that is enough: say in the page which helpers to start and what to tell them.

**Add a config when you want fixed roles.** Copy `teams/reviewer` from the ekip repository and change it. Its `starter.json` is all there is to it:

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

| Field of an agent | What it says |
|---|---|
| `seed` | Its page. At most 4,096 bytes once names are filled in: put more in an item |
| `body`, `model`, `effort` | What it runs on. With no `body`, a lead runs on what your orchestrator runs on |
| `lead` | It may start helpers and make spaces, and your words go to it. When no role leads, they go to the first |
| `wakes_on` | The post it waits for. Without it, it runs once as soon as it is added |
| `writes` | `false`: it only reads the project, and gets no branch of its own |
| `read`, `write` | The spaces it can use. `main` is where you talk to the swarm |

In a page, `{project}` is the project's folder, `{main}` and `{main_id}` the main space, `{space_id:desk}` a space of the team, and `{item_id:guide.md}` a page listed under `items`. Agents need ids in their tool calls, so give them.

Two things make a shape work: each role wakes on a tag that another role posts, and each page says when to end. An agent that ends costs nothing until its tag comes.

**Pages everyone reads, and scripts.** List them under `items`: `{ "space": "desk", "file": "guide.md" }`.

**Watch the project.** `{ "folder": "src", "space": "desk" }` under `watches` posts each change of a file. To watch anything else, run a script from your folder:

```json
"items": [{ "space": "desk", "file": "look.py" }],
"watches": [{ "script": { "item_file": "look.py", "interpreter": "python" }, "every_ms": 60000, "space": "desk" }]
```

ekip runs it in the project's folder, with the id of the space as its argument, and posts what it prints, tagged `cmd`, when that changed. It runs as you do, with no sandbox, and has 30 seconds. Print the same thing when there is nothing new. The interpreter must be one this swarm has (`ekip interpreter`), and the space one of the team's own.

A team's folder may also state a `budget` or `limits`, for use with `ekip up --starter`. Added as a team, the swarm's own are kept, and it says which values it left out.

**To share one**, open a pull request that adds the folder to `teams/`: at most ten files and 64 KB, a line in `teams/index.json`, and a line for each file in `ekip/src/team.rs`.
