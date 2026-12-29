//! What is on disk. In the swarm's folder: the writers' files, the blobs, the index. In a
//! folder of the user's own, outside it: the secret keys and what this node has seen.

use crate::event::{blob_id, is_hash, Identity};
use crate::{bad, Error, Result, NAME};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

/// One swarm on one node.
#[derive(Clone, Debug)]
pub struct Store {
    /// Shared between the nodes of a swarm, and readable by whatever runs in the folder: the
    /// root, the writers' files, the blobs. The index sits here too.
    pub dir: PathBuf,
    /// This node's own: its key, the keys of the writers it signs for, and how far it has seen
    /// each writer. Outside the swarm's folder, so that a sandbox rooted there cannot reach it.
    pub state: PathBuf,
}

/// What tells that a writer's file changed: its size, when it was last modified, and when it
/// was last changed in any way. The last cannot be put back by whoever copies a file over it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub by: String,
    pub bytes: u64,
    pub mtime: i64,
    pub ctime: i64,
}

static STATE_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Where the state of every swarm of this user is kept, for the rest of this process. The first
/// call decides. For tests, which must not write into the user's real state folder.
pub fn set_state_root(path: &Path) {
    let _ = STATE_ROOT.set(path.to_path_buf());
}

/// The folder that holds one sub-folder of state per swarm: what `set_state_root` said, else the
/// environment variable `<NAME>_STATE`, else `$XDG_STATE_HOME/<name>`, else `~/.local/state/<name>`.
pub fn state_root() -> Result<PathBuf> {
    if let Some(path) = STATE_ROOT.get() {
        return Ok(path.clone());
    }
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(path) = set(&format!("{}_STATE", NAME.to_uppercase())) {
        return Ok(path);
    }
    if let Some(path) = set("XDG_STATE_HOME") {
        return Ok(path.join(NAME));
    }
    match set("HOME") {
        Some(home) => Ok(home.join(".local").join("state").join(NAME)),
        None => bad(format!("no place to keep keys: set {}_STATE to a folder outside the swarm's", NAME.to_uppercase())),
    }
}

/// A folder beside the state root, named after it: `<state root>-<what>`. Habitats and the
/// harnesses' tools are kept there: a sealed body can be let into them, and never into the
/// state root. Setting the state root moves them with it.
pub fn beside_state(what: &str) -> Result<PathBuf> {
    let root = state_root()?;
    let mut name = root.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| NAME.into());
    name.push(format!("-{what}"));
    Ok(root.with_file_name(name))
}

/// The swarm's folder inside `folder`, whether or not it exists yet.
pub fn dir_in(folder: &Path) -> PathBuf {
    folder.join(format!(".{NAME}"))
}

/// The swarm's folder in `start` or the nearest folder above it.
pub fn find(start: &Path) -> Option<PathBuf> {
    start.ancestors().map(dir_in).find(|dir| dir.join("root").is_file())
}

/// The id of the root event of the swarm kept in `dir`.
pub fn root_of(dir: &Path) -> Result<String> {
    let text = fs::read_to_string(dir.join("root"))?;
    let id = text.trim();
    if !is_hash(id) {
        return bad("the root file does not hold an event id");
    }
    Ok(id.to_string())
}

impl Store {
    /// The store of the swarm `root` kept in `dir`. Its state is in `state` when given, else in
    /// the user's state folder under the swarm's root id.
    pub fn new(dir: PathBuf, root: &str, state: Option<PathBuf>) -> Result<Store> {
        let state = match state {
            Some(path) => path,
            None => state_root()?.join(root),
        };
        if state.starts_with(&dir) {
            return bad("keys must be kept outside the swarm's folder");
        }
        Ok(Store { dir, state })
    }

