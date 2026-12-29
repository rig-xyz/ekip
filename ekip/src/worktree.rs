//! Slice 2 of open by default: a git worktree for each open agent that writes.
//!
//! An open agent whose body entry says it writes (`Spec::writes`) works in a checkout of its
//! own: a branch `ekip/<label>-<4 hex>` cut from the project's HEAD, and a worktree of it in the
//! node's state folder, never inside the person's checkout and never their home. The branch is
//! what lasts, for the agent's whole life; the worktree is a cache of it. No more worktrees live
//! at once than sessions may run at once: at that number the node takes back the worktree of an
//! agent that has no session, the one used longest ago, and makes it again from the branch at
//! that agent's next wake.
//!
//! Nothing is lost. Before a worktree is removed, whatever is uncommitted in it, untracked
//! files included and ignored files not, is committed on the agent's branch by the node, in a
//! commit that says it is the node's. A branch with commits beyond the one it was cut from is
//! never deleted; one with none goes with its worktree and is cut again, under the same name,
//! at the next wake. In the person's own checkout the node only reads (`status`, without the
//! optional locks) and adds or removes worktrees: it never switches branch, stashes, resets,
//! cleans or collects garbage there.
//!
//! The node's git calls run one at a time, behind a lock, and are tried again for a short
//! while when git says one of its lock files is held (by the person's own git, or an agent's).

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// How many times a git call is tried when git says a lock file is held, and how long the
/// node waits before the second try; it waits twice as long before each further one.
pub const TRIES: u32 = 6;
pub const FIRST_WAIT: Duration = Duration::from_millis(50);

/// One agent's branch, and its worktree while there is one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The repository the branch is in: the top folder of the person's checkout.
    pub repo: PathBuf,
    pub branch: String,
    /// The commit the branch was cut from, while the branch exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The worktree, while there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// When a session last started in it, by the node's clock.
    #[serde(default)]
    pub used: u64,
    /// Branches the node made to keep work that was not on this agent's branch when its
    /// worktree was removed: a detached HEAD, or another branch it had out. Never deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<String>,
    /// Run 2: the commit the node made on this agent's own branch of what it left not
    /// committed, when its worktree was last removed; none once a worktree is made again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
}

impl Record {
    /// The agent's branch, while it is there to be named: it has a worktree, or its base is
    /// known. A branch with nothing on it is removed with its worktree (`base` none), and
    /// cut again, under the same name, at the agent's next wake.
    pub fn branch_now(&self) -> Option<&str> {
        (self.path.is_some() || self.base.is_some()).then_some(self.branch.as_str())
    }
}

/// What the node keeps of its worktrees, in `<state>/worktrees.json`, by agent record.
pub struct Worktrees {
    state: PathBuf,
    root: PathBuf,
    records: BTreeMap<String, Record>,
    /// One git call at a time: the node's own calls never race each other on git's lock files.
    gate: Mutex<()>,
}

/// A worktree ready for a session.
pub struct Made {
    pub path: PathBuf,
    pub branch: String,
    /// What the worktree has out when that is not the agent's branch: another branch, or a
    /// detached HEAD, left there by the agent or someone else since its last session.
    pub out: Option<String>,
    /// What the node says about it: made, made again, or taken back from another agent.
    pub said: Vec<(String, String)>,
}

/// What this worktree has out, said as a person reads it, when it is not `branch`. None while
/// it has `branch` out, or when git cannot say.
fn out_instead(path: &Path, branch: &str) -> Option<String> {
    // The full ref, not `--short`: git shortens `refs/heads/x` to `heads/x` when a tag is also
    // called `x`, and the agent's own branch would then read as another one.
    match plain_git(path, &["symbolic-ref", "--quiet", "HEAD"]) {
        Ok(name) => {
            let name = name.trim();
            let name = name.strip_prefix("refs/heads/").unwrap_or(name);
            (name != branch).then(|| format!("the branch {name}"))
        }
        Err(_) => plain_git(path, &["rev-parse", "--short", "HEAD"]).ok().map(|short| format!("a detached HEAD at {}", short.trim())),
    }
}

