//! Three views over the log, for a person to look at a swarm: the pulse (the swarm on one
//! screen), the map (spaces and agents), and the trace (one session, from its wake to its
//! close). Each is a function of the log as the index holds it, and gives JSON. Nothing here
//! writes: not to the log, not to a blob, not to the index on disk.
//!
//! A view is opened with `View::open`, which reads the swarm's folder and nothing of the
//! user's state folder. It believes the stamps of one node (`choose`): the one named, else the
//! founder, whose verified stamp is on the root event, else a guess from verified wake
//! records, which it says is a guess. Every other stamp counts as outside, as it would on any
//! node. `View::pulse`, `map` and `trace` carry the choice beside the view.
//!
//! Everything an agent or the outside wrote (bodies, tags, seeds, names of spaces, a trace's
//! reported part) is carried as JSON strings. Whatever shows them must show them as text.

use crate::agent::Agent;
use crate::event::{Body, Event, Origin, KERNEL_SPACE};
use crate::kernel::{Kernel, Op};
use crate::lens::{self, Digest};
use crate::wake::{Config, Trigger};
use crate::{store, Error, Result, NAME};
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// How much of a body a view carries. The rest is said by its size.
pub const TEXT_MAX: usize = 4096;
/// How much of one string of a trace a view carries.
const STEP_MAX: usize = 2048;

/// A swarm opened only to look at it.
pub struct View {
    pub k: Kernel,
    scratch: PathBuf,
    /// The node it believes, and how sure it is.
    pub choice: Choice,
}

impl View {
    /// Open the swarm in `folder` or above it, believing the stamps of `node`, or of the node
    /// that wrote its wakes when none is named. Reads the swarm's folder only.
    pub fn open(folder: &Path, node: Option<&str>) -> Result<View> {
        let Some(dir) = store::find(folder) else { return Err(Error::Bad(format!("no swarm in {} or above it", folder.display()))) };
        if let Some(node) = node.filter(|n| !crate::event::is_hash(n)) {
            return Err(Error::Bad(format!("\"{node}\" is not a node's identity")));
        }
        let root = store::root_of(&dir)?;
        let mut tag = [0u8; 8];
        getrandom::fill(&mut tag).map_err(|e| Error::Bad(e.to_string()))?;
        let scratch = std::env::temp_dir().join(format!("{NAME}-view-{}-{}", std::process::id(), tag.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        std::fs::create_dir_all(&scratch)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700))?;
        }
        let opened = store::Store::new(dir, &root, Some(scratch.clone()))
            .and_then(|store| choose(&store, &root, node))
            .and_then(|choice| Kernel::view(folder, scratch.clone(), choice.node.as_deref()).map(|k| (k, choice)));
        match opened {
            Ok((k, choice)) => Ok(View { k, scratch, choice }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&scratch);
                Err(e)
            }
        }
    }
}

impl View {
    /// The views, each with what this view believes of the node beside it. Stamps are said as
    /// known only when the node was not guessed.
    pub fn pulse(&self, recent: usize) -> Result<Value> {
        self.with_node(pulse_as(&self.k, recent, self.choice.trusted(), crate::kernel::wall_clock()))
    }
    pub fn map(&self) -> Result<Value> {
        self.with_node(map_as(&self.k, self.choice.trusted()))
    }
    pub fn trace(&self, wake: &str) -> Result<Value> {
        self.with_node(trace_as(&self.k, wake, self.choice.trusted()))
    }
    fn with_node(&self, view: Result<Value>) -> Result<Value> {
        let mut view = view?;
        view["node"] = self.choice.as_json(&self.k.node());
        Ok(view)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

/// Which node a view believes, and how sure it is of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The node, if the files or the person name one.
    pub node: Option<String>,
    /// `given` (with `--node`), `founder` (its verified stamp is on the root event), `wakes`
    /// (no verified founder: the node with the most verified wake records it stamped itself,
    /// a guess), or `none`.
    pub how: &'static str,
    /// Other nodes with verified wake records stamped by themselves: another node of the
    /// swarm, or a key that wrote wake records, which needs no grant.
    pub others: Vec<String>,
}

impl Choice {
    /// Not given, and either a guess or with another node beside it.
    pub fn in_doubt(&self) -> bool {
        self.how != "given" && (self.how == "wakes" || !self.others.is_empty())
    }
    /// Whether the stamps of the node believed may be said as known: never on a guess.
    pub fn trusted(&self) -> bool {
        self.how != "wakes"
    }
    fn as_json(&self, node: &str) -> Value {
        json!({ "id": node, "how": self.how, "in_doubt": self.in_doubt(), "others": self.others })
    }
}

/// Choose the node a view believes, from the lines of the swarm's files that verify: the
/// writer is the file's, the event's signature holds, the stamp's signature holds over that
/// event (`index::kept_lines`, the checks of a rebuild). A line that does not verify counts
/// for nothing.
///
/// The node `given` first. Then the founder: the node whose verified stamp is on the root
/// event. `Kernel::init` makes the root and stamps it before anything else exists; an agent
/// never writes a stamp it chose, and a key that writes a file of its own cannot put a stamp
/// on the root, which is the person's line. Only with no verified founder does a count
/// decide: the node with the most verified wake records it stamped itself, and that is a
/// guess, because a wake record needs no grant. Any other node with such records is named.
pub fn choose(store: &store::Store, root: &str, given: Option<&str>) -> Result<Choice> {
    let lines = crate::index::kept_lines(store)?;
    let founder = lines.iter().find(|l| l.event.id == root).and_then(|l| l.stamp.as_ref()).map(|s| s.node.clone());
    let mut count: BTreeMap<String, u64> = BTreeMap::new();
    for l in &lines {
        let self_stamped = l.stamp.as_ref().is_some_and(|s| s.node == l.event.by);
        let wake = l.event.space == KERNEL_SPACE && matches!(&l.event.body, Body::Text(b) if matches!(serde_json::from_str::<Op>(b), Ok(Op::Wake { .. })));
        if self_stamped && wake {
            *count.entry(l.event.by.clone()).or_default() += 1;
        }
    }
    let by_count = count.iter().max_by_key(|(by, n)| (**n, std::cmp::Reverse((*by).clone()))).map(|(by, _)| by.clone());
    let (node, how) = match (given, founder, by_count) {
        (Some(node), _, _) => (Some(node.to_string()), "given"),
        (None, Some(founder), _) => (Some(founder), "founder"),
        (None, None, Some(guess)) => (Some(guess), "wakes"),
        (None, None, None) => (None, "none"),
    };
    let others = count.into_keys().filter(|n| Some(n) != node.as_ref()).collect();
    Ok(Choice { node, how, others })
}

/// Whether the view knows where events came from: some event carries a stamp of the node it
/// believes. When none does (no node is named and the files name none), every event would
/// count as outside and tainted, which says something false about a person's own swarm. The
/// views then say "not known" instead.
pub fn stamps_known(k: &Kernel) -> bool {
    k.conn.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE stamped)", [], |r| r.get(0)).unwrap_or(false)
}

