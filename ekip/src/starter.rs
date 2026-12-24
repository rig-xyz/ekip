//! Declarative starter folders for `ekip up --starter <dir>` (0.2.1).
//!
//! A starter folder holds a `starter.json` manifest plus local markdown seeds and script files.
//! It declares spaces, reference/script items, folder watches, budget, scale limits, and standing
//! agents—applied on fresh start and reconciled additively on resume without changing the on-disk
//! log format.
//!
//! Safety boundaries:
//! - Cannot weaken habitats, add credentials, or register host check binaries.
//! - Cannot set zero budget/limits, and can only *lower* budget/limits relative to the default
//!   or the person's own CLI flags (raising is always the person's explicit action).
//! - On resume, never overwrites the person's current budget or `limits.json`.
//! - Matches standing agents strictly by local agent key name (never by agent-chosen label),
//!   reports person-removed agents distinctly from kept ones, and warns loudly when a live agent's
//!   script or seed changed in the folder since it was spawned.

use crate::{config_outbox, prompt, tokens, NAME, UP_BUDGET, WORK_SPACE};
use kernel::agent::Give;
use kernel::body;
use kernel::node::{self, NodeLimits};
use kernel::{Body, Cursor, Error, Filter, Item, Kernel, Op, Result, Rule, What};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const MANIFEST_MAX: usize = 1 << 20;
const ITEM_MAX: usize = 1 << 20;

fn default_open() -> String {
    "open".to_string()
}

