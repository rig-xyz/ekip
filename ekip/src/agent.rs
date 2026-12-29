//! Agents as the kernel knows them: creating one, its lens, what should wake it, the digest it
//! is handed, and the two records a node writes around a session.
//!
//! Nothing here runs anything or keeps time. The node (`node.rs`) decides when; these are the
//! reads and writes on the log it decides with.

use crate::event::{Body, Identity, Origin, KERNEL_SPACE};
use crate::kernel::{read_found, Cursor, Filter, Found, Kernel, Op, Session, What, INLINE_MAX};
use crate::lens::{self, Candidate, Caps, Digest, Handle, Large, Lens, Reach, Shown, Why};
use crate::wake::Trigger;
use crate::{bad, Refusal, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A wake names at most this many of the events that caused it. The digest has them all.
pub const TRIGGERS_NAMED: usize = 64;

/// How many new events one digest or one look for triggers reads at most. What is beyond stays
/// behind the cursor and is found the next time.
const NEWS_MAX: usize = 100_000;
/// The most of a session's last words that go to its spawner. The trace has the rest.
const LAST_WORDS_MAX: usize = 1500;

/// How a session was over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// The body ended by itself.
    Ended,
    /// The body could not be opened, or ended with an error.
    Failed,
    /// The node ended it: it ran past the cap on a session's length, or its key was named a
    /// person's while it ran.
    Capped,
    /// The node stopped while it ran. Its token died with the node.
    Lost,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            How::Ended => "ended",
            How::Failed => "failed",
            How::Capped => "capped",
            How::Lost => "lost",
        }
    }
}

/// A local name: of a key file, of a body.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Step 6h: a per-agent model override: short, printable ASCII, no whitespace or control bytes.
pub fn model_ok(model: &str) -> bool {
    !model.is_empty() && model.len() <= 128 && model.bytes().all(|b| b.is_ascii_graphic())
}

/// Step 6h: a per-agent reasoning effort override.
pub fn effort_ok(effort: &str) -> bool {
    matches!(effort, "low" | "medium" | "high" | "max")
}

/// Step 6d: how many sessions of script bodies a node opens in a day. A script has no model,
/// so it is not counted in tokens; it is not unbounded either. Past it, only a session a person
/// caused opens a script.
pub const SCRIPT_SESSIONS_MAX: u64 = 2_000;

/// Step 6d: how many events one session of a script body may write, its journal included.
/// Past it, its emit is refused until its next session.
pub const SCRIPT_EMITS_MAX: usize = 100;

/// Step 6c: how many refusals in a row, of one agent's claims at one gate, wake it. Past that
/// it is stuck there: refusals are listed, and wake it no more until a person's line or an
/// admission. Seen on real models: a broken check woke a builder eleven times in nine minutes.
pub const STUCK_AFTER: u64 = 3;

/// Step 6c: what a session that reported no tokens counts against the day's budget: a lost
/// session, or a harness that says nothing, counts something and not nothing.
pub const UNREPORTED_TOKENS: u64 = 100_000;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Step 6c: the tokens a session used, by what its harness reported when it closed: its own
/// total, else the sum of its context at each step, else `UNREPORTED_TOKENS`. Trusted as given.
pub fn tokens_of(usage: &BTreeMap<String, u64>) -> u64 {
    reported_tokens(usage).unwrap_or(UNREPORTED_TOKENS)
}

/// What a session's harness actually reported, with no flat charge for silence: `None` when it
/// reported nothing. `tokens_of` is this, or `UNREPORTED_TOKENS`; a display that wants to tell a
/// count from the budget's stand-in asks this one.
pub fn reported_tokens(usage: &BTreeMap<String, u64>) -> Option<u64> {
    usage.get("reported_tokens").or_else(|| usage.get("context_sum")).copied().filter(|n| *n > 0)
}

/// Step 5b: the longest label, in bytes.
pub const LABEL_MAX: usize = 32;
pub const LABEL_RULE: &str = "a label is 1 to 32 bytes of lowercase letters, digits and -";

/// Step 5b: a label on an agent: a name for reading, chosen by whoever creates it, shown beside
/// its key and never in place of it. Narrow, so that it cannot start a line, quote, or say much.
pub fn label_ok(label: &str) -> bool {
    !label.is_empty() && label.len() <= LABEL_MAX && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A grant a spawner passes on to the agent it creates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Give {
    pub what: What,
    pub space: Option<String>,
    pub pass: bool,
    /// On a spawn grant: the bodies it is limited to.
    pub bodies: Option<Vec<String>>,
    /// Step 6d: on a spawn grant: its holder may make script bodies.
    pub scripts: bool,
}

impl Give {
    pub fn new(what: What, space: Option<&str>, pass: bool) -> Give {
        Give { what, space: space.map(String::from), pass, bodies: None, scripts: false }
    }
}

/// An agent: the id of its record, which is also its journal, and what the record says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Agent {
    pub id: String,
    pub key: String,
    pub body: String,
    /// Who created it.
    pub by: String,
    /// Step 5b: its label, if its record has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Step 6d: a script body: the item it runs; `body` names its interpreter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Step 6h: optional per-agent model override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Step 6h: optional per-agent reasoning effort override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Open by default, slice 3: its record says it runs sealed, and only sealed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
    /// Open by default, slice 3: what its record says of writing: `false`, no worktree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writes: Option<bool>,
}

/// What one look at an agent's triggers found: the triggers, how many events each subscription
/// with a count has seen, and which events those were.
/// The third part: each event that counted toward a subscription with a count, and whether a
/// subscription it counted toward has reached its count.
type Seen = (Vec<Trigger>, BTreeMap<String, u64>, HashMap<String, bool>);

/// What `mention_reach` says of one mentioned identity: a word (`yes`, `no`, `not yet`,
/// `counts`, `passed`, `person`, `unknown`) and a sentence why. Not a record: it is said to the writer
/// and never stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MentionReach {
    pub to: String,
    pub wake: &'static str,
    /// A compact label for local views. The tool reply keeps its existing shape.
    #[serde(skip)]
    pub detail: Option<&'static str>,
    pub why: String,
}

/// Open by default, slice 3: what a spawn may narrow. Nothing here opens anything: `sealed`
/// runs the agent sealed only; `writes: Some(false)` gives it no worktree. Whether the body
/// allows it is the node's to check (`tools`); the log keeps the rule that a sealed agent's
/// children are sealed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Narrow {
    pub sealed: bool,
    pub writes: Option<bool>,
}

/// A session that did not take up its digest: by its body's own count it started no turn and
/// ran no tool, and its agent wrote nothing to the log between its wake and its close. A
/// harness that failed to sign in closes this way. Worked out from the wake and close records
/// at each wake; nothing about it is stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Untaken {
    /// The wake record of the session.
    pub wake: String,
    pub how: How,
    /// 0.2.4: the node stopped while it ran (`Kernel::was_cut_off`), so it may have worked: the
    /// latest events it wrote outside the kernel's space, oldest first.
    pub cut_off: Option<Vec<String>>,
}

/// Where in this node's own chain it began to take up cut-off work: a file of the state folder.
const RESUMES_FROM: &str = "resumes-from";
/// How many of its events a cut-off session is said to have written.
const CUT_OFF_POSTS: i64 = 20;

/// Bound the list of recent failures in the prompt independently of the digest cursor.
const UNTAKEN_MAX: usize = 8;

/// The body counted the session's turns and tool calls, and both are zero. A body that does
/// not count them (a script, a command) is taken as having done something.
pub(crate) fn did_nothing(usage: &BTreeMap<String, u64>) -> bool {
    usage.get("turns") == Some(&0) && usage.get("tool_calls") == Some(&0)
}

/// SQL predicate on `(w, s)` excluding wakes that closed `failed` with zero turns, zero tool
/// calls, and zero events written by the subscriber between wake and close (`Untaken` failure).
/// A transient harness/transport error closes this way and must not spend a one-shot subscription.
const NOT_UNTAKEN_FAILED: &str = "NOT EXISTS (
    SELECT 1 FROM closes c
    WHERE c.wake = w.id AND c.by = w.by
      AND c.seq = (SELECT MIN(c2.seq) FROM closes c2 WHERE c2.wake = w.id AND c2.by = w.by)
      AND c.how = 'failed'
      AND json_extract(c.usage, '$.turns') = 0
      AND json_extract(c.usage, '$.tool_calls') = 0
      AND NOT EXISTS (SELECT 1 FROM events ew WHERE ew.by = s.by AND ew.seq > w.seq AND ew.seq < c.seq)
)";

/// The tag on the record of a subscription its agent waits for before its first session.
pub const WAITS_FIRST: &str = "waits-first";

/// A subscription that can still wake its writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sub {
    pub id: String,
    /// Absent: a timer alone.
    pub filter: Option<Filter>,
    pub timer: Option<u64>,
    /// The wall milliseconds of the subscription's clock: a timer counts from here.
    pub at_ms: u64,
    /// From where the filter matches. Absent: from the agent's last wake.
    pub cursor: Option<Cursor>,
    /// Step 4: no wake spends it.
    pub repeat: bool,
    /// Step 4: the wall milliseconds of the last wake of this node that named it.
    pub last: Option<u64>,
    /// Step 5b: it fires once this many distinct events match its filter.
    pub count: Option<u64>,
}

impl Sub {
    /// What its timer counts from: its own clock, or the last wake that named it if later.
    pub fn armed(&self) -> u64 {
        self.last.map_or(self.at_ms, |last| last.max(self.at_ms))
    }
}

/// Grace margin past `next` before a repeating timer counts as overdue, avoiding transient
/// flicker across the node's idle poll interval and brief session-slot waits.
pub const OVERDUE_GRACE_MS: u64 = 5_000;

/// Step 4 / 0.2.1: a repeating subscription no wake spends (or a standing agent that stopped its
/// own repeating schedule and is now unarmed), with its last fire, close outcome, and
/// overdue/attention helpers derived purely from existing log records.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Schedule {
    pub sub: String,
    /// The key of its writer.
    pub by: String,
    /// Human-readable label of the agent holding this subscription, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub filter: Option<String>,
    pub every: Option<u64>,
    /// When its timer next runs out, with the node's floor under it.
    pub next: Option<u64>,
    /// Wall-clock milliseconds when this subscription last fired a wake on this node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fired: Option<u64>,
    /// How that last wake ended (`ended`, `failed`, `capped`, `lost`, or `open` while running).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_how: Option<String>,
    /// True when the standing agent stopped its own repeating schedule and now holds no live
    /// subscriptions (cleared if a person stops the schedule or undoes the agent).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// True when the node does not wake its agent again until a person does: its model refused,
    /// or too many wakes in a row failed before doing anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_review: bool,
}

impl Schedule {
    /// Milliseconds past due when this repeating timer should already have fired (after
    /// `OVERDUE_GRACE_MS` so healthy timers never flicker while waiting for the next node tick).
    pub fn overdue_ms(&self, now_ms: u64) -> Option<u64> {
        if self.stopped || self.needs_review || self.last_how.as_deref() == Some("open") {
            return None;
        }
        self.next.and_then(|n| now_ms.checked_sub(n).filter(|&d| d >= OVERDUE_GRACE_MS))
    }

    /// Short attention status when a standing subscription stopped itself, waits for a person, is
    /// overdue, or ended abnormally.
    pub fn attention(&self, now_ms: u64) -> Option<&'static str> {
        if self.stopped {
            return Some("stopped");
        }
        if self.needs_review {
            return Some("needs_review");
        }
        match self.last_how.as_deref() {
            Some("failed") => return Some("failed"),
            Some("lost") => return Some("lost"),
            Some("capped") => return Some("capped"),
            _ => {}
        }
        if self.overdue_ms(now_ms).is_some() {
            return Some("overdue");
        }
        None
    }
}

/// Step 4: the swarm's day, as a view shows it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Day {
    pub ceiling: Option<crate::meter::Ceiling>,
    /// When the day started, in wall milliseconds. Midnight UTC when there is no ceiling.
    pub start: u64,
    /// What sessions that are over spent since then, in millionths of a dollar, as the
    /// model proxy counted it.
    pub spent: u64,
}

/// A wake this node wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Woke {
    pub id: String,
    pub agent: String,
    pub digest: String,
    pub cursor: Cursor,
    /// How it was over, once it is.
    pub closed: Option<String>,
    /// When it was over, by the clock of its close record.
    pub closed_at: Option<u64>,
}

/// A session this node opened, as its wake and close records tell it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Sat {
    pub wake: String,
    /// The agent's record.
    pub agent: String,
    pub opened_at: u64,
    pub closed_at: Option<u64>,
    pub how: Option<How>,
    pub usage: BTreeMap<String, u64>,
    /// Step 4: what the model proxy counted.
    pub metered: BTreeMap<String, u64>,
    pub trace: Option<String>,
    /// What the agent wrote between the wake record and the close record.
    pub left: Left,
}

/// What a session left in the log, counted: nothing here reads what an event says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Left {
    /// Events in spaces others may read: not its journal, and not the kernel's records.
    pub events: u64,
    /// Entries in its own journal.
    pub journal: u64,
    /// Subscriptions: what it armed for its next wake.
    pub armed: u64,
}

impl Sat {
    /// It ended well and left nothing at all: no event, no journal entry, nothing armed. A
    /// harness that had nothing to do, and one whose model never ran, both end this way, and
    /// the close record says `ended` for either.
    pub fn empty(&self) -> bool {
        self.how == Some(How::Ended) && self.left == Left::default()
    }

    /// One line on what the session left. For one that left nothing, also what its harness
    /// reported about its model, which is the only thing here that tells a model that chose
    /// to do nothing from one that never read the prompt: and only when the harness reports.
    /// Nothing is guessed from what a harness wrote as text.
    pub fn says(&self) -> String {
        let count = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        if !self.empty() {
            let armed = if self.left.armed == 0 { "nothing armed".to_string() } else { count(self.left.armed, "subscription", "subscriptions") };
            return format!("left {}, {}, {armed}", count(self.left.events, "event", "events"), count(self.left.journal, "journal entry", "journal entries"));
        }
        let about = ["context_end", "context_sum", "reported_tokens", "reported_input", "reported_output"];
        let tokens = about.iter().filter_map(|name| self.usage.get(*name)).max().copied();
        let model = match (tokens, self.usage.get("context_window")) {
            (Some(tokens), _) if tokens > 0 => format!("Its harness reported {tokens} tokens: a model ran."),
            (Some(_), Some(window)) => format!("Its harness reported an empty context (0 of {window} tokens): by its own account no model read the prompt."),
            (Some(_), None) => "Its harness reported 0 tokens: by its own account no model read the prompt.".to_string(),
            (None, _) => "Its harness reported nothing about its model: whether one ran cannot be told.".to_string(),
        };
        format!("LEFT NOTHING: it ended well with no event, no journal entry, nothing armed. {model}")
    }
}