/// Where an event came from, as a view says it.
fn origin_of(known: bool, origin: &str, tainted: bool) -> (Value, Value) {
    if known {
        (json!(origin), json!(tainted))
    } else {
        (json!("unknown"), Value::Null)
    }
}

/// Short names for keys and spaces, made from the log: what a key is (person, node, agent and
/// its body) and the start of its identity. A name a person gave a key on a node is in that
/// node's state folder, which a view does not read.
pub struct Names {
    /// Whether stamps say where events came from (`stamps_known`).
    pub known: bool,
    keys: HashMap<String, (String, String)>,
    spaces: HashMap<String, String>,
    /// An agent's record, by which a wake names it, to its key.
    records: HashMap<String, String>,
}

impl Kernel {
    /// Who wrote a post, in which space, and its first words on one line: for the screen of this
    /// node. None when there is no such post, when no person's key is here, and when one of them may
    /// not read it: the space it is in, and for a post kept as a file that file too, which a post
    /// nobody checked opens to no one (`fetchable`).
    pub(crate) fn first_words(&self, id: &str, max: usize) -> Result<Option<(String, String, String)>> {
        let Some(event) = self.strings("SELECT event FROM events WHERE id = ?1", &[id])?.pop() else { return Ok(None) };
        let event: Event = serde_json::from_str(&event)?;
        let mut people = 0;
        for (_, key) in self.store.keys()? {
            if self.is_person(&key)? {
                people += 1;
                let file = match &event.body {
                    Body::Text(_) => true,
                    Body::Blob(b) => self.fetchable(&key, &b.blob)?,
                };
                if !file || !self.can_read(&key, &event.space)? {
                    return Ok(None);
                }
            }
        }
        if people == 0 {
            return Ok(None);
        }
        let text = match &event.body {
            Body::Text(text) => text.clone(),
            Body::Blob(b) => match self.store.get(&b.blob)? {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => return Ok(None),
            },
        };
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let words = if line.chars().count() > max { format!("{}…", line.chars().take(max).collect::<String>()) } else { line };
        let names = Names::of(self, true)?;
        let agent = self.store.agent_keys()?.into_iter().find(|(_, key)| *key == event.by).map(|(name, _)| name);
        Ok(Some((agent.unwrap_or_else(|| names.key(&event.by)), names.space(&event.space), words)))
    }
}

impl Names {
    /// Every space known to this view as `(id, name)`.
    pub fn all_spaces(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self.spaces.iter().map(|(id, name)| (id.clone(), name.clone())).collect();
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    }

    pub fn of(k: &Kernel, trusted: bool) -> Result<Names> {
        k.tx(|| {
            let mut keys = HashMap::new();
            let node = k.node();
            keys.insert(node.clone(), ("node".to_string(), format!("node {}", &node[..8])));
            for key in k.strings("SELECT DISTINCT key FROM persons", &[])? {
                let short = format!("person {}", &key[..8]);
                keys.insert(key, ("person".to_string(), short));
            }
            let mut records = HashMap::new();
            // undone agents too: what they did is still in the log, and still theirs
            let mut q = k.conn.prepare_cached(
                "SELECT a.id, a.key, a.body, a.label, a.script, e.origin, e.tainted
                   FROM agents a JOIN events e ON e.id = a.id
                  WHERE EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)
                  ORDER BY a.seq",
            )?;
            // record, key, body, label, script, origin, tainted
            type Row = (String, String, String, Option<String>, Option<String>, String, bool);
            let all: Vec<Row> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?.collect::<rusqlite::Result<_>>()?;
            for (id, key, body, label, script, origin, tainted) in all {
                if !keys.contains_key(&key) {
                    // a body's name is the spawner's choice, up to 64 characters: a name stays short
                    let body = if body.chars().count() > 16 { format!("{}…", body.chars().take(15).collect::<String>()) } else { body };
                    // step 6d: a script body is named as a script, by the start of its item's hash
                    let body = match script {
                        Some(item) => format!("script {}", &item[..item.len().min(8)]),
                        None => body,
                    };
                    // step 5b: a label comes after the short key, so two agents with one label differ
                    // and a label never stands where "person" or "node" would. A label chosen by a
                    // tainted or outside spawn record is visibly marked for people.
                    let dirty_label = origin == "outside" || tainted;
                    let name = match label {
                        Some(label) if dirty_label => format!("{body} {} ({label}) [tainted]", &key[..8]),
                        Some(label) => format!("{body} {} ({label})", &key[..8]),
                        None => format!("{body} {}", &key[..8]),
                    };
                    keys.insert(key.clone(), ("agent".to_string(), name));
                }
                records.entry(id).or_insert(key);
            }
            // step 4: what an adapter writes came from outside the log, and is not a tainted writer's
            for key in k.strings("SELECT DISTINCT key FROM adapters", &[])? {
                let short = format!("adapter {}", &key[..8]);
                keys.entry(key).or_insert(("adapter".to_string(), short));
            }
            let mut spaces = HashMap::new();
            spaces.insert(KERNEL_SPACE.to_string(), KERNEL_SPACE.to_string());
            let mut q = k.conn.prepare_cached("SELECT id, name FROM spaces")?;
            let rows: Vec<(String, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            spaces.extend(rows);
            Ok(Names { known: trusted && stamps_known(k), keys, spaces, records })
        })
    }

