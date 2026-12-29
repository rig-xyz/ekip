#!/usr/bin/env python3
"""Log monitors for ekip teams: properties checked over a swarm's event log.

    python3 -IB teams/check/monitors.py <log_dir> [--state <state_dir>] [--strict] [--json]

Each monitor reads the log in global time order and yields one finding per violation.
Calls no model and never writes to the swarm. Exits 0 if all properties hold,
1 if any property is broken, 2 on usage/input error.

Plan properties covered:
  - Property 4 (fallback notice):       fallback_notices_valid
  - Property 5 (clean stop):            stopped_team_stays_quiet, no_watch_firing_when_stopped, quiet_after_undo
  - Property 6 (stopped stays stopped): stopped_team_stays_quiet, quiet_after_undo
  - Property 7 (restart preservation):  no_duplicate_live_team_resources (log-decidable part)
  - Property 9 (sessions & watches):    close_matches_wake, one_session_at_a_time, sessions_end,
                                        no_watch_firing_when_stopped
  - Property 10 (resume without dupes): no_duplicate_live_team_resources, stopped_team_stays_quiet
"""

from __future__ import annotations

import json
import os
import re
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any, Iterator

GRACE_MS = 120_000          # how late an owed wake may be before it counts
TAIL_MS = 15 * 60_000       # wakes opened this close to the end were cut off by a live stop
SETUP_MS = 5_000            # records written in an agent's name when it is created
CLOSE_SLACK_MS = 1_000      # a last post may be stamped just after the close


def load(log_dir: str | Path) -> list[dict[str, Any]]:
    """Load every record from a log directory, with kernel ops parsed, in global time order."""
    log_path = Path(log_dir)
    if not log_path.is_dir():
        raise FileNotFoundError(f"log directory not found: {log_path}")
    events: list[dict[str, Any]] = []
    for name in sorted(os.listdir(log_path)):
        full = log_path / name
        if not full.is_file() or name.startswith("."):
            continue
        with full.open(errors="replace") as f:
            for position, line in enumerate(f):
                if not line.strip():
                    continue
                rec = json.loads(line)
                e = rec["event"] if "event" in rec else rec
                op = None
                body = e.get("body")
                if isinstance(body, str) and body.startswith("{"):
                    try:
                        parsed = json.loads(body)
                        if isinstance(parsed, dict) and "op" in parsed and e.get("in") == "kernel":
                            op = parsed
                    except ValueError:
                        pass
                e["op"] = op
                e["file"] = name
                e["position"] = position
                e["t"] = e["at"][0]
                events.append(e)
    events.sort(key=lambda e: (e["at"][0], e["at"][1], e["file"], e["position"]))
    return events


def team_of_name(name: str | None) -> str | None:
    """Return `<team>` for a `<team>.<local>` name (team name has no dot), else None."""
    if not name or "." not in name:
        return None
    team, local = name.split(".", 1)
    if not team or not local:
        return None
    return team


def resolve_state_dir(log_dir: Path | None, state_dir: str | Path | None) -> Path | None:
    """Resolve `EKIP_STATE` to `EKIP_STATE/<root>` when `.ekip/root` is present."""
    if not state_dir:
        return None
    p = Path(state_dir)
    if (p / "watches.json").is_file() or (p / "cmd_watches.json").is_file() or (p / "agents").is_dir():
        return p
    if log_dir is not None:
        root_file = log_dir.parent / "root"
        if root_file.is_file():
            sub = p / root_file.read_text(encoding="utf-8").strip()
            if sub.is_dir():
                return sub
    return p


