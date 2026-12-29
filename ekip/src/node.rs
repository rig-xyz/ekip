//! A running node: the kernel of one swarm folder, the sessions it has open, and the wake loop.
//!
//! One thread owns a `Node`. Everything it does happens in `tick` and in `call`, and neither
//! waits for anything: `tick` looks at the log and at the clock and opens or closes sessions,
//! `call` runs one tool call of one session. The clock is handed in, so a test can hold it.

use crate::agent::{Agent, How};
use crate::body::{self, Body, Folder, Habitat, Harness, Opening, Profile, Running, Spec};
use crate::event::{hex, Identity};
use crate::kernel::{Cursor, Kernel};
use crate::lens::Caps;
use crate::meter::{Ledger, Prices};
use crate::model::{Ask, Forward, Metering, Models};
use crate::proxy::{Connect, Egress, Lease};
use crate::seal::{Policy, Sealed};
use crate::usage::{Basis, DailyUsage};
use crate::wake::{self, Config, Trigger, Waiting};
use crate::worktree::Worktrees;
use crate::{guard, inside, prompt, tools, Error, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Wall milliseconds since 1970, from wherever the node is told to take them.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The hashes of the tokens of the sessions that are open: what the HTTP server checks before
/// it reads a request. The node keeps it current and is the only writer.
pub type Tokens = Arc<Mutex<HashSet<String>>>;

/// After a body failed to open, the node waits this long before it tries that agent again, and
/// twice as long after each further failure, up to the second number.
pub const BACKOFF_FIRST_MS: u64 = 1_000;
pub const BACKOFF_MAX_MS: u64 = 5 * 60 * 1_000;
/// The longest an agent is held on a provider's word. The word can be a date the proxy does not
/// read, or days away, and not even a person can wake an agent that is held.
pub const PROVIDER_HOLD_MAX_MS: u64 = 60 * 60 * 1_000;

/// How long a session's calls in flight are given to settle once it is over, before what is
/// held for them is charged.
pub const MODEL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

pub struct Options {
    pub budget_basis: crate::usage::Basis,
    pub wake: Config,
    /// Where each agent's folder is made. Default: beside the node's state folder, outside
    /// the swarm's folder.
    pub habitats: Option<PathBuf>,
    /// The habitat of a body whose entry names none: a folder the operating system seals (the
    /// default here), open (the default of `ekip up` and `ekip serve`), or a plain folder,
    /// which a caller asks for by name. An entry's own `habitat` wins.
    pub profile: Profile,
    /// The way out of a sealed habitat: one lease for each session whose body may reach a host.
    pub egress: Box<dyn Egress>,
    /// How many agents may exist before a session's `spawn` is refused. What a person creates
    /// from the command line is not counted against it, and counts toward it.
    pub max_agents: usize,
    /// What a digest carries at most, whatever the lens says.
    pub caps: Caps,
    /// Step 4: the way to a model for a body whose entry routes it through the proxy.
    pub models: Box<dyn Models>,
    /// Slice 2: a session in a worktree of a Rust project builds in a folder of the node's state
    /// folder (`CARGO_TARGET_DIR`), one per worktree and removed with it, unless the person's
    /// environment names one already. The name is older than the one folder per worktree.
    pub shared_target: bool,
    /// How long a session that is to be ended (it stalled, or the day's budget is spent) has
    /// to write its journal after it is warned, in milliseconds while the machine is awake.
    pub grace_ms: u64,
    /// Experimental, off by default: a running session is also shown, on the result of its
    /// next tool call and after any steer, a short preview of what other agents wrote that
    /// mentions it (`Kernel::peer_mentions`). Nothing about wakes, digests or cursors in the
    /// log changes: the mention still reaches its next wake as it does without this.
    pub peer_notices: bool,
}

/// With `Options::peer_notices`: at most this many previews on one result, and this many in
/// one session. What is past either waits for the agent's next wake, as it does today.
pub const PEER_NOTICES_PER_CALL: usize = 4;
pub const PEER_NOTICES_PER_SESSION: usize = 16;
/// The first line of a preview's body, at most this many bytes.
pub const PEER_PREVIEW_MAX: usize = 240;

impl Default for Options {
    fn default() -> Options {
        Options { budget_basis: Default::default(), wake: Config::default(), habitats: None, profile: Profile::Sealed, egress: Box::new(Connect), max_agents: 64, caps: Caps::default(), models: Box::new(Forward), shared_target: true, grace_ms: 120_000, peer_notices: false }
    }
}

/// Step 6i: hot-reloadable scale limits persisted in `<state>/limits.json`, so approved
/// `do:configure` (`set_limits`) changes take effect live without restarting the node.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mentions: Option<usize>,
}

/// Read `<state>/limits.json`, returning defaults when absent.
pub fn read_limits(store: &crate::store::Store) -> Result<NodeLimits> {
    let path = store.state.join("limits.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| Error::Bad(format!("limits.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NodeLimits::default()),
        Err(e) => Err(e.into()),
    }
}

/// Atomically persist `<state>/limits.json`.
pub fn set_limits(store: &crate::store::Store, limits: &NodeLimits) -> Result<()> {
    std::fs::create_dir_all(&store.state)?;
    let path = store.state.join("limits.json");
    let tmp = store.state.join(format!("limits.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(limits)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// What a tool call gives back.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub ok: bool,
    pub value: Value,
    /// What people wrote, since the session's last call, in spaces its agent reads.
    pub notice: Option<Value>,
    /// Said once, when most of what the session may spend is spent.
    pub warning: Option<Value>,
    /// Experimental (`Options::peer_notices`): what other agents wrote that mentions it, since
    /// its last call. Always `None` when the option is off.
    pub peers: Option<Value>,
}

/// Something whoever runs the node should know. Also what tests read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    Opened { agent: String, wake: String },
    Closed { agent: String, wake: String, how: How, detail: String },
    /// The session ended with nothing armed: this agent will not wake again by itself.
    Unarmed { agent: String, wake: String },
    /// An agent is due and cannot run here. Nothing was written and nothing it armed is spent:
    /// the node tries again later.
    CannotRun { agent: String, why: String },
    /// Step 4: less than the reserve is left of the day's ceiling, counting what calls in
    /// flight hold: no new session opens until the day turns or a person raises the ceiling.
    /// Said once each time the day closes.
    Ceiling { spent: u64, per_day: u64 },
    /// Step 4: a watched folder cannot be looked at, or its changes cannot be written. Said
    /// once for each reason.
    Unwatched { folder: String, why: String },
    /// Step 5: the node held an action, released one to its adapter, or asked for one to be
    /// taken back.
    Moved(crate::outbox::Moved),
    /// Step 5: a claim in a gated space was admitted, or refused and why; or its check could
    /// not be started.
    Judged { claim: String, admitted: bool, why: Option<String> },
    /// Step 6c: the day's tokens reached the budget: only a session a person caused opens until
    /// the day turns or a person raises it. Said once each time the day closes.
    Budget { used: u64, per_day: u64 },
    /// 0.2.4: this agent has a reason to wake and is held back, as the day's budget is spent.
    /// Said once for each reason, while it is.
    HeldForBudget { name: String, about: About },
    /// Step 6d: script bodies opened as many sessions today as a day allows. Said once a day.
    Scripts { opened: u64, per_day: u64 },
    /// Step 6c: an agent's claims at a gate were refused so many times in a row that a refusal
    /// no longer wakes it. Said once each time it becomes so.
    Stuck { agent: String, gate: String, refused: u64 },
    /// A tainted session passed a permission on: it gives nothing until a person gives the same.
    GrantWaits { agent: String, grant: String },
    /// So many wakes of this agent in a row failed before doing anything that the node no longer
    /// tries it again: it waits for a person. Said each time a wake leaves it so.
    GaveUp { agent: String, tries: u32 },
    /// 0.2.4: a stop of the node cut this agent's session off: it is woken again, or waits for a
    /// person. Said as the node starts. `name` is what `ekip wake` takes.
    CutOff { agent: String, name: String, waits: bool },
    /// Slice 2: an agent that writes was given a worktree, had it taken back or removed, or
    /// left changes the node committed on its branch.
    Worktree { agent: String, what: String },
}

/// What a wake that is held back was for, as far as the person here can read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum About {
    /// The latest post it would read: who wrote it, in which space, its first words, and how many
    /// more wait with it.
    Post { by: String, space: String, words: String, more: usize },
    /// Something that is no post the person can read.
    Other(&'static str),
}

/// How many bytes of why a session failed are kept in its trace.
const DETAIL_KEPT: usize = 1_000;

/// How many characters of a post a notice shows.
const FIRST_WORDS: usize = 200;

impl About {
    /// The notice, without the post's own words.
    pub fn says(&self, name: &str) -> String {
        let what = match self {
            About::Post { by, space, more: 0, .. } => format!("a post by {by} in {space}"),
            About::Post { by, space, more, .. } => format!("a post by {by} in {space}, and {more} more"),
            About::Other(what) => what.to_string(),
        };
        format!("{name} is not started, as the day's budget is spent. What waits for it: {what}")
    }
    pub fn words(&self) -> Option<&str> {
        match self {
            About::Post { words, .. } => Some(words),
            About::Other(_) => None,
        }
    }
}

/// What a person is told of an agent a stop cut off, after its name.
pub fn cut_off_words(name: &str, waits: bool) -> String {
    match waits {
        false => "was cut off when the node stopped, and is woken again to go on".to_string(),
        true => format!("was cut off when the node stopped, and waits for you: `{} wake {name} \"go on\" --in <a space it reads> --as <you>`", crate::NAME),
    }
}

impl std::fmt::Display for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Note::Opened { agent, wake } => write!(f, "opened a session for {agent} (wake {wake})"),
            Note::Closed { agent, wake, how, detail } => write!(f, "session of {agent} {} (wake {wake}): {detail}", how.as_str()),
            Note::Unarmed { agent, wake } => write!(f, "{agent} ended wake {wake} without subscribing: nothing wakes it again but a person (`{} wake`)", crate::NAME),
            Note::CannotRun { agent, why } => write!(f, "{agent} cannot run here, and will be tried again: {why}"),
            Note::Unwatched { folder, why } => write!(f, "watched folder {folder}: {why}"),
            Note::Moved(crate::outbox::Moved::Held { act, tier }) => write!(f, "held {act}: {}", tier.as_str()),
            Note::Moved(crate::outbox::Moved::Released { act }) => write!(f, "released {act} to its adapter"),
            Note::Moved(crate::outbox::Moved::TakenBack { act }) => write!(f, "asked the adapter to take back {act}"),
            Note::Judged { claim, admitted: true, .. } => write!(f, "admitted {claim}: its check passed"),
            Note::Judged { claim, admitted: false, why } => write!(f, "did not admit {claim}: {}", why.as_deref().unwrap_or("")),
            Note::Worktree { agent, what } => write!(f, "{agent} {what}"),
            Note::GaveUp { agent, tries } => write!(f, "{agent} failed {tries} or more times in a row before it did anything, and is not tried again by itself. Look at why its last session failed (its harness's sign-in, its model's name), then wake it (`{} wake`)", crate::NAME),
            Note::CutOff { name, waits, .. } => write!(f, "{name} {}", cut_off_words(name, *waits)),
            Note::Stuck { agent, gate, refused } => write!(f, "{agent} is stuck on the gate {gate}: its last {refused} claims there were refused, and a refusal no longer wakes it. A line from a person wakes it (`{} wake`)", crate::NAME),
            Note::GrantWaits { agent, .. } => write!(f, "{agent} passed a permission on after reading outside content: it gives nothing until you give it yourself (`{} holds` shows it, and what to do)", crate::NAME),
            Note::Scripts { opened, per_day } => write!(f, "script bodies opened {opened} sessions today, of {per_day} a day: no new one opens but one a person causes, until the day turns"),
            Note::Budget { used, per_day } => write!(f, "the day's budget is spent ({used} of {per_day} tokens, as the harnesses reported them): no new session opens but one a person causes, until the day turns or a person raises it (`{} budget <tokens>/day`)", crate::NAME),
            Note::HeldForBudget { name, about } => match about.words() {
                Some(words) => write!(f, "{}: \"{words}\"", about.says(name)),
                None => write!(f, "{}", about.says(name)),
            },
            Note::Ceiling { spent, per_day } => write!(f, "the day's ceiling is all but spent ({spent} of {per_day} millionths of a dollar): no new session opens until the day turns or a person raises it (`{} ceiling`)", crate::NAME),
        }
    }
}

/// Slice 2: how long the node waits before it tries again to remove a worktree it could not.
pub const RELEASE_AGAIN_MS: u64 = 60_000;

/// Step 6d: how long a session of a script body may run.
pub const SCRIPT_MS: u64 = 60_000;

/// A habitat for one session, its way out, and what the node adds to the body's environment.
type Prepared = (Box<dyn Habitat>, Option<Box<dyn Lease>>, BTreeMap<String, String>);

/// Slice 2: where a session of an agent that writes works.
struct Place {
    /// The folder to work in: the worktree, or the project's folder inside it.
    work: PathBuf,
    branch: String,
    /// What the worktree has out when it is not `branch` (`worktree::Made::out`).
    out: Option<String>,
    /// Whether the checkout holds a Rust project, at its top or in a subfolder.
    rust: bool,
}

/// Step 4: a session's way to its model through the proxy, the stand-in it was given, and
/// where the proxy writes what it counts once the wake has an id.
struct Metered {
    lease: Box<dyn Metering>,
    stand_in: String,
    journal: Arc<Mutex<Option<PathBuf>>>,
}

/// Why the node means to end a session that is still running well.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// No tool call and no output for its stall limit.
    Stall,
    /// The day's budget in tokens is spent.
    Budget,
}

/// A session that is open.
struct Live {
    /// Step 5: the session started tainted. One that started clean and became tainted may not
    /// set what shapes the agent's later sessions (S5P1-F3).
    started_tainted: bool,
    agent: Agent,
    key: Identity,
    wake: String,
    /// The hash of its token. The token itself is with the body and nowhere else.
    token: String,
    tainted: bool,
    /// How far the session has been told what people wrote.
    steer: Cursor,
    /// With `Options::peer_notices`: how far it has been told what peers wrote that names it,
    /// and which mentions it already read directly. Kept here, never in the log.
    peers: Cursor,
    peer_reads: HashSet<String>,
    previews: usize,
    opened_at: u64,
    /// What `Node::awake_ms` said when it opened: its cap counts from here.
    awake_at: u64,
    /// How long this session may go without a tool call or any output: the smaller of its
    /// body's stall limit and the node's. Not a limit on its length.
    cap_ms: u64,
    /// What `Node::awake_ms` said at its last tool call.
    last_call: u64,
    /// The node means to end it: why, and when it was warned. It is ended when its grace is
    /// over, unless the reason goes away first (a stall ends when it makes a call).
    ending: Option<(Ending, u64)>,
    /// What it is told on its next tool call.
    to_tell: Option<String>,
    /// A person's line or a `wake` opened it: the day's budget does not end it.
    by_person: bool,
    /// What `Node::awake_ms` said when the session was at its cap and its body was asked to end.
    asked_at: Option<u64>,
    running: Box<dyn Running>,
    /// Its way out, when its habitat is sealed and its body may reach a host. Closed with it.
    lease: Option<Box<dyn Lease>>,
    /// Its habitat's folder, and the credentials written into it for the length of the
    /// session, each by its path inside.
    folder: PathBuf,
    secret_files: Vec<String>,
    /// The values of the credentials it was handed: kept out of what it emits and out of
    /// what it leaves behind (`guard.rs`).
    handed: guard::Handed,
    /// It was told that most of its allowance is spent.
    warned: bool,
    /// It has subscribed: its next wake is armed, and what it does from here on is not waiting.
    armed: bool,
    /// Step 4: its way to its model through the proxy, when its entry says so.
    model: Option<Box<dyn Metering>>,
    /// Slice 3: it runs in a sealed habitat: what it spawns is sealed too.
    sealed: bool,
    /// Step 6d: how many events it has written. A script's session writes at most
    /// `SCRIPT_EMITS_MAX`.
    emits: usize,
    /// The harness its entry names, and whether it runs open: whose sign-in it uses.
    sign_in: Option<(Harness, bool)>,
}

/// An agent this node can run, as last read from the log: what should wake it, and when its
/// last session was over.
struct Found {
    agent: Agent,
    triggers: Vec<Trigger>,
    rested: Option<u64>,
}

