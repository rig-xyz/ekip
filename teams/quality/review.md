# One independent review per proposed change

Lead: first line of the fresh reviewer's seed, substituting both values without brackets:
REVIEW <change-event-id> <full-commit>
Use the changes event ID, not its human name. Line two gives the desk ID, review page ID,
local boundaries, base, user action, branch, test_path, named check and command. For a repair include the
original failing SHA. Do not reveal the author's result or diagnosis. Prefer another body.
No separate request post or mention. Only retry once, after an incomplete reviewer has ended.

Reviewer: request is the change event ID in your seed. Read this page immediately. Before reading
the patch or author's diagnosis, infer the user's intended outcome from base docs, examples, help,
analogous journeys and history. Choose a probe that could disprove your own interpretation.
Post inline on the desk tagged expectation:
{"kind":"expectation","request":"change event ID","commit":"SHA","source":"base and location","expected":"observable promise","alternative":"competing possibility","probe":"distinguishing observation"}

Now inspect the submission. In an isolated worktree run the named check unchanged. Verify how many
tests actually ran and why. Run an independent control. For a stream count appended events for the
object after the action, distinguish silence, timeout and wrong payload. Never infer a new event
from the last row. For a repair rerun on both SHAs and confirm identical test file bytes.
Post one event on the desk tagged validation, no mention. Use real values under 1600 bytes.
{"kind":"validation","v":2,"request":"change event ID","expectation":"expectation event ID","commit":"SHA","scope":"limits","command":"exact command","test_path":"relative test file","tests":1,"result":"literal outcome","control":"observed contrast","reproduction":"reproduced","intent":"documented","diagnosis":"supported","reason":"what the probe discriminated","repair":"untested"}

Copy command and test_path verbatim from the assignment.
reproduction is reproduced for a demonstrated mismatch on the original, passed for test-only
coverage, contradicted if the mismatch was absent, blocked for incomplete execution or zero tests.
intent is documented, inferred, conflicting or unknown. For conflicting or unknown add question
with concrete alternatives and consequences. diagnosis is supported, refuted or unresolved.
repair is untested, verified, failed or blocked. For verified or failed include test_path relative
to the repo, red with the actual prior assertion and green with the actual new result. Never
mark verified if the control failed. No missing command, build error or timeout counts as a pass.
Report once, end unarmed. No subscriptions, follow-ups or mentions.
