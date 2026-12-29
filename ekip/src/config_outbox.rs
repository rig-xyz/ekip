//! Built-in live configuration adapter (`config` outbox, kind `configure=approval`).
//!
//! Lets agents (like the orchestrator) propose swarm configuration changes conversationally —
//! switching the orchestrator's harness (e.g. to `codex`, `agy`, or an installed ACP Registry
//! harness like `fable`), changing default models/efforts/caps, adding a new harness body, or
//! adjusting daily token budget / dollar ceiling. On a sealed swarm every change is held by Ring 0
//! until a person approves it (`/approve` in the TUI or `ekip answer`); on an open swarm the kind
//! is `free` (a hold binds sealed agents only): applied at once, shown, and taken back with `ekip undo`.
//! Either way it is applied live to `bodies.json`
//! (hot-reloaded on the next node tick) with an automatic backup so `ekip undo` reverts it.
//!
//! Security boundary: never widens sandbox `read` paths, `project`, `other_hosts`, or credentials.

use crate::tools;
use kernel::adapter::Outside;
use kernel::agent::{effort_ok, model_ok, name_ok, Give};
use kernel::body::{self, Spec};
use kernel::registry;
use kernel::{Kernel, What};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The outbox space name for live swarm configuration proposals.
pub const SPACE: &str = "config";
/// The action kind tag (`do:configure`) handled by `ConfigApplier`.
pub const KIND: &str = "configure";

/// Slice 3: why a request that names a habitat is refused.
pub const NAMES_HABITAT: &str = kernel::body::CONFIGURE_NAMES_HABITAT;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ConfigOp {
    /// Modify an existing body (optionally switching its harness while keeping project/read roots).
    SetBody {
        body: String,
        #[serde(default)]
        harness: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        turns: Option<u64>,
        #[serde(default)]
        tokens: Option<u64>,
        #[serde(default)]
        ms: Option<u64>,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Add a new named body from a built-in or installed ACP Registry harness. It reads what the
    /// harness needs to run, and the swarm's own folder when the bodies there do; never a folder
    /// a person gave another body.
    AddBody {
        body: String,
        harness: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        turns: Option<u64>,
        #[serde(default)]
        tokens: Option<u64>,
        #[serde(default)]
        ms: Option<u64>,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Update the swarm's daily token budget.
    SetBudget {
        tokens_per_day: u64,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Update the swarm's daily dollar ceiling (e.g. `20.0`).
    SetCeiling {
        usd_per_day: f64,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Update live node scale limits (`max_agents`, `max_running`, `max_mentions`), hot-reloaded on next tick.
    SetLimits {
        #[serde(default)]
        max_agents: Option<usize>,
        #[serde(default)]
        max_running: Option<usize>,
        #[serde(default)]
        max_mentions: Option<usize>,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Apply multiple config operations under one human approval.
    Batch {
        changes: Vec<ConfigOp>,
        #[serde(default)]
        summary: Option<String>,
    },
}

/// Produce a crisp one-line human description of a `do:configure` payload for TUI hold cards.
pub fn describe(raw: &str) -> Option<String> {
    let op: ConfigOp = serde_json::from_str(raw.trim()).ok()?;
    Some(describe_op(&op))
}

fn describe_op(op: &ConfigOp) -> String {
    match op {
        ConfigOp::SetBody { body, harness, model, effort, turns, tokens, ms, summary } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            let mut parts = Vec::new();
            if let Some(h) = harness {
                parts.push(format!("harness={h}"));
            }
            if let Some(m) = model {
                parts.push(format!("model={m}"));
            }
            if let Some(e) = effort {
                parts.push(format!("effort={e}"));
            }
            if let Some(t) = turns {
                parts.push(format!("turns={t}"));
            }
            if let Some(t) = tokens {
                parts.push(format!("tokens={t}"));
            }
            if let Some(m) = ms {
                parts.push(format!("ms={m}"));
            }
            format!("update body `{body}` ({})", if parts.is_empty() { "no changes".into() } else { parts.join(", ") })
        }
        ConfigOp::AddBody { body, harness, model, effort, summary, .. } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            let mut extra = Vec::new();
            if let Some(m) = model {
                extra.push(format!("model={m}"));
            }
            if let Some(e) = effort {
                extra.push(format!("effort={e}"));
            }
            let suffix = if extra.is_empty() { String::new() } else { format!(", {}", extra.join(", ")) };
            format!("add body `{body}` on harness `{harness}`{suffix}")
        }
        ConfigOp::SetBudget { tokens_per_day, summary } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            format!("set daily token budget to {tokens_per_day}")
        }
        ConfigOp::SetCeiling { usd_per_day, summary } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            format!("set daily spending ceiling to ${usd_per_day:.2}")
        }
        ConfigOp::SetLimits { max_agents, max_running, max_mentions, summary } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            let mut parts = Vec::new();
            if let Some(n) = max_agents {
                parts.push(format!("max_agents={n}"));
            }
            if let Some(n) = max_running {
                parts.push(format!("max_running={n}"));
            }
            if let Some(n) = max_mentions {
                parts.push(format!("max_mentions={n}"));
            }
            format!("set scale limits ({})", if parts.is_empty() { "unchanged".into() } else { parts.join(", ") })
        }
        ConfigOp::Batch { changes, summary } => {
            if let Some(s) = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            let list: Vec<String> = changes.iter().map(describe_op).collect();
            list.join("; ")
        }
    }
}

