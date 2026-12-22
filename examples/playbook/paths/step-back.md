# Path: step back

When the same place keeps being fixed, stop fixing it and find the rule nobody wrote down.

**Applies when** the area is a hotspot: three or more fixes in a month, or a revert.

**Verdict from** the check two agents agree on, once it is written and can fail.

The lead can pair two agents for different interpretations or ask one to try both.
Use the work space for comparison. Leave independent validation to a fresh reviewer.

## Steps

1. **Read the fixes side by side.** For each: what broke, what was changed, and what the author
   assumed would always be true. The fixes usually patch one symptom each of a single missing
   rule.
2. **One proposes the rule**, as a sentence that is true or false of the code.
3. **The other attacks it** with a concrete case: inputs and a sequence where the rule as
   written is either broken by today's code or is not what the product wants.
4. **Three rounds.** The proposer tightens the rule or concedes; the attacker tries again. Stop
   at three rounds or when an attack fails twice.
5. **Write the check** for the rule you ended on, at the strongest rung that is cheap here: a
   property if the rule is about values, a model if it is about sequence.
6. **Suggest a repair.** Only after independent reproduction, make the wrong thing
   impossible to write: a type that cannot hold the bad state, a database constraint, an
   assertion at the one place every path goes through. Say which you chose and why.

## Hand back

`stage=claim` when the check fails today: the rule is broken right now. `stage=test` with the rule, the
check and the hardening, on a local branch. If the two of you could not agree on
the rule, record `blocked` and put the disagreement to the person in the main space in three
lines: it is a product decision.

## Stop

Three rounds. A rule that needs a fourth is not understood yet.
