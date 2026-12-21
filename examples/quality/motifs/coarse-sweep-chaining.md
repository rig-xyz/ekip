---
name: coarse-sweep-chaining
description: Parallel specialists sweep distinct coarse surfaces sharing append-only notes, followed by a dedicated Chaining pass to combine minor leads.
---

# Topology: Coarse Sweep + Chaining Pass

Use for whole-repo verification, security audits, or SOC2/compliance sweeps where one long session bloats context and misses cross-module interactions.

## Shape
`Steward / Cartographer (coarse non-overlapping targets)` → `3..6 Parallel Specialists (append-only notes + findings)` → `1 Final Chaining Agent` → `Fresh Validator(s)` → `1 Single-Owner Integrator per Module`

## Coordination Rules
1. **Coarse, non-overlapping assignments:** Assign each worker a whole module or weakness/control family so setup cost is amortized rather than multiplied across micro-tasks.
2. **Shared append-only memory (`#artifacts`):** Workers append discovered entry points, auth flows, minor leads, and setup tricks to shared notes (never overwrite) and check existing claims before posting to avoid duplicates.
3. **Dedicated Chaining pass:** Once all coarse sweeps finish, wake **one fresh agent** to read *all* shared notes and minor leads together and explicitly hunt for **multi-step chains** across module boundaries (e.g., an info leak + weak validation → privilege bypass or silent state corruption).
4. **Validate & integrate cleanly:** Every resulting claim goes through a Fresh Validator (+ control check) before a single-owner Builder fixes it without touching the repro test.