/// Build a sealed `Spec` for any built-in (`claude`, `codex`, `agy`) or installed ACP Registry
/// harness, routing through the model proxy when eligible.
pub fn build_harness_spec(harness: &str, model: Option<&str>, effort: Option<&str>) -> std::result::Result<Spec, String> {
    let machine = kernel::store::Vault::of_machine().map_err(|e| e.to_string())?;
    let kept = |name: &str| machine.load(name).ok().flatten().is_some();
    let mut spec = match harness {
        "claude" => {
            if !kept("claude") {
                return Err("claude is not logged in: run `ekip login claude` first".into());
            }
            let mut s = tools::claude(None, None).map_err(|e| e.to_string())?;
            s.model = Some(model.unwrap_or("sonnet").to_string());
            s
        }
        "codex" => {
            let main_sign_in = !kept("openai") && kept("codex");
            if !kept("openai") && !main_sign_in {
                return Err("codex is not logged in: run `ekip login codex --api-key` or `--codex-main-sign-in` first".into());
            }
            tools::codex(None, None, model, main_sign_in).map_err(|e| e.to_string())?
        }
        "agy" => {
            if !kept("gemini") {
                return Err("agy is not logged in: run `ekip login agy --api-key` first".into());
            }
            let mut s = tools::agy(None).map_err(|e| e.to_string())?;
            if let Some(m) = model {
                s.model = Some(m.to_string());
            }
            s
        }
        other => {
            let folder = tools::folder().map_err(|e| e.to_string())?;
            let installed = registry::load_installed(&folder, other).map_err(|e| e.to_string())?;
            let mut s = registry::spec_for(&installed, tools::bridge().ok());
            if let Some(m) = model {
                s.model = Some(m.to_string());
            }
            s
        }
    };
    if let Some(e) = effort {
        spec = spec.with_overrides(None, Some(e));
    }
    if spec.harness.is_some() && spec.secret_files.is_empty() {
        tools::metered(&mut spec).map_err(|e| e.to_string())?;
    }
    // slice 3: sealed in so many words, so that no later start of the node, open or not, runs
    // it open: an entry from the ACP Registry has nothing else that marks it for a sandbox
    spec.habitat = Some(body::Profile::Sealed);
    Ok(spec)
}

