//! A harness as a body, driven over the Agent Client Protocol.
//!
//! The harness (Claude Code, Codex, anything with an ACP adapter) is a child process that
//! speaks JSON-RPC, one message a line, on its standard input and output. The kernel is the
//! client: it initializes, opens one session whose only MCP server is the kernel's, with this
//! wake's token in its headers, sends the digest as the prompt, and closes when the turn is
//! over. Everything the harness reports on the way is kept as the session's trace.
//!
//! One thread reads what the harness says, one drives the session, and `poll` only looks at
//! what they left. Nothing here waits on the node's thread.
//!
//! Permission requests are answered "allow once", never "always", and each is recorded: no
//! hold exists yet, and the sandbox around the habitat is the boundary.

use crate::body::{environment, Body, Ended, Habitat, Harness, Opening, Profile, Running, Spec};
use crate::lens::Digest;
use crate::{prompt, Error, Result, NAME};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use crate::event::MAX_SAFE;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a harness has to answer `initialize` and then `session/new`, each, when its
/// configuration does not say.
pub const START_MS: u64 = 60_000;
/// Step 6b: what `--check` asks a body's model, to see that it answers.
pub const CHECK_PROMPT: &str = "Reply with the single word ok.";
/// After `session/cancel`, how long the harness has to end its turn before it is killed.
pub const GRACE: Duration = Duration::from_secs(5);
/// How much of a trace is kept, in bytes of JSON, and how much of any one text in it.
pub const TRACE_MAX: usize = 512 * 1024;
pub const TEXT_MAX: usize = 4096;
/// The longest line read from a harness. A longer one is passed over to its end: a harness
/// decides how much it prints, and the node does not keep it all to find out it was no message.
pub const LINE_MAX: usize = 4 * 1024 * 1024;
/// The prefix of the names a harness gives the kernel's own tools.
pub const KERNEL_TOOLS: &str = "mcp__ekip__";
/// The name the kernel's MCP server has inside a session.
pub const SERVER_NAME: &str = NAME;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct AcpBody {
    spec: Spec,
}

impl AcpBody {
    pub fn new(spec: &Spec) -> AcpBody {
        AcpBody { spec: spec.clone() }
    }
}

/// Why a request to the harness has no result.
#[derive(Debug)]
enum Failure {
    /// The harness answered with an error. Adapters put what went wrong in `data.details`.
    Rpc { code: i64, message: String },
    Timeout,
    /// The harness closed its output or ended.
    Closed,
    /// The session was told to stop, or spent a cap, while waiting.
    Stopped(&'static str),
    /// The harness announced tools its entry does not allow.
    Outside,
}

impl Failure {
    /// -32000 is the protocol's "authentication required": the harness is not signed in.
    fn signed_out(&self) -> bool {
        matches!(self, Failure::Rpc { code: -32000, .. })
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // -32000 is the protocol's "authentication required": the harness is not signed in
            Failure::Rpc { code: -32000, message } => write!(f, "the harness is not signed in ({message})"),
            Failure::Rpc { code, message } => write!(f, "the harness answered with error {code}: {message}"),
            Failure::Timeout => write!(f, "the harness did not answer in time"),
            Failure::Closed => write!(f, "the harness ended"),
            Failure::Stopped(why) => write!(f, "{why}"),
            Failure::Outside => write!(f, "the harness offers tools its entry does not allow"),
        }
    }
}

/// What a session has been seen to do so far. The reader fills it, the driver and `poll` read.
#[derive(Default)]
struct Seen {
    phase: Option<crate::body::Phase>,
    /// The harness's updates, as it sent them, text that came in pieces joined.
    updates: Vec<Value>,
    /// Each permission the harness asked for, and what it was answered.
    permissions: Vec<Value>,
    bytes: usize,
    dropped: u64,
    /// The last update was a result of a tool: what comes next is a new step of the model.
    between: bool,
    turns: u64,
    tool_calls: u64,
    /// Short human-readable label of the most recent tool call (sanitized for display).
    last_tool: Option<String>,
    usage: BTreeMap<String, u64>,
    /// The model the harness says the session runs on, when it says.
    model: Option<String>,
    /// Permission requests that were answered and not kept: the trace was full.
    asked_dropped: u64,
    /// What the harness itself announced when the turn started, where it does: its tools,
    /// the MCP servers it is connected to, its model.
    announced: Option<Value>,
    /// Tools it announced that its entry does not allow.
    outside: Vec<String>,
    /// The last thing it said: its text since its last tool call or, when it has said nothing
    /// since, before that. Kept apart from the trace, which may be full by the end.
    said: String,
    /// A tool was called since: the next text starts `said` again.
    said_before: bool,
    /// The harness answered a request with the protocol's "authentication required".
    signed_out: bool,
}

/// A number a harness reported, as a record can hold it: whole, and at most 2^53 − 1.
fn held(n: u64) -> u64 {
    n.min(MAX_SAFE)
}

impl Seen {
    fn progress(&self) -> crate::body::Progress {
        crate::body::Progress {
            phase: self.phase.or(Some(crate::body::Phase::Starting)),
            context_used: self.usage.get("context_end").copied(),
            context_window: self.usage.get("context_window").copied(),
        }
    }

    /// One `session/update`.
    fn update(&mut self, update: &Value) {
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        use crate::body::Phase;
        self.phase = match kind {
            "agent_message_chunk" => Some(Phase::Writing),
            "agent_thought_chunk" => Some(Phase::Thinking),
            "tool_call" | "tool_call_update" => match update["status"].as_str() {
                Some("completed") => Some(Phase::ToolDone),
                Some("failed") => Some(Phase::ToolFailed),
                Some("pending" | "in_progress") => Some(Phase::Tool),
                _ if kind == "tool_call" => Some(Phase::Tool),
                _ => self.phase,
            },
            _ => self.phase,
        };
        match kind {
            // what the session costs is folded into the usage, not listed each time
            "usage_update" => {
                // `used` is how many tokens are in the model's context now: a size, not what
                // was spent. Its last value is the size at the end. Added up over the
                // reports it is a running total of what the model was given to read, which
                // is what a cap on tokens can be held against while a session runs.
                if let Some(used) = update["used"].as_u64() {
                    self.usage.insert("context_end".to_string(), held(used));
                    let sum = self.usage.get("context_sum").copied().unwrap_or(0).saturating_add(used);
                    self.usage.insert("context_sum".to_string(), held(sum));
                }
                if let Some(size) = update["size"].as_u64() {
                    self.usage.insert("context_window".to_string(), held(size));
                }
                // the format has whole numbers only: millionths of the currency's unit
                if let Some(amount) = update["cost"]["amount"].as_f64().filter(|a| a.is_finite() && *a >= 0.0) {
                    let millionths = amount * 1_000_000.0;
                    self.usage.insert("reported_cost".to_string(), if millionths >= MAX_SAFE as f64 { MAX_SAFE } else { millionths.round() as u64 });
                }
                return;
            }
            // lists the harness offers a person at a keyboard: nothing the session did
            "available_commands_update" | "config_option_update" | "current_mode_update" | "session_info_update" => return,
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" => {
                if self.between || self.turns == 0 {
                    self.turns += 1;
                    self.between = false;
                }
                if let Some(text) = update["content"]["text"].as_str().filter(|_| kind == "agent_message_chunk") {
                    if std::mem::take(&mut self.said_before) {
                        self.said.clear();
                    }
                    if self.said.len() < TEXT_MAX {
                        self.said += &clip_text(text, TEXT_MAX - self.said.len());
                    }
                }
                if kind == "tool_call" {
                    self.said_before = true;
                    self.tool_calls += 1;
                    self.last_tool = None;
                    let label = update["title"]
                        .as_str()
                        .or_else(|| update["name"].as_str())
                        .or_else(|| update["toolName"].as_str())
                        .or_else(|| update["kind"].as_str());
                    if let Some(raw) = label {
                        let clean: String = crate::prompt::for_terminal(raw).lines().next().unwrap_or("").trim().chars().take(80).collect();
                        if !clean.is_empty() {
                            self.last_tool = Some(clean);
                        }
                    }
                    if matches!(update["status"].as_str(), Some("completed" | "failed")) {
                        self.between = true;
                    }
                }
            }
            "tool_call_update" if matches!(update["status"].as_str(), Some("completed" | "failed")) => self.between = true,
            _ => {}
        }
        // text arrives a few words at a time: consecutive pieces of the same message are one entry
        let piece = update["content"]["text"].as_str().filter(|_| kind.ends_with("_chunk") && update["content"]["type"] == "text");
        if let (Some(piece), Some(last)) = (piece, self.updates.last_mut()) {
            if last["sessionUpdate"] == kind && last["messageId"] == update["messageId"] && last["content"]["type"] == "text" {
                let so_far = last["content"]["text"].as_str().unwrap_or_default();
                // a piece is added while its entry and the whole trace have room
                if so_far.len() < TEXT_MAX && self.bytes < TRACE_MAX {
                    let room = (TEXT_MAX - so_far.len()).min(TRACE_MAX - self.bytes);
                    let joined = format!("{so_far}{}", clip_text(piece, room));
                    self.bytes += joined.len() - so_far.len();
                    last["content"]["text"] = Value::String(joined);
                }
                return;
            }
        }
        self.keep(clip(update.clone()));
    }

    fn keep(&mut self, entry: Value) {
        let size = entry.to_string().len();
        if self.bytes + size > TRACE_MAX {
            self.dropped += 1;
        } else {
            self.bytes += size;
            self.updates.push(entry);
        }
    }

    /// One permission request and what it was answered, kept while the trace has room.
    fn asked(&mut self, entry: Value) {
        let size = entry.to_string().len();
        if self.bytes + size > TRACE_MAX {
            self.asked_dropped += 1;
        } else {
            self.bytes += size;
            self.permissions.push(entry);
        }
    }

    /// What the harness announced of itself as its turn started: kept, and its tools held
    /// against what its entry allows.
    fn announce(&mut self, message: &Value, allowed: &[String]) {
        let names = |list: &Value| -> Vec<String> { list.as_array().map(|all| all.iter().filter_map(|t| t.as_str().or(t["name"].as_str())).map(String::from).collect()).unwrap_or_default() };
        let tools = names(&message["tools"]);
        // An entry that lists no tools is held against nothing. A tool announced once stays
        // announced: a later message that leaves it out does not take it back.
        for tool in tools.iter().filter(|tool| !allowed.is_empty() && !tool.starts_with(KERNEL_TOOLS) && !allowed.contains(tool)) {
            if !self.outside.contains(tool) {
                self.outside.push(tool.clone());
            }
        }
        self.announced = Some(clip(json!({ "tools": tools, "mcp_servers": names(&message["mcp_servers"]), "model": message["model"] })));
    }

    /// What the session used. `ms`, `turns` and `tool_calls` are the kernel's own count,
    /// the last two from what the harness reported as it went. `context_end` and
    /// `context_window` are sizes at the end. `context_sum` is a running total. What starts
    /// with `reported_` is a total the harness gave, in its own sense of the word.
    fn usage(&self, ms: u64) -> BTreeMap<String, u64> {
        let mut usage = self.usage.clone();
        usage.insert("ms".to_string(), held(ms));
        usage.insert("turns".to_string(), held(self.turns));
        usage.insert("tool_calls".to_string(), held(self.tool_calls));
        usage
    }

    /// What the harness reported: nothing here is the kernel's own observation.
    fn reported(&self, stop: Option<&str>) -> Value {
        let mut trace = Map::new();
        if let Some(model) = &self.model {
            trace.insert("model".to_string(), json!(model));
        }
        if let Some(stop) = stop {
            trace.insert("stop".to_string(), json!(stop));
        }
        if let Some(announced) = &self.announced {
            trace.insert("announced".to_string(), announced.clone());
        }
        trace.insert("updates".to_string(), Value::Array(self.updates.clone()));
        if self.dropped > 0 {
            trace.insert("dropped".to_string(), json!(self.dropped));
        }
        Value::Object(trace)
    }

    /// What the kernel's own client saw: each request for permission, and its answer. What a
    /// request says of the tool is the harness's words; that it was asked, what was offered
    /// and what was answered are the kernel's.
    fn observed(&self) -> Value {
        let mut seen = Map::new();
        seen.insert("permissions".to_string(), Value::Array(self.permissions.clone()));
        if self.asked_dropped > 0 {
            seen.insert("permissions_dropped".to_string(), json!(self.asked_dropped));
        }
        Value::Object(seen)
    }
}

