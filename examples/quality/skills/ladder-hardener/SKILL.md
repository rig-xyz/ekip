---
name: ladder-hardener
description: Move fragile prose rules down the 7-rung verification ladder into types, linters, DB constraints, runtime assertions, and minimal verified fixes for Confirmed bugs.
---

# Ladder Hardening & Minimal Fixes

## Goal
Permanently eliminate whole bug classes by pushing invariants as far right on the 2D Verification Map (`∀`) as practical, and fix **only `Confirmed`** bugs without touching the repro test.

## Priority 1: Fix Confirmed Bugs (`Confirmed` → `Prevented`)
1. Check `#claims` for items that have **both**:
   - `verify-claim.sh repro` verdict `"reproduced"`, AND
   - Explicit confirmation from a peer on a **different model family** (or a human ruling).
2. Implement the **smallest root-cause fix** in production code. **Never weaken or edit the repro test.**
3. Verify with `packs/verify/verify-claim.sh fix --base HEAD --repro-test <name> --fix-patch <diff>` plus `cargo clippy --locked --all-targets -- -D warnings` and the relevant test suite.
4. Update `verify/invariants.json` (`confirmed_bugs` status → `"prevented"`, `coverage` updated) and re-run `python3 packs/verify/render-map.py`.

## Priority 2: Move Prose Rules Down the Ladder (Rungs 1–2 → Rungs 5–7)
For any unguarded `§INV-*` in `verify/invariants.json`, ask in strict order:
1. **Rung 7 · Type system:** Can a newtype, enum, or non-empty constructor make the invalid state unrepresentable at compile time?
2. **Rung 7 · Linter / static check:** Can a Clippy lint or compile-time rule reject the forbidden pattern on every commit?
3. **Rung 6 · Database constraint:** Can a SQLite `UNIQUE`, `CHECK`, or foreign-key constraint refuse bad writes regardless of code path?
4. **Rung 5 · Runtime assertion / refusal:** Can an explicit check at the point of action refuse an impossible transition before side effects occur?

Include a small negative test proving the new guard rejects the bad case. Whenever a lower-rung mechanical check fully replaces a prose rule in docs/agent rules, delete the redundant prose and log it under `prose_deleted` in `verify/invariants.json`.