/// Extract extra user-supplied `--read` roots from an existing body spec (excluding node/adapter
/// internal runtime roots so switching harnesses preserves toolchain/vendor roots cleanly). For
/// that same body alone: they were given to it, and no other body gets them.
fn extra_read_roots(existing: &Spec) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in &existing.read {
        let s = p.to_string_lossy();
        if s.contains("ekip-tools") || s.contains("node_modules/@anthropic-ai") || s.contains("node_modules/@openai") || s.ends_with("/bin/node") || s.contains(".codex/packages/") {
            continue;
        }
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// A change of a request that is a record in the log.
enum Spending {
    Budget(u64),
    Ceiling(kernel::meter::Ceiling),
}

/// Outbox adapter that applies approved `do:configure` actions live to the swarm.
pub struct ConfigApplier {
    dir: PathBuf,
    person: Option<String>,
}

impl ConfigApplier {
    pub fn new(dir: &Path, person: Option<String>) -> ConfigApplier {
        ConfigApplier { dir: dir.to_path_buf(), person }
    }

    fn backup_dir(k: &Kernel) -> PathBuf {
        k.store.state.join("config-backups")
    }

    /// One step, on copies: nothing is written outside. What it asks of the log goes to `spending`.
    fn apply_one(
        k: &Kernel,
        bodies: &mut BTreeMap<String, Spec>,
        limits: &mut kernel::node::NodeLimits,
        added_bodies: &mut Vec<String>,
        spending: &mut Vec<Spending>,
        op: &ConfigOp,
    ) -> std::result::Result<(), String> {
        match op {
            ConfigOp::SetBody { body: name, harness, model, effort, turns, tokens, ms, .. } => {
                if !name_ok(name) {
                    return Err(format!("invalid body name \"{name}\""));
                }
                if let Some(m) = model {
                    if !model_ok(m) {
                        return Err("invalid model name".into());
                    }
                }
                if let Some(e) = effort {
                    if !effort_ok(e) {
                        return Err("effort must be one of: low, medium, high, max".into());
                    }
                }
                let existing = bodies.get(name).cloned().ok_or_else(|| format!("no body named \"{name}\" exists"))?;
                let mut next = if let Some(h) = harness {
                    let mut s = build_harness_spec(h, model.as_deref(), effort.as_deref())?;
                    s.project = existing.project.clone();
                    for root in extra_read_roots(&existing) {
                        if !s.read.contains(&root) {
                            s.read.push(root);
                        }
                    }
                    s.caps = existing.caps;
                    // slice 3: an entry that runs open stays open, as an open session runs it
                    // (no credential, nothing metered); any other is written sealed in so many
                    // words. Either way it keeps whether it writes.
                    if existing.is_open(body::assumed_habitat(&k.store)) {
                        s = s.opened();
                    }
                    s.writes = existing.writes;
                    s
                } else {
                    existing.with_overrides(model.as_deref(), effort.as_deref())
                };
                if let Some(t) = turns {
                    next.caps.turns = Some(*t);
                }
                if let Some(t) = tokens {
                    next.caps.tokens = Some(*t);
                }
                if let Some(m) = ms {
                    next.caps.ms = Some(*m);
                }
                next.check_on_disk().map_err(|e| e.to_string())?;
                bodies.insert(name.clone(), next);
                Ok(())
            }
            ConfigOp::AddBody { body: name, harness, model, effort, turns, tokens, ms, .. } => {
                if !name_ok(name) {
                    return Err(format!("invalid body name \"{name}\""));
                }
                // the map as this request leaves it so far: a name it added itself is taken too
                if bodies.contains_key(name) {
                    return Err(format!("a body named \"{name}\" exists already, and adding one does not replace it: use set_body to change it, or add one by another name"));
                }
                if let Some(m) = model {
                    if !model_ok(m) {
                        return Err("invalid model name".into());
                    }
                }
                if let Some(e) = effort {
                    if !effort_ok(e) {
                        return Err("effort must be one of: low, medium, high, max".into());
                    }
                }
                let mut next = build_harness_spec(harness, model.as_deref(), effort.as_deref())?;
                // The swarm's own folder is its project when an existing worker body (or the
                // orchestrator) has it as its own. Nothing else is taken from another body: the
                // request does not name the folders it was given, so its approval covers none.
                let template = bodies
                    .iter()
                    .find(|(k, _)| k.as_str() != "orchestrator")
                    .or_else(|| bodies.get_key_value("orchestrator"))
                    .map(|(_, v)| v);
                let own = k.store.dir.parent().and_then(|folder| std::fs::canonicalize(folder).ok());
                next.project = template.and_then(|tpl| tpl.project.clone()).filter(|project| Some(project) == own.as_ref());
                if let Some(t) = turns {
                    next.caps.turns = Some(*t);
                }
                if let Some(t) = tokens {
                    next.caps.tokens = Some(*t);
                }
                if let Some(m) = ms {
                    next.caps.ms = Some(*m);
                }
                next.check_on_disk().map_err(|e| e.to_string())?;
                bodies.insert(name.clone(), next);
                added_bodies.push(name.clone());
                Ok(())
            }
            ConfigOp::SetBudget { tokens_per_day, .. } => {
                if *tokens_per_day == 0 {
                    return Err("tokens_per_day must be greater than 0".into());
                }
                spending.push(Spending::Budget(*tokens_per_day));
                Ok(())
            }
            ConfigOp::SetCeiling { usd_per_day, .. } => {
                if !usd_per_day.is_finite() || *usd_per_day <= 0.0 {
                    return Err("usd_per_day must be a positive number".into());
                }
                let millionths = (usd_per_day * 1_000_000.0).round() as u64;
                let reserve = (millionths / 10).max(1);
                spending.push(Spending::Ceiling(kernel::meter::Ceiling { per_day: millionths, day_starts: 0, reserve }));
                Ok(())
            }
            ConfigOp::SetLimits { max_agents, max_running, max_mentions, .. } => {
                if let Some(n) = max_agents {
                    if !(1..=500).contains(n) {
                        return Err("max_agents must be between 1 and 500".into());
                    }
                    limits.max_agents = Some(*n);
                }
                if let Some(n) = max_running {
                    if !(1..=64).contains(n) {
                        return Err("max_running must be between 1 and 64".into());
                    }
                    limits.max_running = Some(*n);
                }
                if let Some(n) = max_mentions {
                    if !(1..=200).contains(n) {
                        return Err("max_mentions must be between 1 and 200".into());
                    }
                    limits.max_mentions = Some(*n);
                }
                Ok(())
            }
            ConfigOp::Batch { changes, .. } => {
                if changes.is_empty() {
                    return Err("batch config has no changes".into());
                }
                for c in changes {
                    Self::apply_one(k, bodies, limits, added_bodies, spending, c)?;
                }
                Ok(())
            }
        }
    }
}

const BUDGET: &str = "budget";
const CEILING: &str = "ceiling";

/// What undo needs of one change of the budget or the ceiling, in `config-backups/<act>.<what>`.
#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    /// The value before the change.
    old: serde_json::Value,
    /// The record that had set it.
    was: Option<String>,
    /// The record the change wrote. None in a file an older build kept: the value alone, which
    /// undo restores without knowing of a later change, as that build did.
    set: Option<String>,
}

