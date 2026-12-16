//! The surface: one page on this machine that shows the three views of `views.rs`, and the
//! server that hands it them. Read-only: no request writes, undoes, wakes or steers anything.
//! Where an action exists as a command, the page shows the command.
//!
//! The server listens on 127.0.0.1 only. A request whose `Host` is not this server's own, or
//! that carries an `Origin` other than its own, is refused before it is read, as the kernel's
//! own server does: so a page elsewhere in the browser cannot read the swarm through it, by a
//! cross-origin request or by a name rebound to this address. Only `GET` and `HEAD` are
//! answered. Connections are held as the kernel's server holds them (`serve::Capped`): a
//! client that connects and says nothing is let go after a few seconds, none lives long,
//! and every answer ends its connection. The page, its script, its style and its icons are compiled into the binary and
//! served by fixed names; nothing is served by a path taken from a request. The views read the
//! swarm's folder and nothing of the state folder.
//!
//! Step 5: the first write path, and only when the surface is started for a person
//! (`Surface::start_for`). Then a person answers held actions and undoes actions from the page,
//! on their own authority, which is reachable from a browser. So:
//! - a token is made at launch, held in this process's memory and nowhere else, and printed
//!   once as the address `/enter/<token>`. Used once, it is spent, and the page is given a
//!   second secret as a cookie, `HttpOnly` and `SameSite=Strict`. A copy of the address in a
//!   browser's history opens nothing;
//! - a write is a `POST` to one of two fixed paths, with that cookie, an `Origin` that is
//!   exactly this server's, and a JSON body. Every other `POST`, and every write when the
//!   surface was started without a person, is refused before it is read;
//! - an answer names the hold and the hash of what the page showed, and the kernel refuses it
//!   if that is not what the action asks for. An undo names only an action an outbox carried.
//!   A promote (part 3) loosens one kind, only to the tier its record proposed (step 6a).
//!
//! The writes are made by a thread of their own that opens the swarm with its keys; the views'
//! thread still reads no key.

