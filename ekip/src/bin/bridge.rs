//! A bridge for a harness that takes MCP servers over standard input and output only.
//!
//! The kernel's calls are an MCP server over HTTP on this machine. Some harnesses start an MCP
//! server as a program and speak to it over its standard input and output, and take none over
//! HTTP. This program is what such a harness starts: it reads one JSON-RPC message a line,
//! posts it to the kernel's server with the token of the wake, and writes the answer as one
//! line. It understands nothing of what passes: not a tool's meaning, not an argument. What
//! it reads in a message is what MCP over HTTP repeats in the request's headers, so that
//! the server finds the two in agreement: the method, the name of the tool called, and the
//! protocol version a newer client states in each message.
//!
//! It holds what a harness that speaks HTTP holds, and nothing more: the address of the
//! kernel's server and the token of this one wake, both from its environment. It opens no
//! file. It connects to this machine only, whatever address it is given. It never prints the
//! token, and no message it writes is made from a request's headers.
//!
//! It is a program of its own, and not a part of the command-line program, on purpose: that
//! one opens the node's state folder and its keys, and a sealed body is let read and run
//! this file.

use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// Where the kernel's server is: `http://127.0.0.1:<port>/<path>`.
const URL: &str = "MCP_BRIDGE_URL";
/// The token of the wake. Read once, sent as a header, and never written anywhere else.
const TOKEN: &str = "MCP_BRIDGE_TOKEN";

/// The longest message read from the harness, and the longest answer read from the server.
const MESSAGE_MAX: usize = 8 << 20;
/// How long the server has to answer one message. The node answers a call between two turns
/// of its loop: this is far more than it takes, and less than for ever.
const PATIENCE: Duration = Duration::from_secs(120);

struct Kernel {
    to: SocketAddr,
    host: String,
    path: String,
    token: String,
}

/// What came back for one message.
enum Answer {
    /// A message to hand on, as the server wrote it.
    Message(Value),
    /// Accepted, and nothing to say: what a notification gets.
    Nothing,
    /// Not answered as MCP: the status, and what the server said, which is never a header.
    Refused(u16, String),
}

impl Kernel {
    fn from_env() -> Result<Kernel, String> {
        let url = std::env::var(URL).map_err(|_| format!("{URL} is not set"))?;
        let token = std::env::var(TOKEN).map_err(|_| format!("{TOKEN} is not set"))?;
        if url.bytes().any(|b| b.is_ascii_control() || b == b' ' || !b.is_ascii()) {
            return Err(format!("{URL} is not an http address"));
        }
        let rest = url.strip_prefix("http://").ok_or(format!("{URL} is not an http address"))?;
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let to = host.parse::<SocketAddr>().ok().filter(|a| a.ip().is_loopback() && a.port() != 0).ok_or(format!("{URL} is not an address of this machine"))?;
        if token.is_empty() || token.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err(format!("{TOKEN} is not a token"));
        }
        Ok(Kernel { to, host: host.to_string(), path: format!("/{path}"), token })
    }

    /// One message, one request, one answer. The connection is closed after each: the server
    /// keeps nothing between two requests, and neither does this.
    fn post(&self, text: &str, message: &Value) -> Result<Answer, String> {
        let message_text = text;
        let mut stream = TcpStream::connect_timeout(&self.to, Duration::from_secs(10)).map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
        // What the message says of itself, said again as headers. Only a value that is plain
        // goes into a header: no tool of the kernel's and no method has a name that is not.
        let plain = |value: &Value| value.as_str().filter(|v| !v.is_empty() && v.len() <= 128 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))).map(String::from);
        let mut said = String::new();
        for (header, value) in [("MCP-Protocol-Version", &message["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"]), ("Mcp-Method", &message["method"]), ("Mcp-Name", &message["params"]["name"])] {
            // the name is that of a tool only in a call of one
            if header == "Mcp-Name" && message["method"] != "tools/call" {
                continue;
            }
            if let Some(value) = plain(value) {
                said += &format!("{header}: {value}\r\n");
            }
        }
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{said}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.path,
            self.host,
            self.token,
            message_text.len()
        );
        // The request goes out whole, in one write: a server that refuses the token answers
        // on the head alone and closes, and a body still on its way then resets the
        // connection and takes the answer with it. And if the write does fail for that
        // reason, the answer may be there all the same: it is read before anything is said.
        let wrote = stream.write_all(&[head.as_bytes(), message_text.as_bytes()].concat());
        let mut raw = Vec::new();
        let read = stream.take(MESSAGE_MAX as u64 + 1).read_to_end(&mut raw);
        if raw.is_empty() {
            wrote.map_err(|e| e.to_string())?;
            read.map_err(|e| e.to_string())?;
        }
        if raw.len() > MESSAGE_MAX {
            return Err("the answer is longer than a message may be".to_string());
        }
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("the answer is not HTTP")?;
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let mut lines = head.lines();
        let status: u16 = lines.next().and_then(|line| line.split_whitespace().nth(1)).and_then(|code| code.parse().ok()).ok_or("the answer is not HTTP")?;
        let header = |name: &str| lines.clone().filter_map(|line| line.split_once(':')).find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim().to_ascii_lowercase());
        let mut body = raw[split + 4..].to_vec();
        if header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
            body = unchunked(&body).ok_or("the answer's body is not whole")?;
        }
        let mut text = String::from_utf8(body).map_err(|_| "the answer is not text")?;
        // a server may answer one request as a stream of one event: its data is the message
        if header("content-type").is_some_and(|v| v.contains("text/event-stream")) {
            text = text.lines().filter_map(|line| line.strip_prefix("data:")).map(str::trim_start).rfind(|data| !data.is_empty()).unwrap_or_default().to_string();
        }
        if !(200..300).contains(&status) {
            // a server may refuse a message in the protocol's own words: then those are the answer
            if let Some(said) = serde_json::from_str::<Value>(&text).ok().filter(|said| said.get("jsonrpc").is_some() && said.get("error").is_some()) {
                return Ok(Answer::Message(said));
            }
            return Ok(Answer::Refused(status, text.trim().chars().take(300).collect()));
        }
        if text.trim().is_empty() {
            return Ok(Answer::Nothing);
        }
        serde_json::from_str(&text).map(Answer::Message).map_err(|_| "the answer is not a message".to_string())
    }
}

