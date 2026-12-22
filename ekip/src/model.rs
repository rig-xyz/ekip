//! The model proxy: the way from a body to its model when the node holds the model's
//! credential, so that no credential enters a sandbox, and every call is counted and held
//! under the day's ceiling.
//!
//! One listener on loopback for each session, as for the egress proxy, so that the port says
//! whose call it is. The body is told the listener's address as its harness's base address,
//! in plain HTTP, and a stand-in for its credential: a random word that is worth nothing
//! anywhere else. For each call the proxy checks the stand-in, reserves the most the call can
//! cost, puts the real credential in its place, sends the call over TLS to the provider, and
//! passes the answer back while it reads what the provider says the call used. Then it
//! settles: the reservation goes, and what the call cost is spent.
//!
//! One call per connection, and the answer ends with the connection. Plain threads and
//! blocking sockets. Everything read from a body or a provider is bounded before it is held.

use crate::meter::{self, Ledger, Price, Prices, Provider, Scan};
use crate::{Error, Result};
use crate::recovery::{ProviderStop, Reason};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where a body's model is and how it signs in, in its entry of `bodies.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub provider: Provider,
    /// The provider's address: `https://host[:port]`, or `http://` to this machine only, for
    /// a stand-in. Nothing after the host and port.
    pub upstream: String,
    /// The secret kept on this node that is the credential. The proxy reads it; the body
    /// never has it.
    pub secret: String,
    /// The header the credential goes in, in lower case: `authorization`, `x-api-key`,
    /// `x-goog-api-key`.
    pub header: String,
    /// What comes before the credential in that header: `Bearer ` for `authorization`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scheme: String,
}

impl Route {
    pub fn check(&self) -> Result<()> {
        let local = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|p| self.upstream.starts_with(p));
        let after = self.upstream.split_once("://").map(|(_, rest)| rest).unwrap_or("");
        let shaped = !after.is_empty() && !after.contains(['/', '?', '#', '@', ' ']);
        if !(self.upstream.starts_with("https://") || local) || !shaped {
            return Err(Error::Bad(format!("a model's address is https://host[:port], or http:// to this machine for a stand-in, and \"{}\" is not", self.upstream)));
        }
        if !matches!(self.header.as_str(), "authorization" | "x-api-key" | "x-goog-api-key") {
            return Err(Error::Bad(format!("a model's credential goes in authorization, x-api-key or x-goog-api-key, and not in \"{}\"", self.header)));
        }
        if !crate::agent::name_ok(&self.secret) {
            return Err(Error::Bad(format!("\"{}\" is not the name of a secret", self.secret)));
        }
        Ok(())
    }
}

/// What the node asks for a session whose model goes through the proxy.
pub struct Ask {
    pub route: Route,
    /// The real credential. Held in this process only.
    pub credential: String,
    /// What the body was given in its place.
    pub stand_in: String,
    /// The session: what the ledger counts it under.
    pub session: String,
    pub ledger: Arc<Ledger>,
    pub prices: Prices,
    /// Where the proxy writes what it counted after each call, outside every habitat, so a
    /// node that is killed does not forget what was spent. Set once the wake has an id.
    pub journal: Option<Arc<Mutex<Option<PathBuf>>>>,
}

pub trait Models: Send {
    fn lease(&self, ask: Ask) -> Result<Box<dyn Metering>>;
}

/// A session's way to its model, for as long as this is kept.
pub trait Metering: Send {
    /// The loopback port the body is told.
    fn port(&self) -> u16;
    /// What was counted so far, by name: `calls`, `refused`, `input`, `output`,
    /// `cache_read`, `cache_write`, `cost` (millionths of a dollar), `unread` (answers whose
    /// usage could not be read, charged at their reservation), `unpriced` (calls to a model
    /// with no price, charged at the most a listed model costs).
    fn metered(&self) -> BTreeMap<String, u64>;
    /// The session is over: no new call is taken, calls in flight are given up to `grace` to
    /// settle, and what is still held for any that did not is charged. Then what was counted.
    fn finish(&self, grace: Duration) -> BTreeMap<String, u64>;
    /// Only typed upstream observations. No text or counters supplied by the worker.
    fn provider_stop(&self) -> Option<ProviderStop> { None }
}

