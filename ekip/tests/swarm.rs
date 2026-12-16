//! Step 2a end to end: a running node, its MCP server on a real port, and scripted agents that
//! are separate processes speaking MCP over HTTP with the token they were handed. The clock is
//! the test's, so windows and timers are exact; everything else is as it runs for real.

mod common;

use common::*;
use kernel::agent::{Agent, Give, Woke};
use kernel::body::{self, Body as BodyTrait, CommandBody};
use kernel::lens::{mention, Digest, Lens, Why};
use kernel::node::{Note, Options};
use kernel::serve::{Serving, Start};
use kernel::wake::Config;
use kernel::{Body, Filter, Found, Identity, Item, Kernel, Origin, Rule, Session, Setup, What};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WINDOW: u64 = 1_000;
const JITTER: u64 = 500;
const SETTLE: u64 = WINDOW + JITTER + 1;
const SCRIPTS: [&str; 7] = ["asker", "answerer", "steered", "reader", "intruder", "environment", "idle"];

struct Swarm {
    dir: PathBuf,
    serving: Serving,
    /// The person's side: another kernel on the same folder, as the command line is.
    cli: Kernel,
    time: Arc<AtomicU64>,
    board: String,
    /// Everything the node noted, as it was told: the node itself keeps none of it.
    noted: Arc<std::sync::Mutex<Vec<Note>>>,
}

fn setup(time: &Arc<AtomicU64>) -> Setup {
    let clock = time.clone();
    Setup { clock: Box::new(move || clock.load(Ordering::SeqCst)), state: None }
}

fn swarm(name: &str) -> Swarm {
    let dir = folder(name);
    let time = Arc::new(AtomicU64::new(1_000_000));
    let cli = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = cli.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    let bodies: BTreeMap<String, Box<dyn BodyTrait>> = SCRIPTS
        .iter()
        .map(|script| {
            let body = CommandBody { command: vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], env: BTreeMap::new() };
            (script.to_string(), Box::new(body) as Box<dyn BodyTrait>)
        })
        .collect();
    let clock = time.clone();
    let options = Options { wake: Config { window_ms: WINDOW, jitter_ms: JITTER, max_running: 8, session_cap_ms: 120_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }, habitats: None, profile: kernel::body::Profile::Plain, ..Options::default() };
    let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = noted.clone();
    let on_note: kernel::serve::Told = Box::new(move |note| keep.lock().unwrap().push(note.clone()));
    let serving = Serving::start(&dir, Start { clock: Arc::new(move || clock.load(Ordering::SeqCst)), state: None, options, bodies, on_note: Some(on_note) }).unwrap();
    Swarm { dir, serving, cli, time, board, noted }
}

