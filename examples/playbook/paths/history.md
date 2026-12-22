# Path: history

Find the rules this area must keep, from what has already gone wrong in it.

**Applies to** every area. It is the first path on a new area, because the rules it writes down
are what the other paths check.

**Verdict from** git, then one check per rule.

## Steps

1. List the commits that touched the area's files and fix, revert or hotfix something. Read each
   diff and its message, and any linked issue.
2. For each, ask what rule the fix restored. Write it as one sentence that is true or false of
   the code: "an invoice is never charged twice", "a deleted note stays deleted after sync".
3. Add the rules stated outright: in documentation, in comments that say never or always, in
   schema constraints, in assertions.
4. For each rule, find the lines that carry it and the check that would fail if it broke. Grade
   the check: none, a test of one case, a property, a model, a proof.
5. For the three riskiest rules with no check, write the test of one case now, and show it can
   fail.
6. Post each rule in map tagged `invariant` using the survey format. Include the area, source, code location and check.

## Hand back

`stage=test` with the number of rules and how many have a check, when every check you wrote passes.
`stage=claim` when a rule from the history does not hold today: the regression came back.

## Stop

Fifty commits read, or fifteen rules written, whichever comes first. More rules than that and
nobody reads them.
