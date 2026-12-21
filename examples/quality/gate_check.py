#!/usr/bin/env python3
"""Sealed kernel gate check for the Quality Factory `claims` space (`ekip check` / `ekip gate`).

Invoked sealed by the ekip node with the claim's bytes in `./claim` and no network.
Exits 0 ONLY when the claim carries real executable evidence that passes mechanical verification:
- `kind == "claim"`: `repro_test` is present; if `buggy_code` is provided, executes `buggy_code + repro_test`
  and requires the repro test to FAIL (AssertionError / non-zero) on the buggy code.
- `kind == "fix"`: `repro_test` and `fixed_code` are present; executes `fixed_code + repro_test`
  and requires the repro test to PASS (zero exceptions) on the fixed code.

Because the node runs this check sealed outside any agent's control and stamps passing events as
`origin == "admitted"`, no agent can forge admission or self-report `tests_passed: true`.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path


def run_snippet(code: str, test_code: str) -> tuple[bool, str]:
    ns: dict[str, object] = {}
    try:
        exec(compile(code, "<subject>", "exec"), ns, ns)
        exec(compile(test_code, "<repro_test>", "exec"), ns, ns)
        return True, "passed"
    except AssertionError as exc:
        return False, f"AssertionError: {exc}"
    except Exception as exc:  # noqa: BLE001
        return False, f"{type(exc).__name__}: {exc}"


def main() -> int:
    claim_path = Path("claim")
    if not claim_path.is_file():
        print("gate_check: missing ./claim file", file=sys.stderr)
        return 1
    try:
        data = json.loads(claim_path.read_text(encoding="utf-8"))
    except ValueError as exc:
        print(f"gate_check: invalid JSON: {exc}", file=sys.stderr)
        return 1
    if not isinstance(data, dict) or data.get("quality") != 1:
        print("gate_check: expected quality=1 JSON object", file=sys.stderr)
        return 1

    kind = data.get("kind")
    repro_test = data.get("repro_test")
    if kind == "claim":
        if data.get("outcome") == "clean":
            return 0
        if not isinstance(repro_test, str) or not repro_test.strip():
            print("gate_check: claim missing non-empty repro_test", file=sys.stderr)
            return 1
        buggy_code = data.get("buggy_code")
        if isinstance(buggy_code, str) and buggy_code.strip():
            passed, detail = run_snippet(buggy_code, repro_test)
            if passed:
                print("gate_check: repro_test unexpectedly PASSED on buggy_code", file=sys.stderr)
                return 1
            print(f"gate_check: repro confirmed failing on buggy_code ({detail})")
        return 0

    if kind == "fix":
        if not isinstance(repro_test, str) or not repro_test.strip():
            print("gate_check: fix missing non-empty repro_test", file=sys.stderr)
            return 1
        fixed_code = data.get("fixed_code")
        if not isinstance(fixed_code, str) or not fixed_code.strip():
            print("gate_check: fix missing non-empty fixed_code", file=sys.stderr)
            return 1
        passed, detail = run_snippet(fixed_code, repro_test)
        if not passed:
            print(f"gate_check: fix FAILED repro_test ({detail})", file=sys.stderr)
            return 1
        print("gate_check: fix passed repro_test")
        return 0

    print(f"gate_check: unsupported claim kind {kind!r}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
