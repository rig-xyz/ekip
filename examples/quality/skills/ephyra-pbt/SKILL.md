---
name: ephyra-pbt
description: Coverage-guided inductive property-based testing loop (Ephyra method) with shrinking and diagnostic mutation checks.
---

# Inductive Property & Fuzz Testing Loop

## Goal
Move `§INV-*` invariants from Prose / `∃` to `∀ sample` by writing **non-tautological** property tests and iteratively rewriting the input generator to reach uncovered branches.

## Procedure
1. **Choose an independent oracle first** (never copy production logic into the assertion):
   - Tiny reference model (20–40 line `BTreeMap`/set ground truth),
   - Conservation / cap / monotonicity bound,
   - Metamorphic relation (order independence, idempotence, split/merge invariance, clock reassignment),
   - Differential oracle (log replay vs. indexed view, sequential vs. concurrent).
2. **Write a minimal `proptest` in `verify/tests/`** (or extend existing generated tests when targeting crate internals). Link the test doc comment to `// §INV-XXX`.
3. **Iterate the generator with coverage feedback (up to 4 rounds):**
   - Run the test and inspect uncovered branches in the target module (using `cargo llvm-cov` if installed, or reading branch conditions directly).
   - **Rewrite the generator** to bias toward boundary sizes, empty/full collections, unicode/path edges, duplicate IDs, and rare combinations that hit those missed branches.
4. **Triage outcomes cleanly:**
   - **Failure found:** Shrink to the minimal deterministic failing test, run `packs/verify/verify-claim.sh repro --base HEAD --test <name>`, and post the `Reproduced` + `Contradicted` claim (citing `§INV-XXX` and its source doc) to `#claims` for cross-model Skeptic review.
   - **Code holds:** Run `packs/verify/verify-claim.sh check --base HEAD --test <name>` (with `--mutate-file <path>` if `cargo-mutants` is installed) as a sanity floor—ensure the test is fast, 3× non-flaky, and actually catches broken code without bloating the suite.
5. **Stop rule:** Never chase raw coverage or mutant scores for their own sake. Stop once the invariant's meaningful branches are exercised cleanly.
