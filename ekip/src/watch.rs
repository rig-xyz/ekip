//! Step 4: a watched folder, the first trigger from outside the log. The node looks at a
//! person's folder every few seconds, and each file that appeared, changed or went away becomes
//! an event in a space, written by an adapter's key, which the node stamps `outside`. Whoever
//! subscribed to that space is woken as by any event.
//!
//! What a watched folder is lives on this node, in `watches.json` in its state folder, as
//! bodies do: a folder on one machine means nothing on another. The log holds the adapter's
//! name (an `adapter` record a person wrote), its grant on the space, and the events.
//!
//! The node reads names, sizes and times, and the bytes of a file only to hash it. It follows
//! no link, goes no deeper than `DEPTH`, looks at no more than `FILES` entries, hashes no file
//! larger than `HASH_MAX`, and writes at most `EVENTS` events for one look: the rest in one
//! event that says how many there were.

use crate::{Error, Result};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const DEPTH: usize = 8;
pub const FILES: usize = 10_000;
pub const HASH_MAX: u64 = 4 << 20;
pub const EVENTS: usize = 64;
/// How often a folder is looked at.
pub const EVERY_MS: u64 = 2_000;
/// Default, minimum, and timeout bounds for watched commands.
pub const CMD_EVERY_DEFAULT_MS: u64 = 60_000;
pub const CMD_EVERY_MIN_MS: u64 = 1_000;
pub const CMD_TIMEOUT_DEFAULT_MS: u64 = 30_000;
pub const CMD_TIMEOUT_MIN_MS: u64 = 100;
pub const CMD_TIMEOUT_MAX_MS: u64 = 300_000;
/// Maximum UTF-8 bytes of command output kept inline in one watch event.
pub const CMD_OUTPUT_MAX: usize = 64 * 1024;

/// One watched folder, as `watches.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    /// The folder, by its full path with no link in it.
    pub folder: PathBuf,
    /// The id of the space its events go to.
    pub space: String,
    /// The name of the adapter's key on this node.
    pub key: String,
}