class Trace:
    """Parsed log plus the lookups shared by all monitors."""

    def __init__(
        self,
        events: list[dict[str, Any]],
        *,
        state_dir: str | Path | None = None,
        strict: bool = False,
        log_dir: Path | None = None,
    ):
        self.events = events
        self.state_dir = resolve_state_dir(log_dir, state_dir)
        self.strict = strict
        self.tail_ms = 0 if strict else TAIL_MS
        self.by_id = {e["id"]: e for e in events}
        self.end = events[-1]["t"] if events else 0

        self.persons: set[str] = set()
        self.adapters: set[str] = set()
        self.spaces: dict[str, dict[str, Any]] = {}        # space id -> event
        self.space_by_name: dict[str, list[dict[str, Any]]] = defaultdict(list)
        self.agents: dict[str, dict[str, Any]] = {}        # agent record id -> event
        self.agent_of_key: dict[str, str] = {}             # author key -> latest agent record id
        self.agents_of_key: dict[str, list[str]] = defaultdict(list)  # author key -> all agent record ids
        self.undone_at: dict[str, int] = {}                # record id -> first undo time
        self.wakes: dict[str, dict[str, Any]] = {}         # wake id -> event
        self.closes: dict[str, list[dict[str, Any]]] = defaultdict(list)
        self.subs: dict[str, dict[str, Any]] = {}          # sub id -> event
        self.unsubbed_at: dict[str, int] = {}              # sub id -> unsub time

        # Team ownership derived from `<team>.<name>` / `<team>-<role>` prefix + transitive spawns.
        self.agent_team: dict[str, str] = {}               # agent record id -> team
        self.key_team: dict[str, str] = {}                 # agent key -> team
        self.space_team: dict[str, str] = {}               # space id -> team
        self.team_agents: dict[str, list[str]] = defaultdict(list)
        self.team_spaces: dict[str, list[str]] = defaultdict(list)

        # Pre-scan space names so `<team>-<role>` agent labels match known `<team>.<space>` prefixes.
        known_teams: list[str] = []
        for e in events:
            op = e["op"]
            if op and op["op"] == "space":
                tname = team_of_name(op.get("name", ""))
                if tname and tname not in known_teams:
                    known_teams.append(tname)
        known_teams.sort(key=len, reverse=True)

        def team_of_label(lbl: str | None) -> str | None:
            t = team_of_name(lbl)
            if t:
                return t
            if lbl:
                for kt in known_teams:
                    if lbl.startswith(kt + "-") and len(lbl) > len(kt) + 1:
                        return kt
            return None

        for e in events:
            op = e["op"]
            if not op:
                continue
            kind = op["op"]
            if kind == "root":
                self.persons.add(e["by"])
            elif kind == "person":
                self.persons.add(op["key"])
            elif kind == "adapter":
                self.adapters.add(op["key"])
            elif kind == "space":
                self.spaces[e["id"]] = e
                sname = op.get("name", "")
                self.space_by_name[sname].append(e)
                tname = team_of_name(sname)
                if tname:
                    self.space_team[e["id"]] = tname
                    self.team_spaces[tname].append(e["id"])
            elif kind == "agent":
                self.agents[e["id"]] = e
                self.agent_of_key[op["key"]] = e["id"]
                self.agents_of_key[op["key"]].append(e["id"])
                tname = team_of_label(op.get("label")) or self.key_team.get(e["by"])
                if tname:
                    self.agent_team[e["id"]] = tname
                    self.key_team[op["key"]] = tname
                    self.team_agents[tname].append(e["id"])
            elif kind == "undo":
                target = op.get("of")
                if target:
                    self.undone_at.setdefault(target, e["t"])
            elif kind == "wake":
                self.wakes[e["id"]] = e
            elif kind == "close":
                self.closes[op["wake"]].append(e)
            elif kind == "subscribe":
                self.subs[e["id"]] = e
            elif kind == "unsubscribe":
                target = op.get("of")
                if target:
                    self.unsubbed_at.setdefault(target, e["t"])

        self.sessions: dict[str, list[tuple[int, int | None, str]]] = defaultdict(list)
        for wid, w in self.wakes.items():
            c = self.closes.get(wid)
            self.sessions[w["op"]["agent"]].append((w["t"], c[0]["t"] if c else None, wid))
        for spans in self.sessions.values():
            spans.sort()

        # Compute stopped intervals [(stop_t, readd_t_or_None)] per team from agent lifecycles.
        self.team_stopped_intervals: dict[str, list[tuple[int, int | None]]] = {}
        self.team_currently_stopped: set[str] = set()
        self._compute_team_intervals()

    def _compute_team_intervals(self) -> None:
        for team, aids in self.team_agents.items():
            timeline: list[tuple[int, int, str, str]] = []
            # order: spawn (0) before undo (1) at equal timestamp so zero-length isn't misread
            for aid in aids:
                ae = self.agents[aid]
                is_person = ae["by"] in self.persons or not self.persons
                timeline.append((ae["t"], 0, "spawn_person" if is_person else "spawn_agent", aid))
                if aid in self.undone_at:
                    timeline.append((self.undone_at[aid], 1, "undo", aid))
            timeline.sort()

            live: set[str] = set()
            intervals: list[tuple[int, int | None]] = []
            stop_t: int | None = None
            for t, _, ev_kind, aid in timeline:
                if ev_kind.startswith("spawn"):
                    if stop_t is not None and ev_kind == "spawn_person":
                        intervals.append((stop_t, t))
                        stop_t = None
                    live.add(aid)
                elif ev_kind == "undo":
                    live.discard(aid)
                    if not live and stop_t is None:
                        stop_t = t
            if stop_t is not None:
                intervals.append((stop_t, None))
                self.team_currently_stopped.add(team)
            self.team_stopped_intervals[team] = intervals

    def is_team_stopped_at(self, team: str, t: int) -> bool:
        for s, e in self.team_stopped_intervals.get(team, ()):
            if t > s and (e is None or t < e):
                return True
        return False

    def label(self, agent_id: str) -> str:
        a = self.agents.get(agent_id)
        return (a["op"].get("label") or agent_id[:8]) if a else agent_id[:8]

    def awake(self, agent_id: str, t: int, slack_ms: int = 0) -> bool:
        return any(s <= t and (e is None or t <= e + slack_ms) for s, e, _ in self.sessions.get(agent_id, ()))

    def main_space_ids(self) -> set[str]:
        ids = {e["id"] for e in self.space_by_name.get("main", ())}
        ids.add("main")
        return ids