impl Kept {
    /// None when the change left no such file.
    fn load(path: &Path) -> std::result::Result<Option<Kept>, String> {
        let Some(v) = backup::<serde_json::Value>(path)? else { return Ok(None) };
        if v.get("set").is_none() {
            return Ok(Some(Kept { old: v, was: None, set: None }));
        }
        serde_json::from_value(v).map(Some).map_err(|e| e.to_string())
    }

    /// Is this change the one in force, when `now` is the record that is? Only then does undoing
    /// it restore anything: a later change stays.
    fn in_force(&self, now: &Option<String>) -> bool {
        self.set.is_none() || self.set == *now
    }

    fn save(&self, bdir: &Path, act: &str, what: &str) -> std::result::Result<(), String> {
        std::fs::create_dir_all(bdir).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        kernel::inside::write(bdir, &format!("{act}.{what}"), &json).map_err(|e| e.to_string())
    }

    /// This change was undone, and `restored` is the record that wrote its old value back, if it
    /// was in force. The changes around it are told, so that undoing them in any order never
    /// brings back a value that was itself undone.
    fn taken_back(&self, bdir: &Path, act: &str, what: &str, restored: Option<String>) -> std::result::Result<(), String> {
        for entry in std::fs::read_dir(bdir).map_err(|e| e.to_string())?.flatten() {
            let file = entry.file_name().to_string_lossy().to_string();
            let Some(other) = file.strip_suffix(&format!(".{what}")).filter(|other| *other != act) else { continue };
            let Some(mut kept) = Kept::load(&entry.path())?.filter(|kept| kept.set.is_some()) else { continue };
            if restored.is_some() && kept.set == self.was {
                // the change before this one is in force again, by the record just written
                kept.set = restored.clone();
            } else if restored.is_none() && kept.was == self.set {
                // the change after this one goes back to what was there before both
                (kept.old, kept.was) = (self.old.clone(), self.was.clone());
            } else {
                continue;
            }
            kept.save(bdir, other, what)?;
        }
        let _ = kernel::inside::remove(bdir, &format!("{act}.{what}"));
        Ok(())
    }
}

/// What a request left in `bodies.json` and `limits.json`, in `config-backups/<act>.applied`, for
/// each of the two it changed. What was there before is in `<act>` and `<act>.limits`. The file
/// is there until the request is undone. An older build kept no such file.
#[derive(Default, Serialize, Deserialize)]
struct Applied {
    bodies: Option<BTreeMap<String, Spec>>,
    limits: Option<BTreeMap<String, serde_json::Value>>,
    /// The place of the request among those applied here: a later one has a higher number.
    /// 0 for one an older build applied, which is before all of them.
    #[serde(default)]
    seq: u64,
    /// The bodies and limits the request asked for, by `body_entry` and `limit_entry`, those that
    /// had the value it asked for already included.
    #[serde(default)]
    named: BTreeSet<String>,
}

