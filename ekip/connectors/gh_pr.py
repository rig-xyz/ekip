#!/usr/bin/env python3
"""
Ring-2 GitHub PR & CodeRabbit connector for ekip.

Inherits your local `gh` CLI authentication (zero GitHub tokens inside sandboxes or
swarm vaults). Speaks ekip's generic JSON stdin/stdout external adapter protocol:

  ekip outbox github \
    --kind pr_open=approval \
    --kind pr_push=approval \
    --kind pr_reply=approval \
    --kind pr_merge=approval,final \
    --inbound github-in \
    --as $USER

  ekip adapter github --inbound github-in -- \
    python3 ekip/connectors/gh_pr.py --repo /path/to/repo

An action that sends a diff (pr_open, pr_push, apply) names the diff's id in its body and in its
refs (`emit --ref <id>`, or `refs` in the emit tool). The node holds the action on the stricter of
its own stamp and its refs' stamps, the card shows each ref before a person answers, and the
connector refuses a diff that is not among the refs. It sends the diff's bytes as the node hands
them, resolved as the card showed them, and fetches nothing from the swarm itself.

Each kind can be taken back, so none is declared `final` and a person may loosen each
(`ekip promote github pr_push --to free`):
  - an opened pull request is closed;
  - a push is reverted: a commit that undoes it is pushed on top of the branch. Nothing is
    rewritten. If later pushes changed the same lines the revert does not
    apply, and the undo is answered with `ok: false`;
  - a comment is deleted. The notice GitHub already mailed about it is not unsent.
The connector answers `ok: true` to an undo only when the outside really changed back.

A push, and the undo of one, goes through only while the branch on the remote is at the commit this
connector last put there, which it keeps in its own state. When someone else pushed to the branch,
took commits back, replaced or deleted it, the connector refuses the update. Fetch the branch and
reconcile it by hand. The same goes for a pull request opened before the connector kept it.

A merge (`pr_merge`, body `{"pr": "<number or address>"}`) cannot be taken back, so it is
declared `final` and waits for a person's yes each time. The connector merges only a pull
request it opened, that is open and not a draft, that GitHub says can be merged, and whose
checks have all finished green, at least one of them; and only at the commit it looked at.

What comes back in (`--inbound`), each once: every comment and review, every failed check, one
event when a commit's checks have all finished green (`ci:pass`), and one each when the pull
request is seen open, merged or closed (`state:open`, `state:merged`, `state:closed`), with its
number, branch and address.

GitHub is asked at most once a minute (`--poll-every`), however often the adapter asks the
connector, and never again about a pull request that was seen merged. GitHub allows an account
a fixed number of questions an hour, shared with everything else that person runs: when it
refuses one for that, the connector stops asking for ten minutes (`--rate-limit-wait`) and
says so, once an hour at most, in an event tagged `rate-limit`.

Set EKIP_GH_BIN to override the `gh` binary (useful for local tests).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Callable

# Which repository git works on is the folder it is started in, never what the connector was
# started with: git sets these for a hook, and with one of them a push takes its files, its commits
# or its branch from another repository. Gone before any git or gh is started, for both.
for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_COMMON_DIR"):
    os.environ.pop(name, None)

HEX64 = re.compile(r"^[0-9a-f]{64}$")
# A whole commit id, of either kind of repository.
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
# What gh prints when GitHub refuses a question because the account's hourly allowance is spent.
RATE_LIMITED = re.compile(r"rate limit", re.IGNORECASE)
# How often a merge looks again while GitHub has not yet worked out whether it can merge.
MERGE_LOOKS = 6
# C4: the one shape of branch an action may name: under ekip/, lower-case letters, digits and
# dashes. Nothing git reads as a flag, a refspec (`+`, `:`) or a path (`..`) fits it.
BRANCH = re.compile(r"^ekip/[a-z0-9][a-z0-9-]{0,62}$")


def run(cmd: list[str], cwd: Path | None = None, input_bytes: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(cmd, cwd=cwd, input=input_bytes, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)


# C1: no hook from the repository runs in any git call the connector makes. Hooks may live in
# the tree (husky, pre-commit) and an agent's diff may edit them; the connector runs unsealed,
# with the network and the person's `gh` sign-in. So every call turns hooks off, and the
# file-system monitor, a program the repository's config may name, with them.
# Nor does a `git replace` of the person's stand in for a commit that is on the remote.
GIT = ["git", "--no-replace-objects", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"]


def gh_bin() -> str:
    return os.environ.get("EKIP_GH_BIN") or "gh"


def fail(msg: str) -> None:
    print(json.dumps({"ok": False, "error": msg[:500]}))
    sys.exit(0)


def sent_bytes(req: dict[str, Any], diff_ref: str) -> bytes:
    """C2 and R2: the bytes of the diff, as the node resolved them for the action's card.

    Only an item among the action's refs is sent (the hold read their stamps and the person's
    card showed them), and its bytes are those in the file the node wrote for this call. The
    connector fetches nothing from the swarm: an id is never followed to another item."""
    refs = req.get("refs")
    entry = None
    if isinstance(refs, list):
        entry = next((r for r in refs if isinstance(r, dict) and r.get("id") == diff_ref), None)
    if entry is None:
        fail(
            f"the diff {diff_ref[:12]} is not among the action's refs, so neither its hold nor the "
            "person's answer covered it: write the action again with the diff's id in its refs"
        )
    path = entry.get("path")
    if not isinstance(path, str) or not path:
        fail(f"the node handed no bytes for {diff_ref[:12]}")
    return Path(path).read_bytes()


def parse_action_body(body_text: str) -> dict[str, Any]:
    """Accept either structured JSON or Stage A's plain `<64-hex-id>\\n<title>` format."""
    stripped = body_text.strip()
    if stripped.startswith("{"):
        parsed = json.loads(stripped)
        if not isinstance(parsed, dict):
            raise ValueError("action JSON body must be an object")
        return parsed
    lines = [line.strip() for line in stripped.splitlines() if line.strip()]
    if lines and HEX64.match(lines[0]):
        title = lines[1] if len(lines) > 1 else f"ekip change {lines[0][:10]}"
        desc = "\n".join(lines[1:]) if len(lines) > 1 else title
        return {"diff": lines[0], "title": title, "body": desc}
    raise ValueError("action body must be JSON or start with a 64-hex diff event/blob id")


