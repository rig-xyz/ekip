//! Step 5: the protocol an outbound adapter speaks, and a stand-in adapter that writes files.
//!
//! An adapter is a key, not a part of the kernel. It follows the log through the ordinary
//! calls: `query` over the kernel's records that name its outbox (the one record read the
//! kernel lets it have of its space), `fetch` of each action it was released, and it writes
//! one record, `done`. A built-in adapter and one in another process, or another language,
//! speak exactly this. It acts only on `go` records signed by the node it trusts, never on an
//! action it merely sees: the hold is the node's decision, not the adapter's.
//!
//! Each action's event id is its idempotence key: what the adapter does for an action is
//! keyed by that id outside, so a retry after a crash between doing and `done` lands once.
//! The outside key, when there is one, lives only in the adapter.

use crate::event::KERNEL_SPACE;
use crate::kernel::{Cursor, Filter, Item, Op, Session};
use crate::{bad, Body, Error, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// R2: one item an action refers to, as the adapter is handed it: resolved by the node exactly
/// as the action's card resolved it, bytes included. An adapter sends these bytes and nothing it
/// fetched itself.
#[derive(Clone, Debug)]
pub struct Sent {
    pub id: String,
    /// An event of the log (its bytes are its body), or another stored item (its bytes).
    pub event: bool,
    pub bytes: Vec<u8>,
}

/// What an adapter does with one released action.
pub trait Outside {
    /// Do it, keyed by `act`, the action's event id, as the kind the node released it as (the
    /// `go` record's, never the event's tags). `refs` are the items the action refers to, with
    /// their bytes: what it may send beyond its body is among them (C2), the node's hold read
    /// their stamps, and their bytes are those its card showed (R2). Returns what the outside
    /// calls it.
    fn apply(&mut self, act: &str, kind: &str, body: &[u8], refs: &[Sent]) -> std::result::Result<String, String>;
    /// Take it back, given what the outside called it when it was done, as its `done` record
    /// says. Doing so twice, or for something never done, is not an error.
    fn revert(&mut self, act: &str, kind: &str, outside: Option<&str>) -> std::result::Result<(), String>;
}

/// The stand-in: each action becomes a file in a folder the node made outside every habitat,
/// named by the action's id and holding its body. Taking it back removes the file. No
/// credential: it is a test bed for the protocol, and what the holds demo shows.
///
/// The folder is reached through `inside.rs`, as the node reaches a habitat: no link is
/// followed, and the name of a file is an id, never something an action chose.
pub struct Files {
    pub folder: PathBuf,
}

impl Files {
    pub fn new(folder: &Path) -> Result<Files> {
        std::fs::create_dir_all(folder)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Files { folder: folder.to_path_buf() })
    }
}