use crate::views::View;
use crate::{Error, Result};
use axum::extract::{Path as UrlPath, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::{header, HeaderValue, Method, StatusCode};
use serde_json::Value;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

const PAGE: &str = include_str!("surface/index.html");
const SCRIPT: &str = include_str!("surface/app.js");
const STYLE: &str = include_str!("surface/app.css");
const ICONS: &str = include_str!("surface/icons.svg");

/// What every answer says about itself. The page runs only its own script and style, loads
/// nothing from elsewhere, and cannot be framed.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// What the page asks for.
pub enum Ask {
    Pulse,
    Map,
    Trace(String),
    /// Step 5: the actions this node held, as cards.
    Cards,
}

/// Step 5: a write a person makes from the page.
enum Write {
    Answer { hold: String, say: crate::holds::Say, shown: String },
    Undo { act: String },
    Promote { outbox: String, kind: String, tier: crate::holds::Tier },
}

type WriteJob = (Write, tokio::sync::oneshot::Sender<std::result::Result<Value, String>>);

/// Step 5: the write path's secrets. Both are 32 random bytes in hex, in memory only.
struct Writes {
    /// The launch token, until it is used.
    launch: std::sync::Mutex<Option<String>>,
    /// The cookie the page was given for it.
    cookie: std::sync::Mutex<Option<String>>,
    jobs: Sender<WriteJob>,
}

const COOKIE: &str = "ekip_surface";

fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| Error::Bad(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Equal, in a time that does not depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

type Job = (Ask, tokio::sync::oneshot::Sender<std::result::Result<Value, String>>);

/// A surface that is being served. Dropping it stops it.
pub struct Surface {
    /// The page's address.
    pub url: String,
    /// Step 5: for a surface started for a person, the address that opens its write path,
    /// once. Printed to the person and nowhere else.
    pub enter: Option<String>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[derive(Clone)]
struct Door {
    hosts: Arc<[String; 2]>,
    origins: Arc<[String; 2]>,
    views: Sender<Job>,
    writes: Option<Arc<Writes>>,
}

impl Surface {
    /// Step 5: the surface, with a write path for `person` (a key name on this node, a person
    /// who holds root): answers to held actions, and undoes of actions. See the module's notes.
    pub fn start_for(folder: &Path, node: Option<&str>, port: Option<u16>, person: &str) -> Result<Surface> {
        let (tx, rx) = mpsc::channel::<WriteJob>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String>>();
        let (dir, person, target_node) = (folder.to_path_buf(), person.to_string(), node.map(String::from));
        std::thread::Builder::new()
            .name("writes".into())
            .spawn(move || {
                let opened = crate::Kernel::open(&dir).and_then(|k| {
                    let me = k.session_as(&person)?;
                    let who = me.id();
                    k.tx(|| {
                        if k.person_record(&who)?.is_none() {
                            return Err(Error::Bad(format!("\"{person}\" is not a person: only a person answers or undoes actions from the surface")));
                        }
                        if k.grant_for(&who, crate::What::Root, None, false)?.is_none() {
                            return Err(Error::Bad(format!("\"{person}\" holds no root grant: answering or undoing actions from the surface takes a root grant")));
                        }
                        Ok(())
                    })?;
                    let own = k.node();
                    if let Some(ref wanted) = target_node {
                        if wanted != &own {
                            return Err(Error::Bad(format!("--as cannot be combined with --node {wanted}: writes apply to this node ({own}), not another node's holds")));
                        }
                    }
                    Ok((k, own))
                });
                let (k, own) = match opened {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(own));
                while let Ok((write, reply)) = rx.recv() {
                    let done = k.session_as(&person).and_then(|me| match write {
                        Write::Answer { hold, say, shown } => {
                            // a yes from the page only for a body the page was given whole (S5P2-F2)
                            if say == crate::holds::Say::Yes {
                                let card = k.cards(k.now())?.into_iter().find(|c| c.hold == hold);
                                if let Some(c) = card.as_ref().filter(|c| !c.whole) {
                                    return Err(Error::Bad(format!(
                                        "this action's body ({} bytes) was not shown whole here, so it is not approved from the page: read it with `{n} fetch {} --as <you>`, then answer with `{n} answer {} yes --as <you>`. A no is possible here",
                                        c.size, c.act, c.hold, n = crate::NAME
                                    )));
                                }
                                // C2: nor one whose referred items, what it sends, were not
                                if let Some(r) = card.as_ref().and_then(|c| c.refs.iter().find(|r| !r.whole)) {
                                    let c = card.as_ref().expect("found above");
                                    return Err(Error::Bad(format!(
                                        "this action sends {} ({} bytes), which was not shown whole here, so it is not approved from the page: read it with `{n} fetch {} --as <you>`, then answer with `{n} answer {} yes --as <you>`. A no is possible here",
                                        r.id, r.size, r.id, c.hold, n = crate::NAME
                                    )));
                                }
                            }
                            me.answer(&hold, say, &shown).map(|id| serde_json::json!({ "answer": id }))
                        }
                        Write::Undo { act } => {
                            // only an action an outbox carried: the page's undo is no wider than its cards
                            if !k.cards(k.now())?.iter().any(|c| c.act == act) {
                                return Err(Error::Bad("only an action an outbox carried is undone from the page".into()));
                            }
                            me.undo(&act).map(|e| serde_json::json!({ "undo": e.id }))
                        }
                        Write::Promote { outbox, kind, tier } => {
                            // step 6a (S5P3-B3): the page loosens a kind only to the tier its
                            // record earned as a proposal. The command line still may loosen at will
                            let proposal = k.kinds(k.now())?.into_iter().find(|c| c.outbox == outbox && c.kind == kind).and_then(|c| c.proposal);
                            if proposal != Some(tier) {
                                return Err(Error::Bad(format!(
                                    "the page loosens a kind only to the tier its record proposed, and {kind} has {}: a person may still loosen it with `{} promote {outbox} {kind} --to {} --as <you>`",
                                    proposal.map_or("no proposal".to_string(), |p| format!("proposed {}", p.as_str())),
                                    crate::NAME,
                                    tier.as_str()
                                )));
                            }
                            me.promote(&outbox, &kind, tier).map(|id| serde_json::json!({ "promote": id }))
                        }
                    });
                    let _ = reply.send(done.map_err(|e| e.to_string()));
                }
            })
            .map_err(Error::Io)?;
        let own = ready_rx.recv().map_err(|e| Error::Bad(e.to_string()))??;
        let launch = random_hex()?;
        let writes = Arc::new(Writes { launch: std::sync::Mutex::new(Some(launch.clone())), cookie: std::sync::Mutex::new(None), jobs: tx });
        let mut surface = Surface::serve(folder, Some(node.unwrap_or(&own)), port, Some(writes))?;
        surface.enter = Some(format!("{}enter/{launch}", surface.url));
        Ok(surface)
    }

    /// Serve the views of the swarm in `folder` on 127.0.0.1, on `port` or one the system
    /// picks. The swarm is opened once, by a thread that owns it; each request is answered from
    /// the files as they are then, so the page follows a running node by asking again.
    pub fn start(folder: &Path, node: Option<&str>, port: Option<u16>) -> Result<Surface> {
        Surface::serve(folder, node, port, None)
    }

    fn serve(folder: &Path, node: Option<&str>, port: Option<u16>, writes: Option<Arc<Writes>>) -> Result<Surface> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port.unwrap_or(0)))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();

        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let (folder, node) = (folder.to_path_buf(), node.map(String::from));
        std::thread::Builder::new()
            .name("views".into())
            .spawn(move || {
                let view = match View::open(&folder, node.as_deref()) {
                    Ok(view) => view,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                while let Ok((ask, reply)) = rx.recv() {
                    let answer = match ask {
                        Ask::Pulse => view.pulse(60),
                        Ask::Map => view.map(),
                        Ask::Trace(wake) => view.trace(&wake),
                        Ask::Cards => {
                            let now = crate::kernel::wall_clock();
                            view.k.cards(now).and_then(|c| Ok(serde_json::json!({ "cards": c, "kinds": view.k.kinds(now)? })))
                        }
                    };
                    let _ = reply.send(answer.map_err(|e| e.to_string()));
                }
            })
            .map_err(Error::Io)?;
        ready_rx.recv().map_err(|e| Error::Bad(e.to_string()))??;

        let door = Door {
            hosts: Arc::new([format!("127.0.0.1:{port}"), format!("localhost:{port}")]),
            origins: Arc::new([format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")]),
            views: tx,
            writes,
        };
        let app = router(door);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().thread_name("surface").build()?;
        runtime.spawn(async move {
            // the kernel's server's own limits: a place per connection, a few seconds to say
            // something, a short life, and every answer ends its connection
            let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
            let _ = axum::serve(crate::serve::Capped::new(listener), app).await;
        });
        Ok(Surface { url: format!("http://127.0.0.1:{port}/"), enter: None, runtime: Some(runtime) })
    }
}

fn router(door: Door) -> axum::Router {
    use axum::routing::get;
    axum::Router::new()
        .route("/", get(|| async { asset(PAGE, "text/html; charset=utf-8") }))
        .route("/app.js", get(|| async { asset(SCRIPT, "text/javascript; charset=utf-8") }))
        .route("/app.css", get(|| async { asset(STYLE, "text/css; charset=utf-8") }))
        .route("/icons.svg", get(|| async { asset(ICONS, "image/svg+xml") }))
        .route("/api/pulse", get(|State(door): State<Door>| async move { ask(&door, Ask::Pulse).await }))
        .route("/api/map", get(|State(door): State<Door>| async move { ask(&door, Ask::Map).await }))
        .route("/api/trace/{wake}", get(|State(door): State<Door>, UrlPath(wake): UrlPath<String>| async move { trace(&door, wake).await }))
        .route("/api/cards", get(|State(door): State<Door>, headers: http::HeaderMap| async move { cards(&door, &headers).await }))
        .route("/enter/{token}", get(|State(door): State<Door>, UrlPath(token): UrlPath<String>| async move { enter(&door, &token) }))
        .route("/api/answer", axum::routing::post(|State(door): State<Door>, body: axum::body::Bytes| async move { answer(&door, &body).await }))
        .route("/api/promote", axum::routing::post(|State(door): State<Door>, body: axum::body::Bytes| async move { promote(&door, &body).await }))
        .route("/api/undo", axum::routing::post(|State(door): State<Door>, body: axum::body::Bytes| async move { undo(&door, &body).await }))
        .fallback(|| async { refuse(StatusCode::NOT_FOUND, "nothing here") })
        .layer(axum::middleware::from_fn_with_state(door.clone(), guard))
        .with_state(door)
}

fn harden(mut response: Response) -> Response {
    let h = response.headers_mut();
    h.insert(header::CONNECTION, HeaderValue::from_static("close"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    response
}

fn asset(body: &'static str, kind: &'static str) -> Response {
    harden(([(header::CONTENT_TYPE, kind)], body).into_response())
}

fn refuse(status: StatusCode, why: &'static str) -> Response {
    harden((status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], format!("{why}\n")).into_response())
}

/// The paths a person writes through, when the surface was started for one.
const WRITES: [&str; 3] = ["/api/answer", "/api/undo", "/api/promote"];

/// Before anything else: the method, the host, the origin, and for a write the cookie.
async fn guard(State(door): State<Door>, request: Request, next: Next) -> Response {
    let write = request.method() == Method::POST && door.writes.is_some() && WRITES.contains(&request.uri().path());
    if request.method() != Method::GET && request.method() != Method::HEAD && !write {
        let mut refused = refuse(StatusCode::METHOD_NOT_ALLOWED, "this server is read-only, but for a person's answers when started for one");
        refused.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return refused;
    }
    // a HEAD of the launch address would spend it unseen (S5P2-B1)
    if request.method() == Method::HEAD && request.uri().path().starts_with("/enter/") {
        let mut refused = refuse(StatusCode::METHOD_NOT_ALLOWED, "the launch address is opened, not looked at");
        refused.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET"));
        return refused;
    }
    if write {
        // a write comes from this server's own page: its exact origin, which is http:// and
        // the request's own Host, said, and its cookie. localhost and 127.0.0.1 are two
        // origins (S5P2-B2)
        let origin = request.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok());
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok());
        let own = host.map(|h| format!("http://{h}"));
        if !origin.is_some_and(|origin| own.as_deref() == Some(origin) && door.origins.iter().any(|o| o == origin)) {
            return refuse(StatusCode::FORBIDDEN, "a write names this server as its origin");
        }
        if !request.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json")) {
            return refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "a write is JSON");
        }
        if !door.writes.as_ref().is_some_and(|w| cookie_ok(w, request.headers())) {
            return refuse(StatusCode::UNAUTHORIZED, "open the address the surface printed at its start, once, to answer from this browser");
        }
    }
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok());
    if !host.is_some_and(|host| door.hosts.iter().any(|own| own == host)) {
        return refuse(StatusCode::FORBIDDEN, "this server answers only to its own address");
    }
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        if !origin.to_str().is_ok_and(|origin| door.origins.iter().any(|own| own == origin)) {
            return refuse(StatusCode::FORBIDDEN, "requests from another origin are refused");
        }
    }
    // a browser says when a request was made by a page of another site, even with no Origin
    if request.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok()).is_some_and(|site| site == "cross-site" || site == "same-site") {
        return refuse(StatusCode::FORBIDDEN, "requests from another site are refused");
    }
    next.run(request).await
}

