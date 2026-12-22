# Path: permissions

Check that every way in asks who is calling and what they may do, and that input from outside is
treated as hostile.

**Applies when** the area checks who may do what, or takes input across a trust boundary: a
route, a handler, a file upload, a query built from a request.

**Verdict from** a pattern scanner to find candidates, then a real attempt against this code on
your own machine. A scanner's finding alone is never reported.

| Stage | Tool |
|---|---|
| Candidates | Semgrep with its default rules, or CodeQL where it is set up |
| Secrets in the tree | `gitleaks` |
| The attempt | A test through the project's own entry point |

You work only against a copy running in your own worktree or sandbox. Never against a deployed
system, a shared environment or anyone's real account.

## Steps

1. **The table.** List every entry point of the area with: who may call it, what it checks, and
   on which object. Post it in the grid space tagged `reference` and `access` with the
   area's name. The gaps in this table are the first findings: an entry point with no check, or
   a check on the caller but not on the object.
2. **The usual questions**, asked of each entry point:
   - Can one user read or change another user's object by changing an id?
   - Can a lower role reach a higher role's action by calling it directly?
   - Does the check happen on every path in, or only in the interface?
   - Is input used to build a query, a path, a command or a URL without being constrained?
   - Does an error or a log reveal a secret or another user's data?
3. **Run the scanner** on the area's files. Treat each hit as a candidate to confirm or dismiss
   with a reason.
4. **Attempt it.** For each candidate, write a test that makes the request as the wrong user, or
   with the hostile input, and asserts it is refused. If the test fails, the hole is real.

## Hand back

`claimed` with the failing test on a local branch. A real hole is never pushed or put in a pull
request: follow the rule on holes in the paths page and tell the person. `holds` with the access table and the refusal tests you added. Rung: `test`.

## Stop

One pass over the area's entry points. A hole that needs a running deployment to confirm is
recorded as `blocked`, with what you would need.
