# Path: order and faults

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

## Steps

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

## Hand back

`stage=claim` with the shrunk sequence. `stage=test` with the harness and the faults it covers, on a
local branch: the next agent adds an operation or a fault to it instead of starting
over. Rung: `property`.

## Stop

Three rounds of adding a fault with no new failure. If the area cannot be run without a real
outside system, record `blocked` and say which.
