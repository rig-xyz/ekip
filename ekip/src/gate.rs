//! Step 5: gated spaces with a mechanical check. A person declares checks on the node
//! (`checks.json` in its state folder, which no agent can write) and gates a space with one
//! (`Op::Gate`). The node runs the check on every claim in that space, sealed: the claim's
//! bytes in a file named `claim` in a fresh folder, no network, the swarm's folder and the
//! state folder out of reach. A clean exit is an `admit`, anything else a `refuse`.
//!
//! An admitted claim reads, on this node, as admitted and untainted: taint clears at a
//! mechanical gate, per artifact, and nowhere else. Nothing a model says is a check here. The
//! check is a person's choice: a command that passes whatever it is given clears whatever it
//! is given.
//!
//! The check is the "check" hook of extensions: a named, declared command, not a function
//! compiled in.

use crate::body::{Habitat, Profile};
use crate::event::{Body, KERNEL_SPACE};
use crate::kernel::{Kernel, Op, Session, What};
use crate::store::Store;
use crate::{bad, Error, Result};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How long a check may run, when its entry does not say.
pub const CHECK_MS: u64 = 120_000;
/// How many checks run at once on a node.
pub const CHECKS_AT_ONCE: usize = 2;
/// Step 6a: the most of a check's output kept for the writer of a claim it refused, in bytes
/// of text: the tail, where a test run or a compiler says what failed.
pub const OUTPUT_MAX: usize = 4096;

/// A check, as a person declared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// The program, by its full path, and its arguments. It runs in a folder holding `claim`.
    pub argv: Vec<String>,
    /// What else it may read: a runtime, a test suite. Never the swarm's or the state folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<PathBuf>,
    /// How long it may run, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// Step 6a: keep the tail of what it prints for the writer of a claim it refuses. Off
    /// unless the person who declares the check turns it on: the output is a way out of the
    /// check's sandbox, and the check may read what the claim's writer may not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output: bool,
    /// Step 6c: a project it reads, as a body's: never written, nothing in it run, what is
    /// private there by name kept from it. The swarm's own folder may be inside it: it is
    /// denied, as from every habitat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    /// Opt-in scored check: on a clean exit, the node parses a finite numeric score from the
    /// last non-empty line of what the check printed (`{"score": N}`, `EKIP_SCORE=N`, `score=N`,
    /// or `score: N`) and records it on `Op::Admit`. Plain checks (`scored: false`) write the
    /// exact legacy `Op::Admit` record with no output and no score.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scored: bool,
}

impl Check {
    pub fn check(&self) -> Result<()> {
        match self.argv.first() {
            Some(program) if std::path::Path::new(program).is_absolute() => {}
            _ => return bad("a check's program is named by its full path"),
        }
        if self.read.iter().any(|p| !p.is_absolute()) {
            return bad("what a check may read is named by its full path");
        }
        // a wide folder is refused, as for a body: a home, a temporary folder, the root (S5P2-F4)
        for root in self.read.iter().chain(&self.project) {
            let real = std::fs::canonicalize(root).map_err(|e| Error::Bad(format!("{}: {e}", root.display())))?;
            if let Some(why) = crate::seal::wide(&real) {
                return Err(Error::Bad(format!("a check is not let read {}: {why}", root.display())));
            }
        }
        Ok(())
    }
}

