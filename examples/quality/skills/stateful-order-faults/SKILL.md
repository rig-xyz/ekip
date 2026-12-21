---
name: stateful-order-faults
description: Build reusable stateful event-order and fault-injection harnesses (Section 6 Field Guide) verified for speed and fidelity, then attack invariants across 6 oracle families.
---

# Stateful Event-Order, Recovery & Fault-Injection Verification

## Goal
Uncover timing, event-order, check-vs-act, permission-transition, partial-I/O, and crash-restart bugs—and leave behind reusable harnesses in `verify/` so peer agents can test many invariants cheaply.

## Part A: Building a Reusable Harness (Only for Tier 2–3 Stateful Surfaces)
1. **Reuse before building:** Inspect `#artifacts` and existing seeded stateful tests in the repo before creating a new harness.
2. **Keep it small and deterministic (30–120 lines):**
   - Define an explicit `Step` enum covering every state-mutating action (normal operations, configuration/permission changes, cancellations, clock advances, restarts, and—for persistence layers—OS/filesystem fault transitions such as permission denial, partial writes, or capacity limits).
   - Pair the real system (via injectable clocks / tempdirs / stand-in adapters) with a tiny **obvious reference model** (sets/maps of ground truth).
   - Check invariants **after every single step**, not just at the end of the sequence.
3. **Pass the Harness Fidelity Check:**
   - Write a fast smoke test running ≥200 generated steps and run:
     `packs/verify/verify-harness.sh --test <smoke_test> --max-ms 5000`
   - Verify mentally or with a quick temporary mutation that breaking a core rule actually fails the harness.
   - Publish the harness location and `Step` API in `#artifacts` so peers can immediately fan out new invariants on top of it.

## Part B: The Six Oracle Families to Attack
When attacking a verified harness, probe distinct failure classes rather than repeating the same check:
1. **Reference Model Equivalence:** Observable outputs match the tiny abstract model after every step.
2. **Moment-of-Read & Check-vs-Act:** Mutating config, permissions, or state between a check and its downstream action never uses stale authority or wrong-moment terms.
3. **Order Independence & Idempotence:** Reordering independent events or delivering the same event twice preserves final state.
4. **Crash / Restart Equivalence:** Running `N` steps continuously matches running `K` steps, stopping/restarting from persisted state, and running `N - K` steps.
5. **Fault Containment:** Injecting a transient read/write/permission/timeout failure never fabricates false deletes, loses committed state, or leaves an entity permanently stuck.
6. **Progress & Bounds:** Every bounded queue, retry counter, cap, or pending state terminates or resolves cleanly without silent starvation.

## Reporting
Any failing sequence must be shrunk to a minimal standalone test, checked with `packs/verify/verify-claim.sh repro`, and posted to `#claims` citing its `§INV-*` for a cross-model Skeptic to challenge before any fix is written.