/// Something a person took back.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Undid {
    /// The undo record.
    pub id: String,
    /// What it names: an event, or an agent's record.
    pub of: String,
    /// `event` or `spawn`.
    pub what: &'static str,
    pub by: String,
    pub at_ms: u64,
}

/// What opening a wake gives the node to run a session with.
#[derive(Clone, Debug)]
pub struct Opened {
    /// The id of the wake record. It names the session.
    pub wake: String,
    pub digest: Digest,
    /// The digest as stored: the bytes whose hash the wake record carries.
    pub json: String,
    /// The sessions just before this one that did not take up their digest, oldest first:
    /// what they were shown is in this digest again. Not stored: it is for the body to say.
    pub untaken: Vec<Untaken>,
}

impl Session<'_> {
    /// Create an agent. In one call that happens whole or not at all: the caller writes the
    /// agent record; the new key answers it with a key record, which makes the agent and its
    /// journal, and takes the read and write grants on that journal; the caller passes on the
    /// grants it chose; and the new key records a lens, if one was given. The key is kept on
    /// this node, apart from the keys of people, under `name` or under `agent-` and the start
    /// of its identity. It is kept before the first record is written, so that a node which
    /// sees the record finds the key.
    ///
    /// Refused when the caller holds no spawn grant that covers the body, or passes on a grant
    /// it does not hold with the right to pass it on. The new agent is a peer: nothing here
    /// lets the caller read its journal or tell it anything after the seed. Its first wake is
    /// the node's to schedule.
    pub fn spawn(&self, name: Option<&str>, seed: &str, body: &str, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        self.spawn_labelled(name, None, seed, body, gives, lens)
    }

    /// Step 5b: the same, with a label on the record: in a swarm of format 3 only.
    pub fn spawn_labelled(&self, name: Option<&str>, label: Option<&str>, seed: &str, body: &str, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        self.spawn_inner(name, label, seed, body, None, None, None, Narrow::default(), gives, lens)
    }

    /// Step 6h: the same, with optional per-agent `model` and `effort` overrides (format 3 only).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_tuned(&self, name: Option<&str>, label: Option<&str>, seed: &str, body: &str, model: Option<&str>, effort: Option<&str>, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        self.spawn_inner(name, label, seed, body, None, model, effort, Narrow::default(), gives, lens)
    }

    /// Open by default, slice 3: the same, narrowed: sealed, or with no worktree. A caller
    /// that is an agent recorded sealed spawns sealed whatever it asks.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_narrowed(&self, name: Option<&str>, label: Option<&str>, seed: &str, body: &str, model: Option<&str>, effort: Option<&str>, narrow: Narrow, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        self.spawn_inner(name, label, seed, body, None, model, effort, narrow, gives, lens)
    }

    /// Step 6d: an agent whose body is a script: the stored item `item`, which the caller can
    /// fetch, run by the interpreter of that name that this node declares. Its spawn grant
    /// says scripts. What such a body may reach is fixed, with no option to widen it: see
    /// `node`. Refused when no interpreter is declared here: the feature is then off.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_script(&self, name: Option<&str>, label: Option<&str>, seed: &str, interpreter: &str, item: &str, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        self.spawn_script_narrowed(name, label, seed, interpreter, item, Narrow::default(), gives, lens)
    }

    /// Open by default, slice 3: a script body, narrowed as `spawn_narrowed` is.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_script_narrowed(&self, name: Option<&str>, label: Option<&str>, seed: &str, interpreter: &str, item: &str, narrow: Narrow, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        let k = self.k;
        let declared = crate::body::interpreters(&k.store)?;
        if declared.is_empty() {
            return bad("no interpreter is declared on this node, so no script body can be made: a person declares one with `ekip interpreter`");
        }
        if !declared.contains_key(interpreter) {
            return bad(format!("no interpreter named \"{interpreter}\" is declared on this node: the ones that are: {}", declared.keys().cloned().collect::<Vec<_>>().join(", ")));
        }
        if !crate::event::is_hash(item) || !k.tx(|| k.fetchable(&self.who.id(), item))? {
            return bad("a script is the hash of a stored item you can fetch");
        }
        if k.format()? < 3 {
            return bad("a script body is of format 3, and this swarm is of format 2");
        }
        self.spawn_inner(name, label, seed, interpreter, Some(item), None, None, narrow, gives, lens)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner(&self, name: Option<&str>, label: Option<&str>, seed: &str, body: &str, script: Option<&str>, model: Option<&str>, effort: Option<&str>, narrow: Narrow, gives: &[Give], lens: Option<&Lens>) -> Result<Agent> {
        let (k, me) = (self.k, self.who.id());
        if label.is_some_and(|l| !label_ok(l)) {
            return bad(format!("{LABEL_RULE}, as in ticket-10554"));
        }
        if model.is_some_and(|m| !model_ok(m)) {
            return bad("a model name must be 1 to 128 printable ASCII characters with no spaces");
        }
        if effort.is_some_and(|e| !effort_ok(e)) {
            return bad("effort must be one of: low, medium, high, max");
        }
        if (label.is_some() || model.is_some() || effort.is_some()) && k.format()? < 3 {
            return bad("label, model and effort are fields of format 3, and this swarm is of format 2");
        }
        if narrow != Narrow::default() && k.format()? < 3 {
            return bad("sealed and writes are fields of format 3, and this swarm is of format 2");
        }
        if !name_ok(body) {
            return bad("a body is named with letters, digits, dot, dash and underscore");
        }
        if seed.len() > INLINE_MAX {
            return bad(format!("a seed is at most {INLINE_MAX} bytes: write more as an event the agent can read, and name it in the seed"));
        }
        if lens.is_some_and(|l| !l.well_formed()) {
            return bad("the lens is not well formed");
        }
        let key = Identity::generate();
        let local = name.map(String::from).unwrap_or_else(|| format!("agent-{}", &key.id()[..16]));
        if !name_ok(&local) || k.store.has_any(&local) {
            return bad(format!("\"{local}\" cannot name the new agent's key: it is taken, or not a usable name"));
        }
        k.store.save_agent_key(&local, &key)?;
        let made = k.tx(|| {
            let wanted = [body.to_string()];
            let via = match script {
                // a script body: a spawn grant that says scripts, whatever bodies it names
                Some(_) => k.spawn_grant_for(&me, None, false, true)?,
                None => k.spawn_grant(&me, Some(&wanted), false)?,
            };
            let Some(via) = via else {
                // a spawn grant that does not allow scripts is not the same as none
                if script.is_some() && k.holds_any_spawn(&me)? {
                    return bad("your spawn grant does not allow scripts: a person, or a spawn grant that says scripts, gives that");
                }
                return Err(Refusal::NoSpawnGrant.into());
            };
            // a child is never more open than its parent: an agent recorded sealed, or a grant
            // that comes from one, spawns sealed
            let sealed = narrow.sealed || k.writer_sealed(&me, k.grant(&via)?.as_ref())?;
            if sealed && k.format()? < 3 {
                return bad("sealed is a field of format 3, and this swarm is of format 2");
            }
            let op = Op::Agent { key: key.id(), body: body.to_string(), seed: seed.to_string(), label: label.map(String::from), script: script.map(String::from), model: model.map(String::from), effort: effort.map(String::from), sealed: sealed.then_some(true), writes: narrow.writes };
            let rests_on = match script {
                Some(item) if k.format()? >= 4 => k.script_refs(&me, item)?.ok_or(Refusal::RefNotFetchable)?,
                _ => Vec::new(),
            };
            let record = self.record(Some(via), &op, &rests_on)?.id;
            // what the new key signs here was chosen by the caller: it carries the caller's taint
            let child = k.session(key.clone());
            if self.tainted() {
                child.taint();
            }
            let proof = child.record(Some(record.clone()), &Op::Key { agent: record.clone() }, &[])?.id;
            for what in [What::Read, What::Write] {
                child.record(Some(proof.clone()), &Op::Grant { to: key.id(), what, space: Some(record.clone()), pass: false, bodies: None, scripts: None, spaces: None }, std::slice::from_ref(&record))?;
            }
            // a sealed child: the parent's grants rest on its key record, so in the merged order
            // it has answered its sealed record before it holds anything to spawn with. Only
            // then, so a swarm that seals nothing writes its grants as before.
            let after = if sealed { vec![proof.clone()] } else { vec![] };
            for give in gives {
                self.give_after(&key.id(), give, &after)?;
            }
            if let Some(lens) = lens {
                child.set_lens(lens)?;
            }
            Ok(Agent { id: record, key: key.id(), body: body.to_string(), by: me.clone(), label: label.map(String::from), script: script.map(String::from), model: model.map(String::from), effort: effort.map(String::from), sealed, writes: narrow.writes })
        });
        if made.is_err() {
            let _ = k.store.remove_agent_key(&local);
        }
        made
    }

    /// Record the caller's lens. The latest one counts.
    /// A person wakes an agent now, on their own authority, with a line for it or with none.
    ///
    /// Nothing new is written for it: it is an event like any other, by the person, in a
    /// space the agent reads, that mentions the agent. The log shows who woke whom, and the
    /// agent is shown the line as a person's. What makes it a wake is the node's rule that a
    /// person who names an agent where it reads wakes it, armed or not (`Kernel::triggers`).
    ///
    /// The space is the one given, or the one space the agent reads and the caller may write
    /// when there is exactly one. Only a person calls this: an agent that wants another to
    /// wake writes where the other listens.
    pub fn wake(&self, agent: &str, line: Option<&str>, space: Option<&str>) -> Result<crate::Event> {
        let (k, me) = (self.k, self.who.id());
        let into = k.tx(|| {
            if k.person_record(&me)?.is_none() {
                return bad("only a person wakes an agent this way: an agent writes where the other listens");
            }
            let Some(agent) = k.agents()?.into_iter().find(|a| a.key == agent) else { return bad(format!("no agent has the identity {agent}")) };
            let reads: Vec<Reach> = k.reach(&agent.key)?.into_iter().filter(|r| r.read && r.id != agent.id).collect();
            let writes: HashSet<String> = k.reach(&me)?.into_iter().filter(|r| r.write).map(|r| r.id).collect();
            match space {
                Some(space) if !reads.iter().any(|r| r.id == space) => bad(format!("the agent does not read {space}: a wake written there would not reach it")),
                Some(space) => Ok(space.to_string()),
                None => {
                    let both: Vec<&Reach> = reads.iter().filter(|r| writes.contains(&r.id)).collect();
                    match both.as_slice() {
                        [one] => Ok(one.id.clone()),
                        [] => bad("the agent reads no space you can write: give it a read grant on one, and name that space"),
                        several => bad(format!("the agent reads several spaces you can write: say which ({})", several.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", "))),
                    }
                }
            }
        })?;
        self.emit(&into, line.filter(|line| !line.trim().is_empty()).unwrap_or(crate::prompt::WOKEN), &[], &[lens::mention(agent)], None, None)
    }

    pub fn set_lens(&self, lens: &Lens) -> Result<crate::Event> {
        if !lens.well_formed() {
            return bad("the lens is not well formed");
        }
        self.k.tx(|| self.record(None, &Op::Lens { filters: lens.filters.clone(), rank: lens.rank.clone(), limit: lens.limit, journal: lens.journal }, &[]))
    }
}

impl Kernel {
    /// Every agent, oldest first. An agent is an agent record that the key it names has
    /// answered with a key record, and whose key is not a person: whatever records exist, a
    /// person's key is never an agent. A key with several such records is the agent of the first.
    /// Slice 3: it is sealed when any such record of its key says so (`Kernel::sealed_key`).
    pub fn agents(&self) -> Result<Vec<Agent>> {
        self.agents_with("AND a.id NOT IN (SELECT undid FROM undone)")
    }

    /// The same, and those that were undone too: who started whom, whatever became of them.
    pub fn agents_ever(&self) -> Result<Vec<Agent>> {
        self.agents_with("")
    }