const APPLIED: &str = "applied";

/// `now` with one request taken back: each entry it changed, from `was` to `applied`, is as it
/// was, and no other is touched. An entry that is neither was changed since, by a person or a
/// later request: the error is its name.
fn take_back<T: Clone + PartialEq>(now: &BTreeMap<String, T>, was: &BTreeMap<String, T>, applied: &BTreeMap<String, T>) -> std::result::Result<BTreeMap<String, T>, String> {
    let mut out = now.clone();
    for name in differ(was, applied).filter(|name| now.get(*name) != was.get(*name)) {
        if now.get(name) != applied.get(name) {
            return Err(name.clone());
        }
        match was.get(name) {
            Some(entry) => out.insert(name.clone(), entry.clone()),
            None => out.remove(name),
        };
    }
    Ok(out)
}

/// Limits by name, those that are set.
fn by_name(limits: &kernel::node::NodeLimits) -> std::result::Result<BTreeMap<String, serde_json::Value>, String> {
    serde_json::to_value(limits).and_then(serde_json::from_value).map_err(|e| e.to_string())
}

/// Why a request of an older build is not undone when what it changed is not as it was before it.
const NOT_KEPT: &str = "an older ekip applied this request and did not keep what it changed, so undoing it could take back a later change too";
/// What a person can do after an undo that failed: the undo is in the log, and there is no second.
const BY_HAND: &str = "Nothing of this request was undone, and it cannot be undone again: set a body as you want it with `ekip body`, or ask for the change you want";

fn body_entry(name: &str) -> String {
    format!("the body \"{name}\"")
}

fn limit_entry(name: &str) -> String {
    format!("the limit {name}")
}

/// Every body and limit a request asks for.
fn named(op: &ConfigOp, out: &mut BTreeSet<String>) {
    match op {
        ConfigOp::SetBody { body, .. } | ConfigOp::AddBody { body, .. } => {
            out.insert(body_entry(body));
        }
        ConfigOp::SetLimits { max_agents, max_running, max_mentions, .. } => {
            let asked = [("max_agents", max_agents), ("max_running", max_running), ("max_mentions", max_mentions)];
            out.extend(asked.iter().filter(|(_, n)| n.is_some()).map(|(name, _)| limit_entry(name)));
        }
        ConfigOp::Batch { changes, .. } => changes.iter().for_each(|c| named(c, out)),
        ConfigOp::SetBudget { .. } | ConfigOp::SetCeiling { .. } => {}
    }
}

/// The names whose value is not the same in the two maps.
fn differ<'a, T: PartialEq>(was: &'a BTreeMap<String, T>, applied: &'a BTreeMap<String, T>) -> impl Iterator<Item = &'a String> {
    was.keys().chain(applied.keys()).filter(|name| was.get(*name) != applied.get(*name))
}

impl Applied {
    fn load(bdir: &Path, act: &str) -> std::result::Result<Applied, String> {
        Ok(backup(&bdir.join(format!("{act}.{APPLIED}")))?.unwrap_or_default())
    }

    /// Those of every other request applied here and not undone.
    fn others(bdir: &Path, act: &str) -> std::result::Result<Vec<Applied>, String> {
        let mut out = Vec::new();
        if !bdir.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(bdir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let file = entry.file_name().to_string_lossy().to_string();
            if file.strip_suffix(&format!(".{APPLIED}")).is_some_and(|other| other != act) {
                out.extend(backup::<Applied>(&entry.path())?);
            }
        }
        Ok(out)
    }

    /// Requests that ask for the same body or limit are undone newest first. The values alone do
    /// not tell: after 5, 40 and 5 again, undoing the older request finds nothing to do, and
    /// undoing the newer one then brings back the 40 that was undone.
    fn is_newest(&self, bdir: &Path, act: &str) -> std::result::Result<(), String> {
        let bodies = backup::<BTreeMap<String, Spec>>(&bdir.join(act))?;
        let limits = backup::<kernel::node::NodeLimits>(&bdir.join(format!("{act}.limits")))?;
        // an older build did not keep which: any of them
        let any_body = bodies.is_some() && self.bodies.is_none();
        let any_limit = limits.is_some() && self.limits.is_none();
        let mut changed = BTreeSet::new();
        if let (Some(was), Some(applied)) = (&bodies, &self.bodies) {
            changed.extend(differ(was, applied).map(|name| body_entry(name)));
        }
        if let (Some(was), Some(applied)) = (&limits, &self.limits) {
            changed.extend(differ(&by_name(was)?, applied).map(|name| limit_entry(name)));
        }
        let taken = |entry: &String| changed.contains(entry) || (any_body && entry.starts_with("the body ")) || (any_limit && entry.starts_with("the limit "));
        for later in Self::others(bdir, act)?.iter().filter(|other| other.seq > self.seq) {
            if let Some(entry) = later.named.iter().find(|entry| taken(entry)) {
                return Err(format!("a later request that is not undone asked for {entry} too, and such requests are undone newest first. {BY_HAND}"));
            }
        }
        Ok(())
    }
}

