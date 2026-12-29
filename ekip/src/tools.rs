//! The calls as tools: the blueprint's six and `set_lens`. Their names, what a model is told about them, the shape of their
//! arguments, and the step from a tool call to a call on a session.
//!
//! Nothing here knows about HTTP or MCP. No tool takes an identity: who is calling is decided
//! before this code runs, by the token of the session, and an argument such as `as` or `by` is
//! an error like any other unknown argument.

use crate::agent::{Give, Narrow};
use crate::event::{hex, Verdict};
use crate::kernel::{Content, Cursor, Filter, Item, Session, What};
use crate::lens::Lens;
use crate::{bad, Refusal, Result};
use serde::Deserialize;
use serde_json::{json, Value};

pub struct Spec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

fn filter_schema() -> Value {
    json!({
        "type": "object",
        "description": "Every member that is set must match. Empty: everything you can read.",
        "properties": {
            "in": { "type": "array", "items": { "type": "string" }, "description": "Space ids: any of them." },
            "by": { "type": "array", "items": { "type": "string" }, "description": "Writer identities: any of them." },
            "tags": { "type": "array", "items": { "type": "string" }, "description": "All of these tags. A mention of someone is the tag @ followed by their identity." },
            "refs": { "type": "string", "description": "Events that refer to this id." },
            "origin": { "type": "string", "enum": ["person", "admitted", "internal", "outside"] },
            "tainted": { "type": "boolean", "description": "false leaves out everything from outside or built on it." }
        },
        "additionalProperties": false
    })
}

fn lens_properties() -> Value {
    json!({
        "filters": { "type": "array", "items": filter_schema(), "description": "An event is selected when any of these matches it. Default: one filter that sets nothing." },
        "rank": { "type": "array", "items": { "type": "string", "enum": ["mentions", "recency"] } },
        "limit": { "type": "integer", "description": "Bytes the selected events may take together." },
        "journal": { "type": "integer", "description": "How many of the last journal entries are shown." }
    })
}