    fn agents_with(&self, only: &str) -> Result<Vec<Agent>> {
        self.tx(|| {
            let answered = "EXISTS (SELECT 1 FROM proofs p WHERE p.agent = {a}.id AND p.by = {a}.key)";
            let sql = format!(
                "SELECT a.id, a.key, a.body, a.by, a.label, a.script, a.model, a.effort,
                        EXISTS (SELECT 1 FROM agents c WHERE c.key = a.key AND c.sealed = 1 AND EXISTS (SELECT 1 FROM proofs q WHERE q.agent = c.id AND q.by = c.key)),
                        a.writes FROM agents a
                 WHERE {} AND a.key NOT IN (SELECT key FROM persons) {only}
                   AND a.seq = (SELECT MIN(b.seq) FROM agents b WHERE b.key = a.key AND {})
                 ORDER BY a.seq",
                answered.replace("{a}", "a"),
                answered.replace("{a}", "b")
            );
            let mut q = self.conn.prepare_cached(&sql)?;
            let rows = q.query_map([], |r| Ok(Agent { id: r.get(0)?, key: r.get(1)?, body: r.get(2)?, by: r.get(3)?, label: r.get(4)?, script: r.get(5)?, model: r.get(6)?, effort: r.get(7)?, sealed: r.get(8)?, writes: r.get(9)? }))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Agents that can wake on their own on this node: pending their first wake, currently in an
    /// open wake, or armed with at least one live subscription. Finished unarmed agents (and undone
    /// spawns) are excluded so ephemeral pods can recycle slots without changing the log format.
    /// So is an unarmed agent whose cut-off session is still to be taken up (0.2.4): a spawn may
    /// fill its place meanwhile, and the count then passes the limit by that many.
    /// Note: a person, spawner, or child can still mention an unarmed agent directly; `max_running`
    /// and the token budget remain the bounds on live concurrency and spend.
    pub fn active_agent_count(&self) -> Result<usize> {
        self.tx(|| {
            let answered = "EXISTS (SELECT 1 FROM proofs p WHERE p.agent = {a}.id AND p.by = {a}.key)";
            let sql = format!(
                "SELECT COUNT(*) FROM agents a
                 WHERE {} AND a.key NOT IN (SELECT key FROM persons) AND a.id NOT IN (SELECT undid FROM undone)
                   AND a.seq = (SELECT MIN(b.seq) FROM agents b WHERE b.key = a.key AND {})
                   AND (
                        NOT EXISTS (SELECT 1 FROM wakes w WHERE w.by = ?1 AND w.agent = a.id)
                     OR EXISTS (SELECT 1 FROM wakes w WHERE w.by = ?1 AND w.agent = a.id
                                AND NOT EXISTS (SELECT 1 FROM closes c WHERE c.wake = w.id AND c.by = w.by))
                     OR EXISTS (SELECT 1 FROM subs s WHERE s.by = a.key
                                AND NOT EXISTS (SELECT 1 FROM unsubs u WHERE u.of = s.id)
                                AND (s.repeat OR NOT EXISTS (SELECT 1 FROM refs r JOIN wakes w ON w.seq = r.seq WHERE r.ref = s.id AND w.by = ?1 AND {not_untaken})))
                   )",
                answered.replace("{a}", "a"),
                answered.replace("{a}", "b"),
                not_untaken = NOT_UNTAKEN_FAILED
            );
            let n: i64 = self.conn.prepare_cached(&sql)?.query_row(params![self.own], |r| r.get(0))?;
            Ok(n.max(0) as usize)
        })
    }

    /// Open by default, slice 3: is this key an agent recorded sealed? Then whatever it spawns
    /// is sealed too.
    pub fn is_sealed(&self, key: &str) -> Result<bool> {
        self.tx(|| self.sealed_key(key))
    }

    /// Whether a spawn by `holder` of `body` (a script when `script`) would be sealed whatever
    /// it asks: the holder is an agent recorded sealed, or the spawn grant it would use comes
    /// from one. The same grant `Session::spawn` picks.
    pub fn spawn_seals(&self, holder: &str, body: &str, script: bool) -> Result<bool> {
        self.tx(|| {
            let wanted = [body.to_string()];
            let via = if script { self.spawn_grant_for(holder, None, false, true)? } else { self.spawn_grant(holder, Some(&wanted), false)? };
            match via {
                Some(via) => self.writer_sealed(holder, self.grant(&via)?.as_ref()),
                None => self.sealed_key(holder),
            }
        })
    }

    /// The agent a key is, if it is one.
    pub fn agent_of(&self, key: &str) -> Result<Option<Agent>> {
        Ok(self.agents()?.into_iter().find(|a| a.key == key))
    }

    /// The key and label of an agent record, undone or not: for lines meant for a person, who
    /// knew the agent by them before it was undone.
    pub fn named_by_record(&self, id: &str) -> Result<Option<(String, Option<String>)>> {
        self.tx(|| Ok(self.conn.prepare_cached("SELECT key, label FROM agents WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?))
    }

    /// Is this key a person's?
    pub fn is_person(&self, key: &str) -> Result<bool> {
        self.tx(|| Ok(self.person_record(key)?.is_some()))
    }

    /// The lens a key last recorded, or the default one.
    pub fn lens_of(&self, key: &str) -> Result<Lens> {
        self.tx(|| {
            let text: Option<String> = self.conn.prepare_cached("SELECT lens FROM lenses WHERE by = ?1 ORDER BY seq DESC LIMIT 1")?.query_row([key], |r| r.get(0)).optional()?;
            Ok(match text {
                Some(text) => serde_json::from_str(&text)?,
                None => Lens::default(),
            })
        })
    }

    /// The subscriptions of a key that no wake of this node has spent, oldest first.
    /// A wake that failed before starting a turn, calling a tool, or writing any event
    /// (`Untaken` failure, e.g. a transient TLS/transport error) does not spend a one-shot
    /// subscription or advance its timer baseline.
    pub fn live_subs(&self, key: &str) -> Result<Vec<Sub>> {
        self.tx(|| {
            let sql = format!(
                "SELECT s.id, s.filter, s.timer, e.ms, s.cursor, s.repeat, s.count,
                        (SELECT MAX(we.ms) FROM refs r JOIN wakes w ON w.seq = r.seq JOIN events we ON we.seq = w.seq WHERE r.ref = s.id AND w.by = ?2 AND {NOT_UNTAKEN_FAILED})
                 FROM subs s JOIN events e ON e.id = s.id
                 WHERE s.by = ?1 AND NOT EXISTS (SELECT 1 FROM unsubs u WHERE u.of = s.id)
                   AND (s.repeat OR NOT EXISTS (SELECT 1 FROM refs r JOIN wakes w ON w.seq = r.seq WHERE r.ref = s.id AND w.by = ?2 AND {NOT_UNTAKEN_FAILED}))
                 ORDER BY e.seq"
            );
            let mut q = self.conn.prepare_cached(&sql)?;
            let mut rows = q.query(params![key, self.own])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push(Sub {
                    id: r.get(0)?,
                    filter: r.get::<_, Option<String>>(1)?.map(|f| serde_json::from_str(&f)).transpose()?,
                    timer: r.get::<_, Option<i64>>(2)?.map(|t| t as u64),
                    at_ms: r.get::<_, i64>(3)? as u64,
                    cursor: r.get::<_, Option<String>>(4)?.map(|c| c.parse()).transpose()?,
                    repeat: r.get(5)?,
                    count: r.get::<_, Option<i64>>(6)?.map(|n| n as u64),
                    last: r.get::<_, Option<i64>>(7)?.map(|t| t as u64),
                });
            }
            Ok(out)
        })
    }

    /// Did `agent_key` write any event between `wake_id` and its first close on this node?
    pub fn agent_wrote_during(&self, agent_key: &str, wake_id: &str) -> Result<bool> {
        self.tx(|| {
            Ok(self
                .conn
                .prepare_cached(
                    "SELECT EXISTS(
                         SELECT 1 FROM events e
                         WHERE e.by = ?1
                           AND e.seq > (SELECT w.seq FROM wakes w WHERE w.id = ?2 AND w.by = ?3)
                           AND e.seq < (SELECT MIN(c.seq) FROM closes c WHERE c.wake = ?2 AND c.by = ?3)
                     )",
                )?
                .query_row(params![agent_key, wake_id, self.own], |r| r.get(0))?)
        })
    }

    /// Step 4: who wrote a subscription, if it is one.
    pub fn sub_writer(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.prepare_cached("SELECT by FROM subs WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?)
    }

    /// Step 4: is a subscription stopped: by an unsubscribe, or, when it does not repeat, by a
    /// wake of this node that spent it?
    pub fn stopped(&self, id: &str) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM unsubs WHERE of = ?1)
                 OR EXISTS(SELECT 1 FROM subs s WHERE s.id = ?1 AND NOT s.repeat AND EXISTS (SELECT 1 FROM refs r JOIN wakes w ON w.seq = r.seq WHERE r.ref = s.id AND w.by = ?2 AND {NOT_UNTAKEN_FAILED}))"
        );
        Ok(self.conn.prepare_cached(&sql)?.query_row(params![id, self.own], |r| r.get(0))?)
    }

    /// Step 4 / 0.2.1: every repeating subscription held by a live (non-undone) agent or person,
    /// plus any live agent that stopped its own repeating schedule and now holds no live
    /// subscriptions (`stopped: true`). Built purely from existing `subs`, `unsubs`, `refs`,
    /// `wakes`, `closes`, and `agents` records.
    pub fn schedules(&self, floor_ms: u64) -> Result<Vec<Schedule>> {
        self.tx(|| {
            let live_agents: HashMap<String, String> = self.agents()?.into_iter().map(|a| (a.key, a.id)).collect();
            // read once, and only when some agent's last wake failed or was lost
            let mut sessions: Option<Vec<Sat>> = None;
            let by: Vec<String> = self.conn.prepare_cached("SELECT DISTINCT by FROM subs WHERE repeat ORDER BY by")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let mut wake_q = self.conn.prepare_cached(
                "SELECT we.ms, (SELECT c.how FROM closes c WHERE c.wake = w.id AND c.by = w.by ORDER BY c.seq LIMIT 1)
                 FROM refs r JOIN wakes w ON w.seq = r.seq JOIN events we ON we.seq = w.seq
                 WHERE r.ref = ?1 AND w.by = ?2
                 ORDER BY w.seq DESC LIMIT 1",
            )?;
            let mut self_stopped_q = self.conn.prepare_cached(
                "SELECT s.id, s.timer, s.filter, u.by
                 FROM subs s JOIN unsubs u ON u.of = s.id
                 WHERE s.by = ?1 AND s.repeat
                 ORDER BY u.seq DESC LIMIT 1",
            )?;
            let mut out = Vec::new();
            for key in by {
                let is_live_agent = live_agents.contains_key(&key);
                let is_person = !is_live_agent && self.person_record(&key)?.is_some();
                // Undone agents are never woken again and must not stay overdue forever.
                if !is_live_agent && !is_person {
                    continue;
                }
                let label = self.clean_label(&key)?;
                let subs = self.live_subs(&key)?;
                let mut had_live_repeat = false;
                let mut needs_review = false;
                if let Some(id) = live_agents.get(&key) {
                    if self.last_wake(id)?.is_some_and(|w| matches!(w.closed.as_deref(), Some("failed" | "lost"))) {
                        if sessions.is_none() {
                            sessions = Some(self.sessions()?);
                        }
                        needs_review = self.needs_review(sessions.as_deref().unwrap_or_default(), id, &key)?;
                    }
                }
                for s in subs.iter().filter(|s| s.repeat) {
                    had_live_repeat = true;
                    let next = s.timer.map(|t| s.armed().saturating_add(t.max(floor_ms)));
                    let last_row: Option<(i64, Option<String>)> = wake_q.query_row(params![&s.id, &self.own], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                    let (last_fired, last_how) = match last_row {
                        Some((ms, Some(how))) => (Some(ms.max(0) as u64), Some(how)),
                        Some((ms, None)) => (Some(ms.max(0) as u64), Some("open".to_string())),
                        None => (s.last, None),
                    };
                    out.push(Schedule {
                        sub: s.id.clone(),
                        by: key.clone(),
                        label: label.clone(),
                        filter: s.filter.as_ref().map(serde_json::to_string).transpose()?,
                        every: s.timer,
                        next,
                        last_fired,
                        last_how,
                        stopped: false,
                        needs_review,
                    });
                }
                // Standing agent stopped its own repeating schedule and now holds nothing armed.
                // Only the most recent stop of any of its repeating schedules counts: if a person
                // made that stop, the agent stays cleanly retired, even when it once replaced an
                // older schedule of its own.
                if is_live_agent && !had_live_repeat && subs.is_empty() {
                    let row: Option<(String, Option<i64>, Option<String>, String)> =
                        self_stopped_q.query_row([&key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
                    if let Some((sub_id, timer, filter, _)) = row.filter(|(_, _, _, stopper)| *stopper == key) {
                        let last_row: Option<(i64, Option<String>)> = wake_q.query_row(params![&sub_id, &self.own], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                        let (last_fired, last_how) = match last_row {
                            Some((ms, Some(how))) => (Some(ms.max(0) as u64), Some(how)),
                            Some((ms, None)) => (Some(ms.max(0) as u64), Some("open".to_string())),
                            None => (None, None),
                        };
                        out.push(Schedule {
                            sub: sub_id,
                            by: key.clone(),
                            label,
                            filter,
                            every: timer.map(|t| t.max(0) as u64),
                            next: None,
                            last_fired,
                            last_how,
                            stopped: true,
                            needs_review,
                        });
                    }
                }
            }
            Ok(out)
        })
    }

    /// Step 4: the ceiling in force: the latest in the merged order, none when that one lifts it.
    pub fn ceiling(&self) -> Result<Option<crate::meter::Ceiling>> {
        Ok(self
            .conn
            .prepare_cached("SELECT per_day, day_starts, reserve FROM ceilings ORDER BY seq DESC LIMIT 1")?
            .query_row([], |r| {
                let (day_starts, reserve) = (r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64);
                Ok(r.get::<_, Option<i64>>(0)?.map(|per_day| crate::meter::Ceiling { per_day: per_day as u64, day_starts, reserve }))
            })
            .optional()?
            .flatten())
    }

    /// Step 4: what sessions this node closed between two moments spent, by what the model
    /// proxy counted, in millionths of a dollar. A session counts on the day it was closed.
    pub fn spent_between(&self, from: u64, to: u64) -> Result<u64> {
        let sum: Option<i64> = self
            .conn
            .prepare_cached("SELECT SUM(json_extract(c.metered, '$.cost')) FROM closes c JOIN events e ON e.id = c.id WHERE c.by = ?1 AND c.metered IS NOT NULL AND e.ms >= ?2 AND e.ms < ?3")?
            .query_row(params![self.own, from.min(i64::MAX as u64) as i64, to.min(i64::MAX as u64) as i64], |r| r.get(0))?;
        Ok(sum.unwrap_or(0).max(0) as u64)
    }

    /// Step 6c: the day's budget in tokens, the latest in the merged order.
    pub fn budget(&self) -> Result<Option<u64>> {
        Ok(self.conn.prepare_cached("SELECT per_day FROM budgets ORDER BY seq DESC LIMIT 1")?.query_row([], |r| r.get::<_, i64>(0)).optional()?.map(|n| n as u64))
    }

    /// The record that set the budget in force.
    pub fn budget_record(&self) -> Result<Option<String>> {
        Ok(self.conn.prepare_cached("SELECT id FROM budgets ORDER BY seq DESC LIMIT 1")?.query_row([], |r| r.get(0)).optional()?)
    }

    /// The record that set the ceiling in force.
    pub fn ceiling_record(&self) -> Result<Option<String>> {
        Ok(self.conn.prepare_cached("SELECT id FROM ceilings ORDER BY seq DESC LIMIT 1")?.query_row([], |r| r.get(0)).optional()?)
    }

    /// Step 6c: the tokens this node's sessions used in the day that holds `now`, as their
    /// close records say (`tokens_of`).
    pub fn tokens_today(&self, now: u64) -> Result<u64> {
        Ok(self.usage_today(now)?.charged(self.budget_basis))
    }

    /// Closed model sessions on this node, split by the counters the harness provided.
    pub fn usage_today(&self, now: u64) -> Result<crate::usage::DailyUsage> {
        let start = self.day(now)?.start;
        self.tx(|| {
            // step 6d: a script has no model, and its sessions are counted apart (`scripts_today`)
            let mut q = self.conn.prepare_cached(
                "SELECT c.usage FROM closes c JOIN events e ON e.id = c.id WHERE c.by = ?1 AND e.ms >= ?2 AND e.ms < ?3
                   AND NOT EXISTS (SELECT 1 FROM wakes w JOIN agents a ON a.id = w.agent WHERE w.id = c.wake AND a.script IS NOT NULL)",
            )?;
            let rows: Vec<Option<String>> = q.query_map(params![self.own, start as i64, start.saturating_add(DAY_MS) as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let mut sum = crate::usage::DailyUsage::default();
            for usage in rows {
                let usage: BTreeMap<String, u64> = usage.map(|u| serde_json::from_str(&u)).transpose()?.unwrap_or_default();
                sum.add(&usage);
            }
            Ok(sum)
        })
    }

    /// Step 6d: the sessions of script bodies this node opened in the day that holds `now`.
    pub fn scripts_today(&self, now: u64) -> Result<u64> {
        let start = self.day(now)?.start;
        let n: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM wakes w JOIN events e ON e.id = w.id JOIN agents a ON a.id = w.agent WHERE w.by = ?1 AND a.script IS NOT NULL AND e.ms >= ?2 AND e.ms < ?3")?
            .query_row(params![self.own, start as i64, start.saturating_add(DAY_MS) as i64], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Step 4: the day that holds `now`: the ceiling, when it started, what was spent. For a
    /// view, and for the node.
    pub fn day(&self, now: u64) -> Result<Day> {
        let ceiling = self.ceiling()?;
        let (start, end) = ceiling.unwrap_or(crate::meter::Ceiling { per_day: 0, day_starts: 0, reserve: 0 }).day(now);
        Ok(Day { ceiling, start, spent: self.spent_between(start, end)? })
    }

    /// The wakes this node wrote, oldest first.
    pub fn wakes(&self) -> Result<Vec<Woke>> {
        self.woke("", "ORDER BY w.seq")
    }

    /// The last wake this node wrote for an agent.
    pub fn last_wake(&self, agent: &str) -> Result<Option<Woke>> {
        Ok(self.woke(agent, "AND w.agent = ?2 ORDER BY w.seq DESC LIMIT 1")?.pop())
    }

    fn woke(&self, agent: &str, which: &str) -> Result<Vec<Woke>> {
        self.tx(|| {
            // ?2 is named in every form of the query, so that it is always bound
            let close = "FROM closes c JOIN events e ON e.id = c.id WHERE c.wake = w.id AND c.by = w.by ORDER BY c.seq LIMIT 1";
            let sql = format!("SELECT w.id, w.agent, w.digest, w.cursor, (SELECT c.how {close}), (SELECT e.ms {close}) FROM wakes w WHERE w.by = ?1 AND ?2 IS NOT NULL {which}");
            let mut q = self.conn.prepare_cached(&sql)?;
            let mut rows = q.query(params![self.own, agent])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push(Woke { id: r.get(0)?, agent: r.get(1)?, digest: r.get(2)?, cursor: r.get::<_, String>(3)?.parse()?, closed: r.get(4)?, closed_at: r.get::<_, Option<i64>>(5)?.map(|ms| ms as u64) });
            }
            Ok(out)
        })
    }

    /// How far an agent has been shown the log: the cursor of its last wake, or, before its
    /// first, everything the merged order places at or before its record. So a first digest
    /// holds what was written since the seed.
    pub fn shown(&self, agent: &Agent) -> Result<Cursor> {
        if let Some(wake) = self.last_wake(&agent.id)? {
            return Ok(wake.cursor);
        }
        self.before_first(agent)
    }

    /// Where a digest starts: as `shown`, but looking past the last sessions that did not take
    /// up their digest or were cut off by a stop (`Untaken`), so that what they were shown, a person's word among it, is
    /// shown again and not lost to a harness that failed before its model did anything. Only the
    /// digest looks past them: from where a subscription matches and a count counts do not.
    pub fn read_up_to(&self, agent: &Agent) -> Result<(Cursor, Vec<Untaken>)> {
        self.tx(|| {
            let sql = "SELECT w.id, w.cursor, w.seq, c.how, c.usage, c.seq FROM wakes w
                       LEFT JOIN closes c ON c.id = (SELECT c2.id FROM closes c2 WHERE c2.wake = w.id AND c2.by = w.by ORDER BY c2.seq LIMIT 1)
                       WHERE w.by = ?1 AND w.agent = ?2 ORDER BY w.seq DESC";
            // Stream the indexed tail only as far as the first session that may have acted.
            let mut query = self.conn.prepare_cached(sql)?;
            let mut rows = query.query(params![self.own, agent.id])?;
            let mut wrote = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE by = ?1 AND seq > ?2 AND seq < ?3)")?;
            let mut posts = self.conn.prepare_cached("SELECT id FROM events WHERE by = ?1 AND seq > ?2 AND seq < ?3 AND space != ?4 ORDER BY seq DESC LIMIT ?5")?;
            let mut untaken: Vec<Untaken> = Vec::new();
            while let Some(row) = rows.next()? {
                let how = row.get::<_, Option<String>>(3)?.and_then(|h| serde_json::from_value(serde_json::Value::String(h)).ok());
                let usage: Option<BTreeMap<String, u64>> = row.get::<_, Option<String>>(4)?.and_then(|u| serde_json::from_str(&u).ok());
                let opened: i64 = row.get(2)?;
                let closed: Option<i64> = row.get(5)?;
                let wake: String = row.get(0)?;
                // An open session, incomplete counters, or any intervening write stops replay,
                // except of a session the node cut off.
                if let (Some(how), Some(closed)) = (how, closed) {
                    let cut_off = match self.was_cut_off(&wake)? {
                        true => {
                            let mut ids: Vec<String> = posts.query_map(params![agent.key, opened, closed, KERNEL_SPACE, CUT_OFF_POSTS], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                            ids.reverse();
                            Some(ids)
                        }
                        false => None,
                    };
                    if cut_off.is_some() || usage.is_some_and(|u| did_nothing(&u)) && !wrote.query_row(params![agent.key, opened, closed], |r| r.get::<_, bool>(0))? {
                        // the latest that was cut off is always kept: it is what wakes the agent
                        if untaken.len() < UNTAKEN_MAX || cut_off.is_some() && untaken.iter().all(|u| u.cut_off.is_none()) {
                            untaken.push(Untaken { wake, how, cut_off });
                        }
                        continue;
                    }
                }
                untaken.reverse();
                return Ok((row.get::<_, String>(1)?.parse()?, untaken));
            }
            untaken.reverse();
            Ok((self.before_first(agent)?, untaken))
        })
    }

    /// 0.2.4: did this node stop while this session ran, since it began to take such work up?
    /// What an earlier build closed as lost is not: an upgrade does not wake old work.
    pub(crate) fn was_cut_off(&self, wake: &str) -> Result<bool> {
        let close: Option<(String, i64)> = self
            .conn
            .prepare_cached("SELECT c.how, e.n FROM closes c JOIN events e ON e.id = c.id WHERE c.wake = ?1 AND c.by = ?2 ORDER BY c.seq LIMIT 1")?
            .query_row(params![wake, self.own], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((_, n)) = close.filter(|(how, _)| how == How::Lost.as_str()) else { return Ok(false) };
        Ok(self.resumes_from()?.is_some_and(|from| n >= from))
    }

    fn resumes_from(&self) -> Result<Option<i64>> {
        match std::fs::read_to_string(self.store.state.join(RESUMES_FROM)) {
            Ok(n) => n.trim().parse().map(Some).map_err(|_| crate::Error::Bad(format!("{RESUMES_FROM} in the node's state folder is not a number"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// From here on this node takes up again what a stop cuts off. Said once for a swarm, by the
    /// first node of a build that does it, after it closed what an earlier one left open. True
    /// that one time.
    pub(crate) fn resume_from_now(&self) -> Result<bool> {
        let first = self.resumes_from()?.is_none();
        if first {
            let n: i64 = self.conn.query_row("SELECT COALESCE(MAX(n) + 1, 0) FROM events WHERE by = ?1", [&self.own], |r| r.get(0))?;
            let tmp = self.store.state.join(format!("{RESUMES_FROM}.tmp"));
            std::fs::write(&tmp, n.to_string())?;
            std::fs::rename(tmp, self.store.state.join(RESUMES_FROM))?;
        }
        Ok(first)
    }

    /// The session of this agent that a stop cut off and that no session took up since. Only one
    /// that failed before it did anything, and was not refused, took nothing up. This is narrower
    /// than what a digest shows again (`read_up_to`): one that ended or was capped settles it,
    /// also when it says it did nothing.
    pub(crate) fn cut_off(&self, agent: &Agent) -> Result<Option<String>> {
        let Some(lost) = self.read_up_to(agent)?.1.into_iter().rev().find(|u| u.cut_off.is_some()) else { return Ok(None) };
        if self.last_wake(&agent.id)?.is_some_and(|last| last.id != lost.wake) {
            for sat in self.sessions()?.iter().rev().filter(|s| s.agent == agent.id).take_while(|s| s.wake != lost.wake) {
                let since = self.session_signal(sat, &agent.key)?;
                if !since.no_work || since.outcome.review() {
                    return Ok(None);
                }
            }
        }
        Ok(Some(lost.wake))
    }

    /// Before an agent's first wake: everything the merged order places at or before its record.
    fn before_first(&self, agent: &Agent) -> Result<Cursor> {
        self.tx(|| {
            let mut q = self.conn.prepare_cached("SELECT by, MAX(n) + 1 FROM events WHERE seq <= (SELECT seq FROM events WHERE id = ?1) GROUP BY by")?;
            let mut rows = q.query([&agent.id])?;
            let mut cursor = Cursor::default();
            while let Some(r) = rows.next()? {
                cursor.0.insert(r.get(0)?, r.get::<_, i64>(1)? as u64);
            }
            Ok(cursor)
        })
    }

    /// What is new to an agent past a cursor: events in spaces it can read, written neither by
    /// itself nor by this node, in log order, and the cursor after them.
    fn news(&self, me: &str, cursor: &Cursor) -> Result<(Vec<Found>, Cursor)> {
        let (found, next) = self.query_as(me, &Filter::default(), cursor, NEWS_MAX, false)?;
        let node = &self.own;
        Ok((found.into_iter().filter(|f| f.event.by != me && f.event.by != *node).collect(), next))
    }

    fn candidate(&self, f: &Found, me: &str) -> Result<Candidate> {
        let e = &f.event;
        let mut reply = false;
        for r in &e.refs {
            reply |= self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1 AND by = ?2)")?.query_row([r.as_str(), me], |r| r.get::<_, bool>(0))?;
        }
        let (size, blob) = match &e.body {
            Body::Text(text) => (text.len() as u64, false),
            Body::Blob(b) => (self.store.blob_size(&b.blob).unwrap_or(0), true),
        };
        Ok(Candidate { id: e.id.clone(), by: e.by.clone(), space: e.space.clone(), tags: e.tags.clone(), refs: e.refs.clone(), origin: f.origin, tainted: f.tainted, size, blob, mention: e.tags.contains(&lens::mention(me)), reply })
    }

    /// An event as a digest shows it. A small body is copied whole. Of a large one the digest
    /// carries a hash to fetch, the size, and the start of the first line. Copying is all the
    /// kernel does with a body here: nothing in it is read for meaning. Bytes that are not on
    /// this node, or no longer match their hash, are shown as unavailable: one lost blob does
    /// not cost every reader of the space its digest.
    fn show(&self, f: &Found) -> Result<Shown> {
        let e = &f.event;
        let (body, large) = match &e.body {
            Body::Text(text) if text.len() as u64 <= lens::LARGE => (Some(text.clone()), None),
            Body::Text(text) => (None, Some(Large { hash: e.id.clone(), size: text.len() as u64, line: lens::first_line(text), unavailable: false })),
            Body::Blob(b) => match self.store.get(&b.blob) {
                Ok(Some(bytes)) => {
                    let line = std::str::from_utf8(&bytes).map(lens::first_line).unwrap_or_default();
                    (None, Some(Large { hash: b.blob.clone(), size: bytes.len() as u64, line, unavailable: false }))
                }
                Ok(None) | Err(_) => (None, Some(Large { hash: b.blob.clone(), size: 0, line: String::new(), unavailable: true })),
            },
        };
        let mut undone_refs = Vec::new();
        for r in &e.refs {
            if self.undone_of(r)?.is_some() {
                undone_refs.push(r.clone());
            }
        }
        let label = self.clean_label(&e.by)?;
        let score = if f.origin == Origin::Admitted { self.admitted_score(&e.id)? } else { None };
        Ok(Shown { id: e.id.clone(), by: e.by.clone(), space: e.space.clone(), at: e.at, tags: e.tags.clone(), refs: e.refs.clone(), origin: f.origin, tainted: f.tainted, body, large, undone_refs, label, score })
    }

    /// Step 6a: the claims of a key that this node refused past a cursor, oldest first. The
    /// node writes its own judgements, so the cursor's place in the node's file says which
    /// are new.
    fn refused_since(&self, key: &str, since: &Cursor) -> Result<Vec<crate::lens::Refused>> {
        let from = since.0.get(&self.own).copied().unwrap_or(0) as i64;
        let mut q = self.conn.prepare_cached(
            "SELECT j.claim, c.space, j.why, j.output FROM judged j JOIN events r ON r.id = j.id JOIN events c ON c.id = j.claim
             WHERE j.by = ?1 AND NOT j.admitted AND c.by = ?2 AND r.by = ?1 AND r.n >= ?3 ORDER BY r.seq",
        )?;
        let rows: Vec<(String, String, Option<String>, Option<String>)> = q.query_map(params![self.own, key, from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .map(|(claim, space, why, output)| {
                let size = output.as_deref().and_then(|o| self.store.blob_size(o));
                crate::lens::Refused { claim, space, why: why.unwrap_or_default(), output, size }
            })
            .collect())
    }

    /// Step 6d: why every session of a script body starts tainted, if it does. Its record was
    /// written by a tainted session (the seed rule covers that too); or its item is not clean:
    /// from outside, or written by a tainted session, and admitted by no gate and no person. A
    /// clean spawner may name an item it saw only as a handle, never fetched: that would run
    /// code from outside as clean. A person's admit of the agent's record clears both.
    pub fn script_taint(&self, agent: &Agent) -> Result<Option<&'static str>> {
        let Some(item) = &agent.script else { return Ok(None) };
        self.tx(|| {
            let (origin, tainted): (String, bool) = self.conn.prepare_cached("SELECT origin, tainted FROM events WHERE id = ?1")?.query_row([&agent.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if origin == "admitted" {
                return Ok(None);
            }
            if origin == "outside" || tainted {
                return Ok(Some("it was spawned by a session that had read outside content"));
            }
            // as `fetch` judges a blob: as clean as the cleanest event this node stamped that
            // carries it; an event, by its own stamp
            let clean: bool = self
                .conn
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1 AND origin != 'outside' AND NOT tainted)
                         OR EXISTS(SELECT 1 FROM events WHERE blob = ?1 AND stamped AND origin != 'outside' AND NOT tainted)",
                )?
                .query_row([item], |r| r.get(0))?;
            Ok((!clean).then_some("its item, the script it runs, is from outside or was written by a tainted session, and nobody admitted it"))
        })
    }

    /// Step 6c: how many of a key's claims this node refused in a row at a gate, up to and
    /// including the refusal at `up_to` in the merged order: counted from the later of this
    /// node's last admission of one of its claims there and a person's last mention of it.
    pub fn refusal_streak(&self, key: &str, gate: &str, up_to: i64) -> Result<u64> {
        let mention = crate::lens::mention(key);
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM judged j JOIN events r ON r.id = j.id JOIN events c ON c.id = j.claim
                 WHERE j.by = ?1 AND NOT j.admitted AND j.gate = ?2 AND c.by = ?3 AND r.by = ?1 AND r.seq <= ?4
                   AND r.seq > MAX(
                     COALESCE((SELECT MAX(r2.seq) FROM judged j2 JOIN events r2 ON r2.id = j2.id JOIN events c2 ON c2.id = j2.claim WHERE j2.by = ?1 AND j2.admitted AND j2.gate = ?2 AND c2.by = ?3), 0),
                     COALESCE((SELECT MAX(e.seq) FROM events e JOIN tags t ON t.seq = e.seq WHERE t.tag = ?5 AND e.by IN (SELECT key FROM persons)), 0))",
            )?
            .query_row(params![self.own, gate, key, up_to, mention], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// B2: how many sessions of a child this node closed abnormally (`failed` or `capped`) in a
    /// row, up to and including the close at `up_to` in the merged order: counted from the later
    /// of this node's last clean close (`ended`) of the child and a person's last mention of it.
    pub fn child_failure_streak(&self, child: &str, key: &str, up_to: i64) -> Result<u64> {
        let mention = crate::lens::mention(key);
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM closes c JOIN events r ON r.id = c.id JOIN wakes w ON w.id = c.wake
                 WHERE c.by = ?1 AND w.agent = ?2 AND c.how IN ('failed', 'capped') AND r.by = ?1 AND r.seq <= ?3
                   AND r.seq > MAX(
                     COALESCE((SELECT MAX(r2.seq) FROM closes c2 JOIN events r2 ON r2.id = c2.id JOIN wakes w2 ON w2.id = c2.wake WHERE c2.by = ?1 AND w2.agent = ?2 AND c2.how = 'ended' AND r2.seq <= ?3), 0),
                     COALESCE((SELECT MAX(e.seq) FROM events e JOIN tags t ON t.seq = e.seq WHERE t.tag = ?4 AND e.seq <= ?3 AND e.by IN (SELECT key FROM persons)), 0))",
            )?
            .query_row(params![self.own, child, up_to, mention], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Step 6c: the gates a key is stuck on: a refusal there no longer wakes it. Each with how
    /// many of its claims were refused in a row.
    pub fn stuck(&self, key: &str) -> Result<Vec<(String, u64)>> {
        self.tx(|| {
            let gates = self.strings("SELECT DISTINCT j.gate FROM judged j JOIN events c ON c.id = j.claim WHERE j.by = ?1 AND NOT j.admitted AND j.gate != '' AND c.by = ?2", &[&self.own, key])?;
            let mut out = Vec::new();
            for gate in gates {
                let n = self.refusal_streak(key, &gate, i64::MAX)?;
                if n > STUCK_AFTER {
                    out.push((gate, n));
                }
            }
            Ok(out)
        })
    }

    /// Step 6c: the claims of a key that this node's gate admitted past a cursor, oldest first:
    /// the admission record (with optional check output and numeric score) and its merged seq.
    fn admitted_since(&self, key: &str, since: &Cursor) -> Result<Vec<(crate::lens::Admitted, i64)>> {
        let from = since.0.get(&self.own).copied().unwrap_or(0) as i64;
        let mut q = self.conn.prepare_cached(
            "SELECT j.claim, c.space, j.output, j.score, r.seq FROM judged j JOIN events r ON r.id = j.id JOIN events c ON c.id = j.claim
             WHERE j.by = ?1 AND j.admitted AND j.gate != '' AND c.by = ?2 AND r.by = ?1 AND r.n >= ?3 ORDER BY r.seq",
        )?;
        let rows = q
            .query_map(params![self.own, key, from], |r| {
                let output: Option<String> = r.get(2)?;
                let size = output.as_deref().and_then(|o| self.store.blob_size(o));
                Ok((crate::lens::Admitted { claim: r.get(0)?, space: r.get(1)?, output, size, score: r.get(3)? }, r.get::<_, i64>(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Step 6g: sessions of children spawned by `spawner` that this node closed abnormally
    /// (`failed` or `capped`) past a cursor, oldest first. Excludes children whose spawn was
    /// undone so an intentional stop never wakes the spawner.
    fn failed_children_since(&self, spawner: &str, since: &Cursor) -> Result<Vec<(crate::lens::ChildFailed, i64)>> {
        let from = since.0.get(&self.own).copied().unwrap_or(0) as i64;
        let mut q = self.conn.prepare_cached(
            "SELECT a.id, a.key, a.body, w.id, c.how, r.seq
             FROM closes c
             JOIN events r ON r.id = c.id
             JOIN wakes w ON w.id = c.wake
             JOIN agents a ON a.id = w.agent
             WHERE c.by = ?1
               AND c.how IN ('failed', 'capped')
               AND a.by = ?2
               AND a.key != ?2
               AND a.id NOT IN (SELECT undid FROM undone)
               AND r.by = ?1
               AND r.n >= ?3
               AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)
             ORDER BY r.seq",
        )?;
        let raw: Vec<(String, String, String, String, String, i64)> = q
            .query_map(params![self.own, spawner, from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(raw.len());
        // run 2: the branch the node keeps for each, from its own worktree records
        let records = if raw.is_empty() { Default::default() } else { crate::worktree::Worktrees::read(&self.store.state) };
        for (agent, key, body, wake, how, seq) in raw {
            let label = self.clean_label(&key)?;
            let record = records.get(&agent);
            let (branch, kept, worktree, saved) = match record {
                Some(r) if r.branch_now().is_some() => (Some(r.branch.clone()), r.kept.clone(), Some(r.path.is_some()), r.saved.clone()),
                Some(r) => (None, r.kept.clone(), None, None),
                None => (None, Vec::new(), None, None),
            };
            out.push((crate::lens::ChildFailed { agent, key, label, body, wake, how, branch, kept, worktree, saved }, seq));
        }
        Ok(out)
    }

    /// What `spawner` is owed: a row for each agent it spawned that is not undone, oldest
    /// first; the newest `OWED_ROWS` when there are more, and how many were left out. Nothing here is stored: it is read from the log and from the
    /// node's worktree records each time.
    fn owed(&self, spawner: &str) -> Result<(Vec<crate::lens::Owed>, usize)> {
        // the newest `OWED_ROWS` agents, shown oldest first; how many more there are is said
        let mut kids: Vec<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT a.id, a.key FROM agents a
                 WHERE a.by = ?1 AND a.key != ?1 AND a.id NOT IN (SELECT undid FROM undone)
                   AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)
                 ORDER BY a.seq DESC",
            )?
            .query_map(params![spawner], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let left_out = kids.len().saturating_sub(OWED_ROWS);
        kids.truncate(OWED_ROWS);
        kids.reverse();
        if kids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let now = (self.clock)();
        let records = crate::worktree::Worktrees::read(&self.store.state);
        // a link is shown only from a space the spawner can read itself
        let readable: HashSet<String> = self.reach(spawner)?.into_iter().filter(|r| r.read).map(|r| r.id).collect();
        let mut out = Vec::with_capacity(kids.len());
        for (id, key) in kids {
            let last: Option<i64> = self.conn.prepare_cached("SELECT MAX(ms) FROM events WHERE by = ?1")?.query_row([&key], |r| r.get(0))?;
            let branch = records.get(&id).filter(|r| r.branch_now().is_some()).map(|r| r.branch.clone());
            let mut q = self.conn.prepare_cached(
                "SELECT event, space FROM events WHERE by = ?1 AND origin != 'outside' AND NOT tainted AND id NOT IN (SELECT undid FROM undone) AND event LIKE '%github.com/%' ORDER BY seq DESC",
            )?;
            let mut rows = q.query([&key])?;
            let mut pr = None;
            while let Some(r) = rows.next()? {
                if !readable.contains(&r.get::<_, String>(1)?) {
                    continue;
                }
                pr = pull_request_link(&r.get::<_, String>(0)?);
                if pr.is_some() {
                    break;
                }
            }
            out.push(crate::lens::Owed { label: self.clean_label(&key)?, key, quiet_ms: last.map(|l| now.saturating_sub(l.max(0) as u64)), branch, pr });
        }
        Ok((out, left_out))
    }

    /// Step 5b: the label an agent is shown under, to other agents: that of the record that made
    /// it, when that record is clean. A label a tainted session chose is for people only.
    pub(crate) fn clean_label(&self, key: &str) -> Result<Option<String>> {
        let row: Option<(Option<String>, String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT a.label, e.origin, e.tainted FROM agents a JOIN events e ON e.id = a.id
                 WHERE a.key = ?1 AND a.key NOT IN (SELECT key FROM persons)
                   AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key) ORDER BY a.seq LIMIT 1",
            )?
            .query_row([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        Ok(row.and_then(|(label, origin, tainted)| label.filter(|_| origin != "outside" && !tainted)))
    }

    /// Step 6h/6i: whether an agent's spawn record is clean (`origin != 'outside' && !tainted`).
    /// Spawner-chosen fields (`label`, `model`, `effort`) are hidden from non-tainting kernel
    /// views (`inspect`, `topology`, TUI) when a tainted session spawned the agent.
    pub fn spawn_is_clean(&self, key: &str) -> Result<bool> {
        let row: Option<(String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT e.origin, e.tainted FROM agents a JOIN events e ON e.id = a.id
                 WHERE a.key = ?1 AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key) ORDER BY a.seq LIMIT 1",
            )?
            .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row.is_some_and(|(origin, tainted)| origin != "outside" && !tainted))
    }

    fn found(&self, id: &str) -> Result<Option<Found>> {
        let row: Option<(String, String, bool)> = self.conn.prepare_cached("SELECT event, origin, tainted FROM events WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        row.map(|(event, origin, tainted)| read_found(&event, &origin, tainted)).transpose()
    }

    /// What should wake an agent that is not running: its creation when it has never run, else
    /// the session a stop of the node cut off, when none took its work up since (0.2.4),
    /// every event that matches one of its live subscriptions, every timer among them, due
    /// or not, and every event since its last wake in which a person, its spawner or an agent it
    /// spawned names it where it reads.
    ///
    /// That last one needs no subscription. A person steers a swarm by writing to an agent,
    /// and an agent that ended with nothing armed, or armed for something else, would never
    /// see it: the person's mention is the wake (`Session::wake`), and being a person's it
    /// waits for no window and no rest. An agent's mention is not, with one exception: an agent
    /// and the one that spawned it wake each other by a mention, in the usual window and after
    /// the usual rest. Any other agent does not decide when this one runs.
    ///
    /// A subscription matches from the cursor it carries, or, with none, from the agent's last
    /// wake and not from when it was written: an event that arrived between the agent's last
    /// look and its `subscribe` is a trigger, where it would otherwise be lost. An agent that
    /// has handled such an event says so by subscribing from the cursor of its last query.
    pub fn triggers(&self, agent: &Agent, key: &Identity) -> Result<Vec<Trigger>> {
        self.triggers_of(agent, &key.id())
    }

    /// The same, from the agent's identity alone: a look needs no key.
    pub fn triggers_of(&self, agent: &Agent, key: &str) -> Result<Vec<Trigger>> {
        Ok(self.triggers_counted(agent, key)?.0)
    }

    /// The triggers, and with them, for each live subscription with a count, how many events
    /// have matched it so far (step 5b: the progress `waits_for` shows as "k of N").
    fn triggers_counted(&self, agent: &Agent, key: &str) -> Result<(Vec<Trigger>, BTreeMap<String, u64>)> {
        let (triggers, progress, _) = self.triggers_seen(agent, key)?;
        Ok((triggers, progress))
    }

    /// Is one of these a subscription its agent was made to wait for (`Session::wakes_on`)?
    fn waits_first(&self, subs: &[Sub]) -> Result<bool> {
        let mut q = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events e JOIN tags t ON t.seq = e.seq WHERE e.id = ?1 AND t.tag = ?2)")?;
        for sub in subs {
            if q.query_row(params![sub.id, WAITS_FIRST], |r| r.get(0))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The same, and with them the events that counted toward a subscription with a count: for
    /// `mention_reach`, which must say of one event what this look made of it.
    fn triggers_seen(&self, agent: &Agent, key: &str) -> Result<Seen> {
        self.tx(|| {
            let subs = self.live_subs(&agent.key)?;
            let last = match self.last_wake(&agent.id)? {
                Some(last) => last.cursor,
                // 0.2.3: made to wait for another's post (`Session::wakes_on`): that is its first wake
                None if self.waits_first(&subs)? => self.before_first(agent)?,
                None => return Ok((vec![Trigger::Spawn], BTreeMap::new(), HashMap::new())),
            };
            // one look at the log for each place a subscription starts from: mostly one
            let mut looks: BTreeMap<String, Vec<(Candidate, bool)>> = BTreeMap::new();
            let mut events: BTreeMap<i64, Trigger> = BTreeMap::new();
            // The look every agent gets, from its last wake: is it named by a person? Asked of
            // the index for exactly that, by the tag: an agent that armed nothing costs one
            // small query at a change of the log, and a mention is found however much else
            // was written since. Everything since its last look is read only for an agent
            // that subscribed to something.
            let named = Filter { tags: vec![lens::mention(&agent.key)], origin: Some(Origin::Person), ..Filter::default() };
            for f in self.query_as(key, &named, &last, NEWS_MAX, false)?.0 {
                let seq: i64 = self.conn.prepare_cached("SELECT seq FROM events WHERE id = ?1")?.query_row([&f.event.id], |r| r.get(0))?;
                events.insert(seq, Trigger::Event { id: f.event.id.clone(), person: true });
            }
            // The same look for its spawner and for the agents it spawned: each wakes the other
            // by naming it, whatever it armed on. What a person wrote is already in.
            let mut kin: Vec<String> = self
                .conn
                .prepare_cached(
                    "SELECT DISTINCT a.key FROM agents a WHERE a.by = ?1 AND a.key != ?1 AND a.id NOT IN (SELECT undid FROM undone)
                       AND EXISTS (SELECT 1 FROM proofs p WHERE p.agent = a.id AND p.by = a.key)",
                )?
                .query_map([&agent.key], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if agent.by != agent.key {
                kin.push(agent.by.clone());
            }
            // an empty list would match any writer
            if !kin.is_empty() {
                let from_kin = Filter { tags: vec![lens::mention(&agent.key)], by: kin, ..Filter::default() };
                for f in self.query_as(key, &from_kin, &last, NEWS_MAX, false)?.0 {
                    let seq: i64 = self.conn.prepare_cached("SELECT seq FROM events WHERE id = ?1")?.query_row([&f.event.id], |r| r.get(0))?;
                    events.entry(seq).or_insert(Trigger::Event { id: f.event.id.clone(), person: f.origin == Origin::Person });
                }
            }
            // Step 6b: this node's refusals of the agent's claims since its last wake. Each is
            // past the cursor once, so it wakes once; several in one window are one wake
            for r in self.refused_since(&agent.key, &last)? {
                let (seq, gate): (i64, String) = self.conn.prepare_cached("SELECT r.seq, j.gate FROM judged j JOIN events r ON r.id = j.id WHERE j.claim = ?1 AND j.by = ?2 ORDER BY r.seq LIMIT 1")?.query_row(params![r.claim, self.own], |row| Ok((row.get(0)?, row.get(1)?)))?;
                // Step 6c: past STUCK_AFTER refusals in a row at one gate, a refusal no longer
                // wakes it: it is still listed in its digest, and a person's line wakes it
                if self.refusal_streak(&agent.key, &gate, seq)? > STUCK_AFTER {
                    continue;
                }
                events.insert(seq, Trigger::Refused { claim: r.claim });
            }
            // Step 6c: and its admissions, in the same way
            for (a, seq) in self.admitted_since(&agent.key, &last)? {
                events.insert(seq, Trigger::Admitted { claim: a.claim });
            }
            // Step 6g: sessions of children this agent spawned that failed or hit their cap
            for (f, seq) in self.failed_children_since(&agent.key, &last)? {
                // B2: past STUCK_AFTER abnormal closes in a row, a child's failure no longer
                // wakes its spawner (as with refusals); a person's line to the child resets it
                if self.child_failure_streak(&f.agent, &f.key, seq)? > STUCK_AFTER {
                    continue;
                }
                events.insert(seq, Trigger::ChildFailed { agent: f.agent, wake: f.wake, how: f.how });
            }
            // step 5b: of a subscription with a count, how many distinct events matched it
            let mut counted: BTreeMap<&str, u64> = BTreeMap::new();
            let mut counted_by: Vec<(&str, String)> = Vec::new();
            for s in &subs {
                let Some(filter) = &s.filter else { continue };
                let from = s.cursor.as_ref().unwrap_or(&last);
                if let std::collections::btree_map::Entry::Vacant(look) = looks.entry(from.to_string()) {
                    let news = self.news(key, from)?.0;
                    look.insert(news.iter().map(|f| Ok((self.candidate(f, &agent.key)?, f.origin == Origin::Person))).collect::<Result<Vec<_>>>()?);
                }
                for (c, person) in &looks[&from.to_string()] {
                    if !lens::matches(filter, c) {
                        continue;
                    }
                    // the news of one look holds each event once
                    if s.count.is_some() {
                        *counted.entry(&s.id).or_default() += 1;
                        counted_by.push((&s.id, c.id.clone()));
                        continue;
                    }
                    let seq: i64 = self.conn.prepare_cached("SELECT seq FROM events WHERE id = ?1")?.query_row([&c.id], |r| r.get(0))?;
                    events.insert(seq, Trigger::Event { id: c.id.clone(), person: *person });
                }
            }
            let mut out: Vec<Trigger> = events.into_values().collect();
            out.extend(self.cut_off(agent)?.map(|wake| Trigger::CutOff { wake }));
            // an event counted toward one subscription that reached its count and another that
            // did not is due either way; one counted only toward counts not reached is not
            let mut counted_ids: HashMap<String, bool> = HashMap::new();
            for (sub, id) in counted_by {
                let reached = subs.iter().any(|s| s.id == sub && s.count.is_some_and(|n| counted.get(sub).copied().unwrap_or(0) >= n));
                *counted_ids.entry(id).or_default() |= reached;
            }
            for s in &subs {
                let arrived = counted.get(s.id.as_str()).copied().unwrap_or(0);
                if let Some(n) = s.count.filter(|n| arrived >= *n) {
                    out.push(Trigger::Count { sub: s.id.clone(), n });
                    continue;
                }
                if let Some(after) = s.timer {
                    out.push(Trigger::Timer { sub: s.id.clone(), armed: s.armed(), after, counted: s.count.map(|n| (arrived, n)) });
                }
            }
            let progress = counted.into_iter().map(|(id, k)| (id.to_string(), k)).collect();
            Ok((out, progress, counted_ids))
        })
    }

    /// Where an agent can write plainly to the one that spawned it: the first space it may write
    /// and its spawner reads. Not a gated space, where a line is a claim a check runs on, and not
    /// an outbox's, where lines are actions. Its own journal comes last: few spawners read it.
    pub(crate) fn answers_in(&self, agent: &Agent) -> Result<Option<String>> {
        let read: HashSet<String> = self.reach(&agent.by)?.into_iter().filter(|r| r.read).map(|r| r.id).collect();
        let mut both: Vec<String> = self.reach(&agent.key)?.into_iter().filter(|r| r.write && read.contains(&r.id)).map(|r| r.id).collect();
        both.sort_by_key(|id| *id == agent.id);
        for id in both {
            let special: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM gates WHERE space = ?1) OR EXISTS(SELECT 1 FROM outboxes WHERE space = ?1)")?.query_row([&id], |r| r.get(0))?;
            if !special {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Can the spawner of this agent be heard by it: is there a space the spawner may write and
    /// the agent reads?
    pub(crate) fn hears_spawner(&self, agent: &Agent) -> Result<bool> {
        let written: HashSet<String> = self.reach(&agent.by)?.into_iter().filter(|r| r.write).map(|r| r.id).collect();
        Ok(self.reach(&agent.key)?.iter().any(|r| r.read && written.contains(&r.id)))
    }

    /// What a spawner is told at once about an agent it just made that cannot answer it, or
    /// cannot hear it: by the kernel's tool and by `ekip spawn` alike. Empty when both can.
    pub fn spawn_warnings(&self, agent: &Agent) -> Result<Vec<&'static str>> {
        let (answers, hears) = self.tx(|| Ok((self.answers_in(agent)?.is_some(), self.hears_spawner(agent)?)))?;
        let mut warnings = Vec::new();
        if !answers {
            warnings.push(crate::prompt::CANNOT_ANSWER);
        }
        if !hears {
            warnings.push(crate::prompt::CANNOT_HEAR);
        }
        Ok(warnings)
    }

    /// A session that ended well and wrote nothing its spawner can read sends its last words
    /// to the spawner: one event, by the agent, where `answers_in` says, that mentions the
    /// spawner. It is stamped as what the session wrote would be: tainted when the session was.
    /// Nothing is written when the session wrote there itself, when there is no such space, or
    /// when it said nothing.
    pub fn send_last_words(&self, agent: &Agent, who: &Identity, wake: &str, said: &str, tainted: bool) -> Result<Option<crate::Event>> {
        let said = said.trim();
        if said.is_empty() || agent.by == agent.key {
            return Ok(None);
        }
        let space = self.tx(|| {
            let Some(opened): Option<i64> = self.conn.prepare_cached("SELECT seq FROM events WHERE id = ?1")?.query_row([wake], |r| r.get(0)).optional()? else { return Ok(None) };
            for space in self.reach(&agent.by)?.into_iter().filter(|r| r.read) {
                let wrote: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE by = ?1 AND space = ?2 AND seq > ?3)")?.query_row(params![agent.key, space.id, opened], |r| r.get(0))?;
                if wrote {
                    return Ok(None);
                }
            }
            self.answers_in(agent)
        })?;
        let Some(space) = space else { return Ok(None) };
        let words = format!("{}{}", crate::prompt::LAST_WORDS, crate::acp::clip_text(said, LAST_WORDS_MAX));
        let session = self.session(who.clone());
        if tainted {
            session.taint();
        }
        Ok(Some(session.emit(&space, words, &[], &[lens::mention(&agent.by)], None, None)?))
    }

    /// Step 6c: a space as a model gives it in a call: an id as it is, or a name. A name is
    /// taken when exactly one space of that name is one `key` holds a grant on and a person made.
    /// A space an agent made is named by its id alone, so that a space given to an agent under a
    /// familiar name never stands in for the one it meant. Otherwise refused, with the ids of the
    /// caller's spaces of that name, and nothing of the spaces it holds no grant on.
    pub fn space_named(&self, key: &str, given: &str) -> Result<String> {
        if crate::event::is_hash(given) || given == KERNEL_SPACE {
            return Ok(given.to_string());
        }
        self.tx(|| {
            let mine: Vec<String> = self.reach(key)?.into_iter().filter(|r| r.name == given).map(|r| r.id).collect();
            let mut by_person = Vec::new();
            for id in &mine {
                let person: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events e WHERE e.id = ?1 AND e.by IN (SELECT key FROM persons))")?.query_row([id], |r| r.get(0))?;
                if person {
                    by_person.push(id.clone());
                }
            }
            match (by_person.as_slice(), mine.as_slice()) {
                ([one], _) => Ok(one.clone()),
                (_, []) => bad(format!("a space is named by its id, and you hold a grant on no space named \"{given}\": the spaces you hold grants on, with their ids, are in your digest")),
                (_, all) => bad(format!("a space is named by its id, and \"{given}\" is the name of {} of the spaces you hold grants on: {}. Give the id of the one you mean", all.len(), all.join(", "))),
            }
        })
    }

    /// The spaces a key holds a grant on.
    pub(crate) fn reach(&self, key: &str) -> Result<Vec<Reach>> {
        let root = self.holds_root(key)?;
        let sql = if root {
            "SELECT s.id, s.name, 1, s.rule = 'open' OR s.owner = ?1 FROM spaces s ORDER BY s.name, s.id"
        } else {
&format!("SELECT s.id, s.name, MAX(g.what = 'read'), MAX(g.what = 'write') FROM grants g JOIN spaces s ON s.id = g.space WHERE g.holder = ?1 AND {} GROUP BY s.id ORDER BY s.name, s.id", crate::index::HOLDS)
        };
        let mut q = self.conn.prepare_cached(sql)?;
        let rows = q.query_map([key], |r| Ok(Reach { id: r.get(0)?, name: r.get(1)?, read: r.get(2)?, write: r.get(3)? }))?;
        let mut all: Vec<Reach> = rows.collect::<rusqlite::Result<_>>()?;
        // step 6d: a name a tainted session chose is not shown to an agent: the space by its id
        for r in &mut all {
            let clean: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1 AND origin != 'outside' AND NOT tainted)")?.query_row([&r.id], |row| row.get(0))?;
            if !clean {
                r.name.clear();
            }
        }
        Ok(all)
    }

    /// Build what an agent would be handed if it woke now: `reduce(log, lens)` over what is new
    /// to it, then its seed, the tail of its journal and the spaces it reaches. Writes nothing.
    ///
    /// The journal is the agent's own and is shown whole, except what of it is tainted: that is
    /// a handle like any other tainted event, and the session becomes tainted only if it
    /// fetches it. The seed is shown whole; a tainted one starts the session tainted, every
    /// session, until a person admits the agent's record. Otherwise a session starts tainted
    /// only when its body does (`starts_tainted`).
    pub fn digest(&self, agent: &Agent, key: &Identity, why: Vec<Why>, starts_tainted: bool, caps: &Caps) -> Result<Digest> {
        Ok(self.digest_untaken(agent, key, why, starts_tainted, caps)?.0)
    }

    /// The digest, and the sessions it looked past because they did not take up theirs.
    fn digest_untaken(&self, agent: &Agent, key: &Identity, why: Vec<Why>, starts_tainted: bool, caps: &Caps) -> Result<(Digest, Vec<Untaken>)> {
        self.tx(|| {
            let lens = self.lens_of(&agent.key)?;
            let (since, untaken) = self.read_up_to(agent)?;
            let refused = self.refused_since(&agent.key, &since)?;
            let admitted = self.admitted_since(&agent.key, &since)?.into_iter().map(|(a, _)| a).collect();
            let failed_children = self.failed_children_since(&agent.key, &since)?.into_iter().map(|(f, _)| f).collect();
            let (news, cursor) = self.news(&key.id(), &since)?;
            let candidates: Vec<Candidate> = news.iter().map(|f| self.candidate(f, &agent.key)).collect::<Result<_>>()?;
            let selection = lens::reduce(&lens, &candidates, caps);
            let show = |at: &[usize]| at.iter().map(|i| self.show(&news[*i])).collect::<Result<Vec<Shown>>>();
            // outside or tainted: that it is there, and nothing its writer chose
            let handle = |i: &usize| {
                let c = &candidates[*i];
                Handle { id: c.id.clone(), by: c.by.clone(), space: c.space.clone(), size: c.size, origin: c.origin, mention: c.mention }
            };

            let Some(record) = self.found(&agent.id)? else { return bad("the agent's record is not in the log") };
            let seed_text: String = self.conn.prepare_cached("SELECT seed FROM agents WHERE id = ?1")?.query_row([&agent.id], |r| r.get(0))?;
            // A seed written by a tainted session is shown whole, as data, and the session
            // starts tainted: its instructions are a tainted event, and every session reads
            // them. A person's admit of the agent's record clears it (S5P1-F2).
            let seed = Shown { body: Some(seed_text), large: None, tags: vec![], refs: vec![], ..self.show(&record)? };

            let (mut tail, mut own_data) = (Vec::new(), Vec::new());
            {
                let mut q = self.conn.prepare_cached("SELECT event, origin, tainted FROM events WHERE space = ?1 AND id NOT IN (SELECT undid FROM undone) ORDER BY seq DESC LIMIT ?2")?;
                let mut rows = q.query(params![agent.id, lens.journal as i64])?;
                while let Some(r) = rows.next()? {
                    let found = read_found(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?, r.get(2)?)?;
                    if found.origin == Origin::Outside || found.tainted {
                        own_data.push(Handle { id: found.event.id.clone(), by: found.event.by.clone(), space: found.event.space.clone(), size: self.candidate(&found, &agent.key)?.size, origin: found.origin, mention: false });
                    } else {
                        tail.push(self.show(&found)?);
                    }
                }
            }
            tail.reverse();
            own_data.reverse();
            let mut data: Vec<Handle> = selection.data.iter().map(handle).collect();
            data.extend(own_data);

            let owed = self.owed(&agent.key)?;
            let mut digest = Digest {
                agent: agent.key.clone(),
                journal: agent.id.clone(),
                tainted: false,
                why,
                spaces: self.reach(&agent.key)?,
                seed,
                pinned: show(&selection.pinned)?,
                items: show(&selection.items)?,
                data,
                journal_tail: tail,
                left_out: selection.left_out,
                mentions_left_out: selection.mentions_left_out,
                cursor: cursor.to_string(),
                refused,
                admitted,
                failed_children,
                owed: owed.0,
                owed_left_out: owed.1,
            };
            // nothing tainted is shown whole, so only the body makes a session start tainted
            digest.tainted = starts_tainted || digest.carries_taint();
            Ok((digest, untaken))
        })
    }

    /// Why a session opens, as its digest says it. For one that takes up cut-off work, why the
    /// session that was cut off had opened: a digest names no reason an older build cannot read.
    pub fn whys(&self, fired: &[Trigger]) -> Result<Vec<Why>> {
        let mut out: Vec<Why> = Vec::new();
        for t in fired {
            let why = match t {
                Trigger::Spawn => Why::Spawn,
                Trigger::Event { id, .. } => Why::Event { id: id.clone() },
                Trigger::Timer { sub, counted, .. } => Why::Timer { sub: sub.clone(), count: *counted },
                Trigger::Count { sub, n } => Why::Count { sub: sub.clone(), n: *n },
                Trigger::Refused { claim } => Why::Refused { claim: claim.clone() },
                Trigger::Admitted { claim } => Why::Admitted { claim: claim.clone() },
                Trigger::ChildFailed { agent, wake, how } => Why::ChildFailed { agent: agent.clone(), wake: wake.clone(), how: how.clone() },
                Trigger::CutOff { wake } => {
                    let hash: String = self.conn.prepare_cached("SELECT digest FROM wakes WHERE id = ?1")?.query_row([wake], |r| r.get(0))?;
                    // a digest that is gone costs the reason, not the wake
                    let was = self.store.get(&hash).ok().flatten().and_then(|bytes| serde_json::from_slice::<Digest>(&bytes).ok());
                    for why in was.into_iter().flat_map(|d| d.why) {
                        if !out.contains(&why) {
                            out.push(why);
                        }
                    }
                    continue;
                }
            };
            if !out.contains(&why) {
                out.push(why);
            }
        }
        Ok(out)
    }

    /// Open a wake: build the digest, store it, and write the wake record, signed by this
    /// node. The record names in `refs` the agent's record, the digest, every subscription of
    /// the agent that was live (all are spent, not only the one that fired), and the events
    /// that caused the wake. One call: all of it or nothing.
    pub fn open_wake(&self, agent: &Agent, key: &Identity, fired: &[Trigger], starts_tainted: bool, caps: &Caps) -> Result<Opened> {
        self.tx(|| {
            let why = self.whys(fired)?;
            let (digest, untaken) = self.digest_untaken(agent, key, why, starts_tainted, caps)?;
            let json = serde_json::to_string(&digest)?;
            let hash = self.hold_blob(json.clone().into_bytes());
            let mut refs = vec![agent.id.clone(), hash.clone()];
            // step 5b: a count not reached, whose timer did not run out, is not spent by a wake
            // it did not cause
            let caused = |id: &str| fired.iter().any(|t| matches!(t, Trigger::Count { sub, .. } | Trigger::Timer { sub, .. } if sub == id));
            refs.extend(self.live_subs(&agent.key)?.into_iter().filter(|s| s.count.is_none() || caused(&s.id)).map(|s| s.id));
            let named: HashSet<String> = refs.iter().cloned().collect();
            let causes = fired.iter().filter_map(|t| if let Trigger::Event { id, .. } = t { Some(id) } else { None });
            refs.extend(causes.filter(|id| !named.contains(*id)).take(TRIGGERS_NAMED).cloned());
            let op = Op::Wake { agent: agent.id.clone(), digest: hash, cursor: digest.cursor.clone() };
            let wake = self.write(&self.node, KERNEL_SPACE, None, Body::Text(serde_json::to_string(&op)?), &refs, &[], None, false)?;
            Ok(Opened { wake: wake.id, digest, json, untaken })
        })
    }

    /// Record that a session this node opened is over, and what it used, if anything is known.
    pub fn close_wake(&self, wake: &str, how: How, usage: &BTreeMap<String, u64>) -> Result<()> {
        self.close_wake_with(wake, how, usage, None)
    }

    /// The same, with the session's trace: it is stored under its hash, as a digest is, and
    /// the close record names it. Like a digest it is no event's body, so only a reader of the
    /// kernel's space can fetch it, and fetching it taints.
    pub fn close_wake_with(&self, wake: &str, how: How, usage: &BTreeMap<String, u64>, trace: Option<&serde_json::Value>) -> Result<()> {
        self.close_wake_metered(wake, how, usage, trace, &BTreeMap::new())
    }

    /// The same, with what the model proxy counted for the session (step 4).
    pub fn close_wake_metered(&self, wake: &str, how: How, usage: &BTreeMap<String, u64>, trace: Option<&serde_json::Value>, metered: &BTreeMap<String, u64>) -> Result<()> {
        self.tx(|| {
            let mut refs = vec![wake.to_string()];
            let trace = match trace {
                Some(trace) => Some(self.hold_blob(serde_json::to_vec(trace)?)),
                None => None,
            };
            refs.extend(trace.clone());
            let op = Op::Close { wake: wake.to_string(), how, usage: (!usage.is_empty()).then(|| usage.clone()), trace, metered: (!metered.is_empty()).then(|| metered.clone()) };
            self.write(&self.node, KERNEL_SPACE, None, Body::Text(serde_json::to_string(&op)?), &refs, &[], None, false)?;
            Ok(())
        })
    }

    /// The sessions this node opened, oldest first, each with how it was over, what it used and
    /// where its trace is, as its close record says.
    pub fn sessions(&self) -> Result<Vec<Sat>> {
        self.tx(|| {
            let sql = "SELECT w.id, w.agent, we.ms, (SELECT ce.event FROM closes c JOIN events ce ON ce.id = c.id WHERE c.wake = w.id AND c.by = w.by ORDER BY c.seq LIMIT 1),
                              w.seq, (SELECT c.seq FROM closes c WHERE c.wake = w.id AND c.by = w.by ORDER BY c.seq LIMIT 1), (SELECT a.key FROM agents a WHERE a.id = w.agent)
                       FROM wakes w JOIN events we ON we.id = w.id WHERE w.by = ?1 ORDER BY w.seq";
            // What the agent's key wrote between the two records, in the order the index keeps:
            // the node wrote all three itself, on one clock. Counted by where it went.
            let left = "SELECT COALESCE(SUM(e.space != ?2 AND e.space != ?5), 0), COALESCE(SUM(e.space = ?2), 0), COALESCE(SUM(e.id IN (SELECT id FROM subs)), 0)
                        FROM events e WHERE e.by = ?1 AND e.seq > ?3 AND (?4 IS NULL OR e.seq < ?4)";
            let mut q = self.conn.prepare_cached(sql)?;
            let mut rows = q.query(params![self.own])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let mut sat = Sat { wake: r.get(0)?, agent: r.get(1)?, opened_at: r.get::<_, i64>(2)? as u64, closed_at: None, how: None, usage: BTreeMap::new(), metered: BTreeMap::new(), trace: None, left: Left::default() };
                let (opened, closed, key): (i64, Option<i64>, Option<String>) = (r.get(4)?, r.get(5)?, r.get(6)?);
                if let Some(key) = key {
                    let (events, journal, armed): (i64, i64, i64) = self.conn.prepare_cached(left)?.query_row(params![key, sat.agent, opened, closed, KERNEL_SPACE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                    sat.left = Left { events: events as u64, journal: journal as u64, armed: armed as u64 };
                }
                if let Some(text) = r.get::<_, Option<String>>(3)? {
                    let close: crate::Event = serde_json::from_str(&text)?;
                    if let (Body::Text(body), at) = (&close.body, close.at) {
                        if let Ok(Op::Close { how, usage, trace, metered, .. }) = serde_json::from_str::<Op>(body) {
                            sat.closed_at = Some(at.0);
                            sat.how = Some(how);
                            sat.usage = usage.unwrap_or_default();
                            sat.metered = metered.unwrap_or_default();
                            sat.trace = trace;
                        }
                    }
                }
                out.push(sat);
            }
            Ok(out)
        })
    }

    /// A trace this node stored, by its hash.
    pub fn trace(&self, hash: &str) -> Result<Option<serde_json::Value>> {
        match self.store.get(hash)? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    /// What people have undone, oldest first: the record, what it names, whether that is an
    /// event or a spawn, who wrote it and when.
    pub fn undone(&self) -> Result<Vec<Undid>> {
        self.tx(|| {
            let mut q = self.conn.prepare_cached("SELECT u.id, u.undid, u.by, e.ms FROM undone u JOIN events e ON e.id = u.id ORDER BY u.seq")?;
            let rows: Vec<(String, String, String, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
            rows.into_iter()
                .map(|(id, of, by, ms)| {
                    // an agent record that made no agent was undone as nothing at all
                    let what = if self.agent(&of)?.is_some() && !self.made_agent(&of)? { "nothing" } else { self.undoable(&of)?.unwrap_or("event") };
                    Ok(Undid { what, id, of, by, at_ms: ms as u64 })
                })
                .collect()
        })
    }

    /// Is this a swarm in which nothing can happen until a person writes? Then each agent
    /// this node runs, with what it waits for. That is: no session is open, no agent has
    /// anything that wakes it (it has run, nothing it subscribed to has arrived, no person
    /// has named it), and none waits on a timer. Every agent then either armed nothing or
    /// waits for an event that only another agent or a person could write, and no agent is
    /// going to run. `None` when something can still happen, and when there is no agent.
    ///
    /// It says what is, from the log: not why. Two agents each waiting for the other's
    /// mention look like this, and so does a swarm whose work is done.
    pub fn stalled(&self) -> Result<Option<Vec<(Agent, String)>>> {
        let names: HashMap<String, String> = self.store.agent_keys()?.into_iter().map(|(name, key)| (key, name)).collect();
        // an agent whose key is elsewhere is another node's to run and to speak for
        self.stalled_among(|agent| names.contains_key(&agent.key))
    }

    /// The same, over the agents `runs` says this node runs. A look at a swarm from outside
    /// its node holds no key, and counts every agent.
    pub fn stalled_among(&self, runs: impl Fn(&Agent) -> bool) -> Result<Option<Vec<(Agent, String)>>> {
        self.tx(|| {
            if self.wakes()?.iter().any(|wake| wake.closed.is_none()) {
                return Ok(None);
            }
            let mut out = Vec::new();
            for agent in self.agents()? {
                if !runs(&agent) {
                    continue;
                }
                if !self.triggers_of(&agent, &agent.key)?.is_empty() {
                    return Ok(None);
                }
                let what = self.waits_for(&agent)?;
                out.push((agent, what));
            }
            Ok((!out.is_empty()).then_some(out))
        })
    }

    /// What an agent's live subscriptions wait for, in a few words. Its timers are not said.
    pub fn waits_for(&self, agent: &Agent) -> Result<String> {
        let subs = self.live_subs(&agent.key)?;
        let progress = self.triggers_counted(agent, &agent.key)?.1;
        let repeats = subs.iter().any(|sub| sub.repeat && sub.timer.is_some());
        let timed = subs.iter().any(|sub| sub.timer.is_some());
        // step 5b: "k of N" for the subscriptions that wait on a count
        let counts: Vec<String> = subs.iter().filter_map(|sub| sub.count.map(|n| format!("{} of {n}", progress.get(&sub.id).copied().unwrap_or(0).min(n)))).collect();
        let filters: Vec<Filter> = subs.into_iter().filter_map(|sub| sub.filter).collect();
        let named = lens::mention(&agent.key);
        let said = if counts.is_empty() { String::new() } else { format!(" ({})", counts.join(", ")) };
        Ok(if filters.is_empty() && repeats {
            format!("waits for its schedule{said}")
        } else if filters.is_empty() && timed {
            format!("waits for its timer{said}")
        } else if filters.is_empty() {
            "armed nothing".to_string()
        } else if filters.iter().all(|filter| filter.tags.contains(&named)) {
            format!("waits for a mention of it{said}")
        } else {
            format!("waits for an event that matches {}{said}", filters.iter().map(|f| serde_json::to_string(f).unwrap_or_default()).collect::<Vec<_>>().join(" or "))
        })
    }

    /// What the kernel can say to the writer of an event about one identity the event
    /// mentions: can this event wake it? Read from the same look the node takes to decide a
    /// wake (`triggers`), at this moment, and nothing else: no filter of anyone's, no space the
    /// writer cannot read and no wake is shown or changed. A saved post is not a wake: "yes"
    /// says the event is among what the node will wake the agent for, after the usual window
    /// and rest, and not that a session opened or that anyone will answer.
    pub fn mention_reach(&self, event: &crate::Event, to: &str) -> Result<MentionReach> {
        self.mention_reach_with(event, to, false)
    }

    pub(crate) fn mention_reach_with(&self, event: &crate::Event, to: &str, previews: bool) -> Result<MentionReach> {
        let reach = |wake, detail, why: &str| MentionReach { to: to.to_string(), wake, detail, why: why.to_string() };
        self.tx(|| {
            if to == event.by {
                return Ok(reach("no", Some("self"), "that is you: nobody is woken by what they wrote"));
            }
            if self.is_person(to)? {
                return Ok(reach("person", None, "a person: the kernel wakes agents, not people; a person reads where they choose"));
            }
            let Some(agent) = self.agent_of(to)? else {
                let undone: bool = self.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM agents WHERE key = ?1)")?.query_row([to], |r| r.get(0))?;
                return Ok(if undone { reach("no", Some("undone"), "it was undone and runs no more") } else { reach("unknown", None, "no agent or person this node knows has that identity") });
            };
            // the wakes this node writes are all it can speak for: an agent whose key is on
            // another node is that node's to wake
            if !self.store.agent_keys()?.iter().any(|(_, key)| key == to) {
                return Ok(reach("unknown", Some("other node"), "another node runs it: this node cannot say what wakes it"));
            }
            if !self.reach(to)?.iter().any(|r| r.read && r.id == event.space) {
                return Ok(reach("no", Some("cannot read"), "it cannot read this space, so this post reaches nobody there"));
            }
            let last = self.last_wake(&agent.id)?;
            if last.is_none() && !self.waits_first(&self.live_subs(to)?)? {
                return Ok(reach("yes", Some("pending"), "it has not run yet: its first wake is due and shows it what was written since its seed"));
            }
            let running = last.as_ref().is_some_and(|last| last.closed.is_none());
            let (triggers, _, counted) = self.triggers_seen(&agent, to)?;
            let fired = triggers.iter().any(|t| matches!(t, Trigger::Event { id, .. } if *id == event.id));
            if fired {
                return Ok(if running && self.is_person(&event.by)? {
                    // `steers`: what a person writes where a running agent reads rides on the
                    // result of its next kernel call
                    reach("yes", Some("running, steers"), "it is running now: a person's post is shown to it with the result of its next kernel call, and is a trigger for its next wake once this session is over")
                } else if running {
                    reach("yes", Some("running"), "it is running now; this post is a trigger for its next wake, once this session is over")
                } else {
                    reach("yes", None, "this post is a trigger for its next wake, after the node's usual window and rest; not yet a session, nor an answer")
                });
            }
            if let Some(&reached) = counted.get(&event.id) {
                return Ok(if reached && running {
                    reach("yes", Some("running, count met"), "it is running now. This post completes a count and triggers its next wake after the session ends")
                } else if reached {
                    reach("yes", Some("count met"), "this post completes a count it waits for: a trigger for its next wake")
                } else {
                    reach("counts", None, "this post counts toward a wake that waits for more events; alone it wakes nothing")
                });
            }
            // an event its last wake already started past: asked of an older post, as a view does
            let n: i64 = self.conn.prepare_cached("SELECT n FROM events WHERE id = ?1")?.query_row([&event.id], |r| r.get(0))?;
            if last.is_some_and(|last| (n as u64) < last.cursor.0.get(&event.by).copied().unwrap_or(0)) {
                return Ok(reach("passed", None, "it has been woken since this post: the post is behind that wake, and whether it was read the kernel cannot say"));
            }
            Ok(if running && previews {
                reach("not yet", Some("running"), "it is running now. An eligible post may appear as a preview on a tool reply. A new wake requires a matching subscription before it ends")
            } else if running {
                reach("not yet", Some("running"), "it is running now and is not shown an agent's post mid-session; nothing it has armed matches this. It wakes for this only if it subscribes for it before it ends")
            } else if self.live_subs(to)?.is_empty() {
                reach("no", Some("unarmed"), "it ended with nothing armed: only a person's mention, or one by its spawner or an agent it spawned, wakes it now")
            } else {
                reach("no", Some("armed elsewhere"), "it is armed, but not for this post; whatever wakes it next shows it this mention")
            })
        })
    }

    /// Agents that have run, are not running, and have nothing armed: nothing will wake them
    /// again unless someone subscribes for them.
    pub fn unarmed(&self) -> Result<Vec<Agent>> {
        self.tx(|| {
            let mut out = Vec::new();
            for agent in self.agents()? {
                let over = self.last_wake(&agent.id)?.is_some_and(|w| w.closed.is_some());
                if over && self.live_subs(&agent.key)?.is_empty() {
                    out.push(agent);
                }
            }
            Ok(out)
        })
    }

    /// What people wrote, past a cursor, in the spaces a key can read: for a session that is
    /// running, so that a steer reaches it on its next call. The kernel's space is not among
    /// them: a record there is not something said to anyone, and a person's housekeeping must
    /// not stand in the way of what the person says.
    pub fn steers(&self, key: &Identity, cursor: &Cursor) -> Result<(Vec<Shown>, Cursor)> {
        self.tx(|| {
            let spaces: Vec<String> = self.reach(&key.id())?.into_iter().filter(|r| r.read).map(|r| r.id).collect();
            if spaces.is_empty() {
                return Ok((Vec::new(), cursor.clone()));
            }
            let filter = Filter { spaces, origin: Some(Origin::Person), ..Filter::default() };
            let (found, next) = self.session(key.clone()).query(&filter, cursor, 64)?;
            Ok((found.iter().map(|f| self.show(f)).collect::<Result<_>>()?, next))
        })
    }

    /// Experimental, off unless the node is told (`Options::peer_notices`): what other agents
    /// wrote that names a running key, past a cursor, at most `limit` of them. Asked as the
    /// key, of the spaces it can read at this moment, excluding undone events. Only clean events: a preview of outside content would carry it into a
    /// clean session, so such a mention waits for the agent's next wake as it does today. A
    /// person's post is a steer and is left to `steers`; the key's own posts are not news.
    pub fn peer_mentions(&self, key: &Identity, cursor: &Cursor, limit: usize) -> Result<(Vec<Shown>, Cursor)> {
        self.tx(|| {
            let spaces: Vec<String> = self.reach(&key.id())?.into_iter().filter(|r| r.read).map(|r| r.id).collect();
            if spaces.is_empty() || limit == 0 {
                return Ok((Vec::new(), cursor.clone()));
            }
            let me = key.id();
            let filter = Filter { spaces, tags: vec![lens::mention(&me)], tainted: Some(false), ..Filter::default() };
            let (found, next) = self.session(key.clone()).query(&filter, cursor, limit)?;
            let mut peers = Vec::new();
            let mut agent = self.conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM agents a JOIN proofs p ON p.agent = a.id AND p.by = a.key WHERE a.key = ?1)")?;
            for f in found {
                if f.origin != Origin::Person && f.event.by != me && agent.query_row([&f.event.by], |row| row.get::<_, bool>(0))? {
                    peers.push(self.show(&f)?);
                }
            }
            Ok((peers, next))
        })
    }

    /// Step 6i: emergent communication and delegation topology of the live swarm, built strictly
    /// from kernel-observed envelopes (agents, grants, non-journal spaces, and `@<key>` mention
    /// edges). Zero untrusted bodies are read, so calling this never taints.
    pub fn topology(&self) -> Result<serde_json::Value> {
        use serde_json::json;
        self.tx(|| {
            let agents = self.agents()?;
            let agent_keys: HashSet<&str> = agents.iter().map(|a| a.key.as_str()).collect();
            let journals: HashSet<&str> = agents.iter().map(|a| a.id.as_str()).collect();

            // Count directed `@mention` edges between live agents across non-kernel, non-journal spaces.
            let mut edges: BTreeMap<(String, String), (u64, BTreeMap<String, u64>)> = BTreeMap::new();
            {
                let mut q = self.conn.prepare_cached(
                    "SELECT e.by, t.tag, e.space
                     FROM events e
                     JOIN tags t ON t.seq = e.seq
                     WHERE e.space != ?1
                       AND t.tag LIKE '@%'
                       AND e.id NOT IN (SELECT undid FROM undone)",
                )?;
                let mut rows = q.query([crate::event::KERNEL_SPACE])?;
                while let Some(r) = rows.next()? {
                    let from: String = r.get(0)?;
                    let tag: String = r.get(1)?;
                    let space: String = r.get(2)?;
                    if journals.contains(space.as_str()) {
                        continue;
                    }
                    let Some(to) = tag.strip_prefix('@') else { continue };
                    if !agent_keys.contains(from.as_str()) || !agent_keys.contains(to) || from == to {
                        continue;
                    }
                    let entry = edges.entry((from, to.to_string())).or_insert_with(|| (0, BTreeMap::new()));
                    entry.0 += 1;
                    *entry.1.entry(space).or_default() += 1;
                }
            }

            // Root-spawned leads (spawned by a person, not by another agent).
            let leads: Vec<String> = agents.iter().filter(|a| !agent_keys.contains(a.by.as_str())).map(|a| a.key.clone()).collect();
            let lead_set: HashSet<&str> = leads.iter().map(String::as_str).collect();

            // Primary coordinator for each non-lead agent: who messaged it most (tie-break by spawner).
            let mut primary_sender: BTreeMap<String, String> = BTreeMap::new();
            for a in &agents {
                if lead_set.contains(a.key.as_str()) {
                    continue;
                }
                let mut best: Option<(&str, u64)> = None;
                for ((from, to), (count, _)) in &edges {
                    if to == &a.key && best.is_none_or(|(_, c)| *count > c) {
                        best = Some((from.as_str(), *count));
                    }
                }
                if let Some((from, _)) = best {
                    primary_sender.insert(a.key.clone(), from.to_string());
                } else if agent_keys.contains(a.by.as_str()) {
                    primary_sender.insert(a.key.clone(), a.by.clone());
                }
            }

            // Count spawned children & messaged direct reports per agent.
            let mut spawned_children: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for a in &agents {
                if agent_keys.contains(a.by.as_str()) {
                    spawned_children.entry(a.by.clone()).or_default().push(a.key.clone());
                }
            }
            let mut direct_reports: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (agent_key, boss) in &primary_sender {
                direct_reports.entry(boss.clone()).or_default().push(agent_key.clone());
            }

            // Emergent or delegated sub-leads: non-root agents that spawned >=1 live child OR
            // became the primary messenger to >=2 peers.
            let mut sub_leads = Vec::new();
            for a in &agents {
                if lead_set.contains(a.key.as_str()) {
                    continue;
                }
                let kids = spawned_children.get(&a.key).map_or(0, Vec::len);
                let reports = direct_reports.get(&a.key).map_or(0, Vec::len);
                if kids >= 1 || reports >= 2 {
                    sub_leads.push(json!({
                        "key": a.key,
                        "label": self.clean_label(&a.key)?,
                        "spawned_children": kids,
                        "direct_reports": reports,
                    }));
                }
            }

            // Active non-journal spaces with event & distinct-writer counts.
            let mut space_rows = Vec::new();
            {
                let mut q = self.conn.prepare_cached(
                    "SELECT s.id, s.name,
                            (SELECT COUNT(*) FROM events e WHERE e.space = s.id AND e.id NOT IN (SELECT undid FROM undone)),
                            (SELECT COUNT(DISTINCT e.by) FROM events e WHERE e.space = s.id AND e.id NOT IN (SELECT undid FROM undone)),
                            EXISTS(SELECT 1 FROM events e WHERE e.id = s.id AND e.origin != 'outside' AND NOT e.tainted)
                     FROM spaces s
                     WHERE s.id != ?1 AND s.id NOT IN (SELECT id FROM agents)
                     ORDER BY s.name, s.id",
                )?;
                let mut rows = q.query([crate::event::KERNEL_SPACE])?;
                while let Some(r) = rows.next()? {
                    let id: String = r.get(0)?;
                    let raw_name: String = r.get(1)?;
                    let count: i64 = r.get(2)?;
                    let writers: i64 = r.get(3)?;
                    let clean: bool = r.get(4)?;
                    space_rows.push(json!({
                        "id": id,
                        "name": if clean { raw_name } else { String::new() },
                        "events": count,
                        "writers": writers,
                    }));
                }
            }

            // Per-agent node summary (clean labels/model/effort & shared spaces only).
            let mut agent_nodes = Vec::new();
            for a in &agents {
                let clean = self.spawn_is_clean(&a.key)?;
                let can_spawn = self.holds_any_spawn(&a.key)?;
                let can_pass_spawn = self.spawn_grant_for(&a.key, None, true, false)?.is_some();
                let can_space = self.grant_for(&a.key, What::Space, None, false)?.is_some();
                let spaces: Vec<serde_json::Value> = self
                    .reach(&a.key)?
                    .into_iter()
                    .filter(|r| r.id != a.id && r.id != crate::event::KERNEL_SPACE)
                    .map(|r| json!({ "id": r.id, "name": r.name, "read": r.read, "write": r.write }))
                    .collect();
                agent_nodes.push(json!({
                    "id": a.id,
                    "key": a.key,
                    "label": if clean { a.label.as_deref() } else { None },
                    "body": a.body,
                    "model": if clean { a.model.as_deref() } else { None },
                    "effort": if clean { a.effort.as_deref() } else { None },
                    "spawned_by": a.by,
                    "primary_coordinator": primary_sender.get(&a.key),
                    "can_spawn": can_spawn,
                    "can_pass_spawn": can_pass_spawn,
                    "can_create_space": can_space,
                    "spaces": spaces,
                }));
            }

            let edge_rows: Vec<serde_json::Value> = edges
                .into_iter()
                .map(|((from, to), (count, by_space))| {
                    json!({
                        "from": from,
                        "to": to,
                        "count": count,
                        "spaces": by_space,
                    })
                })
                .collect();

            let shape = if agents.len() <= 1 {
                "solo"
            } else if !sub_leads.is_empty() {
                "tiered"
            } else if space_rows.len() > 3 {
                "clustered"
            } else {
                "flat"
            };

            Ok(json!({
                "shape": shape,
                "agent_count": agents.len(),
                "leads": leads,
                "sub_leads": sub_leads,
                "agents": agent_nodes,
                "edges": edge_rows,
                "spaces": space_rows,
            }))
        })
    }
}

/// The most rows of the table of what a spawner is owed.
const OWED_ROWS: usize = 30;

/// The last `https://github.com/<owner>/<repo>/pull/<n>` link in text, if any.
fn pull_request_link(text: &str) -> Option<String> {
    const HEAD: &str = "https://github.com/";
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let mut found = None;
    for (at, _) in text.match_indices(HEAD) {
        let rest = &text[at + HEAD.len()..];
        let mut parts = rest.splitn(4, '/');
        let Some(owner) = parts.next() else { continue };
        let (repo, kind, tail) = (parts.next().unwrap_or(""),parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if !owner.is_empty() && owner.chars().all(ok) && !repo.is_empty() && repo.chars().all(ok) && kind == "pull" && !digits.is_empty() {
            found = Some(format!("{HEAD}{owner}/{repo}/pull/{digits}"));
        }
    }
    found
}

#[cfg(test)]
mod owed_tests {
    use super::pull_request_link;

    #[test]
    fn finds_the_last_pull_request_link() {
        let t = r#"see https://github.com/a/b/pull/3 and now https://github.com/rig-xyz/ekip/pull/41/files, not https://github.com/a/b/issues/9"#;
        assert_eq!(pull_request_link(t).as_deref(), Some("https://github.com/rig-xyz/ekip/pull/41"));
        assert_eq!(pull_request_link("https://github.com/a/b/issues/9"), None);
        let m = "bad https://github.com/ then https://github.com/x https://github.com/a/b/pull/7";
        assert_eq!(pull_request_link(m).as_deref(), Some("https://github.com/a/b/pull/7"));
    }
}
