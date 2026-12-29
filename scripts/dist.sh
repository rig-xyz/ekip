#!/usr/bin/env bash
# Build and package ekip for a release, on an Apple Silicon Mac. Nothing else builds a release:
# the workflow that can be started by hand on GitHub calls this too. See docs/releasing.md.
#
#   scripts/dist.sh release <tag>     all of it, for a tag that is checked out here: the gate
#                                     (scripts/gate.sh), the four archives, the sums, their
#                                     guard and the install test. Leaves in dist/ what a
#                                     GitHub release holds, and publishes nothing
#   scripts/dist.sh build <target>    dist/ekip-<version>-<target>.tar.gz
#   scripts/dist.sh sums              dist/SHA256SUMS, over every archive in dist/
#   scripts/dist.sh check <tag>       the tag is "v" and the version in ekip/Cargo.toml, and
#                                     CHANGELOG.md has a section for that version
#   scripts/dist.sh notes <version>   that section of CHANGELOG.md, on standard output
#   scripts/dist.sh install-test [<target>]
#                                     serve dist/ as a release on this machine, install from
#                                     it with scripts/install.sh, and run what was installed.
#                                     For another target than this machine's: the same under
#                                     Rosetta or in Docker, or a NOT RUN line without them
#
# Targets:
#   aarch64-apple-darwin, x86_64-apple-darwin
#       built by cargo on a Mac. An Apple Silicon Mac builds both.
#   aarch64-unknown-linux-musl, x86_64-unknown-linux-musl
#       built by cargo-zigbuild (`brew install cargo-zigbuild`): zig compiles the C parts, and
#       Rust's own linker and musl make the static program. Without it, inside rust:1-alpine by
#       Docker, where a plain build is one too (slow under emulation, on a machine of the other
#       architecture).
#
# An archive holds the two programs side by side (ekip looks for ekip-bridge beside itself),
# README.md, CHANGELOG.md, LICENSE, third-party notices and connectors/gh_pr.py. The test
# programs `scripted` and `fake-acp` are never built here.
#
# Each program built is run once with --version, and the build fails unless it prints the
# version, the commit and a format. On a Mac a Linux program is run by Docker when Docker is
# up, and an Intel one by Rosetta. A program this machine cannot run fails the build too,
# unless DIST_ALLOW_UNRUN=1 says that is accepted.
#
# The commit is HEAD, with "-dirty" when the tree has changes. EKIP_COMMIT overrides it.
# EKIP_BUILD_IMAGE names another image for the Linux builds.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
dist="$root/dist"
# Programs are read from target/ here, whatever the shell says. Removed and not set, because the
# gate's tests must not find it (see scripts/gate.sh).
unset CARGO_TARGET_DIR

die() { echo "dist: $*" >&2; exit 1; }

version() {
  local v
  v="$(sed -n 's/^version = "\(.*\)"$/\1/p' ekip/Cargo.toml | head -n 1)"
  [ -n "$v" ] || die "no version in ekip/Cargo.toml"
  echo "$v"
}

commit() {
  if [ -n "${EKIP_COMMIT:-}" ]; then echo "$EKIP_COMMIT"; return; fi
  local c
  c="$(git rev-parse --short=7 HEAD)" || die "not a git checkout: set EKIP_COMMIT"
  [ -z "$(git status --porcelain)" ] || c="$c-dirty"
  echo "$c"
}

# The section of CHANGELOG.md under "## [<version>]", up to the next "## [".
notes() {
  local v="$1" text
  text="$(awk -v head="## [$v]" 'index($0, head) == 1 { on = 1; next } on && /^## \[/ { exit } on { print }' CHANGELOG.md)"
  [ -n "$(echo "$text" | tr -d '[:space:]')" ] || die "CHANGELOG.md has no section \"## [$v]\", or it is empty"
  echo "$text"
}