# ---------------------------------------------------------------------------
# Generic log integrity monitors
# ---------------------------------------------------------------------------

def chain(tr: Trace) -> Iterator[str]:
    """Each author's records link to the one before, and its clock never goes back."""
    by_author: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for e in tr.events:
        by_author[e["by"]].append(e)
    for author, records in by_author.items():
        records.sort(key=lambda e: (e["file"], e["position"]))
        for prev, cur in zip([None] + records, records):
            if prev is None:
                if "prev" in cur and cur["prev"] is not None:
                    yield f"{author[:8]}: first record names a previous one"
            else:
                if cur.get("prev") != prev["id"]:
                    yield f"{author[:8]}: record {cur['position']} does not link to the one before"
                if tuple(cur["at"]) <= tuple(prev["at"]):
                    yield f"{author[:8]}: clock went back at record {cur['position']}"


def refs_resolve(tr: Trace) -> Iterator[str]:
    """Everything a record refers to exists in the log."""
    for e in tr.events:
        kind = e["op"]["op"] if e["op"] else None
        for i, r in enumerate(e.get("refs") or ()):
            if i == 1 and kind in ("wake", "close"):
                continue
            if r not in tr.by_id:
                yield f"{e['id'][:8]} refers to {r[:8]}, which is not in the log"


def close_matches_wake(tr: Trace) -> Iterator[str]:
    """A session is closed once, and only a session that was opened (Property 9)."""
    for wid, closes in tr.closes.items():
        if wid not in tr.wakes:
            yield f"close of {wid[:8]}, which was never opened"
        if len(closes) > 1:
            yield f"session {wid[:8]} closed {len(closes)} times"
        elif wid in tr.wakes and closes[0]["t"] < tr.wakes[wid]["t"]:
            yield f"session {wid[:8]} closed before it opened"


def one_session_at_a_time(tr: Trace) -> Iterator[str]:
    """An agent never has two sessions open at once (Property 9)."""
    for agent, spans in tr.sessions.items():
        for (s1, e1, w1), (s2, _, w2) in zip(spans, spans[1:]):
            if e1 is None or s2 < e1:
                yield f"{tr.label(agent)}: session {w2[:8]} opened while {w1[:8]} was open"


