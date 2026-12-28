#!/usr/bin/env python3
"""Normalised shape extractor and comparator for ekip teams (Plan Step 5 & Property 11).

    python3 -IB teams/check/shape.py <swarm_or_folder_a> [<swarm_or_folder_b>] \
        [--team <name>] [--state-a <dir>] [--state-b <dir>] [--json]

Compares:
  - role names, body and model per role, seed hashes
  - local space names and rules
  - setup item names/tags and content hashes
  - watch kinds and triggers (paths relativised, ids ignored)
  - standing subscription targets and filters

Ignores: absolute paths, generated ids, timestamps, and runtime events.
Exits 0 if equal (or single-target dump), 1 if unequal, 2 on error.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import monitors  # noqa: E402


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _strip_team(name: str, team: str | None) -> str:
    if team:
        if name.startswith(team + "."):
            return name[len(team) + 1 :]
        if name.startswith(team + "-"):
            return name[len(team) + 1 :]
    if "." in name:
        return name.split(".", 1)[1]
    return name


def _norm_rel_path(path_str: str, base: Path | None = None) -> str:
    p = Path(path_str)
    if base is not None and p.is_absolute():
        try:
            p = p.resolve().relative_to(base.resolve())
        except ValueError:
            p = Path(p.name)
    s = p.as_posix().lstrip("./")
    return s or "."


def _normalise_seed(
    text: str,
    id_to_local_space: dict[str, str],
    team: str | None,
    *,
    swarm_root: Path | None = None,
    item_id_to_label: dict[str, str] | None = None,
) -> str:
    out = text
    if swarm_root is not None:
        for p in sorted({str(swarm_root.resolve()), str(swarm_root)}, key=len, reverse=True):
            out = out.replace(p, "{project}")
    for sid, local in sorted(id_to_local_space.items(), key=lambda kv: -len(kv[0])):
        out = out.replace(sid, f"{{space:{local}}}")
    if item_id_to_label:
        for iid, label in sorted(item_id_to_label.items(), key=lambda kv: -len(kv[0])):
            out = out.replace(iid, f"{{item:{label}}}")
    if team:
        out = out.replace(f"{{space:{team}.", "{space:")
    return out.strip()


def _is_log_dir(path: Path) -> bool:
    return path.is_dir() and any(p.suffix == ".jsonl" for p in path.iterdir() if p.is_file())


def _resolve_swarm_log(path: Path) -> tuple[Path, Path] | None:
    """Return (swarm_root, log_dir) if `path` is a swarm dir or a `.ekip/log` dir."""
    if (path / ".ekip" / "log").is_dir():
        return path, path / ".ekip" / "log"
    if _is_log_dir(path):
        swarm_root = path.parent.parent if path.name == "log" and path.parent.name == ".ekip" else path.parent
        return swarm_root, path
    return None


def extract_from_folder(folder: Path, team: str | None = None) -> dict[str, Any]:
    """Extract normalised team shape from a team/starter folder (manifest or words-only)."""
    manifest_path = None
    for candidate in ("team.json", "starter.json"):
        p = folder / candidate
        if p.is_file():
            manifest_path = p
            break

    if manifest_path is None:
        # Words-only team: one markdown page becomes one lead with that page as its seed.
        md_files = sorted(p for p in folder.iterdir() if p.is_file() and p.suffix.lower() == ".md")
        if not md_files:
            raise FileNotFoundError(f"no team.json, starter.json, or .md file in {folder}")
        seed_text = md_files[0].read_text(encoding="utf-8")
        team_name = team or folder.name
        return {
            "roles": [
                {
                    "role": "lead",
                    "body": None,
                    "model": None,
                    "seed_hash": _sha256_text(_normalise_seed(seed_text, {}, team_name)),
                }
            ],
            "spaces": [],
            "items": [],
            "watches": [],
            "subscriptions": [],
        }

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    team_name = team or manifest.get("name") or folder.name

    spaces = sorted(
        (
            {
                "name": _strip_team(sp["name"], team_name),
                "rule": sp.get("rule", "open"),
            }
            for sp in manifest.get("spaces", [])
        ),
        key=lambda x: x["name"],
    )

    items = []
    for it in manifest.get("items", []):
        fpath = folder / it["file"]
        content = fpath.read_text(encoding="utf-8")
        items.append(
            {
                "space": _strip_team(it.get("space", "work"), team_name),
                "name": Path(it["file"]).name,
                "sha256": _sha256_text(content),
                "tags": sorted(it.get("tags", [])),
            }
        )
    items.sort(key=lambda x: (x["space"], x["name"], x["sha256"]))

    watches = []
    for w in manifest.get("watches", []):
        if "command" in w:
            watches.append(
                {
                    "kind": "command",
                    "space": _strip_team(w["space"], team_name),
                    "trigger": {
                        "command": list(w["command"]),
                        "every_ms": w.get("every_ms"),
                    },
                }
            )
        elif "script" in w:
            sc = w["script"]
            watches.append(
                {
                    "kind": "command",
                    "space": _strip_team(w["space"], team_name),
                    "trigger": {
                        "script": {
                            "interpreter": sc.get("interpreter"),
                            "item_file": Path(sc.get("item_file", "")).name,
                        },
                        "every_ms": w.get("every_ms"),
                    },
                }
            )
        else:
            watches.append(
                {
                    "kind": "folder",
                    "space": _strip_team(w["space"], team_name),
                    "trigger": _norm_rel_path(w.get("folder", ".")),
                }
            )
    for cw in manifest.get("cmd_watches", []):
        watches.append(
            {
                "kind": "command",
                "space": _strip_team(cw["space"], team_name),
                "trigger": {
                    "command": list(cw["command"]),
                    "every_ms": cw.get("every_ms"),
                },
            }
        )
    watches.sort(key=lambda x: (x["kind"], x["space"], json.dumps(x["trigger"], sort_keys=True)))

    roles = []
    subscriptions = []
    grant_set: set[tuple[str, str, str | None, bool]] = set()
    for ag in manifest.get("agents", []):
        role_name = _strip_team(ag.get("label") or ag["name"], team_name)
        seed_raw = ""
        if ag.get("seed"):
            seed_raw = (folder / ag["seed"]).read_text(encoding="utf-8")
        elif ag.get("seed_json") is not None:
            seed_raw = json.dumps(ag["seed_json"], sort_keys=True, separators=(",", ":"))
        body = ag.get("body")
        if body is None and ag.get("script"):
            body = f"script:{ag['script'].get('interpreter', '')}"
        roles.append(
            {
                "role": role_name,
                "body": body,
                "model": ag.get("model"),
                "seed_hash": _sha256_text(_normalise_seed(seed_raw, {}, team_name)),
            }
        )
        lead = bool(ag.get("lead"))
        pass_flag = bool(ag.get("pass")) or lead
        for sp in ag.get("read") or []:
            grant_set.add((role_name, "read", _strip_team(sp, team_name), pass_flag))
        for sp in ag.get("write") or []:
            grant_set.add((role_name, "write", _strip_team(sp, team_name), pass_flag))
        if lead:
            grant_set.add((role_name, "spawn", None, False))
            grant_set.add((role_name, "space", None, False))
        for sub in ag.get("subscriptions", ag.get("subscribe", [])) or []:
            subscriptions.append(_norm_sub(role_name, sub, {}, team_name))
        if ag.get("wakes_on"):
            subscriptions.append(_norm_sub(role_name, ag["wakes_on"], {}, team_name))

    for sub in manifest.get("subscriptions", []) or []:
        role_name = _strip_team(sub.get("role") or sub.get("agent", ""), team_name)
        subscriptions.append(_norm_sub(role_name, sub, {}, team_name))

    roles.sort(key=lambda x: x["role"])
    subscriptions.sort(key=lambda x: json.dumps(x, sort_keys=True))
    grants = [
        {"role": r, "what": w, "space": sp, "pass": p}
        for r, w, sp, p in sorted(grant_set, key=lambda x: (x[0], x[1], x[2] or "", x[3]))
    ]

    return {
        "roles": roles,
        "spaces": spaces,
        "items": items,
        "watches": watches,
        "subscriptions": subscriptions,
        "grants": grants,
    }


def _norm_sub(
    role_name: str,
    sub: dict[str, Any],
    id_to_local_space: dict[str, str],
    team_name: str | None,
) -> dict[str, Any]:
    flt = sub.get("filter") or {}
    raw_in = flt.get("in") or sub.get("spaces") or ([] if not sub.get("space") else [sub["space"]])
    spaces = sorted(
        id_to_local_space.get(s, _strip_team(s, team_name) if (team_name and s.startswith(team_name + ".")) else s)
        for s in raw_in
    )
    tags = sorted(flt.get("tags") or sub.get("tags") or [])
    return {
        "role": role_name,
        "spaces": spaces,
        "tags": tags,
        "origin": flt.get("origin") or sub.get("origin"),
        "repeat": bool(sub.get("repeat", True)),
        "timer": sub.get("timer"),
    }


def extract_from_swarm(
    swarm_root: Path,
    log_dir: Path,
    *,
    team: str | None = None,
    state_dir: Path | None = None,
) -> dict[str, Any]:
    """Extract normalised team shape from a swarm's event log (and optional state dir)."""
    tr = monitors.Trace(monitors.load(log_dir), state_dir=state_dir, log_dir=log_dir)
    state_dir = tr.state_dir
    teams = sorted(set(tr.team_agents.keys()) | set(tr.team_spaces.keys()))
    if team is None:
        if len(teams) == 1:
            team = teams[0]
        elif not teams:
            raise ValueError(f"no team found in log {log_dir}")
        else:
            raise ValueError(f"multiple teams in log {log_dir} ({', '.join(teams)}); pass --team <name>")

    # Spaces belonging to `team`, plus built-in space IDs for seed normalisation
    id_to_local_space: dict[str, str] = {}
    all_space_ids: dict[str, str] = {}
    for sid, se in tr.spaces.items():
        sname = se["op"].get("name", "")
        if sname in ("main", "work", "config"):
            all_space_ids[sid] = sname
    spaces = []
    seen_space_names: set[str] = set()
    for sid in tr.team_spaces.get(team, []):
        op = tr.spaces[sid]["op"]
        local = _strip_team(op["name"], team)
        id_to_local_space[sid] = local
        all_space_ids[sid] = local
        if local not in seen_space_names:
            seen_space_names.add(local)
            rule = op.get("rule", "open")
            if isinstance(rule, dict):
                rule = next(iter(rule.keys()), "open")
            spaces.append({"name": local, "rule": rule})
    spaces.sort(key=lambda x: x["name"])

    # Setup items: person-authored events in the team's spaces (ignoring runtime agent posts)
    items = []
    item_id_to_label: dict[str, str] = {}
    team_space_ids = set(id_to_local_space.keys())
    for e in tr.events:
        if e.get("in") not in team_space_ids:
            continue
        if tr.persons and e["by"] not in tr.persons:
            continue
        body_str = e.get("body") if isinstance(e.get("body"), str) else json.dumps(e.get("body"))
        tags = sorted(e.get("tags") or [])
        item_name = next((t.split(":", 1)[1] for t in tags if t.startswith("file:")), "")
        digest = _sha256_text(body_str)
        item_id_to_label[e["id"]] = item_name or digest[:12]
        items.append(
            {
                "space": id_to_local_space[e["in"]],
                "name": item_name,
                "sha256": digest,
                "tags": [t for t in tags if not t.startswith("file:")],
            }
        )
    items.sort(key=lambda x: (x["space"], x["name"], x["sha256"]))

    # Standing agents of `team` (prefer live; if team is stopped, take latest per role label)
    latest_by_role: dict[str, dict[str, Any]] = {}
    live_agent_ids: dict[str, str] = {}
    for aid in tr.team_agents.get(team, []):
        ae = tr.agents[aid]
        lbl = ae["op"].get("label")
        if not lbl or (monitors.team_of_name(lbl) != team and not lbl.startswith(team + "-")):
            continue  # skip ad-hoc descendants without `<team>.<role>` or `<team>-<role>` label
        role = _strip_team(lbl, team)
        is_live = aid not in tr.undone_at
        prev = latest_by_role.get(role)
        if prev is None or is_live or (prev["id"] in tr.undone_at and ae["t"] >= prev["t"]):
            latest_by_role[role] = ae
            live_agent_ids[role] = aid

    roles = []
    for role, ae in sorted(latest_by_role.items()):
        op = ae["op"]
        body = op.get("body")
        if op.get("script"):
            body = f"script:{body}"
        seed_norm = _normalise_seed(
            op.get("seed", ""),
            all_space_ids,
            team,
            swarm_root=swarm_root,
            item_id_to_label=item_id_to_label,
        )
        roles.append(
            {
                "role": role,
                "body": body,
                "model": op.get("model"),
                "seed_hash": _sha256_text(seed_norm),
            }
        )

    # Standing (repeating) subscriptions of the team's agents
    subscriptions = []
    active_key_to_role = {tr.agents[aid]["op"]["key"]: role for role, aid in live_agent_ids.items()}
    for sid, se in tr.subs.items():
        if sid in tr.unsubbed_at:
            continue
        role = active_key_to_role.get(se["by"])
        if role is None:
            continue
        if se["op"].get("repeat") is not True:
            continue
        subscriptions.append(_norm_sub(role, se["op"], id_to_local_space, team))
    subscriptions.sort(key=lambda x: json.dumps(x, sort_keys=True))

    # Watches from state_dir if provided
    watches = []
    if state_dir and state_dir.is_dir():
        wfile = state_dir / "watches.json"
        if wfile.is_file():
            for w in json.loads(wfile.read_text(encoding="utf-8")):
                if w.get("space") in id_to_local_space:
                    watches.append(
                        {
                            "kind": "folder",
                            "space": id_to_local_space[w["space"]],
                            "trigger": _norm_rel_path(w.get("folder", "."), base=swarm_root),
                        }
                    )
        cwfile = state_dir / "cmd_watches.json"
        if cwfile.is_file():
            state_prefixes = sorted(
                {str(state_dir.resolve()), str(state_dir)},
                key=len,
                reverse=True,
            )
            root_prefixes = sorted(
                {str(swarm_root.resolve()), str(swarm_root)},
                key=len,
                reverse=True,
            )
            for cw in json.loads(cwfile.read_text(encoding="utf-8")):
                if cw.get("space") in id_to_local_space:
                    norm_cmd = []
                    for tok in cw.get("command", []):
                        s = str(tok)
                        for sp in state_prefixes:
                            s = s.replace(sp, "{state}")
                        for rp in root_prefixes:
                            s = s.replace(rp, "{project}")
                        for sid, local in sorted(all_space_ids.items(), key=lambda kv: -len(kv[0])):
                            s = s.replace(sid, f"{{space:{local}}}")
                        norm_cmd.append(s)
                    watches.append(
                        {
                            "kind": "command",
                            "space": id_to_local_space[cw["space"]],
                            "trigger": {
                                "command": norm_cmd,
                                "every_ms": cw.get("every_ms"),
                            },
                        }
                    )
    watches.sort(key=lambda x: (x["kind"], x["space"], json.dumps(x["trigger"], sort_keys=True)))

    # Live grants held by the team's standing roles
    grant_set: set[tuple[str, str, str | None, bool]] = set()
    for e in tr.events:
        if e["id"] in tr.undone_at:
            continue
        op = e["op"]
        if not op or op.get("op") != "grant":
            continue
        role = active_key_to_role.get(op.get("to"))
        if role is None:
            continue
        what = str(op.get("what") or "")
        sid = op.get("space")
        if sid is None:
            space_name = None
        elif sid in tr.agents:
            continue  # agent's own journal space (id is the agent record's id)
        elif sid in all_space_ids:
            space_name = all_space_ids[sid]
        elif sid in tr.spaces:
            space_name = _strip_team(tr.spaces[sid]["op"].get("name", sid), team)
        else:
            space_name = str(sid)
        grant_set.add((role, what, space_name, bool(op.get("pass"))))
    grants = [
        {"role": r, "what": w, "space": sp, "pass": p}
        for r, w, sp, p in sorted(grant_set, key=lambda x: (x[0], x[1], x[2] or "", x[3]))
    ]

    return {
        "roles": roles,
        "spaces": spaces,
        "items": items,
        "watches": watches,
        "subscriptions": subscriptions,
        "grants": grants,
    }


