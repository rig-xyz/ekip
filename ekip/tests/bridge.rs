//! Step 3a: a harness that takes MCP servers as programs to start, and none over HTTP, reaches
//! the kernel through the bridge. No model: the stand-in harness in its `stdio` mode, in a
//! sealed habitat, and the bridge itself driven by hand.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::acp::{BRIDGE_TOKEN, BRIDGE_URL};
use kernel::agent::How;
use kernel::body::{Habitat, Limits, Profile, Spec};
use kernel::node::Note;
use kernel::seal::{Policy, Sealed};
use kernel::Body;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const BRIDGE: &str = env!("CARGO_BIN_EXE_ekip-bridge");

/// The stand-in harness as one that takes no MCP server over HTTP, with the bridge in its entry.
fn stdio(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string(), "stdio".to_string()], bridge: Some(PathBuf::from(BRIDGE)), ..Spec::default() }
}

fn one(name: &str, spec: Spec) -> Bench {
    bench(name, Profile::Sealed, &BTreeMap::from([("fake".to_string(), spec)]))
}

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        Body::Text(text) => text.clone(),
        Body::Blob(_) => panic!("a blob"),
    }
}

/// The bridge as a child of the test: lines in, lines out.
struct Bridged {
    child: std::process::Child,
    to: std::process::ChildStdin,
    from: BufReader<std::process::ChildStdout>,
}

impl Bridged {
    fn start(mut command: Command) -> Bridged {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let (to, from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        Bridged { child, to, from }
    }
    fn plain(url: &str, token: &str) -> Bridged {
        let mut command = Command::new(BRIDGE);
        command.env_clear().env(BRIDGE_URL, url).env(BRIDGE_TOKEN, token);
        Bridged::start(command)
    }
    fn send(&mut self, line: &str) {
        writeln!(self.to, "{line}").unwrap();
        self.to.flush().unwrap();
    }
    fn ask(&mut self, message: Value) -> Value {
        self.send(&message.to_string());
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("the bridge wrote {line:?}: {e}"))
    }
    /// Close its input and take everything it still wrote, on both of its outputs.
    fn rest(mut self) -> (String, String, Option<i32>) {
        drop(self.to);
        let out = self.child.wait_with_output().unwrap();
        let mut left = String::new();
        std::io::Read::read_to_string(&mut self.from, &mut left).unwrap();
        (left, String::from_utf8_lossy(&out.stderr).to_string(), out.status.code())
    }
}

#[test]
fn a_harness_that_takes_no_server_over_http_is_given_the_bridge_and_works_as_any_other() {
    let b = one("bridge-worker", Spec { model: Some("small".to_string()), ..stdio("worker") });
    let agent = b.spawn("wren", "fake", "acknowledge whoever mentions you");
    b.run(1);
    let habitat = b.habitat(&agent);
    // what it was told at session/new: one server, the kernel's, as a program to start, with
    // the two variables the bridge reads and no address of its own
    let new: Value = serde_json::from_str(&std::fs::read_to_string(habitat.join("session-new.json")).unwrap()).unwrap();
    assert_eq!((new["servers"].clone(), new["name"].clone(), new["url"].clone()), (json!(1), json!("ekip"), Value::Null));
    assert_eq!(PathBuf::from(new["command"].as_str().unwrap()), PathBuf::from(BRIDGE));
    assert_eq!(new["variables"], json!([BRIDGE_URL, BRIDGE_TOKEN]));

    // through the bridge: the list of tools, a call as this agent, its journal and its subscription
    let ready = b.events("ready");
    assert_eq!(ready.len(), 1, "{:?}", b.notes());
    assert_eq!(ready[0].event.by, agent.key);
    let said: Value = serde_json::from_str(&text(&ready[0])).unwrap();
    assert_eq!(said["tools"], json!(["emit", "query", "fetch", "subscribe", "spawn", "grant", "undo", "create_space", "set_lens", "inspect"]));
    assert_eq!(said["model"], "small");
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Ended));
    assert_eq!(b.trace(&session)["observed"]["how"], "ended");

    // and it subscribed: a mention wakes it, and the second session works the same way
    b.mention(&agent);
    b.run(2);
    assert_eq!(b.tagged("ack"), 1);
    assert!(b.sessions().iter().all(|s| s.how == Some(How::Ended)));
}