    pub fn create(&self, root: &str) -> Result<()> {
        for sub in ["log", "blobs"] {
            fs::create_dir_all(self.dir.join(sub))?;
        }
        fs::create_dir_all(self.state.join("keys"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [self.state.clone(), self.state.join("keys")] {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(fs::write(self.dir.join("root"), format!("{root}\n"))?)
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join("index.sqlite")
    }

    pub fn log_path(&self, by: &str) -> PathBuf {
        self.dir.join("log").join(format!("{by}.jsonl"))
    }

    fn seen(&self, by: &str) -> Result<Seen> {
        let meta = fs::metadata(self.log_path(by))?;
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
        #[cfg(unix)]
        let ctime = {
            use std::os::unix::fs::MetadataExt;
            meta.ctime().saturating_mul(1_000_000_000).saturating_add(meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let ctime = 0;
        Ok(Seen { by: by.to_string(), bytes: meta.len(), mtime, ctime })
    }

    /// Every writer's file, by writer id. Files with other names are not part of the log.
    pub fn logs(&self) -> Result<Vec<Seen>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.dir.join("log"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if let Some(by) = name.strip_suffix(".jsonl").filter(|by| is_hash(by)) {
                out.push(self.seen(by)?);
            }
        }
        out.sort_by(|a, b| a.by.cmp(&b.by));
        Ok(out)
    }

    /// Append lines to a writer's file in a single write. If the file ends in a half-written
    /// line, that line is closed first.
    pub fn append(&self, by: &str, lines: &[String]) -> Result<Seen> {
        let mut file = OpenOptions::new().create(true).read(true).append(true).open(self.log_path(by))?;
        let mut text = String::new();
        if file.metadata()?.len() > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                text.push('\n');
            }
        }
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        file.write_all(text.as_bytes())?;
        drop(file);
        self.seen(by)
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(&hash[..2]).join(&hash[2..])
    }

    /// Store bytes under their hash. Storing the same bytes twice is the same as once.
    pub fn put(&self, bytes: &[u8]) -> Result<String> {
        let id = blob_id(bytes);
        let path = self.blob_path(&id);
        if !path.exists() {
            fs::create_dir_all(path.parent().expect("a blob path has a parent"))?;
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(id)
    }

    /// How many bytes are stored under this hash, without reading them. Says nothing about
    /// whether they still match it.
    pub fn blob_size(&self, id: &str) -> Option<u64> {
        if !is_hash(id) {
            return None;
        }
        fs::metadata(self.blob_path(id)).ok().map(|meta| meta.len())
    }

    /// The bytes with this hash, if they are stored here. Bytes that no longer match their hash
    /// are an error, never a result.
    pub fn get(&self, id: &str) -> Result<Option<Vec<u8>>> {
        if !is_hash(id) {
            return Ok(None);
        }
        match fs::read(self.blob_path(id)) {
            Ok(bytes) if blob_id(&bytes) == id => Ok(Some(bytes)),
            Ok(_) => bad(format!("blob {id} does not match its hash")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Does a node of this account serve the swarm now? It holds this file for as long as it does.
    pub fn is_served(&self) -> bool {
        fs::File::open(self.state.join("serving")).is_ok_and(|f| matches!(f.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
    }

    /// What the node that serves the swarm now counts the day's budget in. None: no node serves it,
    /// or one from before 0.2.4, which does not say. That one takes `serving` and leaves in it what
    /// an earlier node wrote, so the word counts only while its writer also holds the folder.
    pub fn served_basis(&self) -> Option<crate::usage::Basis> {
        let says = fs::File::open(&self.state).is_ok_and(|f| matches!(f.try_lock_shared(), Err(fs::TryLockError::WouldBlock)));
        if !says || !self.is_served() {
            return None;
        }
        clap::ValueEnum::from_str(&fs::read_to_string(self.state.join("serving")).ok()?, false).ok()
    }

    fn key_path(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            return bad(format!("\"{name}\" is not a usable name: letters, digits, dot, dash and underscore only"));
        }
        Ok(self.state.join("keys").join(format!("{name}.key")))
    }

    pub fn has_key(&self, name: &str) -> bool {
        self.key_path(name).is_ok_and(|p| p.is_file())
    }

    /// Keep a secret key under a local name. The name is a convenience of this node; the
    /// identity is the public key.
    pub fn save_key(&self, name: &str, who: &Identity) -> Result<()> {
        let path = self.key_path(name)?;
        // one name, one key: an agent's name is not free for a person's key either
        if self.has_any(name) {
            return bad(format!("a key named \"{name}\" already exists"));
        }
        write_secret(&path, &who.seed_hex())
    }

    pub fn load_key(&self, name: &str) -> Result<Identity> {
        let path = self.key_path(name)?;
        let text = fs::read_to_string(&path).map_err(|_| Error::Bad(format!("no key named \"{name}\" on this node")))?;
        Identity::from_hex(&text).ok_or_else(|| Error::Bad(format!("the key file for \"{name}\" is damaged")))
    }

    /// Local names and the identities they stand for.
    pub fn keys(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.state.join("keys"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if let Some(name) = name.strip_suffix(".key") {
                out.push((name.to_string(), self.load_key(name)?.id()));
            }
        }
        out.sort();
        Ok(out)
    }

    // The keys of agents are kept apart from the keys of people, in `agents/` beside `keys/`.
    // A node runs sessions only for keys it finds there, so no record in the log can make it
    // act with a person's key: that key is in another folder, which the node never reads.

    fn agent_key_path(&self, name: &str) -> Result<PathBuf> {
        let in_keys = self.key_path(name)?;
        Ok(self.state.join("agents").join(in_keys.file_name().expect("a key path has a file name")))
    }

    /// Is a key kept under this name, a person's or an agent's?
    pub fn has_any(&self, name: &str) -> bool {
        self.has_key(name) || self.agent_key_path(name).is_ok_and(|p| p.is_file())
    }

    /// Keep an agent's secret key under a local name no key has yet.
    pub fn save_agent_key(&self, name: &str, who: &Identity) -> Result<()> {
        let path = self.agent_key_path(name)?;
        if self.has_any(name) {
            return bad(format!("a key named \"{name}\" already exists"));
        }
        let dir = self.state.join("agents");
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        write_secret(&path, &who.seed_hex())
    }

    /// Forget an agent's key: for a spawn that was refused after its key was kept.
    pub fn remove_agent_key(&self, name: &str) -> Result<()> {
        Ok(fs::remove_file(self.agent_key_path(name)?)?)
    }

    pub fn load_agent_key(&self, name: &str) -> Result<Identity> {
        let text = fs::read_to_string(self.agent_key_path(name)?).map_err(|_| Error::Bad(format!("no agent key named \"{name}\" on this node")))?;
        Identity::from_hex(&text).ok_or_else(|| Error::Bad(format!("the key file for \"{name}\" is damaged")))
    }

    /// The agents whose keys this node holds: local names and identities.
    pub fn agent_keys(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        let entries = match fs::read_dir(self.state.join("agents")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if let Some(name) = name.strip_suffix(".key") {
                // a file that is being written, or is not a key, is not there yet
                if let Ok(key) = self.load_agent_key(name) {
                    out.push((name.to_string(), key.id()));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// The key kept under a name, whoever's it is. For the command line, where a person may act
    /// as an agent by name. The node does not use this.
    pub fn load_any(&self, name: &str) -> Result<Identity> {
        if self.has_key(name) {
            self.load_key(name)
        } else {
            self.load_agent_key(name).map_err(|_| Error::Bad(format!("no key named \"{name}\" on this node")))
        }
    }

    /// Where this swarm's habitats are kept unless the node is told otherwise: beside the
    /// folder that holds the state, never in it and never in the swarm's folder.
    pub fn habitats(&self) -> PathBuf {
        habitats_for(&self.state)
    }

    /// This swarm's own secrets, in its state folder.
    pub fn swarm_secrets(&self) -> Vault {
        Vault { dir: self.state.join("secrets") }
    }

    /// Step 6b: the secrets kept once for the machine: beside the state folders of every swarm,
    /// in the state root, which no habitat reaches.
    pub fn machine(&self) -> Vault {
        Vault { dir: self.state.parent().unwrap_or(&self.state).join("secrets") }
    }

    /// Keep a credential for this swarm alone, replacing what was kept under its name.
    pub fn save_secret(&self, name: &str, value: &[u8]) -> Result<()> {
        self.swarm_secrets().save(name, value)
    }

    /// A credential by its name: this swarm's own, or else the one kept for the machine.
    pub fn load_secret(&self, name: &str) -> Result<Vec<u8>> {
        self.load_secret_from(name).map(|(value, _)| value)
    }

    /// A credential and the vault it came from (this swarm's own, or the machine's), so an
    /// expiring OAuth credential can write its refreshed copy back to the same vault.
    pub fn load_secret_from(&self, name: &str) -> Result<(Vec<u8>, Vault)> {
        let swarm = self.swarm_secrets();
        if let Some(value) = swarm.load(name)? {
            return Ok((value, swarm));
        }
        let machine = self.machine();
        match machine.load(name)? {
            Some(value) => Ok((value, machine)),
            None => Err(Error::Bad(format!("no secret named \"{name}\" is kept on this node: `{NAME} secret set {name}` reads one from standard input"))),
        }
    }

    pub fn remove_secret(&self, name: &str) -> Result<()> {
        self.swarm_secrets().remove(name)
    }

    /// The names of the credentials kept for this swarm alone, and the size of each. Never a value.
    pub fn secrets(&self) -> Result<Vec<(String, u64)>> {
        self.swarm_secrets().list()
    }

    /// This node's key, made the first time it is asked for.
    pub fn node_key(&self) -> Result<Identity> {
        let path = self.state.join("node.key");
        if !path.exists() {
            write_secret(&path, &Identity::generate().seed_hex())?;
        }
        Identity::from_hex(&fs::read_to_string(&path)?).ok_or_else(|| Error::Bad("node.key is damaged".into()))
    }

    /// What this node has seen of each writer: how many events, and the id of the last. This is
    /// the node's memory, not a cache: it is what lets it notice that a file went backwards.
    pub fn heads(&self) -> Result<BTreeMap<String, (u64, String)>> {
        let text = match fs::read_to_string(self.state.join("heads")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = BTreeMap::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split(' ').collect();
            let parsed = match parts.as_slice() {
                // a writer the node has seen has at least one event
                [by, count, head] if is_hash(by) && is_hash(head) => count.parse::<u64>().ok().filter(|n| *n >= 1).map(|n| (by.to_string(), (n, head.to_string()))),
                _ => None,
            };
            let Some((by, seen)) = parsed else { return bad("the heads file is damaged") };
            out.insert(by, seen);
        }
        Ok(out)
    }

    pub fn set_heads(&self, heads: &BTreeMap<String, (u64, String)>) -> Result<()> {
        let text: String = heads.iter().map(|(by, (count, head))| format!("{by} {count} {head}\n")).collect();
        let tmp = self.state.join(format!("heads.tmp{}", std::process::id()));
        fs::write(&tmp, text)?;
        Ok(fs::rename(&tmp, self.state.join("heads"))?)
    }
}

/// Default habitats folder for a swarm whose state folder is `state`: beside the state root,
/// never in it and never in the swarm's folder.
pub fn habitats_for(state: &Path) -> PathBuf {
    let (root, swarm) = (state.parent().unwrap_or(state), state.file_name().unwrap_or_default());
    let mut name = root.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| NAME.into());
    name.push("-habitats");
    root.with_file_name(name).join(swarm)
}

/// A folder of credentials, one file each, readable by its owner alone. Its bytes are written
/// as they are and shown nowhere: the only reader is `load`, for handing one on.
#[derive(Clone)]
pub struct Vault {
    dir: PathBuf,
}

impl Vault {
    /// The machine's, outside any swarm: in the state root.
    pub fn of_machine() -> Result<Vault> {
        Ok(Vault { dir: state_root()?.join("secrets") })
    }

    fn path(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') || name.starts_with('.') {
            return bad(format!("\"{name}\" is not a usable name for a secret: letters, digits, dot, dash and underscore only"));
        }
        Ok(self.dir.join(name))
    }

    /// Keep a credential under a name, replacing what was kept under it.
    pub fn save(&self, name: &str, value: &[u8]) -> Result<()> {
        let path = self.path(name)?;
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{name}.tmp{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
            options.mode(0o600);
        }
        options.open(&tmp)?.write_all(value)?;
        Ok(fs::rename(&tmp, path)?)
    }

    pub fn load(&self, name: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.path(name)?) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        fs::remove_file(self.path(name)?).map_err(|_| Error::Bad(format!("no secret named \"{name}\"")))
    }

    /// Names and sizes, never a value.
    pub fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                out.push((name, entry.metadata()?.len()));
            }
        }
        out.sort();
        Ok(out)
    }
}

fn write_secret(path: &Path, text: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?.write_all(format!("{text}\n").as_bytes())?)
}
