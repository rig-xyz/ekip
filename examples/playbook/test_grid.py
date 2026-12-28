#!/usr/bin/env python3
"""Tests of the dealer's reading of the grid. No model, no node, no network.

    python3 -I -B examples/playbook/test_grid.py
"""
from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import grid  # noqa: E402

HOUR = 60 * 60 * 1000


class Log:
    """Builds the rows a query of the grid space returns."""

    def __init__(self) -> None:
        self.rows: list[dict] = []
        self.at = 1000

    def post(self, body: dict, by: str = "a") -> None:
        self.at += 1000
        self.rows.append({"event": {"id": f"e{len(self.rows):04d}", "at": [self.at, 0], "by": by, "body": json.dumps(body)}})

    def area(self, name: str, signals: list[str], files: list[str] | None = None, risk: int = 2, **extra) -> None:
        self.post({"grid": 1, "kind": "area", "area": name, "signals": signals, "files": files or [f"src/{name}/**"], "risk": risk, **extra})

    def cell(self, area: str, path: str, result: str, by: str = "a", **extra) -> None:
        self.post({"grid": 1, "kind": "cell", "area": area, "path": path, "result": result, **extra}, by=by)

    def head(self, commits: list[tuple[str, list[str]]]) -> None:
        out = "".join(f"@{h}\n\n" + "".join(f"{f}\n" for f in files) for h, files in commits)
        self.post({"watch": "cmd-1", "command": ["git"], "exit_code": 0, "output": out, "truncated": False}, by="node")

    def state(self, later: int = 0) -> dict:
        return grid.reduce_grid(self.rows, self.at + later)

    def dealt(self, limit: int = 50, later: int = 0) -> list[tuple[str, str, str]]:
        return [(c["area"], c["path"], c["why"]) for c in grid.deal(self.state(later), limit)["cells"]]


