"""Offline tests of the mission and independent peer evidence."""

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import launch
import pulse


class Playbook(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name).resolve() / "repo"
        self.repo.mkdir()
        self.git("init", "-b", "main")
        self.base = self.commit("app", "wrong")
        self.git("checkout", "-qb", "qf/red")
        self.red = self.commit("test", "assert right")
        self.git("checkout", "-qb", "qf/green")
        self.green = self.commit("app", "right")
        self.git("checkout", "-q", "main")
        self.rows = []
        for space in ("work", "grid", "changes", "map"):
            self.emit("kernel", space, op="space", name=space)
        for key in ("lead", "author"):
            self.emit(
                "kernel",
                "birth" + key,
                op="agent",
                key=key,
                label="orchestrator" if key == "lead" else "worker",
            )
        self.emit(
            "grid",
            "area",
            grid=1,
            kind="area",
            area="flow",
            files=["app"],
            goal="right",
            rules=["one"],
        )

    def git(self, *args):
        return pulse.git(
            self.repo,
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            *args,
        )

    def commit(self, name, data):
        (self.repo / name).write_text(data)
        self.git("add", name)
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def emit(self, space, eid, by="author", **r):
        self.rows.append(
            {
                "id": eid,
                "by": by,
                "in": space,
                "body": json.dumps(r),
                "tags": [r.get("kind")],
                "at": [1_000 + len(self.rows), 0],
            }
        )

    def project(self):
        return pulse.project(self.repo, self.rows, 5000)

    def change(self, fix=False):
        self.emit(
            "changes",
            "green" if fix else "red",
            kind="change",
            id="new" if fix else "old",
            title="right",
            area="flow",
            path="history",
            base=self.base,
            revision=self.green if fix else self.red,
            stage="repair" if fix else "claim",
            branch="qf/green" if fix else "qf/red",
            test_commit=self.red,
            fix_commit=self.green if fix else None,
            test_path="test",
            command="run one",
            parent="red" if fix else None,
        )

    def check(self, fix=False, plan=True, **overrides):
        req, sha = ("green", self.green) if fix else ("red", self.red)
        who = "peer" + req
        self.emit(
            "kernel",
            "birth" + who,
            "lead",
            op="agent",
            key=who,
            seed=f"REVIEW {req} {sha}",
        )
        if plan:
            self.emit(
                "work",
                "plan" + who,
                who,
                kind="expectation",
                request=req,
                commit=sha,
                source="manual",
                expected="right",
                alternative="wrong",
                probe="contrast",
            )
        r = {
            "kind": "validation",
            "v": 2,
            "request": req,
            "commit": sha,
            "expectation": "plan" + who,
            "scope": "one",
            "command": "run one",
            "result": "ok",
            "control": "control",
            "reason": "contrast",
            "reproduction": "reproduced",
            "intent": "documented",
            "diagnosis": "supported",
            "repair": "verified" if fix else "untested",
            "red": "wrong",
            "green": "right",
            "tests": 1,
            "test_path": "test",
        }
        self.emit("work", "receipt" + who, who, **{**r, **overrides})

    def test_repair(self):
        self.change()
        self.check()
        self.assertEqual(self.project()[1]["options"][0]["why"], "fix")
        self.change(True)
        self.assertEqual([x["why"] for x in self.project()[1]["options"]], ["review"])
        self.check(True)
        data, board, _ = self.project()
        self.assertEqual(data["changes"][1]["decision"], "repaired")
        self.assertTrue(data["changes"][1]["validator"]["preserved"])
        self.assertEqual(board["options"], [])
        self.assertEqual(board["areas"][0]["rules"], ["one"])
        self.assertEqual(board["areas"][0]["goal"], "right")

    def test_changed_test(self):
        self.git("checkout", "-q", "qf/green")
        self.green = self.commit("test", "different")
        self.change()
        self.check()
        self.change(True)
        self.check(True)
        self.assertEqual(self.project()[0]["changes"][1]["decision"], "blocked")

    def test_reject_incomplete(self):
        self.change()
        rows = list(self.rows)
        for kwargs in (
            {"plan": False},
            {"tests": 0},
            {"command": "run another"},
            {"test_path": "app"},
            {"commit": self.green},
        ):
            self.rows = list(rows)
            self.check(**kwargs)
            self.assertEqual(self.project()[0]["changes"][0]["decision"], "waiting")

    def test_question(self):
        self.change()
        self.check(intent="conflicting", question="which?")
        self.assertEqual(self.project()[0]["changes"][0]["decision"], "blocked")

    def test_author_cannot_validate(self):
        self.change()
        self.check()
        for e in self.rows[-2:]:
            e["by"] = "author"
        self.assertEqual(self.project()[0]["changes"][0]["decision"], "waiting")

    def test_duplicate_and_moved(self):
        self.change()
        self.check()
        self.change()
        self.assertEqual(self.project()[0]["changes"][0]["decision"], "fix")
        self.git("branch", "-f", "qf/red", "main")
        self.assertEqual(self.project()[0]["changes"][0]["decision"], "stale")

    def test_a_confirmed_defect_survives_its_id_used_again(self):
        self.change()
        self.check()
        body = json.loads(self.rows[-4]["body"])
        self.assertEqual(body["id"], "old")
        # as coverage on a branch of its own, and as another claim on the first one's branch
        for branch, stage in (("qf/green", "test"), ("qf/red", "claim")):
            self.git("branch", "-f", branch, self.green)
            rows = list(self.rows)
            again = dict(branch=branch, revision=self.green, test_commit=self.green)
            self.emit("changes", "again", **{**body, "stage": stage, **again})
            self.assertEqual(
                [(o["why"], o["commit"]) for o in self.project()[1]["options"]],
                [("review", self.green), ("fix", self.red)],
            )
            self.rows = rows
        # and its own repair closes it
        self.change(True)
        self.check(True)
        self.assertEqual(self.project()[1]["options"], [])

    def test_drift(self):
        self.change()
        self.check()
        self.commit("app", "new")
        data, board, _ = self.project()
        self.assertEqual(data["changes"][0]["decision"], "stale")
        self.assertEqual(board["options"][0]["why"], "changed")

    def test_incomplete_review_reassigned_once(self):
        self.change()
        for i in ("1", "2"):
            key = "reviewer" + i
            self.emit(
                "kernel",
                key,
                "lead",
                op="agent",
                key=key,
                seed="REVIEW red " + self.red,
            )
            self.emit("kernel", "wake" + i, op="wake", agent=key)
            self.assertFalse(self.project()[1]["options"])
            self.emit("kernel", "done" + i, op="close", wake="wake" + i)
            choices = self.project()[1]["options"]
            if i == "1":
                self.assertEqual(choices[0]["attempt"], 2)
            else:
                self.assertFalse(choices)

    def test_handoff_waits_for_reset(self):
        (self.repo / ".ekip/log").mkdir(parents=True)
        pulse.save(self.repo.parent / "installed.json", {"repo": str(self.repo)})
        home = self.repo.parent / "new"
        args = [
            "launch.py",
            "--source",
            str(self.repo),
            "--binary",
            "dummy",
            "--home",
            str(home),
            "--previous",
        ]
        responses = [
            json.dumps(x)
            for x in (
                {"used_today": 40000001},
                {"used_today": 0},
                {"budget": launch.CAP},
                {"budget": launch.CAP},
            )
        ]
        with (
            patch.object(sys, "argv", args),
            patch("launch.cli", side_effect=responses),
            patch("launch.install", return_value=home / "repo"),
            patch("launch.serve", return_value=0) as serve,
            patch("launch.time.sleep") as wait,
        ):
            self.assertEqual(launch.main(), 0)
            wait.assert_called_once()
            serve.assert_called_once()
            self.assertEqual(
                json.loads((home / "budget.json").read_text())["limit"], launch.CAP
            )

    def test_quiet(self):
        _, board, ctx = self.project()
        msg = pulse.signal(board, ctx, 5000)
        ctx.update(previous=msg, last=5000)
        self.assertEqual(pulse.signal(board, ctx, 6000), msg)
        recovery = pulse.signal(board, ctx, 185000)
        self.assertEqual(recovery["reason"], "recover")
        ctx.update(previous=recovery)
        self.assertEqual(pulse.signal(board, ctx, 400000), recovery)
        self.assertNotEqual(pulse.signal(board, ctx, 86400000), recovery)

    def test_checkout_dirty(self):
        (self.repo / "app").write_text("local edits")
        self.assertIn("paused", pulse.sync(self.repo, 900000)["state"])
        with patch("pulse.subprocess.check_output", side_effect=AssertionError):
            self.assertIn("paused", pulse.sync(self.repo, 910000)["state"])

    def test_launch_lock(self):
        with launch.lock(self.repo), self.assertRaises(SystemExit):
            launch.lock(self.repo)


if __name__ == "__main__":
    unittest.main()