pub struct Node {
    pub k: Kernel,
    clock: Clock,
    options: Options,
    /// Bodies the node was started with, by name.
    bodies: BTreeMap<String, Box<dyn Body>>,
    /// Bodies from `bodies.json`, read again whenever the file changes: a body a person names
    /// while the node runs is found.
    filed: BTreeMap<String, Spec>,
    filed_as_of: Option<(u64, std::time::SystemTime)>,
    /// Last observed `(len, mtime)` of `<state>/limits.json` for live scale-cap hot reload.
    limits_as_of: Option<(u64, std::time::SystemTime)>,
    /// The scale caps the node started with: what `limits.json` falls back to when it says nothing.
    base_limits: (usize, usize, usize),
    /// The address of the MCP endpoint bodies are given.
    url: String,
    tokens: Tokens,
    live: Vec<Live>,
    /// Wakes that are scheduled: agent record, and when.
    due: HashMap<String, u64>,
    /// Agents whose body failed to open: how many times in a row, and when to try again.
    /// An agent the node could not open: how many tries in a row, when it tries again, and why.
    held: HashMap<String, (u32, u64, String)>,
    /// Consecutive untaken `Failed` closes (0 turns, 0 tool calls, 0 writes) per agent, kept
    /// across retries so exponential backoff grows until a session actually runs.
    untaken_failures: HashMap<String, u32>,
    // An unused one-shot must not loop on a refusal, nor on a wake that never does anything.
    // Only a new person-triggered wake can resume it.
    needs_review: HashSet<String>,
    /// Harnesses whose last session here, open or sealed, failed because the harness was
    /// not signed in: by harness and whether the session ran open. A later
    /// session of the same kind that gets through takes it away. Kept for `inspect`, not in
    /// the log, and so forgotten when the node restarts.
    signed_out: BTreeSet<(Harness, bool)>,
    /// The keys of the agents this node runs, by identity. Only ever read from the folder of
    /// agent keys: a person's key is in another folder and is never loaded here.
    keys: HashMap<String, Identity>,
    /// What the log and the folder of agent keys looked like the last time they were looked at,
    /// and what was found.
    looked: Option<(String, Vec<Found>)>,
    /// What was already reported as unable to run, so each thing is reported once.
    reported: HashSet<String>,
    /// What the node has to say. Whoever reads it takes it: `serve` does on every turn.
    pub notes: Vec<Note>,
    /// Step 4: the day: what the log says was spent, and what open sessions spend and hold.
    ledger: Arc<Ledger>,
    /// The day for which the node said the ceiling was reached.
    told_ceiling: Option<u64>,
    /// Step 6c: the day for which the node said the budget was reached.
    told_budget: Option<u64>,
    /// 0.2.4: the agents held back for the budget, each with the reason the node said, while it is spent.
    told_held: HashSet<(String, String)>,
    /// Step 6d: the day for which the node said script sessions reached their cap.
    told_scripts: Option<u64>,
    /// Step 6c: the agents and gates the node said were stuck, while they are.
    told_stuck: std::collections::HashSet<(String, String)>,
    /// The grants waiting for a person that the node has said wait, or found waiting at its start.
    told_grants: std::collections::HashSet<String>,
    /// Step 4: each watched folder as last looked at, by folder and space, and when the next
    /// look is due.
    watched: HashMap<(PathBuf, String), crate::watch::Baseline>,
    /// The watches whose baseline was kept by an earlier node and not yet looked at again:
    /// what their next look finds changed while no node looked.
    offline: HashMap<(PathBuf, String), HashSet<PathBuf>>,
    /// The watches whose folder could not be read at the last look, once a gap was said.
    gapped: HashSet<(PathBuf, String)>,
    /// The kept baselines could not be read: each watch says so once, then looks afresh.
    baselines_lost: bool,
    // Retry a failed save without replaying changes that were already emitted.
    baseline_dirty: bool,
    /// Watched commands: last observed `(exit_code, blake3, last_run_ms)` per `(id, space)`.
    cmd_watched: HashMap<(String, String), crate::watch::CmdBaseline>,
    /// Command watches whose baseline came from an earlier node and has not been re-checked yet.
    cmd_offline: HashSet<(String, String)>,
    /// Command watches that failed/timed out at their last run, once a gap was emitted.
    cmd_gapped: HashSet<(String, String)>,
    /// Next allowed run timestamp after a spawn/run failure or emit write failure (prevents tick spin).
    cmd_retry_at: HashMap<(String, String), u64>,
    /// Watched commands currently executing asynchronously in their own process groups.
    cmd_running: HashMap<(String, String), crate::watch::RunningCmd>,
    /// Cached `cmd_watches.json` entries and the file identity `(ino, len, mtime)` last parsed.
    cmd_watches_sig: Option<(u64, u64, u128)>,
    cmd_watches_cache: Vec<crate::watch::CmdWatch>,
    cmd_baselines_lost: bool,
    cmd_baseline_dirty: bool,
    next_look: u64,
    /// A clock that stops while the machine sleeps, when the node was given one.
    awake: Option<Clock>,
    /// Held while what the file below says is this node's own word, and let go before it.
    _says: Option<std::fs::File>,
    /// Held for as long as the node lives: a second node on the same swarm and the same state
    /// folder would close this one's sessions as lost and wake every agent a second time.
    _only: std::fs::File,
    /// Step 5: the checks of gated spaces that are running.
    checking: Vec<crate::gate::Checking>,
    /// Last JSON written to `<state>/live.json`, so unchanged ticks skip disk writes.
    last_live: String,
    /// Slice 2: the branch and worktree of each open agent that writes.
    worktrees: Worktrees,
    /// Slice 2: a worktree whose removal failed is tried again after this moment, not at every
    /// turn: each try may wait on git's lock files.
    release_after: HashMap<String, u64>,
}

/// Live snapshot of one currently open session, written to `<state>/live.json` by the running
/// node so the TUI and CLI can show real-time progress without waiting for session close.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveSession {
    #[serde(default)]
    pub progress: crate::body::Progress,
    /// Provisional, in the running node's budget units. Not a close record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_estimate: Option<u64>,
    /// 0.2.4: what those units are. None: written by an earlier build, which does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_basis: Option<Basis>,
    pub wake: String,
    pub agent: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub body: String,
    pub opened_at: u64,
    pub turns: u64,
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Read the node's live open-session snapshots from its state folder (empty when none are open).
pub fn read_live(state: &Path) -> Vec<LiveSession> {
    let path = state.join("live.json");
    std::fs::read(&path).ok().filter(|b| b.len() < 256 << 10).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// What the day's budget is held against: the tokens of the sessions that are over, and an estimate
/// for those still open. With it, the sessions it was read from.
pub struct UsedToday {
    pub sessions: Vec<crate::agent::Sat>,
    /// The open ones, as the node last described them.
    pub live: Vec<LiveSession>,
    pub closed: DailyUsage,
    pub basis: Basis,
    pub open: u64,
    /// The open sessions of agents that run on a model, how many of them gave no figure yet, and
    /// how many gave one in other units than `basis`, or in units nobody said: that one is not added.
    pub open_sessions: u64,
    pub open_silent: u64,
    pub open_other: u64,
}

impl UsedToday {
    pub fn read(k: &Kernel, now: u64, basis: Basis) -> Result<UsedToday> {
        UsedToday::with(k, now, basis, read_live(&k.store.state))
    }

    /// `live` is read before, and what is open and what is over at one moment after it: a session
    /// that ends in between is over, and counted once.
    pub fn with(k: &Kernel, now: u64, basis: Basis, mut live: Vec<LiveSession>) -> Result<UsedToday> {
        let (sessions, closed, agents) = k.batch(|| Ok((k.sessions()?, k.usage_today(now)?, k.agents_ever()?)))?;
        let scripts: HashSet<&str> = agents.iter().filter(|a| a.script.is_some()).map(|a| a.id.as_str()).collect();
        live.retain(|row| sessions.iter().any(|s| s.how.is_none() && s.agent == row.agent && s.wake == row.wake));
        let (mut open, mut open_sessions, mut open_silent, mut open_other) = (0u64, 0, 0, 0);
        for sat in sessions.iter().filter(|s| s.how.is_none() && !scripts.contains(s.agent.as_str())) {
            open_sessions += 1;
            match live.iter().find(|l| l.wake == sat.wake).and_then(|l| Some((l.budget_estimate?, l.budget_basis))) {
                Some((n, of)) if of == Some(basis) => open = open.saturating_add(n),
                Some(_) => open_other += 1,
                None => open_silent += 1,
            }
        }
        Ok(UsedToday { sessions, live, closed, basis, open, open_sessions, open_silent, open_other })
    }

    /// None when an open session counts in other units, or in unknown ones: there is no sum of them.
    pub fn all(&self) -> Option<u64> {
        (self.open_other == 0).then(|| self.closed.charged(self.basis).saturating_add(self.open))
    }
}

/// Hand a body the credentials its entry names: variables into `env`, files into its habitat.
/// Returns the files, by their paths inside the habitat, to be removed when the session is
/// over, and the values handed, for the guard. A file is written without following any link
/// the body may have left in its habitat (`inside.rs`), and if anything fails, what was
/// already written is removed: no credential is left with a body that does not run.
///
/// `load` gives a secret by its name; `None` for one to go on without, which only a check
/// does. The node and `ekip body --check` both hand over through here, so that the one
/// cannot leave what the other would have removed.
pub fn hand_secrets(spec: &Spec, habitat: &Path, env: &mut BTreeMap<String, String>, load: &mut dyn FnMut(&str) -> Result<Option<Vec<u8>>>) -> Result<(Vec<String>, guard::Handed)> {
    let mut values = guard::Handed::default();
    for (variable, name) in &spec.secret_env {
        let Some(secret) = load(name)? else { continue };
        values.add(&secret);
        let value = String::from_utf8(secret).map_err(|_| Error::Bad(format!("the secret \"{name}\" is not text, and a variable is")))?;
        env.insert(variable.clone(), value.trim().to_string());
    }
    let mut written = Vec::new();
    for (path, name) in &spec.secret_files {
        let handed = load(name).and_then(|value| match value {
            Some(value) => {
                values.add(&value);
                written.push(path.clone());
                inside::write(habitat, path, &value)
            }
            None => Ok(()),
        });
        if let Err(e) = handed {
            for path in &written {
                let _ = inside::remove(habitat, path);
            }
            return Err(e);
        }
    }
    Ok((written, values))
}

/// A session's own folder, as its tool calls reach it: `emit` from a file and `fetch` into
/// one. Everything goes through `inside.rs`, which follows no link a body left.
struct InFolder<'a> {
    live: &'a Live,
    /// A file was not read because of what it holds, or what it is.
    held: std::cell::Cell<bool>,
}

impl tools::Files for InFolder<'_> {
    /// The bytes of a file the body hands over. Not a credential the node wrote there for
    /// the session, by its path; and not a file that holds one, wherever in the folder it
    /// is: the guard reads the bytes before an event carries them.
    fn read(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        // By what the file is, not by what this path calls it: the same file has more than
        // one spelling, with a second slash, or in other letters where the file system takes
        // no notice of case. So the files the node put there are known by device and number.
        let kept: Vec<(u64, u64)> = self.live.secret_files.iter().filter_map(|kept| inside::identity(&self.live.folder, kept).ok().flatten()).collect();
        let Some(bytes) = inside::read(&self.live.folder, path, max, &kept)? else {
            self.held.set(true);
            return Err(Error::Bad(format!("refused: \"{path}\" is a credential that was handed to this session, and no credential goes into the log")));
        };
        if guard::holds_bytes(&bytes, &self.live.handed.known) {
            self.held.set(true);
            return Err(Error::Bad(format!("refused: \"{path}\" holds a credential that was handed to this session, and no credential goes into the log")));
        }
        Ok(bytes)
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<()> {
        inside::write(&self.live.folder, path, bytes)
    }
}

/// What tells a body where its way out is: the proxy for everything, and this machine reached
/// directly, since the kernel is on it.
pub fn proxy_env(port: u16) -> BTreeMap<String, String> {
    let proxy = format!("http://127.0.0.1:{port}");
    let mut env: BTreeMap<String, String> = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY"].into_iter().map(|name| (name.to_string(), proxy.clone())).collect();
    for name in ["NO_PROXY", "no_proxy"] {
        env.insert(name.to_string(), "127.0.0.1,localhost".to_string());
    }
    env
}

/// Stop a session's body, and take what it knew of the session until then: what it used, its
/// trace, what the kernel's client saw. Whatever ends a session from outside goes through
/// here, so that none of it is lost on one path and kept on another.
fn stopped(live: &mut Live, why: String) -> body::Ended {
    live.running.stop();
    let left = live.running.poll().unwrap_or_default();
    body::Ended { ok: false, capped: true, detail: why, ..left }
}

/// What the node keeps of a token: its hash. The token itself is only with the body.
pub fn token_hash(token: &str) -> String {
    blake3::hash(format!("token\0{token}").as_bytes()).to_hex().to_string()
}

impl Node {
    /// A node over an open kernel. Sessions a previous run left open are closed as lost: their
    /// tokens died with that run.
    pub fn new(mut k: Kernel, clock: Clock, options: Options, bodies: BTreeMap<String, Box<dyn Body>>, url: String, tokens: Tokens) -> Result<Node> {
        k.budget_basis = options.budget_basis;
        let only = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(k.store.state.join("serving"))?;
        if only.try_lock().is_err() {
            return Err(Error::Bad("a node is already running for this swarm on this account".into()));
        }
        // 0.2.4: what this node counts the day's budget in, for who asks from another terminal. An
        // earlier build takes the file above and leaves what it says, so this one also holds the
        // folder, once the file is right: the system lets go of both however the process ends
        only.set_len(0)?;
        std::io::Write::write_all(&mut &only, k.budget_basis.label().as_bytes())?;
        let says = std::fs::File::open(&k.store.state).ok().filter(|folder| folder.lock().is_ok());
        for wake in k.wakes()? {
            if wake.closed.is_none() {
                // what the proxy counted for it, when it counted anything
                let journal = metered_dir(&k).join(&wake.id);
                let metered = crate::model::read_journal(&journal).unwrap_or_default();
                k.close_wake_metered(&wake.id, How::Lost, &BTreeMap::new(), None, &metered)?;
                let _ = std::fs::remove_file(journal);
            }
        }
        let first = k.resume_from_now()?;
        // slice 2: no session is open, so every worktree still there was left by a node that
        // stopped: it goes back to its branch, with whatever it had not committed
        let mut worktrees = Worktrees::load(&k.store.state);
        let cleaned = worktrees.clean();
        let base_limits = (options.max_agents, options.wake.max_running, options.caps.mentions);
        // said once, by the node that saw them written; `holds` and Pulse keep showing them
        let told_grants = k.waiting_grants()?.into_iter().map(|g| g.id).collect();
        let mut node = Node {
            worktrees,
            release_after: HashMap::new(),
            k,
            clock,
            options,
            bodies,
            filed: BTreeMap::new(),
            filed_as_of: None,
            limits_as_of: None,
            base_limits,
            url,
            tokens,
            live: Vec::new(),
            due: HashMap::new(),
            held: HashMap::new(),
            untaken_failures: HashMap::new(),
            needs_review: HashSet::new(),
            signed_out: BTreeSet::new(),
            keys: HashMap::new(),
            looked: None,
            reported: HashSet::new(),
            notes: Vec::new(),
            ledger: Arc::new(Ledger::default()),
            told_ceiling: None,
            told_budget: None,
            told_held: HashSet::new(),
            told_scripts: None,
            told_stuck: std::collections::HashSet::new(),
            told_grants,
            watched: HashMap::new(),
            offline: HashMap::new(),
            gapped: HashSet::new(),
            baselines_lost: false,
            baseline_dirty: false,
            cmd_watched: HashMap::new(),
            cmd_offline: HashSet::new(),
            cmd_gapped: HashSet::new(),
            cmd_retry_at: HashMap::new(),
            cmd_running: HashMap::new(),
            cmd_watches_sig: None,
            cmd_watches_cache: Vec::new(),
            cmd_baselines_lost: false,
            cmd_baseline_dirty: false,
            next_look: 0,
            awake: None,
            _says: says,
            _only: only,
            checking: Vec::new(),
            last_live: String::new(),
        };
        // no session is open: whatever credential a habitat still holds was left by a node
        // that did not get to remove it
        node.sweep();
        // Recreate stops and provider retry windows from the latest signed close.
        let mut seen = HashSet::new();
        let sessions = node.k.sessions()?;
        let names: HashMap<String, String> = node.k.store.agent_keys()?.into_iter().map(|(name, key)| (key, name)).collect();
        let live = node.k.agents()?;
        for sat in sessions.iter().rev() {
            if !seen.insert(sat.agent.clone()) {
                continue;
            }
            if sat.how == Some(How::Lost) {
                // what an earlier build lost is said once, and left to the person
                let Some((agent, name)) = live.iter().find(|a| a.id == sat.agent).and_then(|a| Some((a, names.get(&a.key)?))) else { continue };
                let review = node.k.needs_review(&sessions, &agent.id, &agent.key)?;
                if review {
                    node.needs_review.insert(agent.id.clone());
                }
                if first || node.k.was_cut_off(&sat.wake)? {
                    node.notes.push(Note::CutOff { agent: agent.key.clone(), name: name.clone(), waits: first || review });
                }
                continue;
            }
            if sat.how != Some(How::Failed) || !crate::agent::did_nothing(&sat.usage) {
                continue;
            }
            if let Some((_,key)) = node.k.agent(&sat.agent)? {
                if node.k.needs_review(&sessions, &sat.agent, &key).unwrap_or(false) {
                    node.needs_review.insert(sat.agent.clone());
                } else if let Ok(signal) = node.k.session_signal(sat, &key) {
                    if signal.no_work {
                        node.restore_retry(&sat.agent, signal.outcome);
                    }
                }
            }
        }
        for (agent, what) in cleaned {
            let agent = node.agent_named(&agent);
            node.notes.push(Note::Worktree { agent, what });
        }
        node.load_baselines();
        Ok(node)
    }

