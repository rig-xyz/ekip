//! Rules of the model proxy and its meter that no other test holds, found by reading the
//! area's history and comments. No model, no real credential: the stand-in endpoint is a
//! thread on this machine and every secret is made up.

mod common;

use kernel::meter::{self, Ceiling, Ledger, Prices, Usage};
use kernel::store::{self, Store};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;

/// A call to a model nobody priced is never charged less than the dearest listed model would
/// charge for it, part by part, whatever the usage.
#[test]
fn an_unpriced_model_is_never_cheaper_than_any_listed_one() {
    let prices = Prices::default();
    let most = prices.most();
    let listed = meter::listed();
    assert!(!listed.is_empty());
    let sizes = [0u64, 1, 999, 100_000, 100_001, 1_000_000, 50_000_000];
    for (name, own) in &listed {
        for &a in &sizes {
            for &b in &sizes {
                for usage in [
                    Usage { input: a, output: b, cache_read: 0, cache_write: 0 },
                    Usage { input: 0, output: b, cache_read: a, cache_write: 0 },
                    Usage { input: 0, output: b, cache_read: 0, cache_write: a },
                    Usage { input: a, output: b, cache_read: b, cache_write: a },
                ] {
                    assert!(usage.cost(&most) >= usage.cost(own), "{name}: {usage:?} costs more at its own price than at the unpriced one");
                }
            }
        }
    }
}

/// What is held before a call is sent covers what the call can cost: every byte of the request
/// a token of input or of cache write, and the most output the body may ask for.
#[test]
fn what_is_held_covers_every_split_of_a_request_into_input_and_cache_write() {
    for (name, price) in meter::listed() {
        for bytes in [0u64, 1, 4_000, 100_000, 100_001, 300_000] {
            for output in [None, Some(1), Some(64_000), Some(200_000)] {
                let held = meter::worst(&price, bytes, output, false);
                let out = output.unwrap_or(0).clamp(meter::OUTPUT_UNNAMED, 1 << 20);
                for write in [0, bytes / 3, bytes] {
                    let usage = Usage { input: bytes - write, output: out, cache_read: 0, cache_write: write };
                    assert!(held >= usage.cost(&price), "{name}: {bytes} bytes, write {write}, output {out}: held {held} < {}", usage.cost(&price));
                }
            }
        }
    }
}

/// Open sessions wrap up when what is spent (not what is held) reaches the reserve.
#[test]
fn open_sessions_wrap_up_on_what_is_spent_and_not_on_what_is_held() {
    let l = Ledger::default();
    assert!(!l.in_reserve(), "no ceiling, no reserve");
    l.set(Some(Ceiling { per_day: 100, day_starts: 0, reserve: 20 }), 70);
    assert!(l.reserve("w", 25), "a large call in flight");
    assert!(!l.in_reserve(), "held is not spent: 70 spent leaves 30");
    l.settle("w", 25, 10);
    assert!(l.in_reserve(), "80 spent leaves exactly the reserve");
}