    pub fn key(&self, key: &str) -> String {
        self.keys.get(key).map(|k| k.1.clone()).unwrap_or_else(|| key.chars().take(8).collect())
    }

    pub fn kind(&self, key: &str) -> &str {
        self.keys.get(key).map_or("writer", |k| k.0.as_str())
    }

    pub fn space(&self, id: &str) -> String {
        self.spaces.get(id).cloned().unwrap_or_else(|| id.chars().take(8).collect())
    }

    fn as_json(&self) -> Value {
        let keys: Map<String, Value> = self.keys.iter().map(|(id, (kind, name))| (id.clone(), json!({ "kind": kind, "name": name }))).collect();
        let spaces: Map<String, Value> = self.spaces.iter().map(|(id, name)| (id.clone(), json!(name))).collect();
        json!({ "keys": keys, "spaces": spaces })
    }
}

fn cut(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// One event as a view shows it. The body is carried as text, cut at `TEXT_MAX`; a body in
/// the blob store is read from it when its bytes are text. A record of the kernel's is said in
/// a line of the kernel's own words beside it.
fn event_json(k: &Kernel, names: &Names, seq: i64, e: &Event, origin: Origin, tainted: bool, undone: Option<(String, String)>) -> Value {
    let (text, size, blob) = match &e.body {
        Body::Text(text) => (Some(text.clone()), text.len() as u64, None),
        Body::Blob(b) => match k.store.get(&b.blob) {
            Ok(Some(bytes)) => (String::from_utf8(bytes.clone()).ok(), bytes.len() as u64, Some(b.blob.clone())),
            _ => (None, 0, Some(b.blob.clone())),
        },
    };
    let (text, cut_off) = match text.as_deref() {
        Some(t) => {
            let (t, c) = cut(t, TEXT_MAX);
            (Some(t), c)
        }
        None => (None, false),
    };
    let record = (e.space == KERNEL_SPACE).then(|| record_line(names, e)).flatten();
    let mut v = json!({
        "seq": seq, "id": e.id, "by": e.by, "by_name": names.key(&e.by), "by_kind": names.kind(&e.by),
        "in": e.space, "in_name": names.space(&e.space), "at": e.at.0,
        "tags": e.tags, "refs": e.refs, "origin": origin_of(names.known, origin.as_str(), tainted).0, "tainted": origin_of(names.known, origin.as_str(), tainted).1,
        "size": size, "cut": cut_off,
    });
    if let Some(record) = record {
        v["record"] = json!(record);
    } else if let Some(text) = text {
        v["text"] = json!(text);
    }
    if let Some(blob) = blob {
        v["blob"] = json!(blob);
    }
    if let Some((by, id)) = undone {
        v["undone"] = json!({ "by": by, "by_name": names.key(&by), "record": id });
    }
    v
}

/// A record of the kernel's, in a line. Names come from the log; a seed or a name the writer
/// chose is not put in the line.
fn record_line(names: &Names, e: &Event) -> Option<Value> {
    let Body::Text(body) = &e.body else { return None };
    let op: Op = serde_json::from_str(body).ok()?;
    let (kind, line) = match op {
        Op::Root { format } => ("root", format!("started the swarm, format {format}")),
        Op::Person { key } => ("person", format!("named {} a person", names.key(&key))),
        Op::Space { rule, .. } => ("space", format!("made the {} space {}", rule.as_str(), names.space(&e.id))),
        Op::Grant { to, what, space, pass, .. } => {
            let on = space.map(|s| format!(" on {}", names.space(&s))).unwrap_or_default();
            ("grant", format!("granted {}{on} to {}{}", what.as_str(), names.key(&to), if pass { ", may pass it on" } else { "" }))
        }
        Op::Subscribe { filter, timer, repeat, .. } => {
            let mut parts = Vec::new();
            if filter.is_some() {
                parts.push("a filter".to_string());
            }
            if let Some(ms) = timer {
                parts.push(format!("a timer of {}", duration(ms)));
            }
            let again = if repeat == Some(true) { ", repeating" } else { "" };
            ("subscribe", format!("subscribed: {}{again}", parts.join(" and ")))
        }
        Op::Agent { key, body, .. } => ("agent", format!("spawned {} on body {body}", names.key(&key))),
        Op::Key { .. } => ("key", "answered its spawn: the agent exists".to_string()),
        Op::Lens { limit, .. } => ("lens", format!("set its lens, {limit} bytes")),
        Op::Wake { agent, .. } => ("wake", format!("woke {}", names.records.get(&agent).map(|key| names.key(key)).unwrap_or_else(|| agent.chars().take(8).collect()))),
        Op::Close { how, .. } => ("close", format!("closed a session: {}", how.as_str())),
        Op::Undo { of } => ("undo", format!("undid {}", &of[..of.len().min(12)])),
        Op::Unsubscribe { of } => ("unsubscribe", format!("stopped the subscription {}", &of[..of.len().min(12)])),
        Op::Budget { per_day } => ("budget", format!("set the day's budget to {per_day} tokens")),
        Op::NoCeiling {} => ("ceiling", "lifted the day's ceiling".to_string()),
        Op::Ceiling { per_day, reserve, .. } => ("ceiling", format!("set the day's ceiling to {}, keeping {} back", dollars(per_day), dollars(reserve))),
        Op::Adapter { key } => ("adapter", format!("named {} an adapter: what it writes came from outside", names.key(&key))),
        Op::Outbox { key, space, kinds } => ("outbox", format!("made {} an outbox, carried by {}, {} kinds", names.space(&space), names.key(&key), kinds.len())),
        Op::Hold { act, tier, .. } => ("hold", format!("held {}: {}", &act[..act.len().min(12)], tier.as_str())),
        Op::Answer { hold, say, .. } => ("answer", format!("answered {}: {}", &hold[..hold.len().min(12)], if say == crate::holds::Say::Yes { "yes" } else { "no" })),
        Op::Go { act, kind, inverse, .. } => ("go", format!("{} {kind} {}", if inverse { "takes back" } else { "released" }, &act[..act.len().min(12)])),
        Op::Promote { kind, tier, .. } => ("promote", format!("loosened {kind} to {}", tier.as_str())),
        Op::Kinds { kinds, .. } => (
            "kinds",
            format!("declared the outbox's kinds anew: {}", kinds.iter().map(|k| format!("{}={}{}", k.name, k.tier.as_str(), if k.inverse { "" } else { ",final" })).collect::<Vec<_>>().join(" ")),
        ),
        Op::Gate { space, check } => ("gate", format!("gated {} by the check {check}", names.space(&space))),
        Op::Admit { claim, gate, output, score } => {
            let scored = score.as_deref().map(|s| format!(" (score {s})")).unwrap_or_default();
            let printed = output.as_deref().map(|o| format!(", with output {}", &o[..o.len().min(12)])).unwrap_or_default();
            ("admit", format!("{} {}{scored}{printed}", if gate.is_some() { "admitted" } else { "signed off" }, &claim[..claim.len().min(12)]))
        }
        Op::Refuse { claim, why, output, .. } => {
            // step 6a: the reason, and how much the check printed; a person fetches the rest
            let printed = output.as_deref().map(|o| format!(", with output {}", &o[..o.len().min(12)])).unwrap_or_default();
            ("refuse", format!("refused {}: {}{printed}", &claim[..claim.len().min(12)], cut(&why, 200).0))
        }
        Op::Done { ok, .. } => ("done", if ok { "the adapter did it".to_string() } else { "the adapter failed".to_string() }),
    };
    Some(json!({ "op": kind, "line": line }))
}

/// Dollars from millionths, as a person reads them.
fn dollars(millionths: u64) -> String {
    format!("${}.{:02}", millionths / 1_000_000, (millionths % 1_000_000) / 10_000)
}

fn duration(ms: u64) -> String {
    match ms {
        ms if ms < 1000 => format!("{ms} ms"),
        ms if ms < 120_000 => format!("{} s", ms / 1000),
        ms if ms < 7_200_000 => format!("{} min", ms / 60_000),
        ms => format!("{} h", ms / 3_600_000),
    }
}

/// Events as the index holds them, with who undid each, by an SQL tail over `events e`.
fn events(k: &Kernel, names: &Names, tail: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Value>> {
    let sql = format!("SELECT e.seq, e.event, e.origin, e.tainted, u.by, u.id FROM events e LEFT JOIN undone u ON u.undid = e.id {tail}");
    let mut q = k.conn.prepare_cached(&sql)?;
    let mut rows = q.query(args)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let event: Event = serde_json::from_str(&r.get::<_, String>(1)?)?;
        let origin = Origin::parse(&r.get::<_, String>(2)?).unwrap_or(Origin::Outside);
        let undone = match (r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?) {
            (Some(by), Some(id)) => Some((by, id)),
            _ => None,
        };
        out.push(event_json(k, names, r.get(0)?, &event, origin, r.get(3)?, undone));
    }
    Ok(out)
}

fn session_json(k: &Kernel, names: &Names, n: usize, s: &crate::agent::Sat, agents: &HashMap<String, Agent>) -> Value {
    let agent = agents.get(&s.agent);
    let key = agent.map(|a| a.key.clone()).unwrap_or_default();
    let _ = k;
    json!({
        "n": n, "wake": s.wake, "agent": s.agent, "key": key, "name": names.key(&key),
        "body": agent.map(|a| a.body.clone()),
        "opened_at": s.opened_at, "closed_at": s.closed_at,
        "ms": s.closed_at.map(|c| c.saturating_sub(s.opened_at)),
        "how": s.how.map(|h| h.as_str()).unwrap_or("open"),
        "usage": s.usage, "trace": s.trace, "left": s.left, "empty": s.empty(), "says": s.says(),
    })
}

/// The swarm on one screen: sessions open and recently over, how each ended and what it used;
/// what each agent waits for, and whether nothing at all can happen; what needs a person's
/// eye; and the last events, newest first.
pub fn pulse(k: &Kernel, recent: usize) -> Result<Value> {
    pulse_as(k, recent, true, crate::kernel::wall_clock())
}

/// Step 6c: the pulse at a given moment, for a node or a test on a clock of its own.
pub fn pulse_at(k: &Kernel, recent: usize, now: u64) -> Result<Value> {
    pulse_as(k, recent, true, now)
}

fn pulse_as(k: &Kernel, recent: usize, trusted: bool, now: u64) -> Result<Value> {
    k.tx(|| {
    let names = Names::of(k, trusted)?;
    let agents: Vec<Agent> = k.agents()?;
    let by_record: HashMap<String, Agent> = agents.iter().map(|a| (a.id.clone(), a.clone())).collect();
    let sessions = k.sessions()?;
    let listed: Vec<Value> = sessions.iter().enumerate().rev().map(|(i, s)| session_json(k, &names, i + 1, s, &by_record)).collect();
    let config = Config::default();

    // who waits for what: each agent, by what the log says of it now
    let mut waits = Vec::new();
    for agent in &agents {
        let last = sessions.iter().rev().find(|s| s.agent == agent.id);
        let running = last.is_some_and(|s| s.how.is_none());
        let last_signal = last.and_then(|s| k.session_signal(s, &agent.key).ok());
        let needs_review = k.needs_review(&sessions, &agent.id, &agent.key).unwrap_or(false);
        let mut triggers = k.triggers_of(agent, &agent.key)?;
        if needs_review {
            k.keep_a_persons_news(&agent.id, &mut triggers)?;
        }
        let due: Vec<&Trigger> = triggers.iter().filter(|t| t.fired(now, &config)).collect();
        let timer = triggers.iter().filter_map(|t| t.at(&config)).filter(|at| *at > now).min();
        let state = if running {
            "running"
        } else if due.iter().any(|t| matches!(t, Trigger::Spawn)) {
            "not yet run"
        } else if !due.is_empty() {
            "due"
        } else {
            "waiting"
        };
        waits.push(json!({
            "agent": agent.id, "key": agent.key, "name": names.key(&agent.key), "label": agent.label, "body": agent.body,
            "last_signal": last_signal, "needs_review": needs_review,
            "state": state, "waits": k.waits_for(agent)?, "due": due.len(), "timer_at": timer,
            "sessions": sessions.iter().filter(|s| s.agent == agent.id).count(),
        }));
    }
    let stalled = k.stalled_among(|_| true)?.map(|all| all.into_iter().map(|(a, what)| json!({ "key": a.key, "name": names.key(&a.key), "waits": what })).collect::<Vec<_>>());

    // what needs a person's eye
    let mut eye = Vec::new();
    for (i, s) in sessions.iter().enumerate().rev() {
        let agent = by_record.get(&s.agent);
        let name = agent.map(|a| names.key(&a.key)).unwrap_or_default();
        let kind = match s.how.map(|h| h.as_str()) {
            Some("failed") => "failed",
            Some("capped") => "capped",
            Some("lost") => "lost",
            Some("ended") if s.empty() => "left nothing",
            _ => continue,
        };
        eye.push(json!({ "kind": kind, "session": i + 1, "wake": s.wake, "name": name, "says": s.says() }));
    }
    let mut q = k.conn.prepare_cached("SELECT by, SUM(tainted), SUM(origin = 'outside'), COUNT(*) FROM events GROUP BY by HAVING SUM(tainted) > 0 OR SUM(origin = 'outside') > 0 ORDER BY by")?;
    let tainted: Vec<(String, i64, i64, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
    for (by, tainted, outside, all) in tainted.into_iter().filter(|_| names.known).filter(|(by, ..)| names.kind(by) != "adapter") {
        eye.push(json!({ "kind": "tainted writer", "key": by, "name": names.key(&by), "tainted": tainted, "outside": outside, "events": all }));
    }
    for g in k.waiting_grants()?.into_iter().filter(|_| names.known) {
        let on = g.space.as_ref().map(|s| format!(" on {}", names.space(s))).unwrap_or_default();
        eye.push(json!({ "kind": "a grant waits for you", "key": g.by, "name": names.key(&g.by), "grant": g.id,
                         "why": format!("{}{on} to {}, asked for after reading outside content, gives nothing until a person gives it: {}", g.what.as_str(), names.key(&g.to), g.how()) }));
    }
    // step 6c: an agent stuck on a gate: a refusal no longer wakes it
    for agent in &agents {
        for (gate, refused) in k.stuck(&agent.key)? {
            eye.push(json!({ "kind": "stuck on a gate", "key": agent.key, "name": names.key(&agent.key), "gate": gate, "refused": refused,
                             "said": format!("its last {refused} claims at this gate were refused, and a refusal no longer wakes it: a line from a person does (`{} wake`)", crate::NAME) }));
        }
    }
    for undid in k.undone()? {
        let what = if undid.what == "spawn" { names.key(&by_record.get(&undid.of).map(|a| a.key.clone()).unwrap_or_default()) } else { undid.of.chars().take(12).collect() };
        eye.push(json!({ "kind": "undone", "what": undid.what, "of": undid.of, "of_name": what, "by": undid.by, "by_name": names.key(&undid.by), "record": undid.id, "at": undid.at_ms }));
    }
    let (rejected, lost, unknown) = (k.rejected()?, k.lost()?, k.not_understood()?);
    if !rejected.is_empty() {
        eye.push(json!({ "kind": "rejected lines", "count": rejected.len(), "lines": rejected.iter().take(20).map(|(by, n, why)| json!({ "by": by, "name": names.key(by), "line": n, "why": why })).collect::<Vec<_>>() }));
    }
    for (by, why) in lost {
        eye.push(json!({ "kind": "went backwards", "key": by, "name": names.key(&by), "why": why }));
    }
    for (by, n) in unknown {
        eye.push(json!({ "kind": "not understood", "key": by, "name": names.key(&by), "line": n }));
    }

    let last = events(k, &names, "ORDER BY e.seq DESC LIMIT ?1", &[&(recent as i64)])?;
    // what was written where others read: the swarm's exchanges, for a line of time
    let mut q = k.conn.prepare_cached(
        "SELECT e.id, e.by, e.space, e.ms, e.origin, e.tainted FROM events e
         WHERE e.space != ?1 AND e.space NOT IN (SELECT id FROM agents) ORDER BY e.seq DESC LIMIT 1000",
    )?;
    let said: Vec<Value> = q
        .query_map([KERNEL_SPACE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, by, space, ms, origin, tainted)| {
            let (origin, tainted) = origin_of(names.known, &origin, tainted);
            json!({ "id": id, "by": by, "in": space, "in_name": names.space(&space), "at": ms, "origin": origin, "tainted": tainted })
        })
        .collect();
    // step 4 / 0.2.1: the schedules that run (with last fire, close outcome, overdue/attention), and the day against its ceiling
    let schedules: Vec<Value> = k
        .schedules(config.timer_floor_ms)?
        .into_iter()
        .map(|s| {
            let overdue_ms = s.overdue_ms(now);
            let attention = s.attention(now);
            json!({
                "sub": s.sub,
                "key": s.by,
                "name": names.key(&s.by),
                "every": s.every,
                "filter": s.filter.is_some(),
                "next": s.next,
                "last_fired": s.last_fired,
                "last_how": s.last_how,
                "stopped": s.stopped,
                "overdue_ms": overdue_ms,
                "attention": attention,
            })
        })
        .collect();
    let today = k.day(now)?;
    let day = json!({
        "ceiling": today.ceiling.map(|c| json!({ "per_day": c.per_day, "reserve": c.reserve, "day_starts": c.day_starts })),
        "start": today.start, "spent": today.spent,
        "left": today.ceiling.map(|c| c.per_day.saturating_sub(today.spent)),
        // step 6d: sessions of script bodies, counted apart from tokens
        "scripts": json!({ "opened": k.scripts_today(now)?, "per_day": crate::agent::SCRIPT_SESSIONS_MAX }),
        // step 6c: the budget in tokens, what was used of it, and the one line a person needs
        "budget": match k.budget()? {
            Some(per_day) => {
                let usage = k.usage_today(now)?;
                let used = usage.charged(k.budget_basis);
                let reached = used >= per_day;
                json!({ "per_day": per_day, "used": used, "reached": reached, "basis": k.budget_basis, "closed_usage": usage,
                        "said": reached.then(|| format!("the day's budget of {per_day} tokens is spent: only a session a person causes opens. To raise it: `{} budget <tokens>/day`", crate::NAME)) })
            }
            None => Value::Null,
        },
    });
    let count = |sql: &str| -> Result<i64> { Ok(k.conn.query_row(sql, [], |r| r.get(0))?) };
    let last_at: Option<i64> = k.conn.query_row("SELECT MAX(ms) FROM events", [], |r| r.get(0))?;
    Ok(json!({
        "swarm": {
            "root": k.root(), "node": k.node(), "format": k.format()?,
            "events": count("SELECT COUNT(*) FROM events")?, "writers": count("SELECT COUNT(*) FROM files")?,
            "agents": agents.len(), "sessions": sessions.len(),
            "open": sessions.iter().filter(|s| s.how.is_none()).count(),
            "last_at": last_at, "now": now, "stamps_known": names.known,
        },
        "sessions": listed,
        "waits": waits,
        "stalled": stalled,
        "eye": eye,
        "recent": last,
        "said": said,
        "schedules": schedules,
        "day": day,
        "names": names.as_json(),
    }))
    })
}

/// A space as the index holds it: id, name, rule, owner, events, time of the last.
type SpaceRow = (String, String, String, Option<String>, i64, Option<i64>);

/// Spaces and agents: who may read and write where, who spawned whom, where each agent last
/// wrote, how much is in each space.
pub fn map(k: &Kernel) -> Result<Value> {
    map_as(k, true)
}

fn map_as(k: &Kernel, trusted: bool) -> Result<Value> {
    k.tx(|| {
    let names = Names::of(k, trusted)?;
    let agents = k.agents()?;
    let journals: HashMap<String, String> = agents.iter().map(|a| (a.id.clone(), a.key.clone())).collect();
    let mut q = k.conn.prepare_cached(&format!("SELECT holder, what, space, pass, giver FROM grants WHERE {} ORDER BY seq", crate::index::HOLDS))?;
    let grants: Vec<(String, String, Option<String>, bool, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?;
    let undone: Vec<String> = k.strings("SELECT undid FROM undone", &[])?;

    let mut spaces = Vec::new();
    let mut q = k.conn.prepare_cached(
        "SELECT s.id, s.name, s.rule, s.owner, (SELECT COUNT(*) FROM events e WHERE e.space = s.id), (SELECT MAX(e.ms) FROM events e WHERE e.space = s.id)
         FROM spaces s ORDER BY (SELECT MIN(seq) FROM events e WHERE e.id = s.id)",
    )?;
    let rows: Vec<SpaceRow> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<rusqlite::Result<_>>()?;
    for (id, name, rule, owner, count, last) in rows {
        let mut q = k.conn.prepare_cached("SELECT by, COUNT(*), MAX(ms) FROM events WHERE space = ?1 GROUP BY by ORDER BY MAX(seq) DESC")?;
        let writers: Vec<Value> = q
            .query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(by, n, ms)| json!({ "key": by, "name": names.key(&by), "events": n, "last_at": ms }))
            .collect();
        let hold = |what: &str| -> Vec<Value> {
            let mut keys: Vec<String> = grants.iter().filter(|g| g.1 == what && g.2.as_deref() == Some(id.as_str())).map(|g| g.0.clone()).collect();
            keys.dedup();
            keys.iter().map(|key| json!({ "key": key, "name": names.key(key) })).collect()
        };
        spaces.push(json!({
            "id": id, "name": name, "rule": rule, "owner": owner, "events": count, "last_at": last,
            "journal_of": journals.get(&id).map(|key| json!({ "key": key, "name": names.key(key) })),
            "readers": hold("read"), "writers_granted": hold("write"), "writers": writers,
        }));
    }

    let mut out_agents = Vec::new();
    for a in &agents {
        let last: Option<(String, String, i64)> = k
            .conn
            .prepare_cached("SELECT id, space, ms FROM events WHERE by = ?1 AND space != ?2 ORDER BY seq DESC LIMIT 1")?
            .query_row(params![a.key, KERNEL_SPACE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .ok();
        let (seed, seed_origin, seed_tainted): (String, String, bool) = k.conn.query_row(
            "SELECT a.seed, e.origin, e.tainted FROM agents a JOIN events e ON e.id = a.id WHERE a.id = ?1",
            [&a.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let (seed, seed_cut) = cut(&seed, TEXT_MAX);
        let holds: Vec<Value> = grants
            .iter()
            .filter(|g| g.0 == a.key)
            .map(|g| json!({ "what": g.1, "space": g.2, "space_name": g.2.as_deref().map(|s| names.space(s)), "pass": g.3 }))
            .collect();
        out_agents.push(json!({
            "id": a.id, "key": a.key, "name": names.key(&a.key), "label": a.label, "body": a.body,
            "spawned_by": a.by, "spawned_by_name": names.key(&a.by), "spawned_by_kind": names.kind(&a.by),
            "seed": seed, "seed_cut": seed_cut, "seed_origin": origin_of(names.known, &seed_origin, seed_tainted).0, "seed_tainted": origin_of(names.known, &seed_origin, seed_tainted).1,
            "grants": holds,
            "last_write": last.map(|(id, space, ms)| json!({ "id": id, "in": space, "in_name": names.space(&space), "at": ms })),
            "events": k.conn.query_row("SELECT COUNT(*) FROM events WHERE by = ?1", [&a.key], |r| r.get::<_, i64>(0))?,
        }));
    }
    let persons: Vec<Value> = k.strings("SELECT key FROM persons GROUP BY key ORDER BY MIN(seq)", &[])?.into_iter().map(|key| json!({ "key": key, "name": names.key(&key) })).collect();
    let spawns: Vec<Value> = agents.iter().map(|a| json!({ "from": a.by, "to": a.key })).collect();
    Ok(json!({
        "node": k.node(), "persons": persons, "spaces": spaces, "agents": out_agents, "spawns": spawns,
        "undone_spawns": undone.iter().filter(|id| k.conn.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)", [id.as_str()], |r| r.get::<_, bool>(0)).unwrap_or(false)).collect::<Vec<_>>(),
        "names": names.as_json(),
    }))
    })
}

/// A stored trace in its two parts, `observed` and `reported`. A trace written before the two
/// were split is sorted by the same rule: what the kernel saw (the hosts asked for, the
/// permissions asked and answered, which entry ran) apart from what the harness said.
pub fn split_trace(trace: &Value) -> (Value, Value, bool) {
    if trace.get("observed").is_some() || trace.get("reported").is_some() {
        return (trace.get("observed").cloned().unwrap_or(Value::Null), trace.get("reported").cloned().unwrap_or(Value::Null), true);
    }
    let pick = |names: &[&str]| -> Value { Value::Object(names.iter().filter_map(|n| trace.get(*n).map(|v| (n.to_string(), v.clone()))).collect()) };
    let mut observed = pick(&["egress", "permissions", "permissions_dropped"]);
    if let Some(body) = trace.get("harness") {
        observed["body"] = body.clone();
    }
    (observed, pick(&["model", "stop", "announced", "updates", "dropped"]), false)
}

fn short(v: &Value, max: usize) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::String(s) => {
            let (s, c) = cut(s, max);
            if c {
                json!(format!("{s}…"))
            } else {
                json!(s)
            }
        }
        other => {
            let text = other.to_string();
            let (s, c) = cut(&text, max);
            json!(if c { format!("{s}…") } else { s })
        }
    }
}

/// Text a harness put in an update's content, of any of the shapes ACP gives.
fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(content_text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n"),
        Value::Object(o) => {
            if let Some(t) = o.get("text").and_then(Value::as_str) {
                return t.to_string();
            }
            if let Some(c) = o.get("content") {
                return content_text(c);
            }
            if let Some(t) = o.get("newText").and_then(Value::as_str) {
                return format!("{}\n{t}", o.get("path").and_then(Value::as_str).unwrap_or(""));
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// The harness's updates folded into steps, in the order it sent them: a tool call with its
/// later updates joined to it, a message, a thought, a plan. Everything here is the harness's
/// own account.
pub fn steps(updates: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut calls: HashMap<String, usize> = HashMap::new();
    for u in updates {
        let kind = u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("other");
        match kind {
            "tool_call" | "tool_call_update" => {
                let id = u.get("toolCallId").and_then(Value::as_str).unwrap_or("").to_string();
                let at = match calls.get(&id) {
                    Some(at) if !id.is_empty() => *at,
                    _ => {
                        out.push(json!({ "kind": "tool", "id": id, "updates": 0 }));
                        calls.insert(id.clone(), out.len() - 1);
                        out.len() - 1
                    }
                };
                let step = &mut out[at];
                step["updates"] = json!(step["updates"].as_u64().unwrap_or(0) + 1);
                let tool = u.pointer("/_meta/claudeCode/toolName").or_else(|| u.get("name")).and_then(Value::as_str);
                if let Some(tool) = tool {
                    step["tool"] = json!(tool);
                    step["kernel"] = json!(tool.contains(&format!("{NAME}__")) || tool.contains(&format!("{NAME}.")) || tool.starts_with(&format!("mcp__{NAME}")));
                }
                for (from, to) in [("title", "title"), ("kind", "tool_kind"), ("status", "status")] {
                    if let Some(v) = u.get(from).filter(|v| !v.is_null()) {
                        step[to] = short(v, 400);
                    }
                }
                if let Some(input) = u.get("rawInput").filter(|v| v.as_object().is_none_or(|o| !o.is_empty())) {
                    step["input"] = short(input, STEP_MAX);
                }
                if let Some(output) = u.get("rawOutput").filter(|v| !v.is_null()) {
                    step["output"] = short(output, STEP_MAX);
                } else if let Some(content) = u.get("content") {
                    let text = content_text(content);
                    if !text.is_empty() {
                        step["output"] = short(&json!(text), STEP_MAX);
                    }
                }
            }
            "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk" => {
                let text = u.get("content").map(content_text).unwrap_or_default();
                let kind = match kind {
                    "agent_message_chunk" => "says",
                    "agent_thought_chunk" => "thinks",
                    _ => "prompt",
                };
                // pieces of the same text are joined, as the trace already does
                match out.last_mut() {
                    Some(last) if last["kind"] == kind => {
                        let joined = format!("{}{text}", last["text"].as_str().unwrap_or(""));
                        last["text"] = short(&json!(joined), STEP_MAX * 2);
                    }
                    _ => out.push(json!({ "kind": kind, "text": short(&json!(text), STEP_MAX * 2) })),
                }
            }
            "plan" => out.push(json!({ "kind": "plan", "text": short(u.get("entries").unwrap_or(&Value::Null), STEP_MAX) })),
            other => out.push(json!({ "kind": "other", "update": other, "text": short(u, 400) })),
        }
    }
    out
}

/// One session, from its wake to its close: why it woke, the digest it was handed, what its
/// key wrote while it ran, and its stored trace, kept in its two parts. `wake` is the id of
/// the wake record, or the start of it.
pub fn trace(k: &Kernel, wake: &str) -> Result<Value> {
    trace_as(k, wake, true)
}

fn trace_as(k: &Kernel, wake: &str, trusted: bool) -> Result<Value> {
    k.tx(|| {
    let names = Names::of(k, trusted)?;
    let sessions = k.sessions()?;
    let found: Vec<(usize, &crate::agent::Sat)> = sessions.iter().enumerate().filter(|(_, s)| !wake.is_empty() && s.wake.starts_with(wake)).collect();
    let (i, s) = match found.as_slice() {
        [one] => *one,
        [] => return Err(Error::Bad(format!("no session of node {} has a wake by \"{wake}\"", &k.node()[..8]))),
        _ => return Err(Error::Bad(format!("several sessions have a wake that starts with \"{wake}\""))),
    };
    let agents: HashMap<String, Agent> = k.agents()?.into_iter().map(|a| (a.id.clone(), a)).collect();
    // an undone agent's sessions are still sessions: its record is looked up by itself
    let key: String = k.conn.query_row("SELECT key FROM agents WHERE id = ?1", [&s.agent], |r| r.get(0)).unwrap_or_default();
    let head = session_json(k, &names, i + 1, s, &agents);

    let (wake_seq, wake_event): (i64, String) = k.conn.query_row("SELECT seq, event FROM events WHERE id = ?1", [&s.wake], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let wake_event: Event = serde_json::from_str(&wake_event)?;
    let close: Option<(i64, String)> = k
        .conn
        .query_row("SELECT c.seq, c.id FROM closes c WHERE c.wake = ?1 AND c.by = ?2 ORDER BY c.seq LIMIT 1", params![s.wake, k.node()], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok();

    // why it woke: the wake's refs, past the agent's record and the digest
    let digest_hash = match serde_json::from_str::<Op>(match &wake_event.body {
        Body::Text(t) => t,
        Body::Blob(_) => "",
    }) {
        Ok(Op::Wake { digest, .. }) => digest,
        _ => String::new(),
    };
    let mut why = Vec::new();
    for r in wake_event.refs.iter().filter(|r| **r != s.agent && **r != digest_hash) {
        let row: Option<(i64, String, String, bool)> = k.conn.query_row("SELECT seq, event, origin, tainted FROM events WHERE id = ?1", [r], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).ok();
        match row {
            Some((seq, event, origin, tainted)) => {
                let event: Event = serde_json::from_str(&event)?;
                let kind = if k.conn.query_row("SELECT EXISTS(SELECT 1 FROM subs WHERE id = ?1)", [r], |r| r.get::<_, bool>(0))? { "subscription" } else { "event" };
                let mut v = event_json(k, &names, seq, &event, Origin::parse(&origin).unwrap_or(Origin::Outside), tainted, None);
                v["why"] = json!(kind);
                why.push(v);
            }
            None => why.push(json!({ "id": r, "why": "not in the log" })),
        }
    }

    // the digest it was handed, as stored, and as the text a harness reads
    let digest = match k.store.get(&digest_hash) {
        Ok(Some(bytes)) => match serde_json::from_slice::<Digest>(&bytes) {
            Ok(d) => json!({
                "hash": digest_hash, "size": bytes.len(), "text": d.render(),
                "why": d.why, "pinned": d.pinned.len(), "items": d.items.len(), "handles": d.data.len(),
                "left_out": d.left_out, "mentions_left_out": d.mentions_left_out,
                "tainted": d.tainted,
            }),
            Err(e) => json!({ "hash": digest_hash, "size": bytes.len(), "error": format!("not a digest this build reads: {e}") }),
        },
        _ => json!({ "hash": digest_hash, "unavailable": true }),
    };

    // what its key wrote while it ran: the node wrote the wake and the close, so the index
    // keeps the three in the node's order
    let wrote = match &close {
        Some((close_seq, _)) => events(k, &names, "WHERE e.by = ?1 AND e.seq > ?2 AND e.seq < ?3 ORDER BY e.seq", &[&key, &wake_seq, close_seq])?,
        None => events(k, &names, "WHERE e.by = ?1 AND e.seq > ?2 ORDER BY e.seq", &[&key, &wake_seq])?,
    };

    let stored = match &s.trace {
        Some(hash) => match k.trace(hash) {
            Ok(Some(t)) => {
                let (observed, reported, split) = split_trace(&t);
                let updates: Vec<Value> = reported.get("updates").and_then(Value::as_array).cloned().unwrap_or_default();
                let mut reported_head = reported.clone();
                if let Some(o) = reported_head.as_object_mut() {
                    o.remove("updates");
                }
                json!({ "hash": hash, "split": split, "observed": observed, "reported": reported_head, "steps": steps(&updates) })
            }
            Ok(None) => json!({ "hash": hash, "unavailable": true }),
            Err(e) => json!({ "hash": hash, "error": e.to_string() }),
        },
        None => Value::Null,
    };
    Ok(json!({
        "session": head,
        "agent": { "record": s.agent, "key": key, "name": names.key(&key), "body": agents.get(&s.agent).map(|a| a.body.clone()) },
        "wake": { "id": s.wake, "seq": wake_seq, "at": wake_event.at.0, "why": why },
        "digest": digest,
        "wrote": wrote,
        "close": close.map(|(seq, id)| json!({ "id": id, "seq": seq, "at": s.closed_at, "how": s.how.map(|h| h.as_str()), "usage": s.usage })),
        "trace": stored,
        "names": names.as_json(),
        "mention": lens::mention(&key),
    }))
    })
}
