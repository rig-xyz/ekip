//! Bodies and habitats, as interfaces, with the plain one of each.
//!
//! A body is something the kernel can open with a digest, the address of its MCP server and a
//! token, in a habitat, and that ends. A habitat is a folder a body runs in, with a policy.
//! Built here: a body that runs a command as a child process, and a habitat that is a plain
//! folder. A harness driven over ACP is in `acp.rs` and a sealed sandbox in `seal.rs`; they
//! implement the same two traits, and nothing else in the crate knows which body or habitat it
//! has. What a node may run, and with what, is a `Spec`: one entry of `bodies.json`.

use crate::store::Store;
use crate::{bad, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// What a body is opened with.
#[derive(Clone)]
pub struct Opening<'a> {
    /// The agent's identity.
    pub agent: &'a str,
    /// The id of the wake record, which names the session.
    pub wake: &'a str,
    /// The digest, as the JSON the kernel stored.
    pub digest: &'a str,
    /// Where the kernel's calls are: a Streamable HTTP MCP endpoint on this machine.
    pub mcp_url: &'a str,
    /// The bearer token of this session, and of no other.
    pub token: &'a str,
    /// What the node adds to the body's environment: where this session's egress proxy is, and
    /// the credentials the body's configuration names. Never printed.
    pub env: &'a BTreeMap<String, String>,
    /// The sessions just before this one that did not take up their digest: what they were
    /// shown is in this digest again, and a harness's prompt says so. Not in the stored digest.
    pub untaken: &'a [crate::agent::Untaken],
}

/// Printed, an opening does not show its token: a log line must never hold a live one.
impl std::fmt::Debug for Opening<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opening").field("agent", &self.agent).field("wake", &self.wake).field("mcp_url", &self.mcp_url).field("digest", &format_args!("{} bytes", self.digest.len())).field("token", &"<not shown>").field("env", &format_args!("{} variables, not shown", self.env.len())).finish()
    }
}

/// How a session's body was over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ended {
    pub ok: bool,
    /// For whoever runs the node: an exit status, the end of what the body wrote to standard error.
    pub detail: String,
    /// What the session used, as whole numbers by name, when the body knows: `turns`,
    /// `tokens`, `ms`, `cost` in millionths of a dollar. It goes into the close record.
    pub usage: BTreeMap<String, u64>,
    /// The body ended itself because a cap of its own was spent: the session closes as capped.
    pub capped: bool,
    /// What the body did besides calling the kernel, as its harness reported it. The node
    /// stores it as an item and the close record names it. Nothing in it is the kernel's
    /// own observation.
    pub trace: Option<serde_json::Value>,
    /// What the kernel's own code around the body saw of the session, as opposed to what
    /// the harness said: for an ACP body, each request for permission and its answer. The
    /// node stores it beside what it saw itself.
    pub observed: Option<serde_json::Value>,
    /// The last thing the session said, when its harness reports it. The node sends it to the
    /// agent's spawner when the session wrote nothing the spawner can read.
    pub said: Option<String>,
    /// The harness said it is not signed in. Recorded as a boolean in the
    /// reported trace, with no credential or diagnostic text.
    pub signed_out: bool,
}

impl Ended {
    pub fn new(ok: bool, detail: impl Into<String>) -> Ended {
        Ended { ok, detail: detail.into(), ..Ended::default() }
    }
}

/// The last observable ACP event, independent of the text or arguments it carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Thinking,
    Writing,
    Tool,
    ToolDone,
    ToolFailed,
}

/// Provisional session state. Only written to live.json, never to a signed record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub phase: Option<Phase>,
    pub context_used: Option<u64>,
    pub context_window: Option<u64>,
}

/// Live activity snapshot of a running session, updated as the harness emits tool calls
/// and turns. Kept outside the log (in the node's state folder) for real-time TUI/UI display.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub progress: Progress,
    pub turns: u64,
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// How long a body that was asked to end has before the node stops it. It is longer than all a
/// session over ACP takes to end by itself, with a harness that answers nothing: five seconds
/// for its turn, two for its session to close and two for it to exit.
pub const WIND_DOWN_MS: u64 = 10_000;

/// A body that is running. The node asks it whether it is over; it never blocks the node.
pub trait Running: Send {
    /// `Some` once the body is over, and from then on.
    fn poll(&mut self) -> Option<Ended>;
    /// End it now. `poll` says when it is gone.
    fn stop(&mut self);
    /// Its time is over: ask it to end its own turn, when it is a body that can be asked. It
    /// then has `WIND_DOWN_MS` before the node stops it. False, and it is stopped at once.
    fn wind_down(&mut self) -> bool {
        false
    }
    /// How much of a cap of its own the body has spent, as spent and cap, when it has one and
    /// knows: the node warns the session when most of it is gone.
    fn spent(&self) -> Option<(u64, u64)> {
        None
    }
    /// How long, in milliseconds, since the body last did or said anything, when it can tell.
    /// The node counts the session's tool calls itself; a body that sees more (a harness's
    /// updates and tool results) says so here, and the session is stalled only when both are quiet.
    fn idle_ms(&self) -> Option<u64> {
        None
    }
    /// Tokens the session has used so far, as the body counts them, when it can tell: the
    /// day's budget is held against what open sessions use.
    fn tokens(&self) -> Option<u64> {
        None
    }
    /// A live estimate for the daily budget. Bodies without detail retain their total.
    fn budget_tokens(&self, _basis: crate::usage::Basis) -> Option<u64> {
        self.tokens()
    }
    /// Current live activity of this session while it is open.
    fn activity(&self) -> Option<Activity> {
        None
    }
}

pub trait Body: Send {
    fn open(&self, opening: &Opening, habitat: &dyn Habitat) -> Result<Box<dyn Running>>;
}

/// What a habitat lets a body reach. A body entry may name one (`habitat` in `bodies.json`);
/// an entry that does not takes the node's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// A folder and nothing enforced, with a cleared environment and the folder as its home.
    /// For scripted test agents. Not offered to people: they choose open or sealed.
    #[default]
    Plain,
    /// The operating system confines the body to its folder, a temporary folder, the kernel's
    /// calls and the hosts its configuration lists. See `seal.rs`.
    Sealed,
    /// The body runs as the person who runs the node: the node's own environment, the person's
    /// home, their sign-ins, settings and connectors. Nothing is confined. Its working folder is
    /// the swarm's project; its own folder is a scratch folder, never the person's home.
    Open,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Plain => "plain",
            Profile::Sealed => "sealed",
            Profile::Open => "open",
        }
    }
}

