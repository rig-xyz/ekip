//! A stand-in for a model provider on this machine, for the tests of the model proxy: it
//! records what it is sent and answers like a provider. No model, no real credential.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// Made up for the tests: what the proxy holds in place of a real credential.
pub const CREDENTIAL: &str = "dummy-credential-for-tests-0123456789abcdef";

/// What the stand-in provider was sent.
#[derive(Clone, Debug, Default)]
pub struct Sent {
    pub path: String,
    pub head: String,
    pub body: Vec<u8>,
}

/// A provider on loopback: it records each request and answers with `answer`.
pub struct Provider_ {
    pub port: u16,
    pub sent: Arc<Mutex<Vec<Sent>>>,
}

pub fn provider(answer: &'static str) -> Provider_ {
    slow_provider(answer, 0)
}

/// The same, waiting this long before it answers.
pub fn slow_provider(answer: &'static str, delay_ms: u64) -> Provider_ {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let keep = sent.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let keep = keep.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let end = loop {
                    if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let length: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                let mut body = buf[end..].to_vec();
                while body.len() < length {
                    let n = stream.read(&mut chunk).unwrap();
                    body.extend_from_slice(&chunk[..n]);
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                keep.lock().unwrap().push(Sent { path, head, body });
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                let _ = stream.write_all(answer.as_bytes());
            });
        }
    });
    Provider_ { port, sent }
}

pub const STREAM: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":1}}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":500}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
pub const SILENT: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
pub const ERROR: &str = "HTTP/1.1 529 Overloaded\r\ncontent-type: application/json\r\ncontent-length: 15\r\nconnection: close\r\n\r\n{\"type\":\"error\"}";


/// An answer from a dearer model than the one the request named.
pub const STREAM_OPUS: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":1}}}\n\n\
data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":500}}\n\n\
data: {\"type\":\"message_stop\"}\n\n";

/// A stream that is cut after its first usage figure: no message_delta, no message_stop.
pub const CUT: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":1}}}\n\n";
