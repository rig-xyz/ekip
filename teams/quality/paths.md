# The seven paths

Each path is one way to question an area. Read the one your cell names, and the protocol. The others are not yours.

| Path | For an area with the signal |
|---|---|
| `history` | any: it comes first |
| `tests-that-bite` | `tests` |
| `properties` | `pure` |
| `every-small-input` | `pure` |
| `state-model` | `state` |
| `order-and-faults` | `queue` |
| `step-back` | `hotspot` |

## Path: history

Find the rules this area must keep, from what has already gone wrong in it.

**Applies to** every area. It is the first path on a new area, because the rules it writes down
are what the other paths check.

**Verdict from** git, then one check per rule.

### Steps

1. List the commits that touched the area's files and fix, revert or hotfix something. Read each
   diff and its message, and any linked issue.
2. For each, ask what rule the fix restored. Write it as one sentence that is true or false of
   the code: "an invoice is never charged twice", "a deleted note stays deleted after sync".
3. Add the rules stated outright: in documentation, in comments that say never or always, in
   schema constraints, in assertions.
4. For each rule, find the lines that carry it and the check that would fail if it broke. Grade
   the check: none, a test of one case, a property, a model, a proof.
5. For the three riskiest rules with no check, write the test of one case now, and show it can
   fail.
6. Post each rule in map tagged `invariant` using the survey format. Include the area, source, code location and check.

### Hand back

`stage=test` with the number of rules and how many have a check, when every check you wrote passes.
`stage=claim` when a rule from the history does not hold today: the regression came back.

### Stop

Fifty commits read, or fifteen rules written, whichever comes first. More rules than that and
nobody reads them.

## Path: tests that bite

Find out whether the area's tests would notice if the code were wrong.

**Applies when** the area has tests.

**Verdict from** a mutation tool. It changes the code in small ways and reports the changes no
test noticed.

| Language | Tool |
|---|---|
| Rust | `cargo-mutants` |
| JavaScript, TypeScript | Stryker |
| Python | `mutmut` |
| Go | `gremlins` |
| Java | PIT |

### Steps

1. Run the tool on the area's files only. A whole-repository run takes hours and teaches less.
2. Read the survivors: the changes that no test caught. Sort them into three piles. Changes that
   make no difference to behaviour, which you ignore. Changes in code that does not matter. And
   changes that break a rule of the area, which are the ones to act on.
3. For each in the third pile, write the test that catches it. The test states the rule, not the
   mutant: "a refund never exceeds the charge", not "line 40 uses less-than".
4. Run the tool again on those files and confirm the survivors are gone.
5. If a survivor shows the code is wrong today, not only untested, that is a defect: write the
   replay and claim it.

### Hand back

`stage=test` with the count of survivors before and after, and the tests you added on a local
branch. `stage=claim` when a survivor exposed a real defect.

### Stop

The twenty survivors that matter most. Never chase the score: a suite that kills every mutant
with tests that restate the code is worse than the one you started with.

## Path: properties

Check a rule against thousands of generated inputs instead of the few someone thought of.

**Applies when** the area has functions whose result depends only on their arguments: parsers,
validators, formatters, serialisers, calculations.

**Verdict from** a property-testing library, which also shrinks a failure to its smallest case.

| Language | Library |
|---|---|
| Python | Hypothesis |
| JavaScript, TypeScript | fast-check |
| Rust | proptest |
| Go | `testing/quick`, rapid |
| Java, Kotlin | jqwik |

### Steps

1. Pick three to five functions: the ones outsiders feed, and the ones the area's rules rest on.
2. For each, choose the oracle. The usual ones, in the order to try them:
   - **Round trip.** Parsing what you printed gives back what you had.
   - **A simpler version.** A slow, obvious implementation of ten lines agrees with the real one.
   - **Something conserved.** The parts add up to the whole; sorting keeps every element.
   - **Doing it twice.** Applying it again changes nothing, where that is the intent.
   - **Never crashes.** Any input gives a result or a declared error, never a panic.
3. Write generators for valid input and for input just outside valid: empty, one element, the
   largest size, repeated values, odd characters, negative and zero.
4. Run it. When it fails, let the library shrink the case, then read the smallest failing input
   and decide: is the code wrong, or the property? A wrong property is fixed and noted.
5. Keep each property that passes and can fail as a test in the repository.

### Hand back

`stage=claim` with the shrunk input in the evidence when the code is wrong. `stage=test` with the
properties added when they pass. Rung: `property`.

### Stop

Five functions, or three rounds with no new failure.

## Path: every small input

Check a rule against every input up to a small size, and every order of calls, instead of a
random sample.

**Applies when** the area has small pure functions or a small object with a few operations, and
the rule can be stated as a function that returns true or false. Most input-handling defects
show up on tiny inputs: the empty string, zero, minus one, a list of one.

**Verdict from** a bounded checker.

| Language | Tool |
|---|---|
| Python | `tla-py` (the package is `tla-python`), or CrossHair |
| TypeScript | `tla-ts` |
| Rust | Kani |
| Any | Z3 directly, for a rule over numbers or a decision table |

These tools are young. Read the tool's own page for agents before you use it, install it only
inside your worktree, and pin the version you used in the evidence.

### Steps

1. Pick the function or the small object. If it reaches the network, the clock or a database,
   this is the wrong path: record `skip`.
2. Write the rule as code: a function with no arguments that returns whether the rule holds in
   the current state, or a statement about the result for all arguments.
3. Run the checker. Note the bounds it used: which numbers, which strings, how long a list, how
   many calls. A pass means the rule holds inside those bounds and says nothing outside them.
4. When it reports a violation, it gives the steps. Run those steps against the real code, with
   no checker involved, and confirm the result. Only then is it a defect.
