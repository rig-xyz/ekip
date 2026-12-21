---
name: verification-archaeology
description: Mine a repository's git history, docs, schemas, and tests into a live §INV-* semantic invariant registry and 2D Verification Map, plus a deterministic Seam Audit.
---

# Verification Archaeology & Seam Audit

## Goal
Produce or update `verify/invariants.json` (and render `verify/map.html` via `python3 packs/verify/render-map.py`) so every downstream agent works from grounded, attributable invariants rather than guesses.

## Procedure
1. **Mine failure history:** Inspect recent fix commits, reverts, and incident/security notes (`git log --grep='fix\|revert\|bug\|race\|leak\|recover' -n 80 --oneline`). Group them into recurring failure shapes:
   - numeric/size/budget boundaries,
   - event order & check-vs-act gaps,
   - persistence, partial I/O & crash-restart recovery,
   - concurrency & cancellation/shutdown,
   - permissions, isolation & data-trust boundaries,
   - schema/index replay & external contract drift.
2. **Extract prose rules (Rung 1–2):** Scan project docs, agent instructions, and doc comments for rules using strong obligations ("must", "never", "always", "at most", "only when").
3. **Inventory current quantifier strength** for each invariant across the 2D Verification Map:
   - `prose`: comment/doc only (Rung 1–2)
   - `example_exists` (`∃`): hand-picked unit/integration test
   - `generated_sample` (`∀ sample`): property, stateful, fuzz, differential, metamorphic, replay, or fault-injection test
   - `bounded_model` (`∀ ≤ n`): exhaustive small-state enumeration, symbolic execution, or model check
   - `always_on` (`∀`): compiler type, linter rule, DB `UNIQUE`/`CHECK`/`EXCLUDE` constraint, or runtime assertion
4. **Run a Seam Audit per high-risk module:** Check for non-determinism (wall clocks, direct filesystem/network calls, randomness, DB server timestamps, thread spawns/locks) and classify each module:
   - **Tier 1 (Pure/stateless):** Direct property/fuzz testing—no harness needed.
   - **Tier 2 (Injectable seams exist):** Ready for a lightweight stateful `Step` harness extending existing test helpers.
   - **Tier 3 (Hardwired I/O or external vendor):** Owned code needs a tiny seam PR first; external vendors need a contract test + monitor, never a fake.
5. **Emit `verify/invariants.json`** using this schema:
   ```json
   {
     "repo": "ekip",
     "base_commit": "<short-sha>",
     "updated_at": "<ISO-8601>",
     "invariants": [
       {
         "id": "INV-001",
         "rule": "Plain-English statement that must always hold.",
         "source": "file:lines or commit sha",
         "code_spans": ["path/to/file.rs:10-40"],
         "tier": 1,
         "coverage": {
           "example_exists": null,
           "generated_sample": null,
           "bounded_model": null,
           "always_on": null
         }
       }
     ],
     "confirmed_bugs": [],
     "spec_ambiguities": [],
     "prose_deleted": []
   }
   ```
6. Run `python3 packs/verify/render-map.py` and post a concise summary in `#map`.
