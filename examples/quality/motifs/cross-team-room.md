---
name: cross-team-room
description: Narrow temporary ekip share room uniting specialist agents from two teams/repos around an executable contract reproduction.
---

# Topology: Cross-Team Room (`ekip share`)

Use when a bug, schema change, or recurring incident spans two repositories or teams (e.g., backend API + mobile client, or platform + product service).

## Shape
`Local Specialist` ⇄ *(narrow temporary `ekip share` space with contract diff + failing repro)* ⇄ `Peer Team Specialist` → `Matched PRs in Each Repo`

## Coordination Rules
1. **Least-privilege room:** Open a dedicated temporary space containing *only* the shared invariant (`§INV-*`), contract diff, and minimal failing reproduction—never grant access to private keys, unrelated spaces, or full repo secrets.
2. **Executable convergence:** Both agents exchange traces and counterexamples inside the shared room until they agree on the exact contract boundary and which side(s) must change.
3. **Matched fixes & clean teardown:** Each team's local Builder opens its own PR citing the shared `§INV-*` ID and contract test; once both receipts pass, revoke/archive the temporary room and scale both pods back to **0**.