/// A text cut to `max` bytes on a character boundary, saying how much is missing.
pub(crate) fn clip_text(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}[{} bytes more]", &text[..end], text.len() - end)
}

/// A value with every long text in it cut short: a trace says what happened, and is not a
/// copy of every file a harness read.
fn clip(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(clip_text(&text, TEXT_MAX)),
        Value::Array(items) => Value::Array(items.into_iter().map(clip).collect()),
        Value::Object(members) => Value::Object(members.into_iter().map(|(name, value)| (name, clip(value))).collect()),
        other => other,
    }
}

type Answer = std::result::Result<Value, Failure>;

/// The line to the harness: requests out, and where their answers are waited for.
struct Wire {
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, mpsc::Sender<Answer>>>,
    closed: AtomicBool,
}

impl Wire {
    fn send(&self, message: &Value) -> bool {
        let mut line = message.to_string();
        line.push('\n');
        match lock(&self.stdin).as_mut() {
            Some(stdin) => stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_ok(),
            None => false,
        }
    }

    /// Send a request. The answer comes on the channel, from the reader.
    fn ask(&self, method: &str, params: Value) -> mpsc::Receiver<Answer> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        lock(&self.waiting).insert(id, tx);
        if self.closed.load(Ordering::SeqCst) || !self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            if let Some(tx) = lock(&self.waiting).remove(&id) {
                let _ = tx.send(Err(Failure::Closed));
            }
        }
        rx
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// The harness's output is over: nobody waits for an answer that cannot come.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for (_, tx) in lock(&self.waiting).drain() {
            let _ = tx.send(Err(Failure::Closed));
        }
    }
}

/// Everything the threads of one session share.
struct Shared {
    wire: Wire,
    seen: Mutex<Seen>,
    stop: AtomicBool,
    /// The node says the session's time is over: its turn is asked to end, as at a cap of its own.
    time_over: AtomicBool,
    ended: Mutex<Option<Ended>>,
    stderr: Mutex<crate::body::Tail>,
    started: Instant,
    /// When the harness last sent anything: an update, a request, an answer. A session that
    /// says nothing for long is stalled.
    active: Mutex<Instant>,
    spec: Spec,
}

impl Shared {
    /// How much of its caps the session has spent: the largest share, as spent and cap.
    fn spent(&self) -> Option<(u64, u64)> {
        let seen = lock(&self.seen);
        let caps = self.spec.caps;
        // what the model was given to read so far, added up report by report: never the size
        // of its context, which stays small in a session that spends a great deal
        let tokens = seen.usage.get("context_sum").copied().unwrap_or(0);
        [(Some(seen.turns), caps.turns), (Some(tokens), caps.tokens)]
            .into_iter()
            .filter_map(|(spent, cap)| Some((spent?, cap.filter(|cap| *cap > 0)?)))
            .max_by(|a, b| (a.0 as u128 * b.1 as u128).cmp(&(b.0 as u128 * a.1 as u128)))
    }

    /// A cap of the body's own is spent.
    fn over(&self) -> bool {
        self.spent().is_some_and(|(spent, cap)| spent >= cap)
    }

    /// The tool a permission request is for, by every name the request gives it. Claude
    /// Code's adapter names it in `toolCall.name` (`Bash`, `Write`, `mcp__ekip__emit`), and
    /// for a tool of an MCP server in `_meta` as well. Where both are there they should be
    /// the same, and nothing says which one the harness acts on, so both are returned.
    fn tools_of(request: &Value) -> Vec<&str> {
        let call = &request["toolCall"];
        [call["name"].as_str(), call["_meta"]["claudeCode"]["toolName"].as_str()].into_iter().flatten().collect()
    }

    /// May a permission request be allowed? When the body's entry lists the harness's own
    /// tools: only when every name the request gives its tool is one of those, or one of the
    /// kernel's. A request that does not say which tool it is for is not allowed. An entry
    /// that lists none does not limit this.
    fn permits(&self, request: &Value) -> bool {
        // an open session may use all of its harness's tools: every request is allowed once
        is_open(&self.spec) || permitted(&self.spec.tools, request)
    }

    /// Wait for an answer, looking every few milliseconds at whether the session is to stop.
    fn wait(&self, rx: &mpsc::Receiver<Answer>, limit: Option<Duration>, caps: bool) -> Answer {
        let begun = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(answer) => return answer,
                Err(RecvTimeoutError::Disconnected) => return Err(Failure::Closed),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.stop.load(Ordering::SeqCst) {
                return Err(Failure::Stopped("the session was stopped"));
            }
            if self.time_over.load(Ordering::SeqCst) {
                return Err(Failure::Stopped("the session spent its time"));
            }
            if caps && self.over() {
                return Err(Failure::Stopped("the session spent its cap"));
            }
            if !lock(&self.seen).outside.is_empty() {
                return Err(Failure::Outside);
            }
            if limit.is_some_and(|limit| begun.elapsed() > limit) {
                return Err(Failure::Timeout);
            }
        }
    }

    fn request(&self, method: &str, params: Value, limit: Duration) -> Answer {
        self.wait(&self.wire.ask(method, params), Some(limit), false)
    }
}

/// Each line of what a harness prints, up to `LINE_MAX` bytes of it. A longer line is passed
/// over to its end and not handed on: it is no message the kernel would act on, and reading
/// it whole would let a harness make the node hold whatever it prints.
fn lines(mut reader: impl BufRead, mut each: impl FnMut(&str)) {
    let (mut line, mut over) = (Vec::new(), false);
    loop {
        let (take, ended) = match reader.fill_buf() {
            Ok(buf) if !buf.is_empty() => {
                let (take, ended) = match buf.iter().position(|b| *b == b'\n') {
                    Some(at) => (at + 1, true),
                    None => (buf.len(), false),
                };
                if !over {
                    if line.len() + take > LINE_MAX {
                        over = true;
                        line = Vec::new();
                    } else {
                        line.extend_from_slice(&buf[..take]);
                    }
                }
                (take, ended)
            }
            _ => break,
        };
        reader.consume(take);
        if ended {
            if !over {
                each(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']));
            }
            line.clear();
            over = false;
        }
    }
    // what came last with no line break is a line too
    if !over && !line.is_empty() {
        each(&String::from_utf8_lossy(&line));
    }
}

fn permitted(allowed: &[String], request: &Value) -> bool {
    let named = Shared::tools_of(request);
    allowed.is_empty() || (!named.is_empty() && named.iter().all(|tool| tool.starts_with(KERNEL_TOOLS) || allowed.iter().any(|a| a == tool)))
}

/// What a person is told when a session is ended for a tool its entry does not allow.
fn outside_words(tools: &[String]) -> String {
    format!(
        "the harness offers tools its entry does not allow: {}. The session was ended. If the harness changed, `{NAME} body <its name> --check` shows what it has now; if these tools are meant, list them in the entry's tools (`{NAME} body <its name> ... --tool <name>`)",
        tools.join(", ")
    )
}

/// Read the harness's output to its end: answers go to whoever waits, updates into the trace,
/// and requests are answered here.
fn read(shared: &Shared, stdout: impl Read) {
    lines(BufReader::new(stdout), |line| {
        // a harness may print something that is not the protocol: it is not the kernel's to read
        let Ok(message) = serde_json::from_str::<Value>(line) else { return };
        *lock(&shared.active) = Instant::now();
        let method = message["method"].as_str();
        match (method, message.get("id")) {
            (Some("session/update"), None) => lock(&shared.seen).update(&message["params"]["update"]),
            // Claude Code's adapter passes on what the harness itself says as a turn starts,
            // when asked to: the tools it has, which the entry is held against
            (Some("_claude/sdkMessage"), None) if message["params"]["message"]["type"] == "system" && message["params"]["message"]["subtype"] == "init" => {
                // an open session is held against no list: it may use all of its harness's tools
                let allowed: &[String] = if is_open(&shared.spec) { &[] } else { &shared.spec.tools };
                lock(&shared.seen).announce(&message["params"]["message"], allowed);
            }
            (Some(_), None) => {}
            (Some("session/request_permission"), Some(id)) => {
                let params = &message["params"];
                // once, never always: the first option of that kind, by its kind and not its
                // name. And only for a tool the body's entry allows, where it lists any.
                let once = params["options"].as_array().and_then(|options| options.iter().find(|o| o["kind"] == "allow_once")).and_then(|o| o["optionId"].as_str());
                let permitted = shared.permits(params);
                let outcome = match once {
                    Some(option) if permitted => json!({ "outcome": "selected", "optionId": option }),
                    _ => json!({ "outcome": "cancelled" }),
                };
                let kinds: Vec<&Value> = params["options"].as_array().map(|options| options.iter().map(|o| &o["kind"]).collect()).unwrap_or_default();
                let mut entry = json!({ "toolCall": params["toolCall"], "offered": kinds, "answered": if once.is_some() && permitted { "allow_once" } else { "cancelled" } });
                if !permitted {
                    entry["why"] = json!("not a tool this body's entry allows");
                }
                lock(&shared.seen).asked(clip(entry));
                shared.wire.send(&json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } }));
            }
            // files and terminals of the client's: this client has none to offer
            (Some(_), Some(id)) => {
                shared.wire.send(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "this client does not offer that" } }));
            }
            (None, Some(id)) => {
                let Some(tx) = id.as_u64().and_then(|id| lock(&shared.wire.waiting).remove(&id)) else { return };
                let answer = match message.get("error") {
                    Some(error) => {
                        let mut said = error["message"].as_str().unwrap_or("no message").to_string();
                        // adapters answer "Internal error" and say what happened here
                        if let Some(details) = error["data"]["details"].as_str().or(error["data"].as_str()).filter(|d| !d.is_empty() && !said.contains(*d)) {
                            said = format!("{said}: {}", clip_text(details, 512));
                        }
                        Err(Failure::Rpc { code: error["code"].as_i64().unwrap_or(0), message: said })
                    }
                    None => Ok(message["result"].clone()),
                };
                let _ = tx.send(answer);
            }
            (None, None) => {}
        }
    });
    shared.wire.close();
}

/// Is this a session of an open body? The node marks the entry it opens with the habitat it
/// resolved for it.
fn is_open(spec: &Spec) -> bool {
    spec.habitat == Some(Profile::Open)
}