def sessions_end(tr: Trace) -> Iterator[str]:
    """Every session is closed, unless the stop of the node cut it off (Property 9)."""
    for wid, w in tr.wakes.items():
        if wid not in tr.closes and tr.end - w["t"] >= tr.tail_ms:
            if tr.strict or tr.end - w["t"] > tr.tail_ms:
                mins = (tr.end - w["t"]) // 60_000
                yield f"{tr.label(w['op']['agent'])}: session {wid[:8]} never closed, opened {mins} min before the end"


def quiet_after_undo(tr: Trace) -> Iterator[str]:
    """An undone agent is not woken again and writes nothing more (Properties 5, 6)."""
    for wid, w in tr.wakes.items():
        agent = w["op"]["agent"]
        if agent in tr.undone_at and w["t"] > tr.undone_at[agent]:
            yield f"{tr.label(agent)}: woken {(w['t'] - tr.undone_at[agent]) // 1000} s after it was undone"
    for e in tr.events:
        agent = tr.agent_of_key.get(e["by"])
        if agent in tr.undone_at and e["t"] > tr.undone_at[agent]:
            kind = e["op"]["op"] if e["op"] else "post"
            yield f"{tr.label(agent)}: wrote a {kind} {(e['t'] - tr.undone_at[agent]) // 1000} s after it was undone"


def speaks_only_while_awake(tr: Trace) -> Iterator[str]:
    """An agent writes only inside one of its own sessions."""
    for e in tr.events:
        aids = tr.agents_of_key.get(e["by"])
        if not aids:
            continue
        if any(e["op"] and 0 <= e["t"] - tr.agents[aid]["t"] < SETUP_MS for aid in aids):
            continue
        if not any(tr.awake(aid, e["t"], CLOSE_SLACK_MS) for aid in aids):
            kind = e["op"]["op"] if e["op"] else "post"
            yield f"{tr.label(aids[-1])}: wrote a {kind} with no session open"


def owed_wakes_are_taken(tr: Trace) -> Iterator[str]:
    """An agent that set a timer is woken again by the time it runs out, give or take two minutes."""
    for e in tr.events:
        op = e["op"]
        if not op or op["op"] != "subscribe" or "timer" not in op or op["timer"] is None:
            continue
        agent = tr.agent_of_key.get(e["by"])
        if agent is None:
            continue
        timer = int(op["timer"])
        due = e["t"] + timer
        for start, end, _ in tr.sessions.get(agent, ()):
            if start <= due and (end is None or due <= end):
                due = end if end is not None else tr.end
        limit = due + GRACE_MS
        if limit > tr.end or (agent in tr.undone_at and tr.undone_at[agent] <= limit):
            continue
        if e["id"] in tr.unsubbed_at and tr.unsubbed_at[e["id"]] <= limit:
            continue
        setting = [x for s0, x, _ in tr.sessions.get(agent, ()) if s0 <= e["t"] and x is not None and x >= e["t"]]
        after = setting[0] if setting else e["t"]
        nxt = [s0 for s0, _, _ in tr.sessions.get(agent, ()) if s0 > after]
        if not nxt:
            yield f"{tr.label(agent)}: timer of {timer // 60_000} min ran out and it was never woken again"
        elif nxt[0] > limit:
            yield f"{tr.label(agent)}: woken {(nxt[0] - due) // 60_000} min late on a {timer // 60_000} min timer"


def closed_sessions_report_use(tr: Trace) -> Iterator[str]:
    """A closed session of a model agent says what it used, so budgets can count it."""
    silent: dict[str, int] = defaultdict(int)
    for wid, closes in tr.closes.items():
        if wid in tr.wakes and not closes[0]["op"].get("usage"):
            agent = tr.agents.get(tr.wakes[wid]["op"]["agent"], {}).get("op", {})
            if agent.get("script"):
                continue
            silent[agent.get("body", "?")] += 1
    for body, n in sorted(silent.items()):
        yield f"{n} closed sessions of body '{body}' report no use at all"


# ---------------------------------------------------------------------------
# Team-specific monitors (0.2.3 plan properties 4, 5, 6, 7, 9, 10)
# ---------------------------------------------------------------------------