/// A body sent in pieces, each after its length in hexadecimal, put together.
fn unchunked(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut whole = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..end]).ok()?.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Some(whole);
        }
        whole.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
}

fn say(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn error(id: &Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn main() {
    // Asked which build it is, it says so and stops: before the environment is read, and
    // with nothing of a wake in what it prints.
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("{}-bridge {}", kernel::NAME, kernel::version());
        return;
    }
    let kernel = match Kernel::from_env() {
        Ok(kernel) => kernel,
        Err(why) => {
            eprintln!("the bridge to the kernel cannot start: {why}");
            std::process::exit(2);
        }
    };
    let mut input = std::io::stdin().lock();
    loop {
        let mut line = Vec::new();
        match (&mut input).take(MESSAGE_MAX as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.len() > MESSAGE_MAX && !line.ends_with(b"\n") {
            // passed over to its end, and said: nothing of it is sent on
            let mut rest = Vec::new();
            while !rest.ends_with(b"\n") {
                rest.clear();
                if !matches!((&mut input).take(1 << 16).read_until(b'\n', &mut rest), Ok(n) if n > 0) {
                    break;
                }
            }
            say(&error(&Value::Null, -32600, "a message longer than this bridge passes on".to_string()));
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            say(&error(&Value::Null, -32700, "not a JSON-RPC message".to_string()));
            continue;
        };
        // only a request is owed an answer: a notification, or an answer of the harness's own, is not
        let asked = message.get("id").filter(|id| !id.is_null() && message.get("method").is_some()).cloned();
        let answer = kernel.post(text, &message);
        match (answer, asked) {
            (Ok(Answer::Message(answer)), _) => say(&answer),
            (Ok(Answer::Nothing), None) | (Err(_), None) | (Ok(Answer::Refused(..)), None) => {}
            (Ok(Answer::Nothing), Some(id)) => say(&error(&id, -32603, "the kernel's server accepted the request and answered nothing".to_string())),
            // the token is of no open session: the session is over, or was never this one's
            (Ok(Answer::Refused(401, said)), Some(id)) => say(&error(&id, -32001, if said.is_empty() { "this token is not of an open session".to_string() } else { said })),
            (Ok(Answer::Refused(status, said)), Some(id)) => say(&error(&id, -32000, format!("the kernel's server answered {status}: {said}"))),
            (Err(why), Some(id)) => say(&error(&id, -32000, format!("the kernel's server could not be asked: {why}"))),
        }
    }
}
