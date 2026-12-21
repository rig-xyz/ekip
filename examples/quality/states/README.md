# Living Saved States (`states/`)

A **Stateful User** is not a long bespoke prompt—it is a compact JSON state file paired with one universal persona (`personas/stateful-user.md`).

Each state file captures a hard-to-reach account or system condition (age, legacy upgrade, pending offline edits, flaky network, multi-device clock skew) plus a `learned[]` list that agents append to across runs. Once saved, 0-token replay scripts and parallel small models can sweep all states against every new release in minutes.

## Example States Included
- `u01-new-account.json` — clean onboarding baseline
- `u02-upgraded-legacy.json` — multi-year account upgraded across schema versions with legacy items
- `u03-offline-flaky.json` — pending offline writes + intermittent 20s network drops
- `u04-multi-device-skew.json` — two concurrent devices with 95s clock skew