def stopped_team_stays_quiet(tr: Trace) -> Iterator[str]:
    """A stopped team writes, wakes, and spawns nothing until a person adds it again (Properties 5, 6)."""
    for wid, w in tr.wakes.items():
        aid = w["op"]["agent"]
        team = tr.agent_team.get(aid)
        if team and tr.is_team_stopped_at(team, w["t"]):
            yield f"team '{team}': agent {tr.label(aid)} woken while team was stopped (wake {wid[:8]})"

    for e in tr.events:
        team = tr.key_team.get(e["by"])
        if team and tr.is_team_stopped_at(team, e["t"]):
            kind = e["op"]["op"] if e["op"] else "post"
            aid = tr.agent_of_key.get(e["by"], e["by"])
            yield f"team '{team}': agent {tr.label(aid)} wrote {kind} while team was stopped"

        op = e["op"]
        if op and op["op"] == "agent":
            spawned_team = tr.agent_team.get(e["id"])
            if spawned_team and tr.is_team_stopped_at(spawned_team, e["t"]):
                if tr.persons and e["by"] not in tr.persons:
                    yield f"team '{spawned_team}': non-person spawned {tr.label(e['id'])} while team was stopped"


def no_watch_firing_when_stopped(tr: Trace) -> Iterator[str]:
    """No stopped team leaves a watch firing in the log or in node watch files (Properties 5, 9)."""
    for e in tr.events:
        if e.get("in") == "kernel":
            continue
        team = tr.space_team.get(e.get("in", ""))
        if not team:
            continue
        if e["by"] in tr.adapters and tr.is_team_stopped_at(team, e["t"]):
            sname = tr.spaces[e["in"]]["op"].get("name", e["in"][:8])
            yield f"team '{team}': watch adapter {e['by'][:8]} fired into stopped team's space '{sname}'"

    if tr.state_dir and tr.team_currently_stopped:
        for fname in ("watches.json", "cmd_watches.json"):
            wpath = tr.state_dir / fname
            if not wpath.is_file():
                continue
            try:
                entries = json.loads(wpath.read_text())
            except (OSError, ValueError):
                continue
            for entry in entries:
                sid = entry.get("space", "")
                team = tr.space_team.get(sid)
                if team and team in tr.team_currently_stopped:
                    sname = tr.spaces[sid]["op"].get("name", sid[:8])
                    yield f"team '{team}': active entry in {fname} still targets stopped team's space '{sname}'"


def _parse_fallback_body(body: Any) -> tuple[str | None, str | None, str | None]:
    """Extract (role, asked_model, used_model) from a JSON fallback event body."""
    if isinstance(body, str) and body.strip().startswith("{"):
        try:
            d = json.loads(body)
            if isinstance(d, dict):
                role = d.get("role")
                asked = d.get("asked_model")
                used = d.get("used_model")
                return (
                    str(role) if role else None,
                    str(asked) if asked else None,
                    str(used) if used else None,
                )
        except ValueError:
            pass
    return None, None, None


def fallback_notices_valid(tr: Trace) -> Iterator[str]:
    """Every fallback notice is in #main, tagged team+fallback, and names role, asked model, and used model (Property 4)."""
    main_ids = tr.main_space_ids()
    for e in tr.events:
        tags = set(e.get("tags") or ())
        if "fallback" not in tags:
            continue
        if "team" not in tags:
            yield f"fallback event {e['id'][:8]} is missing the 'team' tag"
            continue
        if tr.space_by_name.get("main") and e.get("in") not in main_ids:
            yield f"fallback event {e['id'][:8]} was not posted in #main"
        role, asked, used = _parse_fallback_body(e.get("body"))
        missing = [name for name, val in (("role", role), ("asked_model", asked), ("used_model", used)) if not val]
        if missing:
            yield f"fallback event {e['id'][:8]} missing {', '.join(missing)}"
        elif asked == used:
            yield f"fallback event {e['id'][:8]} for role '{role}' names identical asked and used model '{asked}'"


