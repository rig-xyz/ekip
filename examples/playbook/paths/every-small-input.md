# Path: every small input

Check a rule against every input up to a small size, and every order of calls, instead of a
random sample.

**Applies when** the area has small pure functions or a small object with a few operations, and
the rule can be stated as a function that returns true or false. Most input-handling defects
show up on tiny inputs: the empty string, zero, minus one, a list of one.

**Verdict from** a bounded checker.

| Language | Tool |
|---|---|
| Python | `tla-py` (the package is `tla-python`), or CrossHair |
| TypeScript | `tla-ts` |
| Rust | Kani |
| Any | Z3 directly, for a rule over numbers or a decision table |

These tools are young. Read the tool's own page for agents before you use it, install it only
inside your worktree, and pin the version you used in the evidence.

## Steps

1. Pick the function or the small object. If it reaches the network, the clock or a database,
   this is the wrong path: record `skip`.
2. Write the rule as code: a function with no arguments that returns whether the rule holds in
   the current state, or a statement about the result for all arguments.
3. Run the checker. Note the bounds it used: which numbers, which strings, how long a list, how
   many calls. A pass means the rule holds inside those bounds and says nothing outside them.
4. When it reports a violation, it gives the steps. Run those steps against the real code, with
   no checker involved, and confirm the result. Only then is it a defect.
5. Show the check can fail: break the code once, see the violation reported, put it back.
6. Turn each confirmed violation into an ordinary test in the project's own test framework, so
   it keeps running for people who never install the checker.

## Hand back

`stage=claim` with the steps and the ordinary test. `stage=test` with the rule, the bounds and where the
check lives. `blocked` when the tool cannot translate the code; say which construct stopped it.
Rung: `model` when every case inside the bounds was checked.

## Stop

Three functions or objects. A function the tool cannot handle is dropped after one attempt, not
rewritten to suit the tool.