/// The checks declared on this node.
pub fn checks(store: &Store) -> Result<BTreeMap<String, Check>> {
    match std::fs::read_to_string(store.state.join("checks.json")) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_checks(store: &Store, checks: &BTreeMap<String, Check>) -> Result<()> {
    // step 6c: what no habitat may reach, as the node gives it to a check at its start
    let never: Vec<PathBuf> = [store.dir.clone(), store.state.parent().unwrap_or(&store.state).to_path_buf()].into_iter().map(|p| std::fs::canonicalize(&p).unwrap_or(p)).collect();
    for (name, check) in checks {
        if !crate::agent::name_ok(name) {
            return bad(format!("\"{name}\" cannot name a check"));
        }
        check.check()?;
        // said now, not at the first claim: a root that holds the swarm's folder or the state
        for root in &check.read {
            let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            if let Some(n) = never.iter().find(|n| real.starts_with(n) || n.starts_with(&real)) {
                return bad(format!("the check \"{name}\" may not read {}: it overlaps {}, which no habitat reaches. For a project the swarm lives in, give it with --project, which keeps the swarm's folder from the check", root.display(), n.display()));
            }
        }
        if let Some(project) = &check.project {
            let real = std::fs::canonicalize(project).unwrap_or_else(|_| project.clone());
            if let Some(swarm) = never.first().filter(|n| real.starts_with(n)) {
                return bad(format!("the check \"{name}\" may not read {} as its project: it is inside the swarm's folder ({}), which no habitat reaches", project.display(), swarm.display()));
            }
            if never.iter().skip(1).any(|n| real.starts_with(n) || n.starts_with(&real)) {
                return bad(format!("the check \"{name}\" may not read {} as its project: it overlaps the state folder, which no habitat reaches", project.display()));
            }
        }
    }
    let tmp = store.state.join(format!("checks.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(checks)?)?;
    Ok(std::fs::rename(&tmp, store.state.join("checks.json"))?)
}

/// A gate, as declared: the first for its space counts.
#[derive(Clone, Debug, Serialize)]
pub struct Gate {
    pub id: String,
    pub space: String,
    pub check: String,
}

/// A claim waiting for its check.
#[derive(Clone, Debug)]
pub struct Claim {
    pub id: String,
    pub gate: String,
    pub check: String,
    /// Who wrote it: one writer's claims are checked one at a time.
    pub by: String,
}

impl Kernel {
    pub fn gates(&self) -> Result<Vec<Gate>> {
        self.tx(|| {
            let mut q = self.conn.prepare_cached("SELECT id, space, checked_by FROM gates ORDER BY seq")?;
            let rows = q.query_map([], |r| Ok(Gate { id: r.get(0)?, space: r.get(1)?, check: r.get(2)? }))?;
            let mut out: Vec<Gate> = Vec::new();
            for g in rows {
                let g = g?;
                if !out.iter().any(|o| o.space == g.space) {
                    out.push(g);
                }
            }
            Ok(out)
        })
    }

    /// Claims in gated spaces that this node has not judged, oldest first. Not the node's own
    /// events, and not what a person undid.
    pub fn claims(&self) -> Result<Vec<Claim>> {
        let gates = self.gates()?;
        self.tx(|| {
            let mut out = Vec::new();
            for g in gates {
                let mut q = self.conn.prepare_cached(
                    "SELECT e.id, e.by FROM events e WHERE e.space = ?1 AND e.by != ?2
                       AND NOT EXISTS (SELECT 1 FROM judged j WHERE j.claim = e.id AND j.by = ?2)
                       AND NOT EXISTS (SELECT 1 FROM undone u WHERE u.undid = e.id) ORDER BY e.seq",
                )?;
                let ids: Vec<(String, String)> = q.query_map([&g.space, &self.own], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                out.extend(ids.into_iter().map(|(id, by)| Claim { id, gate: g.id.clone(), check: g.check.clone(), by }));
            }
            Ok(out)
        })
    }

    /// The tags of an event that a check never sees and a model would read as words: every
    /// tag but a mention of a key (S5P2-F3).
    pub fn unchecked_tags(&self, id: &str) -> Result<Vec<String>> {
        let tags = self.strings("SELECT t.tag FROM tags t JOIN events e ON e.seq = t.seq WHERE e.id = ?1", &[id])?;
        Ok(tags.into_iter().filter(|t| !crate::lens::is_mention(t)).collect())
    }

    /// Step 6d: the bytes of a stored item: an event's body, or a blob.
    pub fn item_bytes(&self, item: &str) -> Result<Vec<u8>> {
        match self.found_any(item)? {
            Some(_) => self.claim_bytes(item),
            None => self.store.get(item)?.ok_or_else(|| Error::Bad(format!("{item} is not stored on this node"))),
        }
    }

    /// The bytes of a claim: its body, in the line or in the blob store.
    pub fn claim_bytes(&self, claim: &str) -> Result<Vec<u8>> {
        let Some(e) = self.found_any(claim)? else { return bad("the claim is not in the log") };
        match e.body {
            Body::Text(t) => Ok(t.into_bytes()),
            Body::Blob(b) => self.store.get(&b.blob)?.ok_or_else(|| Error::Bad("the claim's bytes are not on this node".into())),
        }
    }

    /// Write this node's judgement of a claim: `Ok` admits it, `Err(why)` refuses it.
    pub fn judge(&self, claim: &Claim, outcome: std::result::Result<(), String>) -> Result<()> {
        self.judge_scored(claim, outcome, None, None)
    }

    /// Step 6a: the same, keeping with a refusal what the check printed, as a blob the record
    /// names. An admitted claim keeps nothing unless judged via `judge_scored`.
    pub fn judge_with(&self, claim: &Claim, outcome: std::result::Result<(), String>, output: Option<String>) -> Result<()> {
        let output = if outcome.is_err() { output } else { None };
        self.judge_scored(claim, outcome, output, None)
    }

    /// Record a judgement, optionally keeping check output and (on admission of a scored check)
    /// a kernel-parsed numeric score. Plain admissions pass `(None, None)`, writing the exact
    /// legacy Format-3 `Op::Admit` shape with no new fields.
    pub fn judge_scored(&self, claim: &Claim, outcome: std::result::Result<(), String>, output: Option<String>, score: Option<String>) -> Result<()> {
        self.tx(|| {
            let mut refs = vec![claim.id.clone(), claim.gate.clone()];
            let op = match outcome {
                Ok(()) => {
                    let output = output.filter(|text| !text.is_empty()).map(|text| self.hold_blob(text.into_bytes()));
                    refs.extend(output.clone());
                    Op::Admit { claim: claim.id.clone(), gate: Some(claim.gate.clone()), output, score }
                }
                Err(why) => {
                    let output = output.map(|text| self.hold_blob(text.into_bytes()));
                    refs.extend(output.clone());
                    Op::Refuse { claim: claim.id.clone(), gate: claim.gate.clone(), why: why.chars().take(1000).collect(), output }
                }
            };
            self.write(&self.node, KERNEL_SPACE, None, Body::Text(serde_json::to_string(&op)?), &refs, &[], None, false)?;
            Ok(())
        })
    }

    /// Step 6a: this node's refusal of a claim, the record's id, if it refused it.
    pub fn refusal_of(&self, claim: &str) -> Result<Option<String>> {
        self.tx(|| Ok(self.conn.prepare_cached("SELECT id FROM judged WHERE claim = ?1 AND by = ?2 AND NOT admitted ORDER BY seq LIMIT 1")?.query_row([claim, &self.own], |r| r.get(0)).optional()?))
    }

    /// This node's admission of a claim, if it admitted it.
    pub fn admission_of(&self, claim: &str) -> Result<Option<Admission>> {
        self.tx(|| {
            Ok(self
                .conn
                .prepare_cached("SELECT id, output, score FROM judged WHERE claim = ?1 AND by = ?2 AND admitted ORDER BY seq LIMIT 1")?
                .query_row([claim, &self.own], |r| Ok(Admission { id: r.get(0)?, output: r.get(1)?, score: r.get(2)? }))
                .optional()?)
        })
    }

    /// The kernel-recorded numeric score of an admitted claim on this node, if any.
    pub(crate) fn admitted_score(&self, claim: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT score FROM judged WHERE claim = ?1 AND by = ?2 AND admitted AND score IS NOT NULL ORDER BY seq LIMIT 1")?
            .query_row([claim, &self.own], |r| r.get(0))
            .optional()?)
    }

    /// How this node judged a claim: admitted or not, and why not.
    pub fn judgement(&self, claim: &str) -> Result<Option<(bool, Option<String>)>> {
        self.tx(|| Ok(self.conn.prepare_cached("SELECT admitted, why FROM judged WHERE claim = ?1 AND by = ?2 ORDER BY seq LIMIT 1")?.query_row([claim, &self.own], |r| Ok((r.get(0)?, r.get(1)?))).optional()?))
    }
}

impl Session<'_> {
    /// Gate an open space with a declared check. For a person who holds root.
    pub fn gate(&self, space: &str, check: &str) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad("only a person gates a space") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("gating a space takes a root grant") };
            Ok(self.record(Some(via), &Op::Gate { space: space.to_string(), check: check.to_string() }, &[space.to_string(), root])?.id)
        })
    }
}