#[test]
fn antigravity_is_told_to_sign_in_with_an_api_key_and_nothing_else() {
    // as its entry has it, with the stand-in in place of the program: the bridge, the one
    // sign-in method that reads a key from the environment, and the key as a variable
    let spec = Spec { harness: Some(kernel::body::Harness::Agy), secret_env: BTreeMap::from([("GEMINI_API_KEY".to_string(), "gemini".to_string())]), ..stdio("worker") };
    let b = one("bridge-agy", spec);
    b.cli.store.save_secret("gemini", b"a-key-of-the-test-0123456789").unwrap();
    let agent = b.spawn("rev", "fake", "");
    b.run(1);
    assert_eq!(std::fs::read_to_string(b.habitat(&agent).join("authenticated")).unwrap(), "gemini-api-key");
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Ended));
    assert_eq!(b.tagged("ready"), 1);
    // and no other harness is asked to sign in that way
    let b = one("bridge-not-agy", stdio("worker"));
    let agent = b.spawn("wren", "fake", "");
    b.run(1);
    assert!(!b.habitat(&agent).join("authenticated").exists());
}

#[test]
fn what_rides_on_a_result_reaches_a_harness_through_the_bridge() {
    // a steer, when a person writes while the session runs; and the warning that most of
    // what the session may spend is spent
    let b = one("bridge-notices", Spec { caps: Limits { turns: Some(20), ..Limits::default() }, ..stdio("listens") });
    let agent = b.spawn("lea", "fake", "");
    b.advance(SETTLE);
    until("the session is open", || b.notes().iter().any(|n| matches!(n, Note::Opened { .. })));
    b.ada().emit(&b.board, kernel::Content::Text("look at this first".into()), &[], &[], None, None).unwrap();
    b.run(1);

    let steered = b.events("steered");
    assert_eq!(steered.len(), 1, "{:?}", b.notes());
    let said: Value = serde_json::from_str(&text(&steered[0])).unwrap();
    assert!(said["notice"].as_str().unwrap().contains("person"), "{said}");
    assert_eq!(said["by"], json!([b.ada().id()]));
    let warned = b.events("warned");
    assert_eq!(warned.len(), 1);
    assert!(text(&warned[0]).contains("write your journal"));
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Capped));
    assert!(b.habitat(&agent).join("cancelled").exists());
}

#[test]
fn a_harness_without_http_and_without_a_bridge_in_its_entry_does_not_run() {
    let b = one("bridge-none", Spec { bridge: None, ..stdio("worker") });
    b.spawn("nat", "fake", "");
    b.run(1);
    let closed: Vec<String> = b.notes().into_iter().filter_map(|n| if let Note::Closed { detail, .. } = n { Some(detail) } else { None }).collect();
    assert!(closed[0].contains("does not take an MCP server over HTTP") && closed[0].contains("--bridge"), "{closed:?}");
}

#[test]
fn the_bridge_sealed_with_a_token_of_no_open_session_is_told_so_and_shows_no_token() {
    // a node with no session open, so that every token is dead
    let b = one("bridge-dead", stdio("worker"));
    let url = b.serving.url.clone();
    let port: u16 = url.split(':').nth(2).unwrap().split('/').next().unwrap().parse().unwrap();
    let token = "a-token-of-no-session-0123456789abcdef";
    // sealed as a body's habitat is: the bridge to read and run, the kernel's port to reach
    let state = b.cli.store.state.parent().unwrap().to_path_buf();
    let policy = Policy { read: vec![PathBuf::from(BRIDGE)], ports: vec![port], listen: false, project: None, never: vec![b.dir.clone(), state] };
    let habitat = Sealed::new("dead", b.cli.store.habitats().join("dead"), policy).unwrap();
    let env = BTreeMap::from([(BRIDGE_URL.to_string(), url), (BRIDGE_TOKEN.to_string(), token.to_string())]);
    let mut bridge = Bridged::start(habitat.command(&[BRIDGE.to_string()], &env).unwrap());

    let hello = bridge.ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } }));
    assert_eq!((hello["id"].clone(), hello["error"]["code"].clone()), (json!(1), json!(-32001)), "{hello}");
    assert!(hello["error"]["message"].as_str().unwrap().contains("not of an open session"), "{hello}");
    let called = bridge.ask(json!({ "jsonrpc": "2.0", "id": "two", "method": "tools/call", "params": { "name": "emit", "arguments": { "space": b.board, "body": "as nobody" } } }));
    assert_eq!((called["id"].clone(), called["error"]["code"].clone()), (json!("two"), json!(-32001)));
    // a notification is owed no answer, and gets none
    bridge.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string());
    let (left, errors, code) = bridge.rest();
    assert_eq!((left.as_str(), code), ("", Some(0)), "{errors}");
    for shown in [hello.to_string(), called.to_string(), errors] {
        assert!(!shown.contains(token), "the bridge showed its token: {shown}");
    }
    assert_eq!(b.tagged("ready"), 0);
    assert_eq!(common::all(&b.ada(), &kernel::Filter { spaces: vec![b.board.clone()], ..kernel::Filter::default() }).len(), 0, "nothing was written as nobody");
}

