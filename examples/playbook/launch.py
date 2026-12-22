"""Install once into an isolated clone. No models open until serve() runs."""

import argparse
import fcntl
import hashlib
import json
import os
import subprocess as sp
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import pulse

PY = Path(sys.executable).resolve()
FLAGS = [
    "--open",
    "--max-agents",
    "32",
    "--max-sessions",
    "6",
    "--person-slots",
    "0",
    "--budget-basis",
    "total",
]
CAP = 40_000_000


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def lock(home):
    home.mkdir(mode=0o700, parents=True, exist_ok=True)
    file = (home / "session.lock").open("a")
    try:
        fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        file.close()
        raise SystemExit(
            f"Another factory is running in {home}. Stop it with Ctrl-C first."
        )
    return file


def cli(binary, repo, *args):
    return sp.check_output(
        [binary, *args], cwd=repo, stdin=sp.DEVNULL, text=True, timeout=60
    ).strip()


def fingerprint():
    names = ["starter.json", "starter.md", "pulse.py", "review.py", "grid.py", "recovery.py"]
    names.extend(
        i["file"] for i in json.loads((HERE / "starter.json").read_text())["items"]
    )
    return hashlib.sha256(b"".join((HERE / f).read_bytes() for f in names)).hexdigest()


def install(binary, source, home, *, standin=None, follow=False):
    """--make only configures the node. Tests substitute every body before serving."""
    repo = home / "repo"
    ready = home / "installed.json"

    def call(*args):
        return cli(binary, repo, *args)

    watch = [str(PY), "-IB", str(HERE / "pulse.py"), str(repo)]
    if follow:
        require(not standin, "No upstream access during rehearsal")
        watch.append("--follow-ekip")
    config = {
        "repo": str(repo),
        "source": str(source),
        "starter": str(HERE),
        "version": fingerprint(),
        "test": bool(standin),
        "follow": follow,
    }
    if not ready.exists():
        require(
            not repo.exists(), "Unregistered checkout exists. Preserved for inspection."
        )
        sp.run(
            [
                "/usr/bin/git",
                "clone",
                "-q",
                "--no-local",
                "--branch",
                "main",
                source,
                repo,
            ],
            check=True,
        )
        pulse.git(
            repo, "remote", "set-url", "--push", "origin", "disabled://local-only"
        )
        call(
            "up",
            "--make",
            "--starter",
            HERE,
            "--as",
            "operator",
            "--orchestrator",
            "claude",
            "--no-tidy",
            *FLAGS,
        )
        if standin:
            for body in ("orchestrator", "claude", "codex", "agy"):
                call("body", body, "--open", "--", PY, "-IB", standin, "worker")
                require(str(standin) in call("body", body), "Unbound test body")
        call(
            "watch",
            "--in",
            "grid",
            "--every",
            "1000" if standin else "30000",
            "--timeout",
            "40000",
            "--as",
            "operator",
            "--",
            *watch,
        )
        call(
            "subscribe",
            "--repeat",
            "--in",
            "grid",
            "--tag",
            "cmd",
            "--origin",
            "outside",
            "--as",
            "orchestrator",
        )
        prior = source.parent / "quality.json"
        if prior.exists():
            history = json.loads(prior.read_text())
            if history.get("repo") == str(source):
                refs = {
                    line.split()[1]: line.split()[0]
                    for line in pulse.git(
                        repo,
                        "for-each-ref",
                        "--format=%(objectname) %(refname:strip=3)",
                        "refs/remotes/origin/qf/",
                    ).splitlines()
                }
                items = [
                    {"branch": "origin/" + b, "revision": sha}
                    for b, sha in refs.items()
                ]
                for i in range(0, len(items), 8):
                    call(
                        "emit",
                        "--in",
                        "grid",
                        "--as",
                        "operator",
                        "--tag",
                        "prior-work",
                        "--body",
                        json.dumps(items[i : i + 8]),
                    )
                for rule in history.get("invariants", [])[:48]:
                    call(
                        "emit",
                        "--in",
                        "grid",
                        "--as",
                        "operator",
                        "--tag",
                        "prior-work",
                        "--body",
                        json.dumps(
                            {
                                k: str(rule.get(k, ""))[:180]
                                for k in ("id", "text", "revision")
                            },
                            ensure_ascii=False,
                        ),
                    )
        pulse.run(repo)
        pulse.save(ready, config)
    require(
        json.loads(ready.read_text()) == config,
        "Different starter, source or test mode. Use a fresh installation folder.",
    )
    require(
        pulse.git(repo, "remote", "get-url", "--push", "origin")
        == "disabled://local-only",
        "Unexpected push destination",
    )
    require("every line" in call("verify"), "Could not verify local log")
    watches = [
        json.loads(line) for line in call("watch", "--as", "operator").splitlines()
    ]
    require(
        len(watches) == 1 and watches[0]["command"] == watch,
        "Expected one playbook watch",
    )
    return repo


