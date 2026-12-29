# Releasing ekip

A release is a tag `v<version>` on a commit of `main`, and a GitHub release with four
archives and a checksum file. Everything is checked and built on one Apple Silicon Mac, by two
commands. Nothing waits for a hosted runner. Local checks and builds need no publishing
credentials. To push and publish, configure Git access and authenticate `gh` with release
write access.

```bash
scripts/gate.sh                  # is this branch good enough to merge or tag?
scripts/dist.sh release v0.2.4   # the gate, then all a GitHub release holds, in dist/
```

## Setting up the Mac

Install Xcode Command Line Tools. The tested tools are Zig 0.17.1, cargo-zigbuild 0.25.1 and
rust-lld (LLD 23.1.8) bundled with Rust 1.101.0. No separate lld installation is needed. Record
these versions when building. Without cargo-zigbuild, Docker is required and the Alpine image
selects its own compiler.

- **Rust, through rustup.** `rust-toolchain.toml` names the version, and rustup installs it on
  the first cargo command. `scripts/dist.sh` adds the four targets. To move to a newer Rust,
  change that file in a pull request of its own and fix the lints it brings. The gate fails if
  the new Rust brings another musl than `THIRD-PARTY-NOTICES.txt` names: review the notices then.
- **zig, to compile the C parts of the Linux programs:** `brew install cargo-zigbuild`, which
  brings zig. Rust links them, with the musl that comes with it.
- **Python 3.9 or later.**
- **Rosetta** (`softwareupdate --install-rosetta`) and **Docker** are optional. They run the
  Intel and the Linux programs once after the build, and the install test on their archives.
  Without them those archives are built and not tried, and the command says NOT RUN at the end.
- The clone is a full one, with the GitHub noreply address as its Git email (last section).

## Versions

- Versions follow SemVer. The version is written once, in `ekip/Cargo.toml`.
- Before 1.0, the **minor** number moves when something breaks for someone who runs ekip:
  a command or a flag, one of the calls agents make, the shape of `bodies.json`, or the
  on-disk format. The **patch** number moves for fixes and for additions that break nothing.
- A version with a hyphen (`0.1.0-rc.1`) is a pre-release. GitHub marks it so, and "latest"
  skips it.
- **The format number is not the version.** `FORMAT` in `ekip/src/lib.rs` changes only when
  a reader of a swarm's files must understand something new. A release that changes
  `FORMAT`, or drops a number from `READS`, moves at least the minor number. Every entry of
  the changelog has a line "Format: N (opens ...)", and `ekip --version` prints the format.
- 1.0 is the day the format and the calls are promised stable, with a way to move an older
  swarm.

The published programs print `ekip 0.2.3 (28c8972, format 4)` and
`ekip-bridge 0.2.3 (28c8972, format 4)` respectively: the version, the
commit, the format. A release build takes the commit from `EKIP_COMMIT`, which
`scripts/dist.sh` sets. A plain `cargo build` prints `(dev, format 4)`.

## The changelog

`CHANGELOG.md` is written by hand. A pull request that changes what a person or an agent
sees adds one line under "Unreleased": Added, Changed, Fixed or Security. The text of a
GitHub release is that version's section, followed by GitHub's list of merged pull requests.

## The gate

`scripts/gate.sh` runs these in order and stops at the first that fails, with the end of its
output and the path of the rest (`target/gate/<step>.log`):

| Step | What |
|---|---|
| toolchain | `rustc` is the version `rust-toolchain.toml` names |
| clippy | `cargo clippy --locked --all-targets -- -D warnings` |
| cargo-test | `cargo test --locked` |
| script-tests | the tests in `scripts/` |
| teams | what `teams/check/run.py` runs, twelve at a time, because a case that passes alone can fail on a busy machine |
| factory | the factory example on a local node with stand-ins. A skipped test fails the step |
| linux-notices | the musl that comes with Rust is the version the notices name |
| release-guard | `scripts/release_guard.py` over all history reachable from the commit checked out |

`scripts/gate.sh --skip-slow` leaves out cargo-test, teams and factory. It is for while you
work, and says at the end that it is not enough for a release.

A test that fails here is read before it is run again. If it passes alone and fails in the
gate, it depends on a quiet machine, and that is a fault of the test or of ekip.