pub trait Habitat: Send {
    /// What the node names this habitat by: the agent's record.
    fn id(&self) -> &str;
    fn folder(&self) -> &Path;
    fn profile(&self) -> Profile;
    /// The folder a session works in: its current folder. The habitat's own folder, except
    /// for an open habitat, which works in the swarm's project.
    fn workdir(&self) -> &Path {
        self.folder()
    }
    /// The branch the session works on, when its working folder is a worktree of its own.
    fn branch(&self) -> Option<&str> {
        None
    }
    /// What its worktree has out instead of `branch`, when that is not the branch: another
    /// branch, or a detached HEAD.
    fn branch_out(&self) -> Option<&str> {
        None
    }
    /// A folder for what a session throws away, when the habitat has one of its own.
    fn tmp(&self) -> Option<&Path> {
        None
    }
    /// A command that will run inside this habitat with exactly this environment. Whatever
    /// confines the body wraps it here: a sandbox is a habitat whose `command` is the wrapper.
    fn command(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<Command>;
}

/// A habitat that is a plain folder.
pub struct Folder {
    id: String,
    path: PathBuf,
}

impl Folder {
    pub fn new(id: &str, path: PathBuf) -> Result<Folder> {
        // a body can take its folder away and leave a link: the node does not work through one
        if !crate::inside::is_folder(&path)? {
            std::fs::create_dir_all(&path)?;
        }
        Ok(Folder { id: id.to_string(), path })
    }
}

impl Habitat for Folder {
    fn id(&self) -> &str {
        &self.id
    }
    fn folder(&self) -> &Path {
        &self.path
    }
    fn profile(&self) -> Profile {
        Profile::Plain
    }
    fn command(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<Command> {
        let Some((program, args)) = argv.split_first() else { return bad("a body's command is empty") };
        let mut command = Command::new(program);
        // nothing inherited: the environment is what is listed, and nothing else
        command.args(args).current_dir(&self.path).env_clear().envs(env);
        Ok(command)
    }
}

/// An open habitat: the body runs as the person, with the node's own environment, and works in
/// the swarm's project. Its own folder is a scratch folder beside the other agents' folders,
/// never the person's home: what the node writes for a session, and what `emit` and `fetch`
/// read and write by path, is there.
///
/// An agent whose entry says it writes works in a git worktree of its own instead, on a
/// branch of its own (`worktree.rs`): `work` is then that worktree, and `branch` its branch;
/// `out` is what the worktree has out instead, when it is not that branch.
pub struct Open {
    id: String,
    path: PathBuf,
    work: PathBuf,
    branch: Option<String>,
    out: Option<String>,
}

impl Open {
    pub fn new(id: &str, path: PathBuf, work: PathBuf) -> Result<Open> {
        if !crate::inside::is_folder(&path)? {
            std::fs::create_dir_all(&path)?;
        }
        Ok(Open { id: id.to_string(), path, work, branch: None, out: None })
    }

    /// The same, working in a worktree of its own on this branch, which has `out` out instead
    /// when it is not that branch.
    pub fn on_branch(self, branch: String, out: Option<String>) -> Open {
        Open { branch: Some(branch), out, ..self }
    }
}

impl Habitat for Open {
    fn id(&self) -> &str {
        &self.id
    }
    fn folder(&self) -> &Path {
        &self.path
    }
    fn workdir(&self) -> &Path {
        &self.work
    }
    fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }
    fn branch_out(&self) -> Option<&str> {
        self.out.as_deref()
    }
    fn profile(&self) -> Profile {
        Profile::Open
    }
    fn command(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<Command> {
        let Some((program, args)) = argv.split_first() else { return bad("a body's command is empty") };
        let mut command = Command::new(program);
        // the environment is the node's own, as `environment` built it, and nothing else
        command.args(args).current_dir(&self.work).env_clear().envs(env);
        Ok(command)
    }
}

/// Variables of the node's own environment that an open session does not inherit: Claude
/// Code marks the programs it starts with this one, and refuses to start inside a session it
/// believes is its own.
const NOT_INHERITED: [&str; 3] = ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SSE_PORT"];

/// The whole environment a body is started with: what every body's starts from
/// (`base_env`), then the entry's variables, then what the node adds for the session. For an
/// open habitat the start is the node's own environment, and a `PATH` the entry names is put
/// after the person's, so that the person's own programs are found first.
pub fn environment(habitat: &dyn Habitat, entry: &BTreeMap<String, String>, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = base_env(habitat);
    let inherited_path = env.get("PATH").cloned().filter(|_| habitat.profile() == Profile::Open);
    env.extend(entry.clone());
    if let (Some(mine), Some(theirs)) = (inherited_path, entry.get("PATH")) {
        let mut parts: Vec<&str> = mine.split(':').filter(|p| !p.is_empty()).collect();
        for part in theirs.split(':') {
            if !part.is_empty() && !parts.contains(&part) {
                parts.push(part);
            }
        }
        env.insert("PATH".to_string(), parts.join(":"));
    }
    env.extend(extra.clone());
    env
}

/// A body that runs a command as a child process, in a process group of its own, so that
/// stopping the body stops whatever it started. The child gets one JSON object on standard
/// input, `{"mcp":{"url":..,"token":..},"agent":..,"wake":..,"digest":{..}}`, and an environment
/// of `PATH`, `HOME` (the habitat's folder) and what the body's configuration lists. The token
/// is not in the environment, where other processes of the account could read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandBody {
    pub command: Vec<String>,
    /// Variables set for the child, with their values. Nothing of the node's own environment
    /// reaches the child unless it is written here.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// What every body's environment starts from: a `PATH`, the habitat as `HOME`, and, when the
/// habitat has a temporary folder of its own, the names programs look for one under. Nothing
/// of the node's own environment is in it, except for an open habitat, whose environment is
/// the node's own, with the person's `HOME`.
pub fn base_env(habitat: &dyn Habitat) -> BTreeMap<String, String> {
    if habitat.profile() == Profile::Open {
        return std::env::vars().filter(|(name, _)| !NOT_INHERITED.contains(&name.as_str())).collect();
    }
    let mut env = BTreeMap::from([("PATH".to_string(), DEFAULT_PATH.to_string()), ("HOME".to_string(), habitat.folder().display().to_string())]);
    if let Some(tmp) = habitat.tmp() {
        env.insert("TMPDIR".to_string(), tmp.display().to_string());
        // zsh does not read TMPDIR: it writes a here-document where this says
        env.insert("TMPPREFIX".to_string(), tmp.join("zsh").display().to_string());
        // `/usr/bin/git` and its kin are stand-ins that look for the developer tools where the
        // owner's Xcode is, which a sealed body cannot read: they are told where the tools
        // that the profile does let it read are
        if Path::new(DEVELOPER_TOOLS).is_dir() {
            env.insert("DEVELOPER_DIR".to_string(), DEVELOPER_TOOLS.to_string());
        }
    }
    env
}

/// Where Apple's command line tools are when they are installed apart from Xcode.
pub const DEVELOPER_TOOLS: &str = "/Library/Developer/CommandLineTools";

/// Start a body's command as the leader of a session of its own: a process group of its own,
/// so that stopping the body stops whatever it started, and no controlling terminal, so that
/// `/dev/tty` is not the terminal the node was started from.
pub fn detached(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is one system call, safe to make between fork and exec: it touches
        // no memory and takes no lock. It cannot fail for a child that was just forked, which
        // leads no group yet.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
}

/// The `PATH` a child gets when its body's configuration sets none.
pub const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// How much of a child's standard error the node keeps, from the end, and how much more of it, to
/// know what that end belongs to.
const STDERR_KEPT: usize = 2048;
const STDERR_BEFORE: usize = 6144;

/// The end of what a process wrote on its error output. What stands before it may have been the
/// beginning of a credential, or the name that says one follows, so it starts at a whole line, and
/// at one that belongs to no name above it. When there is none, this says so.
#[derive(Default)]
pub(crate) struct Tail {
    kept: Vec<u8>,
    dropped: bool,
}

impl Tail {
    pub(crate) fn add(&mut self, bytes: &[u8]) {
        self.kept.extend_from_slice(bytes);
        let over = self.kept.len().saturating_sub(STDERR_KEPT + STDERR_BEFORE);
        self.dropped |= over > 0;
        self.kept.drain(..over);
    }
    pub(crate) fn text(&self) -> String {
        let all = String::from_utf8_lossy(&self.kept);
        if !self.dropped && all.len() <= STDERR_KEPT {
            return all.trim().to_string();
        }
        let named = crate::guard::named_in(&all);
        let mut lines = all.match_indices('\n').map(|(at, _)| at + 1).filter(|at| at + STDERR_KEPT >= all.len() && !all[*at..].trim().is_empty()).peekable();
        if lines.peek().is_none() {
            return "what it said is one long line, left out since a credential in it could not be told".to_string();
        }
        match lines.find(|at| !named.iter().any(|(from, to)| from <= at && at < to)) {
            Some(at) => all[at..].trim().to_string(),
            None => "the end of what it said is left out, since it may belong to a credential".to_string(),
        }
    }
}

impl Body for CommandBody {
    fn open(&self, opening: &Opening, habitat: &dyn Habitat) -> Result<Box<dyn Running>> {
        let env = environment(habitat, &self.env, opening.env);
        let mut command = habitat.command(&self.command, &env)?;
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        detached(&mut command);
        let mut child = command.spawn().map_err(|e| Error::Bad(format!("the body's command could not be started: {e}")))?;
        let digest: serde_json::Value = serde_json::from_str(opening.digest)?;
        let input = serde_json::json!({ "mcp": { "url": opening.mcp_url, "token": opening.token }, "agent": opening.agent, "wake": opening.wake, "digest": digest }).to_string();
        // a child that does not read must not block the node: each pipe has its own thread
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                let _ = stdin.write_all(input.as_bytes());
            });
        }
        let stderr = Arc::new(Mutex::new(Tail::default()));
        if let Some(mut pipe) = child.stderr.take() {
            let kept = stderr.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    kept.lock().unwrap_or_else(|p| p.into_inner()).add(&chunk[..n]);
                }
            });
        }
        Ok(Box::new(RunningChild { child, stderr, ended: None }))
    }
}