fn changed_since(entry: &str) -> String {
    format!("{entry} was changed after this request, and undoing it would take that back too. {BY_HAND}")
}

/// The bodies `now` with the request `act` taken back. None when it changed none.
fn bodies_without(bdir: &Path, act: &str, now: BTreeMap<String, Spec>, applied: &Applied) -> std::result::Result<Option<BTreeMap<String, Spec>>, String> {
    let Some(was) = backup::<BTreeMap<String, Spec>>(&bdir.join(act))? else { return Ok(None) };
    match &applied.bodies {
        Some(applied) => take_back(&now, &was, applied).map(Some).map_err(|name| changed_since(&body_entry(&name))),
        None if now == was => Ok(Some(now)),
        None => Err(format!("{NOT_KEPT}. {BY_HAND}")),
    }
}

/// The same for the limits.
fn limits_without(bdir: &Path, act: &str, now: &kernel::node::NodeLimits, applied: &Applied) -> std::result::Result<Option<kernel::node::NodeLimits>, String> {
    let Some(was) = backup::<kernel::node::NodeLimits>(&bdir.join(format!("{act}.limits")))? else { return Ok(None) };
    match &applied.limits {
        Some(applied) => {
            let back = take_back(&by_name(now)?, &by_name(&was)?, applied).map_err(|name| changed_since(&limit_entry(&name)))?;
            serde_json::to_value(back).and_then(serde_json::from_value).map(Some).map_err(|e| e.to_string())
        }
        None if *now == was => Ok(Some(was)),
        None => Err(format!("{NOT_KEPT}. {BY_HAND}")),
    }
}

/// What a backup file holds. None when there is no such file.
fn backup<T: serde::de::DeserializeOwned>(path: &Path) -> std::result::Result<Option<T>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?).map(Some).map_err(|e| e.to_string())
}