impl Outside for Files {
    fn apply(&mut self, act: &str, _kind: &str, body: &[u8], _refs: &[Sent]) -> std::result::Result<String, String> {
        if !crate::event::is_hash(act) {
            return Err("an action is named by its id".into());
        }
        crate::inside::write(&self.folder, act, body).map_err(|e| e.to_string())?;
        Ok(act.to_string())
    }
    fn revert(&mut self, act: &str, _kind: &str, _outside: Option<&str>) -> std::result::Result<(), String> {
        if !crate::event::is_hash(act) {
            return Err("an action is named by its id".into());
        }
        crate::inside::remove(&self.folder, act).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// A released action the adapter has not said it did.
#[derive(Clone, Debug)]
struct Pending {
    act: String,
    kind: String,
    inverse: bool,
    /// Where its go record came in the reading of the log: work is done in this order.
    seq: u64,
}

/// An adapter's place in the log: where its reading got to, and what it was released and has
/// not answered. Kept in memory: a new one reads from the start and finds the same work,
/// since what it answered is in the log.
pub struct Follower {
    pub outbox: String,
    /// The node whose `go` records count.
    pub node: String,
    cursor: Cursor,
    pending: BTreeMap<String, Pending>,
    /// How many go records were read: the next one's place in the order.
    seen: u64,
    /// Every go of this node seen, by id: its action.
    gos: BTreeMap<String, String>,
    /// What the outside called each action when it was done, by action: from `done`.
    outside: BTreeMap<String, String>,
}

impl Follower {
    pub fn new(outbox: &str, node: &str) -> Follower {
        Follower { outbox: outbox.to_string(), node: node.to_string(), cursor: Cursor::default(), pending: BTreeMap::new(), seen: 0, gos: BTreeMap::new(), outside: BTreeMap::new() }
    }

    /// One look: read what is new, do what was released, say so. Returns how many actions it
    /// handled. `session` is the adapter's key.
    pub fn step(&mut self, session: &Session, outside: &mut dyn Outside) -> Result<usize> {
        let me = session.id();
        let filter = Filter { spaces: vec![KERNEL_SPACE.to_string()], refs: Some(self.outbox.clone()), ..Filter::default() };
        loop {
            let (found, next) = session.query(&filter, &self.cursor, 256)?;
            self.cursor = next;
            if found.is_empty() {
                break;
            }
            for f in found {
                let Body::Text(text) = &f.event.body else { continue };
                match serde_json::from_str::<Op>(text) {
                    Ok(Op::Go { act, kind, inverse, .. }) if f.event.by == self.node => {
                        self.gos.insert(f.event.id.clone(), act.clone());
                        self.seen += 1;
                        self.pending.insert(f.event.id.clone(), Pending { act, kind, inverse, seq: self.seen });
                    }
                    Ok(Op::Done { go, ok, outside, .. }) if f.event.by == me => {
                        if let (true, Some(outside), Some(act)) = (ok, outside, self.gos.get(&go)) {
                            self.outside.entry(act.clone()).or_insert(outside);
                        }
                        self.pending.remove(&go);
                    }
                    _ => {}
                }
            }
        }
        let mut work: Vec<(String, Pending)> = self.pending.iter().map(|(g, p)| (g.clone(), p.clone())).collect();
        work.sort_by_key(|(_, p)| p.seq);
        let mut handled = 0;
        for (go, p) in work {
            let outcome = if p.inverse {
                let was = self.outside.get(&p.act).cloned();
                outside.revert(&p.act, &p.kind, was.as_deref()).map(|_| was.unwrap_or_else(|| p.act.clone()))
            } else {
                match body_of(session, &p.act) {
                    Ok((bytes, refs)) => match sent_of(session, &refs) {
                        Ok(items) => outside.apply(&p.act, &p.kind, &bytes, &items).inspect(|id| {
                            self.outside.insert(p.act.clone(), id.clone());
                        }),
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(e.to_string()),
                }
            };
            let said = match outcome {
                Ok(id) => session.done(&self.outbox, &go, true, Some(&id), None),
                Err(e) => session.done(&self.outbox, &go, false, None, Some(&e)),
            };
            // whatever the "done" came to, the action was run: it is not run again
            self.pending.remove(&go);
            handled += 1;
            said?;
        }
        Ok(handled)
    }
}

/// The bytes an action asks for: its body, from the line or from the blob store; and its refs.
fn body_of(session: &Session, act: &str) -> Result<(Vec<u8>, Vec<String>)> {
    let Item::Event(found) = session.fetch(act)? else { return bad("an action is an event") };
    if found.undone.is_some() {
        return bad("the action was undone after it was released: it is not sent");
    }
    let refs = found.event.refs;
    match found.event.body {
        Body::Text(text) => Ok((text.into_bytes(), refs)),
        Body::Blob(b) => match session.fetch(&b.blob)? {
            Item::Blob(bytes) => Ok((bytes, refs)),
            Item::Event(_) => bad("a body's blob is bytes"),
        },
    }
}

/// R2: the items an action refers to, resolved as its card resolved them (`Kernel::resolve`),
/// with their bytes. Each must be one this adapter's key may fetch. C2: one a person undid after
/// the action was released is not sent, and nor is the action.
fn sent_of(session: &Session, refs: &[String]) -> std::result::Result<Vec<Sent>, String> {
    let mut out: Vec<Sent> = Vec::new();
    for r in refs {
        if out.iter().any(|s| &s.id == r) {
            continue;
        }
        session.fetch(r).map_err(|e| format!("{r} cannot be read by this adapter: {e}"))?;
        let (referred, bytes) = session.k.resolve(r).map_err(|e| e.to_string())?;
        if referred.undone {
            return Err(format!("{r} was undone after this action was released: it is not sent"));
        }
        let Some(bytes) = bytes else { return Err(format!("{r} is not stored on this node")) };
        out.push(Sent { id: r.clone(), event: referred.event, bytes });
    }
    Ok(out)
}

const EXTERNAL_IO_MAX: usize = 256 << 10;
const EXTERNAL_TIMEOUT: Duration = Duration::from_secs(120);
const INBOUND_MAX_EVENTS: usize = 64;

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3f) as usize] as char } else { '=' });
    }
    out
}

