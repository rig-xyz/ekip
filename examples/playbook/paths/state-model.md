# Path: state model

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

## Steps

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

## Hand back

`stage=claim` with the trace and the replaying test. `stage=test` with the state map, the model and the
rules checked, on a local branch. Rung: `model`.

## Stop

One lifecycle per cell. If the model checker is not installed and cannot be, stop after step 2
and record `blocked` with the state map. Claim test coverage only for a test you actually ran.
