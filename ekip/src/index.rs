//! The SQLite index: built from the writers' files alone, and the one place where the rules
//! for what counts as a valid event are applied, both when a file is read and when a call writes.

use crate::event::{is_hash, At, Body, Draft, Event, Identity, Line, Origin, Stamp, CLOCK_AHEAD_MS, KERNEL_SPACE, MAX_SAFE};
use crate::kernel::{Kernel, Op, Rule, What};
use crate::merge::{self, Node};
use crate::store::Seen;
use crate::{bad, Error, Refusal, Result, FORMAT, READS};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

/// Bump when the tables change: an index made by another version is thrown away and rebuilt.
pub(crate) const SCHEMA: i64 = 22;

/// Why an open agent record is refused of a writer that may write only sealed ones.
const ONLY_SEALED: Refusal = Refusal::Malformed("an agent recorded sealed, or a grant that comes from one, spawns only sealed agents");

/// In a query over `grants`: the holder's grants still count. The key of an agent whose
/// spawn a person undid holds grants that are valid records and count for nothing: no call
/// made through this kernel acts on them. Not a rule about which events are valid: an event
/// is valid by what it rests on, and that never changes after the fact.
///
/// Whose grants: the key of an agent whose own record was undone, and of nobody else. That
/// is the same agent `Kernel::agents` knows: the first agent record its key answered, of a
/// key that is no person's. An agent record is only a proposal, and anyone with a spawn
/// grant can write one that names a key they do not hold: undoing such a record takes
/// nothing from the key it names. And a person's grants count whatever was undone of that
/// key, before or after it was named a person's: the rule is asked of the index as it
/// stands, so it holds whichever record's clock came first.
///
/// Nor does a grant a tainted session wrote (`waits`): it is a valid record too.
pub(crate) const HOLDS: &str = "NOT waits AND holder NOT IN (SELECT a.key FROM agents a JOIN undone u ON u.undid = a.id
    WHERE a.key NOT IN (SELECT key FROM persons)
      AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)
      AND a.seq = (SELECT MIN(b.seq) FROM agents b WHERE b.key = a.key AND EXISTS (SELECT 1 FROM proofs q WHERE q.agent = b.id AND q.by = b.key)))";

