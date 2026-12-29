# Working on ekip

For any coding agent working in this repository, alone or in a swarm. The person's latest word
outranks anything written here.

## The project

- ekip is a Rust kernel for swarms of AI coding agents. The crate is in `ekip/`.
- `docs/ROADMAP.md` says what it is for and what is built next. It is not a work queue: take
  something from it only when the person asks.
- `review/BACKLOG.md` lists small open items, one line each. That is where work comes from
  when the person says "take some items". A change that closes an item removes its line.
- `docs/build-log.md` is the design record and the on-disk format. Read the part that covers
  what you are about to change.

## Before you call a change done

- `cargo clippy --all-targets -- -D warnings` is clean.
- `cargo test` passes: the whole suite, not only the files you touched. It takes a few minutes.
  If one test fails, run it alone before you conclude anything, and say what you saw.
- A change comes with a test that fails without it, wherever a test is possible.
- Tests use temporary folders and stand-in harnesses (`scripted`, `fake-acp`). A test never
  calls a model, a real harness or GitHub.
- Do not make a check, a sandbox rule or a test weaker to get something through.
- A new field on a record in the log, or a change to what an older build would read, is a
  format change. Do not make one without the person's word.
- A change a person or an agent would notice adds one line under "Unreleased" in
  `CHANGELOG.md`.
- Say plainly what you did not do and what you did not test. Never claim a test you did not
  run.

## Pull requests

- One change, one pull request, from a branch of your own. Two changes that touch the same
  files go in order, not side by side.
- The title says what the change does, in plain words. The body says what changed and why,
  which checks you ran, and what is not tested.
- GitHub runs no check on a pull request. The checks above, run on your machine on the branch
  as pushed, are the ones that count. `scripts/gate.sh` runs them all with the offline checks
  of the teams (`teams/check/`, see its README), and a release needs it whole.
- Never push to `main`.

## Writing for the person

The person reads between other things and does not know your ids.

- Name a change by what it does: "an agent can no longer create a second space called main".
  Never by a hash, an event id, a finding's code or any string of hex.
- Lead with what waits on them. Then, for each piece of work, one line and one of three
  states: waiting on you, in progress, done.
- Say where a thing is in the world: "open at <address>", "checks running", "green, waiting
  for your merge", "merged". Say it from what you just looked up, not from what you meant to
  do.
- Decide what you can. Ask only when something cannot be taken back or changes what a user of
  ekip would see.

## Keep out

- No credential is printed, logged or committed.
- Do not read the node's state folder (`~/.local/state/ekip`), and do not run the `ekip`
  program against a swarm whose node is running. Inside a swarm, use the tools the node gave
  your session.
