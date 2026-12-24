//! The kernel of one node, and the calls a caller makes through a session.

use crate::event::{blob_id, is_hash, At, BlobRef, Body, Draft, Event, Identity, Origin, Verdict, KERNEL_SPACE, MAX_SAFE};
use crate::index::DUMP;
use crate::store::{self, Store};
use crate::{bad, Error, Refusal, Result, FORMAT};
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// The name of a space is at most this many bytes.
pub const SPACE_NAME_MAX: usize = 128;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Text bodies up to this many bytes stay in the line. Longer ones, and all bytes, go to the
/// blob store and the line carries their hash.
pub const INLINE_MAX: usize = 4096;
/// Step 6d: how many spaces an agent may make, when its grant names no cap.
pub const SPACES_PER_AGENT: u64 = 8;
/// Step 6d: how many spaces agents may make in a swarm, all of them together.
pub const SPACES_BY_AGENTS_MAX: u64 = 64;
/// Step 5b: the largest count a subscription may wait for.
pub const COUNT_MAX: u64 = 256;
/// How many counted subscriptions of one key may wait at once. A count outlives the session
/// that armed it, so without a cap one session could arm a ladder of later wakes.
pub const COUNTS_LIVE_MAX: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rule {
    Open,
    Private,
}

impl Rule {
    pub fn as_str(self) -> &'static str {
        match self {
            Rule::Open => "open",
            Rule::Private => "private",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    Root,
    Read,
    Write,
    /// Create agents. Like root it names no space.
    Spawn,
    /// Step 6d: make spaces, up to a cap. Given by a person who holds root, never passed on.
    Space,
}

impl What {
    pub fn as_str(self) -> &'static str {
        match self {
            What::Root => "root",
            What::Read => "read",
            What::Write => "write",
            What::Spawn => "spawn",
            What::Space => "space",
        }
    }
    pub(crate) fn parse(s: &str) -> What {
        match s {
            "root" => What::Root,
            "read" => What::Read,
            "spawn" => What::Spawn,
            "space" => What::Space,
            _ => What::Write,
        }
    }
    /// Root and spawn are held on the swarm, read and write on one space.
    pub fn on_a_space(self) -> bool {
        matches!(self, What::Read | What::Write)
    }
}

/// The kernel's own records: the body of an event in the kernel's space, as JSON. This is the
/// whole set for format 2: the five records of step 1, the four of step 2a (agent, lens,
/// wake, close), and `undo`, added in step 3a. A body that is none of these is not a valid event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Op {
    /// The first event of a swarm. Its writer is a person and holds the root grant.
    Root { format: u64 },
    /// A person names another key as a person. `via` is the record that makes the writer one.
    Person { key: String },
    Space {
        name: String,
        rule: Rule,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    Grant {
        to: String,
        what: What,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        space: Option<String>,
        pass: bool,
        /// On a spawn grant: the only bodies its holder may create agents for. Absent: any.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        bodies: Option<Vec<String>>,
        /// Step 6d: on a spawn grant, `true`: its holder may also make script bodies (`agent`
        /// with `script`). Absent: it may not. Passed on only by a grant that says so.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        scripts: Option<bool>,
        /// Step 6d: on a space grant, how many spaces its holder may make. Absent: `SPACES_PER_AGENT`.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        spaces: Option<u64>,
    },
    /// A filter, a timer, or both: with no filter it is a timer alone, and no event fires it.
    /// The grants that let the writer read the spaces the filter names are in the event's `refs`.
    Subscribe {
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        filter: Option<Filter>,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        timer: Option<u64>,
        /// From where the filter matches. Absent: from the writer's last wake.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        /// Step 4: `true` when no wake spends it. Its filter goes on matching, from the
        /// writer's last wake, and its timer fires again that long after each wake that named
        /// it. It carries no cursor. Absent: a wake spends it, as before.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        repeat: Option<bool>,
        /// Step 5b: with a filter, the subscription fires once this many distinct events past its
        /// cursor match it, 1 to `COUNT_MAX`; with a timer as well, whichever comes first. A wake
        /// it did not cause leaves it armed. It does not repeat. Format 3 only.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        count: Option<u64>,
    },
    /// Step 4: a repeating subscription, or any other, stops. Written by the subscription's
    /// writer, which names it in `refs`; or by a person, with `via` the record that makes the
    /// writer one and a root grant it holds in `refs`.
    Unsubscribe { of: String },
    /// Step 4: what the swarm may spend in a day, in millionths of a dollar at list price, as
    /// counted by the model proxy. The day starts `day_starts` minutes after midnight UTC. No
    /// new session opens once less than `reserve` is left. Written by a person who holds root,
    /// like an undo. The latest in the merged order counts.
    Ceiling { per_day: u64, day_starts: u64, reserve: u64 },
    /// Format 4: there is no ceiling, from here until a later `ceiling`. Written as one is.
    #[serde(rename = "no_ceiling")]
    NoCeiling {},
    /// Step 6c: the tokens the swarm may use in a day, as its harnesses report them. Written by
    /// a person who holds root; the latest counts. Past it, only a session a person caused opens.
    Budget { per_day: u64 },
    /// Step 4: a key whose events this node stamps `outside`: something that brings in what
    /// happened beyond the log, such as a watched folder. Written by a person who holds root,
    /// like an undo.
    Adapter { key: String },
    /// A proposal for an agent: a key, the name of the body that runs it, and its seed. `via`
    /// is a spawn grant or a root grant held by the writer. It makes nothing by itself: the key
    /// it names has to answer with a `key` record. Step 5b: a label, a name for reading that
    /// the writer chose (`agent::label_ok`), only in a swarm of format 3. Never an address.
    Agent {
        key: String,
        body: String,
        seed: String,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Step 6d: a script body: the hash of a stored item the writer could fetch, run by the
        /// interpreter `body` names, as a node declared it. The writer's grant says `scripts`.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        script: Option<String>,
        /// Step 6h: optional per-agent model override (runs under the same body sandbox/proxy).
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Step 6h: optional per-agent reasoning effort override (`low`, `medium`, `high`, `max`).
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Open by default, slice 3: the agent runs sealed, and only sealed. Written only as
        /// `true`. A writer that is an agent recorded sealed writes only agent records that say
        /// it too: a child is never more open than its parent (the index refuses the others).
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        sealed: Option<bool>,
        /// Open by default, slice 3: `false`: the agent gets no worktree of its own, even on a
        /// body marked as writing, and works in the project as a reader. Written only when given.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        writes: Option<bool>,
    },
    /// Written with the key an agent record names, and naming that record as `via`: the proof
    /// that whoever wrote the agent record holds the key, or that its holder agrees. From here
    /// on the agent exists, and the agent record is its journal: a private space whose id is
    /// the agent record's id and whose owner is this writer.
    Key { agent: String },
    /// What its writer wants to see at a wake. Declarative, never code.
    Lens { filters: Vec<Filter>, rank: Vec<crate::lens::Rank>, limit: u64, journal: u64 },
    /// Written by a node when it opens a session for an agent: the agent's record, the hash of
    /// the digest it was handed, and how far the log had been read when the digest was built.
    /// `refs` name the agent's record, the digest, the subscriptions this wake spends, and the
    /// events that caused it.
    Wake { agent: String, digest: String, cursor: String },
    /// Written by a node when a session it opened is over. `refs` name the wake, and the trace
    /// when there is one. `usage` is what the session used, as whole numbers by name: nothing
    /// reads it yet.
    Close {
        wake: String,
        how: crate::agent::How,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        usage: Option<BTreeMap<String, u64>>,
        /// The hash of the session's trace, stored like a digest and named in `refs`: what the
        /// body's harness reported of what it did, and where the body tried to go.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        trace: Option<String>,
        /// Step 4: what the model proxy counted for the session, by name, as whole numbers:
        /// kept apart from `usage`, which is what the body says. `cost` is in millionths of a
        /// dollar at list price, and is what the ceiling counts.
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        metered: Option<BTreeMap<String, u64>>,
    },
    /// A person takes back a free action: an event in a space, or a spawn (by the id of the
    /// agent's record). `via` is the record that makes the writer a person; `refs` name what is
    /// undone and a root grant the writer holds. Nothing is removed and nothing becomes
    /// invalid: what an undo does is a rule about what counts in the end (`index.rs`).
    Undo { of: String },
    /// Step 5: an outbox. Events in `space` tagged `do:<kind>` are actions that reach outside,
    /// carried by the adapter whose key is `key`, each kind with its base hold and whether the
    /// adapter can take it back (`holds.rs`). Written by a person who holds root; `refs` name
    /// the space and a root grant.
    Outbox { key: String, space: String, kinds: Vec<crate::holds::Kind> },
    /// Step 5: the node's decision on one action: its tier, and until when it waits (for its
    /// window, or for an answer). `refs` name the action and the outbox. Counts only on the
    /// node that wrote it, like a wake.
    Hold { act: String, outbox: String, kind: String, tier: crate::holds::Tier, until: u64 },
    /// Step 5: a person's answer to a hold. `shown` is the hash of the action's body as the
    /// person was shown it. By a person who holds root; `refs` name the hold and a root grant.
    /// The first answer to a hold counts.
    Answer { hold: String, say: crate::holds::Say, shown: String },
    /// Step 5: the node releases an action to its adapter, or, with `inverse`, asks the
    /// adapter to take it back. `refs` name the action and its hold. Counts only on the node
    /// that wrote it.
    Go { act: String, hold: String, kind: String, inverse: bool },
    /// Step 5: the adapter did what a `go` asked, or failed. `via` is the outbox record whose
    /// key wrote it; `refs` name the go. `outside` is what the outside calls it, if anything.
    Done {
        go: String,
        ok: bool,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        outside: Option<String>,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Step 5: a person loosens a kind of action of an outbox to `tier`, which `decide` reads
    /// in place of the declared one until a no or an undo moves it back. Written by a person
    /// who holds root; `refs` name the outbox and a root grant. Not valid for a kind with no
    /// inverse.
    Promote { outbox: String, kind: String, tier: crate::holds::Tier },
    /// A person declares the kinds of an outbox anew: the whole list, which replaces the one
    /// it had. A kind's hold is then read from this list (its base tier, and whether the
    /// adapter can take it back); what its record says (promotes, noes, undos) still counts.
    /// Written by a person who holds root; `refs` name the outbox and a root grant.
    Kinds { outbox: String, kinds: Vec<crate::holds::Kind> },
    /// Step 5: an open space becomes gated. Every event in it is a claim, and the node runs the
    /// check named `check` (a command a person declared on the node, run sealed) on each.
    /// Written by a person who holds root; `refs` name the space and a root grant.
    Gate { space: String, check: String },
    /// Step 5: a claim passed its gate's check, written by the node, `refs` naming the claim
    /// and the gate; or, with no gate, a person who holds root signs off one artifact (an event
    /// in a space, or an agent's record), `via` the person record and `refs` the artifact and
    /// a root grant. From here on the artifact reads as admitted and untainted: on the node that
    /// wrote a gate's admit, and on every node for a person's.
    Admit {
        claim: String,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        score: Option<String>,
    },
    /// Step 5: a claim failed its gate's check, or the check could not finish. `refs` name the
    /// claim and the gate. Step 6a: and the blob of what the check printed, when its entry
    /// keeps it: the claim's writer and a person may read it.
    Refuse {
        claim: String,
        gate: String,
        why: String,
        #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
}

/// A filter over the envelope. Every field that is set must match. An empty filter matches
/// every event the caller may read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// Any of these spaces. Empty: every space the caller can read.
    #[serde(rename = "in", default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<String>,
    /// Any of these writers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by: Vec<String>,
    /// All of these tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Events that name this hash in `refs`.
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub refs: Option<String>,
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// `false`: clean events only, neither tainted nor from outside. `true`: the others.
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

impl Filter {
    /// Spaces are the kernel's or ids, writers are identities, a reference is a hash.
    pub fn well_formed(&self) -> bool {
        self.spaces.iter().all(|s| s == KERNEL_SPACE || is_hash(s)) && self.by.iter().all(|b| is_hash(b)) && self.refs.as_deref().is_none_or(is_hash)
    }
}

/// How far a reader has read: for each writer, how many lines of its file are behind it.
/// A single position in the merged order would skip events that arrive later with an earlier
/// clock; a count per writer cannot, and it is rebuilt from the files alone.
/// Written as `writer:count,writer:count`, and the empty string is the beginning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor(pub BTreeMap<String, u64>);

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.iter().map(|(by, n)| format!("{by}:{n}")).collect::<Vec<_>>().join(","))
    }
}