def opened(state: dict[str, Any]) -> list[dict[str, Any]]:
    """The pull requests this connector opened, as its state keeps them."""
    return [e for e in state.get("prs", {}).values() if isinstance(e, dict)]


def branch_of(data: dict[str, Any], default: str) -> str:
    branch = str(data.get("branch") or default)
    if not BRANCH.fullmatch(branch):
        fail(f"a branch is ekip/ then lower-case letters, digits and dashes, and {json.dumps(branch[:80])} is not")
    return branch


def free_here(repo: Path, branch: str) -> None:
    """Refuse a branch this repository already has: its commits may be nowhere else. Case is
    ignored, since a file system that ignores it keeps both names in one file."""
    refs = run([*GIT, "for-each-ref", "--format=%(refname)", "refs/heads/"], cwd=repo)
    if refs.returncode != 0:
        fail(f"could not check whether {branch} is a branch here: {refs.stderr.decode('utf-8', 'replace').strip()}")
    taken = {line.lower() for line in refs.stdout.decode("utf-8", "replace").splitlines()}
    if f"refs/heads/{branch}" in taken:
        fail(f"{branch} is already a branch in this repository, and it was left as it is: name another branch")


def no_base(data: dict[str, Any]) -> None:
    # C4: the base is the connector's own setting (--base, --base-branch), never the action's:
    # a base an agent chose could push local commits that were never meant for the remote
    if "base" in data:
        fail("an action does not choose its base: the connector's --base does")


def load_state(path: Path) -> dict[str, Any]:
    if path.is_file():
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    return {"prs": {}}


