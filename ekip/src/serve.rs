//! The long-running kernel process: one thread that owns the node, and beside it the MCP
//! server agents call.
//!
//! The server is Streamable HTTP on 127.0.0.1, on a port the operating system picks. It is
//! stateless: each request stands alone, and there is no MCP session to keep. A request must
//! carry `Authorization: Bearer <token>`, and the token must be that of a session the node has
//! open: anything else is answered 401 before the request is read as MCP. The token alone says
//! which agent is calling. Every tool call is handed to the node's thread and answered there,
//! so calls, wakes and the log are one sequence and never race.

use crate::body::Body;
use crate::kernel::{Kernel, Setup};
use crate::node::{token_hash, Clock, Node, Note, Options, Reply, Tokens};
use crate::tools;
use crate::{Error, Result, NAME};
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

/// How often the node looks at the log and at its sessions when nothing calls it. This is the
/// kernel polling so that agents do not: a person's command line writes the files directly, and
/// a body ends without telling anyone.
const IDLE: Duration = Duration::from_millis(200);
/// How much of a request with no token of an open session is taken off its connection before
/// it is refused. Nothing of it is read as anything.
const REFUSED_BODY_MAX: usize = 64 * 1024;
/// How long the server waits for that body.
const REFUSED_WAIT: Duration = Duration::from_millis(200);
/// How many connections the server holds at once. One more waits to be taken: any program on
/// this machine can connect, a sealed body among them, and each connection is a descriptor
/// and a task of the node's.
pub const CONNECTIONS_MAX: usize = 64;

/// The listener, taking a connection only when the server has a place for it.
pub(crate) struct Capped {
    inner: tokio::net::TcpListener,
    places: Arc<tokio::sync::Semaphore>,
}

impl Capped {
    /// The same limits for another local server of this crate: the surface.
    pub(crate) fn new(inner: tokio::net::TcpListener) -> Capped {
        Capped { inner, places: Arc::new(tokio::sync::Semaphore::new(CONNECTIONS_MAX)) }
    }
}

/// How long a connection has to send its first byte, and how long it may live at all. A
/// request and its answer take milliseconds; a connection that says nothing, or sends a
/// byte now and then, or does not read its answer, holds one of the server's places, and a
/// sealed body may open as many as it likes.
const FIRST_BYTE: Duration = Duration::from_secs(4);
const CONNECTION_LIFE: Duration = Duration::from_secs(20);