check() {
  local tag="$1" v
  v="$(version)"
  [ "$tag" = "v$v" ] || die "the tag is $tag and ekip/Cargo.toml says $v: the tag must be v$v"
  [ -s LICENSE ] || die "missing LICENSE"
  [ -s THIRD-PARTY-NOTICES.txt ] || die "missing THIRD-PARTY-NOTICES.txt"
  notes "$v" > /dev/null
  echo "dist: $tag matches ekip/Cargo.toml and CHANGELOG.md"
}

# Run one program with --version: it must end well and print the version and the commit.
said() { # <program> <version> <commit> <command that runs it...>
  local program="$1" v="$2" c="$3" got
  shift 3
  got="$("$@" --version)" || die "$program --version failed, after printing \"$got\""
  case "$got" in
    "$program $v ($c, format "[0-9]*")") echo "dist: ran it: $got" ;;
    *) die "$program --version printed \"$got\", expected \"$program $v ($c, format N)\"" ;;
  esac
}

# A Linux program needs nothing of the machine it lands on. On x86-64 it is also position
# independent, which Rust does not do for arm64.
static() { # <file> <target>
  local kind
  command -v file > /dev/null || die "\"file\" is not here, and it says whether a Linux program is static"
  kind="$(file -b "$1")" || die "file failed on $1"
  case "$2:$kind" in
    aarch64-*:"ELF 64-bit"*aarch64*"statically linked"*|x86_64-*:"ELF 64-bit"*x86-64*"static-pie linked"*) ;;
    *) die "$1 is not the static program expected for $2: $kind" ;;
  esac
}

# The programs inside the archives of dist/, as someone gets them: static on Linux, and stamped
# with this commit and no "-dirty".
packed() { # <commit>
  local c="$1" v archive target tmp p
  v="$(version)"
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  for archive in "$dist/ekip-$v"-*.tar.gz; do
    target="${archive##*/ekip-"$v"-}"
    target="${target%.tar.gz}"
    tar -xzf "$archive" -C "$tmp"
    for p in ekip ekip-bridge; do
      p="$tmp/ekip-$v-$target/$p"
      case "$target" in *-linux-musl) static "$p" "$target" ;; esac
      LC_ALL=C grep -aqF "$c" "$p" || die "${p#"$tmp"/} does not hold the commit $c"
      if LC_ALL=C grep -aqF "$c-dirty" "$p"; then die "${p#"$tmp"/} was built from a tree with changes"; fi
    done
  done
  echo "dist: every packaged program holds $c, and the Linux ones are static"
}

unrun() {
  [ "${DIST_ALLOW_UNRUN:-}" = 1 ] || die "this machine cannot run a $1 program, so --version was not checked (DIST_ALLOW_UNRUN=1 accepts that)"
  echo "dist: NOT RUN: this machine cannot run a $1 program" >&2
}