/// Wait, in real time, for something the node does on its own thread.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Swarm {
    fn ada(&self) -> Session<'_> {
        self.cli.session_as("ada").unwrap()
    }
    fn spawn(&self, name: &str, script: &str, seed: &str, lens: Option<&Lens>) -> Agent {
        let gives = [Give::new(What::Read, Some(&self.board), false), Give::new(What::Write, Some(&self.board), false)];
        self.ada().spawn(Some(name), seed, script, &gives, lens).unwrap()
    }
    fn wakes(&self) -> Vec<Woke> {
        self.serving.ask(|node| node.k.wakes().unwrap())
    }
    fn notes(&self) -> Vec<Note> {
        // a turn of the node's loop hands over what it has
        self.serving.ask(|node| node.tick().map(|_| ()).unwrap());
        self.serving.ask(|_| ());
        self.noted.lock().unwrap().clone()
    }
    /// Let the node look, then move the clock. A window counts from when the node noticed.
    fn advance(&self, ms: u64) {
        self.serving.ask(|node| node.tick().map(|_| ()).unwrap());
        self.time.fetch_add(ms, Ordering::SeqCst);
    }
    /// Exactly `n` sessions have been opened and all are over.
    fn until_closed(&self, n: usize) -> Vec<Woke> {
        until(&format!("{n} sessions, all closed"), || {
            let wakes = self.wakes();
            assert!(wakes.len() <= n, "more sessions than expected: {}\n{:?}", wakes.len(), self.notes());
            wakes.len() == n && wakes.iter().all(|w| w.closed.is_some())
        });
        self.wakes()
    }
    /// Give the node's loop time to do something it should not do.
    fn linger(&self) {
        for _ in 0..3 {
            self.serving.ask(|node| node.tick().map(|_| ()).unwrap());
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    fn board(&self) -> Vec<Found> {
        all(&self.ada(), &within(&self.board))
    }
    fn tagged(&self, tag: &str) -> Vec<Found> {
        all(&self.ada(), &Filter { spaces: vec![self.board.clone()], tags: vec![tag.to_string()], ..Filter::default() })
    }
    fn digest(&self, wake: &Woke) -> Digest {
        let Item::Blob(bytes) = self.ada().fetch(&wake.digest).unwrap() else { panic!("the digest is a blob") };
        serde_json::from_slice(&bytes).unwrap()
    }
    fn refs(&self, id: &str) -> Vec<String> {
        let Item::Event(found) = self.ada().fetch(id).unwrap() else { panic!("not an event") };
        found.event.refs
    }
    fn habitat(&self, agent: &Agent) -> PathBuf {
        self.cli.store.habitats().join(&agent.id[..16])
    }
    fn log_files(&self) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(self.cli.store.dir.join("log")).unwrap().map(|f| f.unwrap()).map(|f| (f.file_name().to_string_lossy().into_owned(), std::fs::read(f.path()).unwrap())).collect();
        files.sort();
        files
    }
}

fn text(found: &Found) -> String {
    match &found.event.body {
        Body::Text(text) => text.clone(),
        Body::Blob(_) => panic!("a blob"),
    }
}

// ---------------------------------------------------------------- the test of step 2a

