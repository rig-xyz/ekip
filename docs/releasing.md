# Releasing ekip

A release is a tag `v<version>` on a commit of `main`, and a GitHub release with four
archives and a checksum file. A person pushes the tag and a person publishes the release.
The workflow in between builds, checks and prepares a draft. It holds no secret.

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

`ekip --version` and `ekip-bridge --version` print `ekip 0.1.0 (efb14df, format 3)`: the
version, the commit, the format. A release build takes the commit from `EKIP_COMMIT`, which
`scripts/dist.sh` sets. A plain `cargo build` prints `(dev, format 3)`.

## The changelog

`CHANGELOG.md` is written by hand. A pull request that changes what a person or an agent
sees adds one line under "Unreleased": Added, Changed, Fixed or Security. The text of a
GitHub release is that version's section, followed by GitHub's list of merged pull requests.

## Cutting a release

1. **Open a pull request** that does three things, and merge it:
   - sets `version` in `ekip/Cargo.toml`, and runs `cargo build` so that `Cargo.lock` follows;
   - renames "Unreleased" in `CHANGELOG.md` to `## [<version>] - <date>`, and puts an empty
     "Unreleased" above it;
   - removes from "Known issues" what has been closed since.

   When a pre-release becomes the release (`0.1.0-rc.1`, then `0.1.0`), rename its section
   instead of adding one.
2. **Try it without a tag** (optional): Actions > release > Run workflow, on `main`. This
   builds and checks everything and creates no release.
3. **Tag the merged commit and push the tag.**

   ```bash
   git tag -a v0.1.0-rc.1 -m "ekip 0.1.0-rc.1"
   git push origin v0.1.0-rc.1
   ```

4. **The workflow** (`.github/workflows/release.yml`) then:
   - refuses unless the tag is `v` and the version in `ekip/Cargo.toml`, and the changelog
     has that version's section;
   - runs `cargo test` and `cargo clippy` on macOS;
   - builds the four targets with `scripts/dist.sh`, each on a runner of its own kind, and
     runs each program's `--version`;
   - installs from those archives with `scripts/install.sh` on each kind of runner;
   - writes `SHA256SUMS` and creates a **draft** release with the archives and `install.sh`.
5. **Read the draft**, fetch one archive, run it, and publish:

   ```bash
   gh release download v0.1.0-rc.1 -R rig-xyz/ekip -p '*aarch64-apple-darwin*' -p SHA256SUMS
   shasum -a 256 -c SHA256SUMS --ignore-missing
   gh release edit v0.1.0-rc.1 -R rig-xyz/ekip --draft=false
   ```

6. **Tell the site** the version, as `ekip --version` prints it.

If the workflow fails after the tag is pushed, fix `main`, delete the tag and the draft, and
tag again. Never move a tag of a published release: cut the next version.

## What a release holds

`ekip-<version>-<target>.tar.gz` for `aarch64-apple-darwin`, `x86_64-apple-darwin`,
`aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl`, `SHA256SUMS`, and `install.sh`
(a copy of `scripts/install.sh`). Each archive
holds `ekip` and `ekip-bridge` side by side, `README.md`, `CHANGELOG.md`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`,
`COPYRIGHT-library.html` and `connectors/gh_pr.py`. The installer keeps the three notice files in the share directory.
Review third-party notices when changing dependencies, icons or the Linux runtime. For a local macOS release build, install the Rust documentation with `rustup component add rust-docs`. The Linux programs are static. The test programs
`scripted` and `fake-acp` are not in it.

## Building one yourself

```bash
scripts/dist.sh build aarch64-apple-darwin
scripts/dist.sh build x86_64-unknown-linux-musl   # needs Docker
scripts/dist.sh sums
```

The archives land in `dist/`. The top of `scripts/dist.sh` says the rest.

## The install script

`scripts/install.sh` is what `curl -fsSL https://ekip.sh/install.sh | sh` runs. It reads
`SHA256SUMS` of the latest release (or of `EKIP_VERSION`), picks the archive for the machine,
checks it, and puts `ekip` and `ekip-bridge` in `~/.local/bin` and the connectors in
`~/.local/share/ekip`. It asks for no password and edits no shell profile.

- It needs releases that anyone can fetch. While the repository is private it answers "no
  release found".
- "Latest" skips pre-releases: `EKIP_VERSION=0.1.0-rc.1` names one.
- The site serves the copy attached to the latest release, or sends `/install.sh` on to
  `https://github.com/rig-xyz/ekip/releases/latest/download/install.sh`.
- `scripts/dist.sh install-test` serves `dist/` on this machine as a release and installs
  from it: the latest, a named version, a missing version, and an archive that does not
  match its checksum. The workflow runs it on every kind of runner.

## Not here yet

Each of these waits for the repository to be public, and for the owner's word.

- **Signing and notarizing the macOS programs.** Needs a Developer ID Application
  certificate (`.p12` and its password) and an App Store Connect key (key id, issuer id,
  `.p8`). They belong in a GitHub environment named `release`, limited to `v*` tags with a
  required reviewer, and never in a file of this repository. A private repository on the
  Free plan has no such protection: a repository secret can be read by a workflow on any
  pushed branch.
- **The install command on the site.** The script is here and attached to each release;
  downloads from a private repository need a sign-in, so the command cannot work before.
- **Artifact attestations and release immutability**: one step in the workflow and one
  setting of the repository.
- **A Homebrew tap, crates.io.** On demand.

## Before the first push from a new clone

Set the repository's local Git email to the verified noreply address from GitHub
settings. Check both author and committer identities, including in agent clones.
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
can be bypassed. Review changes before pushing as CI runs after upload.

After building all four targets and running `scripts/dist.sh sums`, run
`python3 -I -B scripts/release_guard.py --dist dist`. It checks package contents,
embedded path patterns, archive metadata, checksums and notice files.
Packaging requires Python 3.9 or later and omits host names, timestamps and extended attributes. Check the notice inventory
again if dependencies, toolchains, targets or bundled assets change.
Review the release notes, installer and CI logs before publishing.
