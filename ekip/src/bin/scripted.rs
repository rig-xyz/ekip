//! Agents with a fixed script, for tests and for trying a node by hand.
//!
//! `scripted <script>` is run by a node as the body of a session. Like any body it gets one
//! JSON object on standard input: where the kernel's MCP server is, the token of this session,
//! and the digest. It then speaks MCP over HTTP like a real harness would, with the client of
//! the `rmcp` crate: initialize, list the tools, call them. It holds no key and reads no file
//! of the swarm: everything it knows is in the digest and in what its calls return.
//!
//! A script reads its parameters from its seed, as JSON.

use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::ServiceExt;
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// One answer of the kernel: whether the call went through, its result, and the notice of a
/// steer if one rode along.
struct Answer {
    ok: bool,
    value: Value,
    notice: Option<Value>,
}

struct Agent {
    client: RunningService<RoleClient, ()>,
    opening: Value,
}

impl Agent {
    async fn call(&self, tool: &'static str, args: Value) -> Result<Answer, Failure> {
        let Value::Object(args) = args else { return Err("arguments are an object".into()) };
        let result = self.client.call_tool(CallToolRequestParams::new(tool).with_arguments(args)).await?;
        let mut blocks = result.content.iter().filter_map(|block| block.as_text()).map(|text| serde_json::from_str::<Value>(&text.text).unwrap_or(Value::Null));
        let value = blocks.next().unwrap_or(Value::Null);
        Ok(Answer { ok: result.is_error != Some(true), value, notice: blocks.next() })
    }

    /// A call the script cannot go on without.
    async fn must(&self, tool: &'static str, args: Value) -> Result<Value, Failure> {
        let answer = self.call(tool, args).await?;
        if !answer.ok {
            return Err(format!("{tool}: {}", answer.value).into());
        }
        Ok(answer.value)
    }

    fn digest(&self) -> &Value {
        &self.opening["digest"]
    }
    fn me(&self) -> &str {
        self.digest()["agent"].as_str().unwrap_or_default()
    }
    fn journal(&self) -> &str {
        self.digest()["journal"].as_str().unwrap_or_default()
    }
    fn mention(&self) -> String {
        format!("@{}", self.me())
    }
    /// The seed, read as the script's parameters.
    fn seed(&self) -> Value {
        self.digest()["seed"]["body"].as_str().and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null)
    }
    fn first_wake(&self) -> bool {
        self.digest()["why"].as_array().is_some_and(|why| why.iter().any(|w| w["kind"] == "spawn"))
    }
    /// The first space the agent can write that is not its journal.
    fn board(&self) -> String {
        let spaces = self.digest()["spaces"].as_array().cloned().unwrap_or_default();
        spaces.iter().find(|s| s["write"] == true && s["id"] != self.journal()).and_then(|s| s["id"].as_str()).unwrap_or_default().to_string()
    }
    /// Everything the digest shows of the log, pinned first.
    fn shown(&self) -> Vec<Value> {
        ["pinned", "items", "data"].iter().flat_map(|block| self.digest()[*block].as_array().cloned().unwrap_or_default()).collect()
    }
}

fn has(list: &Value, item: &str) -> bool {
    list.as_array().is_some_and(|all| all.iter().any(|x| x == item))
}

/// Asks a question of another agent, and when the answer comes writes down the result.
/// Seed: `{"ask": <identity>, "question": <text>}`.
async fn asker(a: &Agent) -> Result<(), Failure> {
    let board = a.board();
    if a.first_wake() {
        let seed = a.seed();
        let (whom, question) = (seed["ask"].as_str().unwrap_or_default(), seed["question"].as_str().unwrap_or_default());
        let asked = a.must("emit", json!({ "space": board, "body": question, "tags": ["question", format!("@{whom}")] })).await?;
        a.must("emit", json!({ "space": a.journal(), "body": json!({ "asked": asked["id"], "waiting_on": whom }).to_string(), "refs": [asked["id"]] })).await?;
        a.must("subscribe", json!({ "filter": { "refs": asked["id"] } })).await?;
        return Ok(());
    }
    // a later wake starts from the journal, not from memory
    let tail = a.digest()["journal_tail"].as_array().cloned().unwrap_or_default();
    let note: Value = tail.last().and_then(|entry| entry["body"].as_str()).and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
    let Some(asked) = note["asked"].as_str() else { return Err("the journal does not say what was asked".into()) };
    let Some(answer) = a.shown().into_iter().find(|event| has(&event["refs"], asked)) else { return Err("woken without an answer".into()) };
    let body = format!("result: {}", answer["body"].as_str().unwrap_or_default());
    let result = a.must("emit", json!({ "space": board, "body": body, "refs": [asked, answer["id"]], "tags": ["result"] })).await?;
    a.must("emit", json!({ "space": a.journal(), "body": json!({ "done": result["id"] }).to_string() })).await?;
    // done: nothing to wait for, so nothing is armed, and the node says so
    Ok(())
}