/// The largest request head read.
const HEAD_MAX: usize = 64 << 10;
/// The largest request body read: a model call with its whole context fits.
pub const BODY_MAX: usize = 32 << 20;
/// How long a body has to send its request, between two reads.
const PATIENCE: Duration = Duration::from_secs(15);
/// How long a body may leave an answer unread before the proxy gives up on it.
const WRITE_PATIENCE: Duration = Duration::from_secs(60);
/// How many calls a session has at its proxy at once.
pub const CALLS_MAX: usize = 8;
/// The most of one answer passed on.
const ANSWER_MAX: u64 = 1 << 30;

/// Headers that are about one connection, and those that carry a credential: never passed on.
const DROPPED: [&str; 14] = ["connection", "keep-alive", "proxy-connection", "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade", "host", "content-length", "accept-encoding", "authorization", "x-api-key", "x-goog-api-key"];

/// The model proxy this node runs.
pub struct Forward;

#[derive(Default)]
struct Counts(Mutex<BTreeMap<String, u64>>);

impl Counts {
    fn add(&self, name: &str, n: u64) {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let v = c.entry(name.to_string()).or_insert(0);
        *v = v.saturating_add(n).min(crate::event::MAX_SAFE);
    }
    fn all(&self) -> BTreeMap<String, u64> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

struct Shared {
    ask: Ask,
    agent: ureq::Agent,
    stop: AtomicBool,
    counts: Counts,
    outcome: Mutex<Option<ProviderStop>>,
    /// Calls the provider answered with an outage. Not in the log: only compared with `calls`.
    outages: AtomicU64,
    open: Mutex<HashMap<u64, TcpStream>>,
    next: AtomicU64,
    /// No new call is taken: the session is ending (S4-F3).
    closing: AtomicBool,
    /// What is held for each call between its reservation and its settling. A call settles
    /// only if it is still here: what `finish` charged is not settled again.
    inflight: Mutex<HashMap<u64, u64>>,
}

pub struct Lease {
    port: u16,
    shared: Arc<Shared>,
    _other: Option<TcpListener>,
}

impl Models for Forward {
    fn lease(&self, ask: Ask) -> Result<Box<dyn Metering>> {
        ask.route.check()?;
        let (listener, other) = crate::proxy::loopback()?;
        let port = listener.local_addr()?.port();
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_send_body(Some(Duration::from_secs(120)))
            .timeout_recv_response(Some(Duration::from_secs(600)))
            .timeout_recv_body(Some(Duration::from_secs(30 * 60)))
            .build();
        let shared = Arc::new(Shared { ask, agent: config.into(), stop: AtomicBool::new(false), counts: Counts::default(), outcome: Mutex::default(), outages: AtomicU64::new(0), open: Mutex::new(HashMap::new()), next: AtomicU64::new(0), closing: AtomicBool::new(false), inflight: Mutex::new(HashMap::new()) });
        let inside = shared.clone();
        std::thread::Builder::new()
            .name("model-proxy".into())
            .spawn(move || {
                for client in listener.incoming() {
                    if inside.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut client) = client else { continue };
                    // a place for each call, or an answer at once from this thread
                    let id = inside.next.fetch_add(1, Ordering::SeqCst);
                    {
                        let mut open = inside.open.lock().unwrap_or_else(|p| p.into_inner());
                        if open.len() >= CALLS_MAX || inside.closing.load(Ordering::SeqCst) {
                            drop(open);
                            let _ = client.set_write_timeout(Some(Duration::from_secs(1)));
                            answer(&mut client, 503, "too many calls at once from this session");
                            // briefly, so that the answer is not lost to a reset: this is the
                            // session's own listener, and only its own calls wait for it
                            let _ = client.shutdown(Shutdown::Write);
                            let _ = client.set_read_timeout(Some(Duration::from_millis(100)));
                            let _ = std::io::copy(&mut (&client).take(64 << 10), &mut std::io::sink());
                            continue;
                        }
                        match client.try_clone() {
                            Ok(kept) => open.insert(id, kept),
                            Err(_) => continue,
                        };
                    }
                    let shared = inside.clone();
                    let started = std::thread::Builder::new().name("model-call".into()).spawn(move || {
                        call(&shared, client, id);
                        shared.open.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                    });
                    if started.is_err() {
                        inside.open.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                    }
                }
            })
            .map_err(|e| Error::Bad(format!("the model proxy: {e}")))?;
        Ok(Box::new(Lease { port, shared, _other: other }))
    }
}

