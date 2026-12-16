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
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const DEPTH: usize = 8;
pub const FILES: usize = 10_000;
pub const HASH_MAX: u64 = 4 << 20;
pub const EVENTS: usize = 64;
/// How often a folder is looked at.
pub const EVERY_MS: u64 = 2_000;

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
    let tmp = state.join("watches.json.tmp");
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

/// A folder as it is now, by path inside it. `None` when it cannot be read at all. A folder
/// with more entries than `FILES` is cut there, and says so. `skip` are folders passed over:
/// the swarm's own, and the node's state.
pub fn look(folder: &Path, skip: &[PathBuf]) -> Option<(BTreeMap<String, Seen>, bool)> {
    std::fs::symlink_metadata(folder).ok().filter(|m| m.is_dir())?;
    let mut out = BTreeMap::new();
    let mut cut = false;
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        // a folder that cannot be listed is not a folder with nothing in it: at the top that is
        // a failed look, not every file removed
        let Ok(entries) = std::fs::read_dir(&dir) else {
            if depth == 0 {
                return None;
            }
            continue;
        };
        for entry in entries.flatten() {
            if out.len() >= FILES {
                cut = true;
                break;
            }
            // what the entry is, not what a link in its place points to
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
            let path = entry.path();
            if meta.is_dir() {
                let name = entry.file_name();
                let passed = PASSED_OVER.iter().any(|passed| name.to_str().is_some_and(|name| name.eq_ignore_ascii_case(passed))) || skip.contains(&path);
                if passed {
                    continue;
                }
                if depth + 1 < DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    cut = true;
                }
            } else if meta.is_file() {
                let Ok(rel) = path.strip_prefix(folder) else { continue };
                let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
                out.insert(rel.to_string_lossy().to_string(), Seen { size: meta.len(), mtime });
            }
        }
    }
    Some((out, cut))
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

/// Watch a folder for a person who holds root: a key for its adapter, kept with the agents'
/// keys on this node; the adapter record and a write grant on the space, in the log; and the
/// folder in `watches.json`. Whoever should be woken subscribes to the space.
pub fn add(k: &crate::Kernel, person: &str, folder: &Path, space: &str) -> Result<Watch> {
    let real = may_watch(folder, &k.store.dir, &k.store.state)?;
    let mut all = watches(&k.store.state)?;
    if all.iter().any(|w| w.folder == real && w.space == space) {
        return Err(Error::Bad(format!("{} is watched into that space already", real.display())));
    }
    let adapter = crate::Identity::generate();
    let name = format!("watch-{}", &blake3::hash(format!("{}\0{space}", real.display()).as_bytes()).to_hex()[..12]);
    let session = k.session_as(person)?;
    k.batch(|| {
        session.name_adapter(&adapter.id())?;
        session.grant(&adapter.id(), crate::What::Write, Some(space), false)?;
        Ok(())
    })?;
    k.store.save_agent_key(&name, &adapter)?;
    let watch = Watch { folder: real, space: space.to_string(), key: name };
    all.push(watch.clone());
    set_watches(&k.store.state, &all)?;
    Ok(watch)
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