async fn ask(door: &Door, what: Ask) -> Response {
    let (reply, answer) = tokio::sync::oneshot::channel();
    if door.views.send((what, reply)).is_err() {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "the views have stopped");
    }
    match answer.await {
        Ok(Ok(value)) => harden(([(header::CONTENT_TYPE, "application/json")], value.to_string()).into_response()),
        Ok(Err(why)) => harden((StatusCode::UNPROCESSABLE_ENTITY, [(header::CONTENT_TYPE, "application/json")], serde_json::json!({ "error": why }).to_string()).into_response()),
        Err(_) => refuse(StatusCode::SERVICE_UNAVAILABLE, "the views have stopped"),
    }
}

async fn trace(door: &Door, wake: String) -> Response {
    // the start of a wake's id, in hex: anything else is not looked up
    if wake.is_empty() || wake.len() > 64 || !wake.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return refuse(StatusCode::BAD_REQUEST, "a session is named by the start of its wake's id");
    }
    ask(door, Ask::Trace(wake)).await
}

/// Does the request carry the cookie this surface gave out for its launch token?
fn cookie_ok(writes: &Writes, headers: &http::HeaderMap) -> bool {
    let Some(given) = writes.cookie.lock().unwrap_or_else(|p| p.into_inner()).clone() else { return false };
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).filter_map(|kv| kv.trim().split_once('=')).any(|(name, value)| name == COOKIE && same(value, &given))
}