#[test]
fn two_scripted_agents_finish_a_task_through_wakes_alone() {
    let s = swarm("two-agents");

    // 1. the answerer is created. Its first wake: it subscribes to mentions of itself and ends.
    let bea = s.spawn("bea", "answerer", "answer whoever mentions you", None);
    s.advance(SETTLE);
    s.until_closed(1);
    // nothing happens between triggers: a day passes, and the node writes nothing
    let quiet = s.log_files();
    s.advance(86_400_000);
    s.linger();
    assert_eq!(s.log_files(), quiet);
    assert_eq!(s.serving.ask(|node| (node.running(), node.scheduled())), (0, 0));

    // 2. a person creates the asker with a seed. It posts a question that mentions the
    //    answerer, notes it in its journal, subscribes to answers, and ends.
    let seed = json!({ "ask": bea.key, "question": "what is six times seven?" }).to_string();
    let ann = s.spawn("ann", "asker", &seed, None);
    s.advance(SETTLE);
    // inside the window nothing opens: the mention is there, the answerer is not woken yet
    until("the question", || s.tagged("question").len() == 1 && s.wakes().len() == 2 && s.wakes().iter().all(|w| w.closed.is_some()));
    s.linger();
    assert_eq!(s.wakes().len(), 2, "the answerer woke inside the window");
    assert_eq!(s.serving.ask(|node| (node.running(), node.scheduled())), (0, 1));

    // 3. the answerer wakes on the mention, answers with a ref, writes its journal, subscribes
    s.advance(SETTLE);
    until("the answer", || s.tagged("answer").len() == 1);
    // 4. the asker wakes on the answer, reads its journal tail, writes the result
    s.advance(SETTLE);
    let wakes = s.until_closed(4);
    until("the result", || s.tagged("result").len() == 1);

    // --- the work
    let (question, answer, result) = (s.tagged("question").remove(0), s.tagged("answer").remove(0), s.tagged("result").remove(0));
    assert_eq!((question.event.by.as_str(), text(&question).as_str()), (ann.key.as_str(), "what is six times seven?"));
    assert!(question.event.tags.contains(&mention(&bea.key)));
    assert_eq!((answer.event.by.as_str(), &answer.event.refs), (bea.key.as_str(), &vec![question.event.id.clone()]));
    assert_eq!(text(&answer), "you asked: what is six times seven?. The answer is 42.");
    assert_eq!((result.event.by.as_str(), &result.event.refs), (ann.key.as_str(), &vec![question.event.id.clone(), answer.event.id.clone()]));
    assert_eq!(text(&result), "result: you asked: what is six times seven?. The answer is 42.");
    assert_eq!(s.board().len(), 3, "something else was written on the board");
    for found in s.board() {
        assert_eq!((found.origin, found.tainted), (Origin::Internal, false));
    }

    // --- the sessions: four, and each explained by a trigger that names what caused it
    assert_eq!(wakes.len(), 4);
    assert!(wakes.iter().all(|w| w.closed.as_deref() == Some("ended")));
    assert_eq!(wakes.iter().map(|w| w.agent.as_str()).collect::<Vec<_>>(), [&bea.id, &ann.id, &bea.id, &ann.id]);
    let digests: Vec<Digest> = wakes.iter().map(|w| s.digest(w)).collect();
    assert_eq!(digests[0].why, [Why::Spawn]);
    assert_eq!(digests[1].why, [Why::Spawn]);
    assert_eq!(digests[2].why, [Why::Event { id: question.event.id.clone() }]);
    assert_eq!(digests[3].why, [Why::Event { id: answer.event.id.clone() }]);
    // a wake names in refs the agent's record, the digest, the subscriptions it spends, and its cause
    let subs_of = |key: &str| {
        let own = all(&s.ada(), &Filter { spaces: vec!["kernel".into()], by: vec![key.to_string()], ..Filter::default() });
        own.into_iter().filter(|f| text(f).contains("\"op\":\"subscribe\"")).map(|f| f.event.id).collect::<Vec<_>>()
    };
    let (bea_subs, ann_subs) = (subs_of(&bea.key), subs_of(&ann.key));
    assert_eq!((bea_subs.len(), ann_subs.len()), (2, 1));
    assert_eq!(s.refs(&wakes[0].id), [bea.id.clone(), wakes[0].digest.clone()]);
    assert_eq!(s.refs(&wakes[1].id), [ann.id.clone(), wakes[1].digest.clone()]);
    assert_eq!(s.refs(&wakes[2].id), [bea.id.clone(), wakes[2].digest.clone(), bea_subs[0].clone(), question.event.id.clone()]);
    assert_eq!(s.refs(&wakes[3].id), [ann.id.clone(), wakes[3].digest.clone(), ann_subs[0].clone(), answer.event.id.clone()]);
    // every wake and every close is the node's, and the node wrote nothing else
    let node = s.serving.ask(|node| node.k.node());
    let by_node = all(&s.ada(), &Filter { by: vec![node.clone()], ..Filter::default() });
    assert_eq!(by_node.len(), 8);
    assert!(by_node.iter().all(|f| f.event.space == "kernel" && f.origin == Origin::Internal));

    // --- what each agent saw
    // the answerer's mention was pinned
    assert_eq!(digests[2].pinned.iter().map(|shown| shown.id.as_str()).collect::<Vec<_>>(), [&question.event.id]);
    // the asker's second wake started from its journal: the note of what it had asked
    let tail: Vec<Value> = digests[3].journal_tail.iter().map(|shown| serde_json::from_str(shown.body.as_deref().unwrap()).unwrap()).collect();
    assert_eq!(tail, [json!({ "asked": question.event.id, "waiting_on": bea.key })]);
    assert_eq!(digests[3].items.iter().map(|shown| shown.id.as_str()).collect::<Vec<_>>(), [&answer.event.id]);
    assert_eq!(digests[3].seed.body.as_deref(), Some(seed.as_str()));
    assert!(digests.iter().all(|d| !d.tainted && d.data.is_empty()));
    // journals: the asker's two notes, the answerer's one, each in its own private space
    assert_eq!(all(&s.ada(), &within(&ann.id)).len(), 2);
    let noted: Value = serde_json::from_str(&text(&all(&s.ada(), &within(&bea.id))[0])).unwrap();
    assert_eq!(noted, json!({ "answered": question.event.id, "with": answer.event.id }));

    // --- each in its own folder
    assert_ne!(s.habitat(&ann), s.habitat(&bea));
    assert!(s.habitat(&ann).is_dir() && s.habitat(&bea).is_dir());

    // --- how it ends: the asker is done and armed nothing, which the node reports; the
    //     answerer is still listening
    let notes = s.notes();
    assert_eq!(notes.iter().filter(|n| matches!(n, Note::Opened { .. })).count(), 4);
    assert_eq!(notes.iter().filter_map(|n| if let Note::Unarmed { agent, .. } = n { Some(agent.as_str()) } else { None }).collect::<Vec<_>>(), [&ann.key]);
    assert_eq!(s.serving.ask(|node| node.k.unarmed().unwrap()), std::slice::from_ref(&ann));
    assert_eq!(s.serving.ask(move |node| node.k.live_subs(&bea.key).unwrap().len()), 1);

    // --- and then nothing: no trigger, no session, not a byte written
    let quiet = s.log_files();
    for _ in 0..3 {
        s.advance(86_400_000);
        s.linger();
    }
    assert_eq!(s.wakes().len(), 4);
    assert_eq!(s.log_files(), quiet);

    // --- the whole run replays to the same index from the files alone
    let Swarm { dir, serving, cli, time, .. } = s;
    let before = cli.dump().unwrap();
    assert!(cli.rejected().unwrap().is_empty());
    serving.stop();
    drop(cli);
    std::fs::remove_file(dir.join(".ekip").join("index.sqlite")).unwrap();
    let again = Kernel::open_with(&dir, setup(&time)).unwrap();
    assert_eq!(again.dump().unwrap(), before);
    assert!(again.rejected().unwrap().is_empty() && again.lost().unwrap().is_empty());
}

