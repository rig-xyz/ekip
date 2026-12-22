# Worker recovery

A scheduler can use a dedicated worker pool to move an unused assignment after a confirmed upstream outage. A provider refusal always stops that route. A normal session close alone says nothing about whether the task succeeded.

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
| authentication_required | The harness reports sign-in required or the provider returned 401. |
| rate_limited | Upstream 429. Observe the provider wait window. |
| provider_unavailable | A single completed upstream 502, 503 or 504 on a failed session, without a proxy denial or pending charge. |
| unknown or unavailable evidence | Retain work for investigation. |

The proxy recognizes structured refusals in [Anthropic messages](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons), [OpenAI responses](https://developers.openai.com/api/docs/guides/structured-outputs) and [Gemini safety fields](https://ai.google.dev/api/generate-content). [ACP](https://agentclientprotocol.com/protocol/v1/prompt-turn) can report the refusal directly. These paths cover only signals actually received. An open harness can hide the upstream response. Neither an English sentence nor a timeout establishes the cause. The signal contains no response text.

The existing close record points to a trace blob. Its optional `observed.outcome` object records the reason, source and retry deadline. Older traces still read with their existing close status. There is no new event type, format bump or schema migration. The sender's key, signed log, wake digest and referenced trace must be retained for handoff. A copied dashboard snapshot is insufficient.

`no_work` requires a failed close with explicit zero turns, zero tool calls and no events written by the worker during the wake. It cannot certify the absence of arbitrary external effects. Restrict this path to replayable work. A partially completed task needs reconciliation and independent verification.

An unused failed wake with a refusal, missing sign-in or a rate limit without a retry time waits for a new person-triggered wake. The node rebuilds that decision on restart. The proxy interprets Retry-After seconds relative to close time, in Unix milliseconds. Other header forms conservatively prevent automatic retry. The ordinary local backoff may extend a wait. Observe both `held` and `retry_at_ms`.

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
