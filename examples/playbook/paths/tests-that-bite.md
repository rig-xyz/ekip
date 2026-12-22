# Path: tests that bite

Find out whether the area's tests would notice if the code were wrong.

**Applies when** the area has tests.

**Verdict from** a mutation tool. It changes the code in small ways and reports the changes no
test noticed.

| Language | Tool |
|---|---|
| Rust | `cargo-mutants` |
| JavaScript, TypeScript | Stryker |
| Python | `mutmut` |
| Go | `gremlins` |
| Java | PIT |

## Steps

1. Run the tool on the area's files only. A whole-repository run takes hours and teaches less.
2. Read the survivors: the changes that no test caught. Sort them into three piles. Changes that
   make no difference to behaviour, which you ignore. Changes in code that does not matter. And
   changes that break a rule of the area, which are the ones to act on.
3. For each in the third pile, write the test that catches it. The test states the rule, not the
   mutant: "a refund never exceeds the charge", not "line 40 uses less-than".
4. Run the tool again on those files and confirm the survivors are gone.
5. If a survivor shows the code is wrong today, not only untested, that is a defect: write the
   replay and claim it.

## Hand back

`stage=test` with the count of survivors before and after, and the tests you added on a local
branch. `stage=claim` when a survivor exposed a real defect.

## Stop

The twenty survivors that matter most. Never chase the score: a suite that kills every mutant
with tests that restate the code is worse than the one you started with.