/// This node's admission of a claim: its record id, optional check output blob, and optional
/// kernel-parsed numeric score.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    pub id: String,
    pub output: Option<String>,
    pub score: Option<String>,
}

/// A check running for a claim.
pub struct Checking {
    pub claim: Claim,
    child: std::process::Child,
    deadline: std::time::Instant,
    folder: PathBuf,
    /// Step 6a: what it prints, when its entry keeps output or asks for a score.
    out: Option<Tail>,
    keep_output: bool,
    scored: bool,
}

/// Step 6a: the last `OUTPUT_MAX` bytes a check wrote to standard output and error, which
/// share one pipe, read by a thread of the node so that a check that prints without end fills
/// no memory and no disk.
struct Tail {
    kept: std::sync::Arc<std::sync::Mutex<(std::collections::VecDeque<u8>, u64, bool)>>,
}

impl Tail {
    fn start(reader: std::io::PipeReader) -> Tail {
        let kept = std::sync::Arc::new(std::sync::Mutex::new((std::collections::VecDeque::with_capacity(OUTPUT_MAX), 0u64, false)));
        let filling = kept.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut reader = reader;
            let mut chunk = [0u8; 8192];
            loop {
                let n = match reader.read(&mut chunk) {
                    // a read cut short by a signal is tried again
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(0) | Err(_) => 0,
                    Ok(n) => n,
                };
                let mut k = filling.lock().unwrap_or_else(|e| e.into_inner());
                if n == 0 {
                    k.2 = true;
                    return;
                }
                k.1 += n as u64;
                k.0.extend(&chunk[..n]);
                let over = k.0.len().saturating_sub(OUTPUT_MAX);
                k.0.drain(..over);
            }
        });
        Tail { kept }
    }

    /// What was kept, once the pipe is closed or after a short wait: something of the check's
    /// group that left it may hold the pipe open, and the node does not wait on it.
    fn take(&self) -> String {
        for _ in 0..50 {
            if self.kept.lock().unwrap_or_else(|e| e.into_inner()).2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let k = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let bytes: Vec<u8> = k.0.iter().copied().collect();
        shown_output(&bytes, k.1)
    }
}