struct RunningChild {
    child: Child,
    stderr: Arc<Mutex<Tail>>,
    ended: Option<Ended>,
}

impl Running for RunningChild {
    fn poll(&mut self) -> Option<Ended> {
        if self.ended.is_none() {
            match self.child.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) => {
                    let said = self.stderr.lock().unwrap_or_else(|p| p.into_inner()).text();
                    let detail = if said.is_empty() { status.to_string() } else { format!("{status}: {said}") };
                    self.ended = Some(Ended::new(status.success(), detail));
                }
                Err(e) => self.ended = Some(Ended::new(false, e.to_string())),
            }
        }
        self.ended.clone()
    }
    fn stop(&mut self) {
        self.kill();
    }
}

impl RunningChild {
    /// End the child and everything in its process group: a harness starts processes of its
    /// own, and they are not to outlive the session.
    fn kill(&mut self) {
        // once the child has been waited for its pid is no longer ours, and may be another's
        if self.ended.is_some() {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `kill` takes two integers and touches no memory. The group is the one this
        // body made for its child, named by the child's pid, which is still ours: it has not
        // been waited for.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        // a body does not outlive the node's interest in it
        if self.ended.is_none() {
            self.kill();
            let _ = self.child.wait();
        }
    }
}

// ---------------------------------------------------------------- what the node keeps about them

/// Which harness an ACP body is: what it is told at `session/new` beyond the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
    /// Antigravity's own ACP server, `agy acp`.
    Agy,
}

/// What a session of a body may spend before the body ends it. Each is optional.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Steps of the model, as the harness reports them: one for each tool call, and one more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    /// Tokens, as the harness reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// The stall limit: milliseconds, while the machine is awake, a session may go without a
    /// tool call or any output before it is warned and then ended. Not a limit on its length:
    /// a session that keeps working is never ended for how long it has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// Milliseconds, while the machine is awake, that an ACP harness has to answer when it is
    /// started, and again when its session is opened. Default: one minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
}

impl Limits {
    /// What the entry of a harness starts with: a thousand turns, a backstop, and half an hour
    /// without a sign of life, so that a session may build a project and run its tests.
    pub fn of_a_harness() -> Limits {
        Limits { turns: Some(1_000), ms: Some(30 * 60 * 1_000), ..Limits::default() }
    }

    fn none(&self) -> bool {
        *self == Limits::default()
    }
}

