# `teams/check/` — Release verification bar for ekip 0.2.3 teams

**Command** (exits non-zero on any failure, including when piped; ~45s sequential, ~9s with `--jobs 12`):
```bash
EKIP_BIN=target/debug/ekip python3 -IB teams/check/run.py [--jobs 12]
```

**What it proves (11 properties + per-shape checks, offline, no model calls):**
1. **Atomic live add** — `conform:<team>`, `bad_config_folder`, `failed_add_rolls_back_watches`, `partial_add_rollback`
2. **Budget/limits/orchestrator untouched & spent budget** — `conform:<team>`, `budget_notice`, `spent_budget_holds_and_quotes`, `spend_per_team`, `quiet_start`
3. **Multi-team isolation** — `conform:<team>`, `prefix_team_names`, `stop_leaves_dotted_agent`, `forged_team_mark`, `person_post_with_team_tags`
4. **Fallback notice** — `fallback_notice`, `wrong_model_name`, `build_shared_harnesses`, `monitors.fallback_notices_valid`
5. **Clean stop** — `conform:<team>`, `stop_while_running`, `up_team_failed_leaves_nothing`, `monitors.stopped_team_stays_quiet`
6. **Stopped stays stopped after restart** — `conform:<team>`, `monitors.stopped_team_stays_quiet`
7. **Restart preservation & auto-resume** — `conform:<team>`, `add_during_restart`, `restart_resumes_lost_session`, `restart_ignores_capped_session`, `restart_ignores_failed_session`, `restart_keeps_stopped_team_stopped`, `restart_bounds_repeated_cutoffs`, `restart_skips_pre_upgrade_loss`, `restart_repeated_up_wakes_once`, `restart_bounds_zero_counter_close`, `monitors.no_duplicate_live_team_resources`
8. **Duplicate add is a no-op** — `conform:<team>`, `concurrent_add`
9. **Sessions & watches** — `conform:<team>`, `failed_session_visible`, `failed_role_words_after_restart`, `first_wake_without_wakes_on`, `script_watches_slash_and_dash`, `monitors.*`
10. **Resume without dupes** — `conform:<team>`, `readd_waiting_for`, `readd_unfinished`
11. **Export round-trip** — `export_all_eight_teams`, `export_overrides_and_fallback`, `export_words_only_and_no_history`, `export_drops_person_watch_on_team_space`

**What it cannot prove offline (live-run checklist — requires real harnesses/models on all 8 teams):**
- Real model instruction-following, tool use, and output quality on `build`, `content`, `debate`, `fanout`, `hillclimb`, `mesh`, `quality`, and `reviewer`.
- Real harness auth/sign-in flows, ACP wire quirks, rate limits, wall-clock latency, and token/cost budgets under live providers.

---

## Scripts

| Script | What it decides | Plan properties |
|---|---|---|
| `run.py` | Single entry point for PR checks and local runs (self-test, guards, conformance for all 8 teams, all cases). | All |
| `selftest.py` | Offline self-test (no ekip binary): feeds every monitor, `shape.diff_shapes`, and all 8 per-shape checks one passing and one violating input. | Verifier bar |
| `conform.py` | The one offline test for any team folder (< 5s): disposable swarm (`up --make`), stand-in bodies, live `serve`, atomic add, budget/limit invariance, duplicate add no-op, canary isolation, `teams --json`, stop + trigger, node restart + trigger, re-add without dupes, fresh-swarm shape comparison, `ekip verify`, per-shape checks, and log monitors. | 1, 2, 3, 5, 6, 7, 8, 9, 10, Step 5 |
| `monitors.py` | Log-level invariants over `<swarm>/.ekip/log` (and `--state <dir>`): hash chains, refs, sessions closing once, no overlapping sessions, undone agents and stopped teams staying quiet, no watches firing after stop, valid `#main` `team`+`fallback` JSON notices, and no duplicate team spaces/agents/repeating subs. | 4, 5, 6, 7, 9, 10 |
| `shape.py` | Extracts and compares normalised team shapes across swarms or folders (roles, bodies, models, normalised seeds, spaces, items, watches, standing subs). | Step 5, 11 |
| `shapes.py` | Per-shape checks for all 8 index teams (`build`, `content`, `debate`, `fanout`, `hillclimb`, `mesh`, `quality`, `reviewer`). | Per-shape table |
| `cases.py` | Edge-case, adversarial, Step 1 / Step 7, and Property 11 export checks. | 1–11, per-shape |
| `standin.py` | Offline `--open` and `--acp` stand-in body used by `conform.py` and `cases.py` (supports usage/token reporting, zero-counter `ended`/`capped` closes, and harness refusals in `--acp` mode). | — |
| `guards.py` | PR growth guard: no unapproved `Op` variants or `FORMAT` change in team diffs (approved non-team release exceptions live in named lists `APPROVED_OP_VARIANTS` and `APPROVED_FORMAT_CHANGES`, each mapped to its release — currently `0.2.3`: `NoCeiling` and `3 -> 4`, so any unapproved addition still fails); `<= 10` files and `<= 64 KB` per team folder; reports net `ekip/src` lines without failing. | PR guards |
