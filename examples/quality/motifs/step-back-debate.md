---
name: step-back-debate
description: Two-agent cycling dialogue for recurring bug roots, architectural drift, or ambiguous specs—trades counterexamples until convergence.
---

# Topology: Step-Back Debate Pair

Use when a module collects repeated bug fixes (e.g., 3 fixes in 30 days), acquires unexpected cross-boundary dependencies, or surfaces a subtle spec disagreement.

## Shape
`Agent A (Architect / Maintainer)` ⇄ *(free counterexample dialogue in `#work`)* ⇄ `Agent B (Critic / Language Expert)` → `Root Cause + Invariant + Mechanical Check`

## Coordination Rules
1. **Free to cycle:** Unlike a single-pass queue, Agent A and Agent B may trade counterexamples directly in `#work` until one changes the other's mind or they isolate a crisp irreducible design choice.
2. **Ground every argument:** Each turn must name the cheapest executable observation, commit history, or counterexample that would falsify the opposing claim—no abstract essays.
3. **Bounded rounds:** Cap debate at 3 exchanges. Output either:
   - a concrete **root-cause invariant (`§INV-*`) + failing test / lint proposal** handed to a single Builder, or
   - a 30-second **A/B/C human decision** posted to `#main`.
4. **Scale to zero:** Both debaters end unarmed once the conclusion or escalation is posted.