/// A journal a node that stopped left behind is read only if it is small, and only what is
/// plain counters comes out of it.
#[test]
fn a_journal_is_read_bounded_and_only_as_counters() {
    let dir = common::folder("model-journal-rules");
    let path = dir.join("w.json");
    std::fs::write(&path, r#"{"cost":350,"calls":2,"bad name!":5,"huge":18446744073709551615}"#).unwrap();
    let read = kernel::model::read_journal(&path).unwrap();
    assert_eq!(read["cost"], 350);
    assert_eq!(read["calls"], 2);
    assert!(!read.contains_key("bad name!"), "{read:?}");
    assert!(read["huge"] <= kernel::event::MAX_SAFE, "{read:?}");
    // more than 32 entries: 32 are kept
    let many: BTreeMap<String, u64> = (0..100).map(|i| (format!("n{i:03}"), i)).collect();
    std::fs::write(&path, serde_json::to_string(&many).unwrap()).unwrap();
    assert_eq!(kernel::model::read_journal(&path).unwrap().len(), 32);
    // a file of 64 KiB or more is not read; a file that is not counters is not read
    std::fs::write(&path, format!("{{\"cost\":1,\"pad\":\"{}\"}}", "x".repeat(64 << 10))).unwrap();
    assert!(kernel::model::read_journal(&path).is_none());
    std::fs::write(&path, "[1,2]").unwrap();
    assert!(kernel::model::read_journal(&path).is_none());
    assert!(kernel::model::read_journal(&dir.join("absent.json")).is_none());
}

fn store_with(secret: &str, value: &str) -> Store {
    let dir = common::folder("model-secret");
    // a swarm of its own for each, so that tests that run together do not share a vault
    let root = format!("root-of-the-test-{}", dir.file_name().unwrap().to_string_lossy());
    let store = Store::new(store::dir_in(&dir), &root, None).unwrap();
    store.save_secret(secret, value.as_bytes()).unwrap();
    store
}

/// A stand-in token endpoint: answers one request with `body`, hands back what it was sent.
fn token_endpoint(status: u16, body: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else { return };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = s.read(&mut chunk).unwrap_or(0);
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                let length: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                if rest.len() >= length || n == 0 {
                    let _ = tx.send(text);
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let _ = write!(s, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
    });
    (port, rx)
}

#[test]
fn a_credential_is_resolved_as_kept_unless_it_is_an_expiring_oauth_bundle() {
    use kernel::model::resolve_secret;
    // a plain key is returned trimmed
    assert_eq!(resolve_secret(&store_with("k", "  sk-plain \n"), "k", 1_000).unwrap(), "sk-plain");
    // a bundle that is not expired answers with its access token, without a call
    let live = r#"{"access_token":"at-live","refresh_token":"rt","expires_at":1000000}"#;
    assert_eq!(resolve_secret(&store_with("o", live), "o", 1_000).unwrap(), "at-live");
    // inside the 60 seconds before it expires it is refreshed, and without what it needs it is refused
    let stale = r#"{"access_token":"at-old-secret-value","expires_at":50000}"#;
    let err = resolve_secret(&store_with("o", stale), "o", 1_000_000).unwrap_err().to_string();
    assert!(err.contains("refresh_token") && !err.contains("at-old-secret-value"), "{err}");
    let no_endpoint = r#"{"access_token":"at-old","refresh_token":"rt-secret-value","expires_at":50000}"#;
    let err = resolve_secret(&store_with("o", no_endpoint), "o", 1_000_000).unwrap_err().to_string();
    assert!(err.contains("token_endpoint") && !err.contains("rt-secret-value"), "{err}");
    // an endpoint that is not https or this machine is not called
    let elsewhere = r#"{"access_token":"at-old","refresh_token":"rt","token_endpoint":"http://example.invalid/token","expires_at":50000}"#;
    assert!(resolve_secret(&store_with("o", elsewhere), "o", 1_000_000).is_err());
    let empty = r#"{"access_token":"  ","expires_at":5000000}"#;
    assert!(resolve_secret(&store_with("o", empty), "o", 1_000).is_err());
}

#[test]
fn an_expired_bundle_is_refreshed_once_and_kept_for_next_time() {
    use kernel::model::resolve_secret;
    let (port, sent) = token_endpoint(200, r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#);
    let bundle = format!(r#"{{"access_token":"at-old","refresh_token":"rt old&x","client_id":"cid","token_endpoint":"http://127.0.0.1:{port}/token","expires_at":50000}}"#);
    let store = store_with("o", &bundle);
    assert_eq!(resolve_secret(&store, "o", 1_000_000).unwrap(), "at-new");
    let request = sent.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(request.starts_with("POST /token"), "{request}");
    assert!(request.ends_with("grant_type=refresh_token&refresh_token=rt%20old%26x&client_id=cid"), "the token is form-encoded: {request}");
    // the new bundle is what the vault holds, and is live: no second call
    assert_eq!(resolve_secret(&store, "o", 1_000_001).unwrap(), "at-new");
    let kept: serde_json::Value = serde_json::from_slice(&store.load_secret("o").unwrap()).unwrap();
    assert_eq!((kept["refresh_token"].as_str(), kept["expires_at"].as_u64()), (Some("rt-new"), Some(1_000_000 + 3_600_000)));
    // a refusal leaves the old bundle as it was and leaks no token
    let (port, _sent) = token_endpoint(400, r#"{"error":"invalid_grant"}"#);
    let bundle = format!(r#"{{"access_token":"at-old-value","refresh_token":"rt-old-value","token_endpoint":"http://127.0.0.1:{port}/token","expires_at":50000}}"#);
    let store = store_with("p", &bundle);
    let err = resolve_secret(&store, "p", 1_000_000).unwrap_err().to_string();
    assert!(err.contains("400") && !err.contains("rt-old-value") && !err.contains("at-old-value"), "{err}");
    assert_eq!(String::from_utf8(store.load_secret("p").unwrap()).unwrap(), bundle);
}