#[test]
fn the_bridge_passes_on_only_what_is_a_message_and_only_to_this_machine() {
    // nothing listens here: a request is answered with an error that says so, by its id
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let token = "a-token-0123456789abcdef-0123456789";
    let mut bridge = Bridged::plain(&format!("http://127.0.0.1:{closed}/mcp"), token);
    let said = bridge.ask(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/list" }));
    assert_eq!((said["id"].clone(), said["error"]["code"].clone()), (json!(7), json!(-32000)), "{said}");
    // a line that is no message is said to be none, and is not sent anywhere
    bridge.send("this is not JSON");
    let mut line = String::new();
    bridge.from.read_line(&mut line).unwrap();
    let not: Value = serde_json::from_str(&line).unwrap();
    assert_eq!((not["id"].clone(), not["error"]["code"].clone()), (Value::Null, json!(-32700)));
    // an empty line is nothing, and a notification that cannot be delivered is not answered
    bridge.send("");
    bridge.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string());
    let (left, errors, code) = bridge.rest();
    assert_eq!((left.as_str(), code), ("", Some(0)), "{errors}");
    assert!(!said.to_string().contains(token) && !errors.contains(token));

    // an address that is not this machine's, or no token: it does not start, and says why
    // without the token
    for (url, token) in [("http://192.0.2.1:80/mcp", token), ("http://example.com/mcp", token), ("http://localhost:1/mcp", token), ("http://127.0.0.1:1/m cp", token), ("http://127.0.0.1:0/mcp", token), ("http://127.0.0.1:99999/mcp", token), ("http://[::1]:0/mcp", token), ("http://127.0.0.1:x/mcp", token), ("http://127.0.0.1:1/mcp\r\nX: y", token), ("https://127.0.0.1:1/mcp", token), ("http://127.0.0.1:1/mcp", ""), ("http://127.0.0.1:1/mcp", "two words")] {
        let (left, errors, code) = Bridged::plain(url, token).rest();
        assert_eq!((left.as_str(), code), ("", Some(2)), "{url} {errors}");
        assert!(errors.contains("cannot start") && (token.len() < 12 || !errors.contains(token)), "{errors}");
    }
}

// ---------------------------------------------------------------- with a live token, by hand

#[path = "common/world.rs"]
mod world;

/// A served node whose body is a stand-in the test holds: the token of its session is the
/// test's to use, over real HTTP.
fn served(name: &str) -> (kernel::serve::Serving, world::Stage, kernel::Kernel, String) {
    use kernel::body::Body as BodyTrait;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    let dir = common::folder(name);
    let time = Arc::new(AtomicU64::new(1_000_000));
    let cli = kernel::Kernel::init_with(&dir, "ada", world::setup(&time)).unwrap();
    let board = cli.session_as("ada").unwrap().create_space("board", kernel::Rule::Open, None).unwrap();
    let stage = world::Stage::default();
    let bodies: BTreeMap<String, Box<dyn BodyTrait>> = BTreeMap::from([("stand-in".to_string(), Box::new(stage.clone()) as Box<dyn BodyTrait>)]);
    let clock = time.clone();
    let options = kernel::node::Options { wake: kernel::wake::Config { window_ms: 0, jitter_ms: 0, max_running: 8, session_cap_ms: 600_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }, habitats: None, profile: kernel::body::Profile::Plain, ..kernel::node::Options::default() };
    let serving = kernel::serve::Serving::start(&dir, kernel::serve::Start { clock: Arc::new(move || clock.load(Ordering::SeqCst)), state: None, options, bodies, on_note: None }).unwrap();
    (serving, stage, cli, board)
}