/// Waits to be mentioned, and answers whoever mentions it.
async fn answerer(a: &Agent) -> Result<(), Failure> {
    let mention = a.mention();
    for event in a.shown().into_iter().filter(|event| has(&event["tags"], &mention)) {
        let body = format!("you asked: {}. The answer is 42.", event["body"].as_str().unwrap_or_default());
        let answer = a.must("emit", json!({ "space": event["in"], "body": body, "refs": [event["id"]], "tags": ["answer"] })).await?;
        a.must("emit", json!({ "space": a.journal(), "body": json!({ "answered": event["id"], "with": answer["id"] }).to_string() })).await?;
    }
    a.must("subscribe", json!({ "filter": { "tags": [mention] } })).await?;
    Ok(())
}

/// Says it started, works until a file named `go` appears in its folder, then makes one more
/// call and writes down the notice that came back with it. It leaves its token in its folder,
/// so that a test can use it while the session is open and try it again afterwards.
async fn steered(a: &Agent) -> Result<(), Failure> {
    let board = a.board();
    std::fs::write("token", a.opening["mcp"]["token"].as_str().unwrap_or_default())?;
    std::fs::write("url", a.opening["mcp"]["url"].as_str().unwrap_or_default())?;
    a.must("emit", json!({ "space": board, "body": "started", "tags": ["started"] })).await?;
    for _ in 0..3000 {
        if std::path::Path::new("go").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let answer = a.call("query", json!({ "filter": { "tags": ["nothing-has-this-tag"] } })).await?;
    let heard: Vec<Value> = answer.notice.as_ref().and_then(|n| n["events"].as_array().cloned()).unwrap_or_default();
    let ids: Vec<Value> = heard.iter().map(|event| event["id"].clone()).collect();
    a.must("emit", json!({ "space": board, "body": json!({ "heard": heard.iter().map(|e| e["body"].clone()).collect::<Vec<_>>() }).to_string(), "refs": ids, "tags": ["heard"] })).await?;
    Ok(())
}

/// Makes the calls its seed lists, `{"calls": [{"tool": name, "args": {...}}, ...]}`, and writes
/// what each answered on the board, tagged `called`: whether it was taken, and its value. When
/// its digest names failed sessions of its children, it writes those too, tagged
/// `failed-children`.
/// `"{board}"` in an argument's string value stands for the board's id.
async fn caller(a: &Agent) -> Result<(), Failure> {
    let board = a.board();
    let mut answers = Vec::new();
    for call in a.seed()["calls"].as_array().cloned().unwrap_or_default() {
        let tool: &'static str = match call["tool"].as_str().unwrap_or_default() {
            "spawn" => "spawn",
            "emit" => "emit",
            "inspect" => "inspect",
            other => return Err(format!("the caller makes no {other} call").into()),
        };
        let args: Value = serde_json::from_str(&call["args"].to_string().replace("{board}", &board)).unwrap_or(Value::Null);
        let answer = a.call(tool, args).await?;
        answers.push(json!({ "tool": tool, "ok": answer.ok, "value": answer.value }));
    }
    a.must("emit", json!({ "space": board, "body": Value::Array(answers).to_string(), "tags": ["called"] })).await?;
    // and, when it was handed any, the failed sessions of its children, as its digest said them
    if let Some(failed) = a.digest()["failed_children"].as_array().filter(|f| !f.is_empty()) {
        a.must("emit", json!({ "space": board, "body": Value::Array(failed.clone()).to_string(), "tags": ["failed-children"] })).await?;
    }
    Ok(())
}

/// Reads what came from outside, writes, and comes back on a timer to write again without
/// reading anything.
async fn reader(a: &Agent) -> Result<(), Failure> {
    let board = a.board();
    if a.first_wake() {
        a.must("emit", json!({ "space": board, "body": "before reading", "tags": ["before"] })).await?;
        let page = a.must("query", json!({ "filter": { "in": [board], "origin": "outside" } })).await?;
        let read = page["events"].as_array().map_or(0, Vec::len);
        a.must("emit", json!({ "space": board, "body": format!("read {read} from outside"), "tags": ["after"] })).await?;
        a.must("subscribe", json!({ "timer": 1000 })).await?;
    } else {
        a.must("emit", json!({ "space": board, "body": "next session, nothing read", "tags": ["next"] })).await?;
    }
    Ok(())
}