5. Show the check can fail: break the code once, see the violation reported, put it back.
6. Turn each confirmed violation into an ordinary test in the project's own test framework, so
   it keeps running for people who never install the checker.

### Hand back

`stage=claim` with the steps and the ordinary test. `stage=test` with the rule, the bounds and where the
check lives. `blocked` when the tool cannot translate the code; say which construct stopped it.
Rung: `model` when every case inside the bounds was checked.

### Stop

Three functions or objects. A function the tool cannot handle is dropped after one attempt, not
rewritten to suit the tool.

## Path: state model

Draw the states a thing can be in, then check that no sequence of events reaches a state it
should never reach.

**Applies when** the area has a status field, a workflow, or a lifecycle with named states: an
order, an invoice, a subscription, a job, a session.

**Verdict from** a model checker, then a test replayed against the real code.

| Tool | Use it when |
|---|---|
| Quint | The default. It reads like code and runs on its own |
| TLA+ with TLC | The team already writes TLA+ |
| Alloy | The rule is about structure, not sequence |

### Steps

1. **The state map.** From the code, list the states, the events that move between them, and who
   may cause each event. Post it in the grid space tagged `reference` and `states` with
   the area's name: a table of from, event, to, and the line that does it. This map is useful on
   its own; write it even if you go no further.
2. **Look at the map.** Before any tool: a state nothing leaves, a state nothing reaches, an
   event handled in one state and silently ignored in another. Each is a question worth a test.
3. **The rules.** Take them from the `history` path's note for this area if it exists. Otherwise
   write three: something that must never happen, something that must always be true, something
   that must eventually finish.
4. **The model.** Write the states and events and nothing else: no fields that do not affect a
   transition. Two or three actors, two or three items. Forty lines is typical; two hundred means
   you are modelling the code and not the design.
5. **Check it.** A violation comes with a trace: the sequence of events that breaks the rule.
6. **Replay the trace against the real code** as an ordinary test that performs those events in
   that order. If the real code breaks the rule too, that is the defect. If it does not, the
   model is wrong: fix the model and note what you learned.
7. Show the check can fail: remove one guard from the model and see the rule break.

### Hand back

`stage=claim` with the trace and the replaying test. `stage=test` with the state map, the model and the
rules checked, on a local branch. Rung: `model`.

### Stop

One lifecycle per cell. If the model checker is not installed and cannot be, stop after step 2
and record `blocked` with the state map. Claim test coverage only for a test you actually ran.

## Path: order and faults

Run the same operations in other orders, twice, and with failures in between, and check the rules
still hold.

**Applies when** the area has queues, retries, webhooks, background jobs, or two writers to one
record: anywhere the result could depend on order, repetition or a crash at the wrong moment.

**Verdict from** a stateful test: a harness that performs generated sequences of operations
against the real code and checks the rule after every step.

| Language | Stateful mode |
|---|---|
| Python | Hypothesis `RuleBasedStateMachine` |
| JavaScript, TypeScript | fast-check model-based runs |
| Rust | `proptest-state-machine` |
| Go | rapid state machines |

### Steps

1. Name the operations an outsider or the system can perform on the area: create, pay, retry,
   cancel, deliver the webhook, run the job.
2. Write a reference model beside them: twenty to forty lines that say what the state should be
   after each operation. A dictionary and a few counters are usually enough.
3. Build the harness so each operation runs against the real code in a way that is fast and
   repeatable: an in-memory database or a fresh one per run, a fake clock, a fake for each
   outside system.
4. Add the faults, one at a time:
   - **Twice.** The same message delivered again.
   - **Out of order.** The later event before the earlier one.
   - **Half done.** A crash between two writes that belong together, then a restart.
   - **Late.** A reply for something already cancelled or replaced.
   - **Together.** Two actors on the same record.
5. After every step, compare the real state with the model's, and check the area's rules.
6. A failure shrinks to a short sequence. That sequence, as a plain test, is the replay.

### Hand back

`stage=claim` with the shrunk sequence. `stage=test` with the harness and the faults it covers, on a
local branch: the next agent adds an operation or a fault to it instead of starting
over. Rung: `property`.

### Stop

Three rounds of adding a fault with no new failure. If the area cannot be run without a real
outside system, record `blocked` and say which.

## Path: step back

When the same place keeps being fixed, stop fixing it and find the rule nobody wrote down.

**Applies when** the area is a hotspot: three or more fixes in a month, or a revert.

**Verdict from** the check two agents agree on, once it is written and can fail.

The lead can pair two agents for different interpretations or ask one to try both.
Use the desk for comparison. Leave independent validation to a fresh reviewer.

### Steps

1. **Read the fixes side by side.** For each: what broke, what was changed, and what the author
   assumed would always be true. The fixes usually patch one symptom each of a single missing
   rule.
2. **One proposes the rule**, as a sentence that is true or false of the code.
3. **The other attacks it** with a concrete case: inputs and a sequence where the rule as
   written is either broken by today's code or is not what the product wants.
4. **Three rounds.** The proposer tightens the rule or concedes; the attacker tries again. Stop
   at three rounds or when an attack fails twice.
5. **Write the check** for the rule you ended on, at the strongest rung that is cheap here: a
   property if the rule is about values, a model if it is about sequence.
6. **Suggest a repair.** Only after independent reproduction, make the wrong thing
   impossible to write: a type that cannot hold the bad state, a database constraint, an
   assertion at the one place every path goes through. Say which you chose and why.

### Hand back

`stage=claim` when the check fails today: the rule is broken right now. `stage=test` with the rule, the
check and the hardening, on a local branch. If the two of you could not agree on
the rule, record `blocked` and put the disagreement to the person in the main space in three
lines: it is a product decision.

### Stop

Three rounds. A rule that needs a fourth is not understood yet.
