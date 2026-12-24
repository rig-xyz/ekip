# Reference Swarm Topologies (Adaptive Guide)

No single org chart fits every problem, and a repository does not stay in one shape forever. Choose the smallest topology that matches the *current* phase of work, mix shapes across parallel efforts, and reshape as coupling changes.

## Reference shapes

1. **Solo / Direct (1 agent)**
   - *When:* Small, tightly coupled edits, quick lookups, or exploratory scoping where coordination overhead exceeds the work.
   - *How:* Handle directly or spawn a single specialist worker.

2. **Adversarial Pair (Builder + Independent Reviewer, ideally cross-model)**
   - *When:* Code changes, security boundaries, or tricky logic where a second model catching edge cases pays for itself.
   - *How:* Spawn a builder on one body (e.g. `claude`) and, once its diff/artifact is ready, a cold reviewer on another (e.g. `codex` with `effort: "high"`). Cap back-and-forth (e.g. 2 rounds) before escalating disputes to the person.

3. **Flat Parallel Fan-out (Lead + N independent helpers in `#work`)**
   - *When:* Embarrassingly parallel work with low coupling between items (independent backlog items, broad codebase audits, knowledge-base synthesis).
   - *How:* Keep helpers flat in `#work` and subscribe with `count: N` plus a timer fallback so the lead wakes once when the wave finishes.

4. **Two-Tier Sub-Lead Clusters (Lead -> Sub-leads -> Sub-spaces & helpers)**
   - *When:* Deeply interdependent workstreams (formal proofs/Lean branches, multi-subsystem refactors, large migrations) where helpers inside a branch need tight local back-and-forth without flooding `#work` or bottlenecking the lead.
   - *How:* Spawn 2..K sub-leads, giving each at spawn the right to spawn helpers and make its own sub-space (`{"what":"spawn","pass":false,"bodies":[...]}` and `{"what":"space","pass":false}`). With `"pass":false` a sub-lead uses both and its helpers get neither; it may still share the space it makes with them. Or create a dedicated sub-space per branch with `create_space` and grant only that cluster `read`/`write` on it. Each sub-lead spawns and coordinates its own helpers, then emits a clean synthesis up to `#work`.

5. **Peer Mesh (Specialists coordinating directly)**
   - *When:* Open-ended debugging or design where specialists (e.g. frontend, backend, test engineer) benefit from talking straight to each other.
   - *How:* Give peers the same shared space; tell them to call `inspect(scope: "agents")` to find peer identities/spaces and address each other directly via `@<peer_key>`.

## Adapting over time
- Call `inspect(scope: "topology")` mid-run to see the actual emergent graph (who is messaging whom, which sub-leads formed, which sub-spaces are active or noisy).
- **Scale up** when a flat channel gets noisy or a branch grows deep: carve out a sub-space and spawn a sub-lead for it, with its grants at spawn (once you have read outside content, a grant to an agent that is already there gives nothing until a person gives it). Or propose `{"op":"set_limits","max_agents":...,"max_running":...}` in `#config`.
- **Collapse down** when branches converge: stop/undo finished helpers (`undo`) so only the agents needed for the next phase remain.
- Tune per-agent `model` and `effort` directly on `spawn` (cheap models for routing/scoping, high-effort or stronger models for hard synthesis/review).