def extract_shape(path: str | Path, *, team: str | None = None, state_dir: str | Path | None = None) -> dict[str, Any]:
    p = Path(path)
    swarm = _resolve_swarm_log(p)
    if swarm is not None:
        return extract_from_swarm(swarm[0], swarm[1], team=team, state_dir=Path(state_dir) if state_dir else None)
    return extract_from_folder(p, team=team)


def diff_shapes(a: dict[str, Any], b: dict[str, Any]) -> list[str]:
    """Compare two normalised team shapes and return human-readable differences."""
    diffs: list[str] = []
    for section in ("roles", "spaces", "items", "watches", "subscriptions", "grants"):
        va = a.get(section, [])
        vb = b.get(section, [])
        if va != vb:
            diffs.append(f"{section} differ:\n  A: {json.dumps(va, sort_keys=True)}\n  B: {json.dumps(vb, sort_keys=True)}")
    return diffs


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        print(__doc__)
        return 2
    args = argv[1:]
    team = None
    state_a = None
    state_b = None
    as_json = False
    pos: list[str] = []
    i = 0
    while i < len(args):
        tok = args[i]
        if tok == "--team" and i + 1 < len(args):
            team = args[i + 1]
            i += 2
        elif tok == "--state-a" and i + 1 < len(args):
            state_a = args[i + 1]
            i += 2
        elif tok == "--state-b" and i + 1 < len(args):
            state_b = args[i + 1]
            i += 2
        elif tok == "--json":
            as_json = True
            i += 1
        else:
            pos.append(tok)
            i += 1

    if not pos or len(pos) > 2:
        print("expected 1 or 2 paths", file=sys.stderr)
        return 2
    try:
        shape_a = extract_shape(pos[0], team=team, state_dir=state_a)
        if len(pos) == 1:
            json.dump(shape_a, sys.stdout, indent=2, sort_keys=True)
            sys.stdout.write("\n")
            return 0
        shape_b = extract_shape(pos[1], team=team, state_dir=state_b)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    diffs = diff_shapes(shape_a, shape_b)
    if as_json:
        json.dump({"equal": not diffs, "diffs": diffs, "a": shape_a, "b": shape_b}, sys.stdout, indent=2, sort_keys=True)
        sys.stdout.write("\n")
    elif not diffs:
        print("equal")
    else:
        print("unequal:")
        for d in diffs:
            print(f"- {d}")
    return 1 if diffs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