// ---------------------------------------------------------------- tokens, over HTTP

/// One HTTP request to the node's MCP endpoint, by hand. Returns the status and the body.
fn post(url: &str, token: Option<&str>, body: &Value) -> (u16, String) {
    let (address, path) = url.trim_start_matches("http://").split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    let body = body.to_string();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request = format!("POST /{path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, answer)
}

fn initialize() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } })
}

fn call(id: u64, tool: &str, args: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": args } })
}

#[test]
fn a_token_works_while_its_session_is_open_and_is_refused_after() {
    let s = swarm("http-token");
    let worker = s.spawn("worker", "steered", "", None);
    s.advance(SETTLE);
    until("the session to start", || s.tagged("started").len() == 1);
    let read = |name: &str| std::fs::read_to_string(s.habitat(&worker).join(name)).unwrap();
    let (url, token) = (read("url"), read("token"));
    assert_eq!(url, s.serving.url);

    // no token, a made-up token, a token in the wrong place: 401, before anything is read as MCP
    assert_eq!(post(&url, None, &initialize()).0, 401);
    assert_eq!(post(&url, Some(&"0".repeat(64)), &initialize()).0, 401);
    assert_eq!(post(&format!("{url}?token={token}"), None, &initialize()).0, 401);
    // the session's own token: answered
    let (status, answer) = post(&url, Some(&token), &initialize());
    assert!(status == 200 && answer.contains("\"serverInfo\""), "{answer}");
    let (status, answer) = post(&url, Some(&token), &call(2, "emit", json!({ "space": s.board, "body": "by hand", "tags": ["by-hand"] })));
    assert!(status == 200 && answer.contains("\\\"id\\\""), "{answer}");
    assert_eq!(s.tagged("by-hand")[0].event.by, worker.key);

    // the session ends
    std::fs::write(s.habitat(&worker).join("go"), "").unwrap();
    s.until_closed(1);
    // and the same requests with the same token are refused
    assert_eq!(post(&url, Some(&token), &initialize()).0, 401);
    assert_eq!(post(&url, Some(&token), &call(3, "emit", json!({ "space": s.board, "body": "late", "tags": ["late"] }))).0, 401);
    assert!(s.tagged("late").is_empty());
}

