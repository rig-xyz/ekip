# Quality playbook

This is now a team: `ekip team add quality` in your project, with no launcher ([teams](../../docs/teams.md)).
The folder stays for what the team leaves out: a separate checkout, the exports for HQ, the handoff
from an older factory, recovery, and the two inactive paths (advisories and permissions).

Give Ekip a local repository with a `main` branch. The survey traces what a person wants to
do, the evidence for that promise and what would distinguish plausible interpretations.
The lead chooses which questions to pursue in parallel. Each retained change gets an independent
review on its exact commit.

## Start on macOS

From the Ekip checkout, with Ekip, Python 3, Git and your local harnesses installed, run

```bash
python3 -IB examples/playbook/launch.py --binary "$(command -v ekip)" \
  --source /absolute/path/to/project --home "$HOME/quality/project"
```

This starts real, open agents using your files and signed-in tools. Use a trusted project.
The launcher disables pushes to origin and instructs the team to work locally in separate
worktrees, with no external actions. Open mode provides no sandbox and no dollar ceiling.
The default is 40M total tokens per UTC day with at most six simultaneous sessions and 32 agents.
Ekip checks reported usage as sessions close. Work in progress can exceed that budget.

For an installation without serving or calling models add `--prepare`. Use the same command
without that flag to start it. Ctrl+C ends the foreground run. Restart with the same paths
to resume. The launcher checks the installed starter fingerprint. If you edit the starter,
use a new home so an old team's instructions cannot be mixed with a new protocol.

- Add `--hq /absolute/path/to/ekip-app` with a built app and Node 24 to view
  [Changes](http://127.0.0.1:5187/#/changes) and
  [Invariants](http://127.0.0.1:5187/#/invariants) while the swarm runs.
- The Ekip handoff wrapper uses `--previous` for the older registered factory. Stop that
  factory first. The launcher holds its lock, copies local branch references and imports
  up to 48 previous promises as leads. The old checkout and its evidence remain available.
  If today's budget is exhausted it waits until midnight UTC before starting HQ and the swarm.
  A partial allowance reduces this installation's daily limit until a restart on a subsequent day.
- Only use `--follow-ekip` for Ekip itself. It checks public upstream main every five minutes,
  fast-forwards a clean main checkout and records failures in `grid.json`. Otherwise the launcher
  uses the new clone's local main. It does not poll the source folder for edits.

## What keeps it moving

The launcher installs one command watch and a standing subscription. Running the starter
manifest alone omits these. Every 30 seconds the watch projects the log into `grid.json`
and `quality.json` in the installation home. It runs no model. A changed work list, new evidence,
a new main revision or the 02:00 UTC sweep can wake the lead. A missed handoff can get one
recovery wake after three minutes. A started cell expires after two hours. An unchanged idle
checkpoint stays quiet between sweeps.

The grid ranks reviews, repairs, changed areas, stalled work and unexplored paths. The lead
records the reason for team size and next steps in a mission checkpoint. The seven active
functional paths cover history, test sensitivity, properties, bounded inputs, state models,
ordering and faults, and recurring mistakes. The advisory and permissions pages are inactive.
The standalone grid script is an older diagnostic. Use the launcher exports for HQ.

## Evidence

Follow [the reporting protocol](paths/README.md) and [review instructions](review.md).
The lead spawns a fresh reviewer who records an expectation before submitting a result.
The host checks event attribution, order, commit, command, test count and branch freshness.
A repair needs a reproduced parent, a separate review and an identical test file at the
failing ancestor and repair. Checks and conclusions stay scoped to the named test.
The reviewer runs the commands. The host checks records and Git identity, and does not
independently prove execution, isolation or product intent. Nobody automatically approves,
publishes or merges a change.

## Offline checks

Run in this folder with the Ekip binary available. The optional PLAYBOOK_HQ points to
the app checkout for a direct bridge check.

```bash
python3 -IB test_grid.py
python3 -IB test_playbook.py
python3 -IB test_recovery.py
EKIP_BIN="$(command -v ekip)" python3 -IB test_wake_recovery.py
```

The last one starts a temporary node with stand-in workers and providers, and needs an Ekip
with `ekip recovery`. It does not exercise live model decisions or the upstream fetch.

## When a provider is down

[RECOVERY.md](RECOVERY.md) describes moving unstarted work to a worker on another model. It is
off in this starter: `launch.py` does not set up the backup workers.
