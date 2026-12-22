# Path: properties

Check a rule against thousands of generated inputs instead of the few someone thought of.

**Applies when** the area has functions whose result depends only on their arguments: parsers,
validators, formatters, serialisers, calculations.

**Verdict from** a property-testing library, which also shrinks a failure to its smallest case.

| Language | Library |
|---|---|
| Python | Hypothesis |
| JavaScript, TypeScript | fast-check |
| Rust | proptest |
| Go | `testing/quick`, rapid |
| Java, Kotlin | jqwik |

## Steps

1. Pick three to five functions: the ones outsiders feed, and the ones the area's rules rest on.
2. For each, choose the oracle. The usual ones, in the order to try them:
   - **Round trip.** Parsing what you printed gives back what you had.
   - **A simpler version.** A slow, obvious implementation of ten lines agrees with the real one.
   - **Something conserved.** The parts add up to the whole; sorting keeps every element.
   - **Doing it twice.** Applying it again changes nothing, where that is the intent.
   - **Never crashes.** Any input gives a result or a declared error, never a panic.
3. Write generators for valid input and for input just outside valid: empty, one element, the
   largest size, repeated values, odd characters, negative and zero.
4. Run it. When it fails, let the library shrink the case, then read the smallest failing input
   and decide: is the code wrong, or the property? A wrong property is fixed and noted.
5. Keep each property that passes and can fail as a test in the repository.

## Hand back

`stage=claim` with the shrunk input in the evidence when the code is wrong. `stage=test` with the
properties added when they pass. Rung: `property`.

## Stop

Five functions, or three rounds with no new failure.