impl Outside for ConfigApplier {
    fn apply(&mut self, act: &str, kind: &str, body: &[u8], _refs: &[kernel::adapter::Sent]) -> std::result::Result<String, String> {
        if kind != KIND {
            return Err(format!("config adapter does not handle kind \"{kind}\""));
        }
        if !kernel::event::is_hash(act) {
            return Err("invalid action id".into());
        }
        // slice 3: a request cannot open a body: it may not name a habitat at all
        if body::names_habitat(body) {
            return Err(NAMES_HABITAT.into());
        }
        let op: ConfigOp = serde_json::from_slice(body).map_err(|e| format!("invalid configure JSON: {e}"))?;
        let k = Kernel::open(&self.dir).map_err(|e| e.to_string())?;
        // An action whose "done" was lost in a crash is run again. It starts from what was there
        // before its own first run, so a body it added is not in its own way, and undo still
        // goes back past both.
        let bdir = Self::backup_dir(&k);
        let earlier = Applied::load(&bdir, act)?;
        let mut asked = BTreeSet::new();
        named(&op, &mut asked);
        let seq = match earlier.seq {
            0 => Applied::others(&bdir, act)?.iter().map(|other| other.seq).max().unwrap_or(0) + 1,
            seq => seq,
        };
        let now = body::bodies(&k.store).map_err(|e| e.to_string())?;
        let before = bodies_without(&bdir, act, now.clone(), &earlier).ok().flatten().unwrap_or(now);
        let mut after = before.clone();
        let now = kernel::node::read_limits(&k.store).map_err(|e| e.to_string())?;
        let before_limits = limits_without(&bdir, act, &now, &earlier).ok().flatten().unwrap_or(now);
        let mut after_limits = before_limits.clone();
        let mut added_bodies = Vec::new();
        let before_budget = k.budget().map_err(|e| e.to_string())?;
        let before_ceiling = k.ceiling().map_err(|e| e.to_string())?;
        let budget_was = k.budget_record().map_err(|e| e.to_string())?;
        let ceiling_was = k.ceiling_record().map_err(|e| e.to_string())?;

        // A batch applies whole or not at all: every step is worked out first, on copies, writing
        // nothing outside; only one that passes every check is applied for real.
        let mut spending = Vec::new();
        Self::apply_one(&k, &mut after, &mut after_limits, &mut added_bodies, &mut spending, &op)?;
        // nor leave a body running open that did not before, judged as on a node started open:
        // so nothing it writes runs open on a later start of the node with `--open`
        if let Some(why) = body::opens_a_body(&before, &after, body::Profile::Open) {
            return Err(why);
        }
        // The log's own checks (what a record holds, who may write it) are made by writing, so the
        // records are one call, and come before any file: one refused leaves none of them.
        if !spending.is_empty() {
            let who = self.person.as_deref().ok_or("no person key on this node to change the budget or the ceiling")?;
            let me = k.session_as(who).map_err(|e| e.to_string())?;
            k.batch(|| {
                spending.iter().try_for_each(|change| match change {
                    Spending::Budget(per_day) => me.set_budget(*per_day).map(drop),
                    Spending::Ceiling(ceiling) => me.set_ceiling(ceiling).map(drop),
                })
            })
            .map_err(|e| e.to_string())?;
        }

        // Save backups before mutating bodies.json / limits.json so `undo` can revert cleanly.
        // What it asked for is kept even when nothing changed: it stands after an earlier request.
        let limits = if after_limits != before_limits { Some(by_name(&after_limits)?) } else { None };
        let applied = Applied { bodies: (after != before).then(|| after.clone()), limits, seq, named: asked };
        if !applied.named.is_empty() {
            std::fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
            let json = serde_json::to_vec(&applied).map_err(|e| e.to_string())?;
            kernel::inside::write(&bdir, &format!("{act}.{APPLIED}"), &json).map_err(|e| e.to_string())?;
        }
        if after != before {
            let backup_json = serde_json::to_vec_pretty(&before).map_err(|e| e.to_string())?;
            kernel::inside::write(&bdir, act, &backup_json).map_err(|e| e.to_string())?;
            body::set_bodies(&k.store, &after).map_err(|e| e.to_string())?;
        }
        if after_limits != before_limits {
            let backup_json = serde_json::to_vec_pretty(&before_limits).map_err(|e| e.to_string())?;
            kernel::inside::write(&bdir, &format!("{act}.limits"), &backup_json).map_err(|e| e.to_string())?;
            kernel::node::set_limits(&k.store, &after_limits).map_err(|e| e.to_string())?;
        }

        // A budget or a ceiling is a record in the log; what undo does is write the old value
        // back. The old value is kept beside the other backups; a budget's only when there was one.
        let after_budget = k.budget_record().map_err(|e| e.to_string())?;
        if let (Some(old), Some(set)) = (before_budget, after_budget.filter(|set| Some(set) != budget_was.as_ref())) {
            Kept { old: old.into(), was: budget_was, set: Some(set) }.save(&bdir, act, BUDGET)?;
        }
        // The same for the dollar ceiling: the whole old record (amount, day start, reserve), or
        // null when there was none.
        let after_ceiling = k.ceiling_record().map_err(|e| e.to_string())?;
        if let Some(set) = after_ceiling.filter(|set| Some(set) != ceiling_was.as_ref()) {
            let old = before_ceiling.map_or(serde_json::Value::Null, |old| serde_json::json!({ "per_day": old.per_day, "day_starts": old.day_starts, "reserve": old.reserve }));
            Kept { old, was: ceiling_was, set: Some(set) }.save(&bdir, act, CEILING)?;
        }

        // Grant orchestrator spawn permission on any newly added body.
        if !added_bodies.is_empty() {
            if let Some(who) = self.person.as_deref() {
                if let (Ok(me), Ok(orch)) = (k.session_as(who), k.store.load_agent_key("orchestrator")) {
                    let give = Give { what: What::Spawn, space: None, pass: false, bodies: Some(added_bodies), scripts: false };
                    let _ = me.give_with(&orch.id(), &give);
                }
            }
        }

        // the record of what was done is the action's id: fixed in size and shape, so the
        // "done" is never refused for what an agent wrote in a summary
        Ok(act.to_string())
    }