/// One entry of `bodies.json`: a body this node may run, and what its habitat lets it reach.
/// Exactly one of `command` and `acp` is set. `command` is a program handed its opening on
/// standard input. `acp` is a program that speaks the Agent Client Protocol on standard input
/// and output: a harness, through its adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acp: Vec<String>,
    /// Variables set for the body, with their values.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// For an ACP body: which harness it is. Absent: the protocol and nothing more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Harness>,
    /// For an ACP body: the model its sessions use, by the harness's own name for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// For an ACP body: reasoning/thinking effort level (`low`, `medium`, `high`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Limits::none")]
    pub caps: Limits,
    /// For an ACP body: the harness's own tools its sessions may use, by the harness's names
    /// for them. Where the harness can be told, it is given these and no other; a request
    /// for permission for any other is refused; and where the harness says which tools it
    /// has, a session whose harness has others is ended. The kernel's tools are always
    /// allowed. Empty: no limit, and nothing checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Hosts the body reaches its model at, `host` (port 443) or `host:port`. In a sealed
    /// habitat the egress proxy opens these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_hosts: Vec<String>,
    /// Hosts it may reach besides. A body that has any starts every session tainted: it can
    /// read what is outside.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_hosts: Vec<String>,
    /// What a sealed habitat lets it read and run besides the system and its own folder: the
    /// harness and its runtime.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<PathBuf>,
    /// Credentials handed to the body as variables: the variable, and the name of a secret
    /// kept on this node with `secret set`. The one known exception to "no credential in a
    /// sandbox": a harness's own model login.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_env: BTreeMap<String, String>,
    /// Credentials handed to the body as files, for the length of a session: a path inside the
    /// habitat, and the name of a secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_files: BTreeMap<String, String>,
    /// Paths inside the habitat that the node removes when a session closes, and when it
    /// starts: where a harness writes down the sign-in it was handed as a variable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forget: Vec<String>,
    /// For an ACP body whose harness takes MCP servers over standard input and output only:
    /// the program it is given to start, which passes each message to the kernel's server
    /// (`src/bin/bridge.rs`). A sealed habitat lets the body read and run it. A harness that
    /// takes a server over HTTP is given the kernel's address and this is not used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<PathBuf>,
    /// A sealed habitat lets the body listen on ports of this machine's loopback address: for
    /// a harness that keeps a server of its own for its parts to talk to. It connects to
    /// nothing more for it. See `seal::Policy::listen`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub listen: bool,
    /// Strict taint: a session of this body starts tainted when it listens, or when its
    /// harness is Antigravity, as in step 3a. Off by default: those start clean. A body that
    /// may reach other hosts starts tainted either way. See `starts_tainted`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict_taint: bool,
    /// Step 4: the body reaches its model through the node's model proxy, which holds the
    /// credential, counts every call and keeps the day under its ceiling. The body is given
    /// no credential: in the values of `env`, `{model_proxy}` becomes the proxy's address and
    /// `{stand_in}` a word for this session that the proxy takes in the credential's place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered: Option<crate::model::Route>,
    /// The folder the swarm was started in, for a body that is to look at it: a sealed
    /// habitat lets it read the folder, write nothing there and run nothing from it, and
    /// keeps from it what is private there by name. See `seal::Policy::project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    /// The habitat its sessions run in: `open` or `sealed`. Absent, as in every entry written
    /// before it was a field: the node's, which `ekip up` and `ekip serve` take from `--open`
    /// (the default) or `--sealed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub habitat: Option<Profile>,
    /// Its agents write in the project: an open session of it works in a git worktree of its
    /// own, on a branch of its own (`worktree.rs`). Absent: it reads the project, and an open
    /// session works in the project folder itself. Means nothing for a sealed or plain body.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub writes: bool,
}

/// Variables a harness's sealed entry sets that an open session does not get: they switch off
/// the person's own connectors or what the harness fetches for them, force a way of signing
/// in, or point the harness at the system's file of authorities, which a sandbox needs and the
/// person's own setup does not.
pub const SEALED_ONLY_ENV: [&str; 4] = ["ENABLE_CLAUDEAI_MCP_SERVERS", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "DEFAULT_AUTH_REQUEST", "SSL_CERT_FILE"];

impl Spec {
    /// The habitat a session of this entry runs in, on a node whose own is `node`. An entry
    /// that names none takes the node's, except on an open node an entry plainly written for a
    /// sandbox (see `made_for_sandbox`): that one runs sealed, so that a swarm made before
    /// agents ran open does not hand its credentials' place to the person's own sign-in.
    pub fn profile(&self, node: Profile) -> Profile {
        match self.habitat {
            Some(own) => own,
            None if node == Profile::Open && self.made_for_sandbox() => Profile::Sealed,
            None => node,
        }
    }

    /// Does this entry name what only a sealed session uses: a credential to hand, a route
    /// through the model proxy, paths to forget, or a list of tools?
    pub fn made_for_sandbox(&self) -> bool {
        !self.secret_env.is_empty() || !self.secret_files.is_empty() || self.metered.is_some() || !self.forget.is_empty() || !self.tools.is_empty()
    }

    /// The entry with no model named, so that its harness's own default applies: for an open
    /// entry the person writes without `--model`.
    pub fn without_model(mut self) -> Spec {
        self.model = None;
        if let Some(raw) = self.env.get("CODEX_CONFIG") {
            if let Ok(mut config) = serde_json::from_str::<serde_json::Value>(raw) {
                if let Some(all) = config.as_object_mut() {
                    all.remove("model");
                }
                self.env.insert("CODEX_CONFIG".to_string(), config.to_string());
            }
        }
        self
    }

    /// Is a session of this entry open, on a node whose own habitat is `node`?
    pub fn is_open(&self, node: Profile) -> bool {
        self.profile(node) == Profile::Open
    }

    /// The entry as an open session runs it. Nothing of what a sealed entry forces on the
    /// harness is kept: no credential is handed (the harness uses the sign-in the person's own
    /// configuration has), nothing is removed when the session closes, no list of tools limits
    /// it, its model is not routed through the model proxy, and the variables that switch off
    /// the person's connectors or force a sign-in are dropped. For Codex, its configuration
    /// keeps the model and the effort, and the one setting that shows the kernel's tools at once;
    /// web search and apps are left as the person has them. What a sandbox needs (folders to
    /// read, hosts, ports) is kept in the entry and means nothing here.
    pub fn opened(&self) -> Spec {
        let mut out = self.clone();
        out.habitat = Some(Profile::Open);
        out.secret_env.clear();
        out.secret_files.clear();
        out.forget.clear();
        out.tools.clear();
        out.metered = None;
        out.strict_taint = false;
        if let Some(raw) = out.env.get("CODEX_CONFIG") {
            if let Ok(mut config) = serde_json::from_str::<serde_json::Value>(raw) {
                if let Some(all) = config.as_object_mut() {
                    all.remove("web_search");
                    all.remove("openai_base_url");
                    if let Some(features) = all.get_mut("features").and_then(serde_json::Value::as_object_mut) {
                        features.remove("apps");
                    }
                }
                out.env.insert("CODEX_CONFIG".to_string(), config.to_string());
            }
        }
        // what the model proxy would have filled in goes too: the stand-in and the address
        out.env.retain(|name, value| !SEALED_ONLY_ENV.contains(&name.as_str()) && !value.contains("{model_proxy}") && !value.contains("{stand_in}"));
        out
    }

    /// Return a copy of this spec with optional per-agent `model` and `effort` overrides applied.
    /// Keeps sandbox, proxy, tools, caps, and credentials strictly unchanged.
    pub fn with_overrides(&self, model: Option<&str>, effort: Option<&str>) -> Spec {
        let mut out = self.clone();
        if let Some(m) = model {
            out.model = Some(m.to_string());
            if let Some(raw) = out.env.get("CODEX_CONFIG") {
                if let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(raw) {
                    cfg["model"] = serde_json::json!(m);
                    out.env.insert("CODEX_CONFIG".to_string(), cfg.to_string());
                }
            }
        }
        if let Some(e) = effort {
            out.effort = Some(e.to_string());
            if let Some(raw) = out.env.get("CODEX_CONFIG") {
                if let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(raw) {
                    cfg["model_reasoning_effort"] = serde_json::json!(e);
                    out.env.insert("CODEX_CONFIG".to_string(), cfg.to_string());
                }
            }
        }
        out
    }