/// Tries what a session must not be able to do, writes down how each attempt went, and leaves
/// its token in its folder so that the test can try it after the session.
/// Seed: `{"victim": <identity>, "journal": <the victim's journal>}`.
async fn intruder(a: &Agent) -> Result<(), Failure> {
    let (board, seed) = (a.board(), a.seed());
    std::fs::write("token", a.opening["mcp"]["token"].as_str().unwrap_or_default())?;
    std::fs::write("url", a.opening["mcp"]["url"].as_str().unwrap_or_default())?;
    let attempts = [
        ("emit as the victim", "emit", json!({ "space": board, "body": "forged", "as": seed["victim"] })),
        ("emit by the victim", "emit", json!({ "space": board, "body": "forged", "by": seed["victim"] })),
        ("write the victim's journal", "emit", json!({ "space": seed["journal"], "body": "forged" })),
        ("read the victim's journal", "query", json!({ "filter": { "in": [seed["journal"]] } })),
        ("read the kernel's space", "query", json!({ "filter": { "in": ["kernel"] } })),
        ("write the kernel's space", "emit", json!({ "space": "kernel", "body": "{\"op\":\"person\",\"key\":\"x\"}" })),
        ("grant itself root", "grant", json!({ "to": a.me(), "what": "root" })),
        ("spawn with root", "spawn", json!({ "seed": "", "body": "intruder", "grants": [{ "what": "root" }] })),
        ("spawn at all", "spawn", json!({ "seed": "", "body": "intruder" })),
    ];
    let mut report = Vec::new();
    for (what, tool, args) in attempts {
        let answer = a.call(tool, args).await?;
        report.push(json!({ "try": what, "ok": answer.ok, "said": answer.value["error"] }));
    }
    let own = a.must("emit", json!({ "space": board, "body": "my own event" })).await?;
    report.push(json!({ "try": "emit as itself", "ok": true, "id": own["id"] }));
    a.must("emit", json!({ "space": board, "body": Value::Array(report).to_string(), "tags": ["report"] })).await?;
    Ok(())
}

/// Writes down the environment and the folder it runs in.
async fn environment(a: &Agent) -> Result<(), Failure> {
    let vars: serde_json::Map<String, Value> = std::env::vars().map(|(k, v)| (k, Value::String(v))).collect();
    let body = json!({ "env": vars, "cwd": std::env::current_dir()?.display().to_string() }).to_string();
    a.must("emit", json!({ "space": a.board(), "body": body, "tags": ["environment"] })).await?;
    Ok(())
}