const TABLES: &str = "
CREATE TABLE files(by TEXT PRIMARY KEY, bytes INTEGER NOT NULL, mtime INTEGER NOT NULL, ctime INTEGER NOT NULL, lines INTEGER NOT NULL,
                   chain INTEGER NOT NULL, head TEXT, ms INTEGER NOT NULL, c INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE lost(by TEXT PRIMARY KEY, reason TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE unknown(by TEXT NOT NULL, n INTEGER NOT NULL, PRIMARY KEY(by, n)) WITHOUT ROWID;
CREATE TABLE events(seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, by TEXT NOT NULL, n INTEGER NOT NULL,
                    ms INTEGER NOT NULL, c INTEGER NOT NULL, via TEXT, space TEXT NOT NULL, weight INTEGER,
                    blob TEXT, origin TEXT NOT NULL, tainted INTEGER NOT NULL, stamped INTEGER NOT NULL,
                    event TEXT NOT NULL);
CREATE INDEX events_space ON events(space, seq);
CREATE INDEX events_by ON events(by, n);
CREATE INDEX events_at ON events(ms, c);
CREATE INDEX events_blob ON events(blob) WHERE blob IS NOT NULL;
CREATE TABLE tags(tag TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(tag, seq)) WITHOUT ROWID;
CREATE TABLE refs(ref TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(ref, seq)) WITHOUT ROWID;
CREATE TABLE rejected(by TEXT NOT NULL, n INTEGER NOT NULL, reason TEXT NOT NULL, ms INTEGER, c INTEGER, PRIMARY KEY(by, n)) WITHOUT ROWID;
CREATE INDEX rejected_at ON rejected(ms, c) WHERE ms IS NOT NULL;
CREATE TABLE spaces(id TEXT PRIMARY KEY, name TEXT NOT NULL, rule TEXT NOT NULL, owner TEXT) WITHOUT ROWID;
CREATE TABLE grants(id TEXT PRIMARY KEY, giver TEXT NOT NULL, holder TEXT NOT NULL, what TEXT NOT NULL,
                    space TEXT, pass INTEGER NOT NULL, bodies TEXT, scripts INTEGER NOT NULL DEFAULT 0, spaces INTEGER, sealed_only INTEGER NOT NULL DEFAULT 0, waits INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX grants_holder ON grants(holder);
CREATE TABLE persons(id TEXT PRIMARY KEY, key TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE subs(id TEXT PRIMARY KEY, by TEXT NOT NULL, filter TEXT, timer INTEGER, cursor TEXT, repeat INTEGER NOT NULL, count INTEGER) WITHOUT ROWID;
CREATE TABLE unsubs(of TEXT PRIMARY KEY, id TEXT NOT NULL, by TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE ceilings(id TEXT PRIMARY KEY, per_day INTEGER, day_starts INTEGER NOT NULL, reserve INTEGER NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE budgets(id TEXT PRIMARY KEY, per_day INTEGER NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE adapters(id TEXT PRIMARY KEY, key TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX adapters_key ON adapters(key);
CREATE TABLE agents(id TEXT PRIMARY KEY, by TEXT NOT NULL, key TEXT NOT NULL, body TEXT NOT NULL, seed TEXT NOT NULL, label TEXT, script TEXT, model TEXT, effort TEXT, sealed INTEGER NOT NULL DEFAULT 0, writes INTEGER, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX agents_key ON agents(key);
CREATE TABLE proofs(id TEXT PRIMARY KEY, by TEXT NOT NULL, agent TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX proofs_agent ON proofs(agent, seq);
CREATE TABLE lenses(id TEXT PRIMARY KEY, by TEXT NOT NULL, lens TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE wakes(id TEXT PRIMARY KEY, by TEXT NOT NULL, agent TEXT NOT NULL, digest TEXT NOT NULL, cursor TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX wakes_agent ON wakes(agent, seq);
CREATE TABLE closes(id TEXT PRIMARY KEY, by TEXT NOT NULL, wake TEXT NOT NULL, how TEXT NOT NULL, usage TEXT, metered TEXT, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX closes_wake ON closes(wake);
CREATE TABLE undone(undid TEXT PRIMARY KEY, id TEXT NOT NULL, by TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE outboxes(id TEXT PRIMARY KEY, key TEXT NOT NULL, space TEXT NOT NULL, kinds TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX outboxes_space ON outboxes(space, seq);
CREATE TABLE holds(id TEXT PRIMARY KEY, by TEXT NOT NULL, act TEXT NOT NULL, outbox TEXT NOT NULL, kind TEXT NOT NULL, tier TEXT NOT NULL, until INTEGER NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX holds_act ON holds(act, seq);
CREATE TABLE answers(id TEXT PRIMARY KEY, by TEXT NOT NULL, hold TEXT NOT NULL, say TEXT NOT NULL, shown TEXT NOT NULL, ms INTEGER NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX answers_hold ON answers(hold, seq);
CREATE TABLE gos(id TEXT PRIMARY KEY, by TEXT NOT NULL, act TEXT NOT NULL, hold TEXT NOT NULL, inverse INTEGER NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX gos_act ON gos(act, seq);
CREATE TABLE dones(id TEXT PRIMARY KEY, by TEXT NOT NULL, go TEXT NOT NULL, ok INTEGER NOT NULL, outside TEXT, error TEXT, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX dones_go ON dones(go, seq);
CREATE TABLE gates(id TEXT PRIMARY KEY, space TEXT NOT NULL, checked_by TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE judged(id TEXT PRIMARY KEY, by TEXT NOT NULL, claim TEXT NOT NULL, gate TEXT NOT NULL, admitted INTEGER NOT NULL, why TEXT, output TEXT, score TEXT, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX judged_claim ON judged(claim, seq);
CREATE TABLE promotes(id TEXT PRIMARY KEY, by TEXT NOT NULL, outbox TEXT NOT NULL, kind TEXT NOT NULL, tier TEXT NOT NULL, seq INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
";

/// Every table and the order that makes its rows comparable, for `Kernel::dump`.
pub(crate) const DUMP: [(&str, &str); 29] = [
    ("files", "by"),
    ("lost", "by"),
    ("unknown", "by, n"),
    ("events", "seq"),
    ("tags", "tag, seq"),
    ("refs", "ref, seq"),
    ("rejected", "by, n"),
    ("spaces", "id"),
    ("grants", "id"),
    ("persons", "id"),
    ("subs", "id"),
    ("agents", "id"),
    ("proofs", "id"),
    ("lenses", "id"),
    ("wakes", "id"),
    ("closes", "id"),
    ("undone", "undid"),
    ("unsubs", "of"),
    ("ceilings", "id"),
    ("budgets", "id"),
    ("adapters", "id"),
    ("outboxes", "id"),
    ("holds", "id"),
    ("answers", "id"),
    ("gos", "id"),
    ("dones", "id"),
    ("gates", "id"),
    ("judged", "id"),
    ("promotes", "id"),
];

/// What a valid event changes in the kernel's own tables.
pub(crate) enum Effect {
    None,
    /// The first event: its writer is a person and holds the root grant.
    Root,
    Person { key: String },
    Space { name: String, rule: Rule, owner: Option<String> },
    Grant { holder: String, what: What, space: Option<String>, pass: bool, bodies: Option<Vec<String>>, scripts: bool, spaces: Option<u64>, sealed_only: bool },
    Sub { filter: Option<String>, timer: Option<u64>, cursor: Option<String>, repeat: bool, count: Option<u64> },
    /// Step 4: a subscription stops.
    Unsub { of: String },
    /// Format 4: the ceiling is lifted.
    NoCeiling,
    /// Step 4: what a day may spend.
    Ceiling { per_day: u64, day_starts: u64, reserve: u64 },
    Budget { per_day: u64 },
    /// Step 4: a key whose events are stamped outside.
    Adapter { key: String },
    /// A proposal for an agent. It makes nothing until the key answers.
    Agent { key: String, body: String, seed: String, label: Option<String>, script: Option<String>, model: Option<String>, effort: Option<String>, sealed: bool, writes: Option<bool> },
    /// The key's answer: the agent exists, and its record is its journal, owned by the writer.
    Key { agent: String },
    Lens { lens: String },
    Wake { agent: String, digest: String, cursor: String },
    Close { wake: String, how: &'static str, usage: Option<String>, metered: Option<String> },
    /// A person took an event or a spawn back. The first such record for a thing counts.
    Undo { of: String },
    /// Step 5: the records of holds.
    Outbox { key: String, space: String, kinds: String },
    Hold { act: String, outbox: String, kind: String, tier: &'static str, until: u64 },
    Answer { hold: String, say: &'static str, shown: String },
    Go { act: String, hold: String, inverse: bool },
    Done { go: String, ok: bool, outside: Option<String>, error: Option<String> },
    Gate { space: String, check: String },
    Promote { outbox: String, kind: String, tier: &'static str },
    Kinds { outbox: String, kinds: String },
    Judged { claim: String, gate: String, admitted: bool, why: Option<String>, output: Option<String>, score: Option<String> },
}

pub(crate) struct Held {
    pub holder: String,
    /// Who wrote the grant.
    pub giver: String,
    /// Open by default, slice 3: the grant comes, in one or more hops, from an agent recorded
    /// sealed. What it spawns is sealed. Kept by the index only, never written to the log.
    pub sealed_only: bool,
    pub what: What,
    pub space: Option<String>,
    pub pass: bool,
    /// On a spawn grant: the bodies it is limited to.
    pub bodies: Option<Vec<String>>,
    /// Step 6d: on a spawn grant: its holder may make script bodies.
    pub scripts: bool,
    /// Step 6d: on a space grant: how many spaces its holder may make.
    pub spaces: Option<u64>,
}

/// A grant a tainted session wrote. It counts for nothing: a person who wants it gives the same.
#[derive(Clone, Debug, serde::Serialize)]
pub struct WaitingGrant {
    pub id: String,
    pub by: String,
    pub to: String,
    pub what: What,
    pub space: Option<String>,
    pub pass: bool,
    pub bodies: Option<Vec<String>>,
    pub scripts: bool,
    pub spaces: Option<u64>,
    /// Limited to sealed agents, for a receiver that is not sealed itself: a grant from a person
    /// has no such limit.
    pub sealed_only: bool,
}

impl WaitingGrant {
    /// What a person runs to give the same, or none when `ekip grant` cannot say these terms.
    /// Every word is an id, a number or a body's name.
    pub fn command(&self) -> Option<String> {
        if !self.not_said().is_empty() {
            return None;
        }
        let mut line = format!("{} grant {} --to {}", crate::NAME, self.what.as_str(), self.to);
        if let Some(space) = &self.space {
            line += &format!(" --in {space}");
        }
        for body in self.bodies.iter().flatten() {
            // with `=`, since the name of a body may start with a dash
            line += &format!(" --body={body}");
        }
        if let Some(cap) = self.spaces {
            line += &format!(" --cap {cap}");
        }
        for (_, flag) in [(self.scripts, " --scripts"), (self.pass, " --pass")].iter().filter(|f| f.0) {
            line += flag;
        }
        Some(line + " --as <you>")
    }

    /// What to tell a person who wants it given: the command, or why there is none and what to
    /// do instead.
    pub fn how(&self) -> String {
        match self.command() {
            Some(command) => format!("to give the same, a person runs `{command}`"),
            None => format!("`{} grant` cannot give it as asked. {}", crate::NAME, self.not_said().join(" ")),
        }
    }

    /// The terms `ekip grant` has no words for. Leaving one out would give more than was asked.
    fn not_said(&self) -> Vec<String> {
        let mut why = Vec::new();
        if self.bodies.as_ref().is_some_and(Vec::is_empty) {
            why.push(match self.scripts {
                true => "It allows script agents and no body, and a grant that names no body allows every body. Instead, a person can choose the bodies to allow and name each with --body, beside --scripts.".to_string(),
                false => "It allows no body, so it would let nothing be spawned, and a grant that names no body allows every body. It can be left as it is. To allow some, a person names each with --body.".to_string(),
            });
        }
        if self.sealed_only && matches!(self.what, What::Spawn | What::Root) {
            why.push(format!("It is limited to sealed agents, and a person's grant to this agent is not. Instead, a person can spawn a sealed agent (`{} spawn --sealed`) and give it the right: all it spawns is sealed.", crate::NAME));
        }
        why
    }
}

/// Does a spawn grant limited to `have` cover `want`? No limit covers everything; a limit
/// covers only a limit within it.
pub(crate) fn covers(have: &Option<Vec<String>>, want: Option<&[String]>) -> bool {
    match have {
        None => true,
        Some(have) => want.is_some_and(|want| want.iter().all(|b| have.contains(b))),
    }
}

/// What a writer's file holds so far, as far as the next line is concerned.
#[derive(Default)]
struct Tail {
    lines: i64,
    chain: i64,
    head: Option<String>,
    last: Option<At>,
}

impl Kernel {
    pub(crate) fn create_tables(&self) -> Result<()> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA {
            let old: Vec<String> = self
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for table in old {
                self.conn.execute_batch(&format!("DROP TABLE \"{table}\""))?;
            }
            self.conn.execute_batch(TABLES)?;
            self.conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA}"))?;
        }
        self.conn.execute_batch("CREATE TEMP TABLE IF NOT EXISTS cur(by TEXT PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID")?;
        Ok(())
    }

    /// What the index must have been built for to be usable: this root, this node's stamps, and
    /// this format.
    fn built_for(&self) -> String {
        format!("{}|{}|{FORMAT}", self.root, self.own)
    }

    fn mark(&self) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('built_for', ?1)", [self.built_for()])?;
        Ok(())
    }

    /// Rebuild the index when a writer's file changed behind it. Fails only when the swarm is of
    /// a format this build does not read; what the files hold otherwise is for `damaged` to say.
    pub(crate) fn refresh(&self) -> Result<()> {
        let built: Option<String> = self.conn.query_row("SELECT value FROM meta WHERE key = 'built_for'", [], |r| r.get(0)).optional()?;
        let indexed: Vec<Seen> = self
            .conn
            .prepare_cached("SELECT by, bytes, mtime, ctime FROM files ORDER BY by")?
            .query_map([], |r| Ok(Seen { by: r.get(0)?, bytes: r.get::<_, i64>(1)? as u64, mtime: r.get(2)?, ctime: r.get(3)? }))?
            .collect::<rusqlite::Result<_>>()?;
        if built.as_deref() != Some(&self.built_for()) || indexed != self.store.logs()? {
            self.rebuild_inner()?;
        }
        Ok(())
    }

    /// An error when a writer's file no longer holds what this node has seen of it, or when
    /// the log holds a record of the kernel this build does not understand.
    pub(crate) fn damaged(&self) -> Result<()> {
        let first: Option<(String, String)> = self.conn.prepare_cached("SELECT by, reason FROM lost ORDER BY by LIMIT 1")?.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((by, reason)) = first {
            return bad(format!("the file of writer {by} went backwards: {reason}. Restore it, or accept that writer's file as it is (rebuild --accept {by})"));
        }
        let first: Option<(String, i64)> = self.conn.prepare_cached("SELECT by, n FROM unknown ORDER BY by, n LIMIT 1")?.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((by, n)) = first {
            return bad(format!(
                "line {n} of the file of writer {by} is a kernel record this build does not understand. It may change who is allowed what, so no call is answered past it: a newer build is needed"
            ));
        }
        Ok(())
    }

    /// Called at the start of every call, so none answers from an index that is behind the
    /// files, and none answers at all from files that went backwards.
    pub(crate) fn sync(&self) -> Result<()> {
        self.refresh()?;
        self.damaged()
    }

    /// Read every writer's file from its first byte and build every table again.
    pub(crate) fn rebuild_inner(&self) -> Result<()> {
        for (table, _) in DUMP {
            self.conn.execute_batch(&format!("DELETE FROM {table}"))?;
        }
        self.conn.execute_batch("DELETE FROM meta")?;
        struct Read {
            n: u64,
            event: Event,
            stamp: Option<Stamp>,
        }
        let mut read: Vec<Read> = Vec::new();
        let mut ids: HashSet<String> = HashSet::new();
        let seen_before = self.heads()?;
        let mut seen_now = seen_before.clone();
        let mut on_disk: HashSet<String> = HashSet::new();
        for seen in self.store.logs()? {
            let bytes = std::fs::read(self.store.log_path(&seen.by))?;
            let bytes = &bytes[..bytes.len().min(seen.bytes as usize)];
            let mut pieces: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
            if pieces.last().is_some_and(|p| p.is_empty()) {
                pieces.pop();
            }
            // the chain of this file: the ids of its kept lines, each naming the one before it
            let mut chain: Vec<String> = Vec::new();
            let mut last: Option<At> = None;
            for (n, piece) in pieces.iter().enumerate() {
                match read_line(&seen.by, piece, &chain, &mut last, &mut ids) {
                    Ok(line) => {
                        chain.push(line.event.id.clone());
                        read.push(Read { n: n as u64, event: line.event, stamp: line.stamp });
                    }
                    Err(why) => self.reject(&seen.by, n as u64, why, None)?,
                }
            }
            match went_backwards(seen_before.get(&seen.by), &chain) {
                Some(reason) => self.lose(&seen.by, &reason)?,
                None => {
                    if let Some(head) = chain.last() {
                        seen_now.insert(seen.by.clone(), (chain.len() as u64, head.clone()));
                    }
                }
            }
            on_disk.insert(seen.by.clone());
            let last = last.unwrap_or_default();
            self.conn.execute(
                "INSERT INTO files(by, bytes, mtime, ctime, lines, chain, head, ms, c) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![seen.by, seen.bytes as i64, seen.mtime, seen.ctime, pieces.len() as i64, chain.len() as i64, chain.last(), last.0 as i64, last.1],
            )?;
        }
        for (by, was) in &seen_before {
            if !on_disk.contains(by) {
                self.lose(by, &went_backwards(Some(was), &[]).unwrap_or_default())?;
            }
        }
        // A swarm says in its root record which format it is written in. One this build does
        // not know is not read at all: better nothing than a guess.
        if let Some(root) = read.iter().find(|r| r.event.id == self.root) {
            let format = match &root.event.body {
                Body::Text(text) => serde_json::from_str::<serde_json::Value>(text).ok().and_then(|v| v["format"].as_u64()),
                Body::Blob(_) => None,
            };
            if !format.is_some_and(|f| READS.contains(&f)) {
                let found = format.map(|f| f.to_string()).unwrap_or_else(|| "an unknown format".to_string());
                // which release first reads a later format, no build can know: the latest does
                let newer = if format.is_some_and(|f| f > FORMAT) { ". A newer ekip wrote it: install the latest release (`curl -fsSL https://ekip.sh/install.sh | sh`)" } else { "" };
                return bad(format!("this swarm is written in format {found}, and ekip {} reads formats 2, 3 and 4{newer}", env!("CARGO_PKG_VERSION")));
            }
        }
        self.set_heads(seen_now);

        let nodes: Vec<Node> = read
            .iter()
            .map(|r| {
                let e = &r.event;
                // what an event depends on is all in its envelope; its body only says whether it stands
                let mut deps: Vec<&str> = e.refs.iter().map(String::as_str).collect();
                deps.extend(e.prev.as_deref());
                deps.extend(e.via.as_deref());
                deps.push(&e.space);
                // the root says which records there are, so it comes before everything
                deps.push(&self.root);
                Node { id: &e.id, by: &e.by, at: e.at, deps }
            })
            .collect();
        let mut seq = 0;
        // A line that can never be allowed is left out as soon as what it names is placed, so its
        // clock holds back nothing that names it: the live index does not know it is there.
        let stands = |i: usize| {
            let r = &read[i];
            match self.check(&r.event) {
                Err(Error::Refused(why)) if why != Refusal::NotUnderstood && !self.may_yet_stand(&r.event, &why)? => {
                    self.reject(&r.event.by, r.n, &format!("not allowed: {why}"), None)?;
                    Ok(false)
                }
                Ok(_) | Err(Error::Refused(_)) => Ok(true),
                Err(other) => Err(other),
            }
        };
        merge::walk(&nodes, stands, |i| {
            let r = &read[i];
            // an event in a space is judged by what it names alone, so once was enough; a record
            // of the kernel is judged again at its own place in the order
            let checked = if r.event.space == KERNEL_SPACE { self.check(&r.event) } else { Ok(Effect::None) };
            match checked {
                Ok(effect) => {
                    seq += 1;
                    let (origin, tainted, stamped) = self.effective(r.stamp.as_ref());
                    self.apply(seq, r.n, &r.event, origin, tainted, stamped, &effect)
                }
                Err(Error::Refused(Refusal::NotUnderstood)) => {
                    self.conn.execute("INSERT INTO unknown(by, n) VALUES(?1, ?2)", params![r.event.by, r.n as i64])?;
                    Ok(())
                }
                Err(Error::Refused(why)) => self.reject(&r.event.by, r.n, &format!("not allowed: {why}"), Some(r.event.at)),
                Err(other) => Err(other),
            }
        })?;
        self.mark()
    }

    /// `at` is the clock of a line that was refused in its place in the order, and so may have
    /// held back others. `admit` counts it; a line without one had no part in the order.
    fn reject(&self, by: &str, n: u64, why: &str, at: Option<At>) -> Result<()> {
        self.conn.prepare_cached("INSERT INTO rejected(by, n, reason, ms, c) VALUES(?1, ?2, ?3, ?4, ?5)")?.execute(params![by, n as i64, why, at.map(|a| a.0 as i64), at.map(|a| a.1)])?;
        Ok(())
    }

    /// May a record that is refused now still be allowed at its own place in the order? Only the
    /// three that are judged also by what they do not name: a space, by how many its maker and all
    /// agents have made; a promotion, by the kinds its outbox was last given; and an open agent,
    /// by whether its writer is a person. And only when the writer holds what each takes. All else
    /// is judged by what the record names alone.
    fn may_yet_stand(&self, e: &Event, why: &Refusal) -> Result<bool> {
        let Body::Text(text) = &e.body else { return Ok(false) };
        Ok(match serde_json::from_str::<Op>(text) {
            Ok(Op::Space { .. }) if e.space == KERNEL_SPACE => match &e.via {
                Some(via) => self.grant(via)?.is_some_and(|g| g.holder == e.by && g.what == What::Space),
                None => false,
            },
            Ok(Op::Promote { .. }) if e.space == KERNEL_SPACE => self.root_person(e)?,
            // Refused for nothing but the sealed record its grant's giver wrote for the writer's
            // key, which binds no person (`writer_sealed`): the record that names the writer one
            // may come before this one in the order. A grant from a sealed agent, or a sealed
            // record the writer answered, no later record lifts.
            Ok(Op::Agent { .. }) if *why == ONLY_SEALED => match &e.via {
                Some(via) => !self.grant(via)?.is_some_and(|g| g.sealed_only) && !self.sealed_key(&e.by)?,
                None => false,
            },
            _ => false,
        })
    }

    fn lose(&self, by: &str, why: &str) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO lost(by, reason) VALUES(?1, ?2)", params![by, why])?;
        Ok(())
    }

    /// A stamp counts only when this node signed it. Anything else is outside content. The last
    /// value says whether this node stamped the event, which is to say: checked it at `emit`.
    fn effective(&self, stamp: Option<&Stamp>) -> (Origin, bool, bool) {
        match stamp {
            Some(s) if s.node == self.own => (s.origin, s.tainted, true),
            _ => (Origin::Outside, true, false),
        }
    }

    pub(crate) fn grant(&self, id: &str) -> Result<Option<Held>> {
        Ok(self
            .conn
            .prepare_cached("SELECT holder, what, space, pass, bodies, scripts, spaces, giver, sealed_only FROM grants WHERE id = ?1")?
            .query_row([id], |r| {
                let bodies: Option<String> = r.get(4)?;
                Ok(Held { holder: r.get(0)?, what: What::parse(&r.get::<_, String>(1)?), space: r.get(2)?, pass: r.get(3)?, bodies: bodies.and_then(|b| serde_json::from_str(&b).ok()), scripts: r.get(5)?, spaces: r.get::<_, Option<i64>>(6)?.map(|n| n as u64), giver: r.get(7)?, sealed_only: r.get(8)? })
            })
            .optional()?)
    }

    /// The grants that wait for a person, oldest first: written by a tainted session, and not
    /// given by a person in the same terms. One to an agent that was undone waits for nothing.
    pub fn waiting_grants(&self) -> Result<Vec<WaitingGrant>> {
        self.tx(|| {
            let mut q = self.conn.prepare_cached(
                "SELECT id, giver, holder, what, space, pass, bodies, scripts, spaces, sealed_only FROM grants g
                  WHERE waits AND holder NOT IN (SELECT a.key FROM agents a JOIN undone u ON u.undid = a.id)
                    AND NOT EXISTS (SELECT 1 FROM grants p WHERE p.giver IN (SELECT key FROM persons) AND p.holder = g.holder AND p.what = g.what AND p.space IS g.space
                                       AND p.pass >= g.pass AND p.bodies IS g.bodies AND p.scripts = g.scripts AND p.spaces IS g.spaces)
                  ORDER BY seq",
            )?;
            let rows = q.query_map([], |r| {
                let bodies: Option<String> = r.get(6)?;
                Ok(WaitingGrant { id: r.get(0)?, by: r.get(1)?, to: r.get(2)?, what: What::parse(&r.get::<_, String>(3)?), space: r.get(4)?, pass: r.get(5)?, bodies: bodies.and_then(|b| serde_json::from_str(&b).ok()), scripts: r.get(7)?, spaces: r.get::<_, Option<i64>>(8)?.map(|n| n as u64), sealed_only: r.get(9)? })
            })?;
            let mut waiting: Vec<WaitingGrant> = rows.collect::<rusqlite::Result<_>>()?;
            for g in waiting.iter_mut().filter(|g| g.sealed_only) {
                // a sealed receiver spawns only sealed agents on any grant
                g.sealed_only = !self.sealed_key(&g.to)?;
            }
            Ok(waiting)
        })
    }

    pub(crate) fn space(&self, id: &str) -> Result<Option<(Rule, Option<String>)>> {
        Ok(self
            .conn
            .prepare_cached("SELECT rule, owner FROM spaces WHERE id = ?1")?
            .query_row([id], |r| Ok((if r.get::<_, String>(0)? == "private" { Rule::Private } else { Rule::Open }, r.get(1)?)))
            .optional()?)
    }

    /// The grant `holder` would use for `what` on `space`: a grant on that space first, a root
    /// grant otherwise, the oldest of each. With `to_pass`, only grants that may be passed on.
    pub(crate) fn grant_for(&self, holder: &str, what: What, space: Option<&str>, to_pass: bool) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached(
                &format!(
                    "SELECT id FROM grants WHERE holder = ?1 AND {HOLDS} AND (pass OR NOT ?4) AND (what = 'root' OR (what = ?2 AND space IS ?3))
                     ORDER BY what = 'root', seq LIMIT 1"
                ),
            )?
            .query_row(params![holder, what.as_str(), space, to_pass], |r| r.get(0))
            .optional()?)
    }

    /// The grant `holder` would use to create agents, or to pass that right on: a spawn grant
    /// first, a root grant otherwise, the oldest that covers `want`. `want` is the bodies
    /// needed: one body to spawn with, a list to pass on a limited grant, nothing to pass on an
    /// unlimited one.
    pub(crate) fn spawn_grant(&self, holder: &str, want: Option<&[String]>, to_pass: bool) -> Result<Option<String>> {
        self.spawn_grant_for(holder, want, to_pass, false)
    }

    /// The same, and with `scripts`, only one that says scripts (step 6d).
    pub(crate) fn spawn_grant_for(&self, holder: &str, want: Option<&[String]>, to_pass: bool, scripts: bool) -> Result<Option<String>> {
        let mut q = self.conn.prepare_cached(&format!("SELECT id FROM grants WHERE holder = ?1 AND {HOLDS} AND (pass OR NOT ?2) AND what IN ('root', 'spawn') ORDER BY sealed_only, what = 'root', seq"))?;
        let ids: Vec<String> = q.query_map(params![holder, to_pass], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in ids {
            // spawning a script is decided by `scripts` alone (the bodies a grant names are
            // entries, and a script is none of them); passing on a scripts grant also requires
            // the grant's bodies to cover what is being passed (`verify` checks both)
            if self.grant(&id)?.is_some_and(|g| g.what == What::Root || ((!scripts || g.scripts) && ((scripts && !to_pass) || covers(&g.bodies, want)))) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Step 6d: how many spaces a key made.
    pub(crate) fn spaces_made_by(&self, key: &str) -> Result<u64> {
        // spaces made with a space record: not the journals of the agents it spawned
        let n: i64 = self.conn.prepare_cached("SELECT COUNT(*) FROM spaces s JOIN events v ON v.id = s.id WHERE v.by = ?1 AND s.id NOT IN (SELECT id FROM agents)")?.query_row([key], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Whether any space already has this name.
    pub(crate) fn space_name_taken(&self, name: &str) -> Result<bool> {
        let n: i64 = self.conn.prepare_cached("SELECT COUNT(*) FROM spaces WHERE name = ?1")?.query_row([name], |r| r.get(0))?;
        Ok(n > 0)
    }

    /// Step 6d: how many spaces were made by keys that are no person's.
    pub(crate) fn spaces_made_by_agents(&self) -> Result<u64> {
        let n: i64 = self.conn.prepare_cached("SELECT COUNT(*) FROM spaces s JOIN events v ON v.id = s.id WHERE v.by NOT IN (SELECT key FROM persons) AND s.id NOT IN (SELECT id FROM agents)")?.query_row([], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Step 6d: does a key hold any spawn grant, or root, whatever it allows?
    pub(crate) fn holds_any_spawn(&self, key: &str) -> Result<bool> {
        Ok(self.conn.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM grants WHERE holder = ?1 AND {HOLDS} AND what IN ('root', 'spawn'))"))?.query_row([key], |r| r.get(0))?)
    }

    /// The key record with this id: who wrote it, and the agent record it answers.
    pub(crate) fn proof(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self.conn.prepare_cached("SELECT by, agent FROM proofs WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// The agent record with this id: who wrote it, and the key it names.
    pub(crate) fn agent(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self.conn.prepare_cached("SELECT by, key FROM agents WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// Open by default, slice 3: is this key an agent recorded sealed? Any agent record that
    /// names it, that it answered with its key record, and that says sealed, undone or not:
    /// taking the record back does not open what it made.
    pub(crate) fn sealed_key(&self, key: &str) -> Result<bool> {
        let found = self
            .conn
            .prepare_cached("SELECT 1 FROM agents a WHERE a.key = ?1 AND a.sealed = 1 AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)")?
            .query_row([key], |_| Ok(()))
            .optional()?;
        Ok(found.is_some())
    }

    /// Open by default, slice 3: whether what `by` writes on the grant `via` must be sealed.
    /// It is when the grant comes from an agent recorded sealed (`sealed_only`), when `by` is an
    /// agent recorded sealed (`sealed_key`), or when the giver of that grant wrote a sealed agent
    /// record for `by`'s key and `by` is no person's: a key spawned sealed is bound by its
    /// parent's record from its first line, before it answers it. A record by anyone else that
    /// merely names a key binds it only once the key answers it.
    pub(crate) fn writer_sealed(&self, by: &str, via: Option<&Held>) -> Result<bool> {
        if via.is_some_and(|g| g.sealed_only) || self.sealed_key(by)? {
            return Ok(true);
        }
        let Some(giver) = via.map(|g| g.giver.as_str()) else { return Ok(false) };
        let found = self
            .conn
            .prepare_cached("SELECT 1 FROM agents WHERE key = ?1 AND by = ?2 AND sealed = 1 AND ?1 NOT IN (SELECT key FROM persons)")?
            .query_row(params![by, giver], |_| Ok(()))
            .optional()?;
        Ok(found.is_some())
    }

    /// A space that exists, and a read grant on it or a root grant. The kernel's space is
    /// read with a root grant only.
    pub(crate) fn can_read(&self, who: &str, space: &str) -> Result<bool> {
        Ok((space == KERNEL_SPACE || self.space(space)?.is_some()) && self.grant_for(who, What::Read, Some(space), false)?.is_some())
    }

    /// Holding a root grant: reads and writes everywhere. It says nothing about who holds it.
    pub(crate) fn holds_root(&self, who: &str) -> Result<bool> {
        Ok(self.grant_for(who, What::Root, None, false)?.is_some())
    }

    /// The record that makes `who` a person: the root event it wrote, or a person's record
    /// naming it. Agents never have one, whatever grants they hold.
    pub(crate) fn person_record(&self, who: &str) -> Result<Option<String>> {
        Ok(self.conn.prepare_cached("SELECT id FROM persons WHERE key = ?1 ORDER BY seq LIMIT 1")?.query_row([who], |r| r.get(0)).optional()?)
    }

    /// True when `who` is recorded as a person and currently holds a root grant.
    pub fn is_root_person(&self, who: &str) -> Result<bool> {
        self.tx(|| Ok(self.person_record(who)?.is_some() && self.grant_for(who, What::Root, None, false)?.is_some()))
    }

    /// Who undid this, if a person did: the writer of the first undo that names it, and that record.
    pub(crate) fn undone_of(&self, id: &str) -> Result<Option<crate::kernel::Undone>> {
        Ok(self.conn.prepare_cached("SELECT by, id FROM undone WHERE undid = ?1")?.query_row([id], |r| Ok(crate::kernel::Undone { by: r.get(0)?, id: r.get(1)? })).optional()?)
    }

    /// Did this agent record make an agent: is it the first its key answered, and is that key
    /// no person's? Only then does undoing it take anything back.
    pub(crate) fn made_agent(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM agents a WHERE a.id = ?1 AND a.key NOT IN (SELECT key FROM persons)
                   AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)
                   AND a.seq = (SELECT MIN(b.seq) FROM agents b WHERE b.key = a.key AND EXISTS (SELECT 1 FROM proofs q WHERE q.agent = b.id AND q.by = b.key)))",
            )?
            .query_row([id], |r| r.get(0))?)
    }

    /// What an undo may name, and which of the two it is: a spawn, by the agent's record, or
    /// an event in a space that is not the kernel's. Nothing else: not a grant, a
    /// subscription, a space, or another undo.
    pub(crate) fn undoable(&self, id: &str) -> Result<Option<&'static str>> {
        if self.agent(id)?.is_some() {
            return Ok(Some("spawn"));
        }
        let space: Option<String> = self.conn.prepare_cached("SELECT space FROM events WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?;
        Ok(space.filter(|space| space != KERNEL_SPACE).map(|_| "event"))
    }

    /// Is this event one its writer was allowed to write, given the events it depends on?
    pub(crate) fn check(&self, e: &Event) -> Result<Effect> {
        if e.verdict.is_some() {
            return Err(Refusal::NoVerifier.into());
        }
        let via = match &e.via {
            Some(id) => self.grant(id)?.filter(|g| g.holder == e.by),
            None => None,
        };
        if e.space != KERNEL_SPACE {
            let Some((rule, owner)) = self.space(&e.space)? else { return Err(Refusal::NoWriteGrant.into()) };
            let covers = via.is_some_and(|g| g.what == What::Root || (g.what == What::Write && g.space.as_deref() == Some(&e.space)));
            if !covers {
                return Err(Refusal::NoWriteGrant.into());
            }
            if rule == Rule::Private && owner.as_deref() != Some(&e.by) {
                return Err(Refusal::NotOwner.into());
            }
            return Ok(Effect::None);
        }
        let known = match &e.body {
            Body::Text(text) => serde_json::from_str::<Op>(text).ok(),
            Body::Blob(_) => None,
        };
        let Some(op) = known else {
            // Not one of this format's records. From a writer with no standing it is nothing.
            // Resting on a grant or a person record the writer really holds, it may be a record
            // of a later format that changes who is allowed what: the node stops, it does not skip.
            let person: Option<String> = match &e.via {
                Some(id) => self.conn.prepare_cached("SELECT key FROM persons WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?,
                None => None,
            };
            let rests_on_something = via.is_some() || person.as_deref() == Some(&e.by);
            return Err(if rests_on_something { Refusal::NotUnderstood } else { Refusal::Malformed("the body is not a known record") }.into());
        };
        // the records of format 3 are not valid in a swarm of format 2
        let step5 = matches!(op, Op::Outbox { .. } | Op::Hold { .. } | Op::Answer { .. } | Op::Go { .. } | Op::Done { .. } | Op::Gate { .. } | Op::Admit { .. } | Op::Refuse { .. } | Op::Promote { .. } | Op::Kinds { .. } | Op::Budget { .. })
            // step 5b: fields of format 3 on records of format 2
            || matches!(op, Op::Agent { label: Some(_), .. } | Op::Subscribe { count: Some(_), .. })
            // step 6d + 6h
            || matches!(op, Op::Agent { script: Some(_), .. } | Op::Agent { model: Some(_), .. } | Op::Agent { effort: Some(_), .. } | Op::Grant { scripts: Some(_), .. } | Op::Grant { what: What::Space, .. } | Op::Grant { spaces: Some(_), .. })
            || matches!(&op, Op::Grant { space: Some(space), .. } if e.via.as_deref() == Some(space.as_str()))
            || (matches!(op, Op::Undo { .. }) && e.via.is_none())
            // open by default, slice 3
            || matches!(op, Op::Agent { sealed: Some(_), .. } | Op::Agent { writes: Some(_), .. });
        let format = self.root_format()?;
        if step5 && format < 3 {
            return Err(Refusal::Malformed("a record of format 3, in a swarm of format 2").into());
        }
        if matches!(op, Op::NoCeiling {}) && format < 4 {
            return Err(Refusal::Malformed("a record of format 4, in an older swarm").into());
        }
        match op {
            Op::Root { format } => {
                if e.id != self.root || e.via.is_some() || !READS.contains(&format) {
                    return Err(Refusal::Malformed("not the root of this swarm").into());
                }
                Ok(Effect::Root)
            }
            Op::Person { key } => {
                // `via` names the record that makes the writer a person
                let named: Option<String> = match &e.via {
                    Some(id) => self.conn.prepare_cached("SELECT key FROM persons WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?,
                    None => None,
                };
                if named.as_deref() != Some(&e.by) {
                    return Err(Refusal::NotPerson.into());
                }
                if !is_hash(&key) {
                    return Err(Refusal::Malformed("a person is named by an identity").into());
                }
                Ok(Effect::Person { key })
            }
            Op::Space { name, rule, owner } => {
                // step 6d: or an agent's, on a space grant it holds: open, by the label rule,
                // within its cap and the swarm's
                if let Some(g) = via.as_ref().filter(|g| g.what == What::Space && g.holder == e.by) {
                    if rule != Rule::Open || owner.is_some() || !crate::agent::label_ok(&name) {
                        return Err(Refusal::Malformed("a space an agent makes is open, and named by the label rule").into());
                    }
                    let cap = g.spaces.unwrap_or(crate::kernel::SPACES_PER_AGENT);
                    if self.spaces_made_by(&e.by)? >= cap || self.spaces_made_by_agents()? >= crate::kernel::SPACES_BY_AGENTS_MAX {
                        return Err(Refusal::Malformed("a space past the cap of its maker's grant, or of the swarm").into());
                    }
                    return Ok(Effect::Space { name, rule, owner });
                }
                if !via.is_some_and(|g| g.what == What::Root) {
                    return Err(Refusal::NoWriteGrant.into());
                }
                if !crate::event::label_ok(&name, crate::kernel::SPACE_NAME_MAX) {
                    return Err(Refusal::Malformed("the name of a space holds no control character and has a length limit").into());
                }
                let shaped = match rule {
                    Rule::Private => owner.as_deref().is_some_and(is_hash),
                    Rule::Open => owner.is_none(),
                };
                if !shaped {
                    return Err(Refusal::Malformed("a private space names its owner, an open space has none").into());
                }
                Ok(Effect::Space { name, rule, owner })
            }
            Op::Grant { to, what, space, pass, bodies, scripts, spaces } => {
                // step 6d/6i: the right to make spaces: granted by a person who holds root, or
                // delegated by an agent holding a passable `space` grant (narrowing-only on cap).
                if what == What::Space || spaces.is_some() {
                    let shaped = what == What::Space && space.is_none() && bodies.is_none() && scripts.is_none() && spaces.is_none_or(|c| (1..=crate::kernel::SPACES_BY_AGENTS_MAX).contains(&c));
                    if !shaped || !is_hash(&to) {
                        return Err(Refusal::Malformed("a space grant names no space and its cap is 1 to 64").into());
                    }
                    if !self.root_person(e)? {
                        let delegated = via.as_ref().is_some_and(|g| {
                            g.what == What::Space
                                && g.pass
                                && g.holder == e.by
                                && spaces.unwrap_or(crate::kernel::SPACES_PER_AGENT) <= g.spaces.unwrap_or(crate::kernel::SPACES_PER_AGENT)
                        });
                        if !delegated {
                            return Err(Refusal::NotPerson.into());
                        }
                    }
                    let sealed_only = self.writer_sealed(&e.by, via.as_ref())?;
                    return Ok(Effect::Grant { holder: to, what, space, pass, bodies, scripts: false, spaces, sealed_only });
                }
                if scripts.is_some() && (scripts != Some(true) || what != What::Spawn) {
                    return Err(Refusal::Malformed("only a spawn grant says scripts, with true").into());
                }
                let scripts = scripts == Some(true);
                if !is_hash(&to) || what.on_a_space() != space.is_some() {
                    return Err(Refusal::Malformed("a grant names an identity, and a space when it is read or write").into());
                }
                let named = bodies.as_ref().is_none_or(|b| what == What::Spawn && b.len() <= 64 && b.iter().all(|name| crate::agent::name_ok(name)));
                if !named {
                    return Err(Refusal::Malformed("only a spawn grant names bodies, at most 64, each by a usable name").into());
                }
                // An agent takes its own journal: `via` is the key record it wrote, the space is
                // the agent record that record answers, and the grant goes to the agent itself.
                let journal = match (&e.via, &space) {
                    (Some(id), Some(space)) => self.proof(id)?.is_some_and(|(by, agent)| by == e.by && agent == *space && to == e.by),
                    _ => false,
                };
                // passing on can only narrow: a grant limited to bodies gives a limit within its own
                // step 6d: the maker of a space takes read and write on it, resting on its record
                let own_space = match (&e.via, &space) {
                    (Some(id), Some(space)) => id == space && to == e.by && self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM spaces s JOIN events v ON v.id = s.id WHERE s.id = ?1 AND v.by = ?2)")?.query_row(params![space, e.by], |r| r.get::<_, bool>(0))?,
                    _ => false,
                };
                // and a grant that says scripts only from one that does (step 6d)
                let held = journal || own_space || via.as_ref().is_some_and(|g| g.pass && (g.what == What::Root || (g.what == what && g.space == space && covers(&g.bodies, bodies.as_deref()) && (!scripts || g.scripts))));
                if !held {
                    return Err(Refusal::NotPassable.into());
                }
                if let Some(space) = &space {
                    // what a record rests on is named in its envelope, where the merged order sees it
                    if !e.refs.contains(space) {
                        return Err(Refusal::Malformed("a grant names its space in refs").into());
                    }
                    let Some((rule, owner)) = self.space(space)? else { return Err(Refusal::Malformed("no such space").into()) };
                    if rule == Rule::Private && what == What::Write && owner.as_deref() != Some(&to) {
                        return Err(Refusal::NotOwner.into());
                    }
                }
                // open by default, slice 3: what a sealed agent passes on makes only sealed
                // agents, however many hops later
                let sealed_only = self.writer_sealed(&e.by, via.as_ref())?;
                Ok(Effect::Grant { holder: to, what, space, pass, bodies, scripts, spaces: None, sealed_only })
            }
            Op::Subscribe { filter, timer, cursor, repeat, count } => {
                if cursor.as_ref().is_some_and(|c| c.parse::<crate::kernel::Cursor>().is_err()) {
                    return Err(Refusal::Malformed("a subscription's cursor is a cursor").into());
                }
                if e.via.is_some() {
                    return Err(Refusal::Malformed("a subscription names its grants in refs").into());
                }
                if filter.is_none() && timer.is_none() {
                    return Err(Refusal::Malformed("a subscription names a filter, a timer, or both").into());
                }
                // step 5b: a count is of events a filter matches, bounded, and spent once
                if count.is_some_and(|n| !(1..=crate::kernel::COUNT_MAX).contains(&n)) || (count.is_some() && (filter.is_none() || repeat.is_some())) {
                    return Err(Refusal::Malformed("a count is 1 to 256, with a filter, and does not repeat").into());
                }
                // a repeating one is `true` when present, and matches from each wake, not from a cursor
                if repeat == Some(false) || (repeat.is_some() && cursor.is_some()) {
                    return Err(Refusal::Malformed("a repeating subscription says so with true, and carries no cursor").into());
                }
                if filter.as_ref().is_some_and(|f| !f.well_formed()) || timer.is_some_and(|t| t > MAX_SAFE) {
                    return Err(Refusal::Malformed("a filter names ids, and a timer is at most 2^53 - 1").into());
                }
                // Every space the filter names exists and is named in `refs`, and so is a grant
                // held by the writer that lets it read that space.
                let mut held = Vec::new();
                for id in &e.refs {
                    held.extend(self.grant(id)?.filter(|g| g.holder == e.by));
                }
                for space in filter.iter().flat_map(|f| &f.spaces) {
                    let exists = space == KERNEL_SPACE || (e.refs.contains(space) && self.space(space)?.is_some());
                    let covered = held.iter().any(|g| g.what == What::Root || (g.what == What::Read && g.space.as_deref() == Some(space)));
                    if !exists || !covered {
                        return Err(Refusal::NoReadGrant.into());
                    }
                }
                Ok(Effect::Sub { filter: filter.as_ref().map(serde_json::to_string).transpose()?, timer, cursor, repeat: repeat == Some(true), count })
            }
            Op::Agent { key, body, seed, label, script, model, effort, sealed, writes } => {
                // a spawn grant limited to bodies allows only those; a script body, only a
                // spawn grant that says scripts, whatever bodies it names (step 6d)
                let allowed = match &script {
                    None => via.as_ref().is_some_and(|g| g.what == What::Root || (g.what == What::Spawn && covers(&g.bodies, Some(std::slice::from_ref(&body))))),
                    Some(_) => via.as_ref().is_some_and(|g| g.what == What::Root || (g.what == What::Spawn && g.scripts)),
                };
                if !allowed {
                    return Err(match script {
                        Some(_) => Refusal::Malformed("a script body rests on a spawn grant that says scripts"),
                        None => Refusal::NoSpawnGrant,
                    }
                    .into());
                }
                if script.as_ref().is_some_and(|item| !is_hash(item)) {
                    return Err(Refusal::Malformed("a script is named by the hash of a stored item").into());
                }
                if let Some(item) = script.as_ref().filter(|_| format >= 4) {
                    if !self.script_named(e, item)? {
                        return Err(Refusal::Malformed("a script agent's record names in refs the item, an event that carries it, and the grant its writer reads that event with").into());
                    }
                }
                if !is_hash(&key) || !crate::agent::name_ok(&body) || seed.len() > crate::kernel::INLINE_MAX {
                    return Err(Refusal::Malformed("an agent names a key and a body, and its seed fits in a line").into());
                }
                if label.as_deref().is_some_and(|l| !crate::agent::label_ok(l)) {
                    return Err(Refusal::Malformed(crate::agent::LABEL_RULE).into());
                }
                if model.as_deref().is_some_and(|m| !crate::agent::model_ok(m)) {
                    return Err(Refusal::Malformed("a model name must be 1 to 128 printable ASCII characters").into());
                }
                if effort.as_deref().is_some_and(|e| !crate::agent::effort_ok(e)) {
                    return Err(Refusal::Malformed("effort must be one of: low, medium, high, max").into());
                }
                // open by default, slice 3: `sealed` is written only as true
                if sealed == Some(false) {
                    return Err(Refusal::Malformed("an agent record says sealed only as true").into());
                }
                let sealed = sealed == Some(true);
                // a child is never more open than its parent: a writer that is an agent recorded
                // sealed writes only sealed agents, whoever's node wrote the record and whenever
                // the log is read; nor does a key already recorded sealed get an open record
                if !sealed && self.sealed_key(&key)? {
                    return Err(Refusal::Malformed("a key recorded sealed has only sealed agent records").into());
                }
                // last: the one refusal here that a later record may lift (`may_yet_stand`)
                if !sealed && self.writer_sealed(&e.by, via.as_ref())? {
                    return Err(ONLY_SEALED.into());
                }
                Ok(Effect::Agent { key, body, seed, label, script, model, effort, sealed, writes })
            }
            Op::Key { agent } => {
                // `via` is the agent record, and its writer is the key that record names: nobody
                // makes an agent of a key they do not hold
                if e.via.as_ref() != Some(&agent) || self.agent(&agent)?.is_none_or(|(_, key)| key != e.by) {
                    return Err(Refusal::Malformed("a key record answers, as via, an agent record that names its writer").into());
                }
                Ok(Effect::Key { agent })
            }
            Op::Lens { filters, rank, limit, journal } => {
                let lens = crate::lens::Lens { filters, rank, limit, journal };
                if e.via.is_some() || !lens.well_formed() {
                    return Err(Refusal::Malformed("a lens has well-formed filters, each ranking once, and sizes within bounds").into());
                }
                Ok(Effect::Lens { lens: serde_json::to_string(&lens)? })
            }
            Op::Wake { agent, digest, cursor } => {
                // a wake rests on the agent's record, named in `refs` with the digest it handed over
                let shaped = e.via.is_none() && is_hash(&digest) && e.refs.contains(&agent) && e.refs.contains(&digest) && cursor.parse::<crate::kernel::Cursor>().is_ok();
                if !shaped || self.agent(&agent)?.is_none() {
                    return Err(Refusal::Malformed("a wake names an agent's record and a digest in refs, and a cursor").into());
                }
                Ok(Effect::Wake { agent, digest, cursor })
            }
            Op::Close { wake, how, usage, trace, metered } => {
                let opened: Option<String> = self.conn.prepare_cached("SELECT by FROM wakes WHERE id = ?1")?.query_row([&wake], |r| r.get(0)).optional()?;
                if e.via.is_some() || !e.refs.contains(&wake) || opened.as_deref() != Some(&e.by) {
                    return Err(Refusal::Malformed("a close names in refs a wake its writer wrote").into());
                }
                // a trace is named like a digest: by its hash, in the record and in `refs`
                if trace.as_ref().is_some_and(|hash| !is_hash(hash) || !e.refs.contains(hash)) {
                    return Err(Refusal::Malformed("a close names its trace by hash, in refs too").into());
                }
                let counted = usage.as_ref().is_none_or(|u| u.len() <= 32 && u.iter().all(|(name, n)| crate::agent::name_ok(name) && *n <= MAX_SAFE));
                if !counted {
                    return Err(Refusal::Malformed("usage is at most 32 whole numbers, each by a usable name").into());
                }
                let counted = metered.as_ref().is_none_or(|u| u.len() <= 32 && u.iter().all(|(name, n)| crate::agent::name_ok(name) && *n <= MAX_SAFE));
                if !counted {
                    return Err(Refusal::Malformed("what was metered is at most 32 whole numbers, each by a usable name").into());
                }
                Ok(Effect::Close { wake, how: how.as_str(), usage: usage.as_ref().map(serde_json::to_string).transpose()?, metered: metered.as_ref().map(serde_json::to_string).transpose()? })
            }
            Op::Undo { of } => {
                // by a person: `via` names the record that makes the writer one
                let named: Option<String> = match &e.via {
                    Some(id) => self.conn.prepare_cached("SELECT key FROM persons WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?,
                    None => None,
                };
                // Step 6d: or by an agent, of the spawn of an agent it spawned itself, and of
                // nothing else; never by one whose own spawn was undone
                if e.via.is_none() && self.agent(&of)?.is_some_and(|(by, _)| by == e.by) {
                    let undone_self: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM agents a JOIN undone u ON u.undid = a.id WHERE a.key = ?1)")?.query_row([&e.by], |r| r.get(0))?;
                    if undone_self || !e.refs.contains(&of) {
                        return Err(Refusal::Malformed("an agent undoes, named in refs, the spawn of an agent it spawned, while its own stands").into());
                    }
                    return Ok(Effect::Undo { of });
                }
                if named.as_deref() != Some(&e.by) {
                    return Err(Refusal::NotPerson.into());
                }
                // who holds root: the grant is named in `refs`, where the merged order sees it
                let mut root = false;
                for id in &e.refs {
                    root |= self.grant(id)?.is_some_and(|g| g.holder == e.by && g.what == What::Root);
                }
                if !root {
                    return Err(Refusal::NoWriteGrant.into());
                }
                if !is_hash(&of) || !e.refs.contains(&of) || self.undoable(&of)?.is_none() {
                    return Err(Refusal::Malformed("an undo names in refs an event in a space, or an agent's record").into());
                }
                Ok(Effect::Undo { of })
            }
            Op::Unsubscribe { of } => {
                let writer: Option<String> = self.conn.prepare_cached("SELECT by FROM subs WHERE id = ?1")?.query_row([&of], |r| r.get(0)).optional()?;
                let Some(writer) = writer else { return Err(Refusal::Malformed("an unsubscribe names a subscription").into()) };
                if !e.refs.contains(&of) {
                    return Err(Refusal::Malformed("an unsubscribe names its subscription in refs").into());
                }
                // its own writer, with no via; or a person who holds root, as for an undo
                let own = e.via.is_none() && writer == e.by;
                if !own && !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                Ok(Effect::Unsub { of })
            }
            Op::Budget { per_day } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                if per_day > MAX_SAFE {
                    return Err(Refusal::Malformed("a budget is at most 2^53 - 1 tokens").into());
                }
                Ok(Effect::Budget { per_day })
            }
            Op::NoCeiling {} => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                Ok(Effect::NoCeiling)
            }
            Op::Ceiling { per_day, day_starts, reserve } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                if !(crate::meter::Ceiling { per_day, day_starts, reserve }).well_formed() {
                    return Err(Refusal::Malformed("a ceiling is at most 2^53 - 1, its reserve no more than it, and its day starts within a day").into());
                }
                Ok(Effect::Ceiling { per_day, day_starts, reserve })
            }
            Op::Adapter { key } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                if !is_hash(&key) {
                    return Err(Refusal::Malformed("an adapter is named by its key").into());
                }
                Ok(Effect::Adapter { key })
            }
            Op::Outbox { key, space, kinds } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                let named: std::collections::BTreeSet<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
                if !is_hash(&key) || kinds.is_empty() || kinds.len() > 64 || named.len() != kinds.len() || !kinds.iter().all(|k| k.well_formed()) {
                    return Err(Refusal::Malformed("an outbox names its adapter's key and 1 to 64 kinds, each a label once").into());
                }
                if !e.refs.contains(&space) || !matches!(self.space(&space)?, Some((Rule::Open, _))) {
                    return Err(Refusal::Malformed("an outbox names in refs an open space").into());
                }
                Ok(Effect::Outbox { key, space, kinds: serde_json::to_string(&kinds)? })
            }
            Op::Hold { act, outbox, kind, tier, until } => {
                let space: Option<String> = self.conn.prepare_cached("SELECT space FROM outboxes WHERE id = ?1")?.query_row([&outbox], |r| r.get(0)).optional()?;
                let in_it: Option<String> = self.conn.prepare_cached("SELECT space FROM events WHERE id = ?1")?.query_row([&act], |r| r.get(0)).optional()?;
                let shaped = e.via.is_none() && e.refs.contains(&act) && e.refs.contains(&outbox) && until <= MAX_SAFE && crate::event::label_ok(&kind, 64);
                if !shaped || space.is_none() || space != in_it {
                    return Err(Refusal::Malformed("a hold names in refs an action in an outbox's space, and the outbox").into());
                }
                Ok(Effect::Hold { act, outbox, kind, tier: tier.as_str(), until })
            }
            Op::Answer { hold, say, shown } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                let exists: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM holds WHERE id = ?1)")?.query_row([&hold], |r| r.get(0))?;
                if !e.refs.contains(&hold) || !exists || !is_hash(&shown) {
                    return Err(Refusal::Malformed("an answer names a hold in refs, and the hash of what was shown").into());
                }
                Ok(Effect::Answer { hold, say: if say == crate::holds::Say::Yes { "yes" } else { "no" }, shown })
            }
            Op::Go { act, hold, kind, inverse } => {
                let of: Option<(String, String)> = self.conn.prepare_cached("SELECT act, kind FROM holds WHERE id = ?1")?.query_row([&hold], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                if e.via.is_some() || !e.refs.contains(&act) || !e.refs.contains(&hold) || of != Some((act.clone(), kind.clone())) {
                    return Err(Refusal::Malformed("a go names in refs an action and its hold, and the kind it was held as").into());
                }
                Ok(Effect::Go { act, hold, inverse })
            }
            Op::Done { go, ok, outside, error } => {
                // `via` is the outbox whose adapter wrote it, and the go is for an action of that outbox
                let outbox: Option<(String, String)> = match &e.via {
                    Some(id) => self.conn.prepare_cached("SELECT id, key FROM outboxes WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?,
                    None => None,
                };
                let Some((outbox, key)) = outbox.filter(|(_, key)| *key == e.by) else { return Err(Refusal::Malformed("a done is written by an outbox's adapter, with the outbox as via").into()) };
                let _ = key;
                let of: Option<String> = self.conn.prepare_cached("SELECT h.outbox FROM gos g JOIN holds h ON h.id = g.hold WHERE g.id = ?1")?.query_row([&go], |r| r.get(0)).optional()?;
                let small = outside.as_ref().is_none_or(|o| crate::event::label_ok(o, 256)) && error.as_ref().is_none_or(|x| x.len() <= 1024);
                if !e.refs.contains(&go) || of.as_deref() != Some(outbox.as_str()) || !small {
                    return Err(Refusal::Malformed("a done names in refs a go of its outbox, with a short outside id or error").into());
                }
                Ok(Effect::Done { go, ok, outside, error })
            }
            Op::Gate { space, check } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                if !e.refs.contains(&space) || !matches!(self.space(&space)?, Some((Rule::Open, _))) || !crate::agent::name_ok(&check) {
                    return Err(Refusal::Malformed("a gate names in refs an open space, and a check by a usable name").into());
                }
                Ok(Effect::Gate { space, check })
            }
            Op::Promote { outbox, kind, tier } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                let kinds: Option<String> = self.conn.prepare_cached("SELECT kinds FROM outboxes WHERE id = ?1")?.query_row([&outbox], |r| r.get(0)).optional()?;
                let has = kinds.and_then(|k| serde_json::from_str::<Vec<crate::holds::Kind>>(&k).ok()).is_some_and(|ks| ks.iter().any(|k| k.name == kind && k.inverse));
                if !e.refs.contains(&outbox) || !has {
                    return Err(Refusal::Malformed("a promote names in refs an outbox, and a kind of it that can be taken back").into());
                }
                Ok(Effect::Promote { outbox, kind, tier: tier.as_str() })
            }
            Op::Kinds { outbox, kinds } => {
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                let named: std::collections::BTreeSet<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
                if kinds.is_empty() || kinds.len() > 64 || named.len() != kinds.len() || !kinds.iter().all(|k| k.well_formed()) {
                    return Err(Refusal::Malformed("an outbox carries 1 to 64 kinds, each a label once").into());
                }
                let known: Option<i64> = self.conn.prepare_cached("SELECT 1 FROM outboxes WHERE id = ?1")?.query_row([&outbox], |r| r.get(0)).optional()?;
                if !e.refs.contains(&outbox) || known.is_none() {
                    return Err(Refusal::Malformed("the kinds of an outbox are declared anew with the outbox in refs").into());
                }
                Ok(Effect::Kinds { outbox, kinds: serde_json::to_string(&kinds)? })
            }
            Op::Admit { claim, gate: Some(gate), output, score } => {
                self.judged(e, &claim, &gate)?;
                if output.as_ref().is_some_and(|o| !is_hash(o) || !e.refs.contains(o)) {
                    return Err(Refusal::Malformed("an admission's output is a blob it names in refs").into());
                }
                if score.as_ref().is_some_and(|s| !crate::gate::score_ok(s)) {
                    return Err(Refusal::Malformed("an admission's score must be a finite number").into());
                }
                Ok(Effect::Judged { claim, gate, admitted: true, why: None, output, score })
            }
            Op::Admit { claim, gate: None, output, score } => {
                // a person's sign-off on one artifact
                if !self.root_person(e)? {
                    return Err(Refusal::NotPerson.into());
                }
                if output.is_some() {
                    return Err(Refusal::Malformed("a person's sign-off carries no check output").into());
                }
                if score.as_ref().is_some_and(|s| !crate::gate::score_ok(s)) {
                    return Err(Refusal::Malformed("an admission's score must be a finite number").into());
                }
                if !is_hash(&claim) || !e.refs.contains(&claim) || self.undoable(&claim)?.is_none() {
                    return Err(Refusal::Malformed("a person admits, named in refs, an event in a space or an agent's record").into());
                }
                Ok(Effect::Judged { claim, gate: String::new(), admitted: true, why: None, output: None, score })
            }
            Op::Refuse { claim, gate, why, output } => {
                self.judged(e, &claim, &gate)?;
                if why.len() > 1024 {
                    return Err(Refusal::Malformed("why a claim was refused is at most 1024 bytes").into());
                }
                // step 6a: the output is a blob, named in refs
                if output.as_ref().is_some_and(|o| !is_hash(o) || !e.refs.contains(o)) {
                    return Err(Refusal::Malformed("a refusal's output is a blob it names in refs").into());
                }
                Ok(Effect::Judged { claim, gate, admitted: false, why: Some(why), output, score: None })
            }
        }
    }

    /// Format 4: do the `refs` of a script agent's record show that its writer could fetch the
    /// item? They name it, an event that is it or carries it (its body, or in its own `refs`),
    /// and a grant of the writer's to read that event's space. By what is named alone, so every
    /// node judges it the same; whose stamp the event has is this node's to know, and no rule.
    fn script_named(&self, e: &Event, item: &str) -> Result<bool> {
        if !e.refs.iter().any(|r| r == item) {
            return Ok(false);
        }
        let mut held = Vec::new();
        for id in &e.refs {
            held.extend(self.grant(id)?.filter(|g| g.holder == e.by));
        }
        for id in &e.refs {
            let space: Option<String> = self
                .conn
                .prepare_cached("SELECT v.space FROM events v WHERE v.id = ?1 AND (v.id = ?2 OR v.blob = ?2 OR EXISTS(SELECT 1 FROM refs r WHERE r.ref = ?2 AND r.seq = v.seq))")?
                .query_row([id.as_str(), item], |r| r.get(0))
                .optional()?;
            if space.is_some_and(|space| held.iter().any(|g| g.what == What::Root || (g.what == What::Read && g.space.as_ref() == Some(&space)))) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// An admit or a refuse names in refs a claim in its gate's space, and the gate.
    fn judged(&self, e: &Event, claim: &str, gate: &str) -> Result<()> {
        let space: Option<String> = self.conn.prepare_cached("SELECT space FROM gates WHERE id = ?1")?.query_row([gate], |r| r.get(0)).optional()?;
        let in_it: Option<String> = self.conn.prepare_cached("SELECT space FROM events WHERE id = ?1")?.query_row([claim], |r| r.get(0)).optional()?;
        if e.via.is_some() || !e.refs.iter().any(|r| r == claim) || !e.refs.iter().any(|r| r == gate) || space.is_none() || space != in_it {
            return Err(Refusal::Malformed("a judgement names in refs a claim in its gate's space, and the gate").into());
        }
        Ok(())
    }

    /// The format this swarm is written in, as its root record says.
    pub fn format(&self) -> Result<u64> {
        self.tx(|| self.root_format())
    }

    /// The format the swarm's root record says, 0 before the root is read.
    fn root_format(&self) -> Result<u64> {
        let root: Option<String> = self.conn.prepare_cached("SELECT event FROM events WHERE id = ?1")?.query_row([&self.root], |r| r.get(0)).optional()?;
        let Some(root) = root else { return Ok(0) };
        let e: Event = serde_json::from_str(&root)?;
        Ok(match &e.body {
            Body::Text(t) => serde_json::from_str::<serde_json::Value>(t).ok().and_then(|v| v["format"].as_u64()).unwrap_or(0),
            Body::Blob(_) => 0,
        })
    }

    /// Is the writer a person who holds root? `via` names the record that makes it one, and
    /// `refs` a root grant it holds, where the merged order sees them.
    fn root_person(&self, e: &Event) -> Result<bool> {
        let named: Option<String> = match &e.via {
            Some(id) => self.conn.prepare_cached("SELECT key FROM persons WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?,
            None => None,
        };
        if named.as_deref() != Some(&e.by) {
            return Ok(false);
        }
        let mut root = false;
        for id in &e.refs {
            root |= self.grant(id)?.is_some_and(|g| g.holder == e.by && g.what == What::Root);
        }
        Ok(root)
    }

    /// Is this grant one that counts for nothing (`HOLDS`), because a tainted session wrote it? It
    /// may have been asked for by what the session read. A person who wants it gives the same.
    /// Asked where the record is placed, live and in a rebuild alike, from the stamp and what came
    /// before it.
    ///
    /// Two are left out, or a tainted session could no longer delegate: a grant an agent gives
    /// itself (its journal, a space it made), and one to an agent the giver itself spawned while
    /// tainted. That is what a spawn hands its child, and the child starts every session tainted,
    /// so what it passes on to others waits in turn.
    fn grant_waits(&self, e: &Event, to: &str, origin: Origin, tainted: bool) -> Result<bool> {
        if !(tainted || origin == Origin::Outside) || to == e.by || self.person_record(&e.by)?.is_some() {
            return Ok(false);
        }
        let own_tainted_child: bool = self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM agents a JOIN proofs p ON p.agent = a.id AND p.by = a.key JOIN events v ON v.id = a.id
                  WHERE a.key = ?1 AND a.by = ?2 AND (v.tainted OR v.origin = 'outside'))",
            )?
            .query_row([to, &e.by], |r| r.get(0))?;
        Ok(!own_tainted_child)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(&self, seq: i64, n: u64, e: &Event, origin: Origin, tainted: bool, stamped: bool, effect: &Effect) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO events(seq, id, by, n, ms, c, via, space, weight, blob, origin, tainted, stamped, event)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?
            .execute(params![
                seq,
                e.id,
                e.by,
                n as i64,
                e.at.0 as i64,
                e.at.1,
                e.via,
                e.space,
                e.weight,
                e.body.blob(),
                origin.as_str(),
                tainted,
                stamped,
                serde_json::to_string(e)?
            ])?;
        for tag in &e.tags {
            self.conn.prepare_cached("INSERT OR IGNORE INTO tags(tag, seq) VALUES(?1, ?2)")?.execute(params![tag, seq])?;
        }
        for r in &e.refs {
            self.conn.prepare_cached("INSERT OR IGNORE INTO refs(ref, seq) VALUES(?1, ?2)")?.execute(params![r, seq])?;
        }
        let grant = |holder: &str, what: What, space: &Option<String>, pass: bool, bodies: Option<String>, scripts: bool, spaces: Option<u64>, sealed_only: bool, waits: bool| {
            self.conn.execute(
                "INSERT INTO grants(id, giver, holder, what, space, pass, bodies, scripts, spaces, sealed_only, waits, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![e.id, e.by, holder, what.as_str(), space, pass, bodies, scripts, spaces.map(|n| n as i64), sealed_only, waits, seq],
            )
        };
        let person = |key: &str| self.conn.execute("INSERT INTO persons(id, key, seq) VALUES(?1, ?2, ?3)", params![e.id, key, seq]);
        match effect {
            Effect::None => {}
            Effect::Root => {
                grant(&e.by, What::Root, &None, true, None, false, None, false, false)?;
                person(&e.by)?;
            }
            Effect::Person { key } => {
                person(key)?;
            }
            Effect::Space { name, rule, owner } => {
                self.conn.execute("INSERT INTO spaces(id, name, rule, owner) VALUES(?1, ?2, ?3, ?4)", params![e.id, name, rule.as_str(), owner])?;
            }
            Effect::Grant { holder, what, space, pass, bodies, scripts, spaces, sealed_only } => {
                grant(holder, *what, space, *pass, bodies.as_ref().map(serde_json::to_string).transpose()?, *scripts, *spaces, *sealed_only, self.grant_waits(e, holder, origin, tainted)?)?;
            }
            Effect::Sub { filter, timer, cursor, repeat, count } => {
                self.conn.execute("INSERT INTO subs(id, by, filter, timer, cursor, repeat, count) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)", params![e.id, e.by, filter, timer.map(|t| t as i64), cursor, repeat, count.map(|n| n as i64)])?;
            }
            Effect::Unsub { of } => {
                self.conn.execute("INSERT OR IGNORE INTO unsubs(of, id, by, seq) VALUES(?1, ?2, ?3, ?4)", params![of, e.id, e.by, seq])?;
            }
            Effect::Budget { per_day } => {
                self.conn.execute("INSERT INTO budgets(id, per_day, seq) VALUES(?1, ?2, ?3)", params![e.id, *per_day as i64, seq])?;
            }
            Effect::NoCeiling => {
                self.conn.execute("INSERT INTO ceilings(id, per_day, day_starts, reserve, seq) VALUES(?1, NULL, 0, 0, ?2)", params![e.id, seq])?;
            }
            Effect::Ceiling { per_day, day_starts, reserve } => {
                self.conn.execute("INSERT INTO ceilings(id, per_day, day_starts, reserve, seq) VALUES(?1, ?2, ?3, ?4, ?5)", params![e.id, *per_day as i64, *day_starts as i64, *reserve as i64, seq])?;
            }
            Effect::Adapter { key } => {
                self.conn.execute("INSERT INTO adapters(id, key, seq) VALUES(?1, ?2, ?3)", params![e.id, key, seq])?;
            }
            Effect::Agent { key, body, seed, label, script, model, effort, sealed, writes } => {
                self.conn.execute("INSERT INTO agents(id, by, key, body, seed, label, script, model, effort, sealed, writes, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)", params![e.id, e.by, key, body, seed, label, script, model, effort, sealed, writes, seq])?;
            }
            Effect::Key { agent } => {
                self.conn.execute("INSERT INTO proofs(id, by, agent, seq) VALUES(?1, ?2, ?3, ?4)", params![e.id, e.by, agent, seq])?;
                // the journal, once: a key record written twice changes nothing
                let name = format!("journal-{}", &e.by[..8]);
                self.conn.execute("INSERT OR IGNORE INTO spaces(id, name, rule, owner) VALUES(?1, ?2, 'private', ?3)", params![agent, name, e.by])?;
            }
            Effect::Lens { lens } => {
                self.conn.execute("INSERT INTO lenses(id, by, lens, seq) VALUES(?1, ?2, ?3, ?4)", params![e.id, e.by, lens, seq])?;
            }
            Effect::Wake { agent, digest, cursor } => {
                self.conn.execute("INSERT INTO wakes(id, by, agent, digest, cursor, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6)", params![e.id, e.by, agent, digest, cursor, seq])?;
            }
            Effect::Close { wake, how, usage, metered } => {
                self.conn.execute("INSERT INTO closes(id, by, wake, how, usage, metered, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)", params![e.id, e.by, wake, how, usage, metered, seq])?;
            }
            Effect::Undo { of } => {
                // the first undo of a thing is the one that counts; a second changes nothing
                self.conn.execute("INSERT OR IGNORE INTO undone(undid, id, by, seq) VALUES(?1, ?2, ?3, ?4)", params![of, e.id, e.by, seq])?;
            }
            Effect::Outbox { key, space, kinds } => {
                self.conn.execute("INSERT INTO outboxes(id, key, space, kinds, seq) VALUES(?1, ?2, ?3, ?4, ?5)", params![e.id, key, space, kinds, seq])?;
            }
            Effect::Hold { act, outbox, kind, tier, until } => {
                self.conn.execute("INSERT INTO holds(id, by, act, outbox, kind, tier, until, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", params![e.id, e.by, act, outbox, kind, tier, *until as i64, seq])?;
            }
            Effect::Answer { hold, say, shown } => {
                self.conn.execute("INSERT INTO answers(id, by, hold, say, shown, ms, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)", params![e.id, e.by, hold, say, shown, e.at.0 as i64, seq])?;
            }
            Effect::Go { act, hold, inverse } => {
                self.conn.execute("INSERT INTO gos(id, by, act, hold, inverse, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6)", params![e.id, e.by, act, hold, inverse, seq])?;
            }
            Effect::Kinds { outbox, kinds } => {
                self.conn.execute("UPDATE outboxes SET kinds = ?2 WHERE id = ?1", params![outbox, kinds])?;
            }
            Effect::Promote { outbox, kind, tier } => {
                self.conn.execute("INSERT INTO promotes(id, by, outbox, kind, tier, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6)", params![e.id, e.by, outbox, kind, tier, seq])?;
            }
            Effect::Gate { space, check } => {
                self.conn.execute("INSERT INTO gates(id, space, checked_by, seq) VALUES(?1, ?2, ?3, ?4)", params![e.id, space, check, seq])?;
            }
            Effect::Judged { claim, gate, admitted, why, output, score } => {
                self.conn.execute("INSERT INTO judged(id, by, claim, gate, admitted, why, output, score, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", params![e.id, e.by, claim, gate, admitted, why, output, score, seq])?;
                // On this node, and only for its own judgement, the first one: an admitted claim
                // reads as admitted and clean. Like a stamp, it is what this node believes; the
                // line on disk is unchanged. A refused claim keeps its stamp.
                let first: bool = self.conn.prepare_cached("SELECT NOT EXISTS(SELECT 1 FROM judged WHERE claim = ?1 AND by = ?2 AND id != ?3)")?.query_row(params![claim, e.by, e.id], |r| r.get(0))?;
                // A person's sign-off (no gate) counts on every node, as a person's word does.
                let person = gate.is_empty() && self.person_record(&e.by)?.is_some();
                if *admitted && (e.by == self.own || person) && first {
                    self.conn.execute("UPDATE events SET origin = 'admitted', tainted = 0 WHERE id = ?1", [claim])?;
                }
            }
            Effect::Done { go, ok, outside, error } => {
                self.conn.execute("INSERT INTO dones(id, by, go, ok, outside, error, seq) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)", params![e.id, e.by, go, ok, outside, error, seq])?;
            }
        }
        Ok(())
    }

    fn tail(&self, by: &str) -> Result<Tail> {
        let row = self
            .conn
            .prepare_cached("SELECT lines, chain, head, ms, c FROM files WHERE by = ?1")?
            .query_row([by], |r| Ok(Tail { lines: r.get(0)?, chain: r.get(1)?, head: r.get(2)?, last: Some(At(r.get::<_, i64>(3)? as u64, r.get(4)?)) }))
            .optional()?;
        // a file with no kept line has no clock yet
        Ok(row.map(|t| if t.chain == 0 { Tail { last: None, ..t } } else { t }).unwrap_or_default())
    }

    /// The write path shared by every call that appends: the node's clock, the link to the
    /// writer's previous event, hash and signature, then `admit`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write(
        &self,
        who: &Identity,
        space: &str,
        via: Option<String>,
        body: Body,
        refs: &[String],
        tags: &[String],
        weight: Option<i64>,
        tainted: bool,
    ) -> Result<Event> {
        self.tx(|| {
            let wall = (self.clock)();
            let own = self.tail(&who.id())?;
            // The node's clock: later than every event in the log, except events whose clock is
            // further ahead of the wall clock than the bound. Those do not pull anyone forward.
            // The writer's own last line always counts: its file's clock only moves forward.
            let near: Option<(i64, u32)> = self
                .conn
                .prepare_cached("SELECT ms, c FROM events WHERE ms <= ?1 ORDER BY ms DESC, c DESC LIMIT 1")?
                .query_row([wall.saturating_add(CLOCK_AHEAD_MS).min(i64::MAX as u64) as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let floor = near.map(|(ms, c)| At(ms as u64, c)).max(own.last).unwrap_or_default();
            let Some(at) = floor.tick(wall) else { return bad(format!("the clock of writer {} has reached the end of its range: it can write no more", who.id())) };
            let draft = Draft { at, via, space: space.to_string(), prev: own.head, refs: refs.to_vec(), tags: tags.to_vec(), weight, verdict: None, body };
            self.admit(Event::sign(who, draft), tainted)
        })
    }

    /// Take a signed event into the log: the checks a reader applies to a line, the rules for
    /// what its writer may write, the node's stamp, the line, the index. The line reaches the
    /// writer's file only when the whole call it is part of has succeeded.
    pub(crate) fn admit(&self, e: Event, tainted: bool) -> Result<Event> {
        self.tx(|| {
            let own = self.tail(&e.by)?;
            // a node never writes a line its own reader would reject
            e.verify().and_then(|_| follows(&e, own.head.as_ref(), |_| false, own.last)).map_err(|why| Error::Bad(format!("this event cannot be written: {why}")))?;
            let effect = self.check(&e)?;
            let person = matches!(effect, Effect::Root) || self.person_record(&e.by)?.is_some();
            // Step 4: what a key a person named an adapter writes came from outside the log
            let adapter = !person && self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM adapters WHERE key = ?1)")?.query_row([&e.by], |r| r.get::<_, bool>(0))?;
            // Step 5 (S5P1-F1): what an adapter brings in is outside, and tainted: whoever builds
            // on it builds on outside content, and a filter for clean events leaves it out
            let (origin, tainted) = if person { (Origin::Person, false) } else if adapter { (Origin::Outside, true) } else { (Origin::Internal, tainted) };
            let line = Line { event: e.clone(), stamp: Some(Stamp::sign(&self.node, &e.id, origin, tainted)) };
            let seq: i64 = self.conn.prepare_cached("SELECT COALESCE(MAX(seq), 0) + 1 FROM events")?.query_row([], |r| r.get(0))?;
            // Last in the merged order, unless an event further ahead in time is already there:
            // then its place is found by reading the files again, once the call is done. So too
            // for a line that was refused in its place: what waits for it goes after it. A line
            // that could never be allowed is not looked at. An accepted one is, whoever wrote it.
            let later: bool = self
                .conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE (ms, c) >= (?1, ?2)) OR EXISTS(SELECT 1 FROM rejected WHERE ms IS NOT NULL AND (ms, c) >= (?1, ?2))")?
                .query_row(params![e.at.0 as i64, e.at.1], |r| r.get(0))?;
            self.apply(seq, own.lines as u64, &e, origin, tainted, true, &effect)?;
            self.conn
                .prepare_cached(
                    "INSERT INTO files(by, bytes, mtime, ctime, lines, chain, head, ms, c) VALUES(?1, 0, 0, 0, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(by) DO UPDATE SET lines = excluded.lines, chain = excluded.chain, head = excluded.head, ms = excluded.ms, c = excluded.c",
                )?
                .execute(params![e.by, own.lines + 1, own.chain + 1, e.id, e.at.0 as i64, e.at.1])?;
            self.hold_line(&e.by, serde_json::to_string(&line)?, later);
            Ok(e)
        })
    }

    /// The lines of a finished call go to the writers' files, one write per file, and the index
    /// learns what the files now look like.
    pub(crate) fn release_lines(&self, lines: Vec<(String, String)>) -> Result<()> {
        let mut writers: Vec<(String, Vec<String>)> = Vec::new();
        for (by, line) in lines {
            match writers.iter_mut().find(|w| w.0 == by) {
                Some(w) => w.1.push(line),
                None => writers.push((by, vec![line])),
            }
        }
        for (by, lines) in writers {
            let seen = self.store.append(&by, &lines)?;
            self.conn.prepare_cached("UPDATE files SET bytes = ?2, mtime = ?3, ctime = ?4 WHERE by = ?1")?.execute(params![by, seen.bytes as i64, seen.mtime, seen.ctime])?;
            let tail = self.tail(&by)?;
            if let Some(head) = tail.head {
                self.saw(&by, tail.chain as u64, &head)?;
            }
        }
        Ok(())
    }
}

/// The two rules that tie a line to the one before it in its file: it names it, and its clock
/// is later. `earlier` says whether an id is an earlier kept line of the same file.
fn follows(e: &Event, head: Option<&String>, earlier: impl Fn(&String) -> bool, last: Option<At>) -> std::result::Result<(), &'static str> {
    if e.prev.as_ref() != head {
        // naming an event that already has a successor, or none when the chain has begun
        let fork = e.prev.as_ref().is_none_or(earlier);
        return Err(if fork { "fork: a second event after the same one" } else { "does not follow the previous event" });
    }
    if last.is_some_and(|l| e.at <= l) {
        return Err("clock did not advance");
    }
    Ok(())
}

/// One line of a writer's file: is it an event this writer signed, the next link of its chain,
/// later than the one before?
/// Every line of every writer's file that pass 1 keeps, by the same checks a rebuild makes:
/// the writer named by the file, the event's signature, the stamp's signature over that
/// event, the chain, no line twice. For a reader that must know which lines verify before it
/// builds an index: a view choosing whose stamps to believe. Whether an event is allowed is
/// pass 2's, and not asked here.
pub(crate) fn kept_lines(store: &crate::store::Store) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    let mut ids: HashSet<String> = HashSet::new();
    for seen in store.logs()? {
        let bytes = std::fs::read(store.log_path(&seen.by))?;
        let bytes = &bytes[..bytes.len().min(seen.bytes as usize)];
        let (mut chain, mut last): (Vec<String>, Option<At>) = (Vec::new(), None);
        for piece in bytes.split(|b| *b == b'\n').filter(|p| !p.is_empty()) {
            if let Ok(line) = read_line(&seen.by, piece, &chain, &mut last, &mut ids) {
                chain.push(line.event.id.clone());
                out.push(line);
            }
        }
    }
    Ok(out)
}

fn read_line(by: &str, piece: &[u8], chain: &[String], last: &mut Option<At>, ids: &mut HashSet<String>) -> std::result::Result<Line, &'static str> {
    // a line ends with a line feed and nothing else
    if piece.last() == Some(&b'\r') {
        return Err("ends with a carriage return");
    }
    let text = std::str::from_utf8(piece).map_err(|_| "not UTF-8")?;
    let line: Line = serde_json::from_str(text).map_err(|_| "not an event line")?;
    if line.event.by != by {
        return Err("written by another writer than the file's");
    }
    line.event.verify()?;
    if line.stamp.as_ref().is_some_and(|s| !s.verify(&line.event.id)) {
        return Err("stamp signature");
    }
    follows(&line.event, chain.last(), |id| chain.contains(id), *last)?;
    if !ids.insert(line.event.id.clone()) {
        return Err("duplicate");
    }
    *last = Some(line.event.at);
    Ok(line)
}

/// Does a file's chain still hold what this node has seen of its writer?
fn went_backwards(seen: Option<&(u64, String)>, chain: &[String]) -> Option<String> {
    let (count, head) = seen?;
    if (chain.len() as u64) < *count {
        return Some(format!("it holds {} events where this node has seen {count}: it lost its last lines or is an older copy", chain.len()));
    }
    if count.checked_sub(1).and_then(|at| chain.get(at as usize)) != Some(head) {
        return Some(format!("its event number {count} is not the one this node has seen: it holds another history (a fork)"));
    }
    None
}