/// A Ring-2 external connector invoked as a subprocess per released action or inbound poll.
///
/// Protocol (JSON on stdin, JSON on stdout):
/// - Outbound apply:  `{"op":"apply","outbox":...,"act":...,"kind":...,"body":...,"body_base64":...,"refs":[{"id":...,"event":...,"size":...,"path":...}],"swarm_dir":...,"adapter_key":...}`
///   `refs` are the items the action refers to. An item the connector sends beyond the body must
///   be among them, since the hold and the person's yes covered them and nothing else (C2), and
///   it sends the bytes in the file at `path`, never anything it fetches itself (R2): the node
///   resolved them exactly as the action's card did. Each file is private to this call and gone
///   after it. Files rather than inline bytes: an item may be large, stdin stays small and is
///   written before the timeout starts, and nothing needs decoding.
/// - Outbound revert: `{"op":"revert","outbox":...,"act":...,"kind":...,"outside":...,"swarm_dir":...,"adapter_key":...}`
///   Expected stdout: `{"ok":true,"outside":"<id>"}` or `{"ok":false,"error":"<reason>"}`.
/// - Inbound poll:    `{"op":"poll","outbox":...,"space":...,"cursor":<json>,"swarm_dir":...,"adapter_key":...}`
///   Expected stdout: `{"events":[{"body":"...","tags":[...],"refs":[...]}],"cursor":<json>}`.
#[derive(Clone, Debug)]
pub struct External {
    pub argv: Vec<String>,
    pub outbox: String,
    pub swarm_dir: PathBuf,
    pub adapter_key: String,
    pub ekip_bin: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub timeout: Duration,
}

impl External {
    pub fn new(argv: Vec<String>, outbox: String, swarm_dir: PathBuf, adapter_key: String, ekip_bin: Option<PathBuf>, state_dir: Option<PathBuf>) -> Result<External> {
        if argv.is_empty() {
            return bad("an external adapter needs a command");
        }
        if let Some(dir) = &state_dir {
            clean_stale_sent(dir);
        }
        Ok(External { argv, outbox, swarm_dir, adapter_key, ekip_bin, state_dir, timeout: EXTERNAL_TIMEOUT })
    }

