#!/usr/bin/env bash
# The release gate: everything that must pass on a branch before it is merged or tagged. It
# runs on this machine, stops at the first step that fails, and prints one line per step. It
# must be a Mac: gates and script agents run sealed, and sealing is built on macOS's sandbox.
#
#   scripts/gate.sh               every step
#   scripts/gate.sh --skip-slow   without the slow ones: cargo test, the teams, the factory
#                                 example. Good while working, not enough for a release.
#
# Each step's full output is in target/gate/<step>.log. No step calls a model or GitHub.
# GATE_BASE names what the teams' guard compares with (default origin/main).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
logs="$root/target/gate"
# Every step uses the program in target/ here, whatever the shell says. Removed and not set: a
# test of worktrees leaves its check out when it finds one (ekip/tests/worktree.rs).
unset CARGO_TARGET_DIR EKIP_BIN CARGO_BUILD_TARGET
target_dir=(--target-dir "$root/target")

die() { echo "gate: $*" >&2; exit 1; }

slow=1
case "${1:-}" in
  "") ;;
  --skip-slow) slow=0 ;;
  *) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac

step() { # <name> <command...>
  local name="$1" log="$logs/$1.log" start=$SECONDS status
  shift
  set +e
  (set -e; "$@") > "$log" 2>&1 < /dev/null
  status=$?
  set -e
  if [ $status -ne 0 ]; then
    tail -n 40 "$log" >&2
    die "FAILED at $name after $((SECONDS - start))s. All of it: $log"
  fi
  printf 'gate: ok  %-14s %4ds\n' "$name" $((SECONDS - start))
}

toolchain() {
  local want
  want="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
  rustc --version
  cargo clippy --version
  case "$(rustc --version)" in "rustc $want "*) ;; *) echo "rust-toolchain.toml says $want: is cargo the one of rustup, and RUSTUP_TOOLCHAIN unset?"; return 1 ;; esac
}

# What teams/check/run.py runs, with the teams and the cases twelve at a time: a case that
# passes alone can fail on a busy machine.
teams() {
  cargo build --locked "${target_dir[@]}" --bin ekip
  python3 -I -B teams/check/selftest.py
  python3 -I -B teams/check/guards.py --base "${GATE_BASE:-origin/main}"
  local list="$logs/teams.list" team
  for team in teams/*/; do
    [ "$team" = teams/check/ ] || echo "teams/check/conform.py $team"
  done > "$list"
  python3 -I -B -c 'import sys; sys.path.insert(0, "teams/check"); import cases
for name in cases.CASES: print("teams/check/cases.py --case", name)' >> "$list"
  # Each one's output is held and printed whole, so that two never mix.
  # shellcheck disable=SC2016
  xargs -P 12 -L 1 sh -c 'out="$(python3 -I -B "$@" --ekip target/debug/ekip 2>&1)"; s=$?
    printf "%s\n" "$out"; [ $s -eq 0 ] || echo "FAILED: python3 -I -B $* --ekip target/debug/ekip"; exit $s' check < "$list" ||
    { echo; echo "Failed:"; grep '^FAILED: ' "$logs/teams.log"; return 1; }
  echo "$(wc -l < "$list") teams and cases passed"
}

# The end-to-end trial leaves itself out when it finds no program or FACTORY_SKIP_TRIAL=1, and
# unittest calls that a pass. Here it is not one.
factory() {
  local ekip="$root/target/debug/ekip"
  [ -x "$ekip" ] || { echo "no program at $ekip"; return 1; }
  FACTORY_SKIP_TRIAL=0 EKIP_BIN="$ekip" python3 -I -B examples/factory/test_factory.py
  if grep -q '^OK (.*skipped=' "$logs/factory.log"; then echo "NOT RUN: a test of the factory was skipped"; return 1; fi
}

# The musl that comes with this Rust, for both Linux targets, is the one the notices name.
linux_notices() {
  local target
  for target in aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    rustup target add "$target"
    python3 -I -B scripts/release_guard.py --runtime "$(rustc --print target-libdir --target "$target")/self-contained/libc.a"
  done
}

[ "$(uname -s)" = Darwin ] || die "this runs on a Mac (see the top of this file)"
mkdir -p "$logs"
begin=$SECONDS
echo "gate: $(git rev-parse --short=7 HEAD)$([ -z "$(git status --porcelain)" ] || echo ", with changes not committed")"

step toolchain toolchain
step clippy cargo clippy --locked "${target_dir[@]}" --all-targets -- -D warnings
[ $slow = 0 ] || step cargo-test cargo test --locked "${target_dir[@]}"
step script-tests python3 -I -B -m unittest discover -s scripts
[ $slow = 0 ] || step teams teams
[ $slow = 0 ] || step factory factory
step linux-notices linux_notices
step release-guard python3 -I -B scripts/release_guard.py

if [ $slow = 1 ]; then
  echo "gate: passed in $((SECONDS - begin))s"
else
  echo "gate: passed in $((SECONDS - begin))s WITHOUT cargo test, the teams and the factory example: not enough for a release"
fi
