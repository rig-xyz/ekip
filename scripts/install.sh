#!/bin/sh
# Install ekip from a release.
#
#   curl -fsSL https://ekip.sh/install.sh | sh
#
# It finds the archive for this machine, checks it against the release's SHA256SUMS, and puts
# `ekip` and `ekip-bridge` side by side in one folder. It asks for no password, edits no
# shell profile and runs nothing it downloaded except `ekip --version` at the end.
#
# What it reads from the environment:
#   EKIP_VERSION      a version such as 0.1.0. Default: the latest release.
#   EKIP_INSTALL_DIR  where the two programs go. Default: ~/.local/bin
#   EKIP_SHARE_DIR    where the connectors go. Default: ~/.local/share/ekip
#   EKIP_RELEASES     where releases are. Default: https://github.com/rig-xyz/ekip/releases
#
# To remove ekip: delete the two programs and the share folder. Swarms keep their own state
# in ~/.local/state/ekip, which this script never touches.
set -eu

say() { printf '%s\n' "$*"; }
die() { printf 'install: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" > /dev/null 2>&1; }

# Fetch $1 into the file $2. Only https, except for a server on this machine (the tests).
fetch() {
  case "$1" in
    https://*) ;;
    http://127.0.0.1:*|http://localhost:*) ;;
    *) die "refusing to fetch $1: not https" ;;
  esac
  if have curl; then
    curl -fsSL --retry 2 -o "$2" "$1"
  elif have wget; then
    wget -q -O "$2" "$1"
  else
    die "needs curl or wget"
  fi
}

sha256() {
  if have sha256sum; then sha256sum "$1" | cut -d ' ' -f 1
  elif have shasum; then shasum -a 256 "$1" | cut -d ' ' -f 1
  else die "needs sha256sum or shasum to check the download"
  fi
}

target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$arch" in
    arm64|aarch64) arch=aarch64 ;;
    x86_64|amd64) arch=x86_64 ;;
    *) die "no release for this processor ($arch). Build from source: https://github.com/rig-xyz/ekip" ;;
  esac
  case "$os" in
    Darwin)
      # A shell running under Rosetta on Apple Silicon says x86_64.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2> /dev/null || echo 0)" = 1 ]; then arch=aarch64; fi
      echo "$arch-apple-darwin" ;;
    Linux) echo "$arch-unknown-linux-musl" ;;
    *) die "no release for this system ($os). Build from source: https://github.com/rig-xyz/ekip" ;;
  esac
}

main() {
  releases="${EKIP_RELEASES:-https://github.com/rig-xyz/ekip/releases}"
  bin="${EKIP_INSTALL_DIR:-$HOME/.local/bin}"
  share="${EKIP_SHARE_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/ekip}"
  want="${EKIP_VERSION:-}"
  want="${want#v}"
  have tar || die "needs tar"
  t="$(target)"

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT INT TERM

  # The checksum file names every archive of a release, so it also says which version
  # "latest" is.
  if [ -n "$want" ]; then
    fetch "$releases/download/v$want/SHA256SUMS" "$tmp/SHA256SUMS" || die "no release $want at $releases"
  else
    fetch "$releases/latest/download/SHA256SUMS" "$tmp/SHA256SUMS" || die "no release found at $releases"
  fi
  line="$(grep " ekip-.*-$t\.tar\.gz\$" "$tmp/SHA256SUMS" || true)"
  [ -n "$line" ] && [ "$(printf '%s\n' "$line" | wc -l)" -eq 1 ] || die "this release has no archive for $t"
  sum="${line%% *}"
  file="${line##* }"
  version="${file#ekip-}"
  version="${version%-"$t".tar.gz}"
  case "$version" in ""|*[!0-9A-Za-z.+-]*) die "cannot read a version in \"$file\"" ;; esac
  [ -z "$want" ] || [ "$want" = "$version" ] || die "asked for $want and the release names $version"

  say "ekip $version for $t"
  fetch "$releases/download/v$version/$file" "$tmp/$file" || die "could not fetch $file"
  got="$(sha256 "$tmp/$file")"
  [ "$got" = "$sum" ] || die "$file does not match SHA256SUMS (expected $sum, got $got). Nothing was installed."

  tar -xzf "$tmp/$file" -C "$tmp"
  from="$tmp/ekip-$version-$t"
  [ -f "$from/ekip" ] && [ -f "$from/ekip-bridge" ] || die "the archive does not hold ekip and ekip-bridge"

  # Each program is written beside its place and moved onto it, so that a running one is
  # replaced whole.
  mkdir -p "$bin"
  for p in ekip ekip-bridge; do
    cp "$from/$p" "$bin/.$p.new"
    chmod 755 "$bin/.$p.new"
    mv -f "$bin/.$p.new" "$bin/$p"
  done
  # Older archives may predate the notices.
  for p in LICENSE THIRD-PARTY-NOTICES.txt COPYRIGHT-library.html; do
    if [ -f "$from/$p" ]; then
      mkdir -p "$share"
      cp "$from/$p" "$share/$p"
    fi
  done
  if [ -d "$from/connectors" ]; then
    mkdir -p "$share/connectors"
    cp "$from"/connectors/* "$share/connectors/"
  fi

  said="$("$bin/ekip" --version)" || die "$bin/ekip was installed and does not run"
  say "installed: $said"
  say "  programs:   $bin/ekip, $bin/ekip-bridge"
  [ ! -d "$share/connectors" ] || say "  connectors: $share/connectors"

  case ":$PATH:" in
    *":$bin:"*) ;;
    *) say ""; say "$bin is not on your PATH. Add it:"; say "  export PATH=\"$bin:\$PATH\"" ;;
  esac
  if [ "$(uname -s)" = Linux ]; then
    say ""
    say "On Linux, habitats are not enforced: an agent is not confined to its folder."
  fi
  say ""
  if have node && [ "$(node -p 'Number(process.versions.node.split(".")[0]) >= 22' 2> /dev/null)" = true ] && have npm; then
    say "Next:"
  else
    say "Next, once Node 22 or later and npm are installed (the harness adapters need them):"
  fi
  say "  ekip harness install      # the adapters for Claude Code and Codex"
  say "  Sign in to Claude Code or Codex using its usual login."
  say "  Open agents run as you, with your files, sign-ins and connectors."
  say "  ekip up                   # start in a trusted project, model charges may apply"
}

# Nothing runs until the whole file has arrived.
main "$@"