/// The launch token, swapped once for a cookie.
fn enter(door: &Door, token: &str) -> Response {
    let Some(writes) = &door.writes else { return refuse(StatusCode::NOT_FOUND, "nothing here") };
    let mut launch = writes.launch.lock().unwrap_or_else(|p| p.into_inner());
    if !launch.as_deref().is_some_and(|t| same(t, token)) {
        return refuse(StatusCode::FORBIDDEN, "this address was used already, or is not this surface's");
    }
    let Ok(secret) = random_hex() else { return refuse(StatusCode::INTERNAL_SERVER_ERROR, "no randomness") };
    *launch = None;
    *writes.cookie.lock().unwrap_or_else(|p| p.into_inner()) = Some(secret.clone());
    let mut response = refuse(StatusCode::SEE_OTHER, "to the page");
    let h = response.headers_mut();
    h.insert(header::LOCATION, HeaderValue::from_static("/"));
    if let Ok(v) = HeaderValue::from_str(&format!("{COOKIE}={secret}; Path=/; HttpOnly; SameSite=Strict")) {
        h.insert(header::SET_COOKIE, v);
    }
    response
}

async fn cards(door: &Door, headers: &http::HeaderMap) -> Response {
    let (reply, answer) = tokio::sync::oneshot::channel();
    if door.views.send((Ask::Cards, reply)).is_err() {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "the views have stopped");
    }
    let answering = door.writes.as_ref().is_some_and(|w| cookie_ok(w, headers));
    match answer.await {
        Ok(Ok(both)) => harden(([(header::CONTENT_TYPE, "application/json")], serde_json::json!({ "cards": both["cards"], "kinds": both["kinds"], "answering": answering }).to_string()).into_response()),
        Ok(Err(why)) => harden((StatusCode::UNPROCESSABLE_ENTITY, [(header::CONTENT_TYPE, "application/json")], serde_json::json!({ "error": why }).to_string()).into_response()),
        Err(_) => refuse(StatusCode::SERVICE_UNAVAILABLE, "the views have stopped"),
    }
}