def save_state(path: Path, state: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(f".tmp.{os.getpid()}")
    tmp.write_text(json.dumps(state, indent=2), encoding="utf-8")
    os.replace(tmp, path)


def commit_at(where: Path, name: str) -> str:
    """The whole id of the commit `name` is, or "": what git is given from there on, so that no
    branch or tag of the person's that reads the same is taken for it."""
    got = run([*GIT, "rev-parse", "--verify", "--quiet", f"{name}^{{commit}}"], cwd=where)
    full = got.stdout.decode("utf-8", "replace").strip()
    return full if got.returncode == 0 and COMMIT.fullmatch(full) else ""


def short(repo: Path, commit: str) -> str:
    got = run([*GIT, "rev-parse", "--short", commit], cwd=repo)
    return got.stdout.decode("utf-8", "replace").strip() or commit


def on_remote(repo: Path, remote: str, branch: str) -> str:
    """The commit `branch` is at on the remote now, fetched. Neither a local branch, which may be
    called `<remote>/<branch>` too, nor what was last seen of the remote: either may hold commits
    that are not there, and a push on top would send them."""
    ref = f"refs/remotes/{remote}/{branch}"
    fetch = run([*GIT, "fetch", "--no-tags", remote, f"+refs/heads/{branch}:{ref}"], cwd=repo)
    if fetch.returncode != 0:
        there = run([*GIT, "ls-remote", "--exit-code", "--heads", remote, f"refs/heads/{branch}"], cwd=repo)
        if there.returncode == 2:
            fail(f"{branch} is no longer on {remote}. Nothing was sent, and it was not made again: open another pull request")
        raise RuntimeError(f"{branch} could not be fetched from {remote}: {fetch.stderr.decode('utf-8', 'replace').strip()}")
    full = commit_at(repo, ref)
    if not full:
        raise RuntimeError(f"{branch} could not be read after it was fetched from {remote}")
    return full


def own_tip(repo: Path, remote: str, state: dict[str, Any], branch: str) -> str:
    """The commit `branch` is at on the remote, when it is the one this connector last put there.
    On anything else nothing is pushed: a person's commit on top, an earlier commit, another
    branch under the same name. What it last put there is in its own state, as `tips`."""
    tip = on_remote(repo, remote, branch)
    # a push whose end was not seen (a crash, a connection that broke): it did land
    sent = state.get("sending", {}).get(branch)
    if isinstance(sent, dict) and sent.get("commit") == tip:
        state.setdefault("tips", {})[branch] = tip
    last = state.get("tips", {}).get(branch)
    if last == tip:
        return tip
    if not isinstance(last, str) or not COMMIT.fullmatch(last):
        fail(
            f"{branch} is at {tip} on {remote}, and this connector has no record of the last commit it put there. "
            "Nothing was sent. Check the branch and change it by hand, or open another pull request"
        )
    if run([*GIT, "merge-base", "--is-ancestor", last, tip], cwd=repo).returncode == 0:
        how = "has commits this connector did not put there"
    elif run([*GIT, "merge-base", "--is-ancestor", tip, last], cwd=repo).returncode == 0:
        how = "was taken back to an earlier commit"
    else:
        how = "was replaced"
    fail(
        f"{branch} {how}: on {remote} it is at {tip}, and this connector last put {last} there. Nothing was sent. "
        "Look at both and settle it by hand: put the branch back to the connector's commit, or go on with it yourself"
    )
    return ""


def publish(wt: Path, remote: str, branch: str, new: str, onto: str, old: str) -> None:
    """Push the commit `new`, made on `onto`, to `branch`, only while the remote has it at `old`,
    or, when `old` is "", while it does not have it. The remote itself compares, as it writes.
    git's name for that is a lease, and with one it would also replace history: `new` is one
    commit on `onto` and no other, so there is none to replace."""
    raw = run([*GIT, "cat-file", "commit", new], cwd=wt)
    head = raw.stdout.decode("utf-8", "replace").split("\n\n", 1)[0].splitlines()
    if raw.returncode != 0 or [line[7:] for line in head if line.startswith("parent ")] != [onto] or old not in ("", onto):
        raise RuntimeError(f"the new commit is not one commit on {onto}: nothing was sent")
    ref = f"refs/heads/{branch}"
    push = run([*GIT, "push", "--no-verify", f"--force-with-lease={ref}:{old}", remote, f"{new}:{ref}"], cwd=wt)
    if push.returncode != 0:
        only = f"it is still at {old[:12]}" if old else "there is no such branch"
        raise RuntimeError(f"git push failed (it is sent to {branch} on {remote} only while {only}): {push.stderr.decode('utf-8', 'replace').strip()}")


def sending(state: dict[str, Any], state_path: Path, branch: str, what: str, commit: str) -> None:
    """Kept before a push, so that one that lands and is not seen to is known for the connector's."""
    state.setdefault("sending", {})[branch] = {"what": what, "commit": commit}
    save_state(state_path, state)


def landed(state: dict[str, Any], branch: str, what: str, tip: str) -> bool:
    """Is the branch at the commit `what` was sending when it stopped? Then it is not done twice."""
    sent = state.get("sending", {}).get(branch)
    return isinstance(sent, dict) and sent.get("what") == what and sent.get("commit") == tip


def arrived(state: dict[str, Any], branch: str, commit: str) -> None:
    state.setdefault("tips", {})[branch] = commit
    state.get("sending", {}).pop(branch, None)


def apply_diff_and_push(
    repo: Path,
    remote: str,
    branch: str,
    onto: str,
    old: str,
    diff_bytes: bytes,
    commit_msg: str,
    dry_run: bool,
    before: Callable[[str], None] = lambda commit: None,
) -> str:
    """One commit with the diff on the commit `onto`, pushed to `branch`. `old` is where the
    remote has the branch, "" when this makes it. Returns the new commit's id; `before` is
    given it just before the push.

    No branch of the repository is moved: the work is done on no branch. A new one is made at the
    commit, only if it is not there, and removed again if the push fails. A push to a branch
    already on the remote leaves the local one, which may hold commits of its own."""
    tmp_dir = Path(tempfile.mkdtemp(prefix="ekip-gh-wt-"))
    wt = tmp_dir / "worktree"
    try:
        wt_add = run([*GIT, "worktree", "add", "--detach", str(wt), onto], cwd=repo)
        if wt_add.returncode != 0:
            raise RuntimeError(f"git worktree add failed: {wt_add.stderr.decode('utf-8', 'replace').strip()}")

        ap = run([*GIT, "apply", "--whitespace=nowarn", "-"], cwd=wt, input_bytes=diff_bytes)
        if ap.returncode != 0:
            raise RuntimeError(f"git apply failed: {ap.stderr.decode('utf-8', 'replace').strip()}")

        add = run([*GIT, "add", "-A"], cwd=wt)
        if add.returncode != 0:
            raise RuntimeError(f"git add failed: {add.stderr.decode('utf-8', 'replace').strip()}")

        env_git = [
            *GIT,
            "-c",
            "user.name=ekip-bot",
            "-c",
            "user.email=ekip-bot@users.noreply.github.com",
            "commit",
            "--no-verify",
            "-m",
            commit_msg,
        ]
        cm = run(env_git, cwd=wt)
        if cm.returncode != 0:
            raise RuntimeError(f"git commit failed: {cm.stderr.decode('utf-8', 'replace').strip()}")

        full = commit_at(wt, "HEAD")
        if not full:
            raise RuntimeError("the new commit could not be read")
        ref = f"refs/heads/{branch}"
        if not old:
            # the empty old value: only when there is no such branch
            made = run([*GIT, "update-ref", ref, full, ""], cwd=wt)
            if made.returncode != 0:
                raise RuntimeError(f"{branch} could not be made: {made.stderr.decode('utf-8', 'replace').strip()}")
        if not dry_run:
            before(full)
            try:
                publish(wt, remote, branch, full, onto, old)
            except RuntimeError:
                if not old:
                    run([*GIT, "update-ref", "-d", ref, full], cwd=wt)
                raise
            if not old:
                # a convenience, for a later `git pull` on it: without it nothing is lost
                run([*GIT, "branch", f"--set-upstream-to=refs/remotes/{remote}/{branch}", branch], cwd=repo)
        return full
    finally:
        run([*GIT, "worktree", "remove", "--force", str(wt)], cwd=repo)
        shutil.rmtree(tmp_dir, ignore_errors=True)


def handle_apply(req: dict[str, Any], args: argparse.Namespace, state_path: Path) -> None:
    act = str(req.get("act", ""))
    kind = str(req.get("kind", ""))
    body_text = req.get("body")
    if not isinstance(body_text, str) or not body_text.strip():
        fail("action body must be non-empty UTF-8 text")

    data = parse_action_body(body_text)
    state = load_state(state_path)
    repo = Path(args.repo).resolve()

    if kind in ("pr_open", "apply"):
        # Idempotence: if this action already opened a PR, return its URL immediately.
        existing = state.get("prs", {}).get(act)
        if isinstance(existing, dict) and existing.get("url"):
            print(json.dumps({"ok": True, "outside": existing["url"]}))
            return

        diff_ref = str(data.get("diff", "")).strip()
        if not HEX64.match(diff_ref):
            fail("pr_open requires a 64-hex `diff` event or blob id")
        no_base(data)
        branch = branch_of(data, f"ekip/{act[:12]}")
        if any(e.get("branch") == branch for e in opened(state)):
            fail(f"{branch} is already the branch of a pull request this connector opened: push to it with pr_push")
        free_here(repo, branch)
        # second read: nor onto a branch already on the remote that this connector did not open
        check = run([*GIT, "ls-remote", "--exit-code", "--heads", args.remote, f"refs/heads/{branch}"], cwd=repo)
        if check.returncode == 0:
            fail(f"{branch} is already on {args.remote}, and this connector did not open it")
        if check.returncode != 2:
            err = check.stderr.decode("utf-8", "replace").strip() or f"exit {check.returncode}"
            fail(f"could not check whether {branch} is on {args.remote}: {err}")
        diff_bytes = sent_bytes(req, diff_ref)
        base = commit_at(repo, args.base)
        if not base:
            fail(f"the connector's --base, {args.base}, is not a commit of this repository")
        title = str(data.get("title") or f"ekip: change {act[:10]}")
        pr_body = str(data.get("body") or f"Submitted by ekip action `{act}` (admitted diff `{diff_ref}`).")

        full = apply_diff_and_push(repo, args.remote, branch, base, "", diff_bytes, title, args.dry_run)
        sha = short(repo, full)
        if args.dry_run:
            outside = f"dry-run:{branch}@{sha}"
            state.setdefault("prs", {})[act] = {"branch": branch, "url": outside, "sha": sha}
            save_state(state_path, state)
            print(json.dumps({"ok": True, "outside": outside}))
            return

        # every value as --flag=value: a title or body an agent wrote is never read as a flag
        gh_cmd = [gh_bin(), "pr", "create", f"--head={branch}", f"--title={title}", f"--body={pr_body}"]
        if args.base_branch:
            gh_cmd.append(f"--base={args.base_branch}")
        res = run(gh_cmd, cwd=repo)
        if res.returncode != 0:
            fail(f"gh pr create failed: {res.stderr.decode('utf-8', 'replace').strip()}")
        pr_url = res.stdout.decode("utf-8", "replace").strip().splitlines()[-1].strip()
        state.setdefault("prs", {})[act] = {"branch": branch, "url": pr_url, "sha": sha}
        arrived(state, branch, full)
        save_state(state_path, state)
        print(json.dumps({"ok": True, "outside": pr_url}))
        return

    if kind == "pr_push":
        # Idempotence: a push this action already made is not made twice.
        pushed = state.get("pushes", {}).get(act)
        if isinstance(pushed, dict) and pushed.get("outside"):
            print(json.dumps({"ok": True, "outside": pushed["outside"]}))
            return
        diff_ref = str(data.get("diff", "")).strip()
        if not HEX64.match(diff_ref) or not data.get("branch"):
            fail("pr_push requires `diff` (64-hex id) and `branch`")
        no_base(data)
        branch = branch_of(data, "")
        # C4: only to the branch of a pull request this connector opened
        if not any(e.get("branch") == branch for e in opened(state)):
            fail(f"{branch} is not the branch of a pull request this connector opened")
        diff_bytes = sent_bytes(req, diff_ref)
        msg = str(data.get("message") or f"ekip: update {act[:10]}")
        tip = own_tip(repo, args.remote, state, branch)
        if landed(state, branch, f"push {act}", tip):
            full = tip
        else:
            full = apply_diff_and_push(
                repo, args.remote, branch, tip, tip, diff_bytes, msg, args.dry_run,
                before=lambda commit: sending(state, state_path, branch, f"push {act}", commit),
            )
        if not args.dry_run:
            arrived(state, branch, full)
        outside = f"{branch}@{short(repo, full)}"
        # kept for an undo: which commit, on which branch
        state.setdefault("pushes", {})[act] = {"branch": branch, "sha": full, "outside": outside, "dry_run": bool(args.dry_run)}
        save_state(state_path, state)
        print(json.dumps({"ok": True, "outside": outside}))
        return

    if kind == "pr_reply":
        pr = str(data.get("pr", "")).strip()
        comment = str(data.get("body", "")).strip()
        if not pr or not comment:
            fail("pr_reply requires `pr` and `body`")
        pr = own_pr(state, pr)
        if args.dry_run:
            print(json.dumps({"ok": True, "outside": f"dry-run:comment:{pr}:{act[:8]}"}))
            return
        res = run([gh_bin(), "pr", "comment", pr, f"--body={comment}"], cwd=repo)
        if res.returncode != 0:
            fail(f"gh pr comment failed: {res.stderr.decode('utf-8', 'replace').strip()}")
        # the comment's address, which gh prints last: an undo deletes the comment by it
        lines = res.stdout.decode("utf-8", "replace").strip().splitlines()
        out = lines[-1].strip() if lines else f"pr:{pr}:comment:{act[:8]}"
        print(json.dumps({"ok": True, "outside": out}))
        return

    if kind == "pr_merge":
        pr = own_pr(state, str(data.get("pr", "")).strip())
        if args.dry_run:
            print(json.dumps({"ok": True, "outside": f"dry-run:merge:{pr}"}))
            return
        seen: dict[str, Any] = {}
        for look in range(MERGE_LOOKS):
            view = run([gh_bin(), "pr", "view", pr, "--json", "state,isDraft,mergeable,headRefOid,statusCheckRollup"], cwd=repo)
            if view.returncode != 0:
                err = view.stderr.decode("utf-8", "replace").strip()
                if RATE_LIMITED.search(err):
                    fail("not merged: GitHub's hourly limit for this account is used up, so the pull request could not be looked at. Nothing was changed: ask again in a few minutes")
                fail(f"gh pr view failed: {err}")
            seen = json.loads(view.stdout.decode("utf-8", "replace") or "{}")
            # GitHub works out `mergeable` only when first asked and answers UNKNOWN meanwhile
            if seen.get("state") != "OPEN" or not undecided(seen) or look == MERGE_LOOKS - 1:
                break
            time.sleep(max(0.0, args.merge_wait))
        head = str(seen.get("headRefOid") or "")
        if seen.get("state") == "MERGED":
            # Idempotence: merged already, by this action or by a person
            print(json.dumps({"ok": True, "outside": f"merged:{pr}@{head[:12]}"}))
            return
        why = not_mergeable(seen)
        if why:
            fail(f"not merged: {why}")
        # at the commit that was looked at: a push that lands in between is not merged unseen
        res = run([gh_bin(), "pr", "merge", pr, f"--{args.merge_method}", f"--match-head-commit={head}"], cwd=repo)
        if res.returncode != 0:
            fail(f"gh pr merge failed: {res.stderr.decode('utf-8', 'replace').strip()}")
        print(json.dumps({"ok": True, "outside": f"merged:{pr}@{head[:12]}"}))
        return

    fail(f"unsupported action kind \"{kind}\"")


def own_pr(state: dict[str, Any], pr: str) -> str:
    """C4: the address of a pull request this connector opened, named by its address or its
    number. What reaches gh is the address the connector kept, never the action's text."""
    urls = [e["url"] for e in opened(state) if isinstance(e.get("url"), str) and not e["url"].startswith("dry-run:")]
    match = [u for u in urls if u == pr or (pr.isdigit() and u.rstrip("/").rsplit("/", 1)[-1] == pr)]
    if not pr or len(set(match)) != 1:
        fail(f"{json.dumps(pr[:80])} is not a pull request this connector opened")
    return match[0]


def checks_not_green(rollup: Any) -> str:
    """Why a pull request's checks are not green; empty when they are. Green means every check
    finished and none failed, and there is at least one."""
    checks = [c for c in (rollup or []) if isinstance(c, dict)]
    if not checks:
        return "it has no checks: a merge waits for at least one green check"
    for chk in checks:
        name = str(chk.get("name") or chk.get("context") or "a check")[:80]
        # a check run has a status and a conclusion; a commit status has a state
        if "state" in chk and "conclusion" not in chk:
            done, verdict = str(chk.get("state") or "").upper() not in ("PENDING", "EXPECTED", ""), str(chk.get("state") or "").upper()
        else:
            done, verdict = str(chk.get("status") or "").upper() == "COMPLETED", str(chk.get("conclusion") or "").upper()
        if not done:
            return f"the check {json.dumps(name)} has not finished"
        if verdict not in ("SUCCESS", "NEUTRAL", "SKIPPED"):
            return f"the check {json.dumps(name)} is {verdict.lower() or 'not green'}"
    return ""


def not_mergeable(seen: dict[str, Any]) -> str:
    """Why a pull request, as `gh pr view` shows it, is not merged by this connector; empty when
    it may be."""
    if seen.get("state") != "OPEN":
        return f"the pull request is {str(seen.get('state') or 'in an unknown state').lower()}"
    if seen.get("isDraft"):
        return "the pull request is a draft"
    if not re.fullmatch(r"[0-9a-f]{40}", str(seen.get("headRefOid") or "")):
        return "GitHub named no head commit"
    why = checks_not_green(seen.get("statusCheckRollup"))
    if why:
        return why
    if undecided(seen):
        return "GitHub has not yet said whether it can be merged. Nothing was changed: ask again in a minute"
    if seen.get("mergeable") != "MERGEABLE":
        return f"GitHub says it cannot be merged as it is ({str(seen.get('mergeable')).lower()})"
    return ""


def undecided(seen: dict[str, Any]) -> bool:
    """Whether GitHub has yet to say if the pull request can be merged."""
    return seen.get("mergeable") in (None, "", "UNKNOWN")


BOT = ["-c", "user.name=ekip-bot", "-c", "user.email=ekip-bot@users.noreply.github.com"]
# The address `gh pr comment` prints: the pull request, then the comment's number.
COMMENT = re.compile(r"^(https://([A-Za-z0-9.-]+)/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/pull/[0-9]+)#issuecomment-([0-9]+)$")


def revert_push(act: str, args: argparse.Namespace, repo: Path, state: dict[str, Any], state_path: Path) -> None:
    """Take a push back: a commit that undoes it, pushed on top of the branch, which is as this
    connector left it (`own_tip`)."""
    entry = state.get("pushes", {}).get(act)
    if not isinstance(entry, dict) or not entry.get("sha") or not BRANCH.fullmatch(str(entry.get("branch", ""))):
        fail("this connector kept no record of that push: it cannot be taken back from here")
    if entry.get("reverted"):
        return
    branch, sha = str(entry["branch"]), str(entry["sha"])
    if entry.get("dry_run") or args.dry_run:
        entry["reverted"] = "dry-run"
        save_state(state_path, state)
        return
    start = own_tip(repo, args.remote, state, branch)
    if landed(state, branch, f"undo {act}", start):
        entry["reverted"] = start
        arrived(state, branch, start)
        save_state(state_path, state)
        return
    tmp_dir = Path(tempfile.mkdtemp(prefix="ekip-gh-wt-"))
    wt = tmp_dir / "worktree"
    try:
        add = run([*GIT, "worktree", "add", "--detach", str(wt), start], cwd=repo)
        if add.returncode != 0:
            fail(f"git worktree add failed: {add.stderr.decode('utf-8', 'replace').strip()}")
        if run([*GIT, "merge-base", "--is-ancestor", sha, "HEAD"], cwd=wt).returncode != 0:
            fail(f"that push is no longer on {branch}: there is nothing to take back")
        rv = run([*GIT, *BOT, "revert", "--no-edit", sha], cwd=wt)
        if rv.returncode != 0:
            fail(f"later pushes to {branch} changed the same lines: this push cannot be taken back cleanly")
        new = commit_at(wt, "HEAD")
        if not new:
            fail("the commit that takes the push back could not be read")
        # one more commit: nothing is rewritten, and a branch that moved refuses it
        sending(state, state_path, branch, f"undo {act}", new)
        publish(wt, args.remote, branch, new, start, start)
        entry["reverted"] = new
        arrived(state, branch, new)
        save_state(state_path, state)
    finally:
        run([*GIT, "worktree", "remove", "--force", str(wt)], cwd=repo)
        shutil.rmtree(tmp_dir, ignore_errors=True)


def revert_reply(outside: Any, repo: Path, state: dict[str, Any]) -> None:
    """Take a comment back: delete it. Only a comment on a pull request this connector opened."""
    if isinstance(outside, str) and outside.startswith("dry-run:"):
        return
    found = COMMENT.fullmatch(outside) if isinstance(outside, str) else None
    if not found:
        fail("no address was kept for that comment: it cannot be taken back from here")
    pr_url, host, owner, name, number = found.groups()
    if not any(e.get("url") == pr_url for e in opened(state)):
        fail("that comment is not on a pull request this connector opened")
    cmd = [gh_bin(), "api", "--method=DELETE", f"--hostname={host}", f"repos/{owner}/{name}/issues/comments/{number}"]
    res = run(cmd, cwd=repo)
    if res.returncode != 0:
        fail(f"gh could not delete the comment: {res.stderr.decode('utf-8', 'replace').strip()}")


def handle_revert(req: dict[str, Any], args: argparse.Namespace, state_path: Path) -> None:
    act = str(req.get("act", ""))
    kind = str(req.get("kind", ""))
    outside = req.get("outside")
    repo = Path(args.repo).resolve()
    state = load_state(state_path)
    # C3: `ok: true` only when the outside really changed back; every other path is `fail`
    if kind == "pr_push":
        revert_push(act, args, repo, state, state_path)
    elif kind == "pr_reply":
        revert_reply(outside, repo, state)
    elif kind == "pr_merge":
        fail("a merge cannot be taken back by this connector: open a pull request that reverts it")
    elif kind in ("pr_open", "apply"):
        if isinstance(outside, str) and outside and not outside.startswith("dry-run:"):
            res = run([gh_bin(), "pr", "close", outside, "--comment=Closed via ekip undo."], cwd=repo)
            if res.returncode != 0:
                fail(f"gh pr close failed: {res.stderr.decode('utf-8', 'replace').strip()}")
    else:
        fail(f"{kind} cannot be taken back by this connector: declare it final (--kind {kind}=approval,final)")
    print(json.dumps({"ok": True}))


def handle_poll(req: dict[str, Any], args: argparse.Namespace, state_path: Path) -> None:
    cursor = req.get("cursor")
    if not isinstance(cursor, dict):
        cursor = {}
    seen = set(cursor.get("seen", [])) if isinstance(cursor.get("seen"), list) else set()

    # The adapter asks every second; GitHub is asked far less often. An answer with no cursor
    # leaves the kept one as it is.
    now = int(time.time())
    last, until, said = (cursor.get(k) if isinstance(cursor.get(k), int) else None for k in ("polled_at", "wait_until", "limit_said_at"))
    if (until is not None and now < until) or (last is not None and 0 <= now - last < max(0, args.poll_every)):
        print(json.dumps({"ok": True, "events": []}))
        return

    state = load_state(state_path)
    targets: list[str] = list(args.watch_pr or [])
    for entry in state.get("prs", {}).values():
        if isinstance(entry, dict):
            url = entry.get("url")
            if isinstance(url, str) and url and not url.startswith("dry-run:") and url not in targets:
                targets.append(url)

    repo = Path(args.repo).resolve()
    events: list[dict[str, Any]] = []
    limited = False

    for target in targets:
        # merged is the end of it: nothing more is asked about that pull request
        if f"state:{target.rstrip('/').rsplit('/', 1)[-1]}:MERGED" in seen:
            continue
        res = run(
            [gh_bin(), "pr", "view", target, "--json", "number,url,state,comments,reviews,statusCheckRollup,headRefOid,headRefName"],
            cwd=repo,
        )
        if res.returncode != 0:
            if RATE_LIMITED.search(res.stderr.decode("utf-8", "replace")):
                limited = True
                break
            continue
        try:
            pr = json.loads(res.stdout.decode("utf-8"))
        except Exception:
            continue
        num = pr.get("number", target)
        pr_tag = f"pr:{num}"

        for c in pr.get("comments") or []:
            cid = f"comment:{num}:{c.get('id') or c.get('url') or c.get('createdAt')}"
            if cid in seen:
                continue
            seen.add(cid)
            author = (c.get("author") or {}).get("login") or "unknown"
            body = (c.get("body") or "").strip()
            events.append({
                "body": f"[PR #{num} comment by {author}]\n{body}",
                "tags": ["github", pr_tag, f"author:{author}"],
            })

        for r in pr.get("reviews") or []:
            rid = f"review:{num}:{r.get('id') or r.get('submittedAt')}"
            if rid in seen:
                continue
            seen.add(rid)
            author = (r.get("author") or {}).get("login") or "unknown"
            rstate = r.get("state") or "COMMENTED"
            body = (r.get("body") or "").strip()
            events.append({
                "body": f"[PR #{num} review ({rstate}) by {author}]\n{body}",
                "tags": ["github", pr_tag, f"author:{author}", f"review:{rstate.lower()}"],
            })

        for chk in pr.get("statusCheckRollup") or []:
            conclusion = (chk.get("conclusion") or "").upper()
            if conclusion not in ("FAILURE", "ERROR", "TIMED_OUT"):
                continue
            name = chk.get("name") or chk.get("context") or "check"
            kid = f"check:{num}:{name}:{chk.get('completedAt') or conclusion}"
            if kid in seen:
                continue
            seen.add(kid)
            details = chk.get("detailsUrl") or ""
            events.append({
                "body": f"[PR #{num} CI {conclusion}] {name} {details}".strip(),
                "tags": ["github", pr_tag, "ci:fail"],
            })

        # Where it stands, once each: the pull request is open (so whoever asked for it learns
        # its number and address), the checks of a commit all finished green, and it was merged
        # or closed. Without these a pull request that is ready looks like one nobody saw.
        head = str(pr.get("headRefOid") or "")
        branch = str(pr.get("headRefName") or "")
        on_branch = f" on {branch}" if BRANCH.fullmatch(branch) else ""
        if head and not checks_not_green(pr.get("statusCheckRollup")):
            gid = f"green:{num}:{head}"
            if gid not in seen:
                seen.add(gid)
                count = len(pr.get("statusCheckRollup") or [])
                events.append({
                    "body": f"[PR #{num} CI GREEN] all {count} checks passed at {head[:12]}{on_branch}",
                    "tags": ["github", pr_tag, "ci:pass"],
                })
        pr_state = str(pr.get("state") or "").upper()
        if pr_state in ("OPEN", "MERGED", "CLOSED"):
            sid = f"state:{num}:{pr_state}"
            if sid not in seen:
                seen.add(sid)
                address = pr.get("url") if isinstance(pr.get("url"), str) else target
                events.append({
                    "body": f"[PR #{num} {pr_state}]{on_branch} {address}",
                    "tags": ["github", pr_tag, f"state:{pr_state.lower()}"],
                })

    # Keep cursor bounded to the last 2000 seen ids
    seen_list = sorted(seen)[-2000:]
    next_cursor: dict[str, Any] = {"seen": seen_list, "polled_at": now}
    if said is not None:
        next_cursor["limit_said_at"] = said
    if limited:
        wait = max(0, args.rate_limit_wait)
        next_cursor["wait_until"] = now + wait
        if said is None or not 0 <= now - said < 3600:
            next_cursor["limit_said_at"] = now
            events.append({
                "body": f"[GitHub] this account's hourly limit of questions to GitHub is used up. News of pull requests stops for {max(1, wait // 60)} minutes, and a merge asked for now is refused. Nothing is lost: wait, then ask again.",
                "tags": ["github", "rate-limit"],
            })
    print(json.dumps({"ok": True, "events": events, "cursor": next_cursor}))


def main() -> None:
    parser = argparse.ArgumentParser(description="ekip Ring-2 GitHub PR & CodeRabbit connector")
    parser.add_argument("--repo", required=True, help="Path to local git repository")
    parser.add_argument("--remote", default="origin", help="Git remote to push branches to (default: origin)")
    parser.add_argument("--base", default="HEAD", help="Git ref to base new PR branches on (default: HEAD)")
    parser.add_argument("--base-branch", default="", help="Optional target branch passed to `gh pr create --base`")
    parser.add_argument("--merge-method", default="merge", choices=["merge", "squash", "rebase"], help="How pr_merge merges (default: merge)")
    parser.add_argument("--poll-every", type=int, default=60, help="Seconds between two looks at GitHub for news (default: 60)")
    parser.add_argument("--rate-limit-wait", type=int, default=600, help="Seconds without asking GitHub after it refused for the hourly limit (default: 600)")
    parser.add_argument("--merge-wait", type=float, default=2.0, help="Seconds between two looks while GitHub has not said whether a pull request can merge (default: 2)")
    parser.add_argument("--watch-pr", action="append", default=[], help="PR number or URL to poll for comments/reviews/CI (repeatable)")
    parser.add_argument("--state", default="", help="Path to connector state JSON (default: gh_pr_state.json in EKIP_ADAPTER_STATE or the system temporary directory if unset)")
    parser.add_argument("--dry-run", action="store_true", help="Apply & commit in a temporary worktree without pushing or calling gh")
    args = parser.parse_args()

    raw_in = sys.stdin.read()
    try:
        req = json.loads(raw_in)
    except Exception as exc:
        fail(f"invalid JSON request on stdin: {exc}")

    state_root = Path(os.environ.get("EKIP_ADAPTER_STATE") or tempfile.gettempdir())
    default_state = state_root / "gh_pr_state.json"
    state_path = Path(args.state) if args.state else default_state

    try:
        op = req.get("op")
        if op == "apply":
            handle_apply(req, args, state_path)
        elif op == "revert":
            handle_revert(req, args, state_path)
        elif op == "poll":
            handle_poll(req, args, state_path)
        else:
            fail(f"unknown op \"{op}\"")
    except Exception as exc:
        fail(str(exc))


if __name__ == "__main__":
    main()