impl std::str::FromStr for Cursor {
    type Err = Error;
    fn from_str(s: &str) -> Result<Cursor> {
        let mut out = BTreeMap::new();
        for part in s.split(',').filter(|p| !p.is_empty()) {
            let pair = part.split_once(':').and_then(|(by, n)| Some((by.to_string(), n.parse().ok()?)));
            let Some((by, n)) = pair.filter(|(by, _)| is_hash(by)) else { return bad("not a cursor") };
            out.insert(by, n);
        }
        Ok(Cursor(out))
    }
}

/// An event as a query returns it: what the writer signed, and the stamp as this node counts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Found {
    pub event: Event,
    pub origin: Origin,
    pub tainted: bool,
    /// A person took this event back. Only ever set on an event that was asked for by its id,
    /// or by a query that asks for undone events too: no other query returns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone: Option<Undone>,
    /// Numeric score recorded by this node's gate check when the event was admitted, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<String>,
}

/// Who took an event or a spawn back, and the record that says so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Undone {
    pub by: String,
    pub id: String,
}

/// One stored item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Item {
    Event(Found),
    Blob(Vec<u8>),
}

/// What a caller hands to `emit` as the body.
pub enum Content {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<&str> for Content {
    fn from(s: &str) -> Content {
        Content::Text(s.to_string())
    }
}
impl From<String> for Content {
    fn from(s: String) -> Content {
        Content::Text(s)
    }
}
impl From<Vec<u8>> for Content {
    fn from(b: Vec<u8>) -> Content {
        Content::Bytes(b)
    }
}

/// How a kernel is set up, where the defaults do not fit: tests, and a second node of a swarm
/// on the same account.
pub struct Setup {
    /// The wall clock, in milliseconds since 1970.
    pub clock: Box<dyn Fn() -> u64>,
    /// Where this node keeps its keys and what it has seen. Default: the user's state folder,
    /// under the swarm's root id. Never inside the swarm's folder.
    pub state: Option<PathBuf>,
}

impl Default for Setup {
    fn default() -> Setup {
        Setup { clock: Box::new(wall_clock), state: None }
    }
}

pub fn wall_clock() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

type Heads = BTreeMap<String, (u64, String)>;

/// What a call has produced and not yet put on disk. It gets there when the outermost call
/// succeeds, and is dropped when any call around it fails.
#[derive(Default)]
struct Held {
    /// Lines for writers' files, in the order they were written: writer, line.
    lines: Vec<(String, String)>,
    /// Blobs: hash, bytes.
    blobs: Vec<(String, Vec<u8>)>,
    /// An event was written that is not the last in the merged order.
    out_of_order: bool,
}

pub struct Kernel {
    /// Local interpretation of a daily token budget. Never written to the log.
    pub budget_basis: crate::usage::Basis,
    pub store: Store,
    pub(crate) conn: Connection,
    pub(crate) node: Identity,
    /// The node whose stamps and wake records count as this node's: this node, or, for a
    /// kernel opened only to look (`Kernel::view`), the node that ran the swarm.
    pub(crate) own: String,
    pub(crate) root: String,
    pub(crate) clock: Box<dyn Fn() -> u64>,
    /// How many calls deep we are. Zero: no transaction is open.
    depth: Cell<u32>,
    held: RefCell<Held>,
    /// The heads file, read once per transaction and written back with it when it changed.
    heads: RefCell<Option<(Heads, bool)>>,
}

impl Kernel {
    fn assemble(store: Store, root: String, clock: Box<dyn Fn() -> u64>) -> Result<Kernel> {
        let node = store.node_key()?;
        let conn = Connection::open(store.index_path())?;
        conn.busy_timeout(Duration::from_secs(30))?;
        // The index is a cache of the files: it is never the only copy, so it is not synced to disk.
        conn.pragma_update(None, "synchronous", "OFF")?;
        let own = node.id();
        let kernel = Kernel { budget_basis: Default::default(), store, conn, node, own, root, clock, depth: Cell::new(0), held: RefCell::default(), heads: RefCell::new(None) };
        kernel.create_tables()?;
        Ok(kernel)
    }

    /// Start a swarm in `folder`: a key for this node, a key for the person under the local
    /// name `person`, and the root event, which that person signs.
    pub fn init(folder: &Path, person: &str) -> Result<Kernel> {
        Kernel::init_with(folder, person, Setup::default())
    }

