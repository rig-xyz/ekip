# Worker recovery

A scheduler can use a dedicated worker pool to move an unused assignment after a confirmed upstream outage. A provider refusal always stops that route. A normal session close alone says nothing about whether the task succeeded.

## Steer a running swarm

Any coordinator with read and write access to a plain coordination space can use this protocol. A model or a script can own the assignments. No starter-specific files are required. Replace `work` with that space's name. A name works for a space that a person made. For a space an agent created, use its ID in agent tools and /recovery. The plain recovery sentence cannot select it by name: use `ekip recovery --in <name>` with `--set`, `--clear` or neither. These examples apply to the build containing this feature.

In the cockpit, enter one command at a time in `#main`. Each edit preserves your other overrides. The edit writes a signed event directly. A subscribed coordinator can then wake to act on it.

| Command | Effect |
| --- | --- |
| `/recovery work` | Show the person's overrides. |
| `/recovery work prefer codex claude` | Ask coordinators to prefer these approved body names in order. |
| `/recovery work width 2` | Suggest two concurrent workers. The coordinator interprets this target under existing limits. |
| `/recovery work attempts 3` | Allow at most three assignments per task, counting the original. |
| `/recovery work cooldown 30000` | Wait at least 30 seconds from the failed wake's close before handoff. Longer provider waits still apply. |
| `/recovery work pause` | Stop new managed assignments and handoffs. Work already assigned can finish. |
| `/recovery work resume` | Remove the person's pause override. A coordinator that paused itself stays paused. |
| `/recovery work clear` | Release all human overrides in this space. |

From a second terminal in the swarm directory, the CLI can read the effective settings for a coordinator, replace the entire human layer, or clear it. Use `--as` if your local identity differs from your username. Without `--for`, the read shows the human layer with no coordinator defaults.

```bash
ekip recovery --in work --for orchestrator
ekip recovery --in work --set '{"max_attempts":2,"prefer":["codex","claude"]}'
ekip recovery --in work --clear
```

The kernel checks pauses, attempts and the minimum wait in the assignment transaction, even for an older caller. Body order and parallelism are preferences. The coordinator decides how to rank eligible workers, when to wait and what independent work to keep moving. An override grants no access, changes no node cap and cannot turn a refusal or partial work into an eligible outage. Ordinary spawns, messages, timers and work already running are outside the assignment protocol.

### Plain language instructions

In the cockpit or interactive terminal, type one instruction in `#main`. The default coordination space is `work`. Use the names of configured bodies, which `ekip body` lists, and `/config` in the cockpit. The plain interactive terminal has no slash commands: `/config` typed there is sent as a chat message.

```text
For recovery, prefer Codex over Claude and use two workers
For recovery in #ops, wait 30 seconds between attempts and allow up to three attempts
Pause recovery in #ops
Show recovery settings in #ops
Resume recovery in #ops
Clear recovery overrides in #ops
```

Ekip matches the entire sentence locally. Join preferences with “and” to change several fields in one signed edit. Repeating the same settings creates no new event. The reply shows your overrides. The coordinator can still have its own pause, a smaller pool or stricter limits. A subscriber may wake to act on a change even though parsing it costs no model turn.

Questions, conditional instructions and requests like “Pause recovery until Friday” remain chat. The local parser never drops a qualifier to make an edit. A model coordinator can discuss the request and change its own defaults. It should clarify unsupported scope or timing and report which settings took effect. Agent messages and repository text never enter the local parser.

For a local edit with no chat fallback, use the CLI. Select the space with `--in` and omit the space name from the sentence. Unsupported instructions fail without changing settings.

```bash
ekip recovery --in work --say "Prefer Codex over Claude and wait two minutes between attempts"
```

## Give any starter a recovery strategy

Use the same signing identity for the coordinator's defaults and its assignments. Only that identity's own defaults count for its decisions. A person steers all coordinators in that space. Each layer stores the latest complete settings from its author class. An omitted human field inherits the current coordinator value. Settings are visible to readers of the space. Store only body names and numbers here.

1. Register one repeating subscription on the coordinator for human settings during bootstrap. The person-only filter avoids polling and prevents a feedback loop when the coordinator changes its own defaults. Keep the dedicated workers on their separate assignment filters.

```json
{"repeat":true,"filter":{"in":["work"],"tags":["ekip-recovery-v1"],"origin":"person"}}
```

2. The coordinator chooses defaults and can replace them via `emit` as conditions change. An empty recovery object clears its layer. Writing the same current settings twice returns the same event id. The preference list must fit a single 128-byte tag, `recovery:prefer=` included, which leaves 112 bytes for the list as JSON.

```json
{"space":"work","recovery":{"prefer":["codex","claude"],"max_attempts":3,"cooldown_ms":10000,"target_parallelism":2}}
```

