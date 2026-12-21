---
name: save-state-fan-out
description: One frontier agent saves a verified test rig or hard-to-reach user state; scripts and 5–30 small models fan out in parallel, then dissolve to zero.
---

# Topology: Save-State → Parallel Fan-Out

Use for bug-report blast-radius sweeps, staging release QA, or deep stateful/fault verification where reaching the interesting state is expensive once and cheap to replay many times.

## Shape
`1 Harness/State Builder (Frontier)` → `#artifacts` *(Fidelity Gate)* → `0-Token Replay Scripts + 5..30 Cheap Workers (Stateful Users / Attackers)` → `Fresh Validator(s)` → `1 Single-Owner Integrator`

## Coordination Rules
1. **Pay setup once:** One frontier agent reproduces the failure or constructs the stateful rig / `states/*.json` fixture and runs `verify-harness.sh` (speed + real branch reach + synthetic mutant kill) before publishing to `#artifacts`.
2. **Width on demand:** Once verified in `#artifacts`, spawn cheap/fast models in parallel—each loading one `states/*.json` file (namespaced `{worker}-{state_id}`) or attacking one oracle family against the shared rig. Run 0-token replay/fuzz scripts alongside them for free.
3. **Compound memory:** Workers append newly discovered quirks or minimal replays to the state file's `learned[]` list and post shrunk repros to `#claims`.
4. **Retire immediately:** Each cheap worker ends unarmed the moment its state/oracle finishes (releasing its active `max_agents` slot). Fresh Validators check claims; one Integrator lands fixes without editing repro tests.