    fn restore_retry(&mut self, agent: &str, outcome: crate::recovery::Outcome) {
        if let Some(at) = outcome.retry_at_ms.filter(|at| *at > self.now()) {
            let at = at.min(self.now().saturating_add(PROVIDER_HOLD_MAX_MS));
            self.held.insert(agent.to_owned(), (1, at, "provider retry window".into()));
        }
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Hold sessions to their caps by a clock that stops while the machine sleeps
    /// (milliseconds from any start), and not by the wall clock. To be called before the
    /// first session opens: one that is open was timed by the clock it opened under.
    pub fn cap_by(&mut self, awake: Clock) {
        self.awake = Some(awake);
    }

    /// The time a session's cap is measured in. It only ever makes sense as a difference.
    fn awake_ms(&self) -> u64 {
        self.awake.as_ref().unwrap_or(&self.clock)()
    }

    /// How many sessions are open.
    pub fn running(&self) -> usize {
        self.live.len()
    }

    /// Wakes that are scheduled and not yet due.
    pub fn scheduled(&self) -> usize {
        self.due.len()
    }

    fn habitats(&self) -> PathBuf {
        self.options.habitats.clone().unwrap_or_else(|| self.k.store.habitats())
    }

    /// The port of the kernel's MCP server, which every sealed habitat may reach.
    fn mcp_port(&self) -> Option<u16> {
        self.url.split("://").nth(1)?.split('/').next()?.rsplit(':').next()?.parse().ok()
    }

    /// Step 4: what the day looks like to the node now.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Step 4: a way to its model through the proxy, for a body whose entry says so: the
    /// credential is read here, and stays in this process.
    fn model(&self, spec: Option<&Spec>, session: &str, env: &mut BTreeMap<String, String>) -> Result<Option<Metered>> {
        let Some(spec) = spec else { return Ok(None) };
        let journal = Arc::new(Mutex::new(None));
        let Some((lease, stand_in)) = lease_model(&self.k, spec, session, self.ledger.clone(), Some(journal.clone()), &*self.options.models, (self.clock)(), env)? else { return Ok(None) };
        Ok(Some(Metered { lease, stand_in, journal }))
    }

    /// The habitat of one session, the way out it has, and what the node adds to its
    /// environment. A sealed habitat can name neither the swarm's folder nor the folder that
    /// holds the node's state, and reaches the kernel's port, its own proxy, and nothing else.
    fn habitat(&self, agent: &Agent, spec: Option<&Spec>, model_port: Option<u16>, worktree: Option<Place>) -> Result<Prepared> {
        let folder = self.habitats().join(&agent.id[..16]);
        let mut env = BTreeMap::new();
        match self.profile_of(spec) {
            Profile::Plain => return Ok((Box::new(Folder::new(&agent.id, folder)?), None, env)),
            // its own folder stays a scratch folder beside the others; it works in the project,
            // or, when it writes, in a worktree of its own
            Profile::Open => {
                let open = match worktree {
                    Some(place) => body::Open::new(&agent.id, folder, place.work)?.on_branch(place.branch, place.out),
                    None => body::Open::new(&agent.id, folder, self.project(spec))?,
                };
                return Ok((Box::new(open), None, env));
            }
            Profile::Sealed => {}
        }
        let hosts = spec.map(Spec::hosts).unwrap_or_default();
        let mut ports: Vec<u16> = self.mcp_port().into_iter().chain(model_port).collect();
        let lease = match hosts.is_empty() {
            true => None,
            false => {
                let lease = self.options.egress.lease(&hosts)?;
                ports.push(lease.port());
                env.extend(proxy_env(lease.port()));
                Some(lease)
            }
        };
        let state = self.k.store.state.parent().unwrap_or(&self.k.store.state).to_path_buf();
        let policy = Policy { read: spec.map(Spec::reads).unwrap_or_default(), ports, listen: spec.is_some_and(|s| s.listen), project: spec.and_then(|s| s.project.clone()), never: vec![self.k.store.dir.clone(), state] };
        Ok((Box::new(Sealed::new(&agent.id, folder, policy)?), lease, env))
    }

    /// The habitat a session of this entry runs in: the entry's own, else the node's. A body the
    /// node was started with has no entry, and takes the node's.
    fn profile_of(&self, spec: Option<&Spec>) -> Profile {
        spec.map_or(self.options.profile, |s| s.profile(self.options.profile))
    }

    /// The folder an open session works in: the project its entry names, else the folder the
    /// swarm is in. An agent that writes works in a worktree of it instead (`worktree_for`).
    fn project(&self, spec: Option<&Spec>) -> PathBuf {
        spec.and_then(|s| s.project.clone()).or_else(|| self.k.store.dir.parent().map(Path::to_path_buf)).unwrap_or_else(|| self.k.store.dir.clone())
    }

    /// Slice 2: what the node calls an agent in what it says: its label, else its local name,
    /// else the start of its record.
    fn agent_named(&self, id: &str) -> String {
        let agent = self.k.agents().ok().and_then(|all| all.into_iter().find(|a| a.id == id)).map(|a| (a.key, a.label));
        // an undone agent is no longer among them, and is still known by its label or name
        let (key, label) = agent.or_else(|| self.k.named_by_record(id).ok().flatten()).unzip();
        let name = label.flatten().or_else(|| {
            let key = key?;
            self.k.store.agent_keys().ok()?.into_iter().find(|(_, k)| *k == key).map(|(name, _)| name)
        });
        name.unwrap_or_else(|| id.chars().take(12).collect())
    }

    /// Slice 2: the worktree a session of this agent works in, when it is open, its entry says
    /// it writes, and its project is in a git checkout. None: it works in the project itself.
    fn worktree_for(&mut self, agent: &Agent, spec: Option<&Spec>, now: u64) -> Result<Option<Place>> {
        // slice 3: a spawn that said it does not write gets no worktree, whatever its body says
        let Some(spec) = spec.filter(|s| s.writes && agent.writes != Some(false) && self.profile_of(Some(s)) == Profile::Open) else { return Ok(None) };
        let project = self.project(Some(spec));
        let Some(repo) = crate::worktree::repo_of(&project) else { return Ok(None) };
        let busy: HashSet<String> = self.live.iter().map(|l| l.agent.id.clone()).collect();
        let label = self.agent_named(&agent.id);
        let made = self.worktrees.ensure(&agent.id, &label, &repo, self.options.wake.max_running, &busy, now)?;
        for (id, what) in made.said {
            // a worktree that could not be taken back is said once for each reason
            if what.starts_with("could not") && !self.reported.insert(format!("worktree|{id}|{what}")) {
                continue;
            }
            let agent = self.agent_named(&id);
            self.notes.push(Note::Worktree { agent, what });
        }
        // a worktree left on another branch, or on none, is said once for each thing it has out,
        // and again if it is left there once more after being back on its own branch
        let left = format!("worktree-out|{}|", agent.id);
        match made.out.as_ref() {
            Some(out) if self.reported.insert(format!("{left}{out}")) => {
                self.notes.push(Note::Worktree { agent: label.clone(), what: format!("has {out} out in its worktree, not its own branch {}", made.branch) });
            }
            Some(_) => {}
            None => self.reported.retain(|r| !r.starts_with(&left)),
        }
        // a project that is a folder inside the checkout is the same folder inside the worktree
        let inside = std::fs::canonicalize(&project).ok().and_then(|p| p.strip_prefix(&repo).ok().map(Path::to_path_buf)).unwrap_or_default();
        let work = Some(made.path.join(inside)).filter(|w| w.is_dir()).unwrap_or_else(|| made.path.clone());
        let rust = crate::worktree::has_cargo(&made.path);
        Ok(Some(Place { work, branch: made.branch, out: made.out, rust }))
    }

    /// Slice 2: remove an agent's worktree, its work kept on its branch, and say so. A git
    /// failure is said once and does not stop the node.
    fn release_worktree(&mut self, id: &str, why: &str, forget: bool) {
        let said = self.worktrees.release(id, why, forget);
        let agent = self.agent_named(id);
        match said {
            Ok(lines) => {
                self.release_after.remove(id);
                for (_, what) in lines {
                    self.notes.push(Note::Worktree { agent: agent.clone(), what });
                }
            }
            Err(e) => {
                self.release_after.insert(id.to_string(), self.now().saturating_add(RELEASE_AGAIN_MS));
                if self.reported.insert(format!("worktree|{id}|{e}")) {
                    self.notes.push(Note::Worktree { agent, what: format!("could not have its worktree removed, and keeps it for now: {e}") });
                }
            }
        }
    }

    /// Slice 2: the worktrees of agents that were undone while they had no session go. So does,
    /// tried again, the worktree of an agent that ended with nothing to wake it and could not
    /// have it removed then; once it has armed something since, it keeps it.
    fn forget_undone(&mut self) -> Result<()> {
        let now = self.now();
        for id in self.worktrees.agents() {
            if self.release_after.get(&id).is_some_and(|after| now < *after) || self.live.iter().any(|l| l.agent.id == id) {
                continue;
            }
            if self.k.undone_of(&id)?.is_some() {
                self.release_worktree(&id, "removed, as its agent was undone", true);
                continue;
            }
            if !self.release_after.contains_key(&id) || !self.worktrees.record(&id).is_some_and(|r| r.path.is_some()) {
                continue;
            }
            let armed = match self.k.agents()?.into_iter().find(|a| a.id == id) {
                Some(agent) => !self.k.live_subs(&agent.key)?.is_empty(),
                None => true,
            };
            match armed {
                true => {
                    self.release_after.remove(&id);
                }
                false => self.release_worktree(&id, "removed, as its agent ended with nothing to wake it", false),
            }
        }
        Ok(())
    }

    /// Does this node run both open and sealed bodies? Then every open session starts tainted.
    /// The entries of `bodies.json` count, by the habitat each resolves to, and so does a body
    /// the node was started with, by the node's own habitat. A script body runs sealed, and is
    /// counted only when its agent opens (see `open`).
    fn mixed(&self) -> bool {
        let (mut open, mut other) = body::kinds(&self.filed, self.options.profile);
        if !self.bodies.is_empty() {
            open |= self.options.profile == Profile::Open;
            other |= self.options.profile != Profile::Open;
        }
        open && other
    }

    /// Step 5: finish the checks that ended, and start checks for claims waiting, a few at a
    /// time. A check that cannot start is said once and tried again at the next look.
    fn step_gates(&mut self) -> Result<()> {
        let mut still = Vec::new();
        for mut c in std::mem::take(&mut self.checking) {
            match c.poll() {
                Some(outcome) => {
                    // Plain checks keep output on refusal only and write the exact legacy Op::Admit
                    // record on admission. Opt-in `--scored` checks parse a numeric score from the
                    // last non-empty line on admission (and keep an output blob only when
                    // `--show-output` is also turned on).
                    let (output, score) = if outcome.is_err() {
                        (if c.keep_output() { c.output() } else { None }, None)
                    } else if c.is_scored() {
                        let raw = c.output();
                        let score = raw.as_deref().and_then(crate::gate::parse_score);
                        let kept = if c.keep_output() { raw } else { None };
                        (kept, score)
                    } else {
                        (None, None)
                    };
                    self.k.judge_scored(&c.claim, outcome.clone(), output, score)?;
                    self.notes.push(Note::Judged { claim: c.claim.id.clone(), admitted: outcome.is_ok(), why: outcome.err() });
                    let folder = c.folder().to_path_buf();
                    drop(c);
                    let mut tmp = folder.clone().into_os_string();
                    tmp.push(".tmp");
                    for f in [folder, PathBuf::from(tmp)] {
                        let _ = inside::unlock(&f);
                        let _ = std::fs::remove_dir_all(&f);
                    }
                }
                None => still.push(c),
            }
        }
        self.checking = still;
        if self.checking.len() >= crate::gate::CHECKS_AT_ONCE {
            return Ok(());
        }
        let claims = self.k.claims()?;
        if claims.is_empty() {
            return Ok(());
        }
        let checks = crate::gate::checks(&self.k.store)?;
        let state = self.k.store.state.parent().unwrap_or(&self.k.store.state).to_path_buf();
        // the oldest claim of each writer with no check running goes first, then the rest: so
        // a writer with several slow claims waiting does not take every slot from the others,
        // and still has them all when nobody else waits
        let busy: HashSet<String> = self.checking.iter().map(|c| c.claim.by.clone()).collect();
        let mut first = HashSet::new();
        let (firsts, rest): (Vec<_>, Vec<_>) = claims.into_iter().partition(|c| !busy.contains(&c.by) && first.insert(c.by.clone()));
        for claim in firsts.into_iter().chain(rest) {
            if self.checking.len() >= crate::gate::CHECKS_AT_ONCE {
                break;
            }
            if self.checking.iter().any(|c| c.claim.id == claim.id) {
                continue;
            }
            // a check sees the body alone: a claim with tags it never saw is not admitted (S5P2-F3)
            let unchecked = self.k.unchecked_tags(&claim.id)?;
            if !unchecked.is_empty() {
                let why = format!("tags are not checked, and this claim carries {} besides mentions: write what is to be checked in the body", unchecked.len());
                self.k.judge(&claim, Err(why.clone()))?;
                self.notes.push(Note::Judged { claim: claim.id.clone(), admitted: false, why: Some(why) });
                continue;
            }
            let Some(check) = checks.get(&claim.check) else {
                if self.reported.insert(format!("check {}", claim.check)) {
                    self.notes.push(Note::Judged { claim: claim.id.clone(), admitted: false, why: Some(format!("no check named {} is declared on this node: `{} check`", claim.check, crate::NAME)) });
                }
                continue;
            };
            match crate::gate::start(&self.k, claim.clone(), check, &self.habitats(), vec![self.k.store.dir.clone(), state.clone()]) {
                Ok(c) => self.checking.push(c),
                Err(e) => {
                    if self.reported.insert(format!("claim {}", claim.id)) {
                        self.notes.push(Note::Judged { claim: claim.id.clone(), admitted: false, why: Some(format!("its check could not start: {e}")) });
                    }
                }
            }
        }
        Ok(())
    }

    /// Remove what a node that was killed may have left: the secret files of every body, in
    /// every habitat. A node that ends a session removes them itself; one that is killed
    /// does not get to.
    fn sweep(&self) {
        let Ok(bodies) = body::bodies(&self.k.store) else { return };
        let paths: Vec<&String> = bodies.values().flat_map(|spec| spec.secret_files.keys().chain(&spec.forget)).collect();
        let Ok(entries) = std::fs::read_dir(self.habitats()) else { return };
        for entry in entries.flatten() {
            let habitat = entry.path();
            // a habitat, not the temporary folder beside one, and not a link left in its place
            if habitat.extension().is_some_and(|e| e == "tmp") || !matches!(inside::is_folder(&habitat), Ok(true)) {
                continue;
            }
            for path in &paths {
                let _ = inside::remove(&habitat, path);
            }
        }
    }

    /// Read `bodies.json` again if it changed since it was last read.
    fn reload_bodies(&mut self) -> Result<()> {
        let as_of = std::fs::metadata(self.k.store.state.join("bodies.json")).ok().and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        if as_of != self.filed_as_of {
            self.filed = body::bodies(&self.k.store)?;
            self.filed_as_of = as_of;
        }
        Ok(())
    }

    /// Read `limits.json` again if it changed since it was last read, updating live scale caps.
    fn reload_limits(&mut self) -> Result<()> {
        let as_of = std::fs::metadata(self.k.store.state.join("limits.json")).ok().and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        if as_of != self.limits_as_of {
            let limits = read_limits(&self.k.store)?;
            limit_options(&mut self.options, self.base_limits, &limits);
            self.limits_as_of = as_of;
        }
        Ok(())
    }

    /// Step 6d: what a script body is, with no option to widen it: its interpreter run sealed on
    /// the file `script` in its own folder, reading the interpreter and its runtime and nothing
    /// else besides the system: no host, no model, no secret, no project. Short.
    fn script_spec(&self, agent: &Agent) -> std::result::Result<Spec, String> {
        if self.options.profile == Profile::Plain {
            return Err("a script body runs sealed, and this node runs plain habitats".to_string());
        }
        let declared = body::interpreters(&self.k.store).map_err(|e| e.to_string())?;
        let Some(interpreter) = declared.get(&agent.body) else { return Err(format!("no interpreter named \"{}\" is declared on this node", agent.body)) };
        let mut read = interpreter.read.clone();
        read.push(interpreter.path.clone());
        let mut argv = interpreter.command();
        argv.push("script".to_string());
        Ok(Spec { read, caps: body::Limits { ms: Some(SCRIPT_MS), ..body::Limits::default() }, habitat: Some(Profile::Sealed), ..Spec::command(argv, BTreeMap::new()) })
    }

    /// Slice 3: does a session of a body of this name run sealed here? A body the node was
    /// started with takes the node's habitat; one with an entry, its entry's.
    fn runs_sealed(&self, name: &str) -> bool {
        let node = self.options.profile;
        match (self.bodies.contains_key(name), self.filed.get(name)) {
            (true, _) => node == Profile::Sealed,
            (false, Some(spec)) => spec.profile(node) == Profile::Sealed,
            (false, None) => false,
        }
    }

    /// Can this node run a body of this name?
    pub fn has_body(&self, name: &str) -> bool {
        self.bodies.contains_key(name) || self.filed.contains_key(name)
    }

    /// May this node open a session for this agent, and with which key? Never for a key that
    /// is a person's, whatever the log says, and only with a key from the folder of agent keys.
    pub fn can_run(&mut self, agent: &Agent) -> std::result::Result<Identity, String> {
        match self.k.is_person(&agent.key) {
            Ok(false) => {}
            Ok(true) => return Err("its key is a person's, and a person is never run as an agent".into()),
            Err(e) => return Err(e.to_string()),
        }
        self.keys.get(&agent.key).cloned().ok_or_else(|| "this node does not hold its key".to_string())
    }

    /// What the log and the folder of agent keys look like, cheaply: it changes whenever a
    /// writer's file grows or an agent's key arrives. A key can arrive after the record that
    /// names it, so the log alone does not say whether there is something new to look at.
    fn version(&self) -> Result<String> {
        let log: String = self.k.tx(|| Ok(self.k.conn.query_row("SELECT COUNT(*) || ':' || COALESCE(SUM(lines), 0) FROM files", [], |r| r.get(0))?))?;
        let mut keys: Vec<String> = match std::fs::read_dir(self.k.store.state.join("agents")) {
            Ok(entries) => entries.filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned())).collect(),
            Err(_) => Vec::new(),
        };
        keys.sort();
        Ok(format!("{log}|{}", keys.join(",")))
    }

    /// The agents this node can run and that are not running, each with what should wake it.
    /// Read from the log again only when the log or the folder of agent keys changed.
    fn waiting(&mut self) -> Result<Vec<Waiting>> {
        let version = self.version()?;
        if self.looked.as_ref().is_none_or(|(seen, _)| *seen != version) {
            self.keys.clear();
            for (name, id) in self.k.store.agent_keys()? {
                self.keys.insert(id, self.k.store.load_agent_key(&name)?);
            }
            let mut found = Vec::new();
            for agent in self.k.agents()? {
                match self.can_run(&agent) {
                    Ok(key) => {
                        let mut triggers = self.k.triggers(&agent, &key)?;
                        if self.needs_review.contains(&agent.id) {
                            self.k.keep_a_persons_news(&agent.id, &mut triggers)?;
                        }
                        let rested = self.k.last_wake(&agent.id)?.and_then(|wake| wake.closed_at);
                        found.push(Found { agent, triggers, rested });
                    }
                    // another node's agent is not this node's business
                    Err(why) if self.keys.contains_key(&agent.key) => self.cannot_run(&agent, why),
                    Err(_) => {}
                }
            }
            self.looked = Some((version, found));
        }
        let found = self.looked.as_ref().map(|l| l.1.as_slice()).unwrap_or_default();
        Ok(found
            .iter()
            .filter(|f| !self.live.iter().any(|l| l.agent.id == f.agent.id))
            .map(|f| Waiting { agent: f.agent.id.clone(), triggers: f.triggers.clone(), due: self.due.get(&f.agent.id).copied(), rested: f.rested, held_until: self.held.get(&f.agent.id).map(|h| h.1) })
            .collect())
    }

    /// One turn of the wake loop: close the sessions whose body is over or past the cap, look
    /// for what should wake whom, and open the sessions that are due. Returns the next moment
    /// at which something becomes due by the clock alone.
    pub fn tick(&mut self) -> Result<Option<u64>> {
        let now = self.now();
        self.reap()?;
        if now >= self.next_look {
            self.next_look = now.saturating_add(crate::watch::EVERY_MS);
            self.look_at_watched();
        }
        self.look_at_cmd_watched(now);
        self.reload_bodies()?;
        self.reload_limits()?;
        // Step 5: holds, before anything wakes: what is held, released or taken back
        for moved in self.k.step_holds(now)? {
            self.notes.push(Note::Moved(moved));
        }
        self.step_gates()?;
        self.forget_undone()?;
        let waiting = self.waiting()?;
        // Step 6c: an agent stuck on a gate, said once while it is
        let mut stuck_now = std::collections::HashSet::new();
        for agent in self.k.agents()? {
            for (gate, refused) in self.k.stuck(&agent.key)? {
                let at = (agent.key.clone(), gate.clone());
                if !self.told_stuck.contains(&at) {
                    self.notes.push(Note::Stuck { agent: agent.key.clone(), gate, refused });
                }
                stuck_now.insert(at);
            }
        }
        self.told_stuck = stuck_now;
        for g in self.k.waiting_grants()? {
            if self.told_grants.insert(g.id.clone()) {
                self.notes.push(Note::GrantWaits { agent: g.by, grant: g.id });
            }
        }
        // the day, as the log says it, under what open sessions spend and hold
        let day = self.k.day(now)?;
        self.ledger.set(day.ceiling, day.spent);
        let mut plan = wake::plan(now, &waiting, self.live.len(), &self.options.wake);
        if self.ledger.open_to_new() {
            // said again if the day closes again: a person raised the ceiling, and it was spent
            self.told_ceiling = None;
        } else {
            plan.start.clear();
            if let Some(c) = day.ceiling.filter(|_| self.told_ceiling != Some(day.start)) {
                self.told_ceiling = Some(day.start);
                self.notes.push(Note::Ceiling { spent: self.ledger.spent().0, per_day: c.per_day });
            }
        }
        // Step 6d: past the day's cap on sessions of script bodies, only a person opens one
        let scripts = self.k.scripts_today(now)?;
        if scripts >= crate::agent::SCRIPT_SESSIONS_MAX {
            let script_agents: std::collections::HashSet<String> = self.k.agents()?.into_iter().filter(|a| a.script.is_some()).map(|a| a.id).collect();
            plan.start.retain(|a| !script_agents.contains(a) || waiting.iter().find(|w| w.agent == *a).is_some_and(|w| w.triggers.iter().any(|t| matches!(t, Trigger::Event { person: true, .. }))));
            if self.told_scripts != Some(day.start) {
                self.told_scripts = Some(day.start);
                self.notes.push(Note::Scripts { opened: scripts, per_day: crate::agent::SCRIPT_SESSIONS_MAX });
            }
        }
        // Step 6c: past the day's budget in tokens (counting both closed and running sessions),
        // only a wake a person caused or a 0-token script body opens (scripts are bounded by
        // `scripts/day`, not token budgets).
        if let Some(per_day) = self.k.budget()? {
            let used = self.k.tokens_today(now)?.saturating_add(self.open_budget_tokens());
            if used >= per_day {
                let script_agents: std::collections::HashSet<String> = self.k.agents()?.into_iter().filter(|a| a.script.is_some()).map(|a| a.id).collect();
                let by_person = |w: &Waiting| w.triggers.iter().any(|t| matches!(t, Trigger::Event { person: true, .. }));
                // what would open now: due by this turn's plan, which may have moved a wake or
                // cancelled one whose reason is gone
                let at = |w: &Waiting| plan.schedule.iter().find(|(agent, _)| *agent == w.agent).map(|(_, at)| *at).or(w.due);
                let due = |w: &Waiting| !plan.cancel.contains(&w.agent) && at(w).is_some_and(|at| at <= now) && w.triggers.iter().any(|t| t.fired(now, &self.options.wake));
                let held: Vec<&Waiting> = waiting.iter().filter(|w| due(w) && !script_agents.contains(&w.agent) && !by_person(w)).collect();
                plan.start.retain(|a| !held.iter().any(|w| w.agent == *a));
                if self.told_budget != Some(day.start) {
                    self.told_budget = Some(day.start);
                    self.notes.push(Note::Budget { used, per_day });
                }
                for w in held {
                    let fired: Vec<&Trigger> = w.triggers.iter().filter(|t| t.fired(now, &self.options.wake)).collect();
                    if self.told_held.insert((w.agent.clone(), format!("{:?}", fired.last()))) {
                        self.say_held(&w.agent, &fired)?;
                    }
                }
            } else {
                self.told_budget = None;
                self.told_held.clear();
            }
        }
        for agent in plan.cancel {
            self.due.remove(&agent);
        }
        for (agent, at) in plan.schedule {
            self.due.insert(agent, at);
        }
        for agent in &plan.start {
            let triggers = waiting.iter().find(|w| w.agent == *agent).map(|w| w.triggers.clone()).unwrap_or_default();
            self.open(agent, &triggers, now)?;
        }
        self.sync_live();
        let next = if !self.cmd_running.is_empty() {
            let poll_at = now.saturating_add(50);
            Some(plan.next.map_or(poll_at, |t| t.min(poll_at)))
        } else {
            plan.next
        };
        Ok(next)
    }

    /// 0.2.4: say what the wake of an agent that is held back for the budget was for. A post is
    /// quoted when every person whose key is here may read it, and nothing is written.
    fn say_held(&mut self, agent: &str, fired: &[&Trigger]) -> Result<()> {
        let Some((_, key)) = self.k.agent(agent)? else { return Ok(()) };
        let name = self.k.store.agent_keys()?.into_iter().find(|(_, id)| *id == key).map_or_else(|| key[..key.len().min(8)].to_string(), |(name, _)| name);
        let posts: Vec<&String> = fired.iter().filter_map(|t| if let Trigger::Event { id, .. } = t { Some(id) } else { None }).collect();
        // a post that cannot be shown, damaged or not the person's to read, is not named, and stops nothing
        let about = match (posts.last().and_then(|id| self.k.first_words(id, FIRST_WORDS).ok().flatten()), fired.last()) {
            (Some((by, space, words)), _) => About::Post { by, space, words, more: posts.len() - 1 },
            (None, Some(Trigger::Spawn)) => About::Other("its first session"),
            (None, Some(Trigger::Timer { .. })) => About::Other("its timer, which has run out"),
            (None, Some(Trigger::Count { .. })) => About::Other("the posts it waited for, which are all in"),
            (None, Some(Trigger::CutOff { .. })) => About::Other("the work it was cut off from when ekip stopped"),
            (None, Some(Trigger::ChildFailed { .. })) => About::Other("a session of a helper of its, which did not end well"),
            (None, Some(Trigger::Refused { .. } | Trigger::Admitted { .. })) => About::Other("the answer of a check to what it claimed"),
            (None, _) => About::Other("a post"),
        };
        self.notes.push(Note::HeldForBudget { name, about });
        Ok(())
    }

    /// Write current open-session activity to `<state>/live.json` when changed.
    fn sync_live(&mut self) {
        let rows: Vec<LiveSession> = self
            .live
            .iter()
            .map(|l| {
                let act = l.running.activity().unwrap_or_default();
                LiveSession {
                    progress: act.progress,
                    budget_estimate: l.running.budget_tokens(self.k.budget_basis),
                    budget_basis: Some(self.k.budget_basis),
                    wake: l.wake.clone(),
                    agent: l.agent.id.clone(),
                    key: l.agent.key.clone(),
                    label: l.agent.label.clone(),
                    body: l.agent.body.clone(),
                    opened_at: l.opened_at,
                    turns: act.turns,
                    tool_calls: act.tool_calls,
                    last_tool: act.last_tool,
                    model: act.model,
                }
            })
            .collect();
        let Ok(encoded) = serde_json::to_string(&rows) else { return };
        if encoded == self.last_live {
            return;
        }
        let path = self.k.store.state.join("live.json");
        let tmp = self.k.store.state.join(format!("live.json.tmp{}", std::process::id()));
        if std::fs::write(&tmp, encoded.as_bytes()).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            self.last_live = encoded;
        }
    }

    /// Step 4: the baselines an earlier node kept in `watched.json`. One that cannot be read
    /// is put aside as `watched.json.bad`, and each watch says so with a gap event.
    fn load_baselines(&mut self) {
        let state = self.k.store.state.clone();
        match crate::watch::baselines(&state) {
            Ok(all) => {
                for b in all {
                    let place = (b.folder.clone(), b.space.clone());
                    self.offline.insert(place.clone(), HashSet::from([PathBuf::new()]));
                    self.watched.insert(place, b);
                }
            }
            Err(e) => {
                self.baselines_lost = true;
                let why = match std::fs::rename(state.join("watched.json"), state.join("watched.json.bad")) {
                    Ok(()) => format!("{e}: it is put aside as watched.json.bad, and each folder is looked at afresh"),
                    Err(moved) => format!("{e}: it could not be put aside ({moved}), and each folder is looked at afresh"),
                };
                self.notes.push(Note::Unwatched { folder: "watched.json".into(), why });
            }
        }
        match crate::watch::cmd_baselines(&state) {
            Ok(all) => {
                for b in all {
                    let place = (b.id.clone(), b.space.clone());
                    self.cmd_offline.insert(place.clone());
                    self.cmd_watched.insert(place, b);
                }
            }
            Err(e) => {
                self.cmd_baselines_lost = true;
                let why = match std::fs::rename(state.join("cmd_watched.json"), state.join("cmd_watched.json.bad")) {
                    Ok(()) => format!("{e}: it is put aside as cmd_watched.json.bad, and each watched command is run afresh"),
                    Err(moved) => format!("{e}: it could not be put aside ({moved}), and each watched command is run afresh"),
                };
                self.notes.push(Note::Unwatched { folder: "cmd_watched.json".into(), why });
            }
        }
    }

    /// Step 4: look at each watched folder, and write what changed since the last look as
    /// events of its adapter, which this node stamps outside. The last look is kept in
    /// `watched.json`, so the first look after a start compares to what an earlier node saw:
    /// its events are tagged `offline`, for only the sum of what changed in between is known.
    /// A look that fails keeps the last one, and says `gap` once until a look succeeds. With
    /// no last look (a new watch, or kept baselines that could not be read) a look only
    /// remembers.
    fn look_at_watched(&mut self) {
        let watches = match crate::watch::watches(&self.k.store.state) {
            Ok(watches) => watches,
            Err(e) => {
                if self.reported.insert(format!("watches.json|{e}")) {
                    self.notes.push(Note::Unwatched { folder: "watches.json".into(), why: e.to_string() });
                }
                return;
            }
        };
        let skip = [self.k.store.dir.clone(), self.k.store.state.clone(), self.habitats()];
        let skip: Vec<PathBuf> = skip.iter().map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())).collect();
        let mut seen_now = HashMap::new();
        let lost = std::mem::take(&mut self.baselines_lost);
        let places: HashSet<(PathBuf, String)> = watches.iter().map(|w| (w.folder.clone(), w.space.clone())).collect();
        for w in watches {
            let place = (w.folder.clone(), w.space.clone());
            if lost {
                self.say_gap(&w, "baseline unreadable");
            }
            use crate::watch::Coverage;
            let scan = crate::watch::scan(&w.folder, &skip, crate::watch::FILES);
            let gap = match &scan {
                None | Some((_, Coverage::Partial(_))) => Some("unreadable"),
                Some((_, Coverage::FileLimit)) => Some("file limit"),
                _ => None,
            };
            if let Some(reason) = gap {
                if self.reported.insert(format!("{}|{reason}", w.folder.display())) {
                    let why = match &scan {
                        None => "folder unavailable. Retrying".into(),
                        Some((_, Coverage::FileLimit)) => format!("over {} files. Tracking a limited set of paths. Narrow the watch", crate::watch::FILES),
                        _ => "some paths are unreadable. Still watching readable files".into(),
                    };
                    self.notes.push(Note::Unwatched { folder: w.folder.display().to_string(), why });
                }
                if !self.gapped.contains(&place) && self.say_gap(&w, reason) {
                    self.gapped.insert(place.clone());
                }
            } else {
                self.gapped.remove(&place);
            }
            let Some((mut now, coverage)) = scan else {
                if let Some(before) = self.watched.get(&place) {
                    seen_now.insert(place, before.clone());
                }
                continue;
            };
            // Older nodes saved no baseline. Start with the files we can see,
            // then keep that set stable even if directory enumeration changes.
            let previous = self.watched.get(&place);
            let truncated_seed = coverage == Coverage::FileLimit && previous.is_none_or(|b| b.truncated_seed);
            if let Some(before) = previous {
                crate::watch::reconcile(&w.folder, &skip, &before.files, &mut now, &coverage);
            }
            if coverage == Coverage::DepthLimit && self.reported.insert(format!("{}|cut", w.folder.display())) {
                self.notes.push(Note::Unwatched { folder: w.folder.display().to_string(), why: format!("only files up to {} folders deep are watched", crate::watch::DEPTH) });
            }
            if let Some(before) = previous {
                let mut changes = crate::watch::changes(&before.files, &now);
                if before.truncated_seed {
                    // The first listing within the limit completes the baseline.
                    // We cannot prove that any newly visible file is new.
                    changes.retain(|c| !matches!(c, crate::watch::Change::Added(_)));
                }
                if let Err(e) = self.write_changes(&w, &changes, &now, self.offline.get(&place)) {
                    if self.reported.insert(format!("{}|{e}", w.folder.display())) {
                        self.notes.push(Note::Unwatched { folder: w.folder.display().to_string(), why: e.to_string() });
                    }
                    // not remembered: the changes are tried again at the next look
                    seen_now.insert(place, before.clone());
                    continue;
                }
            }
            if let Some(previous) = self.offline.remove(&place) {
                if let Coverage::Partial(mut missing) = coverage {
                    missing.retain(|path| path.ancestors().any(|a| previous.contains(a)));
                    if !missing.is_empty() { self.offline.insert(place.clone(), missing); }
                }
            }
            seen_now.insert(place, crate::watch::Baseline { folder: w.folder, space: w.space, files: now, truncated_seed });
        }
        // a watch no longer in watches.json is no longer kept
        self.offline.retain(|p, _| seen_now.contains_key(p));
        self.gapped.retain(|p| places.contains(p));
        if self.baseline_dirty || seen_now != self.watched {
            let all: Vec<_> = seen_now.values().cloned().collect();
            let saved = crate::watch::set_baselines(&self.k.store.state, &all);
            self.baseline_dirty = saved.is_err();
            if let Err(e) = saved {
                if self.reported.insert(format!("watched.json|{e}")) {
                    self.notes.push(Note::Unwatched { folder: "watched.json".into(), why: format!("the last look cannot be kept: {e}") });
                }
            }
        }
        self.watched = seen_now;
    }

    /// Poll running watched commands without blocking the tick, start any due command watch in
    /// its own detached process group, emit one `outside` event tagged `["cmd"]` (and `"offline"`
    /// across restarts) only when its exit code or output hash changed, and persist baselines in
    /// `cmd_watched.json`.
    fn look_at_cmd_watched(&mut self, now: u64) {
        let sig = crate::watch::cmd_watches_sig(&self.k.store.state);
        if sig != self.cmd_watches_sig {
            match sig {
                None => {
                    self.cmd_watches_cache.clear();
                    self.cmd_watches_sig = None;
                }
                Some(_) => match crate::watch::cmd_watches(&self.k.store.state) {
                    Ok(watches) => {
                        self.cmd_watches_cache = watches;
                        self.cmd_watches_sig = sig;
                    }
                    Err(e) => {
                        if self.reported.insert(format!("cmd_watches.json|{e}")) {
                            self.notes.push(Note::Unwatched { folder: "cmd_watches.json".into(), why: e.to_string() });
                        }
                        return;
                    }
                },
            }
        }
        if self.cmd_watches_cache.is_empty() && self.cmd_running.is_empty() && self.cmd_watched.is_empty() {
            return;
        }
        let watches = self.cmd_watches_cache.clone();
        let active: HashSet<(String, String)> = watches.iter().map(|w| (w.id.clone(), w.space.clone())).collect();
        let lost = std::mem::take(&mut self.cmd_baselines_lost);
        let mut changed_baselines = false;

        // Drop (and kill the process group of) any running watch that was removed.
        self.cmd_running.retain(|p, _| active.contains(p));

        // 1. Poll already-running commands non-blockingly and harvest any that finished or timed out.
        let mut finished = Vec::new();
        let running_places: Vec<(String, String)> = self.cmd_running.keys().cloned().collect();
        for place in running_places {
            let outcome = self.cmd_running.get_mut(&place).and_then(crate::watch::RunningCmd::poll);
            if let Some(res) = outcome {
                if let Some(run) = self.cmd_running.remove(&place) {
                    finished.push((place, run.watch.clone(), run.was_offline, res));
                }
            }
        }
        for (place, w, was_offline, res) in finished {
            if self.finish_cmd_watch(&place, &w, was_offline, res, now) {
                changed_baselines = true;
            }
        }

        // 2. Start any watch that is due and not currently running (non-blocking spawn).
        for w in watches {
            let place = (w.id.clone(), w.space.clone());
            if lost {
                self.say_cmd_gap(&w, "baseline unreadable");
            }
            if self.cmd_running.contains_key(&place) {
                continue;
            }
            if self.cmd_retry_at.get(&place).is_some_and(|&at| now < at) {
                continue;
            }
            let was_offline = self.cmd_offline.contains(&place);
            let previous = self.cmd_watched.get(&place);
            let due = match previous {
                None => true,
                Some(prev) => was_offline || now >= prev.last_run_ms.saturating_add(w.every_ms),
            };
            if !due {
                continue;
            }
            match crate::watch::start_cmd(w.clone(), now, was_offline) {
                Ok(running) => {
                    self.cmd_running.insert(place, running);
                }
                Err(why) => {
                    if self.finish_cmd_watch(&place, &w, was_offline, Err(why), now) {
                        changed_baselines = true;
                    }
                }
            }
        }

        let before_len = self.cmd_watched.len();
        self.cmd_watched.retain(|p, _| active.contains(p));
        self.cmd_offline.retain(|p| active.contains(p));
        self.cmd_gapped.retain(|p| active.contains(p));
        self.cmd_retry_at.retain(|p, _| active.contains(p));
        if self.cmd_watched.len() != before_len {
            changed_baselines = true;
        }

        if self.cmd_baseline_dirty || changed_baselines {
            let all: Vec<_> = self.cmd_watched.values().cloned().collect();
            let saved = crate::watch::set_cmd_baselines(&self.k.store.state, &all);
            self.cmd_baseline_dirty = saved.is_err();
            if let Err(e) = saved {
                if self.reported.insert(format!("cmd_watched.json|{e}")) {
                    self.notes.push(Note::Unwatched { folder: "cmd_watched.json".into(), why: format!("the last look cannot be kept: {e}") });
                }
            }
        }
    }

    fn finish_cmd_watch(
        &mut self,
        place: &(String, String),
        w: &crate::watch::CmdWatch,
        was_offline: bool,
        outcome: std::result::Result<crate::watch::CmdResult, String>,
        now: u64,
    ) -> bool {
        let previous = self.cmd_watched.get(place).cloned();
        match outcome {
            Err(why) => {
                if self.reported.insert(format!("{}|{why}", w.id)) {
                    self.notes.push(Note::Unwatched { folder: w.id.clone(), why: why.clone() });
                }
                if !self.cmd_gapped.contains(place) && self.say_cmd_gap(w, &why) {
                    self.cmd_gapped.insert(place.clone());
                }
                self.cmd_retry_at.insert(place.clone(), now.saturating_add(w.every_ms));
                if let Some(mut prev) = previous {
                    prev.last_run_ms = now;
                    self.cmd_watched.insert(place.clone(), prev);
                    true
                } else {
                    false
                }
            }
            Ok(res) => {
                let is_initial = previous.is_none();
                let diff = previous.as_ref().is_some_and(|p| p.exit_code != res.exit_code || p.blake3 != res.blake3);
                if is_initial || diff {
                    let mut tags = vec!["cmd".to_string()];
                    if is_initial {
                        tags.push("initial".to_string());
                    } else if was_offline {
                        tags.push("offline".to_string());
                    }
                    let emit_res = self.k.store.load_agent_key(&w.key).and_then(|key| {
                        let body = crate::watch::cmd_body(w, &res);
                        self.k.session(key).emit(&w.space, crate::Content::Text(body), &[], &tags, None, None).map(|_| ())
                    });
                    if let Err(e) = emit_res {
                        if self.reported.insert(format!("{}|{e}", w.id)) {
                            self.notes.push(Note::Unwatched { folder: w.id.clone(), why: e.to_string() });
                        }
                        // Back off for a full interval so a write error never spins on every tick,
                        // while keeping the old baseline so the un-emitted diff is retried later.
                        self.cmd_retry_at.insert(place.clone(), now.saturating_add(w.every_ms));
                        return false;
                    }
                }
                self.cmd_gapped.remove(place);
                self.cmd_retry_at.remove(place);
                self.cmd_offline.remove(place);
                let next = crate::watch::CmdBaseline {
                    id: w.id.clone(),
                    space: w.space.clone(),
                    exit_code: res.exit_code,
                    blake3: res.blake3,
                    last_run_ms: now,
                };
                if self.cmd_watched.get(place) != Some(&next) {
                    self.cmd_watched.insert(place.clone(), next);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn say_cmd_gap(&mut self, w: &crate::watch::CmdWatch, why: &str) -> bool {
        let written = self.k.store.load_agent_key(&w.key).and_then(|key| {
            let body = json!({ "watch": w.id, "gap": why }).to_string();
            self.k.session(key).emit(&w.space, crate::Content::Text(body), &[], &["cmd".to_string(), "gap".to_string()], None, None).map(|_| ())
        });
        match written {
            Ok(()) => true,
            Err(e) => {
                if self.reported.insert(format!("{}|{e}", w.id)) {
                    self.notes.push(Note::Unwatched { folder: w.id.clone(), why: e.to_string() });
                }
                false
            }
        }
    }

    /// One event in the watch's space that says its changes are not all known. False when it
    /// could not be written.
    fn say_gap(&mut self, w: &crate::watch::Watch, why: &str) -> bool {
        let written = self.k.store.load_agent_key(&w.key).and_then(|key| {
            let body = json!({ "gap": why }).to_string();
            self.k.session(key).emit(&w.space, crate::Content::Text(body), &[], &["file".to_string(), "gap".to_string()], None, None).map(|_| ())
        });
        match written {
            Ok(()) => true,
            Err(e) => {
                if self.reported.insert(format!("{}|{e}", w.folder.display())) {
                    self.notes.push(Note::Unwatched { folder: w.folder.display().to_string(), why: e.to_string() });
                }
                false
            }
        }
    }

    fn write_changes(&self, w: &crate::watch::Watch, changes: &[crate::watch::Change], now: &BTreeMap<String, crate::watch::Seen>, offline: Option<&HashSet<PathBuf>>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let adapter = self.k.session(self.k.store.load_agent_key(&w.key)?);
        let tags = |word: &str, path: Option<&str>| {
            let mut tags = vec!["file".to_string(), word.to_string()];
            if offline.is_some_and(|roots| path.is_none_or(|p| std::path::Path::new(p).ancestors().any(|a| roots.contains(a)))) {
                tags.push("offline".to_string());
            }
            tags
        };
        self.k.batch(|| {
            for change in changes.iter().take(crate::watch::EVENTS) {
                let body = crate::watch::body(&w.folder, change, now);
                adapter.emit(&w.space, crate::Content::Text(body), &[], &tags(change.word(), Some(change.path())), None, None)?;
            }
            if changes.len() > crate::watch::EVENTS {
                let body = json!({ "changes": changes.len(), "shown": crate::watch::EVENTS }).to_string();
                adapter.emit(&w.space, crate::Content::Text(body), &[], &tags("more", None), None, None)?;
            }
            Ok(())
        })
    }

    fn reap(&mut self) -> Result<()> {
        let awake = self.awake_ms();
        let budget_spent = self.budget_spent()?;
        let mut i = 0;
        while i < self.live.len() {
            let over = match self.live[i].running.poll() {
                Some(ended) => Some((if ended.capped { How::Capped } else if ended.ok { How::Ended } else { How::Failed }, ended)),
                // a person undid its spawn: it is no agent any more, and its session ends here
                None if self.k.undone_of(&self.live[i].agent.id)?.is_some() && !matches!(self.k.is_person(&self.live[i].agent.key), Ok(true)) => Some((How::Capped, stopped(&mut self.live[i], "its spawn was undone".to_string()))),
                None if self.ending_of(i, awake, budget_spent)? => {
                    // the grace is over. A body counts what it can too, and gives its harness
                    // time to end its turn. The node leaves it that time.
                    let live = &mut self.live[i];
                    let ending = match live.asked_at {
                        Some(at) => awake.saturating_sub(at) <= body::WIND_DOWN_MS,
                        None => {
                            live.asked_at = Some(awake);
                            live.running.wind_down()
                        }
                    };
                    let why = match live.ending {
                        Some((Ending::Budget, _)) => "the day's budget in tokens is spent".to_string(),
                        _ => format!("stalled: no tool call and no output for {} ms, and {} ms more after it was warned", live.cap_ms, self.options.grace_ms),
                    };
                    (!ending).then(|| (How::Capped, stopped(live, why)))
                }
                None => None,
            };
            match over {
                Some((how, ended)) => {
                    let live = self.live.remove(i);
                    self.close(live, how, ended)?;
                }
                None => i += 1,
            }
        }
        Ok(())
    }

    fn open_budget_tokens(&self) -> u64 {
        self.live.iter().filter_map(|l| l.running.budget_tokens(self.k.budget_basis)).fold(0, u64::saturating_add)
    }

    /// Is the day's budget in tokens spent, counting what sessions still open have used? Only
    /// asked when there is a budget and a session to end.
    fn budget_spent(&self) -> Result<bool> {
        if self.live.is_empty() {
            return Ok(false);
        }
        let Some(per_day) = self.k.budget()? else { return Ok(false) };
        let open = self.open_budget_tokens();
        Ok(self.k.tokens_today(self.now())?.saturating_add(open) >= per_day)
    }

    /// Look at an open session. If the node means to end it, warn it (once, on its next tool
    /// call) and note when; true once its grace is over and it is to be ended now. A stall
    /// that stops (the session made a call, or its body said something) is forgiven; the
    /// warning it was given stays told.
    fn ending_of(&mut self, at: usize, awake: u64, budget_spent: bool) -> Result<bool> {
        let grace = self.options.grace_ms;
        let live = &mut self.live[at];
        let idle = awake.saturating_sub(live.last_call.max(live.awake_at));
        let idle = live.running.idle_ms().map_or(idle, |body| body.min(idle));
        let stalled = idle > live.cap_ms;
        let reason = if budget_spent && !live.by_person && live.agent.script.is_none() {
            Some(Ending::Budget)
        } else if stalled {
            Some(Ending::Stall)
        } else {
            None
        };
        match (reason, live.ending) {
            (None, _) => live.ending = None,
            (Some(now), Some((was, _))) if now == was => {}
            (Some(now), _) => {
                live.ending = Some((now, awake));
                live.asked_at = None;
                let why = match now {
                    Ending::Budget => "the day's budget in tokens is spent".to_string(),
                    Ending::Stall => format!("it has made no tool call and said nothing for {} seconds", live.cap_ms / 1_000),
                };
                live.to_tell = Some(prompt::ending(&why, grace));
            }
        }
        Ok(live.ending.is_some_and(|(_, since)| awake.saturating_sub(since) > grace))
    }

    /// End a session: its token stops working first, then its way out and the credentials it
    /// was handed go, then the log says it is over, what it used, and where its trace is.
    fn close(&mut self, live: Live, how: How, mut ended: body::Ended) -> Result<()> {
        self.tokens.lock().unwrap_or_else(|p| p.into_inner()).remove(&live.token);
        for path in &live.secret_files {
            let _ = inside::remove(&live.folder, path);
        }
        let reached = live.lease.as_ref().map(|lease| lease.seen()).unwrap_or_default();
        drop(live.lease);
        // what the proxy counted, as it was when the session ended; no call goes after it
        // calls in flight get a moment to settle, and what is held for any that do not is
        // charged: nothing a provider may bill is dropped (S4-F3)
        let metered = live.model.as_ref().map(|m| m.finish(MODEL_GRACE)).unwrap_or_default();
        let upstream = live.model.as_ref().and_then(|m| m.provider_stop());
        let outcome = crate::recovery::Outcome::at_close(how, &ended, upstream, self.now());
        drop(live.model);
        self.ledger.close(&live.token);
        // What the session left besides its calls of the kernel, in two parts that are never
        // mixed. `observed` is what the kernel saw itself: how the session ended, how long it
        // took by the node's clock, where its body asked the proxy to go, and what the
        // kernel's client around the body answered. `reported` is the body's own account,
        // which a harness can leave out or make up.
        // 0.2.4: the credentials go out of the whole of its words, before any of them is shortened,
        // kept or shown: those it was handed by their value, and its own by name or by their looks
        ended.detail = guard::clean(&ended.detail, &live.handed.every);
        // why it failed, in the words the screen shows, is found again when the terminal is
        // gone. Of a harness that is signed out only that is kept, as before
        if how == How::Failed && !ended.signed_out && !ended.detail.trim().is_empty() {
            if let Some(fields) = ended.trace.get_or_insert_with(|| json!({})).as_object_mut() {
                fields.insert("detail".into(), json!(crate::acp::clip_text(ended.detail.trim(), DETAIL_KEPT)));
            }
        }
        let trace = match (&ended.trace, &ended.observed, reached.is_empty()) {
            (None, None, true) if outcome.source == crate::recovery::Source::Kernel => None,
            _ => {
                let mut observed = match ended.observed.take() {
                    Some(Value::Object(members)) => members,
                    _ => serde_json::Map::new(),
                };
                observed.insert("how".to_string(), json!(how.as_str()));
                // Ordinary traces keep their original shape. Only the proxy
                // can supply the upstream observation. The harness's stop code
                // already lives under reported.stop.
                observed.remove("outcome");
                if outcome.source == crate::recovery::Source::Provider {
                    observed.insert("outcome".to_string(), json!(outcome));
                }
                if ended.signed_out {
                    let report = ended.trace.get_or_insert_with(|| json!({}));
                    if let Some(fields) = report.as_object_mut() {
                        fields.insert("signed_out".into(), json!(true));
                    }
                }
                observed.insert("ms".to_string(), json!(self.now().saturating_sub(live.opened_at)));
                observed.insert("body".to_string(), json!(live.agent.body));
                observed.insert("egress".to_string(), serde_json::to_value(&reached)?);
                Some(json!({ "observed": observed, "reported": ended.trace.take().unwrap_or(Value::Null) }))
            }
        };
        // and what the session leaves behind holds none of what it was handed: not its
        // trace, and (above) not the line the node says about it
        // The one part that is not cut is the kernel's own list of where the body tried to
        // go: a host is shown as it was asked for, also when a secret names the same host.
        let trace = trace.map(|mut trace| {
            let egress = trace.get_mut("observed").and_then(Value::as_object_mut).and_then(|observed| observed.remove("egress"));
            let mut trace = guard::cut_all(trace, &live.handed.known);
            if let (Some(egress), Some(observed)) = (egress, trace.get_mut("observed").and_then(Value::as_object_mut)) {
                observed.insert("egress".to_string(), egress);
            }
            trace
        });
        // What a body says it used goes into a record only as a record can hold it: plain
        // names, whole numbers up to 2^53 − 1, at most 32 of them. And nothing a body says
        // can leave a wake open: if the record is still refused, it is written without.
        let usage: BTreeMap<String, u64> = ended.usage.iter().filter(|(name, _)| crate::agent::name_ok(name)).take(32).map(|(name, n)| (name.clone(), (*n).min(crate::event::MAX_SAFE))).collect();
        if self.k.close_wake_metered(&live.wake, how, &usage, trace.as_ref(), &metered).is_err() {
            self.k.close_wake_metered(&live.wake, how, &BTreeMap::new(), None, &metered)?;
        }
        let _ = std::fs::remove_file(metered_dir(&self.k).join(&live.wake));
        let detail = ended.detail;
        // a session that ended well and wrote nothing its spawner can read: its last words go
        // to the spawner, so that what it had to say is not lost
        if how == How::Ended {
            if let (Some(said), Some(key)) = (&ended.said, self.keys.get(&live.agent.key)) {
                let said = guard::cut(said, &live.handed.known);
                let _ = self.k.send_last_words(&live.agent, key, &live.wake, &said, live.tainted);
            }
        }
        // what `inspect` says of the harness's sign-in: a session that was told it is not
        // signed in says so, and one of the same kind that ran a turn takes it back. Not the
        // harness's own words, which are not the kernel's to show
        if let Some(kind) = live.sign_in {
            if ended.signed_out {
                self.signed_out.insert(kind);
            } else if how == How::Ended || ended.usage.get("turns").is_some_and(|&turns| turns > 0) {
                self.signed_out.remove(&kind);
            }
        }
        self.notes.push(Note::Closed { agent: live.agent.key.clone(), wake: live.wake.clone(), how, detail: detail.clone() });
        let unarmed = self.k.live_subs(&live.agent.key)?.is_empty();
        // A model session that failed before doing anything (0 turns, 0 tool calls, 0 writes)
        // does not spend a one-shot subscription. If the agent still has live subscriptions that
        // can auto-re-fire, hold it back with exponential backoff so a persistent transport/API
        // outage cannot tight-loop; if it is unarmed, don't block an explicit person retry. After
        // a refusal, or `EMPTY_WAKES_MAX` of these in a row, only a person wakes it again.
        let untaken_fail = how == How::Failed
            && crate::agent::did_nothing(&usage)
            && !self.k.agent_wrote_during(&live.agent.key, &live.wake)?;
        if untaken_fail && self.k.needs_review(&self.k.sessions()?, &live.agent.id, &live.agent.key)? {
            self.needs_review.insert(live.agent.id.clone());
            if !outcome.review() {
                self.notes.push(Note::GaveUp { agent: live.agent.key.clone(), tries: crate::recovery::EMPTY_WAKES_MAX });
            }
        } else if untaken_fail && (!unarmed || self.k.cut_off(&live.agent)?.is_some()) {
            let failures = self.untaken_failures.get(&live.agent.id).copied().unwrap_or(0) + 1;
            self.untaken_failures.insert(live.agent.id.clone(), failures);
            let wait = BACKOFF_FIRST_MS.saturating_mul(1u64 << (failures - 1).min(20)).min(BACKOFF_MAX_MS);
            let window = outcome.retry_at_ms.unwrap_or_default().min(self.now().saturating_add(PROVIDER_HOLD_MAX_MS));
            let retry = self.now().saturating_add(wait).max(window);
            self.held.insert(live.agent.id.clone(), (failures, retry, detail));
        } else {
            self.untaken_failures.remove(&live.agent.id);
        }
        if unarmed {
            self.notes.push(Note::Unarmed { agent: live.agent.key.clone(), wake: live.wake.clone() });
        }
        // slice 2: an agent that was undone, or that ended with nothing to wake it, does not
        // keep a worktree: its branch keeps its work, and a person's wake makes it again
        if self.worktrees.record(&live.agent.id).is_some_and(|r| r.path.is_some()) {
            if self.k.undone_of(&live.agent.id)?.is_some() {
                self.release_worktree(&live.agent.id, "removed, as its agent was undone", true);
            } else if unarmed {
                self.release_worktree(&live.agent.id, "removed, as its agent ended with nothing to wake it", false);
            }
        }
        Ok(())
    }

    fn cannot_run(&mut self, agent: &Agent, why: String) {
        if self.reported.insert(format!("{}|{why}", agent.id)) {
            self.notes.push(Note::CannotRun { agent: agent.key.clone(), why });
        }
    }

    /// The agent's body did not open. Nothing was written, so nothing it armed is spent and
    /// whatever was to wake it still will. The node tries again, later each time.
    fn hold_back(&mut self, agent: &Agent, now: u64, why: String) {
        let failures = self.held.get(&agent.id).map_or(0, |h| h.0) + 1;
        let wait = BACKOFF_FIRST_MS.saturating_mul(1u64 << (failures - 1).min(20)).min(BACKOFF_MAX_MS);
        self.held.insert(agent.id.clone(), (failures, now.saturating_add(wait), why.clone()));
        self.cannot_run(agent, why);
    }

    fn open(&mut self, agent_id: &str, triggers: &[Trigger], now: u64) -> Result<()> {
        let found = self.looked.as_ref().and_then(|l| l.1.iter().find(|f| f.agent.id == agent_id)).map(|f| f.agent.clone());
        let Some(agent) = found else { return Ok(()) };
        self.due.remove(agent_id);
        let key = match self.can_run(&agent) {
            Ok(key) => key,
            Err(why) => {
                self.hold_back(&agent, now, why);
                return Ok(());
            }
        };
        // Step 6d: a script body is built from its interpreter alone, each time
        let script = match agent.script.as_ref().map(|_| self.script_spec(&agent)) {
            Some(Ok(spec)) => Some(spec),
            Some(Err(why)) => {
                self.hold_back(&agent, now, why);
                return Ok(());
            }
            None => None,
        };
        if script.is_none() && !self.has_body(&agent.body) {
            self.hold_back(&agent, now, format!("no body named \"{}\" is configured on this node", agent.body));
            return Ok(());
        }
        let fired: Vec<Trigger> = triggers.iter().filter(|t| t.fired(now, &self.options.wake)).cloned().collect();
        let is_script = script.is_some();
        let node = self.options.profile;
        let spec = script.or_else(|| {
            self.filed.get(&agent.body).map(|s| {
                let s = s.with_overrides(agent.model.as_deref(), agent.effort.as_deref());
                // the entry as its session runs it, marked with the habitat it runs in: an open
                // one keeps nothing of what a sealed entry forces on its harness
                match s.profile(node) {
                    Profile::Open => s.opened(),
                    profile => Spec { habitat: Some(profile), ..s },
                }
            })
        });
        // a body is built from its entry each time: the entry may have changed
        let built = match (!is_script && self.bodies.contains_key(&agent.body), &spec) {
            (false, Some(spec)) => match spec.body() {
                Ok(body) => Some(body),
                Err(e) => {
                    self.hold_back(&agent, now, e.to_string());
                    return Ok(());
                }
            },
            _ => None,
        };
        let spec = spec.filter(|_| built.is_some());
        // slice 3: an agent recorded sealed runs sealed or not at all. Its body may have been
        // changed since it was spawned: then it is held back, and the reason said
        let runs = if is_script { Profile::Sealed } else if self.bodies.contains_key(&agent.body) { node } else { spec.as_ref().map_or(node, |s| s.profile(node)) };
        if agent.sealed && runs != Profile::Sealed {
            self.hold_back(&agent, now, format!("it was spawned sealed, and its body \"{}\" now runs {} on this node: it runs sealed or not at all. A person seals the body again with `ekip body {} --sealed`", agent.body, runs.as_str(), agent.body));
            return Ok(());
        }
        if self.ledger.ceiling().is_some() && spec.as_ref().is_some_and(|s| s.is_open(node) && s.harness.is_some()) {
            self.hold_back(&agent, now, format!("there is a ceiling on the day's spending, and the body \"{}\" is open: it signs in as you, and its model is not reached through the model proxy, which counts what is spent. Seal it (`--sealed`) to run it under a ceiling", agent.body));
            return Ok(());
        }
        if self.ledger.ceiling().is_some() && spec.as_ref().is_some_and(Spec::uncounted) {
            self.hold_back(&agent, now, format!("there is a ceiling on the day's spending, and the body \"{}\" reaches its model by a way the model proxy does not count", agent.body));
            return Ok(());
        }
        // slice 2: an open agent that writes works in a worktree of its own; a git failure holds
        // its session back, said in plain words, and the node goes on
        let worktree = match self.worktree_for(&agent, spec.as_ref(), now) {
            Ok(worktree) => worktree,
            Err(e) => {
                self.hold_back(&agent, now, format!("its worktree could not be made: {e}"));
                return Ok(());
            }
        };
        // the session's own name in the ledger until its wake has an id: the hash of its token
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|e| Error::Bad(format!("no randomness for a token: {e}")))?;
        let token = hex(&secret);
        let hashed = token_hash(&token);
        let mut model_env = BTreeMap::new();
        let metered = match self.model(spec.as_ref(), &hashed, &mut model_env) {
            Ok(metered) => metered,
            Err(e) => {
                self.hold_back(&agent, now, e.to_string());
                return Ok(());
            }
        };
        let model_port = metered.as_ref().map(|m| m.lease.port());
        // slice 2: builds of a Rust project in a worktree go to a folder of that worktree's in the
        // state folder, unless the person or the entry names one, or the node was told not to.
        // Never one folder for all: there, a worktree's tests run another's build
        if worktree.as_ref().is_some_and(|w| w.rust) && self.options.shared_target && std::env::var_os("CARGO_TARGET_DIR").is_none() && !spec.as_ref().is_some_and(|s| s.env.contains_key("CARGO_TARGET_DIR")) {
            if let Some(target) = self.worktrees.target(&agent.id) {
                model_env.insert("CARGO_TARGET_DIR".to_string(), target.display().to_string());
            }
        }
        let prepared = self.habitat(&agent, spec.as_ref(), model_port, worktree).and_then(|(habitat, lease, mut env)| {
            if agent.sealed && habitat.profile() != Profile::Sealed {
                return Err(Error::Bad("it was spawned sealed, and its habitat here is not: it runs sealed or not at all".into()));
            }
            env.extend(model_env);
            // An open session is handed no credential, and nothing is removed from any folder
            // when it closes: it signs in as the person, whose own sign-in must never be taken
            // away (Codex lists `.codex/auth.json` to forget). Its entry was emptied of both by
            // `Spec::opened`; this holds even if it was not.
            let open = habitat.profile() == Profile::Open;
            let (mut files, handed) = match &spec {
                Some(spec) if !open => hand_secrets(spec, habitat.folder(), &mut env, &mut |name| self.k.store.load_secret(name).map(Some))?,
                _ => (Vec::new(), guard::Handed::default()),
            };
            // and what the harness itself may write down of its sign-in goes the same way
            if !open {
                files.extend(spec.iter().flat_map(|spec| spec.forget.iter().cloned()));
            }
            // Step 6d: the script, from the store, before every session: what ran last time
            // cannot have rewritten what runs next
            if let Some(item) = &agent.script {
                inside::write(habitat.folder(), "script", &self.k.item_bytes(item)?)?;
            }
            Ok((habitat, lease, env, files, handed))
        });
        // the stand-in is kept out of the log and out of traces like a credential: it is
        // worth nothing elsewhere, and nothing about it needs to be read later
        let prepared = prepared.map(|(h, l, e, f, mut handed)| {
            if let Some(m) = &metered {
                handed.add(m.stand_in.as_bytes());
            }
            (h, l, e, f, handed)
        });
        let (habitat, lease, env, secret_files, handed) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => {
                self.hold_back(&agent, now, e.to_string());
                return Ok(());
            }
        };
        // a body that can read what nobody stamped, by a way the kernel does not see, starts
        // tainted: every session of it, and nothing is kept about its folder. In a plain
        // habitat too (S5P1-B1), though a plain habitat is no taint boundary at all: what its
        // entry says of the body is all that counts. A body with no entry starts clean.
        // On a node that runs both open and sealed bodies, an open session starts tainted too.
        let open = habitat.profile() == Profile::Open;
        let mixed = self.mixed() || (is_script && body::kinds(&self.filed, node).0);
        let starts_tainted = match &spec {
            Some(s) => s.starts_tainted_in(open, mixed).is_some(),
            None => open && mixed,
        } || self.k.script_taint(&agent)?.is_some();

        // the server knows the token before the body has it: a body may call at once
        self.tokens.lock().unwrap_or_else(|p| p.into_inner()).insert(hashed.clone());

        // The wake is written and the body opened as one call. If the body does not open,
        // nothing is written: the agent's subscriptions are not spent by a failure that is not
        // its own.
        let body: &dyn Body = match (self.bodies.get(&agent.body).filter(|_| !is_script), &built) {
            (Some(given), _) => given.as_ref(),
            (None, Some(built)) => built.as_ref(),
            (None, None) => unreachable!("the body was looked for above"),
        };
        let (k, url, caps) = (&self.k, &self.url, &self.options.caps);
        let journal = metered.as_ref().map(|m| m.journal.clone());
        let opened = k.batch(|| {
            let opened = k.open_wake(&agent, &key, &fired, starts_tainted, caps)?;
            // what the proxy counts is written where a node that starts again finds it
            if let Some(journal) = &journal {
                let dir = metered_dir(k);
                std::fs::create_dir_all(&dir)?;
                *journal.lock().unwrap_or_else(|p| p.into_inner()) = Some(dir.join(&opened.wake));
            }
            let opening = Opening { agent: &agent.key, wake: &opened.wake, digest: &opened.json, mcp_url: url, token: &token, env: &env, untaken: &opened.untaken };
            let running = body.open(&opening, habitat.as_ref())?;
            Ok((opened, running))
        });
        let (opened, running) = match opened {
            Ok(both) => both,
            Err(e) => {
                self.tokens.lock().unwrap_or_else(|p| p.into_inner()).remove(&hashed);
                for path in &secret_files {
                    let _ = inside::remove(habitat.folder(), path);
                }
                self.hold_back(&agent, now, e.to_string());
                return Ok(());
            }
        };
        self.held.remove(&agent.id);
        self.needs_review.remove(&agent.id);
        self.notes.push(Note::Opened { agent: agent.key.clone(), wake: opened.wake.clone() });
        let awake_at = self.awake_ms();
        self.live.push(Live {
            agent,
            key,
            wake: opened.wake,
            token: hashed,
            tainted: opened.digest.tainted,
            started_tainted: opened.digest.tainted,
            steer: opened.digest.cursor.parse()?,
            peers: opened.digest.cursor.parse()?,
            peer_reads: HashSet::new(),
            previews: 0,
            opened_at: now,
            awake_at,
            cap_ms: spec.as_ref().and_then(|s| s.caps.ms).map_or(self.options.wake.session_cap_ms, |ms| ms.min(self.options.wake.session_cap_ms)),
            last_call: awake_at,
            ending: None,
            to_tell: None,
            by_person: fired.iter().any(|t| matches!(t, Trigger::Event { person: true, .. })),
            asked_at: None,
            running,
            lease,
            folder: habitat.folder().to_path_buf(),
            secret_files,
            handed,
            warned: false,
            armed: false,
            model: metered.map(|m| m.lease),
            sealed: habitat.profile() == Profile::Sealed,
            sign_in: spec.as_ref().and_then(|s| s.harness).filter(|_| !is_script).map(|h| (h, open)),
            emits: 0,
        });
        Ok(())
    }

    /// Experimental: the previews of peers' mentions a session has not been told of, bounded
    /// per call and per session. An event the result itself holds is not said again, and is
    /// not said later either. A failure to look is said as nothing: the wake path is untouched.
    fn peer_notice(&mut self, at: usize, key: &Identity, result: &Value) -> Option<Value> {
        let live = &mut self.live[at];
        let room = PEER_NOTICES_PER_SESSION.saturating_sub(live.previews).min(PEER_NOTICES_PER_CALL);
        if room == 0 {
            return None;
        }
        // A query may have returned more mentions than fit on this page of previews.
        // Remember direct reads across calls. If the bounded set fills, fall back to
        // ordinary wakes for the rest of this session rather than repeat a read.
        let tag = crate::lens::mention(&key.id());
        let reads = result["events"].as_array().into_iter().flatten().chain(result.get("event"));
        for found in reads {
            let event = &found["event"];
            let Some(id) = event["id"].as_str() else { continue };
            if event["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == tag.as_str())) {
                if live.peer_reads.len() >= tools::QUERY_MAX {
                    live.previews = PEER_NOTICES_PER_SESSION;
                    return None;
                }
                live.peer_reads.insert(id.to_owned());
            }
        }
        let (found, next) = self.k.peer_mentions(key, &live.peers, room).ok()?;
        live.peers = next;
        let mut events = Vec::new();
        for shown in found {
            if live.peer_reads.remove(&shown.id) {
                continue;
            }
            live.previews += 1;
            let line = shown.body.as_deref().map(crate::lens::first_line).or_else(|| shown.large.as_ref().map(|l| l.line.clone())).unwrap_or_default();
            let mut end = line.len().min(PEER_PREVIEW_MAX);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            events.push(json!({ "id": shown.id, "by": shown.by, "label": shown.label, "in": shown.space, "origin": shown.origin, "line": &line[..end] }));
        }
        (!events.is_empty()).then(|| json!({ "notice": prompt::PEERS, "events": events }))
    }

    /// One tool call. The token says which session is calling, and with that which agent:
    /// nothing in the arguments can. A token that is not of an open session is refused. If a
    /// person wrote into a space the agent reads since its last call, the reply says so.
    pub fn call(&mut self, token: &str, tool: &str, args: Value) -> Reply {
        let hashed = token_hash(token);
        let Some(at) = self.live.iter().position(|l| l.token == hashed) else {
            return Reply { ok: false, value: json!({ "error": "this token is not of an open session" }), notice: None, warning: None, peers: None };
        };
        // A key can become a person's while its session runs: a person names it one. What the
        // session wrote from then on would be stamped as a person's, so there is no then on.
        // Likewise, if the agent's spawn was undone while its session was live, revoke its token
        // immediately rather than letting it write a subscription or lens before the next tick.
        let (key, agent_id) = (self.live[at].agent.key.clone(), self.live[at].agent.id.clone());
        match self.k.tx(|| Ok((self.k.person_record(&key)?.is_some(), self.k.undone_of(&agent_id)?.is_some()))) {
            Ok((false, false)) => {}
            Ok((false, true)) => {
                let mut live = self.live.remove(at);
                let why = "its spawn was undone";
                let ended = stopped(&mut live, why.to_string());
                let _ = self.close(live, How::Capped, ended);
                return Reply { ok: false, value: json!({ "error": format!("this session is over: {why}") }), notice: None, warning: None, peers: None };
            }
            _ => {
                let mut live = self.live.remove(at);
                let why = "its key is a person's, and a person is never run as an agent";
                let ended = stopped(&mut live, why.to_string());
                let _ = self.close(live, How::Capped, ended);
                return Reply { ok: false, value: json!({ "error": format!("this session is over: {why}") }), notice: None, warning: None, peers: None };
            }
        }
        if tool == "spawn" {
            // a body named a moment ago counts
            let _ = self.reload_bodies();
        }
        // A credential handed to this session does not go into the log, in a body, a tag, a
        // seed or anywhere else a call can carry it. A safety net, not a wall: see `guard.rs`.
        if guard::holds(&args, &self.live[at].handed.known) {
            return Reply { ok: false, value: json!({ "error": "refused: this holds a credential that was handed to this session, and no credential goes into the log", "refused": true }), notice: None, warning: None, peers: None };
        }
        let asked_timer = args.get("timer").and_then(Value::as_u64);
        let (key, was_tainted, cursor) = (self.live[at].key.clone(), self.live[at].tainted, self.live[at].steer.clone());
        let session = self.k.session(key.clone());
        if was_tainted {
            session.taint();
        }
        let (bodies, filed) = (&self.bodies, &self.filed);
        let folder = InFolder { live: &self.live[at], held: std::cell::Cell::new(false) };
        let inspect_fn = |scope: Option<&str>| self.inspect_state(scope);
        let runs_sealed = |name: &str| self.runs_sealed(name);
        let marked_writes = |name: &str| !bodies.contains_key(name) && filed.get(name).is_some_and(|s| s.writes);
        let sealed_bodies: Vec<String> = bodies.keys().chain(filed.keys()).filter(|n| self.runs_sealed(n)).cloned().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        let host = tools::Host {
            peer_notices: self.options.peer_notices,
            has_body: &|name| bodies.contains_key(name) || filed.contains_key(name),
            max_agents: self.options.max_agents,
            files: Some(&folder),
            inspect: Some(&inspect_fn),
            seals: crate::seal::available(),
            narrowing: Some(tools::Narrowing { sealed: &runs_sealed, sealed_bodies, scripts_sealed: self.options.profile != Profile::Plain, writes: &marked_writes, caller_sealed: self.live[at].sealed }),
        };
        // Step 4: inside the day's reserve a session wraps up: it writes its journal, arms its
        // next wake and ends. It does not write elsewhere and does not spawn.
        let journal = self.live[at].agent.id.clone();
        let wrapping_up = self.ledger.in_reserve() && (tool == "spawn" || (tool == "emit" && args.get("space").and_then(Value::as_str) != Some(journal.as_str())));
        // Step 5 (S5P1-F3): a session that started clean and has read outside content does not
        // set a lens or a repeating subscription: those shape the agent's later clean sessions
        let shaping = tool == "set_lens" || (tool == "subscribe" && args.get("repeat").and_then(Value::as_bool) == Some(true));
        let shaped = shaping && was_tainted && !self.live[at].started_tainted;
        // Step 6d: a script has no model to tire and no tokens to spend, so a loop in it could
        // flood a space and wake every agent that reads there. Its session writes so many events
        // and no more.
        let flooding = tool == "emit" && self.live[at].agent.script.is_some() && self.live[at].emits >= crate::agent::SCRIPT_EMITS_MAX;
        let outcome = match (wrapping_up, shaped, flooding) {
            (true, ..) => Err(Error::Bad(prompt::RESERVE.to_string())),
            (_, true, _) => Err(Error::Bad(prompt::SHAPED.to_string())),
            (.., true) => Err(Error::Bad(format!("emit: a script's session writes at most {} events, and this one has: it writes again in its next session", crate::agent::SCRIPT_EMITS_MAX))),
            _ => tools::run(&session, &host, tool, args),
        };
        let held = folder.held.get();
        if tool == "emit" && outcome.is_ok() {
            self.live[at].emits += 1;
        }
        let tainted = session.tainted();
        let mut reply = match outcome {
            Ok(value) => Reply { ok: true, value, notice: None, warning: None, peers: None },
            Err(e) => Reply { ok: false, value: json!({ "error": e.to_string(), "refused": held || wrapping_up || shaped || flooding || matches!(e, Error::Refused(_)) }), notice: None, warning: None, peers: None },
        };
        // a timer under the node's floor is kept as written and fires at the floor: say so
        let floor = self.options.wake.timer_floor_ms;
        if tool == "subscribe" && reply.ok && asked_timer.is_some_and(|ms| ms < floor) {
            reply.value["timer_floor_ms"] = json!(floor);
        }
        if tainted && !was_tainted {
            // for the rest of this session: the next one starts as its body does
            self.live[at].tainted = true;
        }
        if let Ok((steers, next)) = self.k.steers(&key, &cursor) {
            self.live[at].steer = next;
            if !steers.is_empty() {
                reply.notice = Some(json!({ "notice": prompt::STEER, "events": steers }));
            }
        }
        if self.options.peer_notices {
            reply.peers = self.peer_notice(at, &key, &reply.value);
        }
        // most of what the session may spend is spent: by the clock its cap is held to, or by
        // the body's own count
        let awake = self.awake_ms();
        let live = &mut self.live[at];
        // a session that has subscribed and asks for news that is not there is waiting
        let nothing_new = tool == "query" && reply.ok && reply.value["events"].as_array().is_some_and(Vec::is_empty);
        if live.armed && nothing_new {
            reply.warning = Some(json!({ "notice": prompt::POLLING }));
        }
        live.armed |= tool == "subscribe" && reply.ok;
        live.last_call = awake;
        if !live.warned {
            let most = |(spent, cap): (u64, u64)| cap > 0 && spent.saturating_mul(prompt::WRAP_UP_OF) >= cap.saturating_mul(prompt::WRAP_UP_AT);
            if live.running.spent().is_some_and(most) || self.ledger.in_reserve() {
                live.warned = true;
                reply.warning = Some(json!({ "notice": prompt::WRAP_UP }));
            }
        }
        if let Some(told) = live.to_tell.take() {
            reply.warning = Some(json!({ "notice": told }));
        }
        reply
    }

    /// What `inspect` says of a harness's sign-in: `logged_in`, a word for it and what to do.
    /// An open session signs in as the harness's own program does, which ekip does not see:
    /// a credential missing from the vault does not make it signed out. Only what was seen
    /// says so: a session here that the harness told it is not signed in, or a sealed body
    /// whose entry names a secret that is not kept. Then `logged_in` is false and the words
    /// say what to run. A credential kept says true; anything else is unknown, and null.
    fn sign_in_of(&self, harness: Harness, kept: bool, has_secret: &dyn Fn(&str) -> bool) -> (Value, &'static str, Vec<String>) {
        let id = match harness {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Agy => "agy",
        };
        let login = |secret: &str| match secret {
            "claude" => format!("`{} login claude`", crate::NAME),
            "openai" => format!("`{} login codex --api-key`", crate::NAME),
            "codex" => format!("`{} login codex --codex-main-sign-in`", crate::NAME),
            "gemini" => format!("`{} login agy --api-key`", crate::NAME),
            other => format!("`{} secret set {other}`", crate::NAME),
        };
        let mut fix = Vec::new();
        if self.signed_out.contains(&(harness, true)) {
            fix.push(format!("an open session found {id} signed out: sign in with the {id} program itself, as you usually do, and wake the agent again"));
        }
        if self.signed_out.contains(&(harness, false)) {
            let secret = match harness {
                Harness::Claude => "claude",
                Harness::Codex => "openai",
                Harness::Agy => "gemini",
            };
            fix.push(format!("a sealed session found {id} signed out: keep a fresh credential with {}", login(secret)));
        }
        let signed_out = !fix.is_empty();
        for (name, spec) in &self.filed {
            if spec.harness != Some(harness) || self.bodies.contains_key(name) || !self.runs_sealed(name) {
                continue;
            }
            let needs: BTreeSet<&String> = spec.secret_env.values().chain(spec.secret_files.values()).chain(spec.metered.iter().map(|route| &route.secret)).collect();
            for secret in needs.into_iter().filter(|secret| !has_secret(secret)) {
                fix.push(format!("the sealed body \"{name}\" needs the secret \"{secret}\", and none is kept: {}", login(secret)));
            }
        }
        match (signed_out, fix.is_empty(), kept) {
            (true, ..) => (json!(false), "signed_out", fix),
            (false, false, _) => (json!(false), "missing", fix),
            (.., true) => (json!(true), "kept", fix),
            _ => (Value::Null, "unknown", fix),
        }
    }

    /// Read-only snapshot of the swarm, as the `inspect` tool gives it.
    pub fn inspect(&self, scope: Option<&str>) -> Value {
        self.inspect_state(scope)
    }

    /// Step 6h: read-only, kernel-observed snapshot of the swarm's live health and configuration.
    /// Exposes zero secrets and zero untrusted event bodies so calling `inspect` never taints.
    fn inspect_state(&self, scope: Option<&str>) -> Value {
        let want = |name: &str| scope.is_none() || scope == Some("all") || scope == Some(name);
        let mut out = serde_json::Map::new();
        let now = self.now();

        if want("bodies") {
            let mut list = Vec::new();
            for (name, spec) in &self.filed {
                let builtin = self.bodies.contains_key(name);
                let habitat = if builtin { self.profile_of(None) } else { self.profile_of(Some(spec)) };
                list.push(json!({
                    "name": name,
                    "harness": spec.harness,
                    "model": spec.model,
                    "effort": spec.effort,
                    "turns": spec.caps.turns,
                    "tokens": spec.caps.tokens,
                    "ms": spec.caps.ms,
                    "metered": spec.metered.is_some(),
                    "starts_tainted": spec.starts_tainted().is_some(),
                    "project": spec.project.is_some(),
                    "habitat": habitat,
                    // A sealed body or one shadowed by a built-in never gets a worktree.
                    "writes": !builtin && spec.writes && habitat == Profile::Open,
                }));
            }
            for name in self.bodies.keys() {
                if !self.filed.contains_key(name) {
                    list.push(json!({ "name": name, "builtin": true, "habitat": self.profile_of(None), "writes": false }));
                }
            }
            out.insert("bodies".into(), Value::Array(list));
        }

        if want("harnesses") {
            let on_path = |prog: &str| {
                std::env::var_os("PATH")
                    .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
            };
            // as a session finds them: this swarm's own vault, then the machine's
            let has_secret = |s: &str| self.k.store.load_secret(s).is_ok();
            let mut harnesses = vec![
                json!({ "id": "claude", "kind": "builtin", "installed": on_path("claude") }),
                json!({ "id": "codex", "kind": "builtin", "installed": on_path("codex"), "auth_mode": if has_secret("openai") { "api_key" } else if has_secret("codex") { "main_sign_in" } else { "none" } }),
                json!({ "id": "agy", "kind": "builtin", "installed": on_path("agy") }),
            ];
            for (row, harness, kept) in [(0, Harness::Claude, has_secret("claude")), (1, Harness::Codex, has_secret("openai") || has_secret("codex")), (2, Harness::Agy, has_secret("gemini"))] {
                let (logged_in, login, fix) = self.sign_in_of(harness, kept, &has_secret);
                harnesses[row]["logged_in"] = logged_in;
                harnesses[row]["login"] = json!(login);
                if !fix.is_empty() {
                    harnesses[row]["fix"] = json!(fix.join("; "));
                }
            }
            let tools_dir = std::env::var_os(format!("{}_TOOLS", crate::NAME.to_uppercase()))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| crate::store::beside_state("tools").ok());
            if let Some(dir) = tools_dir {
                if let Ok(installed) = crate::registry::list_installed(&dir) {
                    for item in installed {
                        harnesses.push(json!({
                            "id": item.id,
                            "name": item.name,
                            "version": item.version,
                            "kind": "registry",
                            "installed": true,
                        }));
                    }
                }
            }
            out.insert("harnesses".into(), Value::Array(harnesses));
        }

        if want("agents") || want("schedules") {
            let agents = self.k.agents().unwrap_or_default();
            let sessions = self.k.sessions().unwrap_or_default();
            let mut agent_rows = Vec::new();
            let mut schedules = Vec::new();
            if want("schedules") {
                let by_key: HashMap<&str, &str> = agents.iter().map(|a| (a.key.as_str(), a.id.as_str())).collect();
                let now = (self.clock)();
                for s in self.k.schedules(self.options.wake.timer_floor_ms).unwrap_or_default() {
                    let overdue_ms = s.overdue_ms(now);
                    let attention = s.attention(now);
                    schedules.push(json!({
                        "agent": by_key.get(s.by.as_str()).copied(),
                        "key": s.by,
                        "label": s.label,
                        "sub": s.sub,
                        "timer_ms": s.every,
                        "has_filter": s.filter.is_some(),
                        "next": s.next,
                        "last_fired": s.last_fired,
                        "last_how": s.last_how,
                        "stopped": s.stopped,
                        "overdue_ms": overdue_ms,
                        "attention": attention,
                    }));
                }
            }
            for a in &agents {
                let label = self.k.clean_label(&a.key).ok().flatten();
                let subs = self.k.live_subs(&a.key).unwrap_or_default();
                if want("agents") {
                    let clean_spawn = self.k.spawn_is_clean(&a.key).unwrap_or(false);
                    let mine: Vec<_> = sessions.iter().filter(|s| s.agent == a.id).collect();
                    let last_how = mine.last().and_then(|s| s.how).map(|h| h.as_str());
                    let recent_failures = mine
                        .iter()
                        .rev()
                        .take_while(|s| matches!(s.how, Some(How::Failed | How::Capped)))
                        .count();
                    let stuck: Vec<Value> = self
                        .k
                        .stuck(&a.key)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(gate, refused)| json!({ "gate": gate, "refused": refused }))
                        .collect();
                    let spaces: Vec<Value> = self
                        .k
                        .reach(&a.key)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|r| r.id != a.id && r.id != crate::event::KERNEL_SPACE)
                        .map(|r| json!({ "id": r.id, "name": r.name, "read": r.read, "write": r.write }))
                        .collect();
                    let filed = self.filed.get(&a.body).filter(|_| a.script.is_none() && !self.bodies.contains_key(&a.body));
                    let habitat = if a.script.is_some() {
                        Profile::Sealed
                    } else if self.bodies.contains_key(&a.body) {
                        self.options.profile
                    } else {
                        self.profile_of(filed)
                    };
                    let effective_sealed = a.sealed || habitat == Profile::Sealed;
                    let effective_writes = !effective_sealed && habitat == Profile::Open && a.writes != Some(false) && filed.is_some_and(|s| s.writes);
                    let mut row = json!({
                        "id": a.id,
                        "key": a.key,
                        "label": label,
                        "body": a.body,
                        "model": if clean_spawn { a.model.as_deref() } else { None },
                        "effort": if clean_spawn { a.effort.as_deref() } else { None },
                        "habitat": habitat,
                        "sealed": effective_sealed,
                        "writes": effective_writes,
                        "armed": !subs.is_empty(),
                        // ran, is not running, and armed nothing (matches Kernel::unarmed)
                        "unarmed": last_how.is_some() && subs.is_empty(),
                        "sessions": mine.len(),
                        "last_how": last_how,
                        "needs_review": self.needs_review.contains(&a.id),
                        "last_signal": mine.last().and_then(|s| self.k.session_signal(s, &a.key).ok()),
                        "recent_failures": recent_failures,
                        "stuck_gates": stuck,
                        "spaces": spaces,
                    });
                    // an agent the node could not open says why, so its spawner need not guess
                    // from a silence. The reason names what the spawner chose (its body), so a
                    // tainted spawn's is left out, as its model is
                    if let Some((tries, retry_at, why)) = self.held.get(&a.id).filter(|(_, at, _)| *at > now) {
                        row["held"] = json!({ "tries": tries, "retry_at": retry_at, "why": if clean_spawn { Some(why.as_str()) } else { None } });
                    }
                    // run 2: an open agent that writes: its branch, and any the node kept of its work
                    if let Some(record) = self.worktrees.record(&a.id) {
                        if let Some(branch) = record.branch_now() {
                            row["branch"] = json!(branch);
                        }
                        if !record.kept.is_empty() {
                            row["kept"] = json!(record.kept);
                        }
                    }
                    agent_rows.push(row);
                }
            }
            if want("agents") {
                out.insert("agents".into(), Value::Array(agent_rows));
            }
            if want("schedules") {
                out.insert("schedules".into(), Value::Array(schedules));
            }
        }

        if want("holds") {
            let holds: Vec<Value> = self
                .k
                .cards(now)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.state == crate::holds::State::Waiting)
                .map(|c| {
                    json!({
                        "hold": c.hold,
                        "act": c.act,
                        "kind": c.kind,
                        "by": c.by,
                        "tier": format!("{:?}", c.tier).to_lowercase(),
                        "tainted": c.tainted,
                    })
                })
                .collect();
            out.insert("holds".into(), Value::Array(holds));
        }

        if want("budget") {
            let per_day = self.k.budget().ok().flatten();
            let usage = self.k.usage_today(now).ok();
            let used_today = usage.as_ref().map(|u| u.charged(self.k.budget_basis));
            let day = self.k.day(now).ok();
            let spent = day.as_ref().map(|d| d.spent).unwrap_or(0);
            let ceiling = day.and_then(|d| d.ceiling.map(|c| c.per_day));
            out.insert(
                "budget".into(),
                json!({
                    "used_tokens_today": used_today,
                    "basis": self.k.budget_basis,
                    "closed_usage": usage,
                    "open_estimate": self.open_budget_tokens(),
                    "budget_tokens_per_day": per_day,
                    "spent_usd": (spent as f64) / 1_000_000.0,
                    "ceiling_usd": ceiling.map(|c| (c as f64) / 1_000_000.0),
                }),
            );
        }

        if want("limits") {
            out.insert(
                "limits".into(),
                json!({
                    "max_agents": self.options.max_agents,
                    "max_running": self.options.wake.max_running,
                    "max_mentions": self.options.caps.mentions,
                }),
            );
        }

        if want("topology") {
            if let Ok(topo) = self.k.topology() {
                out.insert("topology".into(), topo);
            }
        }

        Value::Object(out)
    }
}

