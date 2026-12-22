"""Review protocol for independently stated expectations and bounded conclusions."""

import re
import subprocess


def text(row, *keys):
    return all(isinstance(row.get(k), str) and row[k].strip() for k in keys)


def preserved(repo, change, path):
    red, green = change.get("test_commit"), change.get("fix_commit")
    if not all(
        isinstance(s, str) and re.fullmatch("[0-9a-f]{40}", s) for s in (red, green)
    ):
        return False
    if (
        red == green
        or not re.fullmatch(r"[a-zA-Z0-9_./-]+", path)
        or any(p in ("", ".", "..") for p in path.split("/"))
    ):
        return False

    def git(*args):
        return subprocess.check_output(
            ["/usr/bin/git", "--no-replace-objects", "-C", repo, *args],
            stderr=subprocess.DEVNULL,
            timeout=3,
        ).strip()

    try:
        git("merge-base", "--is-ancestor", red, green)
        blobs = [git("ls-tree", rev, "--", path) for rev in (red, green)]
        return blobs[0] == blobs[1] and blobs[0].startswith(
            (b"100644 blob ", b"100755 blob ")
        )
    except (OSError, subprocess.SubprocessError, ValueError):
        return False


def assess(row, plan, repo, change):
    """Only independent testimony. Git checks identity, never test outcomes."""
    if not plan or row.get("v") != 2 or row.get("expectation") != plan["event"]:
        return
    if not text(row, "scope", "command", "result", "control", "reason"):
        return
    if row["command"] != change["command"] or (
        change["stage"] != "test" and row.get("test_path") != change["test_path"]
    ):
        return
    enums = {
        "reproduction": ("reproduced", "passed", "contradicted", "blocked"),
        "intent": ("documented", "inferred", "conflicting", "unknown"),
        "diagnosis": ("supported", "refuted", "unresolved"),
        "repair": ("untested", "verified", "failed", "blocked"),
    }
    if any(row.get(k) not in choices for k, choices in enums.items()):
        return
    count, repro, repair = row.get("tests"), row["reproduction"], row["repair"]
    if type(count) is not int or count < 0 or (not count and repro != "blocked"):
        return
    if row["intent"] in ("conflicting", "unknown") and not text(row, "question"):
        return
    fields = (
        "request",
        "scope",
        "command",
        "result",
        "control",
        "reason",
        "tests",
        *enums,
    )
    report = dict(v=2, plan=plan, **{k: row[k] for k in fields})
    if text(row, "question"):
        report["question"] = row["question"]
    if repair in ("verified", "failed"):
        if repro != "reproduced" or not text(row, "test_path", "red", "green"):
            return
        report.update({k: row[k] for k in ("test_path", "red", "green")})
        report["preserved"] = preserved(repo, change, row["test_path"])
        if not report["preserved"]:
            report["repair"] = repair = "blocked"
            report["gap"] = (
                "Could not confirm an identical test file at ancestor and fix."
            )
    if repro == "blocked" or repair == "blocked":
        verdict = "blocked"
    elif repair == "failed" or repro == "contradicted":
        verdict = "rejected"
    elif row["intent"] in ("unknown", "conflicting"):
        verdict = "question"
    elif repair == "verified":
        verdict = "repaired"
    elif repro == "reproduced":
        verdict = "reproduced"
    else:
        verdict = "passed"
    report["verdict"] = verdict
    return report