class Applies(unittest.TestCase):
    def test_a_path_is_dealt_only_to_an_area_that_carries_its_signal(self) -> None:
        log = Log()
        log.area("billing", ["pure", "state"])
        paths = [p for _, p, _ in log.dealt()]
        self.assertEqual(paths, ["history", "properties", "every-small-input", "state-model"])

    def test_history_applies_to_an_area_with_no_signal(self) -> None:
        log = Log()
        log.area("docs", [])
        self.assertEqual(log.dealt(), [("docs", "history", "empty")])

    def test_the_newest_record_of_an_area_wins_and_a_gone_area_leaves(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.area("billing", ["lockfile"])
        self.assertEqual([p for _, p, _ in log.dealt()], ["history", "advisories"])
        log.area("billing", ["lockfile"], gone=True)
        self.assertEqual(log.dealt(), [])

    def test_riskier_areas_come_first_then_the_order_of_the_paths(self) -> None:
        log = Log()
        log.area("blog", ["pure"], risk=1)
        log.area("billing", ["pure"], risk=3)
        self.assertEqual(
            log.dealt(3),
            [("billing", "history", "empty"), ("billing", "properties", "empty"), ("billing", "every-small-input", "empty")],
        )

    def test_records_of_another_format_and_unreadable_bodies_are_ignored(self) -> None:
        log = Log()
        log.post({"grid": 2, "kind": "area", "area": "future", "signals": []})
        log.rows.append({"event": {"id": "x", "at": [1, 0], "by": "a", "body": "not json"}})
        log.rows.append({"event": {"id": "y", "at": [2, 0], "by": "a", "body": "[1, 2]"}})
        self.assertEqual(log.state()["areas"], [])


class Taking(unittest.TestCase):
    def test_a_started_cell_is_not_dealt_again_until_it_runs_out(self) -> None:
        log = Log()
        log.area("docs", [])
        log.cell("docs", "history", "started")
        self.assertEqual(log.dealt(), [])
        self.assertEqual(grid.deal(log.state(), 5)["in_hand"], 1)
        self.assertEqual(log.dealt(later=3 * HOUR), [("docs", "history", "stalled")])

    def test_a_settled_cell_is_done(self) -> None:
        for result in ("holds", "nothing", "blocked", "skip"):
            log = Log()
            log.area("docs", [])
            log.cell("docs", "history", "started")
            log.cell("docs", "history", result)
            self.assertEqual(log.dealt(later=3 * HOUR), [], result)


class Claims(unittest.TestCase):
    def test_a_claim_is_dealt_for_replay_ahead_of_everything_else(self) -> None:
        log = Log()
        log.area("billing", ["pure"], risk=1)
        log.area("auth", ["permissions"], risk=3)
        log.cell("billing", "properties", "claimed", by="finder")
        first = grid.deal(log.state(), 1)["cells"][0]
        self.assertEqual((first["area"], first["path"], first["why"], first["claimed_by"]), ("billing", "properties", "replay", "finder"))

    def test_the_finder_cannot_confirm_its_own_claim(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "claimed", by="finder")
        log.cell("billing", "properties", "found", by="finder")
        cell = [c for c in log.state()["cells"] if c["path"] == "properties"][0]
        self.assertEqual((cell["state"], cell["why"], cell["self_checked"]), ("claimed", "replay", 1))

    def test_the_finder_cannot_close_its_unconfirmed_claim_with_a_fix(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "claimed", by="finder")
        log.cell("billing", "properties", "fixed", by="finder", change="pull/1")
        cell = [c for c in log.state()["cells"] if c["path"] == "properties"][0]
        self.assertEqual(cell["why"], "replay")

    def test_a_later_run_that_found_nothing_does_not_drop_a_waiting_claim(self) -> None:
        for result in ("holds", "nothing", "blocked", "skip"):
            log = Log()
            log.area("billing", ["pure"])
            log.cell("billing", "properties", "claimed", by="finder")
            log.cell("billing", "properties", "started", by="second")
            log.cell("billing", "properties", result, by="second")
            cell = [c for c in log.state()["cells"] if c["path"] == "properties"][0]
            self.assertEqual((cell["state"], cell["why"], cell["passed_over"]), ("claimed", "replay", 1), result)

    def test_another_writer_confirms_then_the_cell_is_dealt_for_a_fix_then_done(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "claimed", by="finder")
        log.cell("billing", "properties", "found", by="checker")
        self.assertIn(("billing", "properties", "fix"), log.dealt())
        log.cell("billing", "properties", "fixed", by="finder", change="pull/1")
        self.assertNotIn("properties", [p for _, p, _ in log.dealt()])

    def confirmed(self) -> Log:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "claimed", by="finder")
        log.cell("billing", "properties", "found", by="checker", evidence="the red test")
        return log

    def properties(self, log: Log) -> dict:
        return [c for c in log.state()["cells"] if c["path"] == "properties"][0]

    def test_a_later_run_does_not_drop_a_confirmed_defect_nobody_fixed(self) -> None:
        for result in ("holds", "nothing", "blocked", "skip"):
            log = self.confirmed()
            log.cell("billing", "properties", "started", by="second")
            log.cell("billing", "properties", result, by="second")
            cell = self.properties(log)
            self.assertEqual((cell["state"], cell["why"], cell["evidence"], cell["passed_over"]), ("found", "fix", "the red test", 1), result)
            self.assertIn(("billing", "properties", "fix"), log.dealt(), result)
            log.cell("billing", "properties", "fixed", by="fixer", change="pull/1")
            self.assertEqual(self.properties(log)["state"], "fixed", result)
            log.cell("billing", "properties", "holds", by="second")
            self.assertEqual(self.properties(log)["state"], "holds", "once fixed, a later run settles the cell")

    def test_a_confirmed_defect_is_withdrawn_by_anyone_but_its_finder(self) -> None:
        log = self.confirmed()
        log.cell("billing", "properties", "refuted", by="finder")
        self.assertIn(("billing", "properties", "fix"), log.dealt())
        log.cell("billing", "properties", "refuted", by="checker")
        self.assertEqual(self.properties(log)["state"], "refuted")
        self.assertNotIn("properties", [p for _, p, _ in log.dealt()])

    def test_a_second_claim_that_is_refuted_leaves_the_confirmed_defect(self) -> None:
        log = self.confirmed()
        log.cell("billing", "properties", "claimed", by="second")
        self.assertIn(("billing", "properties", "replay"), log.dealt())
        log.cell("billing", "properties", "refuted", by="checker")
        cell = self.properties(log)
        self.assertEqual((cell["state"], cell["why"], cell["evidence"]), ("found", "fix", "the red test"))

    def test_a_second_confirmed_defect_does_not_erase_the_first(self) -> None:
        def two() -> Log:
            log = self.confirmed()
            log.cell("billing", "properties", "claimed", by="second")
            log.cell("billing", "properties", "found", by="checker", evidence="another red test")
            return log

        def dealt(log: Log) -> tuple:
            cell = self.properties(log)
            return cell["state"], cell["why"], cell.get("evidence")

        # the finder of the first cannot withdraw it, whoever found the second
        log = two()
        log.cell("billing", "properties", "refuted", by="finder")
        self.assertEqual(dealt(log), ("found", "fix", "the red test"))
        self.assertIn(("billing", "properties", "fix"), log.dealt())
        # each is closed on its own, by a fix or by someone who did not find it
        for close in ("fixed", "refuted"):
            log = two()
            log.cell("billing", "properties", close, by="checker")
            self.assertEqual(dealt(log), ("found", "fix", "another red test"), close)
            log.cell("billing", "properties", "refuted", by="second")
            self.assertEqual(dealt(log)[:2], ("found", "fix"), "nor can the finder of the second")
            log.cell("billing", "properties", close, by="checker")
            self.assertEqual(self.properties(log)["state"], close)
            self.assertNotIn("properties", [p for _, p, _ in log.dealt()])

    def test_a_refuted_claim_is_done(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "claimed", by="finder")
        log.cell("billing", "properties", "refuted", by="checker")
        self.assertNotIn("properties", [p for _, p, _ in log.dealt()])

    def test_a_verdict_with_no_claim_changes_nothing(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        log.cell("billing", "properties", "found", by="checker")
        self.assertIn(("billing", "properties", "empty"), log.dealt())


class Changes(unittest.TestCase):
    def setUp(self) -> None:
        self.log = Log()
        self.log.head([("c1", ["src/billing/a.py"])])
        self.log.area("billing", ["pure"])
        self.log.area("auth", ["permissions"])
        for area, path in (("billing", "history"), ("billing", "properties"), ("billing", "every-small-input"), ("auth", "history"), ("auth", "permissions")):
            self.log.cell(area, path, "holds")

    def test_the_first_reading_of_the_log_reopens_nothing(self) -> None:
        self.assertEqual(self.log.dealt(), [])

    def test_a_commit_reopens_the_cells_of_the_area_it_touched_and_no_other(self) -> None:
        self.log.head([("c2", ["src/billing/deep/b.py"]), ("c1", ["src/billing/a.py"])])
        self.assertEqual({(a, w) for a, _, w in self.log.dealt()}, {("billing", "changed")})
        self.assertEqual(len(self.log.dealt()), 3)

    def test_a_cell_settled_after_the_commit_stays_done(self) -> None:
        self.log.head([("c2", ["src/billing/b.py"]), ("c1", [])])
        self.log.cell("billing", "history", "holds")
        self.assertEqual([p for _, p, _ in self.log.dealt()], ["properties", "every-small-input"])

    def test_a_skipped_cell_is_not_reopened(self) -> None:
        self.log.cell("billing", "properties", "skip")
        self.log.head([("c2", ["src/billing/b.py"]), ("c1", [])])
        self.assertNotIn("properties", [p for _, p, _ in self.log.dealt()])

    def test_a_log_that_shares_no_commit_with_the_last_one_reopens_everything(self) -> None:
        self.log.head([("z9", ["README.md"])])
        self.assertEqual(len(self.log.dealt()), 5)

    def test_a_file_outside_every_area_reopens_nothing(self) -> None:
        self.log.head([("c2", ["README.md"]), ("c1", [])])
        self.assertEqual(self.log.dealt(), [])


class Globs(unittest.TestCase):
    def match(self, glob: str, path: str) -> bool:
        return bool(grid.glob_regex(glob).match(path))

    def test_two_stars_cross_folders_and_one_does_not(self) -> None:
        self.assertTrue(self.match("src/billing/**", "src/billing/a/b.py"))
        self.assertTrue(self.match("**/billing/*.py", "src/billing/a.py"))
        self.assertTrue(self.match("**/*.sql", "a.sql"))
        self.assertFalse(self.match("src/*.py", "src/billing/a.py"))
        self.assertTrue(self.match("migrations/*billing*", "migrations/004_billing_tax.sql"))

    def test_a_plain_folder_matches_what_is_below_it_and_not_its_neighbour(self) -> None:
        self.assertTrue(self.match("src/billing", "src/billing/a.py"))
        self.assertTrue(self.match("src/billing/", "src/billing/a.py"))
        self.assertFalse(self.match("src/bill", "src/billing/a.py"))

    def test_a_dot_in_a_glob_is_a_dot(self) -> None:
        self.assertFalse(self.match("a.py", "abpy"))


class Output(unittest.TestCase):
    def test_what_is_dealt_is_the_same_twice_so_an_unchanged_grid_posts_nothing(self) -> None:
        log = Log()
        log.area("billing", ["pure"])
        first = grid.deal(log.state(), 6)
        log.post(first)
        state = log.state()
        self.assertEqual(grid.deal(state, 6), state["last_next"])

    def test_the_table_names_every_area_and_marks_a_changed_cell(self) -> None:
        log = Log()
        log.head([("c1", [])])
        log.area("billing", ["pure"], risk=3)
        log.area("docs", [])
        log.cell("billing", "history", "holds")
        log.head([("c2", ["src/billing/x.py"]), ("c1", [])])
        text = grid.render(log.state())
        self.assertIn("billing  r3  H*", text)
        self.assertIn("docs     r2  o", text)

    def test_the_table_says_so_when_there_is_no_map(self) -> None:
        self.assertIn("No areas yet", grid.render(Log().state()))


if __name__ == "__main__":
    unittest.main()
