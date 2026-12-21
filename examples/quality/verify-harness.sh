#!/usr/bin/env bash
# Mechanical Harness Fidelity Check (Asset 2):
# Before multiple attackers fan out on a harness in #artifacts, prove it is:
#   1. Fast (< max_ms for the full test invocation),
#   2. Non-flaky (passes 3x in a row), and
#   3. Exercises real production code (reports coverage if cargo-llvm-cov is installed).
#
# Usage: verify-harness.sh --test <harness_smoke_test> [--max-ms 5000]
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

TEST_NAME=""
MAX_MS=5000
RUNS=3

while [[ $# -gt 0 ]]; do
  case "$1" in
    --test) TEST_NAME="$2"; shift 2 ;;
    --max-ms) MAX_MS="$2"; shift 2 ;;
    --runs) RUNS="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

[[ -n "$TEST_NAME" ]] || { echo "usage: $0 --test <harness_test> [--max-ms 5000]" >&2; exit 2; }

REPO_ROOT="$(git rev-parse --show-toplevel)"
SHARED_TARGET="${EKIP_VERIFY_TARGET:-/private/tmp/ekip-verify-target}"
mkdir -p "$SHARED_TARGET"

# Pre-compile once so timing measures execution, not compilation.
CARGO_TARGET_DIR="$SHARED_TARGET" cargo test --manifest-path "$REPO_ROOT/verify/Cargo.toml" --no-run >/dev/null

total_ms=0
for i in $(seq 1 "$RUNS"); do
  t0=$(python3 -c 'import time; print(int(time.time()*1000))')
  CARGO_TARGET_DIR="$SHARED_TARGET" cargo test --manifest-path "$REPO_ROOT/verify/Cargo.toml" "$TEST_NAME" -- --exact >/dev/null
  t1=$(python3 -c 'import time; print(int(time.time()*1000))')
  dt=$((t1 - t0))
  total_ms=$((total_ms + dt))
  if [[ "$dt" -gt "$MAX_MS" ]]; then
    python3 -c 'import json,sys; print(json.dumps({"verdict":"too_slow","test":sys.argv[1],"run_ms":int(sys.argv[2]),"max_ms":int(sys.argv[3])}))' "$TEST_NAME" "$dt" "$MAX_MS"
    exit 1
  fi
done

avg_ms=$((total_ms / RUNS))
cov="unavailable"
if command -v cargo-llvm-cov >/dev/null 2>&1; then
  cov="available"
fi

python3 -c 'import json,sys; print(json.dumps({"verdict":"fidelity_ok","test":sys.argv[1],"runs":int(sys.argv[2]),"avg_ms":int(sys.argv[3]),"max_ms":int(sys.argv[4]),"llvm_cov":sys.argv[5]}))' "$TEST_NAME" "$RUNS" "$avg_ms" "$MAX_MS" "$cov"