def no_duplicate_live_team_resources(tr: Trace) -> Iterator[str]:
    """No duplicate team spaces, no two live agents with the same <team>.<name>, and no duplicate repeating subs (Properties 7, 10)."""
    # 1. Spaces: a team space name `<team>.<local>` must not be created more than once.
    for sname, sevents in tr.space_by_name.items():
        if team_of_name(sname) and len(sevents) > 1:
            yield f"team space '{sname}' created {len(sevents)} times (duplicate on restart or re-add)"

    # 2. Live agents: no two simultaneously-live agents share the same team role label.
    live_by_label: dict[str, list[tuple[int, int | None, str]]] = defaultdict(list)
    for aid, ae in tr.agents.items():
        lbl = ae["op"].get("label")
        if lbl and aid in tr.agent_team:
            live_by_label[lbl].append((ae["t"], tr.undone_at.get(aid), aid))
    for lbl, spans in live_by_label.items():
        spans.sort()
        for (s1, e1, a1), (s2, _, a2) in zip(spans, spans[1:]):
            if e1 is None or s2 < e1:
                yield f"team agent '{lbl}' has two live instances at once ({a1[:8]} and {a2[:8]})"

    # 3. Repeating subscriptions: no live team agent holds two identical active repeating subscriptions.
    by_agent: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for sid, se in tr.subs.items():
        aid = tr.agent_of_key.get(se["by"])
        if aid and aid in tr.agent_team and se["op"].get("repeat") is True:
            by_agent[aid].append(se)
    for aid, subs in by_agent.items():
        active: dict[str, list[tuple[int, int | None, str]]] = defaultdict(list)
        for se in subs:
            sig = json.dumps({"filter": se["op"].get("filter"), "timer": se["op"].get("timer")}, sort_keys=True)
            active[sig].append((se["t"], tr.unsubbed_at.get(se["id"]), se["id"]))
        for sig, spans in active.items():
            spans.sort()
            for (s1, e1, id1), (s2, _, id2) in zip(spans, spans[1:]):
                if e1 is None or s2 < e1:
                    yield f"team agent '{tr.label(aid)}' has duplicate active repeating subscriptions ({id1[:8]} and {id2[:8]})"


MONITORS = [
    chain,
    refs_resolve,
    close_matches_wake,
    one_session_at_a_time,
    sessions_end,
    quiet_after_undo,
    speaks_only_while_awake,
    owed_wakes_are_taken,
    closed_sessions_report_use,
    stopped_team_stays_quiet,
    no_watch_firing_when_stopped,
    fallback_notices_valid,
    no_duplicate_live_team_resources,
]


def run_monitors(
    log_dir: str | Path,
    *,
    state_dir: str | Path | None = None,
    strict: bool = False,
    skip_usage: bool = False,
) -> tuple[Trace, dict[str, list[str]]]:
    lp = Path(log_dir)
    tr = Trace(load(lp), state_dir=state_dir, strict=strict, log_dir=lp)
    active = [m for m in MONITORS if not (skip_usage and m is closed_sessions_report_use)]
    results = {m.__name__: list(m(tr)) for m in active}
    return tr, results


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        print(__doc__)
        return 2
    log_dir = argv[1]
    state_dir = None
    strict = "--strict" in argv
    as_json = "--json" in argv
    if "--state" in argv:
        idx = argv.index("--state")
        if idx + 1 >= len(argv):
            print("missing argument for --state", file=sys.stderr)
            return 2
        state_dir = argv[idx + 1]
    try:
        tr, results = run_monitors(log_dir, state_dir=state_dir, strict=strict)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    broken = sum(len(v) for v in results.values())
    if as_json:
        json.dump(results, sys.stdout, indent=1)
        sys.stdout.write("\n")
        return 1 if broken else 0

    span_s = (tr.end - tr.events[0]["t"]) / 1000.0 if tr.events else 0.0
    print(f"{len(tr.events)} records, {len(tr.agents)} agents, {len(tr.wakes)} sessions, {span_s:.1f}s\n")
    for m in MONITORS:
        found = results[m.__name__]
        status = "holds" if not found else f"{len(found)} broken"
        print(f"{status:>11}  {m.__name__}: {m.__doc__.strip().splitlines()[0]}")
        for line in found[:6]:
            print(f"{'':13}- {line}")
        if len(found) > 6:
            print(f"{'':13}- and {len(found) - 6} more")
    return 1 if broken else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