/// The tools: the six of the blueprint's table, in its order, then `set_lens`.
pub fn specs() -> Vec<Spec> {
    let grant = json!({
        "type": "object",
        "properties": {
            "what": { "type": "string", "enum": ["read", "write", "spawn", "space", "root"] },
            "space": { "type": "string", "description": "The space id, for read and write." },
            "pass": { "type": "boolean", "description": "The receiver may pass it on in turn. Default false." },
            "bodies": { "type": "array", "items": { "type": "string" }, "description": "For spawn: the only bodies the receiver may create agents for. If your own grant is limited, this must be within it." },
            "scripts": { "type": "boolean", "description": "For spawn: the receiver may also make script bodies. Only if your own spawn grant says so." }
        },
        "required": ["what"],
        "additionalProperties": false
    });
    vec![
        Spec {
            name: "emit",
            description: crate::prompt::tool::EMIT,
            schema: json!({
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "The space id." },
                    "body": { "type": "string" },
                    "file": { "type": "string", "description": "In place of body: the path of a file inside your folder. The event carries the file's bytes, at most 4 MiB. Not a link, and not outside your folder." },
                    "refs": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "recovery_revision": {"type":"string","description":"When editing coordinator defaults, use the revision returned by query recovery to avoid overwriting newer decisions."},
                    "recovery": {
                        "type": "object", "additionalProperties": false,
                        "description": "Replace your own recovery defaults in a plain space. Use space, recovery and optionally recovery_revision. An empty object clears your settings. Person overrides take precedence.",
                        "properties": {
                            "paused": {"type":"boolean"},
                            "prefer": {"type":"array","items":{"type":"string"}},
                            "max_attempts": {"type":"integer","minimum":1},
                            "cooldown_ms": {"type":"integer","minimum":0},
                            "target_parallelism": {"type":"integer","minimum":1}
                        }
                    },
                    "assignment": {
                        "description": "Optional persistent assignment in a plain space. Use only space and body with this. On handoff supply both the prior assignment id and failed wake.",
                        "type": "object", "additionalProperties": false, "required": ["task","worker"],
                        "properties": {
                            "task": {"type":"string"}, "worker": {"type":"string"},
                            "previous": {"type":"string"}, "failed_wake": {"type":"string"},
                            "strategy_revision": {"type":"string","description":"Revision from query recovery. Reject a new decision if steering changed."}
                        }
                    },
                    "weight": { "type": "integer" }
                },
                "required": ["space"],
                "additionalProperties": false
            }),
        },
        Spec {
            name: "query",
            description: crate::prompt::tool::QUERY,
            schema: json!({
                "type": "object",
                "properties": {
                    "recovery": {"type":"string","description":"Give only the coordination space name or id to read swarm defaults, human overrides, effective strategy and revision."},
                    "filter": filter_schema(),
                    "cursor": { "type": "string", "description": "The cursor a previous query with the same filter returned. Empty: from the beginning." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Default 50." },
                    "undone": { "type": "boolean", "description": "true also returns events a person has undone, each marked. Default false: they are left out." }
                },
                "additionalProperties": false
            }),
        },
        Spec {
            name: "fetch",
            description: crate::prompt::tool::FETCH,
            schema: json!({
                "type": "object",
                "properties": {
                    "hash": { "type": "string" },
                    "file": { "type": "string", "description": "A path inside your folder to write the item to, replacing what is there: of an event, its body. The answer then names the file and its size, and holds nothing of the item." }
                },
                "required": ["hash"],
                "additionalProperties": false
            }),
        },
        Spec {
            name: "subscribe",
            description: crate::prompt::tool::SUBSCRIBE,
            schema: json!({
                "type": "object",
                "properties": {
                    "filter": filter_schema(),
                    "timer": { "type": "integer", "minimum": 0, "description": "Milliseconds from now. With no filter: wake then, and on nothing else." },
                    "cursor": { "type": "string", "description": "Match only events past this cursor: the one a query returned." },
                    "repeat": { "type": "boolean", "description": "true: no wake spends this subscription. Its filter goes on matching and its timer fires again after each wake, until it is stopped. Takes no cursor." },
                    "count": { "type": "integer", "minimum": 1, "maximum": 256, "description": "With a filter: wake once this many different events have matched it, not at the first. With a timer as well, whichever comes first. Not with repeat." },
                    "stop": { "type": "string", "description": "The id of one of your subscriptions to stop, a repeating one most often. Alone." }
                },
                "additionalProperties": false
            }),
        },
        Spec {
            name: "spawn",
            description: crate::prompt::tool::SPAWN,
            schema: json!({
                "type": "object",
                "properties": {
                    "seed": { "type": "string", "description": "What it should know and do, at most 4096 bytes." },
                    "body": { "type": "string", "description": "The name of a body configured on this node. Or, in its place, a script and its interpreter." },
                    "script": { "type": "string", "description": "In place of a body: the hash of a stored item you can fetch, a script run each session by the interpreter named, sealed, with no model and no network, reaching only the kernel. Needs a spawn grant that says scripts." },
                    "interpreter": { "type": "string", "description": "With a script: the name of an interpreter this node declares, such as python." },
                    "label": { "type": "string", "pattern": "^[a-z0-9-]{1,32}$", "description": "A short name for people and other agents to read it by, such as the task it has: lowercase letters, digits and -, at most 32. Not an identity: mention it by its identity." },
                    "model": { "type": "string", "description": "Optional model override for this agent (e.g. opus, sonnet, gpt-6-luna), keeping the body's sandbox and proxy." },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "max"], "description": "Optional reasoning effort override for this agent." },
                    "sealed": { "type": "boolean", "description": "true: it runs sealed, with only what its body lists, and so does every agent it spawns. Only for a body that runs sealed on this node. For an agent that reads outside text: it cannot itself act on what that text says, but what it writes back still carries the text's words to whoever reads it." },
                    "writes": { "type": "boolean", "description": "false: no branch or worktree of its own; it works in the project folder and should only read there, as a reviewer does. Only narrows: true is for a body already marked as writing." },
                    "grants": { "type": "array", "items": grant.clone() },
                    "lens": {
                        "type": "object",
                        "description": "What it sees at a wake. Default: everything new in the spaces it reads.",
                        "properties": lens_properties(),
                        "additionalProperties": false
                    }
                },
                "required": ["seed"],
                "additionalProperties": false
            }),
        },
        Spec {
            name: "grant",
            description: crate::prompt::tool::GRANT,
            schema: {
                let mut schema = grant;
                schema["properties"]["to"] = json!({ "type": "string", "description": "The receiver's identity." });
                schema["required"] = json!(["to", "what"]);
                schema
            },
        },
        Spec {
            name: "undo",
            description: crate::prompt::tool::UNDO,
            schema: json!({
                "type": "object",
                "properties": { "agent": { "type": "string", "description": "The agent's journal/record id or its identity (public key), as spawn returned it." } },
                "required": ["agent"],
                "additionalProperties": false
            }),
        },
        Spec {
            name: "create_space",
            description: crate::prompt::tool::CREATE_SPACE,
            schema: json!({
                "type": "object",
                "properties": { "name": { "type": "string", "pattern": "^[a-z0-9-]{1,32}$", "description": "Lowercase letters, digits and -, at most 32." } },
                "required": ["name"],
                "additionalProperties": false
            }),
        },
        Spec {
            name: "set_lens",
            description: crate::prompt::tool::SET_LENS,
            schema: json!({ "type": "object", "properties": lens_properties(), "additionalProperties": false }),
        },
        Spec {
            name: "inspect",
            description: crate::prompt::tool::INSPECT,
            schema: json!({
                "type": "object",
                "properties": {
                    "scope": {
                        "type": "string",
                        "enum": ["all", "bodies", "harnesses", "agents", "holds", "schedules", "budget", "limits", "topology"],
                        "description": "Which slice of live swarm state to return. Default: all."
                    }
                },
                "additionalProperties": false
            }),
        },
    ]
}