/// What a harness is told at `session/new` beyond the protocol, by harness.
fn session_meta(spec: &Spec) -> Option<Value> {
    let open = is_open(spec);
    match spec.harness? {
        Harness::Claude => {
            let mut options = Map::new();
            if let Some(model) = &spec.model {
                options.insert("model".to_string(), json!(model));
            }
            if let Some(effort) = &spec.effort {
                options.insert("effort".to_string(), json!(effort));
            }
            if let Some(turns) = spec.caps.turns {
                options.insert("maxTurns".to_string(), json!(turns));
            }
            if open {
                // An open session loads what the person's own Claude Code loads: their settings,
                // the project's, and their MCP servers, with the kernel's added to them. Said
                // in full rather than left out, so that an adapter whose default loads less
                // still loads the person's. No list of tools: it may use all of its own.
                options.insert("settingSources".to_string(), json!(["user", "project", "local"]));
                return Some(json!({ "claudeCode": { "options": options, "emitRawSDKMessages": [{ "type": "system", "subtype": "init" }] } }));
            }
            // nothing of the owner's is loaded: no settings of the user or the project, and no
            // MCP server but the one this session names
            options.insert("settingSources".to_string(), json!([]));
            options.insert("strictMcpConfig".to_string(), json!(true));
            // Of Claude Code's own tools, the ones the entry lists and no other. Its web search
            // runs at the model's host, where no sandbox reaches: a session could read what
            // is outside without the kernel knowing. Its timers, remote triggers and messages
            // to other sessions are ways to wait or to reach someone around the log.
            if !spec.tools.is_empty() {
                options.insert("tools".to_string(), json!(spec.tools));
            }
            // and the harness is asked to say, as each turn starts, which tools it has: the
            // setting above is a request, and this is how the kernel sees whether it held
            Some(json!({ "claudeCode": { "options": options, "emitRawSDKMessages": [{ "type": "system", "subtype": "init" }] } }))
        }
        Harness::Codex | Harness::Agy => None,
    }
}

/// The way a harness is to sign in, where the protocol's `authenticate` is how it is told:
/// asked once, after `initialize`. Antigravity offers four, and the one that reads an API key
/// from its environment is the only one a session uses. The others are the owner's accounts.
/// An open session is not told how to sign in: it signs in as the person's own harness does.
fn sign_in(spec: &Spec) -> Option<&'static str> {
    if is_open(spec) {
        return None;
    }
    match spec.harness? {
        Harness::Agy => Some("gemini-api-key"),
        Harness::Claude | Harness::Codex => None,
    }
}

/// The model a new session says it runs on: the value of its model option, or its current
/// model, whichever the harness reports.
fn model_of(opened: &Value) -> Option<String> {
    let option = opened["configOptions"].as_array().and_then(|options| options.iter().find(|o| o["category"] == "model" || o["id"] == "model"));
    option.and_then(|o| o["currentValue"].as_str()).or(opened["models"]["currentModelId"].as_str()).map(String::from)
}

fn offers_value(options: &Value, wanted: &str) -> bool {
    options.as_array().is_some_and(|all| all.iter().any(|o| o["value"] == wanted || o["modelId"] == wanted || offers_value(&o["options"], wanted)))
}

fn model_option(opened: &Value) -> Option<&Value> {
    opened["configOptions"].as_array().and_then(|options| options.iter().find(|o| o["category"] == "model" || o["id"] == "model"))
}

fn effort_option(opened: &Value) -> Option<&Value> {
    opened["configOptions"].as_array().and_then(|options| {
        options.iter().find(|o| {
            matches!(o["category"].as_str(), Some("thought_level"))
                || matches!(o["id"].as_str(), Some("thought_level" | "reasoning_effort" | "effort"))
        })
    })
}

/// Resolve requested `(model, effort)` against the harness's advertised ACP `configOptions`.
/// When a CLI-style combined name such as `gemini-4-neon-high` is not directly offered as a
/// model value, split on the last `-` if the prefix is an offered model and the suffix is an
/// offered effort/thought_level value.
fn resolve_model_and_effort(opened: &Value, wanted_model: Option<&str>, wanted_effort: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(wanted) = wanted_model else {
        return (None, wanted_effort.map(String::from));
    };
    let directly_offered = model_option(opened).is_some_and(|o| o["currentValue"] == wanted || offers_value(&o["options"], wanted))
        || opened["models"]["currentModelId"] == wanted
        || offers_value(&opened["models"]["availableModels"], wanted);
    if !directly_offered {
        if let Some((base, suffix)) = wanted.rsplit_once('-') {
            let base_ok = model_option(opened).is_some_and(|o| o["currentValue"] == base || offers_value(&o["options"], base))
                || opened["models"]["currentModelId"] == base
                || offers_value(&opened["models"]["availableModels"], base);
            let suffix_ok = effort_option(opened).is_some_and(|o| o["currentValue"] == suffix || offers_value(&o["options"], suffix));
            if base_ok && suffix_ok {
                return (Some(base.to_string()), Some(wanted_effort.unwrap_or(suffix).to_string()));
            }
        }
    }
    (Some(wanted.to_string()), wanted_effort.map(String::from))
}

/// Choose the session's model, the way the harness offers: a configuration option of the
/// model category, when the model is among its values, or the older call. Says whether it
/// asked. A harness that offers neither, or not this model by this name, keeps what it has:
/// for Claude Code the model was already named at `session/new`.
fn set_model(shared: &Shared, session: &Value, opened: &Value, model: &str, limit: Duration) -> std::result::Result<bool, Failure> {
    if let Some(option) = model_option(opened) {
        if option["currentValue"] != model && offers_value(&option["options"], model) {
            shared.request("session/set_config_option", json!({ "sessionId": session, "configId": option["id"], "value": model }), limit)?;
            return Ok(true);
        }
        return Ok(false);
    }
    if opened["models"]["currentModelId"] != model && offers_value(&opened["models"]["availableModels"], model) {
        shared.request("session/set_model", json!({ "sessionId": session, "modelId": model }), limit)?;
        return Ok(true);
    }
    Ok(false)
}

/// Apply a requested reasoning effort via ACP `session/set_config_option` when the harness
/// advertises a thought-level / effort config option that offers the requested value.
fn set_effort(shared: &Shared, session: &Value, opened: &Value, effort: &str, limit: Duration) -> std::result::Result<bool, Failure> {
    if let Some(option) = effort_option(opened) {
        if option["currentValue"] != effort && offers_value(&option["options"], effort) {
            shared.request("session/set_config_option", json!({ "sessionId": session, "configId": option["id"], "value": effort }), limit)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// The kernel's server as a harness can be told of it at `session/new`: over HTTP, and, when
/// the body's entry names a bridge, as a program to start.
struct Servers {
    http: Value,
    stdio: Option<Value>,
}

/// The variables the bridge reads: where the kernel's server is, and the token of the wake.
/// The same two names are in `src/bin/bridge.rs`, which shares no code with the kernel.
pub const BRIDGE_URL: &str = "MCP_BRIDGE_URL";
pub const BRIDGE_TOKEN: &str = "MCP_BRIDGE_TOKEN";

const NO_HTTP: &str = "the harness does not take an MCP server over HTTP, and its entry names no bridge: give it one (`--bridge`)";

/// Drive one session from `initialize` to its end. Returns whether it ended well, whether a
/// cap of its own ended it, a line for whoever runs the node, and the harness's stop reason.
fn drive(shared: &Shared, text: String, cwd: String, servers: Servers) -> (bool, bool, String, Option<String>) {
    let start = Duration::from_millis(shared.spec.caps.start_ms.unwrap_or(START_MS));
    let fail = |step: &str, why: Failure| {
        lock(&shared.seen).signed_out |= why.signed_out();
        (false, matches!(why, Failure::Stopped(_)), format!("{step}: {why}"), None)
    };
    let init = json!({ "protocolVersion": 1, "clientInfo": { "name": NAME, "version": env!("CARGO_PKG_VERSION") }, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } });
    let hello = match shared.request("initialize", init, start) {
        Ok(hello) => hello,
        Err(why) => return fail("initialize", why),
    };
    // The kernel's server is over HTTP. A harness that takes one that way is given its
    // address. One that does not is given a program to start, the bridge its entry names,
    // which passes each message on: every harness takes a server that way.
    let mcp = match (hello["agentCapabilities"]["mcpCapabilities"]["http"] == true, servers.stdio) {
        (true, _) => servers.http,
        (false, Some(bridge)) => bridge,
        (false, None) => return (false, false, NO_HTTP.to_string(), None),
    };
    if let Some(method) = sign_in(&shared.spec) {
        if let Err(why) = shared.request("authenticate", json!({ "methodId": method }), start) {
            return fail("authenticate", why);
        }
    }
    let mut new = json!({ "cwd": cwd, "mcpServers": [mcp] });
    if let Some(meta) = session_meta(&shared.spec) {
        new["_meta"] = meta;
    }
    let opened = match shared.request("session/new", new, start) {
        Ok(opened) => opened,
        Err(why) => return fail("session/new", why),
    };
    let session = opened["sessionId"].clone();
    let mut model = model_of(&opened);
    let (resolved_model, resolved_effort) = resolve_model_and_effort(&opened, shared.spec.model.as_deref(), shared.spec.effort.as_deref());
    if let Some(wanted) = &resolved_model {
        match set_model(shared, &session, &opened, wanted, start) {
            Ok(true) => model = Some(wanted.clone()),
            Ok(false) => {}
            Err(why) => return fail("choosing the model", why),
        }
        // The entry names a model: the session runs on that one or does not run. A harness
        // that fell back to its own default would be spending on a model nobody chose.
        if model.as_deref() != Some(wanted.as_str()) {
            let runs = model.map_or("does not say which model it runs".to_string(), |m| format!("runs \"{m}\""));
            return (false, false, format!("the harness {runs}, and its entry names \"{wanted}\": no prompt was sent"), None);
        }
    }
    lock(&shared.seen).model = model;
    if let Some(effort) = &resolved_effort {
        let _ = set_effort(shared, &session, &opened, effort, start);
    }
    if shared.time_over.load(Ordering::SeqCst) || shared.stop.load(Ordering::SeqCst) {
        return fail("session/prompt", Failure::Stopped("stopped before sending the prompt"));
    }
    let asked = shared.wire.ask("session/prompt", json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] }));
    let outcome = shared.wait(&asked, None, true);
    let (ok, capped, detail, stop) = match outcome {
        // The turn is over, and the harness had announced a tool its entry does not allow:
        // an answer that came before the next look at the announcement does not make the
        // session one that ended well. The reader handles what a harness says in the order
        // it was said, so an announcement made before the answer is known here.
        Ok(result) if !lock(&shared.seen).outside.is_empty() => {
            fold_usage(shared, &result);
            let said = outside_words(&lock(&shared.seen).outside);
            (false, false, said, result["stopReason"].as_str().map(String::from))
        }
        Ok(result) => {
            fold_usage(shared, &result);
            let stop = result["stopReason"].as_str().unwrap_or("unknown").to_string();
            // the harness's own turn limit is a cap like the kernel's
            (stop == "end_turn", matches!(stop.as_str(), "max_turn_requests" | "max_tokens"), format!("the turn ended: {stop}"), Some(stop))
        }
        Err(why @ (Failure::Stopped(_) | Failure::Timeout | Failure::Outside)) => {
            // ask it to stop, and give it a moment to say how its turn ended
            shared.wire.notify("session/cancel", json!({ "sessionId": session }));
            if let Ok(Ok(result)) = asked.recv_timeout(GRACE) {
                fold_usage(shared, &result);
            }
            match why {
                // not a cap: the harness is not what its entry says, and the session failed
                Failure::Outside => (false, false, outside_words(&lock(&shared.seen).outside), Some("cancelled".to_string())),
                Failure::Timeout => (false, true, "the session spent its time".to_string(), Some("cancelled".to_string())),
                _ => (false, true, why.to_string(), Some("cancelled".to_string())),
            }
        }
        Err(why) => {
            lock(&shared.seen).signed_out |= why.signed_out();
            (false, false, format!("session/prompt: {why}"), None)
        }
    };
    if hello["agentCapabilities"]["sessionCapabilities"]["close"].is_object() && !shared.wire.closed.load(Ordering::SeqCst) {
        let _ = shared.wire.ask("session/close", json!({ "sessionId": session })).recv_timeout(Duration::from_secs(2));
    }
    (ok, capped, detail, stop)
}