/// Check that a numeric score string is finite, compact, and safe to display on a kernel line.
pub fn score_ok(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 32
        && raw.bytes().all(|b| b.is_ascii_digit() || b".+-eE".contains(&b))
        && raw.parse::<f64>().is_ok_and(f64::is_finite)
}

fn format_score(v: f64) -> Option<String> {
    if !v.is_finite() {
        return None;
    }
    let clean = if v == 0.0 { 0.0 } else { v };
    let text = format!("{clean}");
    score_ok(&text).then_some(text)
}

/// Extract an optional finite numeric score from the **last non-empty line** of a passing
/// scored check's output. Accepts either a JSON object carrying numeric `"score"`
/// (e.g. `{"score": 14.25}`) or a dedicated key-value line (`EKIP_SCORE=14.25`, `score=14.25`,
/// `score: 14.25`). Earlier lines are ignored so claim/test stdout printed before the check's
/// own final summary cannot inject a score.
pub fn parse_score(output: &str) -> Option<String> {
    let trimmed = output.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(n) = map.get("score").and_then(serde_json::Value::as_f64) {
                return format_score(n);
            }
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("ekip_score=")
        .or_else(|| lower.strip_prefix("ekip_score:"))
        .or_else(|| lower.strip_prefix("score="))
        .or_else(|| lower.strip_prefix("score:"));
    if let Some(val) = rest {
        let val = val.trim();
        if score_ok(val) {
            if let Ok(n) = val.parse::<f64>() {
                return format_score(n);
            }
        }
    }
    None
}