## Cutting a release

1. **Open a pull request** that does three things:
   - sets `version` in `ekip/Cargo.toml`, and runs `cargo build` so that `Cargo.lock` follows;
   - renames "Unreleased" in `CHANGELOG.md` to `## [<version>] - <date>`, and puts an empty
     "Unreleased" above it;
   - removes from "Known issues" what has been closed since.

   When a pre-release becomes the release (`0.1.0-rc.1`, then `0.1.0`), rename its section
   instead of adding one.
2. **Check it and merge it.** Run `git fetch origin` and record `git rev-parse origin/main` as
   the comparison base, `$base` below. On the branch, with everything committed:

   ```bash
   scripts/dist.sh check v0.2.4     # the tag, the version and the changelog agree
   scripts/dist.sh notes 0.2.4      # the text of the release, to read
   GATE_BASE="$base" scripts/gate.sh
   ```

3. **Tag the merged commit, here only.** Do not push the tag yet.

   ```bash
   git fetch origin
   git checkout --detach origin/main
   git tag -a v0.2.4 -m "ekip 0.2.4"
   ```

4. **Build the release:** `GATE_BASE="$base" scripts/dist.sh release v0.2.4`, with the base
   recorded in step 2: `origin/main` is the tagged commit by now, and comparing with it would
   check nothing. It
   - refuses unless the tag is `v` and the version in `ekip/Cargo.toml`, the changelog has that
     version's section, the tag is what is checked out, and the tree has no changes;
   - runs the release guard on the tag, then the whole gate, and looks again that the tree has no
     changes;
   - empties `dist/`, builds the four archives, and runs each program's `--version` where this
     Mac can;
   - writes `SHA256SUMS`, checks the archives with the release guard, and checks that each
     program in them holds the tag's commit and that the Linux ones are static;
   - installs from the archive of this Mac with `scripts/install.sh`, then from the Intel one
     under Rosetta and the two Linux ones in Docker;
   - leaves the four archives, `SHA256SUMS` and `install.sh` in `dist/`. It publishes nothing.

   Read every NOT RUN line. Each names a target and the check that did not run. Record program execution and installer coverage separately. Rosetta and Docker
   stand in for an Intel Mac and for Linux machines. They are not those machines.

   If it fails, nothing has left this machine: delete the tag (`git tag -d v0.2.4`), fix
   `main`, and start again from step 3.
5. **Push the tag and make the draft.** Look first for a release of this version, drafts
   included. Stop if a matching release exists.

   ```bash
   gh api --paginate repos/rig-xyz/ekip/releases --jq '.[] | select(.tag_name=="v0.2.4") | [.id,.draft,.name]'
   ```

   ```bash
   git push origin v0.2.4
   scripts/dist.sh notes 0.2.4 > target/notes.md
   gh release create v0.2.4 -R rig-xyz/ekip --draft --verify-tag --title "ekip 0.2.4" \
     --notes-file target/notes.md --generate-notes dist/*
   ```

   Add `--prerelease` for a version with a hyphen.
6. **Read the draft**, then fetch what it holds and run it:

   ```bash
   (
     set -e
     root=$PWD
     cd "$(mktemp -d)"
     gh release download v0.2.4 -R rig-xyz/ekip -p '*aarch64-apple-darwin*' -p SHA256SUMS -p install.sh
     cmp install.sh "$root/scripts/install.sh"
     cmp SHA256SUMS "$root/dist/SHA256SUMS"
     shasum -a 256 -c SHA256SUMS --ignore-missing
     tar xzf ekip-0.2.4-aarch64-apple-darwin.tar.gz
     ./ekip-0.2.4-aarch64-apple-darwin/ekip --version
     ./ekip-0.2.4-aarch64-apple-darwin/ekip-bridge --version
     git -C "$root" rev-parse --short=7 'v0.2.4^{commit}'
   )
   ```

   Stop on failure. Compare both stamps with the printed commit, version and expected format.
   After approval publish the stable release with
   `gh release edit v0.2.4 -R rig-xyz/ekip --draft=false --latest`. Omit `--latest` for a
   prerelease.

7. **Tell the site** the version, as `ekip --version` prints it.

Never move a tag of a published release: cut the next version.