    pub fn init_with(folder: &Path, person: &str, setup: Setup) -> Result<Kernel> {
        let dir = store::dir_in(folder);
        if dir.join("root").exists() {
            return bad(format!("{} already holds a swarm", dir.display()));
        }
        // The swarm is named by the id of its first event, so that event is made before anything
        // is on disk: its id says where this node keeps the keys.
        let who = Identity::generate();
        let Some(at) = At::default().tick((setup.clock)()) else { return bad("the wall clock is out of range") };
        let body = Body::Text(serde_json::to_string(&Op::Root { format: FORMAT })?);
        let first = Event::sign(&who, Draft { at, via: None, space: KERNEL_SPACE.to_string(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body });
        let store = Store::new(dir, &first.id, setup.state)?;
        store.create(&first.id)?;
        store.save_key(person, &who)?;
        let kernel = Kernel::assemble(store, first.id.clone(), setup.clock)?;
        kernel.admit(first, false)?;
        Ok(kernel)
    }

    /// Set up a second node of an existing swarm, named by its root. The node starts with no
    /// log: the writers' files arrive by whatever carries them (a later step).
    pub fn join(folder: &Path, root: &str) -> Result<Kernel> {
        Kernel::join_with(folder, root, Setup::default())
    }

    pub fn join_with(folder: &Path, root: &str, setup: Setup) -> Result<Kernel> {
        let dir = store::dir_in(folder);
        if dir.join("root").exists() {
            return bad(format!("{} already holds a swarm", dir.display()));
        }
        if !is_hash(root) {
            return bad("a swarm is named by the id of its root event");
        }
        let store = Store::new(dir, root, setup.state)?;
        store.create(root)?;
        Kernel::assemble(store, root.to_string(), setup.clock)
    }

    /// Open the swarm in `folder` or the nearest folder above it. Refused when the swarm is
    /// written in a format this build does not read.
    pub fn open(folder: &Path) -> Result<Kernel> {
        Kernel::open_with(folder, Setup::default())
    }

    pub fn open_with(folder: &Path, setup: Setup) -> Result<Kernel> {
        let Some(dir) = store::find(folder) else { return bad(format!("no swarm in {} or above it", folder.display())) };
        let root = store::root_of(&dir)?;
        let kernel = Kernel::assemble(Store::new(dir, &root, setup.state)?, root, setup.clock)?;
        // reads the files if the index is behind them, which is where an unknown format shows
        kernel.inspect(|| Ok(()))?;
        Ok(kernel)
    }

    /// Open the swarm in `folder` only to look at it, as the node `own` sees it: its stamps are
    /// believed and its wakes are the sessions. Nothing of the user's state folder is read: no
    /// key, no secret, no record of what a node has seen. The index is in memory, so the
    /// swarm's own index is not touched, and what the kernel would remember goes to `scratch`,
    /// an empty folder of the caller's. The kernel's key is made for this and never kept, and
    /// nothing here writes to the log: a view is for reading.
    pub fn view(folder: &Path, scratch: PathBuf, own: Option<&str>) -> Result<Kernel> {
        let Some(dir) = store::find(folder) else { return bad(format!("no swarm in {} or above it", folder.display())) };
        let root = store::root_of(&dir)?;
        let store = Store::new(dir, &root, Some(scratch))?;
        let node = Identity::generate();
        let own = own.map(String::from).unwrap_or_else(|| node.id());
        let conn = Connection::open_in_memory()?;
        let kernel = Kernel { budget_basis: Default::default(), store, conn, node, own, root, clock: Box::new(wall_clock), depth: Cell::new(0), held: RefCell::default(), heads: RefCell::new(None) };
        kernel.create_tables()?;
        kernel.inspect(|| Ok(()))?;
        Ok(kernel)
    }

    /// Run `f` as one call: everything in it happens, or nothing does. Calls inside `f` join it,
    /// which is also how many events are written quickly.
    pub fn batch<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.tx(f)
    }

    /// Every call runs in here. The outermost one opens a transaction on the index, brings the
    /// index up to date with the files, and on success puts what the call produced on disk.
    /// A call inside another is a savepoint: when it fails, what it did is undone, in the index
    /// and in what is held for the files, and the call around it may go on.
    pub(crate) fn tx<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.depth.get() == 0 {
            return self.locked(|| self.sync().and_then(|_| f()));
        }
        let mark = {
            let held = self.held.borrow();
            (held.lines.len(), held.blobs.len(), held.out_of_order)
        };
        self.conn.execute_batch("SAVEPOINT call")?;
        self.depth.set(self.depth.get() + 1);
        let out = f();
        self.depth.set(self.depth.get() - 1);
        if out.is_err() {
            self.conn.execute_batch("ROLLBACK TO call")?;
            let mut held = self.held.borrow_mut();
            held.lines.truncate(mark.0);
            held.blobs.truncate(mark.1);
            held.out_of_order = mark.2;
        }
        self.conn.execute_batch("RELEASE call")?;
        out
    }

    fn locked<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        self.depth.set(1);
        let mut out = f();
        let held = self.held.take();
        if out.is_ok() {
            if let Err(e) = self.release(held) {
                out = Err(e);
            }
        }
        self.heads.replace(None);
        self.depth.set(0);
        self.conn.execute_batch(if out.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        out
    }

    /// Put on disk what a finished call produced: blobs, then lines, then what the node has
    /// now seen. A call that was refused never gets here, so it leaves no trace in any file.
    fn release(&self, held: Held) -> Result<()> {
        for (_, bytes) in &held.blobs {
            self.store.put(bytes)?;
        }
        self.release_lines(held.lines)?;
        if held.out_of_order {
            self.rebuild_inner()?;
        }
        // what the node has seen is written before the index commits: it may only ever be
        // behind the files, never ahead of them
        if let Some((heads, true)) = self.heads.take() {
            self.store.set_heads(&heads)?;
        }
        Ok(())
    }

    /// Bytes a call produced, to be stored when the call succeeds.
    pub(crate) fn hold_blob(&self, bytes: Vec<u8>) -> String {
        let hash = blob_id(&bytes);
        self.held.borrow_mut().blobs.push((hash.clone(), bytes));
        hash
    }

    pub(crate) fn hold_line(&self, by: &str, line: String, out_of_order: bool) {
        let mut held = self.held.borrow_mut();
        held.lines.push((by.to_string(), line));
        held.out_of_order |= out_of_order;
    }