#[test]
fn a_session_cannot_act_as_another_agent() {
    let s = swarm("http-intruder");
    let victim = s.spawn("victim", "idle", "", None);
    let seed = json!({ "victim": victim.key, "journal": victim.id }).to_string();
    let intruder = s.spawn("intruder", "intruder", &seed, None);
    s.advance(SETTLE);
    s.until_closed(2);

    let report: Vec<Value> = serde_json::from_str(&text(&s.tagged("report")[0])).unwrap();
    assert_eq!(report.len(), 10);
    for attempt in &report[..9] {
        assert_eq!(attempt["ok"], json!(false), "{attempt}");
    }
    let said = |i: usize| report[i]["said"].as_str().unwrap().to_string();
    assert!(said(0).contains("unknown field `as`") && said(1).contains("unknown field `by`"));
    assert_eq!(said(2), "refused: no write grant on the space");
    assert_eq!(said(3), "refused: no read grant on the space");
    assert_eq!(said(4), "refused: no read grant on the space");
    assert_eq!(said(5), "refused: no write grant on the space");
    assert_eq!(said(6), "refused: the caller does not hold it with the right to pass it on");
    assert_eq!(said(7), "refused: no spawn grant");
    assert_eq!(said(8), "refused: no spawn grant");
    // what it did write is its own, and nothing is the victim's
    let own = report[9]["id"].as_str().unwrap();
    let Item::Event(found) = s.ada().fetch(own).unwrap() else { panic!() };
    assert_eq!(found.event.by, intruder.key);
    assert!(all(&s.ada(), &Filter { by: vec![victim.key.clone()], ..Filter::default() }).iter().all(|f| f.event.space == "kernel" || f.event.space == victim.id));
    assert!(all(&s.ada(), &within(&victim.id)).is_empty());
    assert_eq!(s.cli.agents().unwrap().len(), 2);

    // its token, kept, opens nothing once its session is over: not for itself, not for the victim
    let token = std::fs::read_to_string(s.habitat(&intruder).join("token")).unwrap();
    assert_eq!(post(&s.serving.url, Some(&token), &initialize()).0, 401);
}

// ---------------------------------------------------------------- a steer, over HTTP

#[test]
fn a_persons_steer_reaches_a_running_agent_in_a_tool_result() {
    let s = swarm("http-steer");
    let worker = s.spawn("worker", "steered", "", None);
    s.advance(SETTLE);
    until("the session to start", || s.tagged("started").len() == 1);
    // the person writes with the command line's kernel, beside the running node
    let steer = s.ada().emit(&s.board, "stop: look at the parser instead", &[], &[], None, None).unwrap();
    std::fs::write(s.habitat(&worker).join("go"), "").unwrap();
    s.until_closed(1);
    let heard = s.tagged("heard").remove(0);
    assert_eq!(heard.event.by, worker.key);
    assert_eq!(heard.event.refs, [steer.id]);
    assert_eq!(serde_json::from_str::<Value>(&text(&heard)).unwrap(), json!({ "heard": ["stop: look at the parser instead"] }));
    assert!(!heard.tainted);
}

// ---------------------------------------------------------------- a lid shut on a session

#[test]
fn a_served_node_does_not_cap_a_session_for_an_hour_the_machine_slept() {
    let s = swarm("http-asleep");
    let worker = s.spawn("worker", "steered", "", None);
    s.advance(SETTLE);
    until("the session to start", || s.tagged("started").len() == 1);
    // what a sleep looks like from inside: the wall clock is an hour on, far past the cap of
    // two minutes, and the machine's own count of time awake has hardly moved
    s.time.fetch_add(3_600_000, Ordering::SeqCst);
    s.linger();
    assert_eq!(s.wakes()[0].closed, None, "an hour asleep is not an hour of work");
    // and the session goes on to its own end
    s.ada().emit(&s.board, "go on", &[], &[], None, None).unwrap();
    std::fs::write(s.habitat(&worker).join("go"), "").unwrap();
    assert_eq!(s.until_closed(1)[0].closed.as_deref(), Some("ended"));
}