    fn call(&self, payload: &Value) -> std::result::Result<Value, String> {
        let mut cmd = Command::new(&self.argv[0]);
        cmd.args(&self.argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("EKIP_SWARM", &self.swarm_dir)
            .env("EKIP_OUTBOX", &self.outbox)
            .env("EKIP_ADAPTER_KEY", &self.adapter_key);
        // a connector that runs git means the folder it was told, not the one of a git hook that
        // ekip may have been started from
        for name in crate::worktree::ANOTHER_REPOSITORY {
            cmd.env_remove(name);
        }
        if let Some(bin) = &self.ekip_bin {
            cmd.env("EKIP_BIN", bin);
        }
        if let Some(dir) = &self.state_dir {
            let _ = std::fs::create_dir_all(dir);
            cmd.env("EKIP_ADAPTER_STATE", dir);
        }
        let mut child = cmd.spawn().map_err(|e| format!("could not start adapter {}: {e}", self.argv[0]))?;
        if let Some(mut stdin) = child.stdin.take() {
            let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
            let _ = stdin.write_all(&bytes);
            let _ = stdin.write_all(b"\n");
        }
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let out_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.take(EXTERNAL_IO_MAX as u64).read_to_end(&mut buf);
            }
            buf
        });
        let err_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.take(EXTERNAL_IO_MAX as u64).read_to_end(&mut buf);
            }
            buf
        });

        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if started.elapsed() >= self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("adapter timed out after {}s", self.timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("waiting for adapter: {e}")),
            }
        };
        let stdout = out_thread.join().unwrap_or_default();
        let stderr = err_thread.join().unwrap_or_default();
        let stdout_text = String::from_utf8_lossy(&stdout).trim().to_string();
        let stderr_text = String::from_utf8_lossy(&stderr).trim().to_string();

        if let Ok(parsed) = serde_json::from_str::<Value>(&stdout_text) {
            if parsed.is_object() {
                if !status.success() || parsed.get("ok").and_then(Value::as_bool) == Some(false) {
                    let msg = parsed
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| if !stderr_text.is_empty() { stderr_text } else { format!("adapter exited with {status}") });
                    return Err(msg.chars().take(500).collect());
                }
                return Ok(parsed);
            }
        }
        if !status.success() {
            let msg = if !stderr_text.is_empty() {
                stderr_text
            } else if !stdout_text.is_empty() {
                stdout_text
            } else {
                format!("adapter exited with {status}")
            };
            return Err(msg.chars().take(500).collect());
        }
        Ok(json!({ "ok": true, "outside": stdout_text }))
    }

    /// Ask the external connector for new inbound events and emit them into `space_id`
    /// using `inbound_session` (an adapter key named with `Op::Adapter`, so Ring 0
    /// automatically stamps every emitted event `Origin::Outside` and `tainted: true`).
    /// Persists the connector's opaque cursor atomically in `cursor_path`.
    pub fn poll_inbound(&self, inbound_session: &Session, space_id: &str, cursor_path: &Path) -> Result<usize> {
        let cursor: Value = match std::fs::read(cursor_path) {
            Ok(bytes) if bytes.len() < EXTERNAL_IO_MAX => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            _ => Value::Null,
        };
        let req = json!({
            "op": "poll",
            "outbox": self.outbox,
            "space": space_id,
            "cursor": cursor,
            "swarm_dir": self.swarm_dir,
            "adapter_key": self.adapter_key,
        });
        let resp = self.call(&req).map_err(Error::Bad)?;
        let mut emitted = 0usize;
        if let Some(events) = resp.get("events").and_then(Value::as_array) {
            for item in events.iter().take(INBOUND_MAX_EVENTS) {
                let Some(body) = item.get("body").and_then(Value::as_str) else { continue };
                let tags: Vec<String> = item
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default();
                let refs: Vec<String> = item
                    .get("refs")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default();
                inbound_session.emit(space_id, body, &refs, &tags, None, None)?;
                emitted += 1;
            }
        }
        if let Some(next_cursor) = resp.get("cursor") {
            if let Some(parent) = cursor_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let tmp = cursor_path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, serde_json::to_vec_pretty(next_cursor)?)?;
            std::fs::rename(&tmp, cursor_path)?;
        }
        Ok(emitted)
    }
}

struct SentDir(PathBuf);

impl Drop for SentDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Remove `sent-<16-hex>-<pid>` temporary directories left behind in `state_dir` if an earlier
/// adapter process was killed before cleaning up its referred item files.
fn clean_stale_sent(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix("sent-") else { continue };
        let Some((hex, pid_str)) = rest.split_once('-') else { continue };
        if hex.len() != 16 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        if pid == 0 || pid == std::process::id() {
            continue;
        }
        if process_gone(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(unix)]
fn process_gone(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    // `kill(pid, 0)` checks existence without sending a signal; only ESRCH means the pid is gone.
    unsafe { libc::kill(pid as libc::pid_t, 0) == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) }
}

#[cfg(not(unix))]
fn process_gone(_pid: u32) -> bool {
    false
}