    /// Like `tx`, for looking at a log whose files went backwards: it answers anyway.
    fn inspect<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.depth.get() > 0 {
            return f();
        }
        self.locked(|| self.refresh().and_then(|_| f()))
    }

    pub(crate) fn heads(&self) -> Result<Heads> {
        if self.heads.borrow().is_none() {
            self.heads.replace(Some((self.store.heads()?, false)));
        }
        Ok(self.heads.borrow().as_ref().map(|h| h.0.clone()).unwrap_or_default())
    }

    pub(crate) fn set_heads(&self, heads: Heads) {
        let changed = self.heads.borrow().as_ref().is_none_or(|h| h.0 != heads || h.1);
        self.heads.replace(Some((heads, changed)));
    }

    /// The node has now seen this writer's chain up to this event.
    pub(crate) fn saw(&self, by: &str, count: u64, head: &str) -> Result<()> {
        self.heads()?;
        if let Some((heads, changed)) = self.heads.borrow_mut().as_mut() {
            heads.insert(by.to_string(), (count, head.to_string()));
            *changed = true;
        }
        Ok(())
    }

    /// Throw the index away and build it again from the writers' files. An error afterwards
    /// means a file no longer holds what this node has seen of its writer; the index is rebuilt
    /// all the same, so `rejected` and `lost` can say what is wrong.
    pub fn rebuild(&self) -> Result<()> {
        self.locked(|| self.rebuild_inner())?;
        self.locked(|| self.damaged())
    }

    /// Forget what this node has seen of one writer and take that writer's file as it is. For
    /// a person to decide, after a file was lost for good. Every other writer is still held to
    /// what the node has seen of it, so the error that remains, if any, is theirs.
    pub fn accept(&self, by: &str) -> Result<()> {
        self.locked(|| {
            let mut heads = self.store.heads()?;
            heads.remove(by);
            self.heads.replace(Some((heads, true)));
            self.rebuild_inner()
        })?;
        self.locked(|| self.damaged())
    }

    /// Records in the kernel's space this build does not understand, which stop the node:
    /// writer and line number.
    pub fn not_understood(&self) -> Result<Vec<(String, u64)>> {
        self.inspect(|| {
            let mut q = self.conn.prepare("SELECT by, n FROM unknown ORDER BY by, n")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Writers whose file went backwards, and how.
    pub fn lost(&self) -> Result<Vec<(String, String)>> {
        self.inspect(|| {
            let mut q = self.conn.prepare("SELECT by, reason FROM lost ORDER BY by")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// How many events of this writer the files hold, and the id of the last: what the next
    /// event of that writer must name as `prev`.
    pub fn head(&self, by: &str) -> Result<Option<(u64, String)>> {
        self.inspect(|| {
            let row: Option<(i64, Option<String>)> = self.conn.prepare_cached("SELECT chain, head FROM files WHERE by = ?1")?.query_row([by], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            Ok(row.and_then(|(count, head)| Some((count as u64, head?))))
        })
    }

    pub fn node(&self) -> String {
        self.own.clone()
    }

    pub fn root(&self) -> String {
        self.root.clone()
    }

    /// The format the swarm is written in, as its root says; `or` when it cannot be read.
    fn root_format_or(&self, or: u64) -> u64 {
        self.format().unwrap_or(or)
    }

    /// A caller's sitting. In later steps a wake owns one for as long as it runs.
    pub fn session(&self, who: Identity) -> Session<'_> {
        Session { k: self, who, tainted: Cell::new(false) }
    }

    /// A session for a key kept on this node under a local name.
    pub fn session_as(&self, name: &str) -> Result<Session<'_>> {
        Ok(self.session(self.store.load_any(name)?))
    }

    /// The space with this name. Two nodes can create spaces with the same name before they
    /// meet; then the name is ambiguous and the id must be used.
    pub fn space_id(&self, name: &str) -> Result<String> {
        let ids = self.tx(|| self.strings("SELECT id FROM spaces WHERE name = ?1", &[name]))?;
        match ids.as_slice() {
            [id] => Ok(id.clone()),
            [] => bad(format!("no space named \"{name}\"")),
            // two spaces of one name: the one a person made is the one meant
            _ => {
                let by_person = self.tx(|| self.strings("SELECT s.id FROM spaces s JOIN events v ON v.id = s.id WHERE s.name = ?1 AND v.by IN (SELECT key FROM persons)", &[name]))?;
                if let [id] = by_person.as_slice() {
                    return Ok(id.clone());
                }
                bad(format!("several spaces are named \"{name}\": {}", ids.join(", ")))
            }
        }
    }

    /// Lines that are in a writer's file and not in the log: writer, line number from 0, reason.
    pub fn rejected(&self) -> Result<Vec<(String, u64, String)>> {
        self.inspect(|| {
            let mut q = self.conn.prepare("SELECT by, n, reason FROM rejected ORDER BY by, n")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Every row of every table of the index, as text. Two indexes are equal when this is equal.
    pub fn dump(&self) -> Result<Vec<String>> {
        self.inspect(|| {
            let mut out = Vec::new();
            for (table, order) in DUMP {
                let mut q = self.conn.prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))?;
                let width = q.column_count();
                let mut rows = q.query([])?;
                while let Some(row) = rows.next()? {
                    let cells: Vec<String> = (0..width).map(|i| row.get::<_, Value>(i).map(|v| format!("{v:?}"))).collect::<rusqlite::Result<_>>()?;
                    out.push(format!("{table}: {}", cells.join(" | ")));
                }
            }
            Ok(out)
        })
    }

    /// Counts and names for a status line: not a call, a local view for whoever runs the node.
    pub fn summary(&self) -> Result<Vec<(String, String)>> {
        self.inspect(|| {
            let count = |sql: &str| -> Result<String> { Ok(self.conn.query_row(sql, [], |r| r.get::<_, i64>(0))?.to_string()) };
            let mut out = vec![
                ("root".to_string(), self.root()),
                ("format".to_string(), self.root_format_or(FORMAT).to_string()),
                ("node".to_string(), self.node()),
                ("keys kept in".to_string(), self.store.state.display().to_string()),
                ("writers".to_string(), count("SELECT COUNT(*) FROM files")?),
                ("events".to_string(), count("SELECT COUNT(*) FROM events")?),
                ("rejected lines".to_string(), count("SELECT COUNT(*) FROM rejected")?),
                ("files that went backwards".to_string(), count("SELECT COUNT(*) FROM lost")?),
                ("records not understood".to_string(), count("SELECT COUNT(*) FROM unknown")?),
                ("persons".to_string(), count("SELECT COUNT(DISTINCT key) FROM persons")?),
                ("grants".to_string(), count("SELECT COUNT(*) FROM grants")?),
                ("subscriptions".to_string(), count("SELECT COUNT(*) FROM subs")?),
                ("agents".to_string(), count("SELECT COUNT(DISTINCT a.key) FROM agents a JOIN proofs p ON p.agent = a.id AND p.by = a.key WHERE a.key NOT IN (SELECT key FROM persons) AND a.id NOT IN (SELECT undid FROM undone)")?),
                ("undone".to_string(), count("SELECT COUNT(*) FROM undone")?),
                // this node's sessions: a wake another key wrote is nobody's session here
                ("sessions".to_string(), count(&format!("SELECT COUNT(*) FROM wakes WHERE by = '{}'", self.own))?),
                (
                    "sessions open".to_string(),
                    count(&format!("SELECT COUNT(*) FROM wakes w WHERE w.by = '{}' AND NOT EXISTS (SELECT 1 FROM closes c WHERE c.wake = w.id AND c.by = w.by)", self.own))?,
                ),
            ];
            let mut q = self.conn.prepare("SELECT s.name, s.rule, s.id, (SELECT COUNT(*) FROM events e WHERE e.space = s.id) FROM spaces s ORDER BY s.name, s.id")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                out.push((format!("space {}", r.get::<_, String>(0)?), format!("{} {} ({} events)", r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)));
            }
            Ok(out)
        })
    }

    /// Could `who` fetch this item? Yes when an event in a space `who` can read is the item, or
    /// was written through this node's kernel and names it in `refs` or has it as its body. A
    /// reference in an event this node did not stamp opens nothing: nobody checked it.
    pub(crate) fn fetchable(&self, who: &str, hash: &str) -> Result<bool> {
        let readable = if self.holds_root(who)? { "?2 = ?2".to_string() } else { format!("e.space IN (SELECT space FROM grants WHERE holder = ?2 AND what = 'read' AND {})", crate::index::HOLDS) };
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM events e WHERE e.id = ?1 AND {readable})
                 OR EXISTS(SELECT 1 FROM events e WHERE e.blob = ?1 AND e.stamped AND {readable})
                 OR EXISTS(SELECT 1 FROM refs r JOIN events e ON e.seq = r.seq WHERE r.ref = ?1 AND e.stamped AND {readable})"
        );
        Ok(self.conn.prepare_cached(&sql)?.query_row([hash, who], |r| r.get(0))?)
    }

    /// Format 4: what a script agent's record names in `refs`, so that whoever reads the log can
    /// check that its writer could fetch the item (`index.rs`): the item, the first event that
    /// lets `who` fetch it as `fetchable` says, and the grant `who` reads that event's space with.
    /// None when `who` cannot fetch it.
    pub(crate) fn script_refs(&self, who: &str, item: &str) -> Result<Option<Vec<String>>> {
        let carriers: Vec<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT e.id, e.space FROM events e WHERE e.id = ?1 OR (e.stamped AND (e.blob = ?1 OR EXISTS(SELECT 1 FROM refs r WHERE r.ref = ?1 AND r.seq = e.seq)))
                  ORDER BY e.id != ?1, e.seq",
            )?
            .query_map([item], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (carrier, space) in carriers {
            if let Some(grant) = self.grant_for(who, What::Read, Some(&space), false)? {
                let mut refs = vec![item.to_string(), carrier, grant];
                refs.dedup();
                return Ok(Some(refs));
            }
        }
        Ok(None)
    }

    /// An error, which says why, when this swarm has no record that lifts its ceiling.
    pub fn can_lift_ceiling(&self) -> Result<()> {
        if self.format()? < 4 {
            return bad("this swarm was started by an ekip older than 0.2.3 (format 3 or 2), which has no record for \"no ceiling\": the ceiling stays. Set a high one instead");
        }
        Ok(())
    }

    pub(crate) fn strings(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        let mut q = self.conn.prepare_cached(sql)?;
        let rows = q.query_map(params_from_iter(args.iter()), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Process-local position for a terminal reading one space. Unlike a log
/// Cursor this is tied to the local index and must never be persisted or sent.
#[derive(Default)]
pub struct HistoryPosition {
    seq: i64,
    anchor: String,
    undos: i64,
}

pub struct HistoryPage {
    pub events: Vec<Found>,
    pub position: HistoryPosition,
    pub scanned: usize,
    pub reset: bool,
    pub more: bool,
}

pub struct Session<'k> {
    pub(crate) k: &'k Kernel,
    pub(crate) who: Identity,
    tainted: Cell<bool>,
}

impl Session<'_> {
    pub fn id(&self) -> String {
        self.who.id()
    }

    /// Mark this session as having read outside content by a way the kernel did not see: a
    /// body that can read what nobody stamped, or a parent's tainted session writing a seed.
    /// There is no way back within a session, and nothing carries it to the next one.
    pub fn taint(&self) {
        self.tainted.set(true);
    }

    /// True once this session has read outside content. Everything it writes afterwards is
    /// stamped tainted, unless a person is writing.
    pub fn tainted(&self) -> bool {
        self.tainted.get()
    }

    /// Is the caller a person: the writer of the root event, or someone a person named?
    pub fn is_person(&self) -> Result<bool> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| Ok(k.person_record(&me)?.is_some()))
    }

    fn saw(&self, origin: Origin, tainted: bool) {
        if origin == Origin::Outside || tainted {
            self.tainted.set(true);
        }
    }

    /// Append an event. Refused when the caller holds no write grant on the space, or when a
    /// ref names something the caller could not itself fetch.
    pub fn emit(&self, space: &str, body: impl Into<Content>, refs: &[String], tags: &[String], weight: Option<i64>, verdict: Option<Verdict>) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            if verdict.is_some() {
                return Err(Refusal::NoVerifier.into());
            }
            // nobody writes into the kernel's space with emit: its records have their own calls
            let via = if space == KERNEL_SPACE { None } else { k.grant_for(&me, What::Write, Some(space), false)? };
            let Some(via) = via else { return Err(Refusal::NoWriteGrant.into()) };
            // Step 5 (S5P2-F1): in an outbox's space, an action is exactly one do: tag of a
            // declared kind. Anything else that looks like one is refused, saying what exists
            if let Some(kinds) = k.outbox_kinds_of(space)? {
                if let Err(why) = crate::holds::action_kind(tags, &kinds) {
                    let names: Vec<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
                    return bad(format!("not an action: {why}. An action carries exactly one {}<kind> tag; the kinds of this outbox are {}", crate::holds::DO, names.join(", ")));
                }
            }
            // a reference opens the item to everyone who reads this space, so the writer must
            // be able to fetch it: knowing a hash is not enough
            for r in refs {
                if !k.fetchable(&me, r)? {
                    return Err(Refusal::RefNotFetchable.into());
                }
            }
            let blob = |bytes: Vec<u8>| {
                let hash = blob_id(&bytes);
                k.held.borrow_mut().blobs.push((hash.clone(), bytes));
                Body::Blob(BlobRef { blob: hash })
            };
            let body = match body.into() {
                Content::Text(text) if text.len() <= INLINE_MAX => Body::Text(text),
                Content::Text(text) => blob(text.into_bytes()),
                Content::Bytes(bytes) => blob(bytes),
            };
            k.write(&self.who, space, Some(via), body, refs, tags, weight, self.tainted.get())
        })
    }

    /// Read a terminal page by (space, seq). Check the grant even on idle
    /// polls and when another space used the entire read budget. A changed
    /// index or undo invalidates cached observations before the next draw.
    pub fn history_page(&self, space: &str, previous: &HistoryPosition, limit: usize) -> Result<HistoryPage> {
        let k = self.k;
        k.tx(|| {
            if !k.can_read(&self.id(), space)? {
                return Err(Refusal::NoReadGrant.into());
            }
            let undos = k.conn.prepare_cached("SELECT COUNT(*) FROM undone")?.query_row([], |r| r.get(0))?;
            let reset = previous.seq != 0 && (previous.undos != undos || !k.conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM events WHERE seq=?1 AND space=?2 AND id=?3)"
            )?.query_row(rusqlite::params![previous.seq, space, previous.anchor], |r| r.get::<_, bool>(0))?);
            let mut position = HistoryPosition {
                seq: if reset { 0 } else { previous.seq },
                anchor: if reset { String::new() } else { previous.anchor.clone() },
                undos,
            };
            let end: i64 = k.conn.prepare_cached("SELECT COALESCE(MAX(seq),0) FROM events WHERE space=?1")?
                .query_row([space], |r| r.get(0))?;
            let mut events = Vec::new();
            let mut scanned = 0;
            if position.seq < end && limit > 0 {
                // Include withdrawn rows in the page limit but never load their
                // bodies. A long sequence of withdrawals stays bounded too.
                let mut q = k.conn.prepare_cached(
                    "SELECT e.seq, e.id, CASE WHEN u.undid IS NULL THEN e.event END, e.origin, e.tainted
                     FROM events e LEFT JOIN undone u ON u.undid=e.id
                     WHERE e.space=?1 AND e.seq>?2 ORDER BY e.seq LIMIT ?3")?;
                let mut rows = q.query(rusqlite::params![space, position.seq, limit.min(500) as i64])?;
                while let Some(row) = rows.next()? {
                    scanned += 1;
                    position.seq = row.get(0)?;
                    position.anchor = row.get(1)?;
                    if let Some(body) = row.get::<_, Option<String>>(2)? {
                        let mut f = read_found(&body, &row.get::<_, String>(3)?, row.get(4)?)?;
                        if f.origin == Origin::Admitted {
                            f.score = k.admitted_score(&f.event.id)?;
                        }
                        self.saw(f.origin, f.tainted);
                        events.push(f);
                    }
                }
            }
            Ok(HistoryPage { events, scanned, more: position.seq < end, position, reset })
        })
    }

    /// Matching events the cursor has not passed, in merged order, and the cursor after them.
    /// Never waits. Refused when the filter names a space the caller holds no read grant on.
    /// An event a person has undone is not among them.
    pub fn query(&self, filter: &Filter, cursor: &Cursor, limit: usize) -> Result<(Vec<Found>, Cursor)> {
        self.query_with(filter, cursor, limit, false)
    }

    /// The same, with the events a person has undone among them, each saying who undid it.
    pub fn query_all(&self, filter: &Filter, cursor: &Cursor, limit: usize) -> Result<(Vec<Found>, Cursor)> {
        self.query_with(filter, cursor, limit, true)
    }

    fn query_with(&self, filter: &Filter, cursor: &Cursor, limit: usize, undone: bool) -> Result<(Vec<Found>, Cursor)> {
        let (found, next) = self.k.query_as(&self.who.id(), filter, cursor, limit, undone)?;
        for f in &found {
            self.saw(f.origin, f.tainted);
        }
        Ok((found, next))
    }
}