# Run cargo for one target. Rust embeds source paths in panic locations, so the builder's home
# is kept out of the programs.
cargo_build() { # <commit> <target> <cargo subcommand>
  local sep=$'\037' flags
  if [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
    flags="$CARGO_ENCODED_RUSTFLAGS"
  else
    flags="${RUSTFLAGS:-}"
    flags="${flags// /$sep}"
  fi
  if command -v rustup > /dev/null; then rustup target add "$2" > /dev/null 2>&1 || true; fi
  CARGO_ENCODED_RUSTFLAGS="${flags:+$flags$sep}--remap-path-prefix=$HOME=/builder$sep--remap-path-prefix=$root=/ekip" EKIP_COMMIT="$1" cargo "$3" --release --locked --target-dir "$root/target" --target "$2" --bin ekip --bin ekip-bridge
}

# The Linux programs without zig, for build() below: it sets out, rust_notice and libc there.
docker_build() {
  out="$root/target/dist-$target/release"
  mkdir -p "$root/target/dist-$target" "$root/target/dist-registry"
  docker run --rm --platform "$platform" \
    -v "$root":/src:ro \
    -v "$root/target/dist-$target":/target \
    -v "$root/target/dist-registry":/usr/local/cargo/registry \
    -e CARGO_TARGET_DIR=/target -e EKIP_COMMIT="$c" \
    -w /src "$image" \
    sh -ec '
      apk add --no-cache musl-dev gcc > /dev/null
      cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" /target/COPYRIGHT-library.html
      cp "$(rustc --print target-libdir)/self-contained/libc.a" /target/libc.a
      cargo build --release --locked --bin ekip --bin ekip-bridge'
  rust_notice="$root/target/dist-$target/COPYRIGHT-library.html"
  libc="$root/target/dist-$target/libc.a"
}

build() {
  local target="$1" v c out platform image rust_notice libc
  v="$(version)"
  c="$(commit)"
  echo "dist: ekip $v ($c) for $target"

  case "$target" in
    aarch64-apple-darwin|x86_64-apple-darwin)
      [ "$(uname -s)" = Darwin ] || die "$target is built on a Mac"
      rust_notice="$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"
      cargo_build "$c" "$target" build
      out="$root/target/$target/release"
      local run=()
      case "$target:$(uname -m)" in
        aarch64-apple-darwin:arm64|x86_64-apple-darwin:x86_64) ;;
        x86_64-apple-darwin:arm64) if arch -x86_64 /usr/bin/true 2> /dev/null; then run=(arch -x86_64); else run=(none); fi ;;
        *) run=(none) ;;
      esac
      if [ "${run[0]:-}" = none ]; then
        unrun "$target"
      else
        for p in ekip ekip-bridge; do said "$p" "$v" "$c" ${run[@]+"${run[@]}"} "$out/$p"; done
      fi
      ;;
    aarch64-unknown-linux-musl|x86_64-unknown-linux-musl)
      case "$target" in aarch64-*) platform=linux/arm64 ;; *) platform=linux/amd64 ;; esac
      if command -v cargo-zigbuild > /dev/null; then
        rust_notice="$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"
        # Left to itself it also links with zig, whose C library is not musl's own.
        export "CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_LINKER=rust-lld"
        cargo_build "$c" "$target" zigbuild
        out="$root/target/$target/release"
        libc="$(rustc --print target-libdir --target "$target")/self-contained/libc.a"
        image=alpine:3
      elif command -v docker > /dev/null; then
        image="${EKIP_BUILD_IMAGE:-rust:1-alpine}"
        docker_build
      else
        die "$target needs cargo-zigbuild (brew install cargo-zigbuild) or Docker, and neither is here"
      fi
      # Both ways link the musl that comes with Rust, not the machine's nor the image's.
      python3 -I -B scripts/release_guard.py --runtime "$libc"
      for p in ekip ekip-bridge; do static "$out/$p" "$target"; done
      if docker info > /dev/null 2>&1; then
        for p in ekip ekip-bridge; do said "$p" "$v" "$c" docker run --rm --platform "$platform" -v "$out":/built:ro "$image" "/built/$p"; done
      else
        unrun "$target"
      fi
      ;;
    *) die "unknown target \"$target\" (see the top of this file)" ;;
  esac

  local name="ekip-$v-$target"
  rm -rf "${dist:?}/$name" "$dist/$name.tar.gz"
  mkdir -p "$dist/$name/connectors"
  cp "$out/ekip" "$out/ekip-bridge" "$dist/$name/"
  chmod 755 "$dist/$name/ekip" "$dist/$name/ekip-bridge"
  cp README.md CHANGELOG.md "$dist/$name/"
  [ -s "$rust_notice" ] && [ -s THIRD-PARTY-NOTICES.txt ] || die "missing third-party notices"
  cp LICENSE THIRD-PARTY-NOTICES.txt "$rust_notice" "$dist/$name/"
  cp ekip/connectors/gh_pr.py "$dist/$name/connectors/"
  # COPYFILE_DISABLE keeps macOS from adding "._" files beside each one.
  python3 -I -B scripts/pack_release.py "$dist/$name"
  rm -rf "${dist:?}/$name"
  echo "dist: wrote dist/$name.tar.gz"
}