/// The top folder of the git checkout `folder` is in, if it is in one. A folder that checkout
/// ignores is not in it: a project kept in an ignored folder of another repository has none.
pub fn repo_of(folder: &Path) -> Option<PathBuf> {
    let top = plain_git(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let top = std::fs::canonicalize(top.trim()).ok()?;
    let folder = std::fs::canonicalize(folder).ok()?;
    if let Ok(inside) = folder.strip_prefix(&top) {
        if !inside.as_os_str().is_empty() && plain_git(&top, &["check-ignore", "--quiet", "--no-index", &inside.display().to_string()]).is_ok() {
            return None;
        }
    }
    Some(top)
}

/// Is there a Rust project in this checkout: a `Cargo.toml` at its top, or one git tracks in
/// any folder of it, for a crate kept in a subfolder of the repository.
pub fn has_cargo(checkout: &Path) -> bool {
    checkout.join("Cargo.toml").is_file() || plain_git(checkout, &["ls-files", "--", ":(glob)**/Cargo.toml"]).is_ok_and(|listed| !listed.trim().is_empty())
}

/// Has the checkout changes that are not committed, untracked files included? The swarm's own
/// folder (`.ekip`) does not count. Read without taking git's optional locks, so that the
/// person's own index is not rewritten.
pub fn dirty(repo: &Path) -> Result<bool> {
    let out = plain_git(repo, &["--no-optional-locks", "status", "--porcelain", "--untracked-files=normal"])?;
    Ok(out.lines().any(|line| {
        let path = line.get(3..).unwrap_or_default().trim_matches('"');
        !(path == ".ekip" || path.starts_with(".ekip/") || path.contains("/.ekip/") || path.ends_with("/.ekip"))
    }))
}

/// A branch name made of the agent's label: lower case letters, digits and dashes.
fn label_part(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if !(c == '-' && (out.is_empty() || out.ends_with('-'))) {
            out.push(c);
        }
    }
    let out: String = out.trim_end_matches('-').chars().take(24).collect();
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "agent".to_string()
    } else {
        out
    }
}

/// The lock file git names in a refusal, as a person can find it.
fn lock_file(said: &str) -> Option<String> {
    for part in said.split('\'').skip(1).step_by(2) {
        if part.ends_with(".lock") {
            return Some(part.to_string());
        }
    }
    let rest = said.split("could not lock config file ").nth(1)?;
    Some(format!("{}.lock", rest.split(':').next()?.trim()))
}

/// Did git refuse because one of its lock files is held?
fn locked(said: &str) -> bool {
    let said = said.to_lowercase();
    said.contains("could not lock")
        || (said.contains(".lock") && (said.contains("file exists") || said.contains("unable to create") || said.contains("unable to lock") || said.contains("is locked")))
        || (said.contains("is locked") && said.contains("worktree"))
}

/// The variables that make git work on another repository, or parts of one, than the folder it is
/// started in. Git sets them for a hook.
pub(crate) const ANOTHER_REPOSITORY: [&str; 5] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_COMMON_DIR"];

/// One git call, with nothing of the person's git setup that could ask a question, sign, run a
/// hook or point git elsewhere: no prompt, no hooks, no signing, and no `GIT_DIR` from outside.
fn plain_git(dir: &Path, args: &[&str]) -> Result<String> {
    git_with(dir, args, None)
}