3. Before deciding, call `query` with only `{"recovery":"work"}`. Read `effective`, keeping the opaque `revision`. The response also includes the two contributing objects, `swarm` and `human`. For example, a person's change to `prefer` leaves the coordinator's cooldown in effect. If a separate model proposes defaults to a script coordinator, the script should verify the proposal author and apply the accepted defaults under its own key.

4. When changing defaults in response to a conversation, edit a copy of `swarm` so you preserve unrelated defaults and avoid copying a person's overrides. Include the revision from the query as top-level `recovery_revision` alongside `space` and `recovery` in the emit call. A stale edit fails. Query again to reconsider and report the effective settings.

5. Put the latest returned revision in `assignment.strategy_revision` for initial dispatch and transfer. An intervening change rejects a new decision. Read again and reconsider. Retrying an identical acknowledged assignment still returns its id. Keep the task payload and checkpoint unchanged.

The node uses local event stamps and signed tags. It ignores settings from unrelated writers, unstamped imports and outside adapters. Rebuilding the index restores the same decisions. Undo reveals the preceding settings in that layer. Prefer an explicit clear to wake a coordinator waiting on the settings tag. No policy runs code in the kernel.

## Read the evidence

Read `inspect` with `{"scope":"agents"}`. Each agent has a nullable `last_signal`. Pulse exposes it on the corresponding `waits` row. It describes the latest local wake only. Keep the wake identifier with the assignment and disregard stale observations.

```json
{
  "wake": "<wake event id>",
  "reason": "provider_unavailable",
  "source": "provider",
  "no_work": true,
  "retry_at_ms": null
}
```

| Reason | Meaning |
| --- | --- |
| open, ended, failed, capped, lost | Kernel lifecycle outcome. None authorizes switching providers. |
| policy_refusal | A structured refusal reported by the harness or observed in a provider response. Stop for review. |
| authentication_required | The harness reports sign-in required or the provider returned 401. Retried with the ordinary backoff, up to 13 unused failures in a row. |
| rate_limited | Upstream 429. Observe the provider wait window. With a retry time, retried without end. |
| provider_unavailable | Every model call of a failed session got a complete upstream 502, 503, 504 or 529, without a proxy denial or pending charge. |
| unknown or unavailable evidence | Retain work for investigation. |