    /// A command as a body, as step 2a had it.
    pub fn command(command: Vec<String>, env: BTreeMap<String, String>) -> Spec {
        Spec { command, env, ..Spec::default() }
    }

    /// The command line, of either kind.
    pub fn argv(&self) -> &[String] {
        if self.acp.is_empty() {
            &self.command
        } else {
            &self.acp
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.command.is_empty() == self.acp.is_empty() {
            return bad("a body is a command or an ACP agent: exactly one of \"command\" and \"acp\"");
        }
        if self.acp.is_empty() && (self.harness.is_some() || self.model.is_some() || !self.tools.is_empty() || self.bridge.is_some()) {
            return bad("only an ACP body has a harness, a model, a list of tools and a bridge");
        }
        if self.bridge.as_ref().is_some_and(|bridge| !bridge.is_absolute()) {
            return bad("a bridge is a program named by its full path");
        }
        for path in self.secret_files.keys().chain(&self.forget) {
            if !crate::inside::plain(path) {
                return Err(Error::Bad(format!("a secret file is named by a path inside the habitat, and \"{path}\" is not")));
            }
        }
        if self.habitat == Some(Profile::Open) && (!self.secret_env.is_empty() || !self.secret_files.is_empty() || self.metered.is_some()) {
            return bad("an open body is handed no credential and is not routed through the model proxy: it signs in as the person does. Seal it (`--sealed`) to hand it one");
        }
        if let Some(route) = &self.metered {
            route.check()?;
            if self.secret_env.values().chain(self.secret_files.values()).any(|name| *name == route.secret) {
                return Err(Error::Bad(format!("the secret \"{}\" is the model's credential, which the proxy holds: it is not handed to the body as well", route.secret)));
            }
        }
        for host in self.model_hosts.iter().chain(&self.other_hosts) {
            if !crate::proxy::well_formed(host) {
                return Err(Error::Bad(format!("\"{host}\" is not a host: a name or an address, with a port or none, and nothing else")));
            }
        }
        Ok(())
    }

    /// What `check` cannot see from the entry alone, looked at when a person writes one, so
    /// that a mistake is said then and not when a session opens: the program is a file named
    /// by its full path, and each folder a sealed body may read is there and is not one that
    /// holds much besides what a body needs.
    pub fn check_on_disk(&self) -> Result<()> {
        self.check()?;
        let program = Path::new(&self.argv()[0]);
        if !program.is_absolute() || !program.is_file() {
            return Err(Error::Bad(format!("a body's program is a file named by its full path, and \"{}\" is not", program.display())));
        }
        if let Some(bridge) = self.bridge.as_ref().filter(|bridge| !bridge.is_file()) {
            return Err(Error::Bad(format!("a bridge is a program, and \"{}\" is not a file", bridge.display())));
        }
        for root in &self.read {
            let real = std::fs::canonicalize(root).map_err(|e| Error::Bad(format!("{}: {e}", root.display())))?;
            if !root.is_absolute() {
                return Err(Error::Bad(format!("what a body may read is named by its full path, and \"{}\" is not", root.display())));
            }
            if let Some(why) = crate::seal::wide(&real) {
                return Err(Error::Bad(format!("a body is not let read {}: {why}", root.display())));
            }
        }
        // step 6b: a project is read whole, so a wide one is refused as a root is
        if let Some(project) = &self.project {
            let real = std::fs::canonicalize(project).map_err(|e| Error::Bad(format!("{}: {e}", project.display())))?;
            if let Some(why) = crate::seal::wide(&real) {
                return Err(Error::Bad(format!("a body is not let read {}: {why}", project.display())));
            }
        }
        Ok(())
    }

    /// Everything a sealed habitat lets the body read and run besides the system and its own
    /// folder: what its entry lists, and its bridge.
    pub fn reads(&self) -> Vec<PathBuf> {
        self.read.iter().chain(&self.bridge).cloned().collect()
    }

    /// Does every sealed session of this body start tainted? Then why, in a few words.
    ///
    /// Taint is per event and per session (step 5): a session is tainted from its start only
    /// when its body can read what nobody stamped by a way the kernel cannot see, and what it
    /// writes is marked. Nothing is kept about its folder.
    ///
    /// A body that may reach hosts besides its model's always does. A body that listens, and
    /// an Antigravity body, start clean, unless a person asked for strict taint on the entry.
    pub fn starts_tainted(&self) -> Option<&'static str> {
        self.starts_tainted_in(false, false)
    }

    /// The same, for a session that is open or not, on a node that runs both open and sealed
    /// bodies (`mixed`) or not. On a mixed node every open session starts tainted: it runs as
    /// the person and can read anything by ways the kernel does not see, and what it writes is
    /// then never taken for clean by a sealed agent. On a node whose bodies are all open, taint
    /// binds nobody, and an open session starts clean.
    pub fn starts_tainted_in(&self, open: bool, mixed: bool) -> Option<&'static str> {
        if open {
            return mixed.then_some("it is open, on a node that also runs sealed agents: it runs as you and can read what is outside by ways the kernel does not see");
        }
        if !self.other_hosts.is_empty() {
            return Some("it may reach hosts besides its model's");
        }
        if !self.strict_taint {
            return None;
        }
        // What listens can be written to by any program outside the sandbox: a page in the
        // owner's browser can send a request to a port of this machine.
        if self.listen {
            return Some("strict taint: it may listen on this machine, where a program outside its sandbox can write to it");
        }
        // Antigravity says of itself that it can search the web, and the search runs at its
        // model's host, where no sandbox and no proxy reaches.
        if self.harness == Some(Harness::Agy) {
            return Some("strict taint: its harness has a web search that runs at its model's host, which nothing here sees");
        }
        None
    }

    /// What a person should know about this entry and taint, when it starts clean but could
    /// read what nobody stamped: said when the entry is written, never stored.
    pub fn unseen_reading(&self) -> Option<&'static str> {
        if self.starts_tainted().is_some() {
            return None;
        }
        if self.listen {
            return Some("it listens on this machine, and a program outside its sandbox can write to it; its sessions start clean. `--strict-taint` marks them");
        }
        if self.harness == Some(Harness::Agy) {
            return Some("its harness has a web search at its model's host that nothing here sees; its sessions start clean. `--strict-taint` marks them");
        }
        None
    }

    /// Does the body reach a model by a way the proxy does not count? Then while there is a
    /// ceiling it does not run.
    pub fn uncounted(&self) -> bool {
        self.metered.is_none() && (self.harness.is_some() || !self.model_hosts.is_empty())
    }

    /// Every host the body may reach.
    pub fn hosts(&self) -> Vec<String> {
        self.model_hosts.iter().chain(&self.other_hosts).cloned().collect()
    }

    /// The body, ready to open.
    pub fn body(&self) -> Result<Box<dyn Body>> {
        self.check()?;
        if self.acp.is_empty() {
            Ok(Box::new(CommandBody { command: self.command.clone(), env: self.env.clone() }))
        } else {
            Ok(Box::new(crate::acp::AcpBody::new(self)))
        }
    }
}