/// The same, with an index of the node's own in place of the worktree's, when one is given.
fn git_with(dir: &Path, args: &[&str], index: Option<&Path>) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    // A repository with a separate git folder is listed by that folder. Git runs in one only
    // when it is named as such, if `safe.bareRepository` is `explicit`.
    if !dir.join(".git").exists() && dir.join("HEAD").is_file() && dir.join("objects").is_dir() {
        command.args(["--git-dir", "."]);
    }
    command
        .args(["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "user.name=ekip", "-c", "user.email=ekip@localhost"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    for name in ANOTHER_REPOSITORY {
        command.env_remove(name);
    }
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let out = command.output().map_err(|e| Error::Bad(format!("git could not be run: {e}")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(Error::Bad(format!("git {} said: {said}", args.first().copied().unwrap_or_default())))
}

impl Worktrees {
    /// What the node kept: an unreadable file is read as nothing kept, and the worktrees in the
    /// folder are found again at the next start (`clean`).
    pub fn load(state: &Path) -> Worktrees {
        let records = std::fs::read(state.join("worktrees.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Worktrees { state: state.to_path_buf(), root: state.join("worktrees"), records, gate: Mutex::new(()) }
    }

    /// What `ekip` reads of a node that may be running: the records alone.
    pub fn read(state: &Path) -> BTreeMap<String, Record> {
        Worktrees::load(state).records
    }

    fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state)?;
        let tmp = save_temp_path(&self.state);
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.records)?)?;
        Ok(std::fs::rename(&tmp, self.state.join("worktrees.json"))?)
    }

    pub fn record(&self, agent: &str) -> Option<&Record> {
        self.records.get(agent)
    }

    /// The agents that have a worktree now.
    pub fn live(&self) -> Vec<String> {
        self.records.iter().filter(|(_, r)| r.path.is_some()).map(|(a, _)| a.clone()).collect()
    }

    /// Where a worktree's Rust builds go: a folder of its own under the state folder, named as
    /// the worktree is, outside it so that what the node commits for it never takes it in. Not
    /// one folder for all: cargo names a path crate's artifacts by the path inside its project,
    /// so two worktrees of one project in one folder run each other's builds as their own.
    pub fn target(&self, agent: &str) -> Option<PathBuf> {
        let path = self.records.get(agent)?.path.as_deref()?;
        Some(self.state.join("target").join(path.file_name()?))
    }

    /// The agents the node keeps a branch for.
    pub fn agents(&self) -> Vec<String> {
        self.records.keys().cloned().collect()
    }

    /// One git call behind the node's lock, tried again with a short wait while git says one of
    /// its lock files is held. After the last try, the refusal is said as it is.
    fn git(&self, dir: &Path, args: &[&str]) -> Result<String> {
        self.git_in(dir, args, None)
    }

    fn git_in(&self, dir: &Path, args: &[&str], index: Option<&Path>) -> Result<String> {
        let _one = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        let mut wait = FIRST_WAIT;
        let mut tries = 1;
        loop {
            match git_with(dir, args, index) {
                Err(Error::Bad(said)) if locked(&said) => {
                    if tries >= TRIES {
                        let held = lock_file(&said).map_or("a lock file of the repository".to_string(), |path| format!("the lock file {path}"));
                        return Err(Error::Bad(format!("git is busy: {held} is held by another program, still after {tries} tries ({said})")));
                    }
                    std::thread::sleep(wait);
                    wait *= 2;
                    tries += 1;
                }
                other => return other,
            }
        }
    }

    /// Is this folder registered as a worktree of the repository, present or not?
    fn registered(&self, repo: &Path, path: &Path) -> Result<bool> {
        let listed = self.git(repo, &["worktree", "list", "--porcelain"])?;
        let wanted = path.display().to_string();
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(listed.lines().filter_map(|l| l.strip_prefix("worktree ")).any(|p| p == wanted || Path::new(p) == path || std::fs::canonicalize(p).is_ok_and(|p| p == path)))
    }

    /// The worktree of this agent for a session that starts now, made from its branch if there
    /// is none. Its branch is cut from the project's HEAD the first time. At the cap, the
    /// worktree of an agent with no session, used longest ago, is taken back first; if every
    /// one is in use, this one is made anyway: the cap never holds a session back.
    pub fn ensure(&mut self, agent: &str, label: &str, repo: &Path, cap: usize, busy: &HashSet<String>, now: u64) -> Result<Made> {
        let mut said = Vec::new();
        if let Some(record) = self.records.get_mut(agent) {
            if let Some(path) = record.path.clone() {
                if path.is_dir() && plain_git(&path, &["rev-parse", "--git-dir"]).is_ok() {
                    record.used = now;
                    // a commit the node made at an earlier release says nothing of this one
                    record.saved = None;
                    // reused as it is: what it has out may no longer be the agent's branch
                    let out = out_instead(&path, &record.branch);
                    let made = Made { path, branch: record.branch.clone(), out, said };
                    self.save()?;
                    return Ok(made);
                }
                // gone from under the node: its branch is what counts
                said.extend(self.release(agent, "gone from its folder", false)?);
            }
        }
        // the cap: worktrees of agents with no session, used longest ago first
        let mut idle: Vec<(u64, String)> = self.records.iter().filter(|(a, r)| r.path.is_some() && *a != agent && !busy.contains(*a)).map(|(a, r)| (r.used, a.clone())).collect();
        idle.sort();
        let mut live = self.records.iter().filter(|(a, r)| r.path.is_some() && *a != agent).count();
        for (_, other) in idle {
            if live < cap.max(1) {
                break;
            }
            // one that cannot be taken back is said and left: the next is tried, and past the
            // last this one is made beyond the cap
            match self.release(&other, "taken back for another agent", false) {
                Ok(lines) => {
                    said.extend(lines);
                    live -= 1;
                }
                Err(e) => said.push((other.clone(), format!("could not have its worktree taken back, and keeps it for now: {e}"))),
            }
        }
        let path = self.root.join(&agent[..agent.len().min(16)]);
        std::fs::create_dir_all(&self.root)?;
        let path_shown = std::fs::canonicalize(&self.root)?.join(path.file_name().unwrap_or_default());
        // a folder of the node's left there, by a node that died before it was recorded, or
        // whose record was lost: what it holds is kept before it goes
        if self.registered(repo, &path_shown)? {
            if path_shown.is_dir() && plain_git(&path_shown, &["rev-parse", "--git-dir"]).is_ok() {
                said.extend(self.take_back_unrecorded(repo, &path_shown, "removed: it was in the way of a new one")?);
            } else {
                self.git(repo, &["worktree", "remove", "--force", &path_shown.display().to_string()])?;
            }
        }
        let branch = match self.records.get(agent) {
            Some(record) => record.branch.clone(),
            // a new name, never one a branch already has: another agent's, or the person's
            None => {
                let mut tries = 0;
                loop {
                    let mut word = [0u8; 2];
                    getrandom::fill(&mut word).map_err(|e| Error::Bad(format!("no randomness for a branch name: {e}")))?;
                    let name = format!("ekip/{}-{}", label_part(label), crate::event::hex(&word));
                    let taken = self.records.values().any(|r| r.branch == name) || self.git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok();
                    tries += 1;
                    if !taken {
                        break name;
                    }
                    if tries >= 16 {
                        return Err(Error::Bad(format!("no free branch name for {label} after {tries} tries")));
                    }
                }
            }
        };
        let exists = self.git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
        let base = if exists {
            self.git(repo, &["worktree", "add", "--quiet", &path_shown.display().to_string(), &branch])?;
            self.records.get(agent).and_then(|r| r.base.clone())
        } else {
            let head = self.git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"]).map_err(|_| Error::Bad("the project has no commit yet, and a worktree starts from the last commit: commit something first".into()))?;
            let head = head.trim().to_string();
            self.git(repo, &["worktree", "add", "--quiet", "-b", &branch, &path_shown.display().to_string(), &head])?;
            Some(head)
        };
        let again = self.records.contains_key(agent);
        let kept = self.records.get(agent).map(|r| r.kept.clone()).unwrap_or_default();
        self.records.insert(agent.to_string(), Record { repo: repo.to_path_buf(), branch: branch.clone(), base, path: Some(path_shown.clone()), used: now, kept, saved: None });
        self.save()?;
        let what = if again { "has its worktree again" } else { "has a worktree of its own" };
        said.push((agent.to_string(), format!("{what}, on branch {branch}, at {}", path_shown.display())));
        Ok(Made { path: path_shown, branch, out: None, said })
    }

    /// A branch name not taken yet, made of `stem`.
    fn free_branch(&self, repo: &Path, stem: &str) -> Result<String> {
        for _ in 0..16 {
            let mut word = [0u8; 2];
            getrandom::fill(&mut word).map_err(|e| Error::Bad(format!("no randomness for a branch name: {e}")))?;
            let name = format!("{stem}-{}", crate::event::hex(&word));
            if self.git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_err() {
                return Ok(name);
            }
        }
        Err(Error::Bad(format!("no free branch name made of {stem}")))
    }

    /// Keep what the worktree has that its agent's branch does not, before the worktree goes.
    ///
    /// What is not committed is made a commit by plumbing, through an index of the node's own,
    /// so that the worktree's own index, and its lock file, are not used: the tree of every file
    /// git would add, a commit of it on the worktree's HEAD, made the node's. That commit goes
    /// on the agent's branch only when the agent's branch is what the worktree has out, and
    /// only if the branch has not moved meanwhile. Anything else, a detached HEAD (a rebase or
    /// a checkout of a commit) or another branch, the person's included, which is never moved,
    /// gets a branch of its own, `<agent's branch>-kept-<4 hex>`, unless the agent's branch
    /// holds it already or it is only the other branch as it was.
    ///
    /// With `owned` false, the record is not one the node kept for an agent: no branch is taken
    /// as the agent's, and none is ever moved.
    fn keep(&self, agent: &str, record: &mut Record, path: &Path, why: &str, owned: bool) -> Result<Vec<(String, String)>> {
        let mut said = Vec::new();
        // `saved` is this keep's own commit, or none
        record.saved = None;
        let head = self.git(path, &["rev-parse", "--verify", "HEAD"])?.trim().to_string();
        // the branch it has out, or `HEAD` when it has none: git's own answer, not a failure read
        // as a detached HEAD
        let out = self.git(path, &["rev-parse", "--symbolic-full-name", "HEAD"])?.trim().to_string();
        let out = (out != "HEAD").then_some(out);
        let ours = format!("refs/heads/{}", record.branch);
        // the snapshot, in an index of the node's own, started from the worktree's when it has one
        std::fs::create_dir_all(&self.root)?;
        let index = self.root.join(format!(".index-{}", &agent[..agent.len().min(16)]));
        let _ = std::fs::remove_file(&index);
        let theirs = self.git(path, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
        let tree = (|| {
            match std::fs::copy(theirs.trim(), &index) {
                Ok(_) => {}
                Err(_) => {
                    self.git_in(path, &["read-tree", &head], Some(&index))?;
                }
            }
            self.git_in(path, &["add", "--all"], Some(&index))?;
            Ok::<String, Error>(self.git_in(path, &["write-tree"], Some(&index))?.trim().to_string())
        })();
        let _ = std::fs::remove_file(&index);
        let tree = tree?;
        let before = self.git(path, &["rev-parse", &format!("{head}^{{tree}}")])?.trim().to_string();
        // nothing git would add is different from HEAD: nothing to commit (a change inside a
        // submodule, for one), and that is no failure
        let made = if tree != before {
            let message = format!("ekip: work left uncommitted in this agent's worktree, kept by the node when the worktree was {why}");
            Some(self.git(path, &["commit-tree", &tree, "-p", &head, "-m", &message])?.trim().to_string())
        } else {
            None
        };
        let tip = made.clone().unwrap_or_else(|| head.clone());
        if owned && out.as_deref() == Some(ours.as_str()) {
            if let Some(commit) = &made {
                self.git(path, &["update-ref", "-m", "ekip: kept uncommitted work", &ours, commit, &head])?;
                // the worktree's index to the new HEAD, should the worktree stay: best effort
                let _ = self.git(path, &["read-tree", "HEAD"]);
                record.saved = Some(commit.clone());
                said.push((agent.to_string(), format!("left changes not committed: the node committed them on branch {}", record.branch)));
            }
            return Ok(said);
        }
        // not on its own branch: is anything of it lost if the worktree goes? Not when its
        // agent's branch, or any branch, holds it already
        let held = (owned && self.git(path, &["merge-base", "--is-ancestor", &tip, &ours]).is_ok())
            || (made.is_none() && !self.git(path, &["for-each-ref", "--count=1", "--contains", &tip, "--format=%(refname)", "refs/heads/"])?.trim().is_empty());
        let other = out.as_deref().and_then(|r| r.strip_prefix("refs/heads/")).map(String::from);
        if held || (made.is_none() && other.is_some()) {
            return Ok(said);
        }
        let name = self.free_branch(&record.repo, &format!("{}-kept", record.branch))?;
        self.git(path, &["update-ref", "-m", "ekip: kept work not on the agent's branch", &format!("refs/heads/{name}"), &tip, ""])?;
        record.kept.push(name.clone());
        let line = match (&other, &made) {
            (Some(other), _) if !owned => format!("was left with branch {other} out: what was not committed there is kept on branch {name}, and {other} is as it was"),
            (None, _) if !owned => format!("was left on a detached HEAD: what it held is kept on branch {name}"),
            (Some(other), _) => format!("had branch {other} out, not its own: what it left there not committed is kept on branch {name}, and {other} is as it was"),
            (None, Some(_)) => format!("had a detached HEAD, not its branch: its commits there and what it left not committed are kept on branch {name}"),
            (None, None) => format!("had a detached HEAD, not its branch: its commits there are kept on branch {name}"),
        };
        said.push((agent.to_string(), line));
        Ok(said)
    }

    /// Remove this agent's worktree, keeping first whatever it has that its branch does not
    /// (`keep`). Once the worktree is gone the record says so, whatever follows. Its branch
    /// stays when it has commits beyond its base, and goes when it has none; one that cannot
    /// be removed is kept and said. With `forget`, the agent is gone: nothing more is kept for it
    /// here, and its branches with work stay in the repository. Returns what the node says.
    pub fn release(&mut self, agent: &str, why: &str, forget: bool) -> Result<Vec<(String, String)>> {
        self.release_as(agent, why, forget, true)
    }

    fn release_as(&mut self, agent: &str, why: &str, forget: bool, owned: bool) -> Result<Vec<(String, String)>> {
        let Some(mut record) = self.records.get(agent).cloned() else { return Ok(Vec::new()) };
        let mut said = Vec::new();
        // a worktree taken back earlier (at the cap, say) is not removed again: not said so either
        let was = match record.path.is_some() {
            true => format!("its worktree was {why}"),
            false => "it had no worktree by then".to_string(),
        };
        if let Some(path) = record.path.clone() {
            if path.is_dir() && plain_git(&path, &["rev-parse", "--git-dir"]).is_ok() {
                said.extend(self.keep(agent, &mut record, &path, why, owned)?);
                // what was kept is recorded before anything else can fail
                self.records.insert(agent.to_string(), record.clone());
                self.save()?;
            }
            if self.registered(&record.repo, &path)? {
                self.git(&record.repo, &["worktree", "remove", "--force", &path.display().to_string()])?;
            }
            // what git did not take away is the node's own folder, under its state folder
            if path.starts_with(&self.root) || std::fs::canonicalize(&self.root).is_ok_and(|root| path.starts_with(root)) {
                let _ = std::fs::remove_dir_all(&path);
            }
            // its builds go with it: a cache, and one per worktree would otherwise pile up
            if let Some(target) = self.target(agent) {
                let _ = std::fs::remove_dir_all(target);
            }
            // the worktree is gone: the record says so now, whatever follows
            record.path = None;
            self.records.insert(agent.to_string(), record.clone());
            self.save()?;
        }
        let ahead = match &record.base {
            Some(base) => self.git(&record.repo, &["rev-list", "--count", &format!("{base}..refs/heads/{}", record.branch)]).ok().and_then(|n| n.trim().parse::<u64>().ok()),
            None => None,
        };
        let line = match ahead {
            // nothing on it: it goes with its worktree, and is cut again at the next wake
            Some(0) => match self.git(&record.repo, &["branch", "--quiet", "-D", &record.branch]) {
                Ok(_) => {
                    record.base = None;
                    format!("{was}; branch {} had nothing on it and was removed", record.branch)
                }
                Err(e) => format!("{was}; branch {} had nothing on it, and is kept: it could not be removed ({e})", record.branch),
            },
            Some(_) => format!("{was}; branch {} keeps its work", record.branch),
            // its base is not known: not the node's to say what it holds, it is left as it is
            None if !owned => was,
            // taken back earlier with nothing on it, or removed by hand: not said to be kept
            None if self.git(&record.repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", record.branch)]).is_err() => format!("{was}; branch {} is gone", record.branch),
            None => format!("{was}; branch {} is left as it is", record.branch),
        };
        said.push((agent.to_string(), line));
        if forget {
            self.records.remove(agent);
        } else {
            self.records.insert(agent.to_string(), record);
        }
        self.save()?;
        Ok(said)
    }

    /// Take back a worktree of the node's that no record names. No branch is taken as an
    /// agent's and none is moved: what it holds that no branch does goes on a new branch,
    /// `ekip/left-<folder>-kept-<4 hex>`. Nothing is recorded for it after, whatever happens.
    fn take_back_unrecorded(&mut self, repo: &Path, path: &Path, why: &str) -> Result<Vec<(String, String)>> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let key = format!("left-{name}");
        self.records.insert(key.clone(), Record { repo: repo.to_path_buf(), branch: format!("ekip/left-{name}"), base: None, path: Some(path.to_path_buf()), used: 0, kept: Vec::new(), saved: None });
        let done = self.release_as(&key, why, true, false);
        if done.is_err() {
            self.records.remove(&key);
            self.save()?;
        }
        done
    }

    /// At node start no session is open: every worktree still there was left by a node that
    /// stopped, and is taken back to its branch. A folder of the node's that is a worktree and
    /// that no record names is kept on the branch it has out, and removed the same way.
    pub fn clean(&mut self) -> Vec<(String, String)> {
        let mut said = Vec::new();
        for agent in self.live() {
            match self.release(&agent, "removed: a node that stopped left it", false) {
                Ok(lines) => said.extend(lines),
                Err(e) => said.push((agent.clone(), format!("its worktree, left by a node that stopped, could not be removed: {e}"))),
            }
        }
        // paths as the file system has them: the state folder may be reached through a link
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let known: HashSet<PathBuf> = self.records.values().filter_map(|r| r.path.as_deref().map(canonical)).collect();
        let entries = std::fs::read_dir(canonical(&self.root)).into_iter().flatten();
        for entry in entries.flatten() {
            let path = canonical(&entry.path());
            if known.contains(&path) || !path.is_dir() {
                continue;
            }
            let Ok(top) = self.git(&path, &["rev-parse", "--show-toplevel"]) else { continue };
            if canonical(Path::new(top.trim())) != path {
                continue;
            }
            // its repository: the first worktree git lists, its main one, wherever the repository
            // keeps its git folder (`.git` in it, or a separate one)
            let Ok(listed) = self.git(&path, &["worktree", "list", "--porcelain"]) else { continue };
            let Some(repo) = listed.lines().next().and_then(|l| l.strip_prefix("worktree ")).map(PathBuf::from) else { continue };
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match self.take_back_unrecorded(&repo, &path, "removed: a node that stopped left it") {
                Ok(lines) => said.extend(lines),
                Err(e) => said.push((format!("left-{name}"), format!("a worktree left by a node that stopped could not be removed: {e}"))),
            }
        }
        // builds of no worktree there now, the one folder an earlier build shared among them all
        // included: a cache, rebuilt at need
        let live: HashSet<PathBuf> = self.records.keys().filter_map(|a| self.target(a)).collect();
        for entry in std::fs::read_dir(self.state.join("target")).into_iter().flatten().flatten() {
            if !live.contains(&entry.path()) {
                let path = entry.path();
                let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
            }
        }
        said
    }
}

fn save_temp_path(state: &Path) -> PathBuf {
    static SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    state.join(format!("worktrees.json.tmp.{}.{seq}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_makes_a_plain_branch_name() {
        assert_eq!(label_part("Builder of the API!"), "builder-of-the-api");
        assert_eq!(label_part("ünï"), "n");
        assert_eq!(label_part("--"), "agent");
        assert!(label_part(&"x".repeat(60)).len() <= 24);
    }

    #[test]
    fn the_lock_file_is_named() {
        assert_eq!(lock_file("fatal: Unable to create '/r/.git/index.lock': File exists.").as_deref(), Some("/r/.git/index.lock"));
        assert_eq!(lock_file("error: could not lock config file .git/config: File exists").as_deref(), Some(".git/config.lock"));
        assert_eq!(lock_file("fatal: 'x' is a missing but already registered worktree"), None);
    }

    #[test]
    fn git_lock_files_are_told_from_other_refusals() {
        assert!(locked("fatal: Unable to create '/r/.git/index.lock': File exists."));
        assert!(locked("error: could not lock config file .git/config: File exists"));
        assert!(locked("fatal: cannot lock ref 'refs/heads/x': Unable to create '/r/.git/refs/heads/x.lock': File exists."));
        assert!(!locked("fatal: not a git repository"));
        assert!(!locked("fatal: invalid reference: main"));
    }

    #[test]
    fn a_branch_is_named_only_while_it_has_a_worktree_or_a_known_base() {
        let mut record = Record { repo: PathBuf::from("/r"), branch: "ekip/a-0001".into(), base: None, path: None, used: 0, kept: vec![], saved: None };
        assert_eq!(record.branch_now(), None, "a branch removed with its worktree is not there to name");
        record.base = Some("abc".into());
        assert_eq!(record.branch_now(), Some("ekip/a-0001"));
        record.base = None;
        record.path = Some(PathBuf::from("/w"));
        assert_eq!(record.branch_now(), Some("ekip/a-0001"));
    }

    #[test]
    fn save_temp_paths_are_unique_within_a_process() {
        let dir = Path::new("/tmp/ekip-worktree-tmp-test");
        let a = save_temp_path(dir);
        let b = save_temp_path(dir);
        assert_ne!(a, b);
    }

    /// A fresh repository with one commit on `main`, in a folder of its own.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ekip-worktree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        plain_git(&dir, &["init", "--quiet", "-b", "main"]).unwrap();
        plain_git(&dir, &["commit", "--quiet", "--allow-empty", "-m", "first"]).unwrap();
        dir
    }

    #[test]
    fn the_own_branch_is_not_taken_for_another_when_a_tag_has_its_name() {
        let dir = repo("tag");
        plain_git(&dir, &["checkout", "--quiet", "-b", "ekip/fen-0001"]).unwrap();
        plain_git(&dir, &["tag", "ekip/fen-0001"]).unwrap();
        assert_eq!(out_instead(&dir, "ekip/fen-0001"), None);
        assert_eq!(out_instead(&dir, "ekip/other").as_deref(), Some("the branch ekip/fen-0001"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cargo_toml_in_a_subfolder_counts_once_git_tracks_it() {
        let dir = repo("cargo");
        assert!(!has_cargo(&dir));
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/Cargo.toml"), "[package]\n").unwrap();
        assert!(!has_cargo(&dir), "an untracked one does not count");
        plain_git(&dir, &["add", "sub/Cargo.toml"]).unwrap();
        assert!(has_cargo(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_way_git_says_a_lock_is_held_is_told_alone() {
        for said in ["x.lock: file exists", "unable to create x.lock", "x.lock unable to lock", "x.lock is locked"] {
            assert!(locked(said), "{said}");
        }
        assert!(!locked("a file exists"), "a refusal that names no lock file is not a held lock");
        assert!(!locked("x.lock is fine"));
        assert!(locked("worktree is locked"));
        assert!(!locked("the branch is locked"), "locked, but not a worktree");
        assert!(!locked("a worktree is here"));
    }

    #[test]
    fn the_repository_of_a_folder_is_its_top_unless_that_checkout_ignores_the_folder() {
        let dir = repo("repo-of");
        let top = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(repo_of(&dir), Some(top.clone()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(repo_of(&dir.join("sub")), Some(top.clone()), "a folder the checkout does not ignore");
        std::fs::create_dir_all(dir.join("kept")).unwrap();
        std::fs::write(dir.join(".gitignore"), "kept/\n").unwrap();
        assert_eq!(repo_of(&dir.join("kept")), None, "an ignored folder is not in the checkout");
        assert_eq!(repo_of(&dir.join("nowhere")), None, "a folder that is not there");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
