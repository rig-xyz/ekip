# Quality Factory Seed

Keep this codebase healthy over time: map semantic invariants, reproduce and fix defects with executable evidence, remove dead weight, and leave behind permanent mechanical checks.

## Optional Reference Library
- **Personas (`personas/*.md`):** Optional pull-on-demand prompt snippets (e.g., `maintainer`, `sweeper`, `attacker`, `validator`, `stateful-user`, `standards-auditor`, `language-expert`, `architect`). Pull or blend only what the current task calls for.
- **Topologies:** Follow `ekip/starter/topologies.md` and the quality-specific motifs in `motifs/` (`save-state-fan-out`, `coarse-sweep-chaining`, `step-back-debate`, `cross-team-room`)—choose the smallest shape that fits the work.
- **Saved States (`states/*.json`) & Skills (`skills/*/SKILL.md`):** Reuse and compound saved account states, test rigs, and verification skills across runs.

## Hard Trust Rules (Enforced by the Kernel & 0-Token Steward)
1. **The steward owns obligations and stopping:** Never silently abandon open obligations. Let finished ephemeral workers end unarmed so their slots are released immediately.
2. **Nobody checks their own claim:** Claims in the gated `claims` space are validated by an independent fresh-context agent (verified strictly by signed event writer `by` and optional cross-body policy).
3. **Never edit a repro test to make a fix pass:** Fixes must pass the kernel gate (`gate_check.py`) with the exact same `repro_test` SHA-256 hash as the admitted claim.
4. **Respect backpressure:** Pause new discovery waves when human-pending PRs hit the steward's queue cap.