fn default_work() -> String {
    WORK_SPACE.to_string()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: Option<String>,
    pub description: Option<String>,
    /// Daily token budget, e.g. `"30M/day"` (must be > 0 and <= default `UP_BUDGET`).
    pub budget: Option<String>,
    pub limits: Option<LimitsSpec>,
    /// Whether to start the built-in tidy agent (default `true`; `--no-tidy` overrides to `false`).
    pub tidy: Option<bool>,
    pub orchestrator: Option<OrchestratorSpec>,
    #[serde(default)]
    pub spaces: Vec<SpaceSpec>,
    #[serde(default)]
    pub items: Vec<ItemSpec>,
    #[serde(default)]
    pub watches: Vec<WatchSpec>,
    #[serde(default)]
    pub agents: Vec<AgentSpec>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsSpec {
    pub max_agents: Option<usize>,
    pub max_running: Option<usize>,
    pub max_mentions: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorSpec {
    /// Relative path inside the starter folder for the orchestrator seed markdown.
    pub seed: Option<String>,
    /// Declared spaces granted passable read+write to the orchestrator (default: all declared spaces).
    pub spaces: Option<Vec<String>>,
    /// Maximum sub-spaces the orchestrator may create (default: 16).
    pub create_spaces: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceSpec {
    pub name: String,
    #[serde(default = "default_open")]
    pub rule: String,
    /// Required iff `rule == "gated"`. Names a check declared on this node with `ekip check`.
    pub check: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemSpec {
    #[serde(default = "default_work")]
    pub space: String,
    /// Relative path inside the starter folder.
    pub file: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WatchSpec {
    /// Relative path inside the project folder (e.g. `"."` or `"src"`). This, or a script.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// A script of this folder, run every `every_ms` in the project folder, unsealed, with the id
    /// of `space` as its one argument. What it prints is posted there, tagged `cmd`, when it changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub every_ms: Option<u64>,
    pub space: String,
}

impl WatchSpec {
    /// The folder or the script, as a person reads it.
    pub fn what(&self) -> &str {
        self.folder.as_deref().or(self.script.as_ref().map(|s| s.item_file.as_str())).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSpec {
    /// Must match one of `items[].file` so the script is emitted into the log first.
    pub item_file: String,
    /// Interpreter name declared on this node (e.g. `"python"`).
    pub interpreter: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    pub name: String,
    pub label: Option<String>,
    pub body: Option<String>,
    pub script: Option<ScriptSpec>,
    /// Relative path inside the starter folder for a markdown/text seed.
    pub seed: Option<String>,
    /// Structured JSON seed (mutually exclusive with `seed`). Placeholders in string values are expanded.
    pub seed_json: Option<serde_json::Value>,
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub write: Vec<String>,
    #[serde(default)]
    pub pass: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `false`: it only reads the project, and gets no worktree and no branch of its own.
    pub writes: Option<bool>,
    /// It may start helpers on the worker bodies and make spaces for them, and pass on its grants.
    #[serde(default)]
    pub lead: bool,
    /// What it waits for, the first time and every time: without it, it runs once as soon as it is made.
    pub wakes_on: Option<WakesOn>,
}

/// A standing subscription: any event in this space that carries all of these tags.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakesOn {
    pub space: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Effective upper bounds from the node defaults / person's CLI flags that a starter folder may
/// only lower (never silently raise).
#[derive(Clone, Copy, Debug)]
pub struct CeilingCaps {
    pub max_agents: usize,
    pub max_running: usize,
    pub max_mentions: usize,
}

/// A standing agent's seed as declared, before placeholders are expanded.
#[derive(Clone, Debug)]
pub enum RawSeed {
    /// Text read from a seed file: placeholders are replaced in the text.
    Text(String),
    /// A `seed_json` value: placeholders are replaced inside each string value, and the value is
    /// serialized afterwards, so whatever a placeholder expands to stays valid JSON.
    Json(serde_json::Value),
}

impl RawSeed {
    /// The same seed with `change` made to its text, or to each string value inside it.
    pub fn map(&self, change: impl Fn(&str) -> String) -> RawSeed {
        fn walk(v: &mut serde_json::Value, change: &dyn Fn(&str) -> String) {
            match v {
                serde_json::Value::String(s) => *s = change(s),
                serde_json::Value::Array(xs) => xs.iter_mut().for_each(|x| walk(x, change)),
                serde_json::Value::Object(m) => m.values_mut().for_each(|x| walk(x, change)),
                _ => {}
            }
        }
        match self {
            RawSeed::Text(t) => RawSeed::Text(change(t)),
            RawSeed::Json(v) => {
                let mut v = v.clone();
                walk(&mut v, &change);
                RawSeed::Json(v)
            }
        }
    }

    /// Expand placeholders with `expand` and return the seed text an agent is given.
    pub fn expand(&self, expand: impl Fn(&str) -> String) -> String {
        match self.map(expand) {
            RawSeed::Text(t) => t,
            RawSeed::Json(v) => serde_json::to_string(&v).expect("a JSON value always serializes"),
        }
    }
}

/// Validated, pre-read starter folder ready to apply on fresh start or resume.
pub struct LoadedStarter {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub budget_tokens: Option<u64>,
    pub orchestrator_seed: Option<String>,
    pub item_contents: HashMap<String, String>,
    pub agent_seeds: HashMap<String, RawSeed>,
    pub watch_folders: Vec<(PathBuf, String)>,
}

#[derive(Default, Debug)]
pub struct ApplyReport {
    pub is_resume: bool,
    pub spaces_created: Vec<String>,
    pub spaces_kept: Vec<String>,
    pub items_emitted: Vec<String>,
    pub items_kept: Vec<String>,
    pub watches_added: Vec<String>,
    pub watches_kept: Vec<String>,
    pub agents_spawned: Vec<String>,
    pub agents_kept: Vec<String>,
    pub agents_removed: Vec<String>,
    /// `(agent_name, "script" | "seed")` for live agents whose folder file changed on resume.
    pub agents_stale: Vec<(String, &'static str)>,
    pub budget_applied: Option<u64>,
    pub budget_note: Option<String>,
    pub limits_applied: Option<NodeLimits>,
    pub limits_note: Option<String>,
    pub missing_checks: Vec<(String, String)>,
    /// The names of the keys the watches it added write with.
    pub watch_keys: Vec<String>,
    /// Files outside the log that it changed, each with what was in it before.
    pub files_were: Vec<(PathBuf, Option<Vec<u8>>)>,
    /// The names of the keys that were there before.
    pub keys_were: HashSet<String>,
}

fn bad(msg: impl Into<String>) -> Error {
    Error::Bad(msg.into())
}

/// Read a UTF-8 file strictly inside `root`, refusing absolute paths, `..` escapes, and symlinks
/// resolving outside `root`.
fn safe_read_inside(root: &Path, rel: &str, max_bytes: usize) -> Result<String> {
    if rel.trim().is_empty() {
        return Err(bad("starter file path cannot be empty"));
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(bad(format!("starter file \"{rel}\" must be a relative path inside the starter folder")));
    }
    let joined = root.join(rel_path);
    let canon = std::fs::canonicalize(&joined).map_err(|e| bad(format!("{}: {e}", joined.display())))?;
    if !canon.starts_with(root) {
        return Err(bad(format!("starter file \"{rel}\" escapes the starter folder")));
    }
    let meta = std::fs::metadata(&canon)?;
    if !meta.is_file() {
        return Err(bad(format!("starter file \"{rel}\" is not a regular file")));
    }
    if meta.len() as usize > max_bytes {
        return Err(bad(format!("starter file \"{rel}\" is {} bytes, over the {max_bytes}-byte limit", meta.len())));
    }
    std::fs::read_to_string(&canon).map_err(|e| bad(format!("starter file \"{rel}\": {e}")))
}

fn label_ok(label: &str) -> bool {
    (1..=32).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Read the immutable `seed` stored on a live agent's `Op::Agent` log record, if available.
pub fn stored_agent_seed(me: &kernel::Session<'_>, agent_id: &str) -> Option<String> {
    let Item::Event(found) = me.fetch(agent_id).ok()? else { return None };
    let Body::Text(raw) = found.event.body else { return None };
    let Op::Agent { seed, .. } = serde_json::from_str(&raw).ok()? else { return None };
    Some(seed)
}

/// The placeholder values a fresh `ekip up --starter <dir>` filled seeds with, in the order they
/// were replaced (a value may hold a later placeholder, such as `{work}`). The start keeps them in
/// `<state>/starter-fill.json`, and a resume fills seeds with the same values, so that an unchanged
/// folder reads as unchanged and an agent added on resume gets every documented placeholder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill(Vec<(String, String)>);

const FILL_FILE: &str = "starter-fill.json";

impl Fill {
    pub fn new(pairs: Vec<(&str, String)>) -> Self {
        Self(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn apply(&self, raw: &str) -> String {
        self.0.iter().fold(raw.to_string(), |text, (from, to)| text.replace(from.as_str(), to))
    }

    /// The placeholders put back where their values are: the ids, paths and texts that are this
    /// swarm's own. A bare word, such as `main`, may be the page's and is left.
    pub fn unapply(&self, filled: &str) -> String {
        let mut values: Vec<(String, &String)> = self.0.iter().enumerate().map(|(at, (from, to))| (Fill(self.0[at + 1..].to_vec()).apply(to), from)).collect();
        values.retain(|(value, _)| value.len() >= 64 || value.contains(['/', ' ']));
        values.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        values.iter().fold(filled.to_string(), |text, (value, from)| text.replace(value.as_str(), from))
    }

    pub fn save(&self, store: &kernel::store::Store) -> Result<()> {
        std::fs::create_dir_all(&store.state)?;
        let tmp = store.state.join(format!("{FILL_FILE}.tmp{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(|e| bad(e.to_string()))?)?;
        Ok(std::fs::rename(&tmp, store.state.join(FILL_FILE))?)
    }

    /// None: the swarm was started by a build that kept no fill.
    pub fn load(store: &kernel::store::Store) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(store.state.join(FILL_FILE)).ok()?).ok()
    }
}

impl LimitsSpec {
    pub fn says(&self) -> String {
        fmt_limits(&NodeLimits { max_agents: self.max_agents, max_running: self.max_running, max_mentions: self.max_mentions })
    }
}

fn fmt_limits(lim: &NodeLimits) -> String {
    let mut parts = Vec::new();
    if let Some(v) = lim.max_agents {
        parts.push(format!("max_agents={v}"));
    }
    if let Some(v) = lim.max_running {
        parts.push(format!("max_running={v}"));
    }
    if let Some(v) = lim.max_mentions {
        parts.push(format!("max_mentions={v}"));
    }
    parts.join(", ")
}

impl LoadedStarter {
    /// Load and fully validate `<dir>/starter.json` and every file it references before any swarm
    /// state is created or modified.
    pub fn load(dir: &Path, project: &Path) -> Result<Self> {
        let root = std::fs::canonicalize(dir).map_err(|e| bad(format!("{}: {e}", dir.display())))?;
        if !root.is_dir() {
            return Err(bad(format!("{} is not a folder", root.display())));
        }
        let manifest_path = root.join("starter.json");
        let raw = std::fs::read(&manifest_path).map_err(|e| bad(format!("{}: {e}", manifest_path.display())))?;
        if raw.len() > MANIFEST_MAX {
            return Err(bad(format!("{} is too large", manifest_path.display())));
        }
        let manifest: Manifest = serde_json::from_slice(&raw).map_err(|e| bad(format!("{}: {e}", manifest_path.display())))?;
        Self::check(root, manifest, project)
    }

    /// The same checks for a manifest at hand, whose files are in the folder `root`.
    pub fn check(root: PathBuf, manifest: Manifest, project: &Path) -> Result<Self> {
        let budget_tokens = manifest.budget.as_deref().map(tokens).transpose()?;
        if let Some(b) = budget_tokens {
            if b == 0 {
                return Err(bad("starter budget must be greater than zero"));
            }
            if b > UP_BUDGET {
                return Err(bad(format!(
                    "starter folder asks for a budget of {b} tokens/day, above the default {UP_BUDGET}/day: a starter folder may only lower the budget — raise it yourself with `{NAME} budget <amount>/day`"
                )));
            }
        }
        if let Some(lim) = &manifest.limits {
            if lim.max_agents == Some(0) {
                return Err(bad("starter limits.max_agents must be at least 1"));
            }
            if lim.max_running == Some(0) {
                return Err(bad("starter limits.max_running must be at least 1"));
            }
            if lim.max_mentions == Some(0) {
                return Err(bad("starter limits.max_mentions must be at least 1"));
            }
        }

        // Validate spaces and build the known space-name set.
        let mut known_spaces: HashSet<String> = HashSet::from([
            prompt::FIRST_SPACE.to_string(),
            WORK_SPACE.to_string(),
            config_outbox::SPACE.to_string(),
        ]);
        for sp in &manifest.spaces {
            if sp.name.trim().is_empty() || sp.name == kernel::KERNEL_SPACE {
                return Err(bad(format!("invalid starter space name \"{}\"", sp.name)));
            }
            if known_spaces.contains(&sp.name) {
                return Err(bad(format!("starter space \"{}\" is built-in or declared twice", sp.name)));
            }
            match sp.rule.as_str() {
                "open" | "private" => {
                    if sp.check.is_some() {
                        return Err(bad(format!("starter space \"{}\" names a check, which only applies to rule \"gated\"", sp.name)));
                    }
                }
                "gated" => {
                    if sp.check.as_deref().is_none_or(|c| c.trim().is_empty()) {
                        return Err(bad(format!("gated starter space \"{}\" must name a `check`", sp.name)));
                    }
                }
                other => return Err(bad(format!("starter space \"{}\" has unknown rule \"{other}\" (expected open, private, or gated)", sp.name))),
            }
            known_spaces.insert(sp.name.clone());
        }

        // Orchestrator seed + space list.
        let orchestrator_seed = match manifest.orchestrator.as_ref().and_then(|o| o.seed.as_deref()) {
            Some(rel) => Some(safe_read_inside(&root, rel, kernel::kernel::INLINE_MAX)?),
            None => {
                let default_path = root.join("orchestrator.md");
                if default_path.is_file() {
                    Some(safe_read_inside(&root, "orchestrator.md", kernel::kernel::INLINE_MAX)?)
                } else {
                    None
                }
            }
        };
        if let Some(orch) = &manifest.orchestrator {
            if let Some(spaces) = &orch.spaces {
                for s in spaces {
                    if !known_spaces.contains(s) {
                        return Err(bad(format!("orchestrator references unknown space \"{s}\"")));
                    }
                }
            }
        }

        // Validate and read items.
        let mut item_contents = HashMap::new();
        for item in &manifest.items {
            if !known_spaces.contains(&item.space) {
                return Err(bad(format!("starter item \"{}\" targets unknown space \"{}\"", item.file, item.space)));
            }
            if item_contents.contains_key(&item.file) {
                return Err(bad(format!("starter item \"{}\" is listed twice", item.file)));
            }
            // An item is emitted as the person. In an outbox space (`config` is one), a
            // person's event tagged `do:<kind>` is an action and is its own answer, so a
            // starter folder could raise the budget or the limits it may only lower.
            if let Some(tag) = item.tags.iter().find(|t| t.starts_with(kernel::holds::DO)) {
                return Err(bad(format!(
                    "starter item \"{}\" carries the action tag \"{tag}\": a starter folder may not ask for actions (tags starting with \"{}\")",
                    item.file,
                    kernel::holds::DO
                )));
            }
            let content = safe_read_inside(&root, &item.file, ITEM_MAX)?;
            item_contents.insert(item.file.clone(), content);
        }

        // Validate folder watches strictly within `project`.
        let canon_project = std::fs::canonicalize(project).map_err(|e| bad(format!("{}: {e}", project.display())))?;
        let mut watch_folders = Vec::new();
        let mut seen_watches = HashSet::new();
        for w in &manifest.watches {
            if !known_spaces.contains(&w.space) {
                return Err(bad(format!("starter watch \"{}\" targets unknown space \"{}\"", w.what(), w.space)));
            }
            let folder = match (&w.folder, &w.script) {
                (Some(folder), None) if w.every_ms.is_none() => folder,
                (None, Some(sc)) if !item_contents.contains_key(&sc.item_file) => {
                    return Err(bad(format!("starter watch runs the script \"{}\", which is not in `items`", sc.item_file)));
                }
                (None, Some(_)) if w.every_ms.is_none_or(|ms| ms >= kernel::watch::CMD_EVERY_MIN_MS) => continue,
                _ => return Err(bad("a starter watch has a `folder`, or a `script` with, if you want, an `every_ms` of 1000 or more")),
            };
            let wp = Path::new(folder);
            if wp.is_absolute() {
                return Err(bad(format!("starter watch folder \"{folder}\" must be relative to the project folder")));
            }
            let joined = canon_project.join(wp);
            let canon = std::fs::canonicalize(&joined).map_err(|e| bad(format!("starter watch \"{folder}\": {e}")))?;
            if !canon.starts_with(&canon_project) {
                return Err(bad(format!("starter watch folder \"{folder}\" escapes the project folder")));
            }
            if !canon.is_dir() {
                return Err(bad(format!("starter watch \"{folder}\" is not a folder")));
            }
            let own_dir = canon_project.join(format!(".{NAME}"));
            let git_dir = canon_project.join(".git");
            if canon.starts_with(&own_dir) || canon.starts_with(&git_dir) {
                return Err(bad(format!("starter watch \"{folder}\" cannot watch .{NAME} or .git")));
            }
            if !seen_watches.insert((canon.clone(), w.space.clone())) {
                return Err(bad(format!("starter watch \"{folder}\" into \"{}\" is listed twice", w.space)));
            }
            watch_folders.push((canon, w.space.clone()));
        }

        // Validate standing agents.
        let reserved = ["orchestrator", "gardener", "tidy-watch"];
        let mut seen_agents = HashSet::new();
        let mut agent_seeds = HashMap::new();
        for a in &manifest.agents {
            if !kernel::agent::name_ok(&a.name) {
                return Err(bad(format!("invalid starter agent name \"{}\"", a.name)));
            }
            if reserved.contains(&a.name.as_str()) {
                return Err(bad(format!("starter agent name \"{}\" is reserved", a.name)));
            }
            if !seen_agents.insert(a.name.clone()) {
                return Err(bad(format!("starter agent \"{}\" is declared twice", a.name)));
            }
            let label = a.label.as_deref().unwrap_or(&a.name);
            if !label_ok(label) {
                return Err(bad(format!("starter agent \"{}\" has invalid label \"{label}\" (1..=32 lowercase letters, digits, or '-')", a.name)));
            }
            match (&a.body, &a.script) {
                (Some(_), Some(_)) => return Err(bad(format!("starter agent \"{}\" cannot set both `body` and `script`", a.name))),
                (None, None) => return Err(bad(format!("starter agent \"{}\" must set either `body` or `script`", a.name))),
                (None, Some(sc)) => {
                    if !item_contents.contains_key(&sc.item_file) {
                        return Err(bad(format!("starter script agent \"{}\" references item_file \"{}\" which is not in `items`", a.name, sc.item_file)));
                    }
                    if a.model.is_some() || a.effort.is_some() {
                        return Err(bad(format!("starter script agent \"{}\" cannot set `model` or `effort`", a.name)));
                    }
                }
                (Some(_), None) => {}
            }
            let raw_seed = match (&a.seed, &a.seed_json) {
                (Some(_), Some(_)) => return Err(bad(format!("starter agent \"{}\" cannot set both `seed` and `seed_json`", a.name))),
                (None, None) => return Err(bad(format!("starter agent \"{}\" must set `seed` or `seed_json`", a.name))),
                (Some(rel), None) => RawSeed::Text(safe_read_inside(&root, rel, kernel::kernel::INLINE_MAX)?),
                (None, Some(val)) => RawSeed::Json(val.clone()),
            };
            for s in a.read.iter().chain(&a.write).chain(a.wakes_on.as_ref().map(|w| &w.space)) {
                if !known_spaces.contains(s) {
                    return Err(bad(format!("starter agent \"{}\" references unknown space \"{s}\"", a.name)));
                }
            }
            agent_seeds.insert(a.name.clone(), raw_seed);
        }

        Ok(Self {
            root,
            manifest,
            budget_tokens,
            orchestrator_seed,
            item_contents,
            agent_seeds,
            watch_folders,
        })
    }

    /// Enforce that declared `limits` do not exceed the node's defaults or the person's CLI flags.
    pub fn check_limits_against(&self, caps: CeilingCaps) -> Result<()> {
        let Some(lim) = &self.manifest.limits else { return Ok(()) };
        if let Some(v) = lim.max_agents.filter(|&v| v > caps.max_agents) {
            return Err(bad(format!(
                "starter folder asks for limits.max_agents={v}, above this node's cap of {}: a starter folder may only lower limits — pass `--max-agents {v}` yourself to raise it",
                caps.max_agents
            )));
        }
        if let Some(v) = lim.max_running.filter(|&v| v > caps.max_running) {
            return Err(bad(format!(
                "starter folder asks for limits.max_running={v}, above this node's cap of {}: a starter folder may only lower limits — pass `--max-sessions {v}` yourself to raise it",
                caps.max_running
            )));
        }
        if let Some(v) = lim.max_mentions.filter(|&v| v > caps.max_mentions) {
            return Err(bad(format!(
                "starter folder asks for limits.max_mentions={v}, above this node's cap of {}: a starter folder may only lower limits — pass `--max-mentions {v}` yourself to raise it",
                caps.max_mentions
            )));
        }
        Ok(())
    }

    pub fn effective_tidy(&self, cli_no_tidy: bool) -> bool {
        if cli_no_tidy {
            false
        } else {
            self.manifest.tidy.unwrap_or(true)
        }
    }

    pub fn orchestrator_extra_spaces(&self) -> Vec<String> {
        match self.manifest.orchestrator.as_ref().and_then(|o| o.spaces.as_ref()) {
            Some(list) => list.clone(),
            None => self.manifest.spaces.iter().map(|s| s.name.clone()).collect(),
        }
    }

    pub fn orchestrator_create_spaces(&self) -> u64 {
        self.manifest.orchestrator.as_ref().and_then(|o| o.create_spaces).unwrap_or(16)
    }

    /// Expand `{space_id:<name>}` and `{item_id:<file>}` placeholders inside `text`.
    pub fn expand_ids(text: &str, spaces: &BTreeMap<String, String>, items: &BTreeMap<String, String>) -> String {
        let mut out = text.to_string();
        for (name, id) in spaces {
            out = out.replace(&format!("{{space_id:{name}}}"), id);
        }
        for (file, id) in items {
            out = out.replace(&format!("{{item_id:{file}}}"), id);
        }
        out
    }

    /// Pre-check every standing agent's body/interpreter availability before mutating the swarm.
    pub fn check_bodies_and_interpreters(&self, bodies: &[String], interpreters: &[String]) -> Result<()> {
        self.check_watch_interpreters(|name| interpreters.iter().any(|i| i == name))?;
        for a in &self.manifest.agents {
            if let Some(sc) = &a.script {
                if !interpreters.iter().any(|i| i == &sc.interpreter) {
                    return Err(bad(format!(
                        "starter script agent \"{}\" requires interpreter \"{}\", which is not available on this node",
                        a.name, sc.interpreter
                    )));
                }
            } else if let Some(b) = &a.body {
                if !bodies.iter().any(|x| x == b) {
                    return Err(bad(format!(
                        "starter agent \"{}\" names body \"{b}\", which is not ready on this node (available: {})",
                        a.name,
                        bodies.join(", ")
                    )));
                }
            }
        }
        Ok(())
    }

    fn check_watch_interpreters(&self, there: impl Fn(&str) -> bool) -> Result<()> {
        match self.manifest.watches.iter().filter_map(|w| w.script.as_ref()).find(|sc| !there(&sc.interpreter)) {
            Some(sc) => Err(bad(format!("the watched script \"{}\" runs on \"{}\", an interpreter this node does not have: `{NAME} interpreter {} /full/path/to/it` declares it", sc.item_file, sc.interpreter, sc.interpreter))),
            None => Ok(()),
        }
    }

    /// Pre-check every folder to watch, for the swarm in `swarm` whose node keeps its state in `state`.
    pub fn check_watch_folders(&self, swarm: &Path, state: &Path) -> Result<()> {
        self.watch_folders.iter().try_for_each(|(folder, _)| kernel::watch::may_add(folder, swarm, state).map(drop))
    }

    /// Pre-check every standing agent's expanded seed size before writing anything to the log.
    pub fn check_seed_sizes(&self, base_expand: impl Fn(&str) -> String) -> Result<()> {
        let dummy = "0".repeat(64);
        let dummy_spaces: BTreeMap<String, String> = self
            .manifest
            .spaces
            .iter()
            .map(|s| (s.name.clone(), dummy.clone()))
            .chain([
                (prompt::FIRST_SPACE.to_string(), dummy.clone()),
                (WORK_SPACE.to_string(), dummy.clone()),
                (config_outbox::SPACE.to_string(), dummy.clone()),
            ])
            .collect();
        let dummy_items: BTreeMap<String, String> = self.manifest.items.iter().map(|i| (i.file.clone(), dummy.clone())).collect();
        for a in &self.manifest.agents {
            let raw = &self.agent_seeds[&a.name];
            let expanded = raw.expand(|t| Self::expand_ids(&base_expand(t), &dummy_spaces, &dummy_items));
            if expanded.len() > kernel::kernel::INLINE_MAX {
                return Err(bad(format!(
                    "starter agent \"{}\"'s seed is {} bytes, and a seed is at most {}",
                    a.name,
                    expanded.len(),
                    kernel::kernel::INLINE_MAX
                )));
            }
        }
        Ok(())
    }

    /// Before resuming on an existing swarm: every built-in space (`main`, `work`, `config`) the
    /// starter's items, watches or agents name must already exist there, since a resume never
    /// creates built-in spaces. Checked before anything is changed.
    pub fn check_builtins_present(&self, present: &BTreeMap<String, String>) -> Result<()> {
        let declared: HashSet<&str> = self.manifest.spaces.iter().map(|s| s.name.as_str()).collect();
        let refs = self
            .manifest
            .items
            .iter()
            .map(|i| &i.space)
            .chain(self.manifest.watches.iter().map(|w| &w.space))
            .chain(self.manifest.agents.iter().flat_map(|a| a.read.iter().chain(&a.write).chain(a.wakes_on.as_ref().map(|w| &w.space))));
        for s in refs {
            if !declared.contains(s.as_str()) && !present.contains_key(s) {
                return Err(bad(format!(
                    "starter folder uses the built-in space \"{s}\", which this swarm does not have: nothing was changed"
                )));
            }
        }
        Ok(())
    }

    /// Step 1 of idempotent reconciliation: ensure all declared spaces exist (and gated spaces are
    /// gated) and all declared items are emitted (reusing identical existing items on resume).
    pub fn apply_spaces_and_items(
        &self,
        k: &Kernel,
        person: &str,
        space_ids: &mut BTreeMap<String, String>,
        report: &mut ApplyReport,
    ) -> Result<BTreeMap<String, String>> {
        let me = k.session_as(person)?;
        let existing_gates: HashSet<String> = k.gates()?.into_iter().map(|g| g.space).collect();
        let declared_checks = kernel::gate::checks(&k.store)?;

        for sp in &self.manifest.spaces {
            let sid = match k.space_id(&sp.name) {
                Ok(id) => {
                    report.spaces_kept.push(sp.name.clone());
                    id
                }
                Err(_) => {
                    let rule = match sp.rule.as_str() {
                        "private" => Rule::Private,
                        _ => Rule::Open,
                    };
                    let owner = (rule == Rule::Private).then(|| me.id());
                    let id = me.create_space(&sp.name, rule, owner.as_deref())?;
                    report.spaces_created.push(sp.name.clone());
                    id
                }
            };
            if sp.rule == "gated" {
                let check = sp.check.as_deref().expect("validated");
                if !existing_gates.contains(&sid) {
                    me.gate(&sid, check)?;
                }
                if !declared_checks.contains_key(check) {
                    report.missing_checks.push((sp.name.clone(), check.to_string()));
                }
            }
            space_ids.insert(sp.name.clone(), sid);
        }

        let mut item_ids = BTreeMap::new();
        for item in &self.manifest.items {
            let sid = space_ids
                .get(&item.space)
                .ok_or_else(|| bad(format!("space \"{}\" not found for starter item \"{}\"", item.space, item.file)))?;
            let content = &self.item_contents[&item.file];
            let marker_tag = format!("starter-item:{}", &blake3::hash(item.file.as_bytes()).to_hex()[..16]);
            let hash_tag = format!("starter-hash:{}", &blake3::hash(content.as_bytes()).to_hex()[..16]);

            // Idempotency: check if `me` already emitted this exact file+hash into this space.
            // Filter on both tags, so the match is found however many other versions precede it.
            let filter = Filter {
                spaces: vec![sid.clone()],
                by: vec![me.id()],
                tags: vec![marker_tag.clone(), hash_tag.clone()],
                ..Filter::default()
            };
            let existing = me.query(&filter, &Cursor::default(), 1)?.0;
            if let Some(found) = existing.first() {
                item_ids.insert(item.file.clone(), found.event.id.clone());
                report.items_kept.push(item.file.clone());
                continue;
            }

            let mut tags = item.tags.clone();
            if !tags.contains(&marker_tag) {
                tags.push(marker_tag);
            }
            if !tags.contains(&hash_tag) {
                tags.push(hash_tag);
            }
            tags.push(format!("file:{}", item.file));
            let ev = me.emit(sid, content.as_str(), &[], &tags, None, None)?;
            item_ids.insert(item.file.clone(), ev.id);
            report.items_emitted.push(item.file.clone());
        }

        Ok(item_ids)
    }

    /// Step 2 of reconciliation: folder watches, first-run-only budget & limits, and standing
    /// agents (matched strictly by local key name, with explicit drift & removal reporting).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_rest(
        &self,
        k: &Kernel,
        person: &str,
        space_ids: &BTreeMap<String, String>,
        item_ids: &BTreeMap<String, String>,
        base_expand: impl Fn(&str) -> String,
        is_resume: bool,
        report: &mut ApplyReport,
    ) -> Result<()> {
        report.is_resume = is_resume;
        let me = k.session_as(person)?;

        // Budget: applied on fresh start only; resume never overwrites the person's own edits.
        if let Some(wanted) = self.budget_tokens {
            if is_resume {
                let current = k.budget()?;
                if current != Some(wanted) {
                    let cur = current.map_or_else(|| "none".into(), |v| format!("{v}/day"));
                    report.budget_note = Some(format!("kept your current {cur} (starter suggests {wanted}/day)"));
                }
            } else {
                // `starter_up` already wrote the starter budget; record the exact value for the report.
                report.budget_applied = Some(wanted);
            }
        }

        // Node limits: applied on fresh start only; resume never overwrites the person's own edits.
        if let Some(lim) = &self.manifest.limits {
            let current = node::read_limits(&k.store)?;
            let desired = NodeLimits {
                max_agents: lim.max_agents.or(current.max_agents),
                max_running: lim.max_running.or(current.max_running),
                max_mentions: lim.max_mentions.or(current.max_mentions),
            };
            if is_resume {
                if desired != current {
                    report.limits_note = Some(format!(
                        "kept your current limits ({}) (starter suggests {})",
                        if fmt_limits(&current).is_empty() { "defaults".into() } else { fmt_limits(&current) },
                        fmt_limits(&desired)
                    ));
                }
            } else if desired != current {
                node::set_limits(&k.store, &desired)?;
                report.limits_applied = Some(desired);
            }
        }

        // Standing agents: match strictly by local key name (`k.store.load_agent_key(&a.name)`),
        // never by label (an agent in the swarm can choose any label for its children).
        let existing_agents = k.agents()?;
        let available_bodies = body::bodies(&k.store)?;
        let available_interpreters = body::interpreters(&k.store)?;

        for a in &self.manifest.agents {
            let label = a.label.as_deref().unwrap_or(&a.name);
            let raw = &self.agent_seeds[&a.name];
            let seed = raw.expand(|t| Self::expand_ids(&base_expand(t), space_ids, item_ids));
            if seed.len() > kernel::kernel::INLINE_MAX {
                return Err(bad(format!("starter agent \"{}\"'s seed is {} bytes, over {}", a.name, seed.len(), kernel::kernel::INLINE_MAX)));
            }

            if let Ok(key) = k.store.load_agent_key(&a.name) {
                let key_id = key.id();
                if let Some(live) = existing_agents.iter().find(|ex| ex.key == key_id) {
                    report.agents_kept.push(a.name.clone());
                    if is_resume {
                        if let Some(sc) = &a.script {
                            let latest_item = &item_ids[&sc.item_file];
                            if live.script.as_deref() != Some(latest_item.as_str()) {
                                report.agents_stale.push((a.name.clone(), "script"));
                            }
                        }
                        if let Some(old_seed) = stored_agent_seed(&me, &live.id) {
                            if old_seed != seed {
                                report.agents_stale.push((a.name.clone(), "seed"));
                            }
                        }
                    }
                } else {
                    // Key exists from an earlier run, but the agent was undone by a person.
                    report.agents_removed.push(a.name.clone());
                }
                continue;
            }
            if k.store.has_any(&a.name) {
                return Err(bad(format!("starter agent name \"{}\" collides with a non-agent key on this node", a.name)));
            }

            let pass = a.pass || a.lead;
            let sid_of = |s: &String| space_ids.get(s).ok_or_else(|| bad(format!("space \"{s}\" not found for starter agent \"{}\"", a.name)));
            let mut gives = Vec::new();
            for s in &a.read {
                gives.push(Give::new(What::Read, Some(sid_of(s)?), pass));
            }
            for s in &a.write {
                gives.push(Give::new(What::Write, Some(sid_of(s)?), pass));
            }
            if a.lead {
                // the body `up` keeps for its orchestrator is not one to make workers on
                let workers = available_bodies.keys().filter(|b| *b != "orchestrator").cloned().collect();
                gives.push(Give { what: What::Spawn, space: None, pass: true, bodies: Some(workers), scripts: !available_interpreters.is_empty() });
            }
            let made = if let Some(sc) = &a.script {
                if !available_interpreters.contains_key(&sc.interpreter) {
                    return Err(bad(format!(
                        "starter script agent \"{}\" requires interpreter \"{}\", which is not declared on this node",
                        a.name, sc.interpreter
                    )));
                }
                let item_id = &item_ids[&sc.item_file];
                me.spawn_script(Some(&a.name), Some(label), &seed, &sc.interpreter, item_id, &gives, None)?
            } else {
                let body_name = a.body.as_deref().expect("validated");
                if !available_bodies.contains_key(body_name) {
                    let known: Vec<&str> = available_bodies.keys().map(String::as_str).collect();
                    return Err(bad(format!(
                        "starter agent \"{}\" names body \"{body_name}\", which is not configured on this node (available: {})",
                        a.name,
                        known.join(", ")
                    )));
                }
                let narrow = kernel::agent::Narrow { sealed: false, writes: a.writes.filter(|w| !w) };
                me.spawn_narrowed(Some(&a.name), Some(label), &seed, body_name, a.model.as_deref(), a.effort.as_deref(), narrow, &gives, None)?
            };
            report.agents_spawned.push(a.name.clone());
            if a.lead {
                me.grant_spaces_passable(&made.key, None, true)?;
            }
            if let Some(on) = &a.wakes_on {
                // written with the agent's own key, in the write that makes it: it is armed before it runs
                let filter = Filter { spaces: vec![sid_of(&on.space)?.clone()], tags: on.tags.clone(), ..Filter::default() };
                k.session(k.store.load_agent_key(&a.name)?).wakes_on(&filter)?;
            }
        }

        // Folder watches (additive, idempotent). Last: they go to a file and not to the log, and a
        // refusal above must leave none behind.
        self.check_watch_interpreters(|name| available_interpreters.contains_key(name))?;
        let current_watches = kernel::watch::watches(&k.store.state)?;
        for (folder, sp_name) in &self.watch_folders {
            let sid = space_ids.get(sp_name).ok_or_else(|| bad(format!("space \"{sp_name}\" not found for starter watch")))?;
            if current_watches.iter().any(|w| &w.folder == folder && &w.space == sid) {
                report.watches_kept.push(format!("{} -> #{sp_name}", folder.display()));
                continue;
            }
            report.watch_keys.push(kernel::watch::add(k, person, folder, sid)?.key);
            report.watches_added.push(format!("{} -> #{sp_name}", folder.display()));
        }
        // Command watches. The script is kept in the node's state folder, under the space's id: the
        // folder it came from may go, and a newer version of it takes the place of the one before
        let project = std::fs::canonicalize(k.store.dir.parent().unwrap_or(&k.store.dir))?;
        for w in &self.manifest.watches {
            let Some(sc) = &w.script else { continue };
            let sid = space_ids.get(&w.space).ok_or_else(|| bad(format!("space \"{}\" not found for starter watch", w.space)))?;
            let dir = k.store.state.join("watch-scripts").join(sid);
            std::fs::create_dir_all(&dir)?;
            let file = dir.join(sc.item_file.replace('%', "%25").replace('/', "%2F"));
            report.files_were.push((file.clone(), std::fs::read(&file).ok()));
            std::fs::write(&file, &self.item_contents[&sc.item_file])?;
            let mut command = available_interpreters[&sc.interpreter].command();
            command.extend([file.display().to_string(), sid.clone()]);
            let said = format!("{} -> #{}", sc.item_file, w.space);
            if kernel::watch::cmd_watches(&k.store.state)?.iter().any(|c| c.command == command && &c.space == sid) {
                report.watches_kept.push(said);
                continue;
            }
            let watch = kernel::watch::add_cmd(k, person, command, &project, sid, w.every_ms.unwrap_or(kernel::watch::CMD_EVERY_DEFAULT_MS), kernel::watch::CMD_TIMEOUT_DEFAULT_MS)?;
            report.watch_keys.push(watch.key);
            report.watches_added.push(said);
        }
        Ok(())
    }

    pub fn print_report(&self, report: &ApplyReport) {
        let title = self.manifest.name.as_deref().unwrap_or("starter folder");
        match self.manifest.description.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(desc) => println!("  starter pack: {} — {} ({})", prompt::for_terminal(title), prompt::for_terminal(desc), self.root.display()),
            None => println!("  starter pack: {} ({})", prompt::for_terminal(title), self.root.display()),
        }
        if !report.spaces_created.is_empty() || !report.spaces_kept.is_empty() {
            println!("    spaces: {} created, {} kept", report.spaces_created.len(), report.spaces_kept.len());
        }
        if !report.items_emitted.is_empty() || !report.items_kept.is_empty() {
            println!("    items: {} emitted, {} kept", report.items_emitted.len(), report.items_kept.len());
        }
        if !report.watches_added.is_empty() || !report.watches_kept.is_empty() {
            println!("    watches: {} added, {} kept", report.watches_added.len(), report.watches_kept.len());
        }
        if !report.agents_spawned.is_empty() || !report.agents_kept.is_empty() || !report.agents_removed.is_empty() {
            let removed = if report.agents_removed.is_empty() {
                String::new()
            } else {
                format!(", {} removed by person (left out: {})", report.agents_removed.len(), report.agents_removed.join(", "))
            };
            println!("    agents: {} spawned, {} kept{removed}", report.agents_spawned.len(), report.agents_kept.len());
        }
        if let Some(b) = report.budget_applied {
            println!("    budget: {b} tokens/day (from starter)");
        }
        if let Some(note) = &report.budget_note {
            println!("    budget: {note}");
        }
        if let Some(lim) = &report.limits_applied {
            println!("    limits: {} (from starter)", fmt_limits(lim));
        }
        if let Some(note) = &report.limits_note {
            println!("    limits: {note}");
        }
        for (name, what) in &report.agents_stale {
            println!(
                "    ! {}: {what} changed in the starter folder, not applied to existing agent",
                prompt::for_terminal(name)
            );
        }
        if report.is_resume {
            println!("    note: resume is additive (items, spaces, watches, and agents removed from starter.json are left in the swarm)");
        }
        report.say_missing_checks();
    }
}

impl ApplyReport {
    pub fn say_missing_checks(&self) {
        for (sp, check) in &self.missing_checks {
            eprintln!(
                "{NAME}: starter space \"{}\" is gated by check \"{}\", which is not declared on this node yet: `{NAME} check {} -- /full/path/to/program ...`",
                prompt::for_terminal(sp),
                prompt::for_terminal(check),
                prompt::for_terminal(check)
            );
        }
    }
}

/// Find the root person to act as when resuming an existing swarm with `--starter <dir>`.
pub fn resume_person(k: &Kernel, who: Option<&str>) -> Result<String> {
    if let Some(name) = who {
        let key = k.store.load_key(name)?;
        if !k.is_root_person(&key.id())? {
            return Err(bad(format!("\"{name}\" is not a person holding root on this swarm")));
        }
        return Ok(name.to_string());
    }
    if let Ok(env_user) = std::env::var("USER") {
        if kernel::agent::name_ok(&env_user) {
            if let Ok(key) = k.store.load_key(&env_user) {
                if k.is_root_person(&key.id())? {
                    return Ok(env_user);
                }
            }
        }
    }
    // Fall back to a local person key in `<state>/keys/` that actually holds root.
    let keys_dir = k.store.state.join("keys");
    if let Ok(rd) = std::fs::read_dir(&keys_dir) {
        let mut candidates = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("key") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(key) = k.store.load_key(stem) {
                        if k.is_root_person(&key.id()).unwrap_or(false) {
                            candidates.push(stem.to_string());
                        }
                    }
                }
            }
        }
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return Ok(first);
        }
    }
    Err(bad("no local person key with root found: pass --as <who>"))
}

/// The built-in spaces this swarm has, by name.
pub fn builtin_spaces(k: &Kernel) -> BTreeMap<String, String> {
    [prompt::FIRST_SPACE, WORK_SPACE, config_outbox::SPACE].iter().filter_map(|name| Some((name.to_string(), k.space_id(name).ok()?))).collect()
}

/// The values the start filled seeds with; a swarm started before they were kept gets the ones
/// that can be found again here.
pub fn fill_here(k: &Kernel, project: &Path, spaces: &BTreeMap<String, String>) -> Fill {
    let id = |name: &str, or: &str| spaces.get(name).cloned().unwrap_or_else(|| or.to_string());
    Fill::load(&k.store).unwrap_or_else(|| {
        Fill::new(vec![
            ("{project}", project.display().to_string()),
            ("{main_id}", id(prompt::FIRST_SPACE, "")),
            ("{work_id}", id(WORK_SPACE, "")),
            ("{config_id}", id(config_outbox::SPACE, "none")),
            ("{main}", prompt::FIRST_SPACE.to_string()),
            ("{work}", WORK_SPACE.to_string()),
            ("{config}", config_outbox::SPACE.to_string()),
        ])
    })
}

/// Everything `f` writes, in one write: a node that is running sees all of it or nothing, and so
/// wakes no agent before the rest is there. When it fails, what is not in the log is put back too:
/// the lists of watches, their scripts, and the keys that were made.
pub fn whole(k: &Kernel, report: &mut ApplyReport, f: impl FnOnce(&mut ApplyReport) -> Result<()>) -> Result<()> {
    let done = k.batch(|| {
        report.files_were = ["watches.json", "cmd_watches.json"].map(|name| k.store.state.join(name)).map(|file| (file.clone(), std::fs::read(file).ok())).into();
        report.keys_were = k.store.agent_keys()?.into_iter().map(|(name, _)| name).collect();
        let done = f(report);
        if done.is_err() {
            // before another command may change the same files
            put_back(k, report);
        }
        done
    });
    if done.is_err() {
        put_back(k, report);
    }
    done
}

fn put_back(k: &Kernel, report: &mut ApplyReport) {
    for (file, was) in report.files_were.drain(..).rev() {
        let _ = match was {
            Some(bytes) if std::fs::read(&file).is_ok_and(|now| now == bytes) => Ok(()),
            Some(bytes) => std::fs::write(file.with_extension("back"), bytes).and_then(|()| std::fs::rename(file.with_extension("back"), &file)),
            None => std::fs::remove_file(&file),
        };
    }
    for name in report.agents_spawned.drain(..).chain(report.watch_keys.drain(..).filter(|name| !report.keys_were.contains(name))) {
        let _ = k.store.remove_agent_key(&name);
    }
}

/// Idempotently reconcile a declarative starter folder against an existing swarm on resume.
pub fn resume_starter_dir(folder: &Path, who: Option<&str>, starter_dir: &Path) -> Result<ApplyReport> {
    let project = std::fs::canonicalize(folder)?;
    let loaded = LoadedStarter::load(starter_dir, &project)?;
    let k = Kernel::open(folder)?;
    let person = resume_person(&k, who)?;

    let mut space_ids = builtin_spaces(&k);
    loaded.check_builtins_present(&space_ids)?;
    let fill = fill_here(&k, &project, &space_ids);
    let base_expand = |raw: &str| fill.apply(raw);
    loaded.check_seed_sizes(base_expand)?;
    loaded.check_watch_folders(&k.store.dir, &k.store.state)?;

    let mut report = ApplyReport::default();
    // Pre-check bodies & interpreters for any agents not yet created (strictly by key name).
    let avail_bodies: Vec<String> = body::bodies(&k.store)?.into_keys().collect();
    let avail_interps: Vec<String> = body::interpreters(&k.store)?.into_keys().collect();
    for a in &loaded.manifest.agents {
        if k.store.load_agent_key(&a.name).is_ok() {
            continue;
        }
        if k.store.has_any(&a.name) {
            return Err(bad(format!("starter agent name \"{}\" collides with a non-agent key on this node", a.name)));
        }
        if let Some(sc) = &a.script {
            if !avail_interps.iter().any(|i| i == &sc.interpreter) {
                return Err(bad(format!(
                    "starter script agent \"{}\" requires interpreter \"{}\", which is not declared on this node",
                    a.name, sc.interpreter
                )));
            }
        } else if let Some(b) = &a.body {
            if !avail_bodies.iter().any(|x| x == b) {
                return Err(bad(format!(
                    "starter agent \"{}\" names body \"{b}\", which is not configured on this node (available: {})",
                    a.name,
                    avail_bodies.join(", ")
                )));
            }
        }
    }

    whole(&k, &mut report, |report| {
        let item_ids = loaded.apply_spaces_and_items(&k, &person, &mut space_ids, report)?;
        // Grant newly added declared spaces to the existing orchestrator, and warn if its seed changed.
        if let Ok(orch_key) = k.store.load_agent_key("orchestrator") {
            let me = k.session_as(&person)?;
            if !report.spaces_created.is_empty() {
                let wanted: HashSet<String> = loaded.orchestrator_extra_spaces().into_iter().collect();
                for sp in &report.spaces_created {
                    if wanted.contains(sp) {
                        if let Some(sid) = space_ids.get(sp) {
                            me.grant(&orch_key.id(), What::Read, Some(sid), true)?;
                            me.grant(&orch_key.id(), What::Write, Some(sid), true)?;
                        }
                    }
                }
            }
            if let Some(orch_raw) = &loaded.orchestrator_seed {
                let existing_agents = k.agents()?;
                if let Some(live_orch) = existing_agents.iter().find(|ex| ex.key == orch_key.id()) {
                    let expected = LoadedStarter::expand_ids(&base_expand(orch_raw), &space_ids, &item_ids);
                    if let Some(old_seed) = stored_agent_seed(&me, &live_orch.id) {
                        if old_seed != expected {
                            report.agents_stale.push(("orchestrator".to_string(), "seed"));
                        }
                    }
                }
            }
        }
        loaded.apply_rest(&k, &person, &space_ids, &item_ids, base_expand, true, report)
    })?;
    loaded.print_report(&report);
    Ok(report)
}