/// Step 6a: a check's output as the writer of a claim may read it: text, with every control
/// character but line breaks and tabs replaced, and the marks that change how text reads
/// without being seen taken out; at most `OUTPUT_MAX` bytes, the tail, saying so when it is not
/// the whole.
pub fn shown_output(tail: &[u8], total: u64) -> String {
    let clean: String = String::from_utf8_lossy(tail).chars().filter(|c| !crate::prompt::unseen(*c)).map(|c| if c.is_control() && c != '\n' && c != '\t' { '\u{fffd}' } else { c }).collect();
    let note = format!("[only the last part of {total} bytes of output is kept]\n");
    if total <= OUTPUT_MAX as u64 && clean.len() <= OUTPUT_MAX {
        return clean;
    }
    let room = OUTPUT_MAX - note.len();
    let mut start = clean.len().saturating_sub(room);
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    format!("{note}{}", &clean[start..])
}

/// Start a check on a claim, sealed, in a fresh folder under `habitats`. `never` is what no
/// habitat may reach. Refused, and nothing run, when the system cannot seal.
pub fn start(k: &Kernel, claim: Claim, check: &Check, habitats: &std::path::Path, never: Vec<PathBuf>) -> Result<Checking> {
    check.check()?;
    let folder = habitats.join(format!("gate-{}", &claim.id[..16]));
    // a fresh folder each time: what an earlier run left is not this run's input
    if crate::inside::is_folder(&folder)? {
        crate::inside::unlock(&folder).ok();
        std::fs::remove_dir_all(&folder)?;
    }
    let policy = crate::seal::Policy { read: check.read.clone(), ports: vec![], listen: false, project: check.project.clone(), never };
    let habitat = crate::seal::Sealed::new(&format!("gate-{}", &claim.id[..16]), folder.clone(), policy)?;
    debug_assert_eq!(habitat.profile(), Profile::Sealed);
    crate::inside::write(habitat.folder(), "claim", &k.claim_bytes(&claim.id)?)?;
    // a body's environment: PATH, HOME, and the habitat's own temporary folder (S5P2-F4)
    let env = crate::body::base_env(&habitat);
    let mut command = habitat.command(&check.argv, &env)?;
    command.stdin(std::process::Stdio::null());
    // step 6a: its output into one pipe the node reads, when its entry keeps output or asks for a score
    let out = if check.output || check.scored {
        let (reader, writer) = std::io::pipe()?;
        command.stdout(writer.try_clone()?).stderr(writer);
        Some(reader)
    } else {
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        None
    };
    // a session of its own: no terminal, and a process group that ends whole (S5P2-F4)
    crate::body::detached(&mut command);
    let child = command.spawn()?;
    // the node's copies of the pipe's writing end go with the command: only the check holds it
    drop(command);
    let out = out.map(Tail::start);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(check.ms.unwrap_or(CHECK_MS));
    Ok(Checking { claim, child, deadline, folder, out, keep_output: check.output, scored: check.scored })
}

impl Checking {
    /// The outcome, once there is one: `Ok` for a clean exit, `Err(why)` otherwise.
    pub fn poll(&mut self) -> Option<std::result::Result<(), String>> {
        let outcome = self.poll_inner();
        if outcome.is_some() {
            // whatever the check left running in its group ends with it. Its group id cannot
            // be another's while anything of the group is alive, and if nothing is, the signal
            // finds no group and does nothing
            #[cfg(unix)]
            // SAFETY: `kill` takes two integers and touches no memory.
            unsafe {
                libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
            }
        }
        outcome
    }