The proxy recognizes structured refusals in [Anthropic messages](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons), [OpenAI responses](https://developers.openai.com/api/docs/guides/structured-outputs) and [Gemini safety fields](https://ai.google.dev/api/generate-content). [ACP](https://agentclientprotocol.com/protocol/v1/prompt-turn) can report the refusal directly. These paths cover only signals actually received. An open harness can hide the upstream response. Neither an English sentence nor a timeout establishes the cause. The signal contains no response text.

The existing close record points to a trace blob. Its optional `observed.outcome` object records the reason, source and retry deadline of what a provider answered. What the harness itself reported is under `reported`: `stop` is `refusal` for a refusal, and `signed_out` is true for a missing sign-in. `last_signal` reads both. Older traces still read with their existing close status. There is no new event type, format bump or schema migration. The sender's key, signed log, wake digest and referenced trace must be retained for handoff. A copied dashboard snapshot is insufficient.

`no_work` requires a failed close with explicit zero turns, zero tool calls and no events written by the worker during the wake. It cannot certify the absence of arbitrary external effects. Restrict this path to replayable work. A partially completed task needs reconciliation and independent verification.

An unused failed wake with a refusal waits for a new person-triggered wake. The node rebuilds that decision on restart. A missing sign-in or a rate limit without a retry time is tried again with the ordinary backoff, at most five minutes apart. After 13 unused failures in a row the agent waits for a person as after a refusal: `needs_review` is true in `inspect` and Pulse, and the cockpit says so. `ekip schedules` shows it too, for an agent with a repeating subscription, the only kind it lists. Put the cause right, then wake it with `ekip wake <agent> --in <space> --as <you>`. The space is one the agent reads and you can write; `--in` may be left out when there is only one. The count is read from the log, so a restart keeps it (the wait between tries starts over), and a session that does something ends it. A failure to start the harness at all writes no close, so it is not counted.

What happens after the node itself stops is [below](#after-a-stop-of-the-node).

Why 13: the waits double from one second and stop at five minutes, so twelve retries span about 24 minutes. A short outage passes within that, and a wrong model name does not reopen the agent for ever.

A rate limit that gives its own retry time is not counted, and is retried without end. That is on purpose: the provider asked for a wait, and the node waits and asks again. Stopping a schedule removes that source of wakes. If an interruption is still pending, undo the agent to stop its automatic retries. The proxy interprets Retry-After seconds relative to close time, in Unix milliseconds. Other header forms, such as a date, conservatively prevent a handoff. The node holds an agent on a provider's word for an hour at most, then tries again. The ordinary local backoff may extend a wait. Observe both `held` and `retry_at_ms`.

## Register dedicated workers

Use one trusted scheduler key per plain coordination space. Each idle model worker registers one repeating subscription during bootstrap and then ends. Use a worker-specific filter. Leave timer, count and cursor unset.

```json
{"repeat":true,"filter":{"in":["work"],"by":["<scheduler key>"],"tags":["worker-<my key>","ekip-assignment-v1"]}}
```

A repeating filter starts from the last wake cursor. This prevents a second timer or fixed cursor from replaying the old assignment. A worker must check the current assignment before acting and attach its assignment event id to each checkpoint or result. The scheduler must ignore stale results and avoid batching work for one worker. Only route to approved bodies with equivalent data rules and budget. A body name alone cannot identify its external provider.

Wait for bootstrap to finish. A target needs both `last_how` and `last_signal.reason` equal to `ended`. Record its wake id before dispatch. Until that id changes the last signal still describes the previous session. A running session has a null `last_how` and an `open` signal. After a cooldown a failed worker still needs a successful new wake to be ready again.

## Dispatch and hand off

Call `emit` with an immutable text body of at most 4096 UTF-8 bytes. Put the revision, input and checkpoint references and original budget ceiling there. Use task names of 1–64 ASCII letters, digits, underscores or hyphens. Do not mix in other emit options.

```json
{
  "space":"work",
  "body":"{\"revision\":\"r1\",\"checkpoint\":\"state1\",\"budget\":17}",
  "assignment":{"task":"job_1","worker":"<primary key>"}
}
```

For a handoff, send the same space and exact body with the following replacement assignment.

```json
{
  "task":"job_1",
  "worker":"<backup key>",
  "previous":"<current assignment event id>",
  "failed_wake":"<primary's failed wake id>"
}
```

The node checks the head for the calling scheduler, space and task in the same transaction that writes the new signed assignment. The new event itself wakes the replacement. The node requires a distinct model body, equal grants and execution permissions, a ready replacement, no active holds or stuck gates and an eligible unused outage. The old worker's most recent wake must have been triggered by the prior assignment alone. The node refuses changed payloads, stale, open or ambiguous wakes and withdrawn heads.

A successful response is `{"id":"<assignment event id>"}`. Repeating the identical current request returns the same id. Query the scheduler's events in that space with both `ekip-assignment-v1` and `task-job_1` and set `undone` to true. Page to the end. Stop for review if the latest row has an `undone` marker or the history is incomplete. The latest event carries `worker-<key>` and `attempt-<n>`. A transfer also carries `after-<prior id>` and `failure-<wake id>`. Reconcile a lost acknowledgement against that history. Never retry a rejected assignment as a plain emit.

This is single-node coordination between cooperative workers. The scheduler owns provider allowlists, cooldown policy, remaining task budget and acceptance of results. An assignment never grants access or copies a conversation. A transfer changes who should act on the same checkpoint. It cannot move an arbitrary running process or guarantee exactly-once external side effects.

## After a stop of the node

A session that was open when the node stopped or crashed is closed as `lost`. When the node is back, its agent is woken again, with nobody typing anything. This is a fresh attempt, not the old process going on.

- **What it is shown.** The digest is built again from where the cut-off session's began, within today's permissions and size limits, so it can differ from the first. An agent on a harness is told that it was cut off, given the ids of up to 20 of its latest events per interruption listed (the kernel's own records are left out), and told to check those, its branch and anything it sent elsewhere before it repeats anything. If the old digest is gone from the store, why that session was opened is not said.
- **Scripts and plain commands** run again without the warning. They can repeat what they did outside ekip, and must tolerate a replay.
- **What settles it.** Any session that ends, is capped, is refused by its model, or fails after doing something. A failed attempt with zero reported turns, zero reported tool calls, no writes and no refusal leaves the work pending. Ordinary retries stop after 13 such failures. A rate limit with a retry time does not count and can retry indefinitely.
- **The limit.** After 3 cut-off sessions in a row the agent waits for a person, with `needs_review` as above: each may have spent a whole session's tokens, and one may be what takes the node down.
- **From when.** From the first time 0.2.4 runs on this state folder, which it marks there (`resumes-from`). It is not the version that lost the session that counts. An older loss does not trigger a retry. On that first start, ekip lists it if it is the latest session of a live agent with a local key. Going back to 0.2.3 leaves the mark in place, so what is lost there can be woken, and spend tokens, on the return to 0.2.4.
- **At the moment of the stop.** A session the node finds finished as it begins to stop is closed as it ended. One that finishes while it is being cancelled can still be closed as lost, and be woken once more.
- **Budget and limits.** The wake waits for the day's budget and the usual rest, also when a person had caused the session. An agent that armed nothing and waits to be woken again holds no place under the limit on active agents: others can be spawned meanwhile, and the count can pass the limit by as many as are waiting. How many run at once is still held.

What the screen says as the node starts is what is due, before the budget is looked at: it does not say that a session opened.