#[test]
fn a_client_of_the_newer_protocol_reaches_the_kernel_through_the_bridge() {
    // Antigravity's client opens with `server/discover` and says its protocol version in
    // every message, with no `initialize`. Over HTTP the server wants the version, the method
    // and the tool's name as headers too: the bridge says again what the message says.
    let (serving, stage, cli, board) = served("bridge-newer");
    let gives = [kernel::agent::Give::new(kernel::What::Read, Some(&board), false), kernel::agent::Give::new(kernel::What::Write, Some(&board), false)];
    let agent = cli.session_as("ada").unwrap().spawn(Some("nia"), "", "stand-in", &gives, None).unwrap();
    until("the session is open", || {
        serving.ask(|node| node.tick().map(|_| ()).unwrap());
        !stage.0.lock().unwrap().is_empty()
    });
    let token = stage.0.lock().unwrap()[0].token.clone();
    let mut bridge = Bridged::plain(&serving.url, &token);
    // the first message, as `agy acp` 1.5.23 sent it
    let meta = json!({ "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {}, "url": {} }, "roots": { "listChanged": true } }, "io.modelcontextprotocol/clientInfo": { "name": "antigravity-client", "version": "v1.0.0" }, "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
    let discover = bridge.ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": { "_meta": meta } }));
    assert_eq!(discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "ekip", "{discover}");
    assert!(discover["result"]["supportedVersions"].as_array().unwrap().contains(&json!("2026-07-28")));
    let list = bridge.ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": { "_meta": meta } }));
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap_or_else(|| panic!("{list}")).iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["emit", "query", "fetch", "subscribe", "spawn", "grant", "undo", "create_space", "set_lens", "inspect"]);
    let call = bridge.ask(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "emit", "arguments": { "space": board, "body": "through the bridge, in the newer protocol" }, "_meta": meta } }));
    assert_eq!(call["result"]["isError"], false, "{call}");
    // and a client that says no version, with no handshake at all, is served as before
    let call = bridge.ask(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "emit", "arguments": { "space": board, "body": "through the bridge, as an older client" } } }));
    assert_eq!(call["result"]["isError"], false, "{call}");
    let written = common::all(&cli.session_as("ada").unwrap(), &common::within(&board));
    assert_eq!(written.iter().filter(|f| f.event.by == agent.key).count(), 2);
    // what the server refuses in the protocol's own words is handed on as it is, by its id
    let refused = bridge.ask(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } } }));
    assert_eq!(refused["id"], 5);
    assert!(refused["error"]["message"].as_str().unwrap().contains("clientCapabilities"), "{refused}");
    let (_, errors, _) = bridge.rest();
    assert!(!errors.contains(&token));
}

// ---------------------------------------------------------------- the outside review of the first part, S3A-F2

/// One request head with a token of no session, said to carry a body that never comes.
fn held_open(url: &str) -> std::net::TcpStream {
    let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
    let mut stream = std::net::TcpStream::connect(&address).unwrap();
    stream.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer wrong\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: 1000\r\n\r\n").as_bytes()).unwrap();
    stream
}

fn answer_within(mut stream: std::net::TcpStream, ms: u64) -> String {
    stream.set_read_timeout(Some(std::time::Duration::from_millis(ms))).unwrap();
    let mut said = [0u8; 64];
    let n = std::io::Read::read(&mut stream, &mut said).unwrap_or(0);
    String::from_utf8_lossy(&said[..n]).to_string()
}

#[test]
fn s3a_f2_a_refused_request_whose_body_never_comes_is_answered_and_does_not_hold_the_server() {
    let (serving, _stage, _cli, _board) = served("bridge-f2");
    // refused on its head, and answered within the moment the server waits for its body
    assert!(answer_within(held_open(&serving.url), 3_000).starts_with("HTTP/1.1 401"), "a request that sends no body was not answered");
    // many of them at once hold nothing: each is answered and done with
    let many: Vec<std::net::TcpStream> = (0..40).map(|_| held_open(&serving.url)).collect();
    for stream in many {
        assert!(answer_within(stream, 3_000).starts_with("HTTP/1.1 401"));
    }
}

