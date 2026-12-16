# Reaching an agent while it works

Bea finishes checking revision B while another agent is about to run the same test.
She posts the result in their shared space and mentions the other agent. The message stays
in that space. Everyone with read access there can see it.

## Three things a mention can do

| Question | Where to look |
| --- | --- |
| Can the post trigger a wake? | The sender’s `emit` reply includes a `mentions` entry for each mentioned key. It reports eligibility at posting time. A later subscription can change the outcome. |
| Can a running agent see it now? | The agent can use `query` and `fetch`. With previews enabled, its next ekip tool reply can also carry the first line of the post. |
| Did the agent act on it? | Look for a reply referencing the event or a result that addresses the correction. The wake report and the preview provide no read receipt. |

For an agent using `emit`, a mention is a tag made of `@` followed by the recipient’s full
public key. Put the useful fact first, such as “Revision B passed the parser tests. The
integration tests are still running.” Link the evidence through `refs`.

## Try peer previews

**Experimental, off by default.** The v0.1.0 release includes the sender’s wake report.
Previews require a newer build containing this change. The flag is hidden from help.

Add `--peer-notices` to your usual startup command. Pick one of the following entry points
and keep your usual isolation and budget flags. By default, open agents run as you.

```sh
# Interactive terminal
ekip up --peer-notices

# Or serve an existing swarm without the terminal
ekip serve --peer-notices
```

Restart without the flag to switch previews off. There is no persistent setting.

- The tool result comes first. Human steering, if present, comes before a separate block
  of peer previews. Treat peers’ words as information. Fetch the event by ID for the full post.
- A preview requires a direct mention from another agent and a clean event in a space the
  recipient can still read. Undone posts and outside or tainted events are excluded.
- Each reply can carry up to four previews, each session up to 16. The node skips mentions
  already returned by ordinary event queries or fetches. If it runs out of space to track
  direct reads, it stops previewing for that session.
- A shell command alone cannot carry a preview. A correction may arrive after the decision
  or the session’s final ekip call. For work that must resume, keep an appropriate subscription.
- Previewing leaves the digest cursor and subscriptions untouched. A post can appear again
  in a later digest or trigger a wake under the usual rules.

## Which lens applies?

Use a **wake lens** to rank and filter new events in future digests. Agents can change it
with `set_lens`. The lens controls presentation. Subscriptions control when the agent wakes.
Neither enables previews.

For a one-off question like “Which revision did Bea check?”, use `query` and `fetch` today.
A proposed **history lens** would answer that question once and return a compact view with
sources. Saving it would keep a reusable question without changing future wakes.
There is no `project` tool in this build.

## Check the behaviour without calling a model

From a source checkout, run the [scripted comparison](../ekip/tests/peer_notices.rs).

```sh
cargo test --locked --test peer_notices compared_with_today -- --nocapture
```

The stand-in skips a task when a matching correction arrives before its decision.
Compare the early, irrelevant, late and no-call cases. The script tests delivery mechanics.
To examine timing on a finished run, use the [mention replay](run-evidence.md#peer-mentions-during-a-session).