    fn poll_inner(&mut self) -> Option<std::result::Result<(), String>> {
        match self.child.try_wait() {
            Ok(Some(status)) if status.success() => Some(Ok(())),
            Ok(Some(status)) => Some(Err(match status.code() {
                Some(code) => format!("the check exited with {code}"),
                None => "the check was ended by a signal".to_string(),
            })),
            Ok(None) if std::time::Instant::now() >= self.deadline => {
                self.kill();
                Some(Err("the check ran out of time".to_string()))
            }
            Ok(None) => None,
            Err(e) => Some(Err(format!("the check could not be waited for: {e}"))),
        }
    }

    pub fn folder(&self) -> &std::path::Path {
        &self.folder
    }

    /// Step 6a: what the check printed, cleaned and bounded, once `poll` gave an outcome; none
    /// when its entry does not capture output.
    pub fn output(&self) -> Option<String> {
        self.out.as_ref().map(Tail::take)
    }

    pub fn keep_output(&self) -> bool {
        self.keep_output
    }

    pub fn is_scored(&self) -> bool {
        self.scored
    }
}

impl Checking {
    /// End the check and everything in its process group, then wait for it.
    fn kill(&mut self) {
        #[cfg(unix)]
        // SAFETY: `kill` takes two integers and touches no memory. The group is the one the
        // check leads (`detached`), named by its pid, which is still ours: it has not been
        // waited for.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Checking {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.kill();
        }
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        // Never crashes, and a score that comes out is one `score_ok` allows and a number that reads back.
        #[test]
        fn parse_score_gives_nothing_or_a_clean_number(output in "(?s).{0,200}") {
            if let Some(s) = parse_score(&output) {
                prop_assert!(score_ok(&s));
                prop_assert!(s.parse::<f64>().unwrap().is_finite());
            }
        }

        // A finite number written as a final `score=` or JSON line is read back to the same value.
        #[test]
        fn a_final_score_line_round_trips(v in -1.0e12f64..1.0e12, json: bool, noise in "[a-z0-9 \n=]{0,40}") {
            let line = if json { format!("{{\"score\": {v}}}") } else { format!("score={v}") };
            let got = parse_score(&format!("{noise}\n{line}\n\n"));
            let got: f64 = got.expect("a finite score line is read").parse().unwrap();
            if json {
                // serde_json without `float_roundtrip` may be one unit in the last place off: not a defect
                prop_assert!((got - v).abs() <= v.abs() * 1e-14);
            } else {
                prop_assert_eq!(got, if v == 0.0 { 0.0 } else { v });
            }
        }

        // Earlier lines cannot inject a score: whatever came before, the last non-empty line decides.
        #[test]
        fn earlier_lines_never_decide(v in 0.0f64..1000.0, last in "[a-z ]{1,20}") {
            prop_assume!(!last.trim().is_empty());
            prop_assert_eq!(parse_score(&format!("score={v}\n{last}")), None);
        }

        #[test]
        fn score_ok_is_bounded_and_finite(raw in "[0-9.+eE-]{0,40}") {
            if score_ok(&raw) {
                prop_assert!(raw.len() <= 32 && raw.parse::<f64>().unwrap().is_finite());
            }
        }

        // What a writer is shown is bounded, has no control character but line break and tab, and keeps the tail.
        #[test]
        fn shown_output_is_bounded_clean_and_keeps_the_tail(bytes in prop::collection::vec(any::<u8>(), 0..9000), extra in 0u64..100_000) {
            let total = bytes.len() as u64 + extra;
            let shown = shown_output(&bytes, total);
            prop_assert!(shown.len() <= OUTPUT_MAX, "{} bytes", shown.len());
            prop_assert!(shown.chars().all(|c| !c.is_control() || c == '\n' || c == '\t'));
            prop_assert!(shown.chars().all(|c| !crate::prompt::unseen(c)));
            if total > OUTPUT_MAX as u64 {
                prop_assert!(shown.starts_with("[only the last part of"));
            }
        }
    }
}