impl Outside for External {
    fn apply(&mut self, act: &str, kind: &str, body: &[u8], refs: &[Sent]) -> std::result::Result<String, String> {
        if !crate::event::is_hash(act) {
            return Err("an action is named by its id".into());
        }
        // R2: each item in a file of its own, in a folder only this user can read, named by ids
        let root = self.state_dir.clone().unwrap_or_else(std::env::temp_dir);
        let folder = SentDir(root.join(format!("sent-{}-{}", &act[..16], std::process::id())));
        let _ = std::fs::remove_dir_all(&folder.0);
        let refs = {
            std::fs::create_dir_all(&folder.0).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&folder.0, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
            }
            let mut out = Vec::new();
            for r in refs {
                if !crate::event::is_hash(&r.id) {
                    return Err("a referred item is named by its id".into());
                }
                crate::inside::write(&folder.0, &r.id, &r.bytes).map_err(|e| e.to_string())?;
                out.push(json!({ "id": r.id, "event": r.event, "size": r.bytes.len(), "path": folder.0.join(&r.id) }));
            }
            out
        };
        let body_utf8 = std::str::from_utf8(body).ok();
        let req = json!({
            "op": "apply",
            "outbox": self.outbox,
            "act": act,
            "kind": kind,
            "body": body_utf8,
            "body_base64": base64_encode(body),
            "refs": refs,
            "swarm_dir": self.swarm_dir,
            "adapter_key": self.adapter_key,
        });
        let resp = self.call(&req);
        drop(folder);
        let resp = resp?;
        let outside = resp
            .get("outside")
            .and_then(Value::as_str)
            .map(outside_label)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| act.to_string());
        Ok(outside)
    }

    fn revert(&mut self, act: &str, kind: &str, outside: Option<&str>) -> std::result::Result<(), String> {
        if !crate::event::is_hash(act) {
            return Err("an action is named by its id".into());
        }
        let req = json!({
            "op": "revert",
            "outbox": self.outbox,
            "act": act,
            "kind": kind,
            "outside": outside,
            "swarm_dir": self.swarm_dir,
            "adapter_key": self.adapter_key,
        });
        self.call(&req)?;
        Ok(())
    }
}

/// What the outside called an action, made fit for a `done` record: the first line of what the
/// connector printed, without control characters, at most 256 bytes. A connector that prints
/// more must not leave a done refused and its action Going, to be carried out again.
fn outside_label(s: &str) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out = String::new();
    for c in line.chars().filter(|c| !c.is_control() && *c != '\u{2028}' && *c != '\u{2029}') {
        if out.len() + c.len_utf8() > 256 {
            break;
        }
        out.push(c);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn external_new_cleans_stale_sent_dirs_from_dead_processes_only() {
        let dir = std::env::temp_dir().join(format!("ekip-adapter-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Spawn and reap a short-lived process to get a guaranteed-dead PID.
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        let dead_pid = child.id();
        let _ = child.wait();

        let stale = dir.join(format!("sent-0123456789abcdef-{dead_pid}"));
        let live = dir.join(format!("sent-fedcba9876543210-{}", std::process::id()));
        let other = dir.join("keep-me");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("secret-ref"), b"leftover").unwrap();
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(dir.join("state.json"), b"{}").unwrap();

        let _ext = External::new(
            vec!["/usr/bin/true".into()],
            "0".repeat(64),
            dir.clone(),
            "k".into(),
            None,
            Some(dir.clone()),
        )
        .unwrap();

        assert!(!stale.exists(), "stale sent-* dir from dead pid should be removed");
        assert!(live.exists(), "live sent-* dir from current pid should be kept");
        assert!(other.exists(), "unrelated dir should be kept");
        assert!(dir.join("state.json").exists(), "state file should be kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    /// A slow decoder of ten lines, as an oracle independent of the encoder's bit tricks.
    fn decode(s: &str) -> Vec<u8> {
        let val = |c: char| "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".find(c).unwrap() as u32;
        let mut out = Vec::new();
        for quad in s.as_bytes().chunks(4) {
            let pad = quad.iter().filter(|b| **b == b'=').count();
            let n = quad.iter().filter(|b| **b != b'=').fold(0u32, |n, b| (n << 6) | val(*b as char)) << (6 * pad as u32);
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
        }
        out
    }

    proptest! {
        #[test]
        fn base64_round_trips_and_is_padded(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
            let text = base64_encode(&bytes);
            prop_assert_eq!(text.len() % 4, 0);
            prop_assert_eq!(decode(&text), bytes);
        }

        // The label of an outside id fits a done record: one line, no control character, at most 256 bytes.
        #[test]
        fn outside_label_fits_a_done(s in "(?s).{0,400}") {
            let l = outside_label(&s);
            prop_assert!(l.len() <= 256);
            let bad = l.contains(|c: char| c.is_control() || c == '\u{2028}' || c == '\u{2029}');
            prop_assert!(!bad);
            prop_assert_eq!(l.trim(), l.as_str());
        }
    }
}