#[test]
fn s3a_f2_the_server_holds_no_more_connections_at_once_than_it_may() {
    let (serving, _stage, _cli, _board) = served("bridge-f2-cap");
    let address = serving.url.trim_start_matches("http://").split('/').next().unwrap().to_string();
    // as many connections as the server takes, each saying nothing
    let idle: Vec<std::net::TcpStream> = (0..kernel::serve::CONNECTIONS_MAX).map(|_| std::net::TcpStream::connect(&address).unwrap()).collect();
    std::thread::sleep(std::time::Duration::from_millis(300));
    // one more is not taken: it waits its turn, and nothing of the node's is spent on it
    let waiting = held_open(&serving.url);
    assert_eq!(answer_within(waiting.try_clone().unwrap(), 700), "", "a connection past the limit was served");
    // when the others go, it is
    drop(idle);
    assert!(answer_within(waiting, 5_000).starts_with("HTTP/1.1 401"));
}

// ---------------------------------------------------------------- the outside review of the second part, S3A2-F2

#[test]
fn s3a2_f2_a_session_is_served_while_every_place_of_the_server_is_held_by_someone_else() {
    let (serving, stage, cli, board) = served("bridge-f2-held");
    let gives = [kernel::agent::Give::new(kernel::What::Read, Some(&board), false), kernel::agent::Give::new(kernel::What::Write, Some(&board), false)];
    cli.session_as("ada").unwrap().spawn(Some("nia"), "", "stand-in", &gives, None).unwrap();
    until("the session is open", || {
        serving.ask(|node| node.tick().map(|_| ()).unwrap());
        !stage.0.lock().unwrap().is_empty()
    });
    let token = stage.0.lock().unwrap()[0].token.clone();
    let address = serving.url.trim_start_matches("http://").split('/').next().unwrap().to_string();
    let call = |n: u32| {
        let mut bridge = Bridged::plain(&serving.url, &token);
        let started = std::time::Instant::now();
        let said = bridge.ask(json!({ "jsonrpc": "2.0", "id": n, "method": "tools/call", "params": { "name": "emit", "arguments": { "space": board, "body": format!("call {n}") } } }));
        assert_eq!(said["result"]["isError"], false, "{said}");
        started.elapsed()
    };

    // a refusal ends its connection: 64 requests with a wrong token, each answered, each
    // socket kept open by whoever sent it, hold nothing
    let refused: Vec<std::net::TcpStream> = (0..kernel::serve::CONNECTIONS_MAX)
        .map(|_| {
            let mut stream = std::net::TcpStream::connect(&address).unwrap();
            stream.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer wrong\r\nContent-Length: 0\r\n\r\n").as_bytes()).unwrap();
            stream
        })
        .collect();
    let mut first = refused[0].try_clone().unwrap();
    first.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    let mut said = [0u8; 512];
    let n = std::io::Read::read(&mut first, &mut said).unwrap_or(0);
    let head = String::from_utf8_lossy(&said[..n]).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 401") && head.contains("connection: close"), "{head}");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(call(1) < std::time::Duration::from_secs(3), "a session waited behind connections that were refused");

    // and 64 connections that say nothing at all are dropped after a few seconds: a session
    // that calls meanwhile waits that long at most, and is served
    let silent: Vec<std::net::TcpStream> = (0..kernel::serve::CONNECTIONS_MAX).map(|_| std::net::TcpStream::connect(&address).unwrap()).collect();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let waited = call(2);
    assert!(waited < std::time::Duration::from_secs(12), "a session waited {waited:?} behind connections that said nothing");
    drop((refused, silent));
    // a response says that its connection is over, to a session too
    let mut stream = std::net::TcpStream::connect(&address).unwrap();
    let body = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" }).to_string();
    stream.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
    assert!(answer_within(stream, 3_000).starts_with("HTTP/1.1 200"));
}

#[test]
fn s3a_f5_the_bridge_refuses_an_address_with_a_space_or_control_character_or_a_name_that_is_not_a_loopback_address() {
    for url in ["http://127.0.0.1:9/ x", "http://127.0.0.1:9/\tx", "http://127.0.0.1:9/\r\nX-A: b", "http://localhost:9/", "http://example.com:80/", "http://10.0.0.1:9/", "http://127.0.0.1:0/"] {
        let (out, err, code) = Bridged::plain(url, "token").rest();
        assert_ne!(code, Some(0), "{url:?} was accepted");
        assert_eq!(out, "", "{url:?} wrote to the harness");
        assert!(err.contains("is not an"), "{url:?}: {err}");
    }
}