// ---------------------------------------------------------------- taint, with a process

#[test]
fn an_agent_that_read_outside_content_writes_tainted_events_and_taints_its_habitat() {
    let s = swarm("http-taint");
    // outside content: a line that did not go through this node's kernel
    let adapter = Identity::generate();
    let grant = s.ada().grant(&adapter.id(), What::Write, Some(&s.board), false).unwrap();
    forge(&s.cli, &adapter, &s.board, Some(&grant.id), "a report from outside", &[], None, None);
    // a lens that keeps the digest clean, so that only what the agent does can taint it
    let clean_only = Lens { filters: vec![Filter { tainted: Some(false), ..Filter::default() }], journal: 0, ..Lens::default() };
    let reader = s.spawn("reader", "reader", "", Some(&clean_only));
    s.advance(SETTLE);
    let first = s.until_closed(1);
    assert!(!s.digest(&first[0]).tainted);

    let stamp = |tag: &str| {
        let found = s.tagged(tag).remove(0);
        (text(&found), found.origin, found.tainted)
    };
    assert_eq!(stamp("before"), ("before reading".to_string(), Origin::Internal, false));
    assert_eq!(stamp("after"), ("read 1 from outside".to_string(), Origin::Internal, true));
    // nothing is kept about its folder, by the node or in the habitat (step 5)
    assert!(!s.cli.store.state.join("tainted").exists());
    assert!(std::fs::read_dir(s.habitat(&reader)).unwrap().next().is_none());

    // its timer: not a millisecond early
    s.advance(999);
    s.linger();
    assert_eq!(s.wakes().len(), 1);
    s.advance(1);
    let wakes = s.until_closed(2);
    let digest = s.digest(&wakes[1]);
    assert!(matches!(digest.why.as_slice(), [Why::Timer { .. }]));
    // the next session starts clean: taint lasted as long as the session that read
    assert!(!digest.carries_taint() && !digest.tainted);
    assert_eq!(stamp("next"), ("next session, nothing read".to_string(), Origin::Internal, false));
}

// ---------------------------------------------------------------- the body's environment

#[test]
fn a_body_inherits_nothing_and_runs_in_its_habitat() {
    std::env::set_var("EKIP_TEST_CANARY", "a credential of the person");
    let s = swarm("http-env");
    let agent = s.spawn("agent", "environment", "", None);
    s.advance(SETTLE);
    s.until_closed(1);
    let seen: Value = serde_json::from_str(&text(&s.tagged("environment")[0])).unwrap();
    let habitat = s.habitat(&agent).canonicalize().unwrap();
    assert_eq!(PathBuf::from(seen["cwd"].as_str().unwrap()).canonicalize().unwrap(), habitat);
    let env = seen["env"].as_object().unwrap();
    // PATH and HOME, as set by the body. macOS adds one variable of its own to every process.
    let names: Vec<&str> = env.keys().map(String::as_str).filter(|name| *name != "__CF_USER_TEXT_ENCODING").collect();
    assert_eq!(names, ["HOME", "PATH"]);
    assert_eq!(env["PATH"], json!(body::DEFAULT_PATH));
    assert_eq!(PathBuf::from(env["HOME"].as_str().unwrap()).canonicalize().unwrap(), habitat);
    assert!(std::env::var("EKIP_TEST_CANARY").is_ok() && std::env::var("HOME").is_ok_and(|home| home != env["HOME"].as_str().unwrap()));
    // the token is not in the environment either: it came on standard input
    assert!(!seen.to_string().contains("token"));
}
