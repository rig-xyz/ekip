"""The quality team's pulse decides what the playbook's does.

Every scenario of `examples/playbook/test_playbook.py` is read by both, and what the team adds is
tested below. When the playbook goes, its scenarios move here.
"""

import importlib.util
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/playbook"))
import test_playbook  # noqa: E402

spec = importlib.util.spec_from_file_location("quality_pulse", ROOT / "teams/quality/pulse.py")
team = importlib.util.module_from_spec(spec)
spec.loader.exec_module(team)

SPACES = {"work": "quality.desk", "grid": "quality.grid", "changes": "quality.changes", "map": "quality.map"}


def as_the_team_writes_it(rows):
    """The same log, with the team's names for its spaces and its lead."""
    out = []
    for row in rows:
        body = json.loads(row["body"])
        if body.get("op") == "space":
            body["name"] = SPACES[body["name"]]
        if body.get("label") == "orchestrator":
            body["label"] = "quality-lead"
        out.append(dict(row, body=json.dumps(body)))
    return out


class SameAsThePlaybook(test_playbook.Playbook):
    def project(self):
        data, board, ctx = super().project()
        ours, _ = self.options()
        self.assertEqual({c["id"]: c["decision"] for c in ours["changes"]}, {c["id"]: c["decision"] for c in data["changes"]})
        self.assertEqual(ours["options"], board["options"])
        return data, board, ctx

    def options(self, now=5000):
        return team.options(self.repo, as_the_team_writes_it(self.rows), now, "grid")

    def cell(self, result, by="author"):
        self.emit("grid", f"cell{len(self.rows)}", by, grid=1, kind="cell", area="flow", path="history", commit=self.base, evidence="a run", result=result)

    def test_a_confirmed_defect_survives_every_later_run_that_found_nothing(self):
        self.change()
        self.check()
        for result in ("nothing", "holds", "skip", "blocked"):
            self.cell(result)
            self.assertEqual([o["why"] for o in self.options()[0]["options"]], ["fix"], result)
        # while somebody is on it, it waits, and comes back when they never finished
        self.cell("started")
        self.assertEqual(self.options()[0]["options"], [])
        self.assertEqual([o["why"] for o in self.options(team.STARTED_MS + 5000)[0]["options"]], ["fix"])

    def test_a_confirmed_defect_survives_its_id_used_again(self):
        self.change()
        self.check()
        fix = self.options()[0]["options"]
        self.assertEqual([(o["why"], o["commit"]) for o in fix], [("fix", self.red)])
        body = json.loads(next(e["body"] for e in self.rows if e["in"] == "changes"))
        # as coverage on a branch of its own, and as another claim on the branch of the first
        for branch, stage in (("qf/green", "test"), ("qf/red", "claim")):
            with self.subTest(stage):
                rows = list(self.rows)
                self.git("branch", "-f", branch, self.green)
                again = dict(body, stage=stage, branch=branch, revision=self.green, test_commit=self.green)
                self.emit("changes", "again", "author", **again)
                self.assertEqual([(o["why"], o["commit"]) for o in self.options()[0]["options"]], [("review", self.green), ("fix", self.red)])
                self.rows[:] = rows
                self.git("branch", "-f", "qf/red", self.red)

    def test_a_kept_defect_is_closed_by_its_own_repair(self):
        self.change()
        self.check()
        body = json.loads(next(e["body"] for e in self.rows if e["in"] == "changes"))
        self.emit("changes", "again", "author", **dict(body, stage="test", revision=self.green, test_commit=self.green, branch="qf/green"))
        self.change(True)
        self.check(True)
        board = self.options()[0]
        self.assertEqual({c["event"]: c["decision"] for c in board["changes"]}["green"], "repaired")
        self.assertEqual([(o["why"], o["event"]) for o in board["options"]], [("review", "again")])

    def test_what_a_stopped_team_had_confirmed_still_stands(self):
        self.change()
        self.check()
        (self.repo / ".ekip/log").mkdir(parents=True)
        self.emit("kernel", "stop1", "person", op="undo", of="birthlead")
        self.emit("kernel", "stop2", "person", op="undo", of="birthpeerred")
        self.emit("kernel", "lead2", "person", op="agent", key="newlead", label="orchestrator")
        log = self.repo / ".ekip/log/a.jsonl"
        log.write_text("".join(json.dumps({"event": e}) + "\n" for e in as_the_team_writes_it(self.rows)) + '{"event": {"id"')
        board, ctx = team.options(self.repo, team.read(self.repo), 5000, "grid")
        self.assertEqual([o["why"] for o in board["options"]], ["fix"])
        self.assertEqual(ctx["lead"], "newlead")

    def test_a_record_that_cannot_be_read_is_named(self):
        self.emit("changes", "torn", kind="change", id="x", title="no more than that")
        board, ctx = self.options()
        self.assertEqual(team.signal(board, ctx, 5000)["unreadable"], ["torn"])

    def test_it_speaks_once_for_each_thing_to_decide(self):
        board, ctx = self.options()
        said = team.signal(board, ctx, 5000)
        ctx.update(previous=said, last=5000)
        self.assertEqual(team.signal(board, ctx, 6000), said)
        again = team.signal(board, ctx, 185000)
        self.assertEqual(again["reason"], "recover")
        ctx.update(previous=again)
        self.assertEqual(team.signal(board, ctx, 400000), again)
        self.assertNotEqual(team.signal(board, ctx, 86400000), again)
        self.change()
        ctx.update(active={"lead"})
        self.assertEqual(team.signal(self.options()[0], ctx, 7000), again)

    def test_a_repository_whose_branch_is_not_called_main(self):
        self.git("branch", "-m", "main", "master")
        self.assertEqual(self.options()[0]["head"], self.base)

    def test_globs(self):
        for glob, yes, no in (("src", "src/a/b.rs", "srcs/a"), ("src/*.rs", "src/a.rs", "src/a/b.rs"), ("**/a?.py", "x/y/ab.py", "x/abc.py")):
            self.assertTrue(team.glob_regex(glob).match(yes), glob)
            self.assertFalse(team.glob_regex(glob).match(no), glob)


if __name__ == "__main__":
    unittest.main()