impl Metering for Lease {
    fn provider_stop(&self) -> Option<ProviderStop> {
        let signal = (*self.shared.outcome.lock().unwrap_or_else(|p| p.into_inner()))?;
        let counts = self.metered();
        // A harness retries a failed call by itself, so an outage is every call answered with
        // one. A single other answer, a local denial or an unsettled response is no proof of
        // it. A provider refusal is always retained.
        let outages = self.shared.outages.load(Ordering::SeqCst);
        if signal.reason == Reason::ProviderUnavailable &&
            (counts.get("calls") != Some(&outages) || counts.contains_key("unsettled") || counts.contains_key("refused")) {
            return None;
        }
        Some(signal)
    }

    fn port(&self) -> u16 {
        self.port
    }
    fn metered(&self) -> BTreeMap<String, u64> {
        self.shared.counts.all()
    }
    fn finish(&self, grace: Duration) -> BTreeMap<String, u64> {
        let shared = &self.shared;
        shared.closing.store(true, Ordering::SeqCst);
        let until = std::time::Instant::now() + grace;
        while std::time::Instant::now() < until && !shared.inflight.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        // what is still at the provider may be billed: it is charged what was held for it
        let left: Vec<u64> = shared.inflight.lock().unwrap_or_else(|p| p.into_inner()).drain().map(|(_, held)| held).collect();
        for held in left {
            shared.ask.ledger.settle(&shared.ask.session, held, held);
            shared.counts.add("cost", held);
            shared.counts.add("unsettled", 1);
        }
        journal(shared);
        shared.counts.all()
    }
}

impl Drop for Lease {
    /// The session is over: no new call, and calls in flight end.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for stream in self.shared.open.lock().unwrap_or_else(|p| p.into_inner()).values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(200));
    }
}

/// An answer of the proxy's own, in the shape every provider's client reads as an error.
fn answer(client: &mut TcpStream, status: u16, message: &str) {
    let body = serde_json::json!({ "type": "error", "error": { "type": "invalid_request_error", "message": format!("{}: {message}", crate::NAME) } }).to_string();
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        _ => "Service Unavailable",
    };
    let _ = write!(client, "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
}

