#!/usr/bin/env bash
# External mechanical claim verifier (runs outside ekip's sealed gate.rs so
# loopback sockets, nested sandbox-exec, cargo-llvm-cov, and cargo-mutants work).
#
# Usage:
#   verify-claim.sh repro  --base <commit> --test <test_name> [--crate verify|ekip] [--patch <diff_file>]
#   verify-claim.sh check  --base <commit> --test <test_name> [--crate verify|ekip] [--patch <diff_file>] [--mutate-file <path>]
#   verify-claim.sh fix    --base <commit> --repro-patch <diff> --repro-test <name> --fix-patch <diff> [--crate verify|ekip]
#
# Outputs a single JSON summary line on stdout.
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

MODE="${1:-}"
shift || true

BASE="HEAD"
TEST_NAME=""
CRATE="verify"
PATCH=""
REPRO_PATCH=""
REPRO_TEST=""
FIX_PATCH=""
MUTATE_FILE=""
RUNS=3
TIMEOUT_SEC=60

while [[ $# -gt 0 ]]; do
  case "$1" in
    --base) BASE="$2"; shift 2 ;;
    --test) TEST_NAME="$2"; shift 2 ;;
    --crate) CRATE="$2"; shift 2 ;;
    --patch) PATCH="$2"; shift 2 ;;
    --repro-patch) REPRO_PATCH="$2"; shift 2 ;;
    --repro-test) REPRO_TEST="$2"; shift 2 ;;
    --fix-patch) FIX_PATCH="$2"; shift 2 ;;
    --mutate-file) MUTATE_FILE="$2"; shift 2 ;;
    --runs) RUNS="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$MODE" ]]; then
  echo "usage: $0 <repro|check|fix> [options]" >&2
  exit 2
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
BASE_SHA="$(git -C "$REPO_ROOT" rev-parse "$BASE")"
TMP_BASE="/private/tmp/ekip-verify-claim-$$-$(date +%s)"
SHARED_TARGET="${EKIP_VERIFY_TARGET:-/private/tmp/ekip-verify-target}"
mkdir -p "$TMP_BASE" "$SHARED_TARGET"
trap 'rm -rf "$TMP_BASE"' EXIT

# Clean disposable checkout at pinned BASE_SHA (no tampering with caller's tree).
git -C "$REPO_ROOT" archive "$BASE_SHA" | tar -x -C "$TMP_BASE"

# When no --patch is given, capture current working-tree diff of verify/ (and ekip/ for fix mode).
if [[ -z "$PATCH" && "$MODE" != "fix" ]]; then
  PATCH="$TMP_BASE/_worktree.patch"
  git -C "$REPO_ROOT" diff "$BASE_SHA" -- verify/ > "$PATCH"
  # Also include untracked files inside verify/
  while IFS= read -r rel; do
    [[ -z "$rel" ]] && continue
    mkdir -p "$TMP_BASE/$(dirname "$rel")"
    cp "$REPO_ROOT/$rel" "$TMP_BASE/$rel"
  done < <(git -C "$REPO_ROOT" ls-files --others --exclude-standard -- verify/)
fi

apply_patch() {
  local p="$1"
  if [[ -n "$p" && -s "$p" ]]; then
    git -C "$TMP_BASE" init -q
    git -C "$TMP_BASE" apply --whitespace=nowarn "$p"
  fi
}

run_cargo_test() {
  local crate="$1"
  local tname="$2"
  local manifest="$TMP_BASE/verify/Cargo.toml"
  [[ "$crate" == "ekip" ]] && manifest="$TMP_BASE/Cargo.toml"
  CARGO_TARGET_DIR="$SHARED_TARGET" cargo test --manifest-path "$manifest" "$tname" -- --nocapture
}