/// A connection and its place, which is given back when the connection is dropped. It is
/// dropped when it has gone on too long: reading or writing then fails, and the server lets go.
pub(crate) struct Placed {
    stream: tokio::net::TcpStream,
    _place: tokio::sync::OwnedSemaphorePermit,
    born: tokio::time::Instant,
    spoke: bool,
    timer: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl Placed {
    /// Is this connection past its time? If not, the caller is woken when it will be.
    fn over(&mut self, cx: &mut std::task::Context<'_>) -> bool {
        let until = self.born + if self.spoke { CONNECTION_LIFE } else { FIRST_BYTE };
        self.timer.as_mut().reset(until);
        std::future::Future::poll(self.timer.as_mut(), cx).is_ready()
    }
}

impl axum::serve::Listener for Capped {
    type Io = Placed;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Placed, std::net::SocketAddr) {
        // the semaphore is never closed: there is always a place to wait for
        let place = self.places.clone().acquire_owned().await.expect("the server's places are never closed");
        loop {
            match self.inner.accept().await {
                Ok((stream, from)) => return (Placed { stream, _place: place, born: tokio::time::Instant::now(), spoke: false, timer: Box::pin(tokio::time::sleep(FIRST_BYTE)) }, from),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.inner.local_addr()
    }
}

impl tokio::io::AsyncRead for Placed {
    fn poll_read(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match std::pin::Pin::new(&mut this.stream).poll_read(cx, buf) {
            std::task::Poll::Ready(read) => {
                this.spoke |= buf.filled().len() > before;
                std::task::Poll::Ready(read)
            }
            std::task::Poll::Pending if this.over(cx) => std::task::Poll::Ready(Err(std::io::ErrorKind::TimedOut.into())),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl tokio::io::AsyncWrite for Placed {
    fn poll_write(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        match std::pin::Pin::new(&mut this.stream).poll_write(cx, buf) {
            std::task::Poll::Pending if this.over(cx) => std::task::Poll::Ready(Err(std::io::ErrorKind::TimedOut.into())),
            other => other,
        }
    }
    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }
    fn poll_shutdown(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}
const BUSY: Duration = Duration::from_millis(20);

/// What a node is started with.
pub struct Start {
    pub clock: Clock,
    /// Where this node keeps its keys. Default: the user's state folder.
    pub state: Option<PathBuf>,
    pub options: Options,
    pub bodies: BTreeMap<String, Box<dyn Body>>,
    /// Told everything the node notes, as it happens.
    pub on_note: Option<Told>,
}

pub type Told = Box<dyn Fn(&Note) + Send>;

type Job = Box<dyn FnOnce(&mut Node) + Send>;

enum Msg {
    Call { token: String, tool: String, args: Value, reply: tokio::sync::oneshot::Sender<Reply> },
    Ask(Job),
    Stop,
}

/// A node that is running. Dropping it stops the node and ends its sessions.
pub struct Serving {
    /// The MCP endpoint, as bodies are given it.
    pub url: String,
    tx: Sender<Msg>,
    node: Option<std::thread::JoinHandle<()>>,
    runtime: Option<tokio::runtime::Runtime>,
    _other: Option<std::net::TcpListener>,
}

fn io(e: impl std::fmt::Display) -> Error {
    Error::Bad(format!("the MCP server: {e}"))
}

impl Serving {
    /// Start the node of the swarm in `folder`: the MCP server first, since bodies are told
    /// its address, then the thread that owns the kernel.
    pub fn start(folder: &Path, start: Start) -> Result<Serving> {
        // the same port is held on the IPv6 loopback and never served: a sealed body's profile
        // can only say `localhost:<port>`, which is both addresses
        let (listener, other) = crate::proxy::loopback()?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let tokens = Tokens::default();
        let (tx, rx) = mpsc::channel::<Msg>();

        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("mcp").build().map_err(io)?;
        let mcp = Mcp { tx: tx.clone() };
        let mut config = StreamableHttpServerConfig::default().with_allowed_hosts([format!("127.0.0.1:{port}"), format!("localhost:{port}")]);
        config.legacy_session_mode = false;
        config.json_response = true;
        let service = StreamableHttpService::new(move || Ok(mcp.clone()), Arc::new(NeverSessionManager::default()), config);
        let door = Door { tokens: tokens.clone(), origins: Arc::new([format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")]) };
        let app = axum::Router::new().route_service("/mcp", service).layer(axum::middleware::from_fn_with_state(door, authorize));
        runtime.spawn(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
            let capped = Capped { inner: listener, places: Arc::new(tokio::sync::Semaphore::new(CONNECTIONS_MAX)) };
            let _ = axum::serve(capped, app).await;
        });

        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let (folder, node_url) = (folder.to_path_buf(), url.clone());
        let node = std::thread::Builder::new()
            .name("node".into())
            .spawn(move || {
                let Start { clock, state, options, bodies, on_note } = start;
                let wall = clock.clone();
                let opened = Kernel::open_with(&folder, Setup { clock: Box::new(move || wall()), state }).and_then(|k| Node::new(k, clock, options, bodies, node_url, tokens));
                let mut node = match opened {
                    Ok(node) => node,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // `Instant` stands still while the machine sleeps, on macOS and on Linux; the wall
                // clock does not, and would close every open session when a lid opens
                let began = std::time::Instant::now();
                node.cap_by(Arc::new(move || began.elapsed().as_millis() as u64));
                let _ = ready_tx.send(Ok(()));
                let mut last_error = String::new();
                // the notes are handed over and gone: a node that runs for months keeps none
                let tell = |node: &mut Node| {
                    for note in std::mem::take(&mut node.notes) {
                        if let Some(on_note) = &on_note {
                            on_note(&note);
                        }
                    }
                };
                loop {
                    let mut stop = false;
                    let mut handle = |msg: Msg, node: &mut Node| match msg {
                        Msg::Call { token, tool, args, reply } => {
                            let _ = reply.send(node.call(&token, &tool, args));
                        }
                        Msg::Ask(job) => job(node),
                        Msg::Stop => stop = true,
                    };
                    match rx.recv_timeout(if node.running() > 0 { BUSY } else { IDLE }) {
                        Ok(msg) => handle(msg, &mut node),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    while let Ok(msg) = rx.try_recv() {
                        // what the last message made the node note is told before the next is
                        // answered: who asks after the fact has been told of it
                        tell(&mut node);
                        handle(msg, &mut node);
                    }
                    if stop {
                        node.cancel_on_shutdown();
                        tell(&mut node);
                        break;
                    }
                    // a turn of the wake loop after every message, and at least every interval
                    if let Err(e) = node.tick() {
                        let text = e.to_string();
                        if text != last_error {
                            eprintln!("{NAME}: {text}");
                            last_error = text;
                        }
                    }
                    tell(&mut node);
                }
            })
            .map_err(io)?;
        ready_rx.recv().map_err(io)??;
        Ok(Serving { url, tx, node: Some(node), runtime: Some(runtime), _other: other })
    }

    /// Run something on the node's thread, between two turns of its loop, and wait for the
    /// answer. For whoever holds the node in the same process: the command line, and tests.
    pub fn ask<T: Send + 'static>(&self, f: impl FnOnce(&mut Node) -> T + Send + 'static) -> T {
        let (reply, answer) = mpsc::channel();
        let job: Job = Box::new(move |node| {
            let _ = reply.send(f(node));
        });
        self.tx.send(Msg::Ask(job)).expect("the node is running");
        answer.recv().expect("the node answered")
    }

    /// Stop the node. Open sessions are ended and closed as lost.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(node) = self.node.take() {
            let _ = node.join();
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.halt();
    }
}

fn bearer(headers: &http::HeaderMap) -> Option<&str> {
    let value = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token.trim())
}

/// What a request is checked against before it is read.
#[derive(Clone)]
struct Door {
    tokens: Tokens,
    /// The server's own origin, as a browser would name it.
    origins: Arc<[String; 2]>,
}

/// Before anything is read as MCP. A request that says it comes from a page of another origin
/// is refused: a harness sends no `Origin`, a browser always does. Then: no token of an open
/// session, no answer but 401.
async fn authorize(door: axum::extract::State<Door>, request: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    // Every answer ends its connection, a refusal and a result alike. The server keeps
    // nothing between two requests, so a connection kept open is only a place held: and the
    // places are few, and any body may connect.
    let mut response = admit(door, request, next).await;
    response.headers_mut().insert(http::header::CONNECTION, http::HeaderValue::from_static("close"));
    response
}

async fn admit(axum::extract::State(door): axum::extract::State<Door>, request: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    if let Some(origin) = request.headers().get(http::header::ORIGIN) {
        if !origin.to_str().is_ok_and(|origin| door.origins.iter().any(|own| own == origin)) {
            return axum::response::IntoResponse::into_response((http::StatusCode::FORBIDDEN, "requests from another origin are refused\n"));
        }
    }
    let known = bearer(request.headers()).is_some_and(|token| door.tokens.lock().unwrap_or_else(|p| p.into_inner()).contains(&token_hash(token)));
    if !known {
        // What came with the request is taken off the connection, up to a small limit, and
        // dropped unread: a connection closed with a body still on it is reset, and the
        // client then never sees why it was refused.
        // Only a body that says how long it is, and is short; and only for a moment. A
        // request that names a length and sends nothing is answered all the same, and whoever
        // sent it holds nothing of the node's.
        let length = request.headers().get(http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<usize>().ok());
        if length.is_some_and(|length| length <= REFUSED_BODY_MAX) {
            let _ = tokio::time::timeout(REFUSED_WAIT, axum::body::to_bytes(request.into_body(), REFUSED_BODY_MAX)).await;
        }
        return axum::response::IntoResponse::into_response((http::StatusCode::UNAUTHORIZED, [(http::header::WWW_AUTHENTICATE, "Bearer")], "this token is not of an open session\n"));
    }
    next.run(request).await
}

/// The MCP face of the node. It holds nothing but the way to the node's thread.
#[derive(Clone)]
struct Mcp {
    tx: Sender<Msg>,
}

fn text(value: &Value) -> ContentBlock {
    ContentBlock::text(value.to_string())
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(Implementation::new(NAME, env!("CARGO_PKG_VERSION"))).with_instructions(crate::prompt::SERVER)
    }

    async fn list_tools(&self, _request: Option<PaginatedRequestParams>, _context: RequestContext<RoleServer>) -> std::result::Result<ListToolsResult, ErrorData> {
        let tools = tools::specs()
            .into_iter()
            .map(|spec| {
                let schema = match spec.schema {
                    Value::Object(object) => object,
                    _ => Default::default(),
                };
                let mut tool = Tool::new(spec.name, spec.description, Arc::new(schema));
                // Claude Code puts the tools of MCP servers behind a search when there are many;
                // a session cannot work without these seven, so they say they are always wanted
                let mut meta = rmcp::model::MetaObject(Default::default());
                meta.0.insert("anthropic/alwaysLoad".to_string(), Value::Bool(true));
                tool.meta = Some(meta);
                tool
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> std::result::Result<CallToolResponse, ErrorData> {
        // who is calling is what the HTTP request's token says, and nothing else
        let token = context.extensions.get::<http::request::Parts>().and_then(|parts| bearer(&parts.headers)).map(String::from);
        let Some(token) = token else { return Err(ErrorData::invalid_request("no bearer token", None)) };
        let (reply, answer) = tokio::sync::oneshot::channel();
        let args = Value::Object(request.arguments.unwrap_or_default());
        self.tx.send(Msg::Call { token, tool: request.name.to_string(), args, reply }).map_err(|_| ErrorData::internal_error("the node has stopped", None))?;
        let reply = answer.await.map_err(|_| ErrorData::internal_error("the node has stopped", None))?;
        let mut content = vec![text(&reply.value)];
        // a steer is a block of its own, after the result and apart from it
        content.extend(reply.notice.as_ref().map(text));
        // and what peers wrote, after it and apart from it: a person's word comes first
        content.extend(reply.peers.as_ref().map(text));
        content.extend(reply.warning.as_ref().map(text));
        Ok(if reply.ok { CallToolResult::success(content) } else { CallToolResult::error(content) }.into())
    }
}