struct Asked {
    method: String,
    path: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

/// Read one request, bounded in size and in time. An answer when it is not one to pass on.
fn read_request(client: &mut TcpStream) -> std::result::Result<Asked, (u16, &'static str)> {
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let end = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if buf.len() > HEAD_MAX {
            return Err((431, "the request's head is too large"));
        }
        match client.read(&mut chunk) {
            Ok(0) | Err(_) => return Err((400, "the request ended before its head")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let mut slots = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Request::new(&mut slots);
    match parsed.parse(&buf[..end]) {
        Ok(httparse::Status::Complete(_)) => {}
        _ => return Err((400, "the request's head is not HTTP")),
    }
    let (Some(method), Some(path)) = (parsed.method, parsed.path) else { return Err((400, "the request names no method or path")) };
    let headers: Vec<(String, Vec<u8>)> = parsed.headers.iter().map(|h| (h.name.to_ascii_lowercase(), h.value.to_vec())).collect();
    let has = |name: &str| headers.iter().any(|(n, _)| n == name);
    if has("upgrade") {
        // Codex asks for a WebSocket first, and falls back to plain calls when refused
        return Err((400, "no upgrade is offered: send the call as a plain request"));
    }
    if has("transfer-encoding") {
        return Err((411, "a request names its length"));
    }
    let length = match headers.iter().find(|(n, _)| n == "content-length") {
        Some((_, v)) => match std::str::from_utf8(v).ok().and_then(|v| v.trim().parse::<usize>().ok()) {
            Some(n) => n,
            None => return Err((400, "the request's length is not a number")),
        },
        None => 0,
    };
    if length > BODY_MAX {
        return Err((413, "the request is larger than a model call needs"));
    }
    if !path.starts_with('/') {
        return Err((400, "the request's path is not a path"));
    }
    let mut body = buf[end..].to_vec();
    if body.len() > length {
        return Err((400, "the request is longer than it says"));
    }
    body.reserve(length - body.len());
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        match client.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => return Err((400, "the request ended before its body")),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(Asked { method: method.to_string(), path: path.to_string(), headers, body })
}

/// One call, from the body's request to the provider's answer.
fn call(shared: &Shared, mut client: TcpStream, id: u64) {
    let _ = client.set_read_timeout(Some(PATIENCE));
    let _ = client.set_write_timeout(Some(WRITE_PATIENCE));
    let ask = &shared.ask;
    let asked = match read_request(&mut client) {
        Ok(asked) => asked,
        Err((status, why)) => {
            answer(&mut client, status, why);
            // read a little of what is left, so that the answer is not lost to a reset
            let _ = client.shutdown(Shutdown::Write);
            let _ = client.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = std::io::copy(&mut (&client).take(1 << 20), &mut std::io::sink());
            return;
        }
    };
    // the stand-in, in the one header the route names, and nowhere a credential would be
    let expected = format!("{}{}", ask.route.scheme, ask.stand_in);
    let given = asked.headers.iter().find(|(n, _)| *n == ask.route.header).map(|(_, v)| v.as_slice());
    if given != Some(expected.as_bytes()) {
        return answer(&mut client, 401, "this proxy takes only the stand-in it gave this session");
    }
    if shared.stop.load(Ordering::SeqCst) {
        return answer(&mut client, 503, "the session is over");
    }
    // only the model's own calls, and nothing in them the proxy cannot count (S4-F2)
    let vetted = readable(&asked.headers, &asked.body).and_then(|json| admitted(ask.route.provider, &asked.method, &asked.path, &json).map(|()| json));
    let json = match vetted {
        Ok(json) => json,
        Err(why) => {
            shared.counts.add("refused", 1);
            journal(shared);
            return answer(&mut client, 403, &why);
        }
    };

    // the most it can cost, held before it is sent
    let (model, output) = meter::asked(ask.route.provider, &asked.path, &json);
    let priced = model.as_deref().and_then(|m| ask.prices.of(m));
    let price: Price = priced.unwrap_or_else(|| ask.prices.most());
    let held = meter::worst(&price, asked.body.len() as u64, output, meter::refers_elsewhere(&json));
    // Reserved and entered as in flight under one lock, after a look at `closing`: `finish`
    // sets `closing` before it takes this lock to charge what is held, so a call is either
    // charged by it or turned away here, and none is sent after the session has ended.
    {
        let mut flying = shared.inflight.lock().unwrap_or_else(|p| p.into_inner());
        if shared.closing.load(Ordering::SeqCst) {
            drop(flying);
            shared.counts.add("refused", 1);
            journal(shared);
            return answer(&mut client, 503, "the session is over: this call is not sent");
        }
        if !ask.ledger.reserve(&ask.session, held) {
            drop(flying);
            shared.counts.add("refused", 1);
            journal(shared);
            return answer(&mut client, 400, "the day's spending ceiling is reached: this call is not sent. A person can raise the ceiling.");
        }
        flying.insert(id, held);
    }
    shared.counts.add("calls", 1);
    if priced.is_none() {
        shared.counts.add("unpriced", 1);
    }

    let mut cost = held;
    let outcome = forward(shared, &asked, &mut client, &price, held);
    let unread = matches!(outcome, Ok(None));
    match outcome {
        Ok(Some(spent)) => cost = spent,
        Ok(None) => {}
        // nothing was answered: no provider bills a call it did not answer
        Err(why) => {
            cost = 0;
            answer(&mut client, 502, &why);
        }
    }
    // settled here only if the session's end did not charge it already
    if shared.inflight.lock().unwrap_or_else(|p| p.into_inner()).remove(&id).is_some() {
        ask.ledger.settle(&ask.session, held, cost);
        shared.counts.add("cost", cost);
        if unread {
            shared.counts.add("unread", 1);
        }
        journal(shared);
    }
}

/// Send the call on and pass the answer back. What it cost when the answer said what it used,
/// or nothing for an answer that is an error; `None` when a call that was answered did not say.
fn forward(shared: &Shared, asked: &Asked, client: &mut TcpStream, price: &Price, held: u64) -> std::result::Result<Option<u64>, String> {
    let ask = &shared.ask;
    let mut request = http::Request::builder().method(asked.method.as_str()).uri(format!("{}{}", ask.route.upstream, asked.path));
    for (name, value) in &asked.headers {
        if !DROPPED.contains(&name.as_str()) {
            request = request.header(name.as_str(), value.as_slice());
        }
    }
    request = request.header(ask.route.header.as_str(), format!("{}{}", ask.route.scheme, ask.credential)).header("accept-encoding", "identity");
    let request = request.body(asked.body.clone()).map_err(|_| "the request could not be put together".to_string())?;
    let response = shared.agent.run(request).map_err(|e| format!("the provider could not be reached: {}", crate::guard::cut(&e.to_string(), std::slice::from_ref(&ask.credential))))?;

    let status = response.status();
    // A non-delta Retry-After (including HTTP dates) must not enable an early retry.
    let retry_after_ms = response.headers().get("retry-after").map(|v| {
        v.to_str().ok().and_then(|v| v.trim().parse::<u64>().ok()).map_or(crate::event::MAX_SAFE, |s| s.saturating_mul(1000))
    });
    let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let mut head = format!("HTTP/1.1 {} {}\r\n", status.as_u16(), status.canonical_reason().unwrap_or(""));
    for (name, value) in response.headers() {
        let name = name.as_str();
        if matches!(name, "connection" | "keep-alive" | "transfer-encoding" | "content-length" | "upgrade" | "trailer") {
            continue;
        }
        if let Ok(value) = value.to_str() {
            head += &format!("{name}: {value}\r\n");
        }
    }
    head += "connection: close\r\n\r\n";
    let mut scan = Scan::new(ask.route.provider, &content_type);
    let mut passing = client.write_all(head.as_bytes()).is_ok();
    let mut reader = response.into_body().into_with_config().limit(ANSWER_MAX).reader();
    let mut chunk = vec![0u8; 64 << 10];
    // the answer is read only if it reached its end (S4-F3)
    let mut clean = false;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        match reader.read(&mut chunk) {
            Ok(0) => {
                clean = true;
                break;
            }
            Err(_) => break,
            Ok(n) => {
                scan.feed(&chunk[..n]);
                // a body that stopped reading is let go; the answer is read to its end, so
                // that what it used is known
                if passing && client.write_all(&chunk[..n]).is_err() {
                    passing = false;
                }
            }
        }
    }
    let _ = client.flush();
    let (usage, answered, refused) = scan.finish_with_signal();
    let code = status.as_u16();
    let reason = match code {
        _ if refused => Some(Reason::PolicyRefusal),
        401 => Some(Reason::AuthenticationRequired),
        429 => Some(Reason::RateLimited),
        // 529 is how Anthropic says it is overloaded
        502..=504 | 529 if clean => Some(Reason::ProviderUnavailable),
        _ => None,
    };
    if reason == Some(Reason::ProviderUnavailable) {
        shared.outages.fetch_add(1, Ordering::SeqCst);
    }
    if let Some(reason) = reason {
        let mut current = shared.outcome.lock().unwrap_or_else(|p| p.into_inner());
        if current.is_none_or(|s| s.reason != Reason::PolicyRefusal) {
            *current = Some(ProviderStop { reason, retry_after_ms });
        }
    }
    // charged as the dearer of the model named and the model that says it answered
    let answered = answered.map(|m| ask.prices.of(&m).unwrap_or_else(|| ask.prices.most()));
    let price = answered.map_or(*price, |a| meter::dearer(price, &a));
    let price = &price;
    if !status.is_success() {
        return Ok(Some(usage.map_or(0, |u| u.cost(price).min(held))));
    }
    let usage = usage.filter(|_| clean);
    Ok(usage.map(|usage| {
        shared.counts.add("input", usage.input);
        shared.counts.add("output", usage.output);
        shared.counts.add("cache_read", usage.cache_read);
        shared.counts.add("cache_write", usage.cache_write);
        usage.cost(price)
    }))
}

/// What was counted so far, written where a node that starts again finds it.
fn journal(shared: &Shared) {
    let Some(path) = shared.ask.journal.as_ref().and_then(|j| j.lock().unwrap_or_else(|p| p.into_inner()).clone()) else { return };
    let Ok(text) = serde_json::to_string(&shared.counts.all()) else { return };
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// What a journal says, for a session a node that stopped left open.
pub fn read_journal(path: &std::path::Path) -> Option<BTreeMap<String, u64>> {
    let bytes = std::fs::read(path).ok().filter(|b| b.len() < 64 << 10)?;
    let all: BTreeMap<String, u64> = serde_json::from_slice(&bytes).ok()?;
    Some(all.into_iter().filter(|(name, _)| crate::agent::name_ok(name)).take(32).map(|(n, v)| (n, v.min(crate::event::MAX_SAFE))).collect())
}

/// S4-F2: is this a call a model session makes, and one whose whole cost the proxy counts?
/// Only these go to the provider, and only after this does the credential go on. The list is
/// what the three harnesses were seen to ask for (`POST /v1/messages?beta=true`, `POST
/// /v1/responses`, `POST /v1beta/models/<m>:streamGenerateContent?alt=sse`), with the other
/// form of each the same client makes, and nothing else of the provider's API: no batch, no
/// file, no key, no stored response.
pub fn admitted(provider: Provider, method: &str, path: &str, body: &serde_json::Value) -> std::result::Result<(), String> {
    if method != "POST" {
        return Err(format!("{method} is not a call a model session makes"));
    }
    // nothing that a server could read as another place: no encoding, no dot segment, no
    // control character or space
    if !path.bytes().all(|b| b.is_ascii_graphic()) || path.contains('%') || path.contains("..") || path.contains("//") || path.contains('#') {
        return Err("the path holds what no model call needs".into());
    }
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let fits = match provider {
        Provider::Anthropic => matches!(route, "/v1/messages" | "/v1/messages/count_tokens") && matches!(query, "" | "beta=true"),
        Provider::Openai => matches!(route, "/v1/responses" | "/v1/chat/completions") && query.is_empty(),
        Provider::Gemini => {
            let call = route.strip_prefix("/v1beta/models/").and_then(|rest| rest.split_once(':'));
            let named = call.is_some_and(|(model, verb)| {
                !model.is_empty() && !model.starts_with('.') && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) && matches!(verb, "generateContent" | "streamGenerateContent" | "countTokens")
            });
            named && matches!(query, "" | "alt=sse")
        }
    };
    if !fits {
        return Err(format!("{route} is not a call a model session makes: only the model's own calls go through this proxy"));
    }
    uncounted(provider, body).map_or(Ok(()), |what| Err(format!("{what} makes the provider do work this proxy does not count, and is not sent")))
}

/// The body of a call, when the proxy reads in it what the provider will: plain JSON, one
/// object, no name given twice. Anything else could hide from `admitted` and from the ceiling
/// what the provider would then act on, so it is refused and never taken for an empty call.
fn readable(headers: &[(String, Vec<u8>)], body: &[u8]) -> std::result::Result<serde_json::Value, String> {
    if headers.iter().any(|(n, v)| n == "content-encoding" && !v.trim_ascii().eq_ignore_ascii_case(b"identity")) {
        return Err("the body is compressed or encoded, so this proxy cannot check it: send plain JSON".into());
    }
    match serde_json::from_slice::<Once>(body) {
        Ok(Once(json)) if json.is_object() => Ok(json),
        Ok(_) => Err("the body is not a JSON object, so this proxy cannot check it".into()),
        Err(why) => Err(format!("the body is not JSON this proxy can check: {why}")),
    }
}

/// JSON in which no object names a member twice. `serde_json` keeps the last of two and a
/// provider may keep the first, so such a body can say one thing here and another there.
struct Once(serde_json::Value);

impl<'de> serde::Deserialize<'de> for Once {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        struct Reader;
        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = Once;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> std::result::Result<Once, E> {
                Ok(Once(serde_json::Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> std::result::Result<Once, E> {
                Ok(Once(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> std::result::Result<Once, E> {
                Ok(Once(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> std::result::Result<Once, E> {
                Ok(Once(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> std::result::Result<Once, E> {
                Ok(Once(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> std::result::Result<Once, E> {
                Ok(Once(v.into()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Once, A::Error> {
                let mut items = Vec::new();
                while let Some(Once(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Once(items.into()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<Once, A::Error> {
                let mut members = serde_json::Map::new();
                while let Some((name, Once(member))) = map.next_entry::<String, Once>()? {
                    if members.insert(name, member).is_some() {
                        return Err(serde::de::Error::custom("an object names a member twice"));
                    }
                }
                Ok(Once(members.into()))
            }
        }
        from.deserialize_any(Reader)
    }
}

/// What in an allowed call makes the provider do work, or spend, that its answer's usage does
/// not show: a tool that runs at the provider, a deferred or background run, a stored prompt,
/// a dearer mode.
fn uncounted(provider: Provider, body: &serde_json::Value) -> Option<String> {
    let tools = body["tools"].as_array().cloned().unwrap_or_default();
    match provider {
        Provider::Anthropic => {
            for key in ["mcp_servers", "container"] {
                if !body[key].is_null() {
                    return Some(format!("\"{key}\""));
                }
            }
            if body["speed"].as_str().is_some_and(|s| s != "standard") {
                return Some("a speed other than standard".into());
            }
            // a tool of the harness's own has no type, or "custom"; Anthropic's tools that run
            // on the caller's side are typed by name; any other typed tool runs at Anthropic
            let caller_side = ["custom", "bash_", "text_editor_", "computer_", "memory_"];
            tools.iter().find_map(|t| match t["type"].as_str() {
                None => None,
                Some(kind) if caller_side.iter().any(|c| kind == *c || (c.ends_with('_') && kind.starts_with(c))) => None,
                Some(kind) => Some(format!("the server tool {kind}")),
            })
        }
        Provider::Openai => {
            if body["background"].as_bool() == Some(true) {
                return Some("a background run".into());
            }
            for key in ["prompt", "web_search_options"] {
                if !body[key].is_null() {
                    return Some(format!("\"{key}\""));
                }
            }
            if body["service_tier"].as_str().is_some_and(|t| !matches!(t, "auto" | "default")) {
                return Some("a service tier other than the default".into());
            }
            let caller_side = ["function", "custom", "local_shell", "shell", "apply_patch"];
            tools.iter().find_map(|t| match t["type"].as_str() {
                Some(kind) if caller_side.contains(&kind) => None,
                kind => Some(format!("the tool {}", kind.unwrap_or("with no type"))),
            })
        }
        Provider::Gemini => tools.iter().find_map(|t| {
            let keys: Vec<&String> = t.as_object().map(|m| m.keys().collect()).unwrap_or_default();
            keys.into_iter().find(|k| !matches!(k.as_str(), "functionDeclarations" | "function_declarations")).map(|k| format!("the tool {k}"))
        }),
    }
}

/// Standard RFC 6749 OAuth token bundle stored as JSON in a vault.
/// When a vault secret is stored in this shape, `resolve_secret` extracts `access_token`
/// and automatically refreshes it via `refresh_token` + `token_endpoint` when within
/// 60 seconds of `expires_at` (Unix epoch milliseconds), saving the updated bundle back
/// to the originating vault.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OAuthSecret {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Expiration timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

const REFRESH_SKEW_MS: u64 = 60_000;
const REFRESH_BODY_MAX: u64 = 64 << 10;

fn form_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Resolve a model credential from the store, transparently refreshing an RFC 6749
/// `OAuthSecret` JSON bundle if it is within 60 seconds of `expires_at`. Plain string
/// credentials (API keys, setup tokens) are returned trimmed as-is.
pub fn resolve_secret(store: &crate::store::Store, name: &str, now_ms: u64) -> Result<String> {
    let (bytes, vault) = store.load_secret_from(name)?;
    let raw = String::from_utf8(bytes).map_err(|_| Error::Bad(format!("the secret \"{name}\" is not text")))?;
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return Ok(trimmed.to_string());
    }
    let Ok(mut oauth) = serde_json::from_str::<OAuthSecret>(trimmed) else {
        return Ok(trimmed.to_string());
    };
    if oauth.access_token.trim().is_empty() {
        return Err(Error::Bad(format!("the OAuth secret \"{name}\" has an empty access_token")));
    }
    let needs_refresh = oauth.expires_at.is_some_and(|exp| now_ms.saturating_add(REFRESH_SKEW_MS) >= exp);
    if !needs_refresh {
        return Ok(oauth.access_token);
    }
    let Some(refresh_token) = oauth.refresh_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string) else {
        return Err(Error::Bad(format!("the OAuth secret \"{name}\" has expired and carries no refresh_token")));
    };
    let Some(endpoint) = oauth.token_endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string) else {
        return Err(Error::Bad(format!("the OAuth secret \"{name}\" has expired and names no token_endpoint")));
    };
    if !crate::registry::url_ok(&endpoint) {
        return Err(Error::Bad(format!("the OAuth secret \"{name}\" has an invalid token_endpoint")));
    }

    let mut form = format!("grant_type=refresh_token&refresh_token={}", form_encode(&refresh_token));
    if let Some(client_id) = oauth.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        form.push_str("&client_id=");
        form.push_str(&form_encode(client_id));
    }
    if let Some(resource) = oauth.resource.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        form.push_str("&resource=");
        form.push_str(&form_encode(resource));
    }

    let secrets_to_scrub: Vec<String> = [Some(oauth.access_token.clone()), Some(refresh_token.clone())]
        .into_iter()
        .flatten()
        .filter(|s| s.len() >= crate::guard::VALUE_MIN)
        .collect();

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();

    let response = agent
        .post(&endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .send(form.as_bytes())
        .map_err(|e| Error::Bad(crate::guard::cut(&format!("refreshing OAuth secret \"{name}\" failed: {e}"), &secrets_to_scrub)))?;

    let status = response.status().as_u16();
    let body = response
        .into_body()
        .with_config()
        .limit(REFRESH_BODY_MAX)
        .read_to_string()
        .map_err(|e| Error::Bad(crate::guard::cut(&format!("reading refresh response for \"{name}\" failed: {e}"), &secrets_to_scrub)))?;

    if !(200..=299).contains(&status) {
        return Err(Error::Bad(format!("refreshing OAuth secret \"{name}\" was rejected with HTTP {status}")));
    }

    let parsed: serde_json::Value = serde_json::from_str(&body).map_err(|_| Error::Bad(format!("refresh response for \"{name}\" was not valid JSON")))?;
    let Some(new_access) = parsed["access_token"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(Error::Bad(format!("refresh response for \"{name}\" did not include an access_token")));
    };
    oauth.access_token = new_access.to_string();
    if let Some(new_refresh) = parsed["refresh_token"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        oauth.refresh_token = Some(new_refresh.to_string());
    }
    if let Some(expires_in) = parsed["expires_in"].as_u64() {
        oauth.expires_at = Some(now_ms.saturating_add(expires_in.saturating_mul(1000)));
    } else if let Some(expires_at) = parsed["expires_at"].as_u64() {
        oauth.expires_at = Some(expires_at);
    }

    let updated = serde_json::to_vec_pretty(&oauth).map_err(|e| Error::Bad(format!("serializing refreshed OAuth secret \"{name}\": {e}")))?;
    vault.save(name, &updated)?;
    Ok(oauth.access_token)
}