/// The watched folders of this node.
pub fn watches(state: &Path) -> Result<Vec<Watch>> {
    let path = state.join("watches.json");
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 1 << 20 => Ok(serde_json::from_slice(&bytes)?),
        Ok(_) => Err(Error::Bad(format!("{} is too large", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_watches(state: &Path, all: &[Watch]) -> Result<()> {
    let path = state.join("watches.json");
    let tmp = state.join(format!("watches.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(all)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// A watched folder as last looked at, for one space: what the node compares its next look
/// to, kept in `watched.json` in the state folder so that a node that starts again sees what
/// changed while no node looked.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub folder: PathBuf,
    pub space: String,
    pub files: BTreeMap<String, Seen>,
    /// The first scan was truncated. Newly visible paths on recovery may
    /// predate the watch. This flag belongs only to the local checkpoint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated_seed: bool,
}

/// The baselines this node kept. None kept is an empty list; a file that cannot be read or
/// parsed is an error, never an empty list.
pub fn baselines(state: &Path) -> Result<Vec<Baseline>> {
    let path = state.join("watched.json");
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 1 << 28 => Ok(serde_json::from_slice(&bytes)?),
        Ok(_) => Err(Error::Bad(format!("{} is too large", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Keep the baselines, whole or not at all.
pub fn set_baselines(state: &Path, all: &[Baseline]) -> Result<()> {
    let path = state.join("watched.json");
    let tmp = state.join(format!("watched.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(all)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Resolve symlinks in the deepest existing ancestor of `path`, so a path whose leaf does not
/// yet exist still matches a canonicalized path on systems where `/var` or `/tmp` is a link.
fn resolve_existing(path: &Path) -> PathBuf {
    let mut cur = path;
    let mut suffix = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            return suffix.into_iter().rev().fold(real, |acc, part| acc.join(part));
        }
        let Some(name) = cur.file_name() else { return path.to_path_buf() };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else { return path.to_path_buf() };
        cur = parent;
    }
}

/// Can this folder be watched? Not one that is shared by everything or holds the home folder,
/// and not one inside the swarm's folder, the node's state or its habitats, which the node
/// writes itself. A folder that holds them may be watched: they are passed over when it is
/// looked at.
pub fn may_watch(folder: &Path, swarm: &Path, state: &Path) -> Result<PathBuf> {
    let real = std::fs::canonicalize(folder).map_err(|e| Error::Bad(format!("{}: {e}", folder.display())))?;
    if !real.is_dir() {
        return Err(Error::Bad(format!("{} is not a folder", folder.display())));
    }
    if let Some(why) = crate::seal::wide(&real) {
        return Err(Error::Bad(format!("{} is not watched: {why}", folder.display())));
    }
    let habitats = crate::store::habitats_for(state);
    for own in [swarm, state, habitats.as_path()] {
        let own = resolve_existing(own);
        if real.starts_with(&own) {
            return Err(Error::Bad(format!("{} is not watched: it is inside {}, which the node itself writes", folder.display(), own.display())));
        }
    }
    Ok(real)
}

/// What a file looked like: size, time of last change, and its hash when it was small enough.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seen {
    pub size: u64,
    pub mtime: u128,
}

/// Folders never looked into, by name, wherever they are: a repository's history changes with
/// every commit and says nothing a file does not.
pub const PASSED_OVER: [&str; 1] = [".git"];

/// A caller without a baseline cannot safely compare incomplete listings.
pub fn look(folder: &Path, skip: &[PathBuf]) -> Option<(BTreeMap<String, Seen>, bool)> {
    let (files, coverage) = scan(folder, skip, FILES)?;
    (!matches!(coverage, Coverage::Partial(_))).then_some((files, coverage != Coverage::Full))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Coverage {
    Full,
    DepthLimit,
    FileLimit,
    Partial(HashSet<PathBuf>),
}

fn seen(meta: &std::fs::Metadata) -> std::io::Result<Seen> {
    let mtime = meta.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    Ok(Seen { size: meta.len(), mtime })
}

pub(crate) fn scan(folder: &Path, skip: &[PathBuf], limit: usize) -> Option<(BTreeMap<String, Seen>, Coverage)> {
    use std::io::ErrorKind::NotFound;
    std::fs::symlink_metadata(folder).ok().filter(|m| m.is_dir())?;
    let mut out = BTreeMap::new();
    let mut gaps = HashSet::new();
    let mut coverage = Coverage::Full;
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) if depth == 0 => return None,
            Err(e) if e.kind() == NotFound => continue,
            Err(_) => {
                gaps.insert(dir.strip_prefix(folder).ok()?.to_owned());
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                gaps.insert(dir.strip_prefix(folder).ok()?.to_owned());
                break;
            };
            let path = entry.path();
            let rel = path.strip_prefix(folder).ok()?;
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == NotFound => continue, // vanished since read_dir
                Err(_) => {
                    gaps.insert(rel.to_owned());
                    continue;
                }
            };
            if meta.is_dir() {
                let name = entry.file_name();
                if PASSED_OVER.iter().any(|passed| name.eq_ignore_ascii_case(passed)) || skip.contains(&path) {
                    continue;
                }
                if depth + 1 < DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    coverage = Coverage::DepthLimit;
                }
            } else if meta.is_file() {
                if out.len() >= limit {
                    return Some((out, Coverage::FileLimit));
                }
                if let Ok(value) = seen(&meta) {
                    out.insert(rel.to_string_lossy().into_owned(), value);
                } else {
                    gaps.insert(rel.to_owned());
                }
            }
        }
    }
    if !gaps.is_empty() {
        coverage = Coverage::Partial(gaps);
    }
    Some((out, coverage))
}

/// On overflow only compare known paths. A new file entering a truncated listing
/// is not evidence it was just created. Never follow links in a saved path.
pub(crate) fn reconcile(folder: &Path, skip: &[PathBuf], before: &BTreeMap<String, Seen>, now: &mut BTreeMap<String, Seen>, coverage: &Coverage) {
    match coverage {
        Coverage::Partial(gaps) => {
            for (name, old) in before {
                if Path::new(name).ancestors().any(|a| gaps.contains(a)) {
                    now.entry(name.clone()).or_insert_with(|| old.clone());
                }
            }
        }
        Coverage::FileLimit => {
            now.retain(|key, _| before.contains_key(key));
            for (name, old) in before {
                if now.contains_key(name) || !crate::inside::plain(name) {
                    continue;
                }
                let mut path = folder.to_owned();
                let mut value = Some(old.clone());
                for part in Path::new(name).components().take(DEPTH) {
                    path.push(part);
                    if skip.contains(&path) || PASSED_OVER.iter().any(|p| part.as_os_str().eq_ignore_ascii_case(p)) {
                        break;
                    }
                    match std::fs::symlink_metadata(&path) {
                        Ok(m) if m.is_dir() => continue,
                        Ok(m) if m.is_file() && path == folder.join(name) => {
                            if let Ok(current) = seen(&m) { value = Some(current); }
                        }
                        Ok(_) => value = None,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => value = None,
                        Err(_) => {}
                    }
                    break;
                }
                if let Some(value) = value { now.insert(name.clone(), value); }
            }
        }
        _ => {}
    }
}

/// A change between two looks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Changed(String),
    Removed(String),
}

impl Change {
    pub fn path(&self) -> &str {
        match self {
            Change::Added(p) | Change::Changed(p) | Change::Removed(p) => p,
        }
    }
    pub fn word(&self) -> &'static str {
        match self {
            Change::Added(_) => "added",
            Change::Changed(_) => "changed",
            Change::Removed(_) => "removed",
        }
    }
}

/// What changed from one look to the next, in the order of the paths.
pub fn changes(before: &BTreeMap<String, Seen>, now: &BTreeMap<String, Seen>) -> Vec<Change> {
    let mut out = Vec::new();
    for (path, seen) in now {
        match before.get(path) {
            None => out.push(Change::Added(path.clone())),
            Some(old) if old != seen => out.push(Change::Changed(path.clone())),
            _ => {}
        }
    }
    out.extend(before.keys().filter(|p| !now.contains_key(*p)).map(|p| Change::Removed(p.clone())));
    out.sort_by(|a, b| a.path().cmp(b.path()));
    out
}

/// The body of the event for one change: what it is, the path, the size, and a hash of what
/// the file holds now when it is small enough. The path is cut at 1024 bytes.
pub fn body(folder: &Path, change: &Change, now: &BTreeMap<String, Seen>) -> String {
    let mut path = change.path().to_string();
    if path.len() > 1024 {
        let mut at = 1024;
        while !path.is_char_boundary(at) {
            at -= 1;
        }
        path.truncate(at);
    }
    let seen = now.get(change.path());
    let hash = seen.filter(|s| s.size <= HASH_MAX && !matches!(change, Change::Removed(_))).and_then(|_| hash(folder, change.path()));
    serde_json::json!({ "change": change.word(), "path": path, "size": seen.map(|s| s.size), "blake3": hash }).to_string()
}

/// The hash of a file, read through `inside.rs`, which follows no link at any step, and only
/// when it is no larger than `HASH_MAX`.
fn hash(folder: &Path, rel: &str) -> Option<String> {
    let bytes = crate::inside::read(folder, rel, HASH_MAX as usize, &[]).ok()??;
    Some(blake3::hash(&bytes).to_hex().to_string())
}

/// Ensure a watch's adapter key exists on this node and holds an adapter record + write grant on
/// `space`. Reuses an existing agent key left behind by an earlier `--stop` without writing
/// duplicate records, and checks for collisions before touching the log.
fn ensure_watch_adapter(k: &crate::Kernel, person: &str, name: &str, space: &str) -> Result<()> {
    let session = k.session_as(person)?;
    let me = session.id();
    k.tx(|| {
        if k.person_record(&me)?.is_none() {
            return Err(Error::Bad("only a person may add a watch".into()));
        }
        if k.grant_for(&me, crate::What::Root, None, false)?.is_none() {
            return Err(Error::Bad("this takes a root grant, and this person holds none".into()));
        }
        Ok(())
    })?;

    if let Ok(existing) = k.store.load_agent_key(name) {
        let adapter_id = existing.id();
        let (is_adapter, has_write) = k.tx(|| {
            let is_adp: bool = k
                .conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM adapters WHERE key = ?1)")?
                .query_row([&adapter_id], |r| r.get(0))?;
            let has_wr = k.grant_for(&adapter_id, crate::What::Write, Some(space), false)?.is_some();
            Ok((is_adp, has_wr))
        })?;
        if !is_adapter || !has_write {
            k.batch(|| {
                if !is_adapter {
                    session.name_adapter(&adapter_id)?;
                }
                if !has_write {
                    session.grant(&adapter_id, crate::What::Write, Some(space), false)?;
                }
                Ok(())
            })?;
        }
        return Ok(());
    }
    if k.store.has_any(name) {
        return Err(Error::Bad(format!("a key named \"{name}\" already exists and is not a watch adapter key")));
    }

    let adapter = crate::Identity::generate();
    k.batch(|| {
        session.name_adapter(&adapter.id())?;
        session.grant(&adapter.id(), crate::What::Write, Some(space), false)?;
        Ok(())
    })?;
    k.store.save_agent_key(name, &adapter)?;
    Ok(())
}

/// Everything that can be wrong with a folder to watch, found before anything is written.
pub fn may_add(folder: &Path, swarm: &Path, state: &Path) -> Result<PathBuf> {
    let real = may_watch(folder, swarm, state)?;
    let skip = [swarm.to_path_buf(), state.to_path_buf(), crate::store::habitats_for(state)].map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    if matches!(scan(&real, &skip, FILES), Some((_, Coverage::FileLimit))) {
        return Err(Error::Bad(format!("more than {FILES} files in {}: watch a smaller folder", real.display())));
    }
    Ok(real)
}

/// Watch a folder for a person who holds root: a key for its adapter, kept with the agents'
/// keys on this node; the adapter record and a write grant on the space, in the log; and the
/// folder in `watches.json`. Whoever should be woken subscribes to the space.
///
/// The list is read and written inside one call on the log, which one process at a time makes:
/// two commands that change it at the same moment both count.
pub fn add(k: &crate::Kernel, person: &str, folder: &Path, space: &str) -> Result<Watch> {
    let real = may_add(folder, &k.store.dir, &k.store.state)?;
    k.batch(|| {
        let mut all = watches(&k.store.state)?;
        if all.iter().any(|w| w.folder == real && w.space == space) {
            return Err(Error::Bad(format!("{} is watched into that space already", real.display())));
        }
        let name = format!("watch-{}", &blake3::hash(format!("{}\0{space}", real.display()).as_bytes()).to_hex()[..12]);
        ensure_watch_adapter(k, person, &name, space)?;
        let watch = Watch { folder: real, space: space.to_string(), key: name };
        all.push(watch.clone());
        set_watches(&k.store.state, &all)?;
        Ok(watch)
    })
}

/// One watched command, as `cmd_watches.json` keeps it on this node.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdWatch {
    /// Stable local identifier (`cmd-<12-hex>`).
    pub id: String,
    /// Program and arguments run on the schedule (never through a shell unless the person asked).
    pub command: Vec<String>,
    /// Working directory, canonicalized.
    pub cwd: PathBuf,
    /// The id of the space its events go to.
    pub space: String,
    /// The name of the adapter's key on this node.
    pub key: String,
    /// How often the command runs, in milliseconds.
    pub every_ms: u64,
    /// Kill the command if it runs longer than this, in milliseconds.
    pub timeout_ms: u64,
}

/// Last observed output of a watched command, kept in `cmd_watched.json` across restarts.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmdBaseline {
    pub id: String,
    pub space: String,
    pub exit_code: i32,
    pub blake3: String,
    pub last_run_ms: u64,
}

/// Outcome of one execution of a watched command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdResult {
    pub exit_code: i32,
    pub blake3: String,
    pub output: String,
    pub stderr: String,
    pub truncated: bool,
}

