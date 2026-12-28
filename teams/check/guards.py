#!/usr/bin/env python3
"""Pull-request guards for ekip 0.2.3 teams.

    python3 -IB teams/check/guards.py [--base main] [--repo <path>]

Checks:
  1. Fails if the diff against `--base` adds an unapproved variant to `pub enum Op`
     (ekip/src/kernel.rs) or makes an unapproved change to `pub const FORMAT`
     (ekip/src/lib.rs) while touching team code. Approved non-team release exceptions
     are listed explicitly in `APPROVED_OP_VARIANTS` and `APPROVED_FORMAT_CHANGES`.
  2. Fails if any folder under `teams/` other than `teams/check/` has more than
     10 files or more than 64 KB (65,536 bytes) total.
  3. Prints, without failing, the net lines added under `ekip/src` against `--base`
     (700-line target for the slice).

Exits 0 if all enforced guards pass, 1 if any guard fails, 2 on usage/git error.
"""

from __future__ import annotations

import re
import subprocess as sp
import sys
from pathlib import Path

MAX_TEAM_FILES = 10
MAX_TEAM_BYTES = 64 * 1024
SLICE_LINE_TARGET = 700

# Approved non-team log records and format changes carried in a release alongside team work,
# mapped to the release that carried them. Any other addition or format bump still fails.
APPROVED_OP_VARIANTS: dict[str, str] = {
    "NoCeiling": "0.2.3",
}
APPROVED_FORMAT_CHANGES: dict[tuple[int, int], str] = {
    (3, 4): "0.2.3",
}


def _git(repo: Path, *args: str, check: bool = True) -> sp.CompletedProcess[str]:
    return sp.run(["git", *args], cwd=repo, capture_output=True, text=True, check=check)


def extract_op_variants(rust_src: str) -> set[str]:
    """Extract top-level variant names from `pub enum Op { ... }` in kernel.rs."""
    m = re.search(r"pub\s+enum\s+Op\s*\{", rust_src)
    if not m:
        return set()
    i = m.end()
    depth = 1
    body_chars: list[str] = []
    in_line_comment = False
    while i < len(rust_src) and depth > 0:
        ch = rust_src[i]
        nxt = rust_src[i + 1] if i + 1 < len(rust_src) else ""
        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
                body_chars.append("\n")
            i += 1
            continue
        if ch == "/" and nxt == "/":
            in_line_comment = True
            i += 2
            continue
        if ch == "{":
            depth += 1
            body_chars.append(ch)
        elif ch == "}":
            depth -= 1
            if depth > 0:
                body_chars.append(ch)
        elif depth == 1:
            body_chars.append(ch)
        i += 1

    # Strip nested `{ ... }` blocks (struct variant fields) at depth > 1; we only kept depth == 1 chars
    # plus `{`/`}` markers, so match identifiers that start a variant line at depth 1.
    top = "".join(body_chars)
    variants: set[str] = set()
    for line in top.splitlines():
        s = line.strip()
        if not s or s.startswith("#") or s.startswith("}"):
            continue
        vm = re.match(r"^([A-Z][A-Za-z0-9_]*)\b", s)
        if vm:
            variants.add(vm.group(1))
    return variants


def extract_format_version(rust_src: str) -> int | None:
    m = re.search(r"pub\s+const\s+FORMAT\s*:\s*u64\s*=\s*(\d+)\s*;", rust_src)
    return int(m.group(1)) if m else None


def touches_team_code(changed_files: list[str]) -> bool:
    for rel in changed_files:
        p = rel.replace("\\", "/")
        if p.startswith("teams/") and not p.startswith("teams/check/"):
            return True
        if p.startswith("ekip/src/"):
            name = Path(p).name.lower()
            if "team" in name or name == "starter.rs":
                return True
    return False


def unapproved_op_additions(
    old_src: str,
    new_src: str,
    *,
    approved: dict[str, str] = APPROVED_OP_VARIANTS,
) -> list[str]:
    old_ops = extract_op_variants(old_src)
    new_ops = extract_op_variants(new_src)
    return sorted(op for op in (new_ops - old_ops) if op not in approved)


def unapproved_format_change(
    old_src: str,
    new_src: str,
    *,
    approved: dict[tuple[int, int], str] = APPROVED_FORMAT_CHANGES,
) -> tuple[int | None, int | None] | None:
    old_fmt = extract_format_version(old_src)
    new_fmt = extract_format_version(new_src)
    if old_fmt == new_fmt:
        return None
    if old_fmt is not None and new_fmt is not None and (old_fmt, new_fmt) in approved:
        return None
    return (old_fmt, new_fmt)