    fn revert(&mut self, act: &str, _kind: &str, _outside: Option<&str>) -> std::result::Result<(), String> {
        if !kernel::event::is_hash(act) {
            return Err("invalid action id".into());
        }
        let k = Kernel::open(&self.dir).map_err(|e| e.to_string())?;
        let bdir = Self::backup_dir(&k);
        let lim_name = format!("{act}.limits");
        // As a batch is applied, so it is undone, whole or not at all: read and check all of it
        // first, and write nothing until every step is known to pass.
        let applied_name = format!("{act}.{APPLIED}");
        let applied = Applied::load(&bdir, act)?;
        applied.is_newest(&bdir, act)?;
        let bodies = bodies_without(&bdir, act, body::bodies(&k.store).map_err(|e| e.to_string())?, &applied)?;
        let limits = limits_without(&bdir, act, &kernel::node::read_limits(&k.store).map_err(|e| e.to_string())?, &applied)?;
        let budget_now = k.budget_record().map_err(|e| e.to_string())?;
        let ceiling_now = k.ceiling_record().map_err(|e| e.to_string())?;
        let budget = Kept::load(&bdir.join(format!("{act}.{BUDGET}")))?;
        let ceiling = Kept::load(&bdir.join(format!("{act}.{CEILING}")))?;
        let old_budget = match budget.as_ref().filter(|kept| kept.in_force(&budget_now)) {
            Some(kept) => Some(kept.old.as_u64().ok_or("a backed-up budget that is not a number")?),
            None => None,
        };
        // the outer option: is it restored at all; the inner: to a ceiling, or to none
        let old_ceiling = match ceiling.as_ref().filter(|kept| kept.in_force(&ceiling_now)) {
            Some(kept) if kept.old.is_null() => {
                k.can_lift_ceiling().map_err(|e| format!("{e}. Nothing of this change was undone"))?;
                Some(None)
            }
            Some(kept) => {
                let field = |n: &str| kept.old[n].as_u64().ok_or("a backed-up ceiling that is not a number");
                Some(Some(kernel::meter::Ceiling { per_day: field("per_day")?, day_starts: field("day_starts")?, reserve: field("reserve")? }))
            }
            None => None,
        };
        let me = if old_budget.is_some() || old_ceiling.is_some() {
            let who = self.person.as_deref().ok_or("no person key on this node to restore the budget or the ceiling")?;
            let me = k.session_as(who).map_err(|e| e.to_string())?;
            if !k.is_root_person(&me.id()).map_err(|e| e.to_string())? {
                return Err(format!("{who} holds no root grant, which restoring the budget or the ceiling takes"));
            }
            Some(me)
        } else {
            None
        };

        if let Some(prev) = bodies {
            body::set_bodies(&k.store, &prev).map_err(|e| e.to_string())?;
            let _ = kernel::inside::remove(&bdir, act);
        }
        if let Some(prev) = limits {
            kernel::node::set_limits(&k.store, &prev).map_err(|e| e.to_string())?;
            let _ = kernel::inside::remove(&bdir, &lim_name);
        }
        let _ = kernel::inside::remove(&bdir, &applied_name);
        if let Some(kept) = budget {
            let restored = match (&me, old_budget) {
                (Some(me), Some(prev)) => Some(me.set_budget(prev).map_err(|e| e.to_string())?.id),
                _ => None,
            };
            kept.taken_back(&bdir, act, BUDGET, restored)?;
        }
        if let Some(kept) = ceiling {
            let restored = match (&me, old_ceiling) {
                (Some(me), Some(Some(prev))) => Some(me.set_ceiling(&prev).map_err(|e| e.to_string())?.id),
                (Some(me), Some(None)) => Some(me.lift_ceiling().map_err(|e| e.to_string())?.id),
                _ => None,
            };
            kept.taken_back(&bdir, act, CEILING, restored)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "config_outbox_repro.rs"]
mod repro;

#[cfg(test)]
#[path = "config_outbox_undo.rs"]
mod undo_order;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_that_names_a_habitat_is_refused_when_applied() {
        let mut applier = ConfigApplier::new(Path::new("/nonexistent"), None);
        let act = "0".repeat(64);
        for request in [r#"{"op":"set_body","body":"x","habitat":"open"}"#, r#"{"op":"batch","changes":[{"op":"set_limits","max_running":2},{"op":"set_body","body":"x","habitat":"open"}]}"#] {
            let said = applier.apply(&act, KIND, request.as_bytes(), &[]).unwrap_err();
            assert!(said.contains("cannot name a habitat"), "{said}");
        }
    }
}