/// Lightweight file identity `(ino, len, mtime_nanos)` of `cmd_watches.json` so the node only
/// reads and parses the file when it actually changes (`set_cmd_watches` replaces it atomically).
pub fn cmd_watches_sig(state: &Path) -> Option<(u64, u64, u128)> {
    let meta = std::fs::metadata(state.join("cmd_watches.json")).ok()?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;
    Some((ino, meta.len(), mtime))
}

/// The watched commands of this node (`cmd_watches.json`).
pub fn cmd_watches(state: &Path) -> Result<Vec<CmdWatch>> {
    let path = state.join("cmd_watches.json");
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 1 << 20 => Ok(serde_json::from_slice(&bytes)?),
        Ok(_) => Err(Error::Bad(format!("{} is too large", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_cmd_watches(state: &Path, all: &[CmdWatch]) -> Result<()> {
    let path = state.join("cmd_watches.json");
    let tmp = state.join(format!("cmd_watches.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(all)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// The command watch baselines kept across restarts (`cmd_watched.json`).
pub fn cmd_baselines(state: &Path) -> Result<Vec<CmdBaseline>> {
    let path = state.join("cmd_watched.json");
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 1 << 24 => Ok(serde_json::from_slice(&bytes)?),
        Ok(_) => Err(Error::Bad(format!("{} is too large", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_cmd_baselines(state: &Path, all: &[CmdBaseline]) -> Result<()> {
    let path = state.join("cmd_watched.json");
    let tmp = state.join(format!("cmd_watched.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(all)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Register a watched command for a person who holds root. Only a person adds one (CLI only).
/// The program must be named by its full path; it runs unsealed with this node's environment.
pub fn add_cmd(
    k: &crate::Kernel,
    person: &str,
    command: Vec<String>,
    cwd: &Path,
    space: &str,
    every_ms: u64,
    timeout_ms: u64,
) -> Result<CmdWatch> {
    if command.is_empty() || command[0].trim().is_empty() {
        return Err(Error::Bad("watch command cannot be empty".into()));
    }
    let prog = Path::new(&command[0]);
    if !prog.is_absolute() || !prog.is_file() {
        return Err(Error::Bad(format!("a watched command's program is a file named by its full path, and \"{}\" is not", command[0])));
    }
    if every_ms < CMD_EVERY_MIN_MS {
        return Err(Error::Bad(format!("watch --every must be at least {CMD_EVERY_MIN_MS} ms")));
    }
    if !(CMD_TIMEOUT_MIN_MS..=CMD_TIMEOUT_MAX_MS).contains(&timeout_ms) {
        return Err(Error::Bad(format!("watch --timeout must be between {CMD_TIMEOUT_MIN_MS} and {CMD_TIMEOUT_MAX_MS} ms")));
    }
    let real_cwd = std::fs::canonicalize(cwd).map_err(|e| Error::Bad(format!("{}: {e}", cwd.display())))?;
    if !real_cwd.is_dir() {
        return Err(Error::Bad(format!("{} is not a folder", real_cwd.display())));
    }
    let sig = format!("{}\0{}\0{space}", real_cwd.display(), command.join("\0"));
    let id = format!("cmd-{}", &blake3::hash(sig.as_bytes()).to_hex()[..12]);
    k.batch(|| {
        let mut all = cmd_watches(&k.store.state)?;
        if all.iter().any(|w| w.command == command && w.cwd == real_cwd && w.space == space) {
            return Err(Error::Bad("that command is already watched into that space".into()));
        }
        ensure_watch_adapter(k, person, &id, space)?;
        let watch = CmdWatch { id: id.clone(), command, cwd: real_cwd, space: space.to_string(), key: id, every_ms, timeout_ms };
        all.push(watch.clone());
        set_cmd_watches(&k.store.state, &all)?;
        Ok(watch)
    })
}

/// Remove a command watch (by id `cmd-...`) or a folder watch (by path) on this node.
/// Only a person who holds root may remove a watch.
pub fn remove(k: &crate::Kernel, person: &str, target: &str) -> Result<String> {
    k.batch(|| remove_inner(k, person, target))
}

fn remove_inner(k: &crate::Kernel, person: &str, target: &str) -> Result<String> {
    let session = k.session_as(person)?;
    let me = session.id();
    k.tx(|| {
        if k.person_record(&me)?.is_none() {
            return Err(Error::Bad("only a person may stop a watch".into()));
        }
        if k.grant_for(&me, crate::What::Root, None, false)?.is_none() {
            return Err(Error::Bad("this takes a root grant, and this person holds none".into()));
        }
        Ok(())
    })?;

    let mut cmds = cmd_watches(&k.store.state)?;
    if let Some(pos) = cmds.iter().position(|w| w.id == target) {
        let removed = cmds.remove(pos);
        set_cmd_watches(&k.store.state, &cmds)?;
        if let Ok(mut bases) = cmd_baselines(&k.store.state) {
            let before = bases.len();
            bases.retain(|b| !(b.id == removed.id && b.space == removed.space));
            if bases.len() != before {
                let _ = set_cmd_baselines(&k.store.state, &bases);
            }
        }
        return Ok(removed.id);
    }

    let target_path = Path::new(target);
    let canon = std::fs::canonicalize(target_path).ok();
    let mut dirs = watches(&k.store.state)?;
    let before = dirs.len();
    dirs.retain(|w| w.folder != target_path && canon.as_ref().is_none_or(|c| &w.folder != c));
    if dirs.len() != before {
        set_watches(&k.store.state, &dirs)?;
        if let Ok(mut bases) = baselines(&k.store.state) {
            let b_before = bases.len();
            bases.retain(|b| b.folder != target_path && canon.as_ref().is_none_or(|c| &b.folder != c));
            if bases.len() != b_before {
                let _ = set_baselines(&k.store.state, &bases);
            }
        }
        return Ok(target.to_string());
    }

    Err(Error::Bad(format!("no watch named \"{target}\" on this node")))
}

fn clip_utf8(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= max_bytes {
        return (text.into_owned(), false);
    }
    let mut at = max_bytes;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    (text[..at].to_string(), true)
}

/// Bounded pipe reader running on a helper thread so the node never blocks on a child or on a
/// grandchild that escaped and held a descriptor open.
struct PipeBuf {
    kept: std::sync::Arc<std::sync::Mutex<(Vec<u8>, bool)>>,
}

impl PipeBuf {
    fn start(pipe: impl std::io::Read + Send + 'static) -> Self {
        use std::io::Read;
        let kept = std::sync::Arc::new(std::sync::Mutex::new((Vec::new(), false)));
        let slot = kept.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = pipe.take(HASH_MAX + 1);
            let _ = limited.read_to_end(&mut buf);
            {
                let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
                g.0 = buf;
                g.1 = true;
            }
            // Keep the read end open and discard the rest to EOF: closing it here would kill a
            // command that writes past the bound with SIGPIPE and falsify its exit code.
            let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        });
        Self { kept }
    }

    /// Collect bytes once EOF is observed, or return `None` if an escaped process still holds the
    /// pipe open past the bounded wait (never silently treating an open pipe as empty output).
    fn take_briefly(&self) -> Option<Vec<u8>> {
        for _ in 0..10 {
            let g = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if g.1 {
                return Some(g.0.clone());
            }
            drop(g);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let g = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        g.1.then(|| g.0.clone())
    }
}

/// A watched command currently running in its own session and process group.
/// Polled non-blockingly on each node tick; dropping kills the whole process group.
pub struct RunningCmd {
    pub watch: CmdWatch,
    pub started_at: u64,
    pub was_offline: bool,
    child: std::process::Child,
    deadline: std::time::Instant,
    out: PipeBuf,
    err: PipeBuf,
    reaped: bool,
}

impl RunningCmd {
    fn kill_group(&mut self) {
        if self.reaped {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `kill` takes two integers and touches no memory. `body::detached` placed the
        // child at the head of its own session and process group (pgid == child.id()), which is
        // still ours because it has not been reaped yet.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }

    /// Non-blocking poll: returns `None` while still running within its timeout, or
    /// `Some(Ok(result))` / `Some(Err(why))` once finished or timed out.
    pub fn poll(&mut self) -> Option<std::result::Result<CmdResult, String>> {
        if self.reaped {
            return Some(Err("command already ended".into()));
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                // End anything left running in the child's process group before reading pipes.
                #[cfg(unix)]
                // SAFETY: `kill` takes two integers and touches no memory.
                unsafe {
                    libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
                }
                self.reaped = true;
                let (Some(stdout_raw), Some(stderr_raw)) = (self.out.take_briefly(), self.err.take_briefly()) else {
                    return Some(Err("output pipe stayed open after command exited (detached child still holds stdout/stderr)".into()));
                };
                let exit_code = status.code().unwrap_or(-1);

                let mut hasher = blake3::Hasher::new();
                hasher.update(&exit_code.to_le_bytes());
                hasher.update(b"\0");
                hasher.update(&stdout_raw);
                hasher.update(b"\0");
                hasher.update(&stderr_raw);
                let digest = hasher.finalize().to_hex().to_string();

                let (output, out_trunc) = clip_utf8(&stdout_raw, CMD_OUTPUT_MAX);
                let (stderr, err_trunc) = clip_utf8(&stderr_raw, CMD_OUTPUT_MAX / 4);
                let truncated = out_trunc || err_trunc || stdout_raw.len() as u64 > HASH_MAX || stderr_raw.len() as u64 > HASH_MAX;

                Some(Ok(CmdResult { exit_code, blake3: digest, output, stderr, truncated }))
            }
            Ok(None) if std::time::Instant::now() >= self.deadline => {
                self.kill_group();
                Some(Err(format!("timed out after {} ms", self.watch.timeout_ms)))
            }
            Ok(None) => None,
            Err(e) => {
                self.kill_group();
                Some(Err(format!("wait failed: {e}")))
            }
        }
    }
}

impl Drop for RunningCmd {
    fn drop(&mut self) {
        if !self.reaped && matches!(self.child.try_wait(), Ok(None)) {
            self.kill_group();
        }
    }
}

/// Start a watched command asynchronously in its own detached session/process group.
pub fn start_cmd(w: CmdWatch, started_at: u64, was_offline: bool) -> std::result::Result<RunningCmd, String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some((prog, args)) = w.command.split_first() else {
        return Err("empty command".into());
    };
    if !Path::new(prog).is_absolute() {
        return Err(format!("program must be named by its full path: {prog}"));
    }
    let mut command = Command::new(prog);
    command.args(args).current_dir(&w.cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A session and process group of its own so timeout kills every descendant whole.
    crate::body::detached(&mut command);
    let mut child = command.spawn().map_err(|e| format!("could not start {prog}: {e}"))?;
    let out = PipeBuf::start(child.stdout.take().ok_or_else(|| "missing stdout pipe".to_string())?);
    let err = PipeBuf::start(child.stderr.take().ok_or_else(|| "missing stderr pipe".to_string())?);
    let deadline = Instant::now() + Duration::from_millis(w.timeout_ms);
    Ok(RunningCmd { watch: w, started_at, was_offline, child, deadline, out, err, reaped: false })
}

/// Run a watched command synchronously to completion (helper for unit tests / direct callers).
pub fn run_cmd(w: &CmdWatch) -> std::result::Result<CmdResult, String> {
    let mut running = start_cmd(w.clone(), 0, false)?;
    loop {
        if let Some(res) = running.poll() {
            return res;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// JSON body emitted for a watched command whose output or exit code changed.
pub fn cmd_body(w: &CmdWatch, result: &CmdResult) -> String {
    let mut obj = serde_json::json!({
        "watch": w.id,
        "command": w.command,
        "exit_code": result.exit_code,
        "blake3": result.blake3,
        "output": result.output,
        "truncated": result.truncated,
    });
    if !result.stderr.is_empty() {
        obj["stderr"] = serde_json::json!(result.stderr);
    }
    obj.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(size: u64, mtime: u128) -> Seen {
        Seen { size, mtime }
    }

    #[test]
    fn changes_are_what_appeared_changed_and_went_away() {
        let before = BTreeMap::from([("a".to_string(), seen(1, 1)), ("b".to_string(), seen(2, 2)), ("c".to_string(), seen(3, 3))]);
        let now = BTreeMap::from([("a".to_string(), seen(1, 1)), ("b".to_string(), seen(2, 9)), ("d".to_string(), seen(4, 4))]);
        assert_eq!(changes(&before, &now), [Change::Changed("b".into()), Change::Removed("c".into()), Change::Added("d".into())]);
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_a_failed_look_not_an_empty_one() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("ekip-watch-unlisted-{}-{}", std::process::id(), crate::kernel::wall_clock()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("roadmap.md"), "# r").unwrap();
        assert_eq!(look(&folder, &[]).unwrap().0.len(), 1);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unlisted = std::fs::read_dir(&folder).is_err();
        let seen = look(&folder, &[]);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        if unlisted {
            assert!(seen.is_none(), "an unlistable folder must not read as every file removed: {seen:?}");
        }
    }

    #[test]
    fn a_fixed_depth_boundary_is_distinct_from_a_partial_file_listing() {
        let root = std::env::temp_dir().join(format!("ekip-watch-limits-{}-{}", std::process::id(), crate::kernel::wall_clock()));
        let deep = (0..DEPTH).fold(root.clone(), |dir, _| dir.join("sub"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(root.join("a"), "one").unwrap();
        assert_eq!(scan(&root, &[], 1).unwrap().1, Coverage::DepthLimit);
        std::fs::write(root.join("b"), "two").unwrap();
        assert_eq!(scan(&root, &[], 1).unwrap().1, Coverage::FileLimit);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn look_passes_over_git_directory_case_insensitively() {
        let folder = std::env::temp_dir().join(format!("ekip-watch-case-{}-{}", std::process::id(), crate::kernel::wall_clock()));
        std::fs::create_dir_all(folder.join(".GIT")).unwrap();
        std::fs::write(folder.join(".GIT/config"), "secret history").unwrap();
        std::fs::write(folder.join("visible"), "file").unwrap();

        let (seen, _) = look(&folder, &[]).unwrap();
        assert_eq!(seen.keys().map(String::as_str).collect::<Vec<_>>(), ["visible"]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