def check_op_and_format_guard(repo: Path, base_ref: str = "main") -> list[str]:
    findings: list[str] = []
    res = _git(repo, "diff", "--name-only", base_ref, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"git diff against {base_ref!r} failed: {res.stderr.strip()}")
    changed = [ln.strip() for ln in res.stdout.splitlines() if ln.strip()]
    if not touches_team_code(changed):
        return findings

    # Check Op enum variants in ekip/src/kernel.rs
    kernel_path = repo / "ekip" / "src" / "kernel.rs"
    if "ekip/src/kernel.rs" in changed and kernel_path.is_file():
        base_kernel = _git(repo, "show", f"{base_ref}:ekip/src/kernel.rs", check=False)
        if base_kernel.returncode == 0:
            added = unapproved_op_additions(
                base_kernel.stdout,
                kernel_path.read_text(encoding="utf-8"),
            )
            if added:
                findings.append(
                    f"team diff adds unapproved Op variant(s) in ekip/src/kernel.rs: {', '.join(added)}"
                )

    # Check FORMAT constant in ekip/src/lib.rs
    lib_path = repo / "ekip" / "src" / "lib.rs"
    if "ekip/src/lib.rs" in changed and lib_path.is_file():
        base_lib = _git(repo, "show", f"{base_ref}:ekip/src/lib.rs", check=False)
        if base_lib.returncode == 0:
            change = unapproved_format_change(
                base_lib.stdout,
                lib_path.read_text(encoding="utf-8"),
            )
            if change is not None:
                old_fmt, new_fmt = change
                findings.append(
                    f"team diff makes unapproved FORMAT change in ekip/src/lib.rs ({old_fmt} -> {new_fmt})"
                )

    return findings


def check_team_folder_limits(
    repo: Path,
    *,
    max_files: int = MAX_TEAM_FILES,
    max_bytes: int = MAX_TEAM_BYTES,
) -> list[str]:
    findings: list[str] = []
    teams_dir = repo / "teams"
    if not teams_dir.is_dir():
        return findings
    for entry in sorted(teams_dir.iterdir()):
        if not entry.is_dir() or entry.name == "check" or entry.name.startswith("."):
            continue
        files = [p for p in entry.rglob("*") if p.is_file() and not p.name.startswith(".")]
        total_bytes = sum(p.stat().st_size for p in files)
        if len(files) > max_files:
            findings.append(
                f"teams/{entry.name}: {len(files)} files exceeds limit of {max_files}"
            )
        if total_bytes > max_bytes:
            findings.append(
                f"teams/{entry.name}: {total_bytes} bytes exceeds limit of {max_bytes} bytes (64 KB)"
            )
    return findings


def net_ekip_src_lines(repo: Path, base_ref: str = "main") -> tuple[int, int, int]:
    res = _git(repo, "diff", "--numstat", base_ref, "--", "ekip/src", check=False)
    if res.returncode != 0:
        return 0, 0, 0
    added = 0
    deleted = 0
    for line in res.stdout.splitlines():
        parts = line.split("\t")
        if len(parts) < 3 or parts[0] == "-" or parts[1] == "-":
            continue
        added += int(parts[0])
        deleted += int(parts[1])
    return added, deleted, added - deleted


def main(argv: list[str]) -> int:
    if any(a in ("-h", "--help") for a in argv[1:]):
        print(__doc__)
        return 2
    base_ref = "main"
    repo = Path(__file__).resolve().parent.parent.parent
    args = argv[1:]
    i = 0
    while i < len(args):
        if args[i] == "--base" and i + 1 < len(args):
            base_ref = args[i + 1]
            i += 2
        elif args[i] == "--repo" and i + 1 < len(args):
            repo = Path(args[i + 1]).resolve()
            i += 2
        else:
            print(f"unknown argument: {args[i]}", file=sys.stderr)
            return 2

    try:
        op_findings = check_op_and_format_guard(repo, base_ref=base_ref)
        folder_findings = check_team_folder_limits(repo)
        added, deleted, net = net_ekip_src_lines(repo, base_ref=base_ref)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    print(f"ekip/src net lines vs {base_ref}: +{added} -{deleted} = net {net:+d} (target <= {SLICE_LINE_TARGET})")
    all_findings = op_findings + folder_findings
    if all_findings:
        print("FAILED pull-request guards:")
        for f in all_findings:
            print(f"  - {f}")
        return 1
    print("PASS pull-request guards")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