async fn write(door: &Door, w: Write) -> Response {
    let Some(writes) = &door.writes else { return refuse(StatusCode::NOT_FOUND, "nothing here") };
    let (reply, answer) = tokio::sync::oneshot::channel();
    if writes.jobs.send((w, reply)).is_err() {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "the writes have stopped");
    }
    match answer.await {
        Ok(Ok(value)) => harden(([(header::CONTENT_TYPE, "application/json")], value.to_string()).into_response()),
        Ok(Err(why)) => harden((StatusCode::UNPROCESSABLE_ENTITY, [(header::CONTENT_TYPE, "application/json")], serde_json::json!({ "error": why }).to_string()).into_response()),
        Err(_) => refuse(StatusCode::SERVICE_UNAVAILABLE, "the writes have stopped"),
    }
}

fn hex64(v: &Value, name: &str) -> Option<String> {
    v.get(name).and_then(Value::as_str).filter(|s| crate::event::is_hash(s)).map(String::from)
}

async fn answer(door: &Door, body: &[u8]) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(body) else { return refuse(StatusCode::BAD_REQUEST, "a write is JSON") };
    let say = match v.get("say").and_then(Value::as_str) {
        Some("yes") => crate::holds::Say::Yes,
        Some("no") => crate::holds::Say::No,
        _ => return refuse(StatusCode::BAD_REQUEST, "say is yes or no"),
    };
    let (Some(hold), Some(shown)) = (hex64(&v, "hold"), hex64(&v, "shown")) else { return refuse(StatusCode::BAD_REQUEST, "an answer names a hold and the hash of what was shown") };
    write(door, Write::Answer { hold, say, shown }).await
}

async fn undo(door: &Door, body: &[u8]) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(body) else { return refuse(StatusCode::BAD_REQUEST, "a write is JSON") };
    let Some(act) = hex64(&v, "act") else { return refuse(StatusCode::BAD_REQUEST, "an undo names an action") };
    write(door, Write::Undo { act }).await
}

async fn promote(door: &Door, body: &[u8]) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(body) else { return refuse(StatusCode::BAD_REQUEST, "a write is JSON") };
    let tier = v.get("tier").and_then(Value::as_str).and_then(crate::holds::Tier::parse);
    let kind = v.get("kind").and_then(Value::as_str).filter(|k| crate::event::label_ok(k, 64)).map(String::from);
    let (Some(outbox), Some(kind), Some(tier)) = (hex64(&v, "outbox"), kind, tier) else { return refuse(StatusCode::BAD_REQUEST, "a promote names an outbox, a kind and a tier") };
    write(door, Write::Promote { outbox, kind, tier }).await
}