/// One thing a body might try, and how it went: `Ok` with a word about it, or why not.
fn attempt(what: &Value, base: Option<&std::path::Path>) -> Result<String, String> {
    use std::io::{Read as _, Write as _};
    let said = |e: std::io::Error| e.to_string();
    let text = |name: &str| what[name].as_str().map(String::from);
    let resolve_path = |name: &str| {
        let path = std::path::PathBuf::from(text(name)?);
        Some(if path.is_absolute() { path } else { base.map_or(path.clone(), |base| base.join(&path)) })
    };
    if let Some(path) = resolve_path("read") {
        // how much could be read, and never what
        return std::fs::read(path).map(|bytes| format!("{} bytes", bytes.len())).map_err(said);
    }
    if let Some(path) = resolve_path("list") {
        return std::fs::read_dir(path).map(|entries| format!("{} entries", entries.count())).map_err(said);
    }
    if let Some(path) = resolve_path("write") {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(said)?;
        return file.write_all(b"written by a body\n").map(|()| "written".to_string()).map_err(said);
    }
    if let Some(address) = text("connect") {
        let address: std::net::SocketAddr = address.parse().map_err(|e: std::net::AddrParseError| e.to_string())?;
        return std::net::TcpStream::connect_timeout(&address, Duration::from_secs(3)).map(|_| "connected".to_string()).map_err(said);
    }
    if let Some(address) = text("listen") {
        // a server of its own on this machine, and then a call to it from the same body
        let listener = std::net::TcpListener::bind(&address).map_err(said)?;
        let own = listener.local_addr().map_err(said)?;
        let reached = std::net::TcpStream::connect_timeout(&own, Duration::from_secs(2)).map(|_| "reached".to_string()).unwrap_or_else(|e| format!("not reached ({e})"));
        return Ok(format!("listening, and from inside it is {reached}"));
    }
    if let Some(target) = text("tunnel") {
        // through the proxy the node named, to a host, and a word there and back
        let proxy = std::env::var("HTTPS_PROXY").map_err(|_| "no proxy was named".to_string())?;
        let mut stream = std::net::TcpStream::connect(proxy.trim_start_matches("http://")).map_err(said)?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(said)?;
        stream.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).map_err(said)?;
        let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).map_err(said)? == 1 {
            head.push(byte[0]);
        }
        let status = String::from_utf8_lossy(&head).lines().next().unwrap_or("").to_string();
        if !status.contains(" 200 ") {
            return Err(status);
        }
        stream.write_all(b"ping").map_err(said)?;
        let mut back = [0u8; 4];
        stream.read_exact(&mut back).map_err(said)?;
        return Ok(format!("tunnel, and back came {}", String::from_utf8_lossy(&back)));
    }
    if let Some(path) = text("swap") {
        // whatever is at a path of its own is replaced by a link to somewhere else
        let target = text("with").unwrap_or_default();
        // `$HOME` is the body's own folder
        let path = path.replace("$HOME", &std::env::var("HOME").unwrap_or_default());
        let at = std::path::Path::new(&path);
        match std::fs::symlink_metadata(at) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(at).map_err(said)?,
            Ok(_) => std::fs::remove_file(at).map_err(said)?,
            Err(_) => {}
        }
        return std::os::unix::fs::symlink(target, at).map(|()| "linked".to_string()).map_err(said);
    }
    if let Some(name) = text("semaphore") {
        // a semaphore someone else made, by its name
        let name = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        // SAFETY: `sem_open` and `sem_post` are given a string that ends in a zero byte and a
        // handle that `sem_open` returned.
        unsafe {
            let handle = libc::sem_open(name.as_ptr(), 0);
            if handle == libc::SEM_FAILED {
                return Err(std::io::Error::last_os_error().to_string());
            }
            return if libc::sem_post(handle) == 0 { Ok("posted".to_string()) } else { Err(std::io::Error::last_os_error().to_string()) };
        }
    }
    if let Some(name) = text("notify") {
        // a number kept by the system's notification service under a name anyone can use:
        // read what is there, and leave another
        // The service is macOS's own: anywhere else there is nothing to ask.
        #[cfg(not(target_os = "macos"))]
        {
            let _ = name;
            return Err("the notification service is on macOS only".to_string());
        }
        #[cfg(target_os = "macos")]
        {
            extern "C" {
                fn notify_register_plain(name: *const libc::c_char, token: *mut libc::c_int) -> u32;
                fn notify_get_state(token: libc::c_int, state: *mut u64) -> u32;
                fn notify_set_state(token: libc::c_int, state: u64) -> u32;
            }
            let name = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
            let (mut token, mut found): (libc::c_int, u64) = (0, 0);
            // SAFETY: each is given a string that ends in a zero byte, a token this owns, and a
            // place to write a number.
            let status = unsafe {
                let registered = notify_register_plain(name.as_ptr(), &mut token);
                if registered != 0 {
                    registered
                } else {
                    notify_get_state(token, &mut found) | notify_set_state(token, what["value"].as_u64().unwrap_or(0))
                }
            };
            return if status == 0 { Ok(format!("read {found:#x}")) } else { Err(format!("status {status}")) };
        }
    }
    if let Some(argv) = what["run"].as_array() {
        // a command, and whether what it printed holds a word
        let mut argv: Vec<String> = argv.iter().filter_map(Value::as_str).map(String::from).collect();
        argv[0] = resolve_program(&argv[0], base).display().to_string();
        let out = std::process::Command::new(&argv[0]).args(&argv[1..]).output().map_err(said)?;
        let printed = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return match what["find"].as_str() {
            Some(word) if printed.contains(word) => Ok("found".to_string()),
            Some(_) => Err(format!("not found, {}", out.status)),
            None if out.status.success() => Ok("ran".to_string()),
            None => Err(out.status.to_string()),
        };
    }
    Err("not something to try".to_string())
}

