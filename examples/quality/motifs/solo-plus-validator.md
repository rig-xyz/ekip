---
name: solo-plus-validator
description: Minimal two-agent topology for small patches, single CVE upgrades, or isolated fixes—zero swarm overhead, strict independent check.
---

# Topology: Solo + Fresh Validator

Use when the blast radius is narrow (one module, one dependency upgrade, one small fix). Paying multi-agent cold-start costs here wastes tokens.

## Shape
`1 Worker (Builder / Maintainer / Sweeper)` → `#claims` → `1 Fresh Independent Validator` → `PR / Steward Receipt`

## Coordination Rules
1. **Worker** executes the task on its own branch, produces a deterministic reproduction or verification receipt (citing exact git revision and spans), posts to `#claims`, and ends unarmed if no follow-up is needed.
2. **Fresh Validator** wakes with **zero memory of the Worker's exploration** (ideally granted only `#claims` or run sealed; optionally on a different model vendor when `--cross-vendor` is configured). It replays the check plus a control case and posts `confirmed`, `refuted`, or `spec_ambiguity`.
3. **Never check your own claim.** If the Validator refutes or flags a regression, the Steward re-opens the obligation on the Worker; once confirmed, both retire and active sessions return to **0**.
