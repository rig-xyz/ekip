#!/usr/bin/env python3
"""Single entry point for the ekip 0.2.3 teams verification bar.

    python3 -IB teams/check/run.py [--ekip <path>] [--base <ref>]

Runs, with one line per check and total time at the end:
  1. Verifier self-test (`selftest.py`, no ekip binary)
  2. Pull-request guards (`guards.py` against `--base`, default `main`)
  3. `conform.py` on every folder under `teams/` except `check/`
  4. All cases in `cases.py`

Exits 0 if every check passes, 1 if any check fails, 2 on usage error.
"""

from __future__ import annotations

import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import cases  # noqa: E402
import conform  # noqa: E402
import guards  # noqa: E402
import selftest  # noqa: E402


def _team_folders() -> list[Path]:
    teams_dir = REPO_ROOT / "teams"
    return sorted(
        p for p in teams_dir.iterdir()
        if p.is_dir() and p.name != "check" and not p.name.startswith(".")
    )


def main(argv: list[str]) -> int:
    ekip_arg = None
    base_ref = "main"
    i = 1
    while i < len(argv):
        if argv[i] == "--ekip" and i + 1 < len(argv):
            ekip_arg = argv[i + 1]
            i += 2
        elif argv[i] == "--base" and i + 1 < len(argv):
            base_ref = argv[i + 1]
            i += 2
        elif argv[i] in ("-h", "--help"):
            print(__doc__)
            return 2
        else:
            print(f"unknown argument: {argv[i]}", file=sys.stderr)
            return 2

    t_all = time.monotonic()
    passed = 0
    failed = 0

    def report(ok: bool, name: str, dt: float, detail: str = "") -> None:
        nonlocal passed, failed
        if ok:
            passed += 1
            suffix = f" — {detail}" if detail else ""
            print(f"PASS {name} ({dt:.2f}s){suffix}", flush=True)
        else:
            failed += 1
            suffix = f": {detail}" if detail else ""
            print(f"FAIL {name} ({dt:.2f}s){suffix}", flush=True)

    # 1. Self-test (no ekip binary)
    t0 = time.monotonic()
    errs = selftest.run_all()
    report(not errs, "selftest", time.monotonic() - t0, errs[0] if errs else "13 monitors + shape + 8 per-shape + guards")

    # 2. PR guards
    t0 = time.monotonic()
    try:
        g_findings = guards.check_op_and_format_guard(REPO_ROOT, base_ref=base_ref) + guards.check_team_folder_limits(REPO_ROOT)
        added, deleted, net = guards.net_ekip_src_lines(REPO_ROOT, base_ref=base_ref)
        report(
            not g_findings,
            "guards",
            time.monotonic() - t0,
            g_findings[0] if g_findings else f"ekip/src +{added} -{deleted} (net {net:+d}, target <= {guards.SLICE_LINE_TARGET})",
        )
    except Exception as exc:
        report(False, "guards", time.monotonic() - t0, str(exc))

    # 3. Conformance on every team folder under teams/ except check/
    try:
        ekip = conform.find_ekip_binary(ekip_arg)
    except Exception as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    for folder in _team_folders():
        t0 = time.monotonic()
        try:
            code, msg = conform.conform(folder, ekip_path=str(ekip))
            first = msg.splitlines()[0] if msg else ""
            if code != 0 and len(msg.splitlines()) > 1:
                first = msg.splitlines()[1].strip()
            report(code == 0, f"conform:{folder.name}", time.monotonic() - t0, "" if code == 0 else first)
        except Exception as exc:
            report(False, f"conform:{folder.name}", time.monotonic() - t0, str(exc))

    # 4. All cases
    for name, fn in cases.CASES.items():
        t0 = time.monotonic()
        try:
            findings = fn(ekip)
        except Exception as exc:
            findings = [f"exception: {exc}"]
        report(not findings, f"case:{name}", time.monotonic() - t0, findings[0] if findings else "")

    total = time.monotonic() - t_all
    print(f"\nSummary: {passed} passed, {failed} failed in {total:.2f}s")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