impl Kernel {
    /// A query as `me` would make it: the same grants checked, the same events returned. For
    /// a session, which also takes the taint of what it is handed, and for a look at what an
    /// agent can read, which needs only its identity.
    pub(crate) fn query_as(&self, me: &str, filter: &Filter, cursor: &Cursor, limit: usize, undone: bool) -> Result<(Vec<Found>, Cursor)> {
        let (k, me) = (self, me.to_string());
        k.tx(|| {
            if !filter.well_formed() {
                return bad("the filter names something that is not an id");
            }
            // Step 5: an outbox's adapter reads the kernel's records that name its outbox (holds,
            // gos, its own dones), and no other record of the kernel's space
            let adapter_view = filter.spaces == [KERNEL_SPACE]
                && match &filter.refs {
                    Some(outbox) => k.conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM outboxes WHERE id = ?1 AND key = ?2)")?.query_row([outbox.as_str(), me.as_str()], |r| r.get::<_, bool>(0))?,
                    None => false,
                };
            for space in &filter.spaces {
                if !adapter_view && !k.can_read(&me, space)? {
                    return Err(Refusal::NoReadGrant.into());
                }
            }
            // A zero-row query checks the same grants but consumes no history.
            if limit == 0 {
                return Ok((Vec::new(), cursor.clone()));
            }
            k.conn.execute_batch("DELETE FROM temp.cur")?;
            for (by, n) in &cursor.0 {
                k.conn.prepare_cached("INSERT INTO temp.cur(by, n) VALUES(?1, ?2)")?.execute(rusqlite::params![by, *n as i64])?;
            }
            let mut sql = String::from("SELECT e.seq, e.event, e.origin, e.tainted FROM events e LEFT JOIN temp.cur c ON c.by = e.by WHERE e.n >= COALESCE(c.n, 0)");
            let mut args: Vec<Value> = Vec::new();
            let any_of = |column: &str, values: &[String], sql: &mut String, args: &mut Vec<Value>| {
                let marks = vec!["?"; values.len()].join(", ");
                *sql += &format!(" AND {column} IN ({marks})");
                args.extend(values.iter().map(|v| Value::Text(v.clone())));
            };
            if !filter.spaces.is_empty() {
                any_of("e.space", &filter.spaces, &mut sql, &mut args);
            } else if !k.holds_root(&me)? {
                sql += &format!(" AND e.space IN (SELECT space FROM grants WHERE holder = ? AND what = 'read' AND {})", crate::index::HOLDS);
                args.push(Value::Text(me.clone()));
            }
            // what a person took back is in the log and not in what a reader is given
            if !undone {
                sql += " AND e.id NOT IN (SELECT undid FROM undone)";
            }
            if !filter.by.is_empty() {
                any_of("e.by", &filter.by, &mut sql, &mut args);
            }
            for tag in &filter.tags {
                sql += " AND e.seq IN (SELECT seq FROM tags WHERE tag = ?)";
                args.push(Value::Text(tag.clone()));
            }
            if let Some(r) = &filter.refs {
                sql += " AND e.seq IN (SELECT seq FROM refs WHERE ref = ?)";
                args.push(Value::Text(r.clone()));
            }
            if let Some(origin) = filter.origin {
                sql += " AND e.origin = ?";
                args.push(Value::Text(origin.as_str().to_string()));
            }
            // `tainted: false` means clean: not tainted and not from outside. A line a node of
            // step 4 stamped outside and untainted is not clean (S5P1-F1)
            match filter.tainted {
                Some(false) => sql += " AND e.tainted = 0 AND e.origin != 'outside'",
                Some(true) => sql += " AND (e.tainted = 1 OR e.origin = 'outside')",
                None => {}
            }
            sql += " ORDER BY e.seq LIMIT ?";
            args.push(Value::Integer(limit as i64));

            let mut found = Vec::new();
            let mut last_seq = 0i64;
            let mut q = k.conn.prepare_cached(&sql)?;
            let mut rows = q.query(params_from_iter(args.iter()))?;
            while let Some(row) = rows.next()? {
                last_seq = row.get(0)?;
                let mut f = read_found(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?, row.get(3)?)?;
                if f.origin == Origin::Admitted {
                    f.score = k.admitted_score(&f.event.id)?;
                }
                found.push(f);
            }
            if undone {
                for f in &mut found {
                    f.undone = k.undone_of(&f.event.id)?;
                }
            }
            // Fewer than asked for: everything indexed is behind the reader. A full page: only
            // what the merged order places at or before the last event returned.
            let passed = if found.len() < limit { "SELECT by, lines FROM files" } else { "SELECT by, MAX(n) + 1 FROM events WHERE seq <= ?1 GROUP BY by" };
            let mut next = cursor.clone();
            let mut q = k.conn.prepare_cached(passed)?;
            let mut rows = if found.len() < limit { q.query([])? } else { q.query([last_seq])? };
            while let Some(row) = rows.next()? {
                let (by, n): (String, i64) = (row.get(0)?, row.get(1)?);
                let at = next.0.entry(by).or_insert(0);
                *at = (*at).max(n as u64);
            }
            Ok((found, next))
        })
    }

}