/// Read-only inspection callback provided by the node.
pub type Inspector<'a> = &'a dyn Fn(Option<&str>) -> Value;

/// What a tool call needs to know of the node it runs on.
pub struct Host<'a> {
    /// Whether running agents may receive previews on tool replies.
    pub peer_notices: bool,
    /// Can this node run a body of this name? An agent nobody here can run is not created.
    pub has_body: &'a dyn Fn(&str) -> bool,
    /// How many agents may exist before a session's `spawn` is refused.
    pub max_agents: usize,
    /// The caller's own folder, as the node reaches into it: the bytes of a file there, at
    /// most so many, and a file written there. Whoever provides these follows no link and
    /// keeps what must not be carried out of what is read. `None`: the caller has no folder.
    pub files: Option<&'a dyn Files>,
    /// Step 6h: read-only, kernel-observed swarm inspection (bodies, harnesses, agents, holds, schedules, budget).
    pub inspect: Option<Inspector<'a>>,
    /// Can this system seal a session? A script body runs sealed only, so without it none is made.
    pub seals: bool,
    /// Open by default, slice 3: what the node says of its bodies and of the caller, for
    /// `sealed` and `writes` on `spawn`. `None`: the node says nothing, and neither is allowed.
    pub narrowing: Option<Narrowing<'a>>,
}

/// Open by default, slice 3: what a spawn that narrows needs to know of this node.
pub struct Narrowing<'a> {
    /// Does a body of this name run sealed on this node, by its entry or by the node's habitat?
    pub sealed: &'a dyn Fn(&str) -> bool,
    /// The bodies that do, for a refusal to name.
    pub sealed_bodies: Vec<String>,
    /// Does a script body run sealed here? It does, unless the node runs plain habitats.
    pub scripts_sealed: bool,
    /// Is this body's entry marked as writing?
    pub writes: &'a dyn Fn(&str) -> bool,
    /// The calling session runs sealed: what it spawns is sealed, whatever it asks.
    pub caller_sealed: bool,
}

/// Open by default, slice 3: why a sealed spawn of this body is refused, naming what would do.
fn no_sealed_body(body: &str, why: &str, sealed_bodies: &[String]) -> String {
    let instead = match sealed_bodies {
        [] => "No body runs sealed on this node: a person makes one with `ekip login <harness>`, then `ekip body <name> --sealed`.".to_string(),
        names => format!("The bodies that run sealed here: {}.", names.join(", ")),
    };
    format!("spawn: {why}, and the body \"{body}\" runs open on this node. {instead}")
}

/// A caller's folder, for `emit` from a file and `fetch` into one.
pub trait Files {
    fn read(&self, path: &str, max: usize) -> Result<Vec<u8>>;
    fn write(&self, path: &str, bytes: &[u8]) -> Result<()>;
}

/// The largest file an event carries when `emit` is given a file.
pub const FILE_MAX: usize = 4 << 20;