/// Until ACP returns the final split the only live number is context size.
/// For a component budget reserve one snapshot, never a repeated sum of that context.
/// Per-body caps and ordinary total budgets retain their original running sum.
fn live_budget(usage: &BTreeMap<String, u64>, basis: crate::usage::Basis) -> Option<u64> {
    if basis == crate::usage::Basis::Total {
        return usage.get("reported_tokens").or_else(|| usage.get("context_sum")).copied();
    }
    if !usage.contains_key("reported_tokens") {
        return usage.get("context_end").or_else(|| usage.get("context_sum")).copied();
    }
    let mut day = crate::usage::DailyUsage::default();
    day.add(usage);
    Some(day.charged(basis))
}

#[test]
fn live_cache_aware_budget_uses_one_snapshot_until_the_final_split() {
    use crate::usage::Basis;
    let mut usage = BTreeMap::from([("context_sum".to_string(),12_555_031),("context_end".to_string(),165_592)]);
    assert_eq!(live_budget(&usage, Basis::Total), Some(12_555_031));
    assert_eq!(live_budget(&usage, Basis::Uncached), Some(165_592));
    for (name, n) in [("reported_tokens", 1100), ("reported_cached_read", 1000), ("reported_input", 90), ("reported_output", 10)] {
        usage.insert(name.to_string(), n);
    }
    assert_eq!(live_budget(&usage, Basis::Uncached), Some(100));
}

/// What the answer to a prompt says the turn used, where a harness says it.
fn fold_usage(shared: &Shared, result: &Value) {
    let usage = &result["usage"];
    let mut seen = lock(&shared.seen);
    for (name, from) in [("reported_tokens", "totalTokens"), ("reported_input", "inputTokens"), ("reported_output", "outputTokens"), ("reported_cached_read", "cachedReadTokens"), ("reported_cached_write", "cachedWriteTokens"), ("reported_thought", "thoughtTokens")] {
        if let Some(n) = usage[from].as_u64() {
            seen.usage.insert(name.to_string(), held(n));
        }
    }
}

