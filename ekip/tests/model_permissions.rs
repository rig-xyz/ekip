//! Permissions and trust-boundary refusal checks for `model-proxy-meter`
//! (`ekip/src/model.rs`, `ekip/src/meter.rs`, `ekip/src/usage.rs`).
//!
//! Uses only loopback stand-ins and made-up credentials; no real model, harness or network.

mod common;
#[path = "common/provider.rs"]
mod provider;
#[path = "common/world.rs"]
mod world;

use kernel::meter::{Ceiling, Ledger, Prices, Provider};
use kernel::model::{Ask, Forward, Metering, Models, OAuthSecret, Route};
use provider::*;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const STAND_IN: &str = "stand-in-perm-test-0123";
const BODY: &str = r#"{"model":"claude-haiku-5-5","max_tokens":100,"messages":[{"role":"user","content":"hi"}]}"#;

fn route(port: u16) -> Route {
    Route {
        provider: Provider::Anthropic,
        upstream: format!("http://127.0.0.1:{port}"),
        secret: "claude".into(),
        header: "authorization".into(),
        scheme: "Bearer ".into(),
    }
}

fn lease(port: u16, ledger: &Arc<Ledger>) -> Box<dyn Metering> {
    let ask = Ask {
        route: route(port),
        credential: CREDENTIAL.into(),
        stand_in: STAND_IN.into(),
        session: "w".into(),
        ledger: ledger.clone(),
        prices: Prices::default(),
        journal: None,
    };
    Forward.lease(ask).unwrap()
}

fn ask_raw(port: u16, request: &[u8]) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(request).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).to_string()
}

#[test]
fn a_redirect_from_the_provider_never_receives_the_credential() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    let trap_port = trap.local_addr().unwrap().port();
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let hits = trap_hits.clone();
    std::thread::spawn(move || {
        for stream in trap.incoming().flatten() {
            hits.fetch_add(1, Ordering::SeqCst);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
        }
    });

    let redirector = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_port = redirector.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = redirector.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{trap_port}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let l = lease(redir_port, &Arc::new(Ledger::default()));
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {STAND_IN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{BODY}",
        BODY.len()
    );
    let answer = ask_raw(l.port(), req.as_bytes());
    assert!(answer.starts_with("HTTP/1.1 302"), "{answer}");
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0, "proxy followed a redirect and leaked the credential");
}

#[test]
fn extra_credential_headers_are_dropped_before_forwarding() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\n\
         host: 127.0.0.1\r\n\
         authorization: Bearer {STAND_IN}\r\n\
         authorization: Bearer body-second-auth\r\n\
         x-api-key: body-api-key\r\n\
         x-goog-api-key: body-goog-key\r\n\
         proxy-authorization: Basic body-proxy-auth\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\r\n{BODY}",
        BODY.len()
    );
    let answer = ask_raw(l.port(), req.as_bytes());
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let sent = p.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let head = sent[0].head.to_ascii_lowercase();
    assert!(head.contains(&format!("authorization: bearer {}", CREDENTIAL.to_ascii_lowercase())));
    for forbidden in ["body-second-auth", "body-api-key", "body-goog-key", "body-proxy-auth", "x-api-key:", "x-goog-api-key:", "proxy-authorization:"] {
        assert!(!head.contains(forbidden), "unexpected header leaked to provider: {forbidden} in {head}");
    }
}

#[test]
fn oauth_refresh_refuses_unsafe_endpoints_and_never_follows_redirects() {
    let dir = common::folder("perm-oauth-refresh");
    std::fs::create_dir_all(&dir).unwrap();
    let store = kernel::store::Store::new(dir.join("swarm"), "perm-oauth-refresh", Some(dir.join("state"))).unwrap();

    for bad_url in [
        "http://evil.example/token",
        "https://user:pass@evil.example/token",
        "http://127.0.0.1:80@evil.example/token",
        "file:///etc/passwd",
        "https://evil.example/token\r\nX-Injected: 1",
    ] {
        let secret = OAuthSecret {
            access_token: "expired-access-token-0123456789".into(),
            refresh_token: Some("refresh-secret-token-9876543210".into()),
            expires_at: Some(1_000),
            token_endpoint: Some(bad_url.into()),
            client_id: None,
            resource: None,
            extra: BTreeMap::new(),
        };
        store.swarm_secrets().save("bad-ep", &serde_json::to_vec(&secret).unwrap()).unwrap();
        let err = kernel::model::resolve_secret(&store, "bad-ep", 2_000).unwrap_err().to_string();
        assert!(err.contains("invalid token_endpoint"), "{bad_url}: {err}");
        assert!(!err.contains("refresh-secret-token-9876543210"));
    }

    // Redirect trap: token_endpoint returns 302 to another listener; refresh_token must not be sent there.
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    let trap_port = trap.local_addr().unwrap().port();
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let hits = trap_hits.clone();
    std::thread::spawn(move || {
        for stream in trap.incoming().flatten() {
            hits.fetch_add(1, Ordering::SeqCst);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
        }
    });

    let redirector = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_port = redirector.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = redirector.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{trap_port}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let secret = OAuthSecret {
        access_token: "expired-access-token-0123456789".into(),
        refresh_token: Some("refresh-secret-token-9876543210".into()),
        expires_at: Some(1_000),
        token_endpoint: Some(format!("http://127.0.0.1:{redir_port}/token")),
        client_id: None,
        resource: None,
        extra: BTreeMap::new(),
    };
    store.swarm_secrets().save("redir-ep", &serde_json::to_vec(&secret).unwrap()).unwrap();
    let err = kernel::model::resolve_secret(&store, "redir-ep", 2_000).unwrap_err().to_string();
    assert!(err.contains("302"), "{err}");
    assert!(!err.contains("refresh-secret-token-9876543210"));
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0, "OAuth refresh followed a redirect");
}

#[test]
fn non_root_agent_cannot_set_ceiling_or_budget() {
    let w = world::world("perm-meter-root");
    let _a = w.spawn("a", "");
    let c = Ceiling { per_day: 1_000_000, day_starts: 0, reserve: 0 };
    assert!(w.as_agent("a").set_ceiling(&c).is_err());
    assert!(w.as_agent("a").set_budget(1_000_000).is_err());
}