/// The largest page a tool call may ask of `query`.
pub const QUERY_MAX: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Emit {
    #[serde(default, deserialize_with = "crate::event::present")]
    recovery_revision: Option<String>,
    recovery: Option<crate::strategy::Strategy>,
    assignment: Option<crate::assignment::Assignment>,
    space: String,
    body: Option<String>,
    file: Option<String>,
    #[serde(default)]
    refs: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    weight: Option<i64>,
    verdict: Option<Verdict>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    #[serde(default)]
    filter: Filter,
    #[serde(default)]
    cursor: String,
    limit: Option<usize>,
    #[serde(default)]
    undone: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fetch {
    hash: String,
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscribe {
    filter: Option<Filter>,
    timer: Option<u64>,
    cursor: Option<String>,
    #[serde(default)]
    repeat: bool,
    stop: Option<String>,
    count: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Passed {
    what: What,
    space: Option<String>,
    #[serde(default)]
    pass: bool,
    bodies: Option<Vec<String>>,
    #[serde(default)]
    scripts: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    seed: String,
    body: Option<String>,
    /// Step 6d: in place of a body, the hash of a stored item, run by `interpreter`
    script: Option<String>,
    interpreter: Option<String>,
    label: Option<String>,
    /// Step 6h: optional per-agent model and reasoning effort overrides.
    model: Option<String>,
    effort: Option<String>,
    /// Open by default, slice 3: run it sealed; only ever narrows
    sealed: Option<bool>,
    /// Open by default, slice 3: `false`: no worktree, even on a body marked as writing
    writes: Option<bool>,
    #[serde(default)]
    grants: Vec<Passed>,
    lens: Option<Lens>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    to: String,
    what: What,
    space: Option<String>,
    #[serde(default)]
    pass: bool,
    bodies: Option<Vec<String>>,
    #[serde(default)]
    scripts: bool,
}

fn args<T: serde::de::DeserializeOwned>(tool: &str, value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| crate::Error::Bad(format!("{tool}: {e}")))
}

/// Step 6c: every space an argument gives by its name, as its id (`Kernel::space_named`): `space`
/// (emit, grant), each grant's `space` (spawn), and each filter's `in` (query, subscribe,
/// set_lens, a spawn's lens).
fn named_spaces(session: &Session, tool: &str, value: &mut Value) -> Result<()> {
    let me = session.id();
    let k = session.k;
    let one = |v: &mut Value| -> Result<()> {
        if let Some(given) = v.as_str() {
            *v = Value::String(k.space_named(&me, given).map_err(|e| crate::Error::Bad(format!("{tool}: {}", e.to_string().trim_start_matches("refused: "))))?);
        }
        Ok(())
    };
    let filter = |f: &mut Value| -> Result<()> {
        if let Some(all) = f.get_mut("in").and_then(Value::as_array_mut) {
            for v in all {
                one(v)?;
            }
        }
        Ok(())
    };
    if let Some(v) = value.get_mut("space") {
        one(v)?;
    }
    if let Some(grants) = value.get_mut("grants").and_then(Value::as_array_mut) {
        for g in grants {
            if let Some(v) = g.get_mut("space") {
                one(v)?;
            }
        }
    }
    if let Some(f) = value.get_mut("filter") {
        filter(f)?;
    }
    let filters = |v: &mut Value| -> Result<()> {
        if let Some(all) = v.get_mut("filters").and_then(Value::as_array_mut) {
            for f in all {
                filter(f)?;
            }
        }
        Ok(())
    };
    if let Some(lens) = value.get_mut("lens") {
        filters(lens)?;
    }
    filters(value)?;
    Ok(())
}

/// Run one tool call as the session's caller.
pub fn run(session: &Session, host: &Host, tool: &str, value: Value) -> Result<Value> {
    let mut value = value;
    named_spaces(session, tool, &mut value)?;
    match tool {
        "emit" => {
            let a: Emit = args(tool, value)?;
            if let Some(strategy) = a.recovery {
                if a.assignment.is_some() || a.body.is_some() || a.file.is_some() || !a.tags.is_empty() || !a.refs.is_empty() || a.verdict.is_some() || a.weight.is_some() {
                    return bad("emit: recovery takes only space and optional recovery_revision");
                }
                return Ok(json!({"id":session.set_recovery_at(&a.space, &strategy, a.recovery_revision.as_deref())?.id}));
            }
            if a.recovery_revision.is_some() {
                return bad("emit: recovery_revision requires recovery");
            }
            if a.tags.iter().any(|t| t == crate::strategy::MARK) {
                return bad("emit: use recovery to set a strategy");
            }
            if let Some(assignment) = a.assignment {
                if a.file.is_some() || !a.tags.is_empty() || !a.refs.is_empty() || a.verdict.is_some() || a.weight.is_some() {
                    return bad("emit: assignment takes only space and body");
                }
                let (Some(body),Some(inspect)) = (a.body,host.inspect) else {return bad("emit: assignment needs a body and a live node")};
                return Ok(json!({"id":session.assign(&a.space,body,assignment,inspect)?.id}));
            }
            if a.tags.iter().any(|t| t == crate::assignment::MARK) {
                return bad("emit: use assignment to create a worker assignment");
            }
            let (content, from_file) = match (a.body, a.file) {
                (Some(body), None) => (Content::Text(body), None),
                (None, Some(path)) => {
                    let Some(files) = host.files else { return bad("emit: this caller has no folder to take a file from") };
                    let bytes = files.read(&path, FILE_MAX)?;
                    let size = bytes.len();
                    // a file that is text is a body like any other; one that is not is stored as bytes
                    (String::from_utf8(bytes).map(Content::Text).unwrap_or_else(|not_text| Content::Bytes(not_text.into_bytes())), Some(size))
                }
                _ => return bad("emit: give a body or a file, one of the two"),
            };
            // slice 3: a configure request that names a habitat, given as a body or as a file, is
            // refused before it is ever a hold (what it would leave open is checked again when
            // it is applied)
            let names = match &content {
                Content::Text(text) => crate::body::names_habitat(text.as_bytes()),
                Content::Bytes(bytes) => crate::body::names_habitat(bytes),
            };
            if names && a.tags.iter().any(|t| t == "do:configure") {
                return bad(format!("refused: {}", crate::body::CONFIGURE_NAMES_HABITAT));
            }
            let event = session.emit(&a.space, content, &a.refs, &a.tags, a.weight, a.verdict)?;
            let mut said = match from_file {
                Some(bytes) => json!({ "id": event.id, "bytes": bytes }),
                None => json!({ "id": event.id }),
            };
            // for each identity the event mentions, whether this event can wake it: the same
            // look the node takes to decide a wake, at this moment
            let mut seen = std::collections::BTreeSet::new();
            let mut mentions = Vec::new();
            for to in event.tags.iter().filter(|t| crate::lens::is_mention(t)).filter_map(|t| t.strip_prefix('@')) {
                if seen.insert(to) {
                    // the post is stored: a failed look must not read as a failed emit, which
                    // a writer would retry into a second post
                    mentions.push(session.k.mention_reach_with(&event, to, host.peer_notices).unwrap_or_else(|e| crate::agent::MentionReach {
                        to: to.to_string(),
                        wake: "unknown",
                        detail: None,
                        why: format!("the post is saved, but the kernel could not look: {e}"),
                    }));
                }
            }
            if !mentions.is_empty() {
                said["mentions"] = serde_json::to_value(mentions)?;
            }
            Ok(said)
        }
        "query" => {
            if let Some(space) = value.get("recovery").and_then(Value::as_str) {
                if value.as_object().is_none_or(|args| args.len() != 1) {
                    return bad("query: use recovery alone");
                }
                let space = session.k.space_named(&session.id(), space)?;
                return Ok(serde_json::to_value(session.recovery_strategy(&space, &session.id())?)?);
            }
            let a: Query = args(tool, value)?;
            let limit = a.limit.unwrap_or(50).clamp(1, QUERY_MAX);
            let (found, next) = match a.undone {
                true => session.query_all(&a.filter, &a.cursor.parse::<Cursor>()?, limit)?,
                false => session.query(&a.filter, &a.cursor.parse::<Cursor>()?, limit)?,
            };
            Ok(json!({ "events": found, "cursor": next.to_string() }))
        }
        "fetch" => {
            let a: Fetch = args(tool, value)?;
            if let Some(path) = a.file {
                let Some(files) = host.files else { return bad("fetch: this caller has no folder to write a file to") };
                // The item is fetched as it always is, with what that does to the session. Of
                // an event, the file gets the body: the bytes its writer handed over, whether
                // the event holds them or names them.
                let bytes = match session.fetch(&a.hash)? {
                    Item::Blob(bytes) => bytes,
                    Item::Event(found) => match found.event.body {
                        crate::Body::Text(text) => text.into_bytes(),
                        crate::Body::Blob(named) => match session.fetch(&named.blob)? {
                            Item::Blob(bytes) => bytes,
                            Item::Event(_) => return bad("fetch: the body of that event is not stored as bytes"),
                        },
                    },
                };
                files.write(&path, &bytes)?;
                return Ok(json!({ "file": path, "bytes": bytes.len() }));
            }
            Ok(match session.fetch(&a.hash)? {
                Item::Event(found) => json!({ "event": found }),
                Item::Blob(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => json!({ "blob": { "text": text } }),
                    Err(not_text) => json!({ "blob": { "hex": hex(not_text.as_bytes()) } }),
                },
            })
        }
        "subscribe" => {
            let a: Subscribe = args(tool, value)?;
            if let Some(of) = &a.stop {
                if a.filter.is_some() || a.timer.is_some() || a.cursor.is_some() || a.repeat || a.count.is_some() {
                    return bad("subscribe: stop names a subscription to stop, and nothing else");
                }
                return Ok(json!({ "id": session.unsubscribe(of)?.id, "stopped": of }));
            }
            if let Some(n) = a.count {
                if a.repeat {
                    return bad("subscribe: a count does not repeat: subscribe again after it fires");
                }
                let Some(filter) = a.filter else { return bad("subscribe: a count counts events that match a filter, and there is no filter") };
                let armed = match a.cursor.map(|c| c.parse::<Cursor>()).transpose()? {
                    Some(cursor) => session.subscribe_counted_from(&filter, a.timer, &cursor, n)?,
                    None => session.subscribe_counted(&filter, a.timer, n)?,
                };
                return Ok(json!({ "id": armed.id, "count": n }));
            }
            if a.repeat {
                if a.cursor.is_some() {
                    return bad("subscribe: a repeating subscription matches from each wake, and takes no cursor");
                }
                return Ok(json!({ "id": session.repeat(a.filter.as_ref(), a.timer)?.id, "repeat": true }));
            }
            let cursor = a.cursor.map(|c| c.parse::<Cursor>()).transpose()?;
            let armed = match (a.filter, a.timer, cursor) {
                (Some(filter), timer, Some(cursor)) => session.subscribe_from(&filter, timer, &cursor)?,
                (Some(filter), timer, None) => session.subscribe(&filter, timer)?,
                (None, Some(timer), None) => session.timer(timer)?,
                (None, _, Some(_)) => return bad("subscribe: a cursor says from where a filter matches, and there is no filter"),
                (None, None, None) => return bad("subscribe: name a filter, a timer, or both"),
            };
            Ok(json!({ "id": armed.id }))
        }
        "spawn" => {
            let a: Spawn = args(tool, value)?;
            // the node's own limit on active (pending, live, or armed) agents, whatever the grant allows
            if session.k.active_agent_count()? >= host.max_agents {
                return Err(Refusal::TooManyAgents.into());
            }
            let gives: Vec<Give> = a.grants.into_iter().map(|g| Give { what: g.what, space: g.space, pass: g.pass, bodies: g.bodies, scripts: g.scripts }).collect();
            // slice 3: sealed when asked, when the caller runs sealed, or when its own record
            // says sealed; writes only ever narrowed
            let narrowed = a.sealed.is_some() || a.writes.is_some();
            let me = session.who.id();
            let session_sealed = host.narrowing.as_ref().is_some_and(|n| n.caller_sealed) || session.k.is_sealed(&me)?;
            // and when the spawn grant it would use comes from an agent recorded sealed
            let grant_sealed = !session_sealed && session.k.spawn_seals(&me, a.body.as_deref().unwrap_or_default(), a.script.is_some())?;
            let caller_sealed = session_sealed || grant_sealed;
            let why = match (session_sealed, grant_sealed) {
                (true, _) => "this session runs sealed, and so does every agent it spawns",
                (_, true) => "the spawn grant this uses comes from an agent recorded sealed, and every agent it makes is sealed",
                _ => "sealed was asked",
            };
            if caller_sealed && a.sealed == Some(false) {
                return bad(format!("spawn: {why}: sealed cannot be false"));
            }
            let sealed = a.sealed == Some(true) || caller_sealed;
            if (narrowed || sealed) && host.narrowing.is_none() {
                return bad("spawn: this node cannot tell which of its bodies run sealed or write, so it takes neither sealed nor writes");
            }
            // the record says sealed when asked, or when the caller runs sealed in a swarm whose
            // format has the field; a swarm of format 2 cannot hold it, and its sealed sessions
            // still spawn as before, on sealed bodies only
            let recorded = a.sealed == Some(true) || (caller_sealed && session.k.format()? >= 3);
            let narrow = Narrow { sealed: recorded, writes: a.writes };
            let agent = match (a.body, a.script, a.interpreter) {
                (Some(body), None, None) => {
                    if !(host.has_body)(&body) {
                        return bad(format!("no body named \"{body}\" is configured on this node"));
                    }
                    if let Some(n) = &host.narrowing {
                        if sealed && !(n.sealed)(&body) {
                            return bad(no_sealed_body(&body, why, &n.sealed_bodies));
                        }
                        if a.writes == Some(true) && !(n.writes)(&body) {
                            return bad(format!("spawn: writes only narrows, and the body \"{body}\" is not marked as writing: a person marks it with `ekip body {body} --writes`"));
                        }
                    }
                    session.spawn_narrowed(None, a.label.as_deref(), &a.seed, &body, a.model.as_deref(), a.effort.as_deref(), narrow, &gives, a.lens.as_ref())?
                }
                (None, Some(script), Some(interpreter)) => {
                    if a.model.is_some() || a.effort.is_some() {
                        return bad("spawn: a script body has no model or effort");
                    }
                    if a.writes == Some(true) {
                        return bad("spawn: a script body never writes in the project");
                    }
                    if !host.seals {
                        return bad("spawn: scripts are off here: a script body runs sealed, and this system cannot seal one. Do its work yourself, or spawn a body");
                    }
                    if sealed && !host.narrowing.as_ref().is_some_and(|n| n.scripts_sealed) {
                        return bad(format!("spawn: {why}, and a script body does not run sealed on this node, whose habitats are plain"));
                    }
                    session.spawn_script_narrowed(None, a.label.as_deref(), &a.seed, &interpreter, &script, narrow, &gives, a.lens.as_ref())?
                }
                _ => return bad("spawn: give a body, or a script and its interpreter"),
            };
            let mut reply = json!({ "agent": agent.key, "journal": agent.id });
            // an agent and its spawner that share no space cannot reach each other: say so now,
            // while the spawner can still give it one
            let warnings = session.k.spawn_warnings(&agent)?;
            if !warnings.is_empty() {
                reply["warning"] = json!(warnings.join(" "));
            }
            Ok(reply)
        }
        "grant" => {
            let a: Grant = args(tool, value)?;
            let give = Give { what: a.what, space: a.space, pass: a.pass, bodies: a.bodies, scripts: a.scripts };
            let id = session.give_with(&a.to, &give)?.id;
            let mut reply = json!({ "id": id });
            if let Some(g) = session.k.waiting_grants()?.iter().find(|g| g.id == id) {
                reply["waiting"] = json!(crate::prompt::grant_waits(&g.how()));
            }
            Ok(reply)
        }
        "undo" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Undo {
                agent: String,
            }
            let a: Undo = args(tool, value)?;
            // Accept either the spawn record/journal id or the agent's identity (public key),
            // as `spawn` returns both (`{"agent": <key>, "journal": <id>}`). Ownership is still
            // enforced strictly by `Session::undo`.
            let target = session
                .k
                .agents()?
                .into_iter()
                .find(|ag| ag.key == a.agent)
                .map(|ag| ag.id)
                .unwrap_or(a.agent);
            Ok(json!({ "id": session.undo(&target)?.id }))
        }
        "create_space" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Make {
                name: String,
            }
            let a: Make = args(tool, value)?;
            Ok(json!({ "id": session.create_space(&a.name, crate::kernel::Rule::Open, None)? }))
        }
        "set_lens" => {
            let lens: Lens = args(tool, value)?;
            Ok(json!({ "id": session.set_lens(&lens)?.id }))
        }
        "inspect" => {
            let a: Inspect = args(tool, value)?;
            match host.inspect {
                Some(f) => Ok(f(a.scope.as_deref())),
                None => Ok(json!({})),
            }
        }
        other => bad(format!("no tool named \"{other}\"")),
    }
}