def serve(binary, repo, hq):
    dashboard = None
    if hq:
        require((hq / "dist/index.html").exists(), "Build the HQ app first")
        dashboard = sp.Popen(
            ["node", "bridge/serve.ts", "--port", "5187"],
            cwd=hq,
            env=dict(
                os.environ,
                EKIP_APP_HOME=str(repo.parent / "hq"),
                EKIP_BIN=str(binary),
                EKIP_APP_FOLDER=str(repo),
            ),
            stdin=sp.DEVNULL,
            start_new_session=True,
        )
        time.sleep(1)
        require(dashboard.poll() is None, "HQ could not start on port 5187")
        print(
            "HQ · http://127.0.0.1:5187/#/changes · http://127.0.0.1:5187/#/invariants",
            flush=True,
        )
    try:
        print(
            "Local functional QA · open agents use your sign-ins · no dollar ceiling · Ctrl-C stops",
            flush=True,
        )
        with sp.Popen(
            ["/usr/bin/caffeinate", "-i", binary, "up", "--peer-notices", *FLAGS],
            cwd=repo,
        ) as p:
            try:
                return p.wait()
            except KeyboardInterrupt:
                return p.wait()
    finally:
        if dashboard and dashboard.poll() is None:
            dashboard.terminate()
            dashboard.wait(timeout=10)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    for arg in ("source", "home", "binary", "hq"):
        parser.add_argument(
            "--" + arg, type=lambda s: Path(s).resolve(), required=arg != "hq"
        )
    parser.add_argument(
        "--previous",
        action="store_true",
        help="Hand off the existing local quality factory",
    )
    parser.add_argument("--follow-ekip", action="store_true")
    parser.add_argument("--prepare", action="store_true")
    args = parser.parse_args()
    binary, home, source = args.binary, args.home, args.source
    require((source / ".git").exists(), "Missing source checkout")
    if args.previous:
        require((source / ".ekip/log").is_dir(), "Previous factory log missing")
    with lock(home):
        prior = lock(source.parent) if args.previous else None
        try:
            if prior:
                require(
                    json.loads((source.parent / "installed.json").read_text())["repo"]
                    == str(source),
                    "Unrecognized previous factory",
                )
            repo = install(binary, source, home, follow=args.follow_ekip)
            if args.prepare:
                return 0
            used = 0
            if prior:
                used = json.loads(
                    cli(binary, source, "budget", "--budget-basis", "total")
                )["used_today"]
                while used >= CAP:
                    print(
                        "Prior factory reached today's 40M. Waiting for the UTC day to turn. Ctrl-C cancels.",
                        flush=True,
                    )
                    time.sleep(max(1, 86401 - time.time() % 86400))
                    used = json.loads(
                        cli(binary, source, "budget", "--budget-basis", "total")
                    )["used_today"]
            limit = CAP - used
            budget = json.loads(cli(binary, repo, "budget"))
            last = home / "budget.json"
            if (
                last.exists()
                and json.loads(last.read_text())["limit"] != budget["budget"]
            ):
                limit = min(limit, budget["budget"])
            if limit != budget["budget"]:
                cli(binary, repo, "budget", f"{limit}/day", "--as", "operator")
            require(
                json.loads(cli(binary, repo, "budget"))["budget"] == limit,
                "Budget mismatch",
            )
            pulse.save(last, {"limit": limit})
            print(
                f"Prior usage {used:,} · this node {limit:,}/day total · up to six concurrent · {repo}",
                flush=True,
            )
            return serve(binary, repo, args.hq)
        finally:
            if prior:
                prior.close()


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