/// Start a harness in a habitat and begin reading what it says. Nothing is asked of it yet.
fn start(spec: &Spec, extra: &BTreeMap<String, String>, habitat: &dyn Habitat) -> Result<(Arc<Shared>, Arc<Mutex<Child>>)> {
    let mut env = environment(habitat, &spec.env, extra);
    if let Some(tmp) = habitat.tmp() {
        // Claude Code keeps its own temporary files in /tmp whatever TMPDIR says, unless told
        if spec.harness == Some(Harness::Claude) && !spec.env.contains_key("CLAUDE_CODE_TMPDIR") && !extra.contains_key("CLAUDE_CODE_TMPDIR") {
            env.insert("CLAUDE_CODE_TMPDIR".to_string(), tmp.display().to_string());
        }
    }
    let mut command = habitat.command(&spec.acp, &env)?;
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::body::detached(&mut command);
    let mut child = command.spawn().map_err(|e| Error::Bad(format!("the harness could not be started: {e}")))?;
    let (Some(stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else { return crate::bad("the harness has no pipes") };
    let wire = Wire { stdin: Mutex::new(Some(stdin)), next: AtomicU64::new(1), waiting: Mutex::new(HashMap::new()), closed: AtomicBool::new(false) };
    let shared = Arc::new(Shared { wire, seen: Mutex::new(Seen::default()), stop: AtomicBool::new(false), time_over: AtomicBool::new(false), ended: Mutex::new(None), stderr: Mutex::default(), started: Instant::now(), active: Mutex::new(Instant::now()), spec: spec.clone() });

    let reading = shared.clone();
    std::thread::Builder::new().name("acp-read".into()).spawn(move || read(&reading, stdout))?;
    let kept = shared.clone();
    std::thread::Builder::new().name("acp-stderr".into()).spawn(move || {
        let mut chunk = [0u8; 1024];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            lock(&kept.stderr).add(&chunk[..n]);
        }
    })?;
    Ok((shared, Arc::new(Mutex::new(child))))
}

impl Body for AcpBody {
    fn open(&self, opening: &Opening, habitat: &dyn Habitat) -> Result<Box<dyn Running>> {
        let digest: Digest = serde_json::from_str(opening.digest)?;
        let text = match is_open(&self.spec) {
            true => prompt::session_open(&digest, opening.untaken, habitat.folder(), habitat.branch().map(|b| (habitat.workdir(), b, habitat.branch_out()))),
            false => prompt::session_with_project(&digest, opening.untaken, self.spec.project.as_deref()),
        };
        let (shared, child) = start(&self.spec, opening.env, habitat)?;
        // the kernel's server and no other, with this wake's token and no other
        let http = json!({ "type": "http", "name": SERVER_NAME, "url": opening.mcp_url, "headers": [{ "name": "Authorization", "value": format!("Bearer {}", opening.token) }] });
        // the same two things, for a harness that starts its servers as programs: handed to
        // the bridge in its environment, by the harness, and to nothing else
        let stdio = self.spec.bridge.as_ref().map(|bridge| json!({ "name": SERVER_NAME, "command": bridge.display().to_string(), "args": [], "env": [{ "name": BRIDGE_URL, "value": opening.mcp_url }, { "name": BRIDGE_TOKEN, "value": opening.token }] }));
        let servers = Servers { http, stdio };
        // the habitat's own folder, or for an open one the swarm's project (slice 2: a worktree)
        let cwd = habitat.workdir().display().to_string();
        let (driving, theirs) = (shared.clone(), child.clone());
        std::thread::Builder::new().name("acp".into()).spawn(move || {
            let (ok, capped, mut detail, stop) = drive(&driving, text, cwd, servers);
            // the session is over: the harness is told by its input closing, and then made to go
            lock(&driving.wire.stdin).take();
            let waited = Instant::now();
            // Drop the guard before sleeping so shutdown can stop all
            // remaining children when its single grace period expires.
            while waited.elapsed() < Duration::from_secs(2) {
                if !matches!(lock(&theirs).try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            kill(&mut lock(&theirs));
            if !ok && !capped {
                let said = lock(&driving.stderr).text();
                if !said.is_empty() {
                    detail = format!("{detail}: {said}");
                }
            }
            finish(&driving, ok, capped, detail, stop.as_deref());
        })?;
        Ok(Box::new(RunningAcp { shared, child }))
    }
}

/// Start a body's harness in a habitat, outside any wake, and see how far it gets and whether
/// it is what its entry says: for a person, before agents run on it. Each thing found is
/// said as it is found. With no credential the harness is still started, opened and asked
/// which tools it has, and the check says where it stopped. Returns whether everything that
/// could be checked held. `every`: what it was handed, taken out of its words.
///
/// Claude Code says which tools it has when a turn starts, so the check sends one short
/// prompt and stops the turn as soon as it has the list: with a credential kept, the model
/// may answer a word before it is stopped. A harness that does not say is not asked.
pub fn check(spec: &Spec, extra: &BTreeMap<String, String>, habitat: &dyn Habitat, every: &[String], say: &mut dyn FnMut(String)) -> bool {
    let (shared, child) = match start(spec, extra, habitat) {
        Ok(started) => started,
        Err(e) => {
            say(format!("FAILED to start: {e}"));
            return false;
        }
    };
    let held = open_as_asked(&shared, habitat, every, say).is_some_and(|(session, held)| examine(&shared, session, held, every, say));
    lock(&shared.wire.stdin).take();
    kill(&mut lock(&child));
    let said = crate::guard::clean(&lock(&shared.stderr).text(), every);
    if !held && !said.is_empty() {
        say(format!("the harness's last words: {}", clip_text(&said, 600)));
    }
    held
}

/// Does this body open a session here, and on the model its entry names? The harness is asked what
/// it offers, and its model nothing: no prompt is sent.
pub fn takes_its_model(spec: &Spec, habitat: &dyn Habitat) -> bool {
    let Ok((shared, child)) = start(spec, &BTreeMap::new(), habitat) else { return false };
    let opened = open_as_asked(&shared, habitat, &[], &mut |_| ());
    lock(&shared.wire.stdin).take();
    kill(&mut lock(&child));
    opened.is_some_and(|(_, held)| held)
}

/// As far as a session that is open: the session, and whether it is on the model asked for.
fn open_as_asked(shared: &Shared, habitat: &dyn Habitat, every: &[String], say: &mut dyn FnMut(String)) -> Option<(Value, bool)> {
    let theirs = |said: &str| crate::guard::clean(said, every);
    let spec = &shared.spec;
    let start = Duration::from_millis(spec.caps.start_ms.unwrap_or(START_MS));
    let init = json!({ "protocolVersion": 1, "clientInfo": { "name": NAME, "version": env!("CARGO_PKG_VERSION") }, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } });
    let hello = match shared.request("initialize", init, start) {
        Ok(hello) => hello,
        Err(why) => {
            say(format!("FAILED at initialize: {}", theirs(&why.to_string())));
            return None;
        }
    };
    say(format!("started in its habitat and answered: {} {}", theirs(hello["agentInfo"]["name"].as_str().unwrap_or("a harness with no name")), theirs(hello["agentInfo"]["version"].as_str().unwrap_or(""))));
    if hello["agentCapabilities"]["mcpCapabilities"]["http"] != true {
        match &spec.bridge {
            Some(bridge) => say(format!("it takes no MCP server over HTTP: its sessions reach the kernel through {}", bridge.display())),
            None => {
                say(format!("FAILED: {NO_HTTP}"));
                return None;
            }
        }
    }
    if let Some(method) = sign_in(spec) {
        match shared.request("authenticate", json!({ "methodId": method }), start) {
            Ok(_) => say(format!("it takes the sign-in its entry is for: {method}")),
            Err(why) => {
                say(format!("FAILED at authenticate ({method}): {}", theirs(&why.to_string())));
                return None;
            }
        }
    }
    let mut new = json!({ "cwd": habitat.folder().display().to_string(), "mcpServers": [] });
    if let Some(meta) = session_meta(spec) {
        new["_meta"] = meta;
    }
    let opened = match shared.request("session/new", new, start) {
        Ok(opened) => opened,
        Err(why) => {
            say(format!("FAILED at session/new: {}", theirs(&why.to_string())));
            return None;
        }
    };
    let session = opened["sessionId"].clone();
    let mut held = true;
    let mut model = model_of(&opened);
    let (resolved_model, resolved_effort) = resolve_model_and_effort(&opened, spec.model.as_deref(), spec.effort.as_deref());
    if let Some(wanted) = &resolved_model {
        match set_model(shared, &session, &opened, wanted, start) {
            Ok(true) => model = Some(wanted.clone()),
            Ok(false) => {}
            Err(why) => say(format!("choosing the model: {}", theirs(&why.to_string()))),
        }
        match &model {
            Some(runs) if runs == wanted => say(format!("a session opens, on the model its entry names: {wanted}")),
            Some(runs) => {
                held = false;
                say(format!("FAILED: a session opens on \"{}\", and its entry names \"{wanted}\"", theirs(runs)));
            }
            None => {
                held = false;
                say(format!("FAILED: it does not say which model a session runs on, and its entry names \"{wanted}\""));
            }
        }
    } else {
        say(format!("a session opens, on {}", theirs(model.as_deref().unwrap_or("a model it does not name"))));
    }
    if let Some(effort) = &resolved_effort {
        match set_effort(shared, &session, &opened, effort, start) {
            Ok(true) => say(format!("effort set via configOptions: {effort}")),
            Ok(false) => {}
            Err(why) => say(format!("choosing the effort: {}", theirs(&why.to_string()))),
        }
    }
    Some((session, held))
}

fn examine(shared: &Shared, session: Value, mut held: bool, every: &[String], say: &mut dyn FnMut(String)) -> bool {
    let theirs = |said: &str| crate::guard::clean(said, every);
    let spec = &shared.spec;
    let start = Duration::from_millis(spec.caps.start_ms.unwrap_or(START_MS));
    // Step 6b: one short prompt, and the model must answer it: a session that opens on a
    // credential the provider refuses is not a body that works. The tool list, where a harness
    // gives one, comes when this turn starts.
    let asked = shared.wire.ask("session/prompt", json!({ "sessionId": session, "prompt": [{ "type": "text", "text": CHECK_PROMPT }] }));
    let tools_checked = !spec.tools.is_empty() && spec.harness == Some(Harness::Claude);
    if spec.tools.is_empty() {
        say("its entry lists no tools of its own: nothing to hold it against".to_string());
    } else if !tools_checked {
        say("this harness does not say which tools it has: its list is not checked".to_string());
    }
    let begun = Instant::now();
    let mut answer = None;
    while tools_checked && lock(&shared.seen).announced.is_none() && answer.is_none() && begun.elapsed() < start {
        answer = asked.recv_timeout(Duration::from_millis(50)).ok();
    }
    // the answer is waited for only when the tools, if listed, were what the entry allows
    let go_on = !tools_checked || {
        let seen = lock(&shared.seen);
        seen.announced.is_some() && seen.outside.is_empty()
    };
    if go_on {
        while answer.is_none() && begun.elapsed() < start {
            answer = asked.recv_timeout(Duration::from_millis(50)).ok();
        }
    }
    shared.wire.notify("session/cancel", json!({ "sessionId": session }));
    if go_on {
        let text: String = lock(&shared.seen).updates.iter().filter(|u| u["sessionUpdate"] == "agent_message_chunk").filter_map(|u| u["content"]["text"].as_str()).collect::<Vec<_>>().join("");
        if text.trim().trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("ok") {
            say("the model answered: a call to it went through".to_string());
        } else {
            held = false;
            say(match (answer.is_some(), text.trim()) {
                (_, said) if !said.is_empty() => format!("FAILED: the model did not answer as asked, which is how a harness says its credential was refused. It said: {}", clip_text(&theirs(said), 300)),
                (true, _) => "FAILED: the turn ended with no answer from the model".to_string(),
                (false, _) => "FAILED: the model did not answer in time".to_string(),
            });
        }
    }
    if !tools_checked {
        return held;
    }
    let seen = lock(&shared.seen);
    let Some(announced) = &seen.announced else {
        let why = match answer {
            Some(Err(why)) => why.to_string(),
            Some(Ok(_)) => "the turn ended and it had not said".to_string(),
            None => "it did not say in time".to_string(),
        };
        say(format!("STOPPED before it said which tools it has: {}", theirs(&why.to_string())));
        return false;
    };
    let has: Vec<String> = announced["tools"].as_array().map(|all| all.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
    let missing: Vec<&String> = spec.tools.iter().filter(|tool| !has.contains(tool)).collect();
    say(format!("it says it has these tools: {}", has.iter().map(|tool| theirs(tool)).collect::<Vec<_>>().join(", ")));
    if !seen.outside.is_empty() {
        held = false;
        say(format!("FAILED: its entry does not allow {}", seen.outside.iter().map(|tool| theirs(tool)).collect::<Vec<_>>().join(", ")));
    }
    if !missing.is_empty() {
        say(format!("note: its entry allows tools it does not have: {}", missing.iter().map(|t| t.as_str()).collect::<Vec<_>>().join(", ")));
    }
    if seen.outside.is_empty() {
        say("every tool it has is one its entry allows".to_string());
    }
    held
}

/// Say how the session ended, once. What it used and its trace are what was seen until now.
fn finish(shared: &Shared, ok: bool, capped: bool, detail: String, stop: Option<&str>) {
    let mut ended = lock(&shared.ended);
    if ended.is_none() {
        let seen = lock(&shared.seen);
        let usage = seen.usage(shared.started.elapsed().as_millis() as u64);
        let said = Some(seen.said.clone()).filter(|said| !said.trim().is_empty());
        *ended = Some(Ended { ok, detail, usage, capped, trace: Some(seen.reported(stop)), observed: Some(seen.observed()), said, signed_out: seen.signed_out });
    }
}

/// End the harness and everything in its process group.
fn kill(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        #[cfg(unix)]
        // SAFETY: `kill` takes two integers and touches no memory. The group is the one this
        // body made for its child, named by the child's pid, which is still ours: it has not
        // been waited for.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct RunningAcp {
    shared: Arc<Shared>,
    child: Arc<Mutex<Child>>,
}

impl Running for RunningAcp {
    fn poll(&mut self) -> Option<Ended> {
        lock(&self.shared.ended).clone()
    }

    /// End it now: the harness and whatever it started are killed, and what was seen of the
    /// session until now is what it leaves.
    fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        kill(&mut lock(&self.child));
        finish(&self.shared, false, true, "the session was stopped".to_string(), Some("cancelled"));
    }

    /// The thread that drives the session sees it, sends `session/cancel`, and ends the session
    /// with what the harness said last.
    fn wind_down(&mut self) -> bool {
        self.shared.time_over.store(true, Ordering::SeqCst);
        true
    }

    fn spent(&self) -> Option<(u64, u64)> {
        self.shared.spent()
    }

    fn idle_ms(&self) -> Option<u64> {
        Some(lock(&self.shared.active).elapsed().as_millis() as u64)
    }

    fn tokens(&self) -> Option<u64> {
        let seen = lock(&self.shared.seen);
        seen.usage.get("reported_tokens").or_else(|| seen.usage.get("context_sum")).copied()
    }

    fn budget_tokens(&self, basis: crate::usage::Basis) -> Option<u64> {
        live_budget(&lock(&self.shared.seen).usage, basis)
    }

    fn activity(&self) -> Option<crate::body::Activity> {
        let seen = lock(&self.shared.seen);
        Some(crate::body::Activity {
            progress: seen.progress(),
            turns: seen.turns,
            tool_calls: seen.tool_calls,
            last_tool: seen.last_tool.clone(),
            model: seen.model.clone(),
        })
    }
}

impl Drop for RunningAcp {
    fn drop(&mut self) {
        // a body does not outlive the node's interest in it
        self.shared.stop.store(true, Ordering::SeqCst);
        kill(&mut lock(&self.child));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_tracks_the_last_signal_without_copying_content_or_charging_context() {
        use crate::body::Phase;
        let mut s = Seen::default();
        assert_eq!(s.progress().phase, Some(Phase::Starting));
        for (kind, status, phase) in [
            ("agent_thought_chunk", "", Phase::Thinking),
            ("tool_call", "pending", Phase::Tool),
            ("tool_call_update", "failed", Phase::ToolFailed),
            ("tool_call_update", "completed", Phase::ToolDone),
            ("agent_message_chunk", "", Phase::Writing),
        ] {
            s.update(&json!({"sessionUpdate":kind, "status":status, "content":{"text":"private"}}));
            s.update(&json!({"sessionUpdate":"usage_update", "used":49700, "size":200000}));
            let snapshot = s.progress();
            assert_eq!(snapshot.phase, Some(phase));
            assert_eq!((snapshot.context_used, snapshot.context_window), (Some(49700), Some(200000)));
            assert!(!serde_json::to_string(&snapshot).unwrap().contains("private"));
            assert!(!s.usage.contains_key("reported_tokens"));
        }
    }

    /// Repro (sweep 2): `Seen::update` only notes "a tool's result came back" (`between`) on a
    /// `tool_call_update` with status completed/failed. A `tool_call` that already arrives
    /// `completed` (a harness that announces a finished call in one message) leaves `between`
    /// false, so the model's next message is not counted as a new turn, and `turns` (which the
    /// body's turn cap and the usage record rely on) is undercounted.
    #[test]
    fn a_tool_call_announced_already_completed_still_starts_a_new_turn_after_it() {
        let say = |text: &str| json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } });
        let mut seen = Seen::default();
        seen.update(&say("I will look."));
        seen.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "run", "status": "completed" }));
        seen.update(&say("Done."));
        assert_eq!((seen.turns, seen.tool_calls), (2, 1), "the message after a finished tool call is a second turn");
    }

    #[test]
    fn text_that_comes_in_pieces_is_one_entry_and_usage_is_folded() {
        let mut seen = Seen::default();
        for piece in ["I will ", "run the ", "tests."] {
            seen.update(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": piece } }));
        }
        seen.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "run", "kind": "execute" }));
        seen.update(&json!({ "sessionUpdate": "usage_update", "used": 1200, "size": 200000, "cost": { "amount": 0.0125, "currency": "USD" } }));
        seen.update(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed" }));
        seen.update(&json!({ "sessionUpdate": "available_commands_update", "availableCommands": [] }));
        seen.update(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Done." } }));
        assert_eq!(seen.updates.len(), 4);
        assert_eq!(seen.updates[0]["content"]["text"], "I will run the tests.");
        assert_eq!((seen.turns, seen.tool_calls), (2, 1));
        assert_eq!(seen.said, "Done.");
        let usage = seen.usage(42);
        assert_eq!((usage["context_end"], usage["context_sum"], usage["reported_cost"], usage["ms"], usage["turns"]), (1200, 1200, 12_500, 42, 2));
    }

    #[test]
    fn its_last_words_outlive_a_closing_tool_call_and_a_full_trace() {
        let mut seen = Seen::default();
        let say = |text: &str| json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } });
        seen.update(&say("I will look."));
        seen.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "run" }));
        seen.update(&say("Which branch "));
        seen.update(&say("do you want?"));
        // it arms its next wake and ends without another word
        seen.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "title": "subscribe" }));
        assert_eq!(seen.said, "Which branch do you want?");
        seen.bytes = TRACE_MAX;
        seen.update(&say("Never mind."));
        assert_eq!(seen.said, "Never mind.");
    }

    #[test]
    fn f4_a_line_longer_than_the_limit_is_passed_over_and_the_next_is_read() {
        let mut printed = vec![b'x'; LINE_MAX + 10];
        printed.extend_from_slice(b"\n{\"second\":true}\r\n\nlast, with no line break");
        let mut read = Vec::new();
        lines(BufReader::with_capacity(64 * 1024, &printed[..]), |line| read.push(line.to_string()));
        assert_eq!(read, ["{\"second\":true}", "", "last, with no line break"]);
        // a line of exactly the limit is still a line
        let mut printed = vec![b'y'; LINE_MAX - 1];
        printed.push(b'\n');
        let mut longest = 0;
        lines(BufReader::new(&printed[..]), |line| longest = line.len());
        assert_eq!(longest, LINE_MAX - 1);
    }

    #[test]
    fn f5_what_a_harness_reports_is_cut_to_what_a_record_can_hold() {
        let mut seen = Seen::default();
        seen.update(&json!({ "sessionUpdate": "usage_update", "used": u64::MAX, "size": 9_007_199_254_740_992u64, "cost": { "amount": 1e300, "currency": "USD" } }));
        seen.update(&json!({ "sessionUpdate": "usage_update", "used": u64::MAX }));
        let usage = seen.usage(u64::MAX);
        assert!(usage.values().all(|n| *n <= MAX_SAFE), "{usage:?}");
        assert_eq!((usage["context_sum"], usage["reported_cost"], usage["ms"]), (MAX_SAFE, MAX_SAFE, MAX_SAFE));
        seen.update(&json!({ "sessionUpdate": "usage_update", "cost": { "amount": -1.0 } }));
        seen.update(&json!({ "sessionUpdate": "usage_update", "cost": { "amount": f64::NAN } }));
        assert_eq!(seen.usage(0)["reported_cost"], MAX_SAFE);
    }

    #[test]
    fn f8_a_running_total_and_a_size_at_the_end_are_two_numbers() {
        let mut seen = Seen::default();
        for used in [20_000u64, 24_000, 25_000] {
            seen.update(&json!({ "sessionUpdate": "usage_update", "used": used, "size": 200_000 }));
        }
        let usage = seen.usage(0);
        assert_eq!((usage["context_end"], usage["context_sum"], usage["context_window"]), (25_000, 69_000, 200_000));
        assert!(!usage.contains_key("tokens") && !usage.contains_key("context"));
    }

    #[test]
    fn f12_joined_text_and_permission_requests_stay_inside_the_traces_limit() {
        let mut seen = Seen { bytes: TRACE_MAX - 10, ..Seen::default() };
        seen.update(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "a" } }));
        let before = seen.bytes;
        for _ in 0..50 {
            seen.update(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "z".repeat(100) } }));
        }
        assert!(seen.bytes <= TRACE_MAX + 64 && seen.bytes >= before, "{}", seen.bytes);
        seen.asked(json!({ "toolCall": { "title": "t".repeat(1000) } }));
        assert_eq!((seen.permissions.len(), seen.asked_dropped), (0, 1));
        assert_eq!(seen.observed()["permissions_dropped"], 1);
    }

    #[test]
    fn f11_a_permission_request_names_its_tool_as_claude_codes_adapter_does() {
        // the shapes are those of the requests the live run recorded
        let own = json!({ "toolCall": { "name": "Bash", "kind": "execute", "title": "node --test" } });
        let kernels = json!({ "toolCall": { "name": "mcp__ekip__emit", "kind": "other", "_meta": { "claudeCode": { "toolName": "mcp__ekip__emit" } } } });
        let only_meta = json!({ "toolCall": { "title": "x", "_meta": { "claudeCode": { "toolName": "WebSearch" } } } });
        assert_eq!((Shared::tools_of(&own), Shared::tools_of(&kernels), Shared::tools_of(&only_meta)), (vec!["Bash"], vec!["mcp__ekip__emit", "mcp__ekip__emit"], vec!["WebSearch"]));
        assert!(Shared::tools_of(&json!({ "toolCall": { "title": "something" } })).is_empty());
        let allowed = ["Bash".to_string()];
        assert!(permitted(&allowed, &own) && permitted(&allowed, &kernels) && !permitted(&allowed, &only_meta));
        // the second review, R2-F2: two names that differ, and one of them is not allowed
        let two = |name: &str, meta: &str| json!({ "toolCall": { "name": name, "_meta": { "claudeCode": { "toolName": meta } } } });
        assert!(!permitted(&allowed, &two("Bash", "WebSearch")) && !permitted(&allowed, &two("WebSearch", "Bash")) && permitted(&allowed, &two("Bash", "mcp__ekip__emit")));
        assert!(!permitted(&allowed, &json!({ "toolCall": { "title": "no name at all" } })) && permitted(&[], &only_meta));
    }

    #[test]
    fn a_tool_that_only_looks_like_the_kernels_is_not_the_kernels() {
        let allowed = ["Bash".to_string()];
        let named = |tool: &str| json!({ "toolCall": { "name": tool } });
        for lookalike in ["mcp__ekipx__emit", "mcp__ekip_emit", "mcp_ekip__emit", "MCP__ekip__emit", "xmcp__ekip__emit", " mcp__ekip__emit", "mcp__other__emit", ""] {
            assert!(!permitted(&allowed, &named(lookalike)), "{lookalike:?} was allowed");
        }
        assert!(permitted(&allowed, &named("mcp__ekip__emit")));
        // a name that is not text names nothing
        assert!(!permitted(&allowed, &json!({ "toolCall": { "name": 7, "_meta": { "claudeCode": { "toolName": ["Bash"] } } } })));
        assert!(!permitted(&allowed, &json!({})));
    }

    #[test]
    fn r2_f2_a_tool_announced_once_stays_announced() {
        let mut seen = Seen::default();
        let allowed = ["Bash".to_string()];
        seen.announce(&json!({ "tools": ["Bash", "WebSearch"] }), &allowed);
        // a second announcement that leaves it out does not take the first back
        seen.announce(&json!({ "tools": ["Bash", "WebFetch"] }), &allowed);
        seen.announce(&json!({ "tools": ["Bash"] }), &allowed);
        assert_eq!(seen.outside, ["WebSearch", "WebFetch"]);
    }

    #[test]
    fn f11_tools_a_harness_announces_are_held_against_its_entry() {
        let mut seen = Seen::default();
        let allowed = ["Bash".to_string(), "Read".to_string()];
        seen.announce(&json!({ "tools": ["Bash", "Read", "mcp__ekip__emit"], "mcp_servers": [{ "name": "ekip", "status": "connected" }], "model": "small" }), &allowed);
        assert!(seen.outside.is_empty());
        assert_eq!(seen.reported(None)["announced"], json!({ "tools": ["Bash", "Read", "mcp__ekip__emit"], "mcp_servers": ["ekip"], "model": "small" }));
        seen.announce(&json!({ "tools": ["Bash", "WebSearch", "mcp__other__send", "mcp__ekip__emit"] }), &allowed);
        assert_eq!(seen.outside, ["WebSearch", "mcp__other__send"]);
        // an entry that lists no tools is held against nothing
        let mut open = Seen::default();
        open.announce(&json!({ "tools": ["WebSearch"] }), &[]);
        assert!(open.outside.is_empty());
    }

    #[test]
    fn a_trace_is_bounded_whatever_a_harness_sends() {
        let mut seen = Seen::default();
        let long = "x".repeat(3 * TEXT_MAX);
        seen.update(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "rawOutput": long }));
        assert!(seen.updates[0]["rawOutput"].as_str().unwrap().len() < TEXT_MAX + 64);
        for n in 0..400 {
            seen.update(&json!({ "sessionUpdate": "tool_call", "toolCallId": format!("t{n}"), "rawInput": "y".repeat(TEXT_MAX) }));
        }
        assert!(seen.bytes <= TRACE_MAX && seen.dropped > 0);
        assert_eq!(seen.reported(None)["dropped"], seen.dropped);
        // a piece of text does not grow one entry without end either
        let mut seen = Seen::default();
        for _ in 0..10 {
            seen.update(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "z".repeat(1000) } }));
        }
        assert!(seen.updates.len() == 1 && seen.updates[0]["content"]["text"].as_str().unwrap().len() < TEXT_MAX + 64);
    }

    #[test]
    fn resolve_model_splits_combined_cli_model_and_thought_level() {
        let opened = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gemini-4-carbon",
                    "options": [{ "value": "gemini-4-carbon" }, { "value": "gemini-4-neon" }]
                },
                {
                    "id": "thought_level",
                    "category": "thought_level",
                    "currentValue": "medium",
                    "options": [{ "value": "low" }, { "value": "medium" }, { "value": "high" }]
                }
            ]
        });
        assert_eq!(
            resolve_model_and_effort(&opened, Some("gemini-4-neon-high"), None),
            (Some("gemini-4-neon".into()), Some("high".into()))
        );
        // Explicit effort overrides the implied suffix.
        assert_eq!(
            resolve_model_and_effort(&opened, Some("gemini-4-neon-high"), Some("low")),
            (Some("gemini-4-neon".into()), Some("low".into()))
        );
        // Exact offered model stays intact.
        assert_eq!(
            resolve_model_and_effort(&opened, Some("gemini-4-neon"), Some("high")),
            (Some("gemini-4-neon".into()), Some("high".into()))
        );
        // Unknown model is left untouched so drive() fails cleanly.
        assert_eq!(
            resolve_model_and_effort(&opened, Some("unknown-model-high"), None),
            (Some("unknown-model-high".into()), None)
        );
    }

    #[test]
    fn a_failure_says_what_it_is_and_only_authentication_required_is_signed_out() {
        let rpc = |code| Failure::Rpc { code, message: "m".into() };
        assert!(rpc(-32000).signed_out());
        assert!(!rpc(-32001).signed_out());
        assert!(!Failure::Closed.signed_out());
        assert_eq!(rpc(-32000).to_string(), "the harness is not signed in (m)");
        assert_eq!(rpc(7).to_string(), "the harness answered with error 7: m");
        assert_eq!(Failure::Timeout.to_string(), "the harness did not answer in time");
        assert_eq!(Failure::Closed.to_string(), "the harness ended");
        assert_eq!(Failure::Stopped("stopped").to_string(), "stopped");
        assert!(Failure::Outside.to_string().contains("does not allow"));
    }

    #[test]
    fn a_number_a_harness_reports_is_held_at_what_a_record_can_hold() {
        assert_eq!(held(5), 5);
        assert_eq!(held(u64::MAX), MAX_SAFE);
    }

    #[test]
    fn a_tool_call_without_a_status_is_a_tool_and_an_update_without_one_changes_nothing() {
        use crate::body::Phase;
        let mut s = Seen::default();
        s.update(&json!({ "sessionUpdate": "tool_call", "title": "x" }));
        assert_eq!(s.phase, Some(Phase::Tool));
        s.update(&json!({ "sessionUpdate": "tool_call_update", "status": "completed" }));
        assert_eq!(s.phase, Some(Phase::ToolDone));
        s.update(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t" }));
        assert_eq!(s.phase, Some(Phase::ToolDone), "an update with no status keeps the phase");
        s.update(&json!({ "sessionUpdate": "tool_call_update", "status": "in_progress" }));
        assert_eq!(s.phase, Some(Phase::Tool));
        s.update(&json!({ "sessionUpdate": "tool_call_update", "status": "something-new" }));
        assert_eq!(s.phase, Some(Phase::Tool), "an unknown status of an update keeps the phase");
        let mut s = Seen::default();
        s.update(&json!({ "sessionUpdate": "plan", "status": "pending" }));
        assert_eq!(s.phase, None, "only a tool's status says anything of the phase");
    }

    #[test]
    fn what_the_model_said_is_cut_at_the_limit_and_one_text_is_one_entry_up_to_it() {
        let say = |text: &str| json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m", "content": { "type": "text", "text": text } });
        let mut s = Seen::default();
        let almost = "a".repeat(TEXT_MAX - 1);
        s.update(&say(&almost));
        s.update(&say("bcd"));
        assert!(s.said.len() > TEXT_MAX - 1);
        assert!(s.said.starts_with(&almost) && s.said[TEXT_MAX - 1..].starts_with('b'));
        // `said` is full at TEXT_MAX: nothing more is added to it
        let mut s = Seen::default();
        s.update(&say(&"a".repeat(TEXT_MAX)));
        let before = s.said.clone();
        s.update(&say("more"));
        assert_eq!(s.said, before);
        // the entry in the trace holds its room: one text of exactly TEXT_MAX is full too
        assert_eq!(s.updates.len(), 1);
        assert_eq!(s.updates[0]["content"]["text"].as_str().unwrap().len(), TEXT_MAX);
        // a piece is added to the entry while the whole trace has room, and by what is left
        let mut s = Seen::default();
        s.update(&say("ab"));
        s.bytes = TRACE_MAX - 1;
        s.update(&say("cdef"));
        let joined = s.updates[0]["content"]["text"].as_str().unwrap().to_string();
        assert!(joined.starts_with("abc[3 bytes more]"), "{joined}");
        let bytes = s.bytes;
        s.update(&say("zz"));
        assert_eq!((s.updates[0]["content"]["text"].as_str().unwrap(), s.bytes), (joined.as_str(), bytes), "a full trace takes no more");
    }

    #[test]
    fn the_trace_keeps_an_entry_that_fits_exactly_and_counts_what_it_drops() {
        let mut s = Seen::default();
        let entry = json!("x");
        let size = entry.to_string().len();
        s.bytes = TRACE_MAX - size;
        s.keep(entry.clone());
        assert_eq!((s.updates.len(), s.dropped, s.bytes), (1, 0, TRACE_MAX));
        s.keep(entry.clone());
        assert_eq!((s.updates.len(), s.dropped, s.bytes), (1, 1, TRACE_MAX));
        let mut s = Seen::default();
        s.asked(entry.clone());
        assert_eq!((s.permissions.len(), s.asked_dropped, s.bytes), (1, 0, size));
        s.bytes = TRACE_MAX - size;
        s.asked(entry.clone());
        assert_eq!((s.permissions.len(), s.asked_dropped, s.bytes), (2, 0, TRACE_MAX));
        s.asked(entry);
        assert_eq!((s.permissions.len(), s.asked_dropped, s.bytes), (2, 1, TRACE_MAX));
    }

    #[test]
    fn what_was_seen_and_what_was_reported_say_what_was_kept() {
        let mut s = Seen::default();
        s.asked(json!({ "answered": "allow_once" }));
        assert_eq!(s.observed(), json!({ "permissions": [{ "answered": "allow_once" }] }));
        s.asked_dropped = 2;
        assert_eq!(s.observed()["permissions_dropped"], 2);
        s.update(&json!({ "sessionUpdate": "plan" }));
        assert!(s.reported(None).get("dropped").is_none());
        assert!(s.reported(None).get("stop").is_none());
        s.dropped = 1;
        s.model = Some("m1".into());
        let reported = s.reported(Some("end_turn"));
        assert_eq!((reported["dropped"].clone(), reported["stop"].clone(), reported["model"].clone()), (json!(1), json!("end_turn"), json!("m1")));
        assert_eq!(reported["updates"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn permission_for_a_tool_is_given_for_the_kernels_and_the_entrys_and_for_nothing_unnamed() {
        let call = |name: &str| json!({ "toolCall": { "name": name } });
        let meta = |name: &str| json!({ "toolCall": { "_meta": { "claudeCode": { "toolName": name } } } });
        let allowed = vec!["Read".to_string()];
        assert!(permitted(&[], &json!({})), "an entry that lists none allows all");
        assert!(permitted(&allowed, &call("Read")));
        assert!(permitted(&allowed, &call("mcp__ekip__emit")));
        assert!(!permitted(&allowed, &call("Bash")));
        assert!(!permitted(&allowed, &json!({})), "a request that names no tool is not allowed");
        assert!(permitted(&allowed, &meta("Read")));
        assert!(!permitted(&allowed, &meta("Bash")));
        let both = json!({ "toolCall": { "name": "Read", "_meta": { "claudeCode": { "toolName": "Bash" } } } });
        assert!(!permitted(&allowed, &both), "every name the request gives must be allowed");
    }

    #[test]
    fn a_session_ended_for_outside_tools_is_told_which() {
        let words = outside_words(&["Bash".to_string(), "Write".to_string()]);
        assert!(words.contains("Bash, Write") && words.contains("--check") && words.contains("--tool"), "{words}");
    }

    #[test]
    fn the_model_and_the_options_are_found_by_category_or_by_id() {
        let by_category = json!({ "configOptions": [{ "id": "x", "category": "model", "currentValue": "m1" }] });
        let by_id = json!({ "configOptions": [{ "id": "model", "currentValue": "m2" }] });
        let neither = json!({ "configOptions": [{ "id": "mode", "category": "mode", "currentValue": "m3" }] });
        let legacy = json!({ "models": { "currentModelId": "m4" } });
        assert_eq!(model_of(&by_category).as_deref(), Some("m1"));
        assert_eq!(model_of(&by_id).as_deref(), Some("m2"));
        assert_eq!(model_of(&neither), None);
        assert_eq!(model_of(&legacy).as_deref(), Some("m4"));
        assert_eq!(model_of(&json!({})), None);
        assert!(model_option(&by_category).is_some() && model_option(&by_id).is_some());
        assert!(model_option(&neither).is_none() && model_option(&legacy).is_none());
        let named = |key: &str, value: &str| json!({ "configOptions": [{ key: value, "currentValue": "v" }] });
        for (key, value) in [("category", "thought_level"), ("id", "thought_level"), ("id", "reasoning_effort"), ("id", "effort")] {
            assert!(effort_option(&named(key, value)).is_some(), "{key} {value}");
        }
        assert!(effort_option(&named("id", "model")).is_none());
        assert!(effort_option(&named("category", "model")).is_none());
        assert!(effort_option(&json!({})).is_none());
    }

    #[test]
    fn a_model_is_resolved_against_what_the_harness_offers_by_every_way_it_offers_it() {
        let wanted = |opened: &Value, model: &str| resolve_model_and_effort(opened, Some(model), None);
        // a combined name whose parts are offered the older way, by `models` and a bare effort option
        let legacy = json!({
            "models": { "currentModelId": "base", "availableModels": [{ "modelId": "other" }] },
            "configOptions": [{ "id": "effort", "currentValue": "high", "options": [{ "value": "low" }] }]
        });
        assert_eq!(wanted(&legacy, "base"), (Some("base".into()), None));
        assert_eq!(wanted(&legacy, "other"), (Some("other".into()), None), "offered in availableModels");
        assert_eq!(wanted(&legacy, "base-low"), (Some("base".into()), Some("low".into())));
        assert_eq!(wanted(&legacy, "base-high"), (Some("base".into()), Some("high".into())), "the current effort counts as offered");
        assert_eq!(wanted(&legacy, "other-low"), (Some("other".into()), Some("low".into())));
        assert_eq!(wanted(&legacy, "nope-low"), (Some("nope-low".into()), None));
        assert_eq!(wanted(&legacy, "base-nope"), (Some("base-nope".into()), None));
        // the model option's current value counts as offered, by category or by id
        for option in [json!({ "id": "model" }), json!({ "id": "x", "category": "model" })] {
            let mut option = option;
            option["currentValue"] = json!("cur");
            let opened = json!({ "configOptions": [option] });
            assert_eq!(wanted(&opened, "cur"), (Some("cur".into()), None));
        }
        // no model wanted: the effort alone passes through
        assert_eq!(resolve_model_and_effort(&legacy, None, Some("low")), (None, Some("low".into())));
        // a model that is not the wanted one is not taken for it
        let two = json!({ "configOptions": [{ "id": "mode", "category": "mode", "currentValue": "cur" }] });
        assert_eq!(wanted(&two, "cur-x"), (Some("cur-x".into()), None));
    }

    /// A session's shared state around a stand-in harness: a shell that answers every request
    /// it is sent with an empty result, and says nothing else.
    fn stand_in(spec: Spec) -> (Shared, Child) {
        let mut child = std::process::Command::new("sh")
            .args(["-c", r#"i=0; while read line; do i=$((i+1)); echo "{\"jsonrpc\":\"2.0\",\"id\":$i,\"result\":{}}"; done"#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let wire = Wire { stdin: Mutex::new(child.stdin.take()), next: AtomicU64::new(1), waiting: Mutex::new(HashMap::new()), closed: AtomicBool::new(false) };
        let shared = Shared { wire, seen: Mutex::new(Seen::default()), stop: AtomicBool::new(false), time_over: AtomicBool::new(false), ended: Mutex::new(None), stderr: Mutex::default(), started: Instant::now(), active: Mutex::new(Instant::now()), spec };
        (shared, child)
    }

    #[test]
    fn the_largest_share_of_a_cap_is_what_a_session_has_spent() {
        let caps = |turns, tokens| Spec { caps: crate::body::Limits { turns, tokens, ..Default::default() }, ..Default::default() };
        let with = |spec: Spec, turns: u64, sum: u64| {
            let (shared, mut child) = stand_in(spec);
            {
                let mut seen = lock(&shared.seen);
                seen.turns = turns;
                seen.usage.insert("context_sum".into(), sum);
            }
            let _ = child.kill();
            shared
        };
        // turns 1 of 10 is a tenth, tokens 90 of 100 is nine tenths
        assert_eq!(with(caps(Some(10), Some(100)), 1, 90).spent(), Some((90, 100)));
        // turns 9 of 10, tokens 10 of 100
        assert_eq!(with(caps(Some(10), Some(100)), 9, 10).spent(), Some((9, 10)));
        // a cap of nothing, or no cap, is not held against
        assert_eq!(with(caps(Some(0), None), 5, 5).spent(), None);
        assert_eq!(with(caps(None, Some(100)), 5, 5).spent(), Some((5, 100)));
        assert_eq!(with(caps(None, None), 5, 5).spent(), None);
        // big numbers do not overflow the comparison
        assert_eq!(with(caps(Some(u64::MAX), Some(u64::MAX)), 1, u64::MAX / 2).spent(), Some((u64::MAX / 2, u64::MAX)));
        // a cap is spent when it is reached, not before
        assert!(!with(caps(Some(10), None), 9, 0).over());
        assert!(with(caps(Some(10), None), 10, 0).over());
        assert!(!with(caps(None, None), 99, 99).over());
    }

    #[test]
    fn a_requested_effort_is_asked_for_only_when_the_harness_offers_it_and_it_is_not_the_current() {
        let opened = |current: &str| json!({ "configOptions": [{ "id": "thought_level", "category": "thought_level", "currentValue": current, "options": [{ "value": "low" }, { "value": "high" }] }] });
        let (shared, mut child) = stand_in(Spec::default());
        let shared = Arc::new(shared);
        let (reading, stdout) = (shared.clone(), child.stdout.take().unwrap());
        std::thread::spawn(move || read(&reading, stdout));
        let limit = Duration::from_secs(5);
        let session = json!("s");
        assert!(set_effort(&shared, &session, &opened("low"), "high", limit).unwrap(), "offered and not current: asked, and answered");
        assert!(!set_effort(&shared, &session, &opened("high"), "high", limit).unwrap(), "already the current one");
        assert!(!set_effort(&shared, &session, &opened("low"), "max", limit).unwrap(), "not offered");
        assert!(!set_effort(&shared, &session, &json!({}), "high", limit).unwrap(), "no such option");
        let _ = child.kill();
    }

    #[test]
    fn only_a_closed_entry_of_antigravity_is_told_how_to_sign_in() {
        let spec = |harness, habitat| Spec { harness, habitat, ..Default::default() };
        assert_eq!(sign_in(&spec(Some(Harness::Agy), None)), Some("gemini-api-key"));
        assert_eq!(sign_in(&spec(Some(Harness::Agy), Some(Profile::Sealed))), Some("gemini-api-key"));
        assert_eq!(sign_in(&spec(Some(Harness::Agy), Some(Profile::Open))), None);
        assert_eq!(sign_in(&spec(Some(Harness::Claude), None)), None);
        assert_eq!(sign_in(&spec(Some(Harness::Codex), None)), None);
        assert_eq!(sign_in(&spec(None, None)), None);
    }

    #[test]
    fn the_harness_announcing_its_tools_is_read_only_at_the_start_of_a_turn_and_held_to_its_entry() {
        let init = |kind: &str, subtype: &str| json!({ "method": "_claude/sdkMessage", "params": { "message": { "type": kind, "subtype": subtype, "tools": ["Bash"], "model": "m" } } }).to_string();
        let run = |spec: Spec, lines: Vec<String>| {
            let (shared, mut child) = stand_in(spec);
            read(&shared, lines.join("\n").as_bytes());
            let _ = child.kill();
            shared
        };
        let entry = || Spec { tools: vec!["Read".into()], ..Default::default() };
        let seen = run(entry(), vec![init("system", "init")]);
        assert_eq!(lock(&seen.seen).outside, vec!["Bash".to_string()]);
        assert!(lock(&seen.seen).announced.is_some());
        for (kind, subtype) in [("system", "other"), ("other", "init"), ("other", "other")] {
            let seen = run(entry(), vec![init(kind, subtype)]);
            assert!(lock(&seen.seen).announced.is_none(), "{kind} {subtype}");
        }
        // an open session is held against nothing
        let open = Spec { habitat: Some(Profile::Open), ..entry() };
        let seen = run(open, vec![init("system", "init")]);
        assert!(lock(&seen.seen).outside.is_empty() && lock(&seen.seen).announced.is_some());
    }

    #[test]
    fn a_permission_is_allowed_once_for_an_allowed_tool_and_cancelled_for_any_other() {
        let ask = |tool: &str, options: Value| json!({ "jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": { "toolCall": { "name": tool }, "options": options } }).to_string();
        let once = || json!([{ "kind": "allow_always", "optionId": "a" }, { "kind": "allow_once", "optionId": "o" }]);
        let run = |spec: Spec, line: String| {
            let (shared, mut child) = stand_in(spec);
            read(&shared, line.as_bytes());
            let _ = child.kill();
            let seen = lock(&shared.seen);
            seen.permissions[0].clone()
        };
        let entry = || Spec { tools: vec!["Read".into()], ..Default::default() };
        let allowed = run(entry(), ask("Read", once()));
        assert_eq!(allowed["answered"], "allow_once");
        assert!(allowed.get("why").is_none());
        let refused = run(entry(), ask("Bash", once()));
        assert_eq!((refused["answered"].clone(), refused["why"].clone()), (json!("cancelled"), json!("not a tool this body's entry allows")));
        // nothing to allow once: cancelled, though the tool is allowed
        let none = run(entry(), ask("Read", json!([{ "kind": "allow_always", "optionId": "a" }])));
        assert_eq!(none["answered"], "cancelled");
        assert!(none.get("why").is_none());
        // an open session is allowed every tool
        let open = Spec { habitat: Some(Profile::Open), ..entry() };
        assert_eq!(run(open, ask("Bash", once()))["answered"], "allow_once");
    }

    /// Order and faults: any sequence of harness updates, repeated or in any order, against a
    /// small reference model of what a session has seen.
    mod sequences {
        use super::*;
        use proptest::prelude::*;

        #[derive(Clone, Debug)]
        enum Op {
            Message(u8, String),
            Thought(u8, String),
            ToolCall(&'static str),
            ToolUpdate(&'static str),
            Usage(u64, u64),
            Ask(String),
            Announce(Vec<&'static str>),
        }

        fn status() -> impl Strategy<Value = &'static str> {
            prop_oneof![Just("pending"), Just("in_progress"), Just("completed"), Just("failed")]
        }

        fn op() -> impl Strategy<Value = Op> {
            let text = prop_oneof![".{0,8}", ".{3000,6000}", "[\"\\n]{1,200}"];
            prop_oneof![
                (0u8..3, text.clone()).prop_map(|(i, t)| Op::Message(i, t)),
                (0u8..3, text.clone()).prop_map(|(i, t)| Op::Thought(i, t)),
                status().prop_map(Op::ToolCall),
                status().prop_map(Op::ToolUpdate),
                (0u64..u64::MAX, 0u64..1_000_000).prop_map(|(u, z)| Op::Usage(u, z)),
                text.prop_map(Op::Ask),
                proptest::sample::subsequence(vec!["Bash", "Read", "Edit", "mcp__ekip__emit"], 0..4).prop_map(Op::Announce),
            ]
        }

        fn apply(seen: &mut Seen, op: &Op) {
            match op {
                Op::Message(i, t) => seen.update(&json!({"sessionUpdate":"agent_message_chunk","messageId":i,"content":{"type":"text","text":t}})),
                Op::Thought(i, t) => seen.update(&json!({"sessionUpdate":"agent_thought_chunk","messageId":i,"content":{"type":"text","text":t}})),
                Op::ToolCall(s) => seen.update(&json!({"sessionUpdate":"tool_call","title":"t","status":s})),
                Op::ToolUpdate(s) => seen.update(&json!({"sessionUpdate":"tool_call_update","status":s})),
                Op::Usage(u, z) => seen.update(&json!({"sessionUpdate":"usage_update","used":u,"size":z})),
                Op::Ask(t) => seen.asked(clip(json!({"tool": t}))),
                Op::Announce(tools) => seen.announce(&json!({"tools": tools}), &["Read".to_string()]),
            }
        }

        /// What the session should have counted, said as plainly as possible.
        #[derive(Default)]
        struct Model {
            tool_calls: u64,
            context_end: Option<u64>,
            context_sum: u64,
            turns: u64,
            between: bool,
            outside: Vec<&'static str>,
        }

        impl Model {
            fn step(&mut self, op: &Op) {
                let begins = |m: &mut Model| {
                    if m.between || m.turns == 0 {
                        m.turns += 1;
                        m.between = false;
                    }
                };
                match op {
                    Op::Message(..) | Op::Thought(..) => begins(self),
                    Op::ToolCall(s) => {
                        begins(self);
                        self.tool_calls += 1;
                        self.between = matches!(*s, "completed" | "failed");
                    }
                    Op::ToolUpdate(s) => self.between |= matches!(*s, "completed" | "failed"),
                    Op::Usage(u, _) => {
                        self.context_end = Some((*u).min(crate::event::MAX_SAFE));
                        self.context_sum = (self.context_sum.saturating_add(*u)).min(crate::event::MAX_SAFE);
                    }
                    Op::Ask(_) => {}
                    Op::Announce(tools) => {
                        for t in tools.iter().filter(|t| **t != "Read" && !t.starts_with("mcp__ekip__")) {
                            if !self.outside.contains(t) {
                                self.outside.push(t);
                            }
                        }
                    }
                }
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            #[test]
            fn a_session_matches_its_model_after_every_step(ops in proptest::collection::vec(op(), 0..60), twice in proptest::bool::ANY) {
                // with `twice`, every message is delivered again right after itself
                let ops: Vec<Op> = if twice { ops.iter().flat_map(|o| [o.clone(), o.clone()]).collect() } else { ops };
                let mut seen = Seen::default();
                let mut model = Model::default();
                for op in &ops {
                    apply(&mut seen, op);
                    model.step(op);
                    prop_assert_eq!(seen.tool_calls, model.tool_calls);
                    prop_assert_eq!(seen.turns, model.turns);
                    prop_assert_eq!(seen.usage.get("context_end").copied(), model.context_end);
                    prop_assert_eq!(seen.usage.get("context_sum").copied().unwrap_or(0), model.context_sum);
                    prop_assert_eq!(&seen.outside[..], &model.outside.iter().map(|t| t.to_string()).collect::<Vec<_>>()[..]);
                    prop_assert!(seen.bytes <= TRACE_MAX, "bytes {} over the limit", seen.bytes);
                    // what is reported stays inside what a record can hold, escapes included
                    let kept: usize = seen.updates.iter().chain(seen.permissions.iter()).map(|e| e.to_string().len()).sum();
                    prop_assert!(kept <= TRACE_MAX + 2 * TEXT_MAX, "serialized trace {} over {}", kept, TRACE_MAX);
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn stop_does_not_wait_for_the_two_second_exit_grace_on_a_child_ignoring_eof() {
        let dir = std::env::temp_dir().join(format!("ekip-acp-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let habitat = crate::body::Folder::new("stop-test", dir.clone()).unwrap();
        let digest = json!({
            "agent": "a".repeat(64),
            "journal": "b".repeat(64),
            "tainted": false,
            "why": [],
            "spaces": [],
            "seed": { "id": "c".repeat(64), "in": "b".repeat(64), "by": "d".repeat(64), "at": [0, 0], "origin": "person", "tainted": false, "tags": [], "refs": [], "body": "" },
            "pinned": [],
            "items": [],
            "data": [],
            "journal_tail": [],
            "left_out": 0,
            "mentions_left_out": 0,
            "cursor": ""
        })
        .to_string();
        // Close stdout immediately so drive() fails initialize, then wait for the driver to close
        // stdin, mark that we are in the post-drive 2s exit wait, and stay alive ignoring EOF.
        let spec = Spec {
            acp: vec!["/bin/sh".into(), "-c".into(), "exec 1>&-; /bin/cat >/dev/null; : > stdin-closed; /bin/sleep 10".into()],
            ..Spec::default()
        };
        let extra = BTreeMap::new();
        let opening = Opening { agent: "a", wake: "w", digest: &digest, mcp_url: "http://127.0.0.1:1/mcp", token: "tok", env: &extra, untaken: &[] };
        let mut running = AcpBody::new(&spec).open(&opening, &habitat).unwrap();
        let marker = dir.join("stdin-closed");
        let waited = Instant::now();
        while !marker.exists() {
            assert!(waited.elapsed() < Duration::from_secs(5), "child never saw stdin close");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Let the driver thread enter its 2s wait loop.
        std::thread::sleep(Duration::from_millis(50));
        let stopping = Instant::now();
        running.stop();
        let elapsed = stopping.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(elapsed < Duration::from_millis(500), "stop() blocked for {elapsed:?} waiting on the post-drive child lock");
    }
}