#[test]
fn the_bridge_strips_non_plain_headers_and_refuses_oversized_messages() {
    use std::io::Read as _;
    use std::sync::{Arc, Mutex};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_server = captured.clone();

    // Serve 4 requests:
    // 1. hostile CRLF header-injection attempt (normal JSON reply)
    // 2. non-tools/call request carrying a plain params.name (must NOT send Mcp-Name)
    // 3. normal follow-up request after an oversized stdin line was rejected locally
    // 4. oversized HTTP response (> 8 MiB MESSAGE_MAX)
    let server = std::thread::spawn(move || {
        for idx in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..split]);
                    let len: usize = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        captured_server.lock().unwrap().push(head.into_owned());
                        break;
                    }
                }
            }
            if idx == 3 {
                let huge = "x".repeat((8 << 20) + 128);
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{huge}", huge.len());
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let body = json!({ "jsonrpc": "2.0", "id": idx + 1, "result": { "ok": true } }).to_string();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });

    let mut bridge = Bridged::plain(&format!("http://{addr}/mcp"), "test-token-123");

    // 1. Hostile CRLF / whitespace values in method, params.name, and protocolVersion must not appear in headers.
    let r1 = bridge.ask(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call\r\nX-Injected-Method: evil",
        "params": {
            "name": "emit\r\nX-Injected-Name: evil",
            "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28\r\nAuthorization: Bearer stolen" }
        }
    }));
    assert_eq!(r1["result"]["ok"], true);

    // 2. Non-tools/call request with a plain params.name must not emit Mcp-Name.
    let r2 = bridge.ask(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": { "name": "emit" }
    }));
    assert_eq!(r2["result"]["ok"], true);

    // 3. Oversized stdin line (> 8 MiB MESSAGE_MAX) is rejected with -32600 without contacting the server,
    // and framing stays intact for the next valid request.
    let mut big = String::with_capacity((8 << 20) + 128);
    big.push_str(r#"{"jsonrpc":"2.0","id":99,"method":"tools/list","params":{"pad":""#);
    big.extend(std::iter::repeat_n('a', (8 << 20) + 32));
    big.push_str(r#""}}"#);
    bridge.send(&big);
    let mut err_line = String::new();
    bridge.from.read_line(&mut err_line).unwrap();
    let err_val: Value = serde_json::from_str(&err_line).unwrap();
    assert_eq!((err_val["id"].clone(), err_val["error"]["code"].clone()), (Value::Null, json!(-32600)), "{err_val}");
    assert!(err_val["error"]["message"].as_str().unwrap().contains("longer than this bridge passes on"), "{err_val}");

    // Follow-up normal request reaches the server as request #3 (proving oversized line was not forwarded).
    let r3 = bridge.ask(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }));
    assert_eq!(r3["result"]["ok"], true);

    // 4. Oversized HTTP response (> 8 MiB) is refused with -32000.
    let r4 = bridge.ask(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }));
    assert_eq!((r4["id"].clone(), r4["error"]["code"].clone()), (json!(4), json!(-32000)), "{r4}");
    assert!(r4["error"]["message"].as_str().unwrap().contains("longer than a message may be"), "{r4}");

    let (left, errors, code) = bridge.rest();
    assert_eq!((left.as_str(), code), ("", Some(0)), "{errors}");
    server.join().unwrap();

    let heads = captured.lock().unwrap();
    assert_eq!(heads.len(), 4, "oversized stdin message must not have been forwarded to the server");
    let h1 = &heads[0];
    assert!(!h1.contains("X-Injected-Method") && !h1.contains("X-Injected-Name") && !h1.contains("Bearer stolen"), "injected headers leaked: {h1}");
    assert!(!h1.contains("Mcp-Method:") && !h1.contains("Mcp-Name:") && !h1.contains("MCP-Protocol-Version:"), "non-plain values must be omitted from headers: {h1}");
    let h2 = &heads[1];
    assert!(h2.contains("Mcp-Method: tools/list\r\n") && !h2.contains("Mcp-Name:"), "Mcp-Name must only be sent for tools/call: {h2}");
}