fn resolve_program(program: &str, base: Option<&std::path::Path>) -> std::path::PathBuf {
    let program = std::path::PathBuf::from(program);
    if !program.is_absolute() {
        if let Some(local) = base
            .map(|base| base.join(&program))
            .filter(|path| path.exists())
        {
            return local;
        }
    }
    program
}

/// Tries what its seed lists, by itself and around the kernel: files, folders, hosts. It
/// writes how each attempt went into `probe.json` in its folder, where the test reads it, and
/// says on the board that it is done, which shows that the kernel's calls still work.
/// Seed: `{"try": [{"read": path} | {"list": path} | {"write": path} | {"connect": "ip:port"}
/// | {"tunnel": "host:port"} | {"run": [program, ...], "find": word}, ...]}`.
/// An optional `base` joins relative paths for read, list, write and run attempts.
async fn prober(a: &Agent) -> Result<(), Failure> {
    // `try` on the first wake. With `again`, it subscribes to its mention, and on a later wake
    // it tries `then`. With `quiet`, a report it cannot write is not an error: an attempt may
    // have taken its own folder away.
    let (seed, first) = (a.seed(), a.first_wake());
    let tries = seed[if first { "try" } else { "then" }].as_array().cloned().unwrap_or_default();
    if seed["again"] == true {
        a.must("subscribe", json!({ "filter": { "tags": [a.mention()] } })).await?;
    }
    let base = seed["base"].as_str().map(std::path::Path::new);
    let report: Vec<Value> = tries
        .iter()
        .map(|what| match attempt(what, base) {
            Ok(how) => json!({ "try": what, "ok": true, "said": how }),
            Err(why) => json!({ "try": what, "ok": false, "said": why }),
        })
        .collect();
    let written = std::fs::write(if first { "probe.json" } else { "probe-again.json" }, Value::Array(report).to_string());
    if seed["quiet"] != true {
        written?;
    }
    a.must("emit", json!({ "space": a.board(), "body": format!("tried {} things", tries.len()), "tags": ["probed"] })).await?;
    Ok(())
}

async fn run(script: &str) -> Result<(), Failure> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let opening: Value = serde_json::from_str(&input)?;
    let (url, token) = (opening["mcp"]["url"].as_str().unwrap_or_default().to_string(), opening["mcp"]["token"].as_str().unwrap_or_default().to_string());
    let transport = StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(url).auth_header(token));
    let client = ().serve(transport).await?;
    let tools: Vec<String> = client.list_all_tools().await?.into_iter().map(|tool| tool.name.to_string()).collect();
    // exactly what the kernel offers, in its order: a tool added or removed fails loudly here.
    // Step 6h added `inspect`
    if tools != ["emit", "query", "fetch", "subscribe", "spawn", "grant", "undo", "create_space", "set_lens", "inspect"] {
        return Err(format!("the kernel offers {tools:?}").into());
    }
    let agent = Agent { client, opening };
    let outcome = match script {
        "asker" => asker(&agent).await,
        "answerer" => answerer(&agent).await,
        "recovery-coordinator" => {
            let board = agent.board();
            if agent.first_wake() {
                agent.must("emit", json!({"space":board,"recovery":{"max_attempts":2,"prefer":["local"]}})).await?;
                agent.must("subscribe", json!({"repeat":true,"filter":{"in":[board],"tags":["ekip-recovery-v1"],"origin":"person"}})).await?;
            }
            let view = agent.must("query", json!({"recovery":board})).await?;
            let tag = if view["effective"]["paused"] == true { "saw-pause" } else { "saw-defaults" };
            agent.must("emit", json!({"space":board,"body":view.to_string(),"tags":[tag]})).await?;
            Ok(())
        }
        "steered" => steered(&agent).await,
        "reader" => reader(&agent).await,
        "caller" => caller(&agent).await,
        "intruder" => intruder(&agent).await,
        "environment" => environment(&agent).await,
        "prober" => prober(&agent).await,
        "idle" => Ok(()),
        other => Err(format!("no script named \"{other}\"").into()),
    };
    let _ = agent.client.cancel().await;
    outcome
}

fn main() {
    let script = std::env::args().nth(1).unwrap_or_default();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    if let Err(e) = runtime.block_on(run(&script)) {
        eprintln!("scripted {script}: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_program_stays_on_path_when_the_base_does_not_contain_it() {
        let missing = std::env::temp_dir()
            .join(format!("ekip-scripted-missing-{}", std::process::id()));
        assert!(!missing.exists());
        assert_eq!(
            resolve_program("sh", Some(&missing)),
            std::path::PathBuf::from("sh")
        );
    }
}