### On GitHub instead

Two workflows are kept for the day this Mac is not there. Both are started by hand only
(the Actions tab, or `gh workflow run`), and no push, tag or pull request starts them.
`ci` runs clippy, the tests and the teams' checks. `release` builds and checks the four archives
on runners of their own kind; run on a tag, it also makes the draft, so do not run it on a tag
that has one. macOS runners have been slow to come or have not come at all.

## What a release holds

`ekip-<version>-<target>.tar.gz` for `aarch64-apple-darwin`, `x86_64-apple-darwin`,
`aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl`, `SHA256SUMS`, and `install.sh`
(a copy of `scripts/install.sh`). Each archive
holds `ekip` and `ekip-bridge` side by side, `README.md`, `CHANGELOG.md`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`,
`COPYRIGHT-library.html` and `connectors/gh_pr.py`. The installer keeps the three notice files in the share directory.
Review third-party notices when changing dependencies, icons or the Linux runtime. The Linux programs
are static, linked with the musl that comes with Rust. The test programs
`scripted` and `fake-acp` are not in it.

## Building one archive

```bash
scripts/dist.sh build aarch64-apple-darwin
scripts/dist.sh build x86_64-unknown-linux-musl
scripts/dist.sh sums
```

The archives land in `dist/`. Without `cargo-zigbuild`, a Linux archive is built by Docker
instead, which is what the workflow does. The top of `scripts/dist.sh` says the rest.

## The install script

`scripts/install.sh` is what `curl -fsSL https://ekip.sh/install.sh | sh` runs. It reads
`SHA256SUMS` of the latest release (or of `EKIP_VERSION`), picks the archive for the machine,
checks it, and puts `ekip` and `ekip-bridge` in `~/.local/bin` and the connectors in
`~/.local/share/ekip`. It asks for no password and edits no shell profile.

- "Latest" skips pre-releases: `EKIP_VERSION=0.1.0-rc.1` names one.
- ekip.sh/install.sh redirects to the latest published installer:
  `https://github.com/rig-xyz/ekip/releases/latest/download/install.sh`.
- `scripts/dist.sh install-test` serves `dist/` on this machine as a release and installs
  from it: the latest, a named version, a missing version, and an archive that does not
  match its checksum. On Apple Silicon, omit the target for the native archive. Pass x86_64-apple-darwin for Rosetta or either Linux target for Docker. `scripts/dist.sh release` runs it for all four.

## Not here yet

Each of these waits for the owner's word.

- **Signing and notarizing the macOS programs.** Needs a Developer ID Application
  certificate (`.p12` and its password) and an App Store Connect key (key id, issuer id,
  `.p8`). They belong in a GitHub environment named `release`, limited to `v*` tags with a
  required reviewer, and never in a file of this repository. A private repository on the
  Free plan has no such protection: a repository secret can be read by a workflow on any
  pushed branch.
- **Artifact attestations and release immutability**: the first needs the archives to be built
  by a workflow, the second is a setting of the repository.
- **A Homebrew tap, crates.io.** On demand.

## Before the first push from a new clone

Set the repository's local Git email to the verified noreply address from GitHub
settings. Check both author and committer identities, including in agent clones.
The guard also refuses any other email in a commit message, a co-author line included.
Review the hook before enabling it. If you already have hooks, chain the check
into your existing pre-push hook instead of replacing it.

```sh
git config --local core.hooksPath .githooks
python3 -I -B scripts/release_guard.py
```

The hook scans the complete history reachable from each pushed tip, including
annotated tags, metadata, removed files and intermediate revisions. Use a full clone.
It reports object IDs without echoing matches. Review failures locally.
Keep raw logs, databases and personal settings outside the source tree.
The check uses patterns and can miss unfamiliar or encoded secrets. The hook
can be bypassed. Review changes before pushing: nothing checks them after.

`scripts/dist.sh release` also runs `python3 -I -B scripts/release_guard.py --dist dist`. It
checks package contents, embedded path patterns, archive metadata, checksums and notice files.
Packaging requires Python 3.9 or later and omits host names, timestamps and extended attributes. Check the notice inventory
again if dependencies, toolchains, targets or bundled assets change.
Review the release notes and the installer before publishing.