case "$MODE" in
  repro)
    [[ -n "$TEST_NAME" ]] || { echo "repro requires --test <name>" >&2; exit 2; }
    apply_patch "$PATCH"
    # Verify builds cleanly
    manifest="$TMP_BASE/verify/Cargo.toml"
    [[ "$CRATE" == "ekip" ]] && manifest="$TMP_BASE/Cargo.toml"
    if ! CARGO_TARGET_DIR="$SHARED_TARGET" cargo test --manifest-path "$manifest" --no-run >/dev/null 2>"$TMP_BASE/build.err"; then
      python3 -c 'import json,sys; print(json.dumps({"mode":"repro","verdict":"compile_failed","base":sys.argv[1],"test":sys.argv[2],"error":open(sys.argv[3]).read()[-1500:]}))' "$BASE_SHA" "$TEST_NAME" "$TMP_BASE/build.err"
      exit 1
    fi
    # Must fail deterministically RUNS times in a row (certifies Reproduced only — NOT Confirmed bug).
    fails=0
    last_out=""
    for i in $(seq 1 "$RUNS"); do
      if run_cargo_test "$CRATE" "$TEST_NAME" >"$TMP_BASE/run_$i.log" 2>&1; then
        last_out="$TMP_BASE/run_$i.log"
      else
        fails=$((fails + 1))
        last_out="$TMP_BASE/run_$i.log"
      fi
    done
    if [[ "$fails" -eq "$RUNS" ]]; then
      python3 -c 'import json,sys; print(json.dumps({"mode":"repro","verdict":"reproduced","note":"Deterministic failure only; requires cited §INV-* and cross-model Skeptic confirmation.","base":sys.argv[1],"test":sys.argv[2],"runs":int(sys.argv[3]),"fails":int(sys.argv[4]),"tail":open(sys.argv[5]).read()[-1200:]}))' "$BASE_SHA" "$TEST_NAME" "$RUNS" "$fails" "$last_out"
      exit 0
    else
      python3 -c 'import json,sys; print(json.dumps({"mode":"repro","verdict":"not_reproduced","base":sys.argv[1],"test":sys.argv[2],"runs":int(sys.argv[3]),"fails":int(sys.argv[4]),"tail":open(sys.argv[5]).read()[-1200:]}))' "$BASE_SHA" "$TEST_NAME" "$RUNS" "$fails" "$last_out"
      exit 1
    fi
    ;;

  check)
    [[ -n "$TEST_NAME" ]] || { echo "check requires --test <name>" >&2; exit 2; }
    apply_patch "$PATCH"
    manifest="$TMP_BASE/verify/Cargo.toml"
    [[ "$CRATE" == "ekip" ]] && manifest="$TMP_BASE/Cargo.toml"
    CARGO_TARGET_DIR="$SHARED_TARGET" cargo clippy --manifest-path "$manifest" --all-targets -- -D warnings >/dev/null 2>"$TMP_BASE/clippy.err" || {
      python3 -c 'import json,sys; print(json.dumps({"mode":"check","verdict":"clippy_failed","base":sys.argv[1],"error":open(sys.argv[2]).read()[-1500:]}))' "$BASE_SHA" "$TMP_BASE/clippy.err"
      exit 1
    }
    passes=0
    start_ts=$(python3 -c 'import time; print(int(time.time()*1000))')
    for i in $(seq 1 "$RUNS"); do
      if run_cargo_test "$CRATE" "$TEST_NAME" >"$TMP_BASE/run_$i.log" 2>&1; then
        passes=$((passes + 1))
      else
        python3 -c 'import json,sys; print(json.dumps({"mode":"check","verdict":"test_failed","base":sys.argv[1],"test":sys.argv[2],"run":int(sys.argv[3]),"tail":open(sys.argv[4]).read()[-1200:]}))' "$BASE_SHA" "$TEST_NAME" "$i" "$TMP_BASE/run_$i.log"
        exit 1
      fi
    done
    end_ts=$(python3 -c 'import time; print(int(time.time()*1000))')
    elapsed_ms=$((end_ts - start_ts))
    mutants_note="not_run"
    if [[ -n "$MUTATE_FILE" ]] && command -v cargo-mutants >/dev/null 2>&1; then
      if CARGO_TARGET_DIR="$SHARED_TARGET" cargo mutants --manifest-path "$TMP_BASE/Cargo.toml" --file "$MUTATE_FILE" --timeout 30 --no-shuffle --output "$TMP_BASE/mutants" >/dev/null 2>&1; then
        mutants_note="ran"
      else
        mutants_note="ran_with_findings"
      fi
    fi
    python3 -c 'import json,sys; print(json.dumps({"mode":"check","verdict":"passed","base":sys.argv[1],"test":sys.argv[2],"runs":int(sys.argv[3]),"elapsed_ms":int(sys.argv[4]),"mutants":sys.argv[5]}))' "$BASE_SHA" "$TEST_NAME" "$passes" "$elapsed_ms" "$mutants_note"
    ;;

  fix)
    [[ -n "$REPRO_TEST" && -n "$FIX_PATCH" ]] || { echo "fix requires --repro-test and --fix-patch" >&2; exit 2; }
    [[ -n "$REPRO_PATCH" ]] && apply_patch "$REPRO_PATCH"
    apply_patch "$FIX_PATCH"
    CARGO_TARGET_DIR="$SHARED_TARGET" cargo clippy --manifest-path "$TMP_BASE/Cargo.toml" --locked --all-targets -- -D warnings >/dev/null 2>"$TMP_BASE/clippy.err" || {
      python3 -c 'import json,sys; print(json.dumps({"mode":"fix","verdict":"clippy_failed","error":open(sys.argv[1]).read()[-1500:]}))' "$TMP_BASE/clippy.err"
      exit 1
    }
    for i in $(seq 1 "$RUNS"); do
      if ! run_cargo_test "$CRATE" "$REPRO_TEST" >"$TMP_BASE/fix_$i.log" 2>&1; then
        python3 -c 'import json,sys; print(json.dumps({"mode":"fix","verdict":"repro_still_fails","run":int(sys.argv[1]),"tail":open(sys.argv[2]).read()[-1200:]}))' "$i" "$TMP_BASE/fix_$i.log"
        exit 1
      fi
    done
    python3 -c 'import json,sys; print(json.dumps({"mode":"fix","verdict":"prevented","base":sys.argv[1],"repro_test":sys.argv[2],"runs":int(sys.argv[3])}))' "$BASE_SHA" "$REPRO_TEST" "$RUNS"
    ;;

  *)
    echo "unknown mode: $MODE (expected repro|check|fix)" >&2
    exit 2
    ;;
esac