sums() {
  cd "$dist" 2> /dev/null || die "no dist/ folder: build something first"
  ls ekip-*.tar.gz > /dev/null 2>&1 || die "no archive in dist/"
  if command -v sha256sum > /dev/null; then sha256sum ekip-*.tar.gz > SHA256SUMS; else shasum -a 256 ekip-*.tar.gz > SHA256SUMS; fi
  cat SHA256SUMS
}

# Lay dist/ out as GitHub serves a release, serve it on this machine only, and install from
# it with scripts/install.sh: the latest release, a named version, a version that does not
# exist, and an archive that does not match its checksum. Needs this machine's archive in
# dist/ and python3 for the server.
install_test() {
  local v tree into port server archive
  v="$(version)"
  command -v python3 > /dev/null || die "the install test needs python3"
  ls "$dist"/ekip-"$v"-*.tar.gz > /dev/null 2>&1 || die "no archive of $v in dist/: build one first"
  tree="$(mktemp -d)"
  into="$(mktemp -d)"
  mkdir -p "$tree/download/v$v" "$tree/latest/download"
  cp "$dist"/ekip-"$v"-*.tar.gz "$tree/download/v$v/"
  (cd "$tree/download/v$v" && if command -v sha256sum > /dev/null; then sha256sum ekip-*.tar.gz; else shasum -a 256 ekip-*.tar.gz; fi > SHA256SUMS)
  cp "$tree/download/v$v/SHA256SUMS" "$tree/latest/download/"
  port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
  python3 -m http.server "$port" --bind 127.0.0.1 --directory "$tree" > /dev/null 2>&1 &
  server=$!
  # shellcheck disable=SC2064
  # "|| true": the server ends by this signal, and its status must not become the script's.
  trap "{ kill $server; wait $server; } 2> /dev/null || true; rm -rf '$tree' '$into'" EXIT
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if python3 -c "import socket; socket.create_connection(('127.0.0.1', $port), 1)" 2> /dev/null; then break; fi
    sleep 0.3
  done

  install() { # <folder> [EKIP_VERSION]
    EKIP_RELEASES="http://127.0.0.1:$port" EKIP_INSTALL_DIR="$into/$1/bin" EKIP_SHARE_DIR="$into/$1/share" EKIP_VERSION="${2:-}" sh "$root/scripts/install.sh"
  }
  installed() {
    local p got
    for p in ekip ekip-bridge; do
      got="$("$into/$1/bin/$p" --version)" || die "install-test: $p in $1 fails, after printing \"$got\""
      case "$got" in
        "$p $v ("*", format "[0-9]*")") ;;
        *) die "install-test: $p in $1 does not print version $v" ;;
      esac
    done
    for p in LICENSE THIRD-PARTY-NOTICES.txt; do
      cmp -s "$root/$p" "$into/$1/share/$p" || die "install-test: missing or changed $p in $1"
    done
    grep -q 'Rust Standard Library' "$into/$1/share/COPYRIGHT-library.html" || die "install-test: missing Rust notices"
    [ -f "$into/$1/share/connectors/gh_pr.py" ] || die "install-test: no connector in $1"
  }

  echo "dist: install-test: the latest release"
  install latest
  installed latest
  echo "dist: install-test: version $v by name, over the first"
  install latest "$v"
  installed latest
  echo "dist: install-test: a version that does not exist"
  if install none 9.9.9 2> "$into/none.err"; then die "install-test: installed a version that does not exist"; fi
  [ ! -e "$into/none/bin/ekip" ] || die "install-test: a failed install left a program"
  echo "dist: install-test: an archive that does not match its checksum"
  for archive in "$tree/download/v$v"/ekip-*.tar.gz; do echo tampered >> "$archive"; done
  if install bad 2> "$into/bad.err"; then die "install-test: installed an archive that does not match SHA256SUMS"; fi
  grep -q "does not match SHA256SUMS" "$into/bad.err" || die "install-test: refused, but not for the checksum: $(cat "$into/bad.err")"
  [ ! -e "$into/bad/bin/ekip" ] || die "install-test: a refused install left a program"
  echo "dist: install-test: passed"
}

