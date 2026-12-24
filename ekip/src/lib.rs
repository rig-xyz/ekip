//! The log and its calls: step 1 of the swarm harness.
//!
//! Per-writer signed files are the truth, a SQLite index beside them is rebuilt from them, and
//! four calls (`emit`, `query`, `fetch`, `subscribe`) are checked against grants. The kernel
//! reads the envelope of an event and never its body, except in its own space, where the bodies
//! are its own records (spaces, grants, subscriptions). See the README for the on-disk format.

pub mod acp;
pub mod adapter;
pub mod agent;
mod assignment;
pub mod body;
pub mod event;
pub mod gate;
pub mod guard;
pub mod holds;
pub mod import;
pub mod inside;
mod index;
pub mod kernel;
pub mod lens;
pub mod merge;
pub mod meter;
pub mod model;
pub mod node;
pub mod outbox;
pub mod prompt;
pub mod proxy;
pub mod recovery;
pub mod registry;
pub mod seal;
pub mod serve;
pub mod share;
pub mod store;
pub mod strategy;
pub mod surface;
pub mod tools;
pub mod usage;
pub mod views;
pub mod wake;
pub mod watch;
pub mod worktree;

pub use event::{At, Body, Event, Identity, Line, Origin, Stamp, Verdict, KERNEL_SPACE};
pub use index::WaitingGrant;
pub use kernel::{Content, Cursor, Filter, Found, Item, Kernel, Op, Rule, Session, Setup, What};

/// The working name, taken from the package name in Cargo.toml and nowhere else.
pub const NAME: &str = env!("CARGO_PKG_NAME");

/// The version of the format: the envelope, the canonical form, the tags, and the set of
/// records the kernel knows. It is written in a swarm's root record, and a node opens only the
/// formats it knows. Any change to what a reader must understand is a new number.
///
/// Format 3 (step 5) adds the records of holds and gates: outbox, hold, answer, go, done,
/// gate, admit, refuse.
///
/// Format 4 (0.2.3) adds the record that lifts the ceiling, and what a script agent's record
/// names in `refs`. A new swarm is written in format 4.
pub const FORMAT: u64 = 4;

/// The formats this build opens. An older swarm reads and runs as before, and stays in its
/// format: the records of a later one are not valid in it, so a swarm of format 2 has no holds
/// and no gates. Nothing moves a swarm yet.
pub const READS: [u64; 3] = [2, 3, 4];

/// What `--version` prints after the program's name: the version in Cargo.toml, the commit the
/// build was made from, and the format it writes. The commit is read from `EKIP_COMMIT` when
/// the program is compiled, which `scripts/dist.sh` sets for a release. A build made any other
/// way has no commit to state and says "dev".
pub fn version() -> &'static str {
    static LINE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LINE.get_or_init(|| {
        let commit = option_env!("EKIP_COMMIT").filter(|c| !c.is_empty()).unwrap_or("dev");
        format!("{} ({commit}, format {FORMAT})", env!("CARGO_PKG_VERSION"))
    })
}

/// Why a call was refused. The same reasons are recorded when a line read from a file fails the
/// same check, so an event refused at `emit` and one found unauthorised in a file read alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// emit: the caller holds no write grant on the space.
    NoWriteGrant,
    /// query, subscribe: the filter names a space the caller holds no read grant on.
    NoReadGrant,
    /// fetch: no space the caller can read refers to the item.
    NotReferred,
    /// emit: a ref names something the caller could not itself fetch.
    RefNotFetchable,
    /// grant: the caller does not hold the permission with the right to pass it on.
    NotPassable,
    /// A private space has one writer, its owner.
    NotOwner,
    /// A verdict is accepted only from an assigned verifier, and gates do not exist yet.
    NoVerifier,
    /// Only a person names another person.
    NotPerson,
    /// spawn: the caller holds no spawn grant that covers the body, and no root grant.
    NoSpawnGrant,
    /// spawn, over MCP: the node already has as many agents as it allows.
    TooManyAgents,
    /// A record in the kernel's space that this build does not know, resting on a grant or a
    /// person record its writer really holds. Not skipped: the node stops.
    NotUnderstood,
    /// An event in the kernel's space whose body is not one of the kernel's records.
    Malformed(&'static str),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NoWriteGrant => f.write_str("no write grant on the space"),
            Refusal::NoReadGrant => f.write_str("no read grant on the space"),
            Refusal::NotReferred => f.write_str("no space the caller can read refers to it"),
            Refusal::RefNotFetchable => f.write_str("a ref names something the caller could not fetch"),
            Refusal::NotPassable => f.write_str("the caller does not hold it with the right to pass it on"),
            Refusal::NotOwner => f.write_str("a private space is written only by its owner"),
            Refusal::NoVerifier => f.write_str("a verdict is accepted only from an assigned verifier"),
            Refusal::NotPerson => f.write_str("only a person names another person"),
            Refusal::NoSpawnGrant => f.write_str("no spawn grant"),
            Refusal::TooManyAgents => f.write_str("this node has as many agents as it allows (let an armed agent end unarmed, or undo a child's spawn, to free a slot)"),
            Refusal::NotUnderstood => f.write_str("a kernel record this build does not understand"),
            Refusal::Malformed(why) => write!(f, "not a kernel record: {why}"),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    Io(std::io::Error),
    Sql(rusqlite::Error),
    /// Bad input, or state on disk that cannot be used.
    Bad(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(r) => write!(f, "refused: {r}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Sql(e) => write!(f, "index: {e}"),
            Error::Bad(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<Refusal> for Error {
    fn from(r: Refusal) -> Self {
        Error::Refused(r)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sql(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Bad(e.to_string())
    }
}

pub(crate) fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Bad(msg.into()))
}