impl Node {
    /// On an orderly shutdown stop accepting calls first, then give all harnesses one
    /// shared interval to return final usage on cancellation. No ticks or new wakes.
    /// Drop still stops stragglers and records each interruption as lost.
    pub fn cancel_on_shutdown(&mut self) {
        use std::time::{Duration, Instant};
        self.tokens.lock().unwrap_or_else(|p| p.into_inner()).clear();
        // what the node finds over now ended as it did. One that ends after this look, while it
        // is being cancelled, can still be closed as lost
        let _ = self.reap();
        let started = Instant::now();
        let mut pending = Vec::new();
        for live in &mut self.live {
            if live.running.wind_down() {
                pending.push(live);
            } else {
                live.running.stop();
            }
        }
        while !pending.is_empty() && started.elapsed() < Duration::from_secs(2) {
            pending.retain_mut(|live| live.running.poll().is_none());
            if !pending.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for Node {
    /// A node that goes away ends its sessions: no body keeps running against a dead token.
    fn drop(&mut self) {
        let live = std::mem::take(&mut self.live);
        for mut l in live {
            let ended = stopped(&mut l, "the node stopped".to_string());
            let _ = self.close(l, How::Lost, ended);
        }
        let _ = std::fs::remove_file(self.k.store.state.join("live.json"));
    }
}

/// Step 4: where the model proxy writes what it counted for each open session: in the node's
/// state folder, which no habitat can name.
fn metered_dir(k: &Kernel) -> PathBuf {
    k.store.state.join("metered")
}

/// Step 4: a body's way to its model through the proxy, when its entry routes one: the
/// credential is read here and stays in this process, the body is given a stand-in, and its
/// `{model_proxy}` and `{stand_in}` variables are filled in `env`. With the lease, the stand-in.
#[allow(clippy::too_many_arguments)]
pub fn lease_model(k: &Kernel, spec: &Spec, session: &str, ledger: Arc<Ledger>, journal: Option<Arc<Mutex<Option<PathBuf>>>>, models: &dyn Models, now_ms: u64, env: &mut BTreeMap<String, String>) -> Result<Option<(Box<dyn Metering>, String)>> {
    let Some(route) = spec.metered.clone() else { return Ok(None) };
    let credential = crate::model::resolve_secret(&k.store, &route.secret, now_ms)?;
    let mut word = [0u8; 16];
    getrandom::fill(&mut word).map_err(|e| Error::Bad(format!("no randomness for a stand-in: {e}")))?;
    let stand_in = format!("{}-stand-in-{}", crate::NAME, hex(&word));
    let ask = Ask { route, credential, stand_in: stand_in.clone(), session: session.to_string(), ledger, prices: load_prices(k), journal };
    let lease = models.lease(ask)?;
    let address = format!("http://127.0.0.1:{}", lease.port());
    for (name, value) in &spec.env {
        if value.contains("{model_proxy}") || value.contains("{stand_in}") {
            env.insert(name.clone(), value.replace("{model_proxy}", &address).replace("{stand_in}", &stand_in));
        }
    }
    Ok(Some((lease, stand_in)))
}

/// Step 4: the prices the proxy meters by: the listed ones, and a person's in `prices.json` in
/// the node's state folder. A file that cannot be read or parsed is said once on stderr, and
/// leaves the listed prices. A missing file is not a fault.
pub fn load_prices(k: &Kernel) -> Prices {
    static SAID: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let path = k.store.state.join("prices.json");
    let (own, warning) = prices_or_warning(&path, &SAID);
    if let Some(w) = warning {
        eprintln!("{w}");
    }
    Prices::with(&own)
}

/// The person's prices from `path` (none when unusable) and the warning to print: only on the
/// first failure for that path, recorded in `said`; never for a missing file.
fn prices_or_warning(
    path: &Path,
    said: &std::sync::Mutex<Vec<PathBuf>>,
) -> (BTreeMap<String, crate::meter::Price>, Option<String>) {
    match read_own_prices(path) {
        Ok(own) => (own, None),
        Err(why) => {
            let mut warning = None;
            if let Ok(mut said) = said.lock() {
                if !said.iter().any(|p| p == path) {
                    said.push(path.to_path_buf());
                    warning = Some(format!("{}: {} {why}: the listed prices hold", crate::NAME, path.display()));
                }
            }
            (BTreeMap::new(), warning)
        }
    }
}

/// The person's prices from `path`: none when the file is absent, and the reason when it is
/// there but too large, unreadable or not valid.
fn read_own_prices(path: &Path) -> std::result::Result<BTreeMap<String, crate::meter::Price>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("cannot be read ({e})")),
    };
    if bytes.len() >= 256 << 10 {
        return Err("is larger than 256 KiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("cannot be parsed ({e})"))
}

#[cfg(test)]
mod prices_tests {
    use super::{prices_or_warning, read_own_prices};

    #[test]
    fn a_prices_file_that_cannot_be_used_is_reported_and_a_missing_one_is_not() {
        let d = std::env::temp_dir().join(format!("ekip-prices-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("prices.json");
        assert!(read_own_prices(&p).unwrap().is_empty());
        std::fs::write(&p, "not json").unwrap();
        assert!(read_own_prices(&p).unwrap_err().contains("cannot be parsed"));
        std::fs::write(&p, vec![b' '; 300 << 10]).unwrap();
        assert!(read_own_prices(&p).unwrap_err().contains("larger"));
        std::fs::write(&p, "{}").unwrap();
        assert!(read_own_prices(&p).unwrap().is_empty());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_warning_comes_once_on_the_first_failure_and_never_for_a_missing_file() {
        let d = std::env::temp_dir().join(format!("ekip-prices-warn-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("prices.json");
        let said = std::sync::Mutex::new(Vec::new());
        assert!(prices_or_warning(&p, &said).1.is_none());
        std::fs::write(&p, "not json").unwrap();
        let (own, w) = prices_or_warning(&p, &said);
        assert!(own.is_empty());
        assert!(w.unwrap().contains("the listed prices hold"));
        assert!(prices_or_warning(&p, &said).1.is_none());
        std::fs::remove_dir_all(&d).ok();
    }
}

/// Step 6d: is this interpreter a Python 3, by its file's name: `python`, `python3`, `python3.12`,
/// a free-threaded `python3.13t`, each maybe with `.exe`. Not `python2.7`, which has no `-I`, and
/// not a wrapper such as `python-wrapper.sh`, which may not hand `-I` on.
pub(crate) fn is_python(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let Some(rest) = name.strip_prefix("python") else { return false };
    let Some(rest) = rest.strip_prefix('3') else { return rest.is_empty() };
    let rest = rest.strip_suffix('t').unwrap_or(rest);
    rest.is_empty() || rest.strip_prefix('.').is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()))
}

/// Set the scale caps from `limits.json`; a cap it does not name goes back to what the node
/// started with, so an undone change takes effect.
fn limit_options(options: &mut Options, base: (usize, usize, usize), limits: &NodeLimits) {
    options.max_agents = limits.max_agents.unwrap_or(base.0);
    options.wake.max_running = limits.max_running.unwrap_or(base.1);
    options.caps.mentions = limits.max_mentions.unwrap_or(base.2);
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn a_cap_limits_json_no_longer_names_goes_back_to_the_start_value() {
        let mut options = Options::default();
        let base = (options.max_agents, options.wake.max_running, options.caps.mentions);
        limit_options(&mut options, base, &NodeLimits { max_agents: Some(base.0 + 5), max_running: Some(base.1 + 1), max_mentions: Some(base.2 + 1) });
        assert_eq!(options.max_agents, base.0 + 5);
        limit_options(&mut options, base, &NodeLimits::default());
        assert_eq!((options.max_agents, options.wake.max_running, options.caps.mentions), base);
    }

    #[test]
    fn isolated_mode_goes_by_the_file_and_not_by_the_declared_name() {
        // 7 December: an interpreter declared as "python" that is /bin/sh must not be given -I
        assert!(!is_python(Path::new("/bin/sh")));
        assert!(!is_python(Path::new("/usr/bin/node")));
        assert!(!is_python(Path::new("/opt/pythonic/bin/ruby")));
        for py in ["/usr/bin/python3", "/opt/homebrew/bin/python3.13", "/usr/bin/python", "/Library/Frameworks/Python.framework/Versions/3.12/bin/Python", "/usr/local/bin/python3.13t", "C:/Python312/python.exe"] {
            assert!(is_python(Path::new(py)), "{py}");
        }
        // Python 2 has no -I, and a wrapper may not hand it on
        for not in ["/usr/bin/python2", "/usr/bin/python2.7", "/opt/bin/python-wrapper.sh", "/opt/bin/python3-config", "/opt/bin/python3.", "/opt/bin/python3.x"] {
            assert!(!is_python(Path::new(not)), "{not}");
        }
    }
}