# The install test for the archive of another kind of machine, whole, on a stand-in for one.
install_test_for() { # <target>
  local target="$1" platform log="$root/target/dist-install-$1.log" stub
  mkdir -p "$root/target"
  case "$target" in
    x86_64-apple-darwin)
      if ! arch -x86_64 /usr/bin/true 2> /dev/null; then echo "dist: NOT RUN: the install test for $target needs Rosetta" | tee "$log"; return; fi
      # install.sh asks sysctl whether it runs under Rosetta, to pick the native archive then.
      # An Intel Mac answers 0.
      stub="$root/target/intel-mac"
      mkdir -p "$stub"
      printf '#!/bin/sh\necho 0\n' > "$stub/sysctl"
      chmod 755 "$stub/sysctl"
      PATH="$stub:$PATH" arch -x86_64 /bin/bash scripts/dist.sh install-test 2>&1 | tee "$log" ;;
    aarch64-unknown-linux-musl|x86_64-unknown-linux-musl)
      case "$target" in aarch64-*) platform=linux/arm64 ;; *) platform=linux/amd64 ;; esac
      if ! docker info > /dev/null 2>&1; then echo "dist: NOT RUN: the install test for $target needs Docker" | tee "$log"; return; fi
      docker run --rm --platform "$platform" -v "$root":/src:ro python:3-alpine \
        sh -ec 'apk add --no-cache bash > /dev/null; exec bash /src/scripts/dist.sh install-test' 2>&1 | tee "$log" ;;
    *) die "no stand-in for \"$target\"" ;;
  esac
  grep -q "^ekip .* for $target\$" "$log" || die "install-test: it did not install the archive for $target"
}

# The tag is what is checked out, with nothing changed.
at_tag() { # <tag>
  [ "$(git rev-parse -q --verify "refs/tags/$1^{commit}")" = "$(git rev-parse HEAD)" ] || die "$1 is not what is checked out here: git checkout $1"
  [ -z "$(git status --porcelain)" ] || die "the tree has changes: a release is built from the tag alone"
}

# Everything a release needs, in one go. Each part is this script or the gate, run as a person
# would run it by hand, so a part that failed can be run again alone.
release() {
  local tag="$1" target
  check "$tag"
  at_tag "$tag"
  command -v cargo-zigbuild > /dev/null || command -v docker > /dev/null || die "the Linux targets need cargo-zigbuild: brew install cargo-zigbuild"
  unset EKIP_COMMIT
  python3 -I -B scripts/release_guard.py --ref "$tag"
  scripts/gate.sh
  at_tag "$tag"

  rm -rf "${dist:?}"
  mkdir -p target
  rm -f target/dist-*.log
  for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    DIST_ALLOW_UNRUN=1 scripts/dist.sh build "$target" 2>&1 | tee "target/dist-$target.log"
  done
  scripts/dist.sh sums
  python3 -I -B scripts/release_guard.py --dist dist
  (packed "$(git rev-parse --short=7 "$tag^{commit}")")
  scripts/dist.sh install-test
  for target in x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
    scripts/dist.sh install-test "$target"
  done
  cp scripts/install.sh dist/

  echo
  echo "dist: $tag is ready in $dist, and nothing was published:"
  ls -l dist
  grep -h 'NOT RUN' target/dist-*.log || echo "dist: every program was run, and every archive installed"
}

case "${1:-}" in
  release) [ $# -eq 2 ] || die "usage: scripts/dist.sh release <tag>"; release "$2" ;;
  install-test) if [ $# -eq 2 ]; then install_test_for "$2"; else install_test; fi ;;
  build) [ $# -eq 2 ] || die "usage: scripts/dist.sh build <target>"; build "$2" ;;
  sums) sums ;;
  check) [ $# -eq 2 ] || die "usage: scripts/dist.sh check <tag>"; check "$2" ;;
  notes) [ $# -eq 2 ] || die "usage: scripts/dist.sh notes <version>"; notes "$2" ;;
  *) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
