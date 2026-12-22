# Path: advisories

Find the published vulnerabilities this code can actually reach, and upgrade past them.

**Applies when** the area holds a lockfile or a dependency manifest.

**Verdict from** an advisory scanner, then a demonstration.

| Ecosystem | Scanner |
|---|---|
| Any | `osv-scanner` |
| Rust | `cargo audit` |
| Go | `govulncheck`, which also says whether the flawed code is called |
| JavaScript | `npm audit`, `pnpm audit` |
| Python | `pip-audit` |

## Steps

1. Run the scanner on the lockfile. Keep its output.
2. For each advisory, decide whether the code reaches the flaw: is the affected function called,
   with input an outsider controls? Read the advisory's description of the flaw, not only its
   score. Most advisories on most projects are not reachable; say so with the reason.
3. For a reachable one, write the smallest demonstration against this codebase: a test that
   feeds the bad input through the project's own entry point and shows the effect.
4. Upgrade to the first version without the flaw. Run the whole test suite. If the upgrade
   breaks the build or the tests, fix the call sites in the same change.
5. Unreachable advisories with a clean upgrade go together in one change, with no
   demonstration needed, and the suite as the check.

## Hand back

`fixed` with the pull request when an upgrade is open. `claimed` when a reachable flaw has a
demonstration and no clean upgrade exists; the demonstration stays on a local branch. `holds` when the scanner is clean or everything
flagged is unreachable; list the reasons in the evidence.

## Stop

One pass over the scanner's output. Do not chase a major version migration here: record it as
`blocked` with what it would take.