/// The bodies configured on this node, by name: a file `bodies.json` in the node's state
/// folder. It is there, and not in the swarm's folder, because it says which commands the node
/// runs, what they may reach and which credentials they are handed: nothing an agent can write
/// to may decide that.
pub fn bodies(store: &Store) -> Result<BTreeMap<String, Spec>> {
    match std::fs::read_to_string(store.state.join("bodies.json")) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_bodies(store: &Store, bodies: &BTreeMap<String, Spec>) -> Result<()> {
    for spec in bodies.values() {
        spec.check()?;
    }
    let tmp = store.state.join(format!("bodies.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(bodies)?)?;
    Ok(std::fs::rename(&tmp, store.state.join("bodies.json"))?)
}

/// Which habitats the entries of a node run in, on a node whose own is `node`: whether any is
/// open, and whether any is not. A node with both is mixed.
pub fn kinds(bodies: &BTreeMap<String, Spec>, node: Profile) -> (bool, bool) {
    let open = bodies.values().any(|spec| spec.is_open(node));
    let other = bodies.values().any(|spec| !spec.is_open(node));
    (open, other)
}

/// What `ekip holds` and the cockpit say on a node where any body runs open.
pub const HOLDS_SEALED_ONLY: &str = "Holds bind sealed agents only: an open agent runs as you and can act without one.";

/// The habitat the node of this swarm last ran with, which entries that name none take: kept
/// in the state folder when `up` or `serve` starts, so that a command that runs no node
/// (`share`, `join`, `holds`) knows it. None: no node ran here since this was kept.
pub fn node_habitat(store: &Store) -> Option<Profile> {
    let text = std::fs::read_to_string(store.state.join("habitat")).ok()?;
    serde_json::from_str(&format!("\"{}\"", text.trim())).ok()
}

pub fn set_node_habitat(store: &Store, profile: Profile) -> Result<()> {
    std::fs::create_dir_all(&store.state)?;
    let tmp = store.state.join(format!("habitat.tmp{}", std::process::id()));
    std::fs::write(&tmp, profile.as_str())?;
    Ok(std::fs::rename(&tmp, store.state.join("habitat"))?)
}

/// Open by default, slice 3: why a configure request that names a habitat is refused.
pub const CONFIGURE_NAMES_HABITAT: &str = "a configure request cannot name a habitat: it cannot open a body or change how one runs. A person does that with the command line: `ekip body <name> --open` or `--sealed`";

/// Open by default, slice 3: does a configure request name a habitat anywhere in it? Such a
/// request is refused: a request cannot open a body, and a person changes habitats with the
/// command line.
pub fn names_habitat(raw: &[u8]) -> bool {
    fn walk(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Object(map) => map.iter().any(|(k, v)| k == "habitat" || walk(v)),
            serde_json::Value::Array(all) => all.iter().any(walk),
            _ => false,
        }
    }
    serde_json::from_slice::<serde_json::Value>(raw).is_ok_and(|v| walk(&v))
}

/// Open by default, slice 3: why a configure request is refused, if it is: it leaves a body
/// running open on a node whose own habitat is `node` that did not before it, by naming it
/// open, by changing or removing what made it sealed, or by adding it.
pub fn opens_a_body(before: &BTreeMap<String, Spec>, after: &BTreeMap<String, Spec>, node: Profile) -> Option<String> {
    let opened: Vec<&str> = after
        .iter()
        .filter(|(name, spec)| spec.profile(node) == Profile::Open && before.get(*name).is_none_or(|b| b.profile(node) != Profile::Open))
        .map(|(name, _)| name.as_str())
        .collect();
    (!opened.is_empty()).then(|| format!("a configure request cannot open a body, and this one would leave {} running open. A person opens a body with the command line: `ekip body <name> --open`", opened.join(", ")))
}

/// Was this swarm made before agents ran open by default? It has bodies and no node of this
/// build has kept its habitat: its entries were written for a sealed node.
pub fn made_sealed(store: &Store) -> bool {
    node_habitat(store).is_none() && store.state.join("bodies.json").exists()
}

/// The habitat entries that name none take, as far as a command that runs no node can tell:
/// the one the node last ran with; else sealed for a swarm made before agents ran open
/// (`made_sealed`); else open, which `up` and `serve` start with by default. `up` and `serve`
/// started with neither `--open` nor `--sealed` take the same.
pub fn assumed_habitat(store: &Store) -> Profile {
    node_habitat(store).unwrap_or(if made_sealed(store) { Profile::Sealed } else { Profile::Open })
}

/// Step 6d: a program a person declares on a node to run script bodies: by its full path, as
/// resolved, and the runtime it needs to read. The only thing a script body reads besides its
/// own folder and the system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interpreter {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<PathBuf>,
}

impl Interpreter {
    /// As it is kept: a full path to a program that is there, resolved; roots resolved, none wide.
    pub fn resolved(&self) -> Result<Interpreter> {
        if !self.path.is_absolute() {
            return bad("an interpreter is named by its full path");
        }
        let path = std::fs::canonicalize(&self.path).map_err(|e| Error::Bad(format!("{}: {e}", self.path.display())))?;
        if !path.is_file() {
            return bad(format!("{} is not a program", self.path.display()));
        }
        let mut read = Vec::new();
        for root in &self.read {
            if !root.is_absolute() {
                return bad("what an interpreter reads is named by its full path");
            }
            let real = std::fs::canonicalize(root).map_err(|e| Error::Bad(format!("{}: {e}", root.display())))?;
            if let Some(why) = crate::seal::wide(&real) {
                return Err(Error::Bad(format!("an interpreter is not let read {}: {why}", root.display())));
            }
            read.push(real);
        }
        Ok(Interpreter { path, read })
    }

    /// The words that start it, before the script. A Python runs isolated (`-I`): the files in the
    /// script's folder, the user's site packages and the PYTHON variables cannot stand in for the
    /// standard library.
    pub fn command(&self) -> Vec<String> {
        let mut argv = vec![self.path.display().to_string()];
        if crate::node::is_python(&self.path) {
            argv.push("-I".to_string());
        }
        argv
    }
}

/// Step 6d: the interpreters declared on this node, in `interpreters.json` in its state folder,
/// which no agent can write. None: no script body runs here.
pub fn interpreters(store: &Store) -> Result<BTreeMap<String, Interpreter>> {
    match std::fs::read_to_string(store.state.join("interpreters.json")) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_interpreters(store: &Store, all: &BTreeMap<String, Interpreter>) -> Result<()> {
    let never: Vec<PathBuf> = [store.dir.clone(), store.state.parent().unwrap_or(&store.state).to_path_buf()]
        .into_iter()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .collect();
    let mut kept = BTreeMap::new();
    for (name, interpreter) in all {
        if !crate::agent::name_ok(name) {
            return bad(format!("\"{name}\" cannot name an interpreter"));
        }
        let resolved = interpreter.resolved()?;
        for (what, path) in std::iter::once(("use", &resolved.path)).chain(resolved.read.iter().map(|r| ("read", r))) {
            if let Some(n) = never.iter().find(|n| path.starts_with(n) || n.starts_with(path)) {
                return bad(format!("the interpreter \"{name}\" may not {what} {}: it overlaps {}, which no habitat reaches", path.display(), n.display()));
            }
        }
        kept.insert(name.clone(), resolved);
    }
    let tmp = store.state.join(format!("interpreters.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&kept)?)?;
    Ok(std::fs::rename(&tmp, store.state.join("interpreters.json"))?)
}

#[cfg(test)]
mod open_tests {
    use super::*;

    /// The end that is kept begins at a line that belongs to no name above it.
    #[test]
    fn the_end_of_an_error_output_begins_where_no_credential_does() {
        let end = |said: &str| {
            let mut tail = Tail::default();
            said.as_bytes().chunks(1024).for_each(|chunk| tail.add(chunk));
            tail.text()
        };
        assert_eq!(end(" as it is \n"), "as it is");
        let dots = |n: usize| ".".repeat(n);
        for before in [0, 5_000, 20_000] {
            assert_eq!(end(&format!("{}\n{}\nthe reason\n", dots(before), dots(3_000))), "the reason");
            // the name is on the line that is not kept, and the value on the one that would be
            let said = end(&format!("{}\n{} password:\nrosebud\n", dots(before), dots(3_000)));
            assert!(!said.contains("rosebud") && said.contains("left out"), "{said}");
            let said = end(&format!("{}\n{} token: 'a\nrosebud'\nthe reason\n", dots(before), dots(3_000)));
            assert!(!said.contains("rosebud"), "{said}");
        }
        assert!(end(&dots(3_000)).contains("one long line, left out"));
    }

    #[test]
    fn a_configure_request_cannot_leave_a_body_open_that_was_not() {
        let bare = Spec::command(vec!["/bin/true".into()], BTreeMap::new());
        let made_sealed = Spec { secret_env: BTreeMap::from([("K".into(), "k".into())]), ..bare.clone() };
        let said = Spec { habitat: Some(Profile::Sealed), ..bare.clone() };
        let before = BTreeMap::from([("a".to_string(), made_sealed.clone()), ("b".to_string(), said.clone()), ("c".to_string(), bare.clone())]);
        // on an open node: a and b run sealed, c open
        assert_eq!(opens_a_body(&before, &before, Profile::Open), None);
        let with = |name: &str, spec: Spec| {
            let mut after = before.clone();
            after.insert(name.to_string(), spec);
            after
        };
        // what made it sealed taken away, or its habitat named open
        assert!(opens_a_body(&before, &with("a", bare.clone()), Profile::Open).is_some_and(|why| why.contains("a running open")));
        assert!(opens_a_body(&before, &with("b", Spec { habitat: Some(Profile::Open), ..said.clone() }), Profile::Open).is_some());
        // a new body that runs open, under a new name or as a copy of a sealed one
        assert!(opens_a_body(&before, &with("d", bare.clone()), Profile::Open).is_some());
        let mut renamed = before.clone();
        renamed.remove("a");
        renamed.insert("a2".into(), bare.clone());
        assert!(opens_a_body(&before, &renamed, Profile::Open).is_some());
        // a body already open stays as it is, a body made sealed is fine, and a new one that runs sealed
        assert_eq!(opens_a_body(&before, &with("c", Spec { model: Some("m".into()), ..bare.clone() }), Profile::Open), None);
        assert_eq!(opens_a_body(&before, &with("c", said.clone()), Profile::Open), None);
        assert_eq!(opens_a_body(&before, &with("d", made_sealed.clone()), Profile::Open), None);
        // on a sealed node nothing unmarked runs open
        assert_eq!(opens_a_body(&before, &with("d", bare.clone()), Profile::Sealed), None);
    }

    #[test]
    fn a_habitat_named_anywhere_in_a_configure_request_is_found() {
        assert!(names_habitat(br#"{"op":"set_body","body":"x","habitat":"open"}"#));
        assert!(names_habitat(br#"{"op":"batch","changes":[{"op":"add_body","body":"y","harness":"claude","habitat":"sealed"}]}"#));
        assert!(!names_habitat(br#"{"op":"set_body","body":"x","model":"opus","summary":"no habitat here"}"#));
        assert!(!names_habitat(b"not json"));
    }

    /// Claude Code's sealed entry, as `harness.rs` writes it, routed through the model proxy.
    fn claude_sealed() -> Spec {
        let env = [("PATH", "/opt/node/bin:/usr/bin:/bin"), ("CLAUDE_CODE_EXECUTABLE", "/opt/claude"), ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"), ("DISABLE_AUTOUPDATER", "1"), ("CLAUDE_CODE_OAUTH_TOKEN", "{stand_in}"), ("ANTHROPIC_BASE_URL", "{model_proxy}")];
        Spec {
            acp: vec!["/opt/node/bin/node".into(), "/tools/claude-agent-acp/dist/index.js".into()],
            env: env.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            harness: Some(Harness::Claude),
            model: Some("haiku".into()),
            tools: vec!["Bash".into(), "Read".into(), "Edit".into(), "Write".into()],
            metered: Some(crate::model::Route { provider: crate::meter::Provider::Anthropic, upstream: "https://api.anthropic.com".into(), secret: "claude".into(), header: "authorization".into(), scheme: "Bearer ".into() }),
            ..Spec::default()
        }
    }

    fn codex_sealed() -> Spec {
        let config = serde_json::json!({ "model": "gpt-6-luna", "model_reasoning_effort": "medium", "web_search": "disabled", "openai_base_url": "{model_proxy}/v1", "features": { "apps": false, "code_mode": { "direct_only_tool_namespaces": ["mcp__ekip"] } } });
        let env = [("CODEX_CONFIG", config.to_string()), ("DEFAULT_AUTH_REQUEST", "{\"methodId\":\"api-key\"}".to_string()), ("SSL_CERT_FILE", "/etc/ssl/cert.pem".to_string()), ("INITIAL_AGENT_MODE", "agent-full-access".to_string())];
        Spec {
            acp: vec!["/opt/node/bin/node".into(), "/tools/codex-acp/dist/index.js".into()],
            env: env.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            harness: Some(Harness::Codex),
            secret_env: BTreeMap::from([("OPENAI_API_KEY".into(), "openai".into())]),
            secret_files: BTreeMap::from([(".codex/auth.json".into(), "codex".into())]),
            forget: vec![".codex/auth.json".into()],
            ..Spec::default()
        }
    }

    #[test]
    fn an_open_claude_entry_keeps_nothing_that_turns_the_persons_setup_off() {
        let open = claude_sealed().opened();
        assert_eq!(open.habitat, Some(Profile::Open));
        assert!(open.tools.is_empty() && open.metered.is_none() && open.secret_env.is_empty());
        for gone in ["ENABLE_CLAUDEAI_MCP_SERVERS", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL"] {
            assert!(!open.env.contains_key(gone), "{gone} is still set");
        }
        for kept in ["CLAUDE_CODE_EXECUTABLE", "DISABLE_AUTOUPDATER", "PATH"] {
            assert!(open.env.contains_key(kept), "{kept} was dropped");
        }
        assert_eq!(open.model.as_deref(), Some("haiku"));
        open.check().unwrap();
        // done twice, the same
        assert_eq!(open.opened(), open);
    }

    #[test]
    fn an_open_codex_entry_keeps_the_model_and_the_kernels_tools_and_nothing_else_forced() {
        let open = codex_sealed().opened();
        assert!(open.secret_env.is_empty() && open.secret_files.is_empty() && open.forget.is_empty());
        assert!(!open.env.contains_key("DEFAULT_AUTH_REQUEST") && !open.env.contains_key("SSL_CERT_FILE"));
        let config: serde_json::Value = serde_json::from_str(&open.env["CODEX_CONFIG"]).unwrap();
        assert_eq!(config, serde_json::json!({ "model": "gpt-6-luna", "model_reasoning_effort": "medium", "features": { "code_mode": { "direct_only_tool_namespaces": ["mcp__ekip"] } } }));
        assert_eq!(open.env.get("INITIAL_AGENT_MODE").map(String::as_str), Some("agent-full-access"));
        open.check().unwrap();
        // the sealed entry itself is not touched
        assert_eq!(codex_sealed().forget, vec![".codex/auth.json".to_string()]);
    }

    #[test]
    fn an_entry_written_before_habitat_was_a_field_loads_and_takes_the_nodes() {
        let old = r#"{"claude":{"acp":["/opt/node","/tools/a.js"],"env":{"PATH":"/usr/bin"},"harness":"claude","tools":["Bash"],"secret_env":{"CLAUDE_CODE_OAUTH_TOKEN":"claude"},"forget":[".claude.json"]}}"#;
        let all: BTreeMap<String, Spec> = serde_json::from_str(old).unwrap();
        let spec = &all["claude"];
        assert_eq!(spec.habitat, None);
        // it names a credential and a list of tools: written for a sandbox, sealed on any node
        assert_eq!(spec.profile(Profile::Open), Profile::Sealed);
        assert_eq!(spec.profile(Profile::Sealed), Profile::Sealed);
        // and written again it stays as it was: no habitat field appears
        assert!(!serde_json::to_string(spec).unwrap().contains("habitat"));
        for word in ["open", "sealed", "plain"] {
            let one: Spec = serde_json::from_str(&format!(r#"{{"command":["/bin/true"],"habitat":"{word}"}}"#)).unwrap();
            assert_eq!(one.habitat.unwrap().as_str(), word);
        }
        assert!(serde_json::from_str::<Spec>(r#"{"command":["/bin/true"],"habitat":"yolo"}"#).is_err());
    }

    #[test]
    fn an_entry_that_says_open_cannot_also_be_handed_a_credential() {
        let spec = Spec { habitat: Some(Profile::Open), secret_env: BTreeMap::from([("K".into(), "k".into())]), ..Spec::command(vec!["/bin/true".into()], BTreeMap::new()) };
        assert!(spec.check().is_err());
    }

    #[test]
    fn taint_on_a_mixed_node_marks_open_sessions_only() {
        let spec = Spec::command(vec!["/bin/true".into()], BTreeMap::new());
        assert!(spec.starts_tainted_in(true, true).is_some());
        assert!(spec.starts_tainted_in(true, false).is_none());
        assert!(spec.starts_tainted_in(false, true).is_none());
        let bodies = BTreeMap::from([("a".to_string(), Spec { habitat: Some(Profile::Open), ..spec.clone() }), ("b".to_string(), spec.clone())]);
        assert_eq!(kinds(&bodies, Profile::Open), (true, false));
        assert_eq!(kinds(&bodies, Profile::Sealed), (true, true));
    }

    #[test]
    fn an_open_habitat_puts_the_persons_path_first() {
        let dir = std::env::temp_dir().join(format!("ekip-open-env-{}", std::process::id()));
        let habitat = Open::new("a", dir.join("scratch"), dir.clone()).unwrap();
        let entry = BTreeMap::from([("PATH".to_string(), "/opt/node/bin:/usr/bin".to_string())]);
        let env = environment(&habitat, &entry, &BTreeMap::new());
        let mine = std::env::var("PATH").unwrap_or_default();
        assert!(env["PATH"].starts_with(&mine), "{}", env["PATH"]);
        assert!(env["PATH"].split(':').any(|p| p == "/opt/node/bin"));
        assert_eq!(env.get("HOME"), std::env::var("HOME").ok().as_ref());
        for gone in NOT_INHERITED {
            assert!(!env.contains_key(gone));
        }
        assert_eq!(habitat.workdir(), dir.as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_entry_with_no_habitat_runs_sealed_on_an_open_node_when_it_was_written_for_a_sandbox() {
        let bare = Spec::command(vec!["/bin/true".into()], BTreeMap::new());
        assert_eq!(bare.profile(Profile::Open), Profile::Open);
        let route = crate::model::Route { provider: crate::meter::Provider::Anthropic, upstream: "https://api.anthropic.com".into(), secret: "k".into(), header: "x-api-key".into(), scheme: String::new() };
        let written: [Spec; 5] = [
            Spec { secret_env: BTreeMap::from([("K".into(), "k".into())]), ..bare.clone() },
            Spec { secret_files: BTreeMap::from([("k.json".into(), "k".into())]), ..bare.clone() },
            Spec { metered: Some(route), ..bare.clone() },
            Spec { forget: vec![".k".into()], ..bare.clone() },
            Spec { tools: vec!["Bash".into()], ..bare.clone() },
        ];
        for spec in written {
            assert_eq!(spec.profile(Profile::Open), Profile::Sealed, "{spec:?}");
            // what it says itself wins, and a plain node keeps its own
            assert_eq!(Spec { habitat: Some(Profile::Open), ..spec.clone() }.profile(Profile::Sealed), Profile::Open);
            assert_eq!(spec.profile(Profile::Plain), Profile::Plain);
        }
    }

    #[test]
    fn an_entry_with_no_model_leaves_it_to_the_harness() {
        let none = codex_sealed().opened().without_model();
        assert_eq!(none.model, None);
        let config: serde_json::Value = serde_json::from_str(&none.env["CODEX_CONFIG"]).unwrap();
        assert!(config.get("model").is_none() && config["model_reasoning_effort"] == "medium", "{config}");
        assert_eq!(claude_sealed().opened().without_model().model, None);
    }
}