impl Session<'_> {
    /// One stored item, an event or a blob, by its hash. Refused unless an event in a space the
    /// caller can read is the item, or, written through this node's kernel, names it in `refs`
    /// or has it as its body.
    pub fn fetch(&self, hash: &str) -> Result<Item> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            // Step 6a: what a check printed about a claim this node judged. For a refusal, only the
            // claim's writer (and a person via `fetchable`) may read it; for an admission, the
            // claim's writer or any reader of the claim's space may read it. Text a machine made
            // from a claim that may be hostile: reading it taints, always, whatever the claim's
            // stamp.
            let judged_rows: Vec<(String, String, bool)> = k
                .conn
                .prepare_cached("SELECT c.by, c.space, j.admitted FROM judged j JOIN events c ON c.id = j.claim WHERE j.output = ?1 AND j.by = ?2")?
                .query_map(rusqlite::params![hash, k.own], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut may_read_output = false;
            for (author, space, admitted) in judged_rows {
                if author == me || (admitted && k.can_read(&me, &space)?) {
                    may_read_output = true;
                    break;
                }
            }
            if may_read_output {
                let Some(bytes) = k.store.get(hash)? else { return bad(format!("{hash} is referred to, and is not stored on this node")) };
                self.saw(Origin::Internal, true);
                return Ok(Item::Blob(bytes));
            }
            if !k.fetchable(&me, hash)? {
                return Err(Refusal::NotReferred.into());
            }
            let mut q = k.conn.prepare_cached("SELECT event, origin, tainted FROM events WHERE id = ?1")?;
            let mut rows = q.query([hash])?;
            if let Some(row) = rows.next()? {
                let mut found = read_found(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?, row.get(2)?)?;
                self.saw(found.origin, found.tainted);
                // asked for by its id, an undone event is given, and says that it was undone
                found.undone = k.undone_of(hash)?;
                if found.origin == Origin::Admitted {
                    found.score = k.admitted_score(&found.event.id)?;
                }
                return Ok(Item::Event(found));
            }
            // written earlier in this same call, and not on disk yet
            let held = k.held.borrow().blobs.iter().find(|b| b.0 == hash).map(|b| b.1.clone());
            let bytes = match held {
                Some(bytes) => Some(bytes),
                None => k.store.get(hash)?,
            };
            let Some(bytes) = bytes else { return bad(format!("{hash} is referred to, and is not stored on this node")) };
            // A blob is as clean as the cleanest event this node stamped that carries it as its
            // body. Its bytes are what they are: who else points at them changes nothing.
            let clean: bool = k
                .conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE blob = ?1 AND stamped AND origin != 'outside' AND NOT tainted)")?
                .query_row([hash], |r| r.get(0))?;
            self.saw(Origin::Internal, !clean);
            Ok(Item::Blob(bytes))
        })
    }

    /// Record what should wake the caller next: a filter, and optionally a timer in
    /// milliseconds. Nothing wakes yet. Refused when the filter names a space the caller cannot read.
    pub fn subscribe(&self, filter: &Filter, timer: Option<u64>) -> Result<Event> {
        self.arm(Some(filter), timer, None, false, None)
    }

    /// Step 5b: the same, firing once `count` distinct events match the filter, or when the
    /// timer runs out, whichever comes first. With no cursor given it counts from the caller's
    /// last wake, and the record carries that cursor: a wake it did not cause, such as a
    /// person's mention, leaves it armed and counting from the same place.
    pub fn subscribe_counted(&self, filter: &Filter, timer: Option<u64>, count: u64) -> Result<Event> {
        self.arm(Some(filter), timer, None, false, Some(count))
    }

    /// The same, from a cursor a `query` returned.
    pub fn subscribe_counted_from(&self, filter: &Filter, timer: Option<u64>, cursor: &Cursor, count: u64) -> Result<Event> {
        self.arm(Some(filter), timer, Some(cursor), false, Some(count))
    }

    /// The same, matching only events past a cursor: the one a `query` of the caller returned,
    /// so that what it has already handled does not wake it. Without one a subscription matches
    /// from the caller's last wake.
    pub fn subscribe_from(&self, filter: &Filter, timer: Option<u64>, cursor: &Cursor) -> Result<Event> {
        self.arm(Some(filter), timer, Some(cursor), false, None)
    }

    /// Record a timer alone: the caller is woken after this many milliseconds, and by nothing
    /// else this subscription names. A filter that sets nothing is not the same: it matches
    /// every event the caller can read.
    pub fn timer(&self, ms: u64) -> Result<Event> {
        self.arm(None, Some(ms), None, false, None)
    }

    /// Step 4: a subscription no wake spends. A filter, a timer, or both: the filter goes on
    /// matching from each wake, and the timer fires again that long after each wake that
    /// named it, with the node's floor under it. It stops when its writer or a person says so
    /// (`unsubscribe`).
    pub fn repeat(&self, filter: Option<&Filter>, timer: Option<u64>) -> Result<Event> {
        if filter.is_none() && timer.is_none() {
            return bad("a repeating subscription names a filter, a timer, or both");
        }
        self.arm(filter, timer, None, true, None)
    }

    /// Step 4: stop a subscription: one of the caller's own, or, for a person who holds root,
    /// anyone's. A subscription a wake has spent is stopped already, and so is one stopped
    /// before: both are refused, so that a stop always stops something.
    pub fn unsubscribe(&self, of: &str) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(writer) = k.sub_writer(of)? else { return bad(format!("{of} is not a subscription")) };
            if k.stopped(of)? {
                return bad(format!("{of} is stopped already"));
            }
            if writer == me {
                return self.record(None, &Op::Unsubscribe { of: of.to_string() }, &[of.to_string()]);
            }
            let Some(via) = k.person_record(&me)? else { return bad("only the writer of a subscription, or a person, stops it") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("stopping another's subscription takes a root grant, and this person holds none") };
            self.record(Some(via), &Op::Unsubscribe { of: of.to_string() }, &[of.to_string(), root])
        })
    }

    /// Step 4: set what the swarm may spend in a day. For a person who holds root.
    pub fn set_ceiling(&self, ceiling: &crate::meter::Ceiling) -> Result<Event> {
        if !ceiling.well_formed() {
            return bad("a ceiling is at most 2^53 - 1 millionths of a dollar, its reserve is no more than it, and its day starts within the day");
        }
        let op = Op::Ceiling { per_day: ceiling.per_day, day_starts: ceiling.day_starts, reserve: ceiling.reserve };
        self.as_root_person(op, "only a person sets the ceiling")
    }

    /// Lift the ceiling: from here on there is none. For a person who holds root, in a swarm of
    /// format 4: an older one has no record that says it.
    pub fn lift_ceiling(&self) -> Result<Event> {
        self.k.can_lift_ceiling()?;
        self.as_root_person(Op::NoCeiling {}, "only a person lifts the ceiling")
    }

    /// Step 6c: set the day's budget in tokens. For a person who holds root.
    pub fn set_budget(&self, per_day: u64) -> Result<Event> {
        if per_day > MAX_SAFE {
            return bad("a budget is at most 2^53 - 1 tokens");
        }
        if self.k.format()? < 3 {
            return bad("a budget is a record of format 3, and this swarm is of format 2");
        }
        self.as_root_person(Op::Budget { per_day }, "only a person sets the budget")
    }

    /// Step 4: name a key whose events this node stamps `outside`. For a person who holds root.
    pub fn name_adapter(&self, key: &str) -> Result<Event> {
        if !is_hash(key) {
            return bad("an adapter is named by its key");
        }
        self.as_root_person(Op::Adapter { key: key.to_string() }, "only a person names an adapter")
    }

    /// A record only a person who holds root writes: `via` the record that makes them one, the
    /// root grant in `refs`.
    fn as_root_person(&self, op: Op, not_person: &str) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad(not_person) };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("this takes a root grant, and this person holds none") };
            self.record(Some(via), &op, &[root])
        })
    }

    fn arm(&self, filter: Option<&Filter>, timer: Option<u64>, cursor: Option<&Cursor>, repeat: bool, count: Option<u64>) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let mut fixed = None;
            if let Some(n) = count {
                if !(1..=COUNT_MAX).contains(&n) {
                    return bad(format!("a count is 1 to {COUNT_MAX}"));
                }
                if filter.is_none() {
                    return bad("a count counts events that match a filter, and there is no filter");
                }
                if repeat {
                    return bad("a count does not repeat: subscribe again after it fires");
                }
                if k.format()? < 3 {
                    return bad("a count is a field of format 3, and this swarm is of format 2");
                }
                let waiting: Vec<String> = k.live_subs(&me)?.into_iter().filter(|s| s.count.is_some()).map(|s| s.id).collect();
                if waiting.len() >= COUNTS_LIVE_MAX {
                    return bad(format!("at most {COUNTS_LIVE_MAX} counts wait at once, and {} of yours do: stop one with stop and its id first ({})", waiting.len(), waiting.join(", ")));
                }
                // counted from a place the log keeps, so that a wake it did not cause, or a
                // restart, changes nothing: the caller's last wake, as an uncounted one would
                if cursor.is_none() {
                    if let Some(agent) = k.agents()?.into_iter().find(|a| a.key == me) {
                        fixed = Some(k.shown(&agent)?);
                    }
                }
            }
            let cursor = cursor.or(fixed.as_ref());
            if filter.is_some_and(|f| !f.well_formed()) {
                return bad("the filter names something that is not an id");
            }
            if timer.is_some_and(|t| t > MAX_SAFE) {
                return bad("a timer is at most 2^53 - 1 milliseconds");
            }
            // The record names in `refs` what it rests on: the grants that let the caller read
            // the spaces, then the spaces. The kernel fills these in, as it does `via`.
            let (mut grants, mut spaces): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
            for space in filter.iter().flat_map(|f| &f.spaces) {
                let grant = if k.can_read(&me, space)? { k.grant_for(&me, What::Read, Some(space), false)? } else { None };
                let Some(grant) = grant else { return Err(Refusal::NoReadGrant.into()) };
                if !grants.contains(&grant) {
                    grants.push(grant);
                }
                if space != KERNEL_SPACE && !spaces.contains(space) {
                    spaces.push(space.clone());
                }
            }
            grants.extend(spaces);
            self.record(None, &Op::Subscribe { filter: filter.cloned(), timer, cursor: cursor.map(Cursor::to_string), repeat: repeat.then_some(true), count }, &grants)
        })
    }

    /// Create a space. Only a root holder can. A private space has one writer, its owner, who
    /// is given the read and write grants on it; the owner is the caller unless named.
    pub fn create_space(&self, name: &str, rule: Rule, owner: Option<&str>) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        if !crate::event::label_ok(name, SPACE_NAME_MAX) {
            return bad(format!("the name of a space holds no control character and is at most {SPACE_NAME_MAX} bytes"));
        }
        k.tx(|| {
            let Some(via) = k.grant_for(&me, What::Root, None, false)? else { return self.make_space(name, rule, owner) };
            let owner = (rule == Rule::Private).then(|| owner.unwrap_or(&me).to_string());
            let space = self.record(Some(via), &Op::Space { name: name.to_string(), rule, owner: owner.clone() }, &[])?.id;
            if let Some(owner) = owner {
                self.grant(&owner, What::Read, Some(&space), false)?;
                self.grant(&owner, What::Write, Some(&space), false)?;
            }
            Ok(space)
        })
    }

    /// Step 6d: a space made by an agent that holds a space grant: open, named by the label
    /// rule, within its cap and the swarm's. Its maker takes read and write on it with the right
    /// to pass them on, resting on the space's record, as an agent takes its journal.
    fn make_space(&self, name: &str, rule: Rule, owner: Option<&str>) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        let Some(via) = k.grant_for(&me, What::Space, None, false)? else { return Err(Refusal::NoWriteGrant.into()) };
        if rule != Rule::Open || owner.is_some() {
            return bad("a space an agent makes is open");
        }
        if !crate::agent::label_ok(name) {
            return bad(format!("the name of a space an agent makes follows the label rule: {}", crate::agent::LABEL_RULE));
        }
        if k.space_name_taken(name)? {
            return bad(format!("a space named \"{name}\" exists: a space an agent makes takes a name no other space has"));
        }
        let cap = k.grant(&via)?.map_or(SPACES_PER_AGENT, |g| g.spaces.unwrap_or(SPACES_PER_AGENT));
        if k.spaces_made_by(&me)? >= cap {
            return bad(format!("this agent has made {cap} spaces, as many as its grant allows"));
        }
        if k.spaces_made_by_agents()? >= SPACES_BY_AGENTS_MAX {
            return bad(format!("agents have made {SPACES_BY_AGENTS_MAX} spaces in this swarm, as many as it allows"));
        }
        let space = self.record(Some(via), &Op::Space { name: name.to_string(), rule, owner: None }, &[])?.id;
        for what in [What::Read, What::Write] {
            let op = Op::Grant { to: me.clone(), what, space: Some(space.clone()), pass: true, bodies: None, scripts: None, spaces: None };
            self.record(Some(space.clone()), &op, std::slice::from_ref(&space))?;
        }
        Ok(space)
    }

    /// Step 6d: let an agent make spaces, `cap` of them (`SPACES_PER_AGENT` by default). For a
    /// person who holds root; `pass: false` so it is not passed on unless `grant_spaces_passable` is used.
    pub fn grant_spaces(&self, to: &str, cap: Option<u64>) -> Result<Event> {
        self.grant_spaces_passable(to, cap, false)
    }

    /// Step 6i: let an agent make spaces, optionally with `pass: true` so it can delegate space
    /// creation to sub-leads within its cap (bounded globally by `SPACES_BY_AGENTS_MAX`).
    pub fn grant_spaces_passable(&self, to: &str, cap: Option<u64>, pass: bool) -> Result<Event> {
        if cap.is_some_and(|c| c == 0 || c > SPACES_BY_AGENTS_MAX) {
            return bad(format!("a cap on spaces is 1 to {SPACES_BY_AGENTS_MAX}"));
        }
        if self.k.format()? < 3 {
            return bad("a space grant is of format 3, and this swarm is of format 2");
        }
        self.as_root_person(Op::Grant { to: to.to_string(), what: What::Space, space: None, pass, bodies: None, scripts: None, spaces: cap }, "only a person lets an agent make spaces")
    }

    /// Pass a permission on. Refused when the caller does not hold it with the right to pass
    /// it on. `pass` gives the receiver that right in turn.
    pub fn grant(&self, to: &str, what: What, space: Option<&str>, pass: bool) -> Result<Event> {
        self.give(to, what, space, pass, None)
    }

    /// Pass on the right to create agents, for the bodies named or, with none named, for any.
    /// Refused when the caller's own grant is limited to bodies and this one is not within them:
    /// passing on can only narrow.
    pub fn grant_spawn(&self, to: &str, pass: bool, bodies: Option<&[String]>) -> Result<Event> {
        self.give(to, What::Spawn, None, pass, bodies)
    }

    pub(crate) fn give(&self, to: &str, what: What, space: Option<&str>, pass: bool, bodies: Option<&[String]>) -> Result<Event> {
        self.give_scripts(to, what, space, pass, bodies, false, &[])
    }

    /// Step 6d: pass on a grant as a `Give` says it, `scripts` included.
    pub fn give_with(&self, to: &str, give: &crate::agent::Give) -> Result<Event> {
        self.give_scripts(to, give.what, give.space.as_deref(), give.pass, give.bodies.as_deref(), give.scripts, &[])
    }

    /// The same, resting also on `after` (named in refs): a parent's grants to a child it
    /// spawned rest on the child's key record.
    pub(crate) fn give_after(&self, to: &str, give: &crate::agent::Give, after: &[String]) -> Result<Event> {
        self.give_scripts(to, give.what, give.space.as_deref(), give.pass, give.bodies.as_deref(), give.scripts, after)
    }

    #[allow(clippy::too_many_arguments)]
    fn give_scripts(&self, to: &str, what: What, space: Option<&str>, pass: bool, bodies: Option<&[String]>, scripts: bool, after: &[String]) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        if bodies.is_some() && what != What::Spawn {
            return bad("only a spawn grant names bodies");
        }
        if scripts && what != What::Spawn {
            return bad("only a spawn grant says scripts");
        }
        if scripts && k.format()? < 3 {
            return bad("a spawn grant that says scripts is of format 3, and this swarm is of format 2");
        }
        k.tx(|| {
            let via = if what == What::Spawn { k.spawn_grant_for(&me, bodies, true, scripts)? } else { k.grant_for(&me, what, space, true)? };
            let Some(via) = via else { return Err(Refusal::NotPassable.into()) };
            // a grant on a space names the space in `refs`: it rests on it
            let rests_on: Vec<String> = space.map(String::from).into_iter().chain(after.iter().cloned()).collect();
            self.record(Some(via), &Op::Grant { to: to.to_string(), what, space: space.map(String::from), pass, bodies: bodies.map(<[String]>::to_vec), scripts: scripts.then_some(true), spaces: None }, &rests_on)
        })
    }

    /// Say that a key belongs to a person. Only a person can, and it cannot be passed on by
    /// anything else: no grant makes a person. It gives the key no permission either.
    pub fn name_person(&self, key: &str) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return Err(Refusal::NotPerson.into()) };
            self.record(Some(via), &Op::Person { key: key.to_string() }, &[])
        })
    }

    /// Step 5: sign off one artifact, as a person who holds root: an event in a space, or an
    /// agent's record. From here on it reads as admitted and untainted, and whoever reads it
    /// is not tainted by it. Nothing else is cleared: not the session that wrote it, nor what
    /// was built on it.
    ///
    /// An event with tags other than mentions is refused unless `with_tags`: a person says
    /// they read the tags too, which an admit clears with the body (S5P2-F3).
    ///
    /// A grant that waits for a person is admitted by giving the same as this person: the
    /// record written is an ordinary grant of theirs, returned here.
    pub fn admit(&self, id: &str, with_tags: bool) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            if let Some(g) = k.waiting_grants(k.now())?.into_iter().find(|g| g.id == id) {
                if k.person_record(&me)?.is_none() {
                    return bad("only a person admits a grant");
                }
                // a person's own spawn grant carries no such limit, so giving it would widen this one
                if g.sealed_only && matches!(g.what, What::Spawn | What::Root) {
                    return bad("this grant comes from a sealed agent, and lets its holder make sealed agents only, which a person's grant cannot say. To give it without that limit, use `grant`");
                }
                return match g.what {
                    What::Space => self.grant_spaces_passable(&g.to, g.spaces, g.pass),
                    what => self.give_scripts(&g.to, what, g.space.as_deref(), g.pass, g.bodies.as_deref(), g.scripts, &[]),
                };
            }
            let unchecked = k.unchecked_tags(id)?;
            if !unchecked.is_empty() && !with_tags {
                return bad(format!("{id} carries {} tags besides mentions, which an admit clears with its body: read them, and admit with --with-tags", unchecked.len()));
            }
            let Some(via) = k.person_record(&me)? else { return bad("only a person admits an artifact") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("admitting takes a root grant") };
            if k.undoable(id)?.is_none() {
                return bad(format!("{id} is not an event in a space, an agent's record, or a grant that waits for a person"));
            }
            self.record(Some(via), &Op::Admit { claim: id.to_string(), gate: None, output: None, score: None }, &[id.to_string(), root])
        })
    }

    /// Take back a free action: an event in a space, or a spawn, by the id of the event or of
    /// the agent's record. For a person who holds a root grant. The log keeps what was undone,
    /// and this record beside it says who took it back.
    ///
    /// An undone event is left out of every digest and of every query that does not ask for
    /// undone events, and wakes nobody. An undone spawn is no agent any more: it is not
    /// woken, a session of it that is open is ended by its node, and the grants its key holds
    /// stop counting for every call. What it wrote stays, each event until it is undone
    /// itself; so do the grants it passed on and the agents it created. An undo is not undone.
    pub fn undo(&self, id: &str) -> Result<Event> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            // Step 6d: an agent undoes the spawn of an agent it spawned itself, and nothing else
            if k.person_record(&me)?.is_none() {
                if k.format()? < 3 {
                    return bad("an agent undoing a spawn is of format 3, and this swarm is of format 2");
                }
                if !k.agent(id)?.is_some_and(|(by, _)| by == me) {
                    return bad("an agent undoes only the spawn of an agent it spawned itself: anything else only a person takes back");
                }
                if k.undone_of(id)?.is_some() {
                    return bad(format!("{id} is already undone"));
                }
                return self.record(None, &Op::Undo { of: id.to_string() }, &[id.to_string()]);
            }
            let Some(via) = k.person_record(&me)? else { return bad("only a person undoes: an agent takes nothing back, its own events included") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("undoing takes a root grant, and this person holds none") };
            if k.undone_of(id)?.is_some() {
                return bad(format!("{id} is already undone"));
            }
            if k.undoable(id)?.is_none() {
                return bad(format!("{id} is not an event in a space or an agent's record: nothing else is undone this way"));
            }
            // An agent record that made no agent: its key never answered it, or is a
            // person's. There is nothing to take back. (Written all the same, such an undo is
            // a valid record that changes nothing for anyone: see `index::HOLDS`.)
            if k.agent(id)?.is_some() && !k.made_agent(id)? {
                return bad(format!("{id} is an agent record that made no agent: the key it names never answered it, or is a person's. There is nothing to undo"));
            }
            self.record(Some(via), &Op::Undo { of: id.to_string() }, &[id.to_string(), root])
        })
    }

    /// Write one of the kernel's own records. Its `refs` are filled in by the kernel and name
    /// only records of the kernel's space, so the rule for a caller's refs does not apply.
    pub(crate) fn record(&self, via: Option<String>, op: &Op, refs: &[String]) -> Result<Event> {
        self.k.write(&self.who, KERNEL_SPACE, via, Body::Text(serde_json::to_string(op)?), refs, &[], None, self.tainted.get())
    }
}

pub(crate) fn read_found(event: &str, origin: &str, tainted: bool) -> Result<Found> {
    let Some(origin) = Origin::parse(origin) else { return bad("the index holds an unknown origin") };
    Ok(Found { event: serde_json::from_str(event)?, origin, tainted, undone: None, score: None })
}
