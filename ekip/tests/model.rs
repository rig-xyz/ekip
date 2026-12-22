//! Step 4: the model proxy against a stand-in provider on this machine, with a dummy
//! credential. No model is called and no real credential is used: the "credential" here is a
//! word made up for the test, and the provider is a thread that answers like one.

mod common;
#[path = "common/provider.rs"]
mod provider;

use provider::*;

use kernel::meter::{Ceiling, Ledger, Prices, Provider};
use kernel::model::{Ask, Forward, Metering, Models, Route, CALLS_MAX};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STAND_IN: &str = "stand-in-0f0f0f";

fn route(port: u16) -> Route {
    Route { provider: Provider::Anthropic, upstream: format!("http://127.0.0.1:{port}"), secret: "claude".into(), header: "authorization".into(), scheme: "Bearer ".into() }
}

fn lease(port: u16, ledger: &Arc<Ledger>) -> Box<dyn Metering> {
    let ask = Ask { route: route(port), credential: CREDENTIAL.into(), stand_in: STAND_IN.into(), session: "w".into(), ledger: ledger.clone(), prices: Prices::default(), journal: None };
    Forward.lease(ask).unwrap()
}

/// A call as a harness makes it: one request, the answer read to the end.
fn ask_raw(port: u16, request: &[u8]) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(request).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).to_string()
}

fn call(port: u16, credential_header: &str, body: &str) -> String {
    let request = format!("POST /v1/messages?beta=true HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\nanthropic-beta: oauth-2025-04-20\r\n{credential_header}content-length: {}\r\n\r\n{body}", body.len());
    ask_raw(port, request.as_bytes())
}

const BODY: &str = r#"{"model":"claude-haiku-5-5","max_tokens":1000,"messages":[{"role":"user","content":"hi"}]}"#;

fn bearer(token: &str) -> String {
    format!("authorization: Bearer {token}\r\n")
}

#[test]
fn the_provider_gets_the_credential_and_the_body_only_ever_the_stand_in() {
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    let answer = call(l.port(), &bearer(STAND_IN), BODY);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("message_delta"), "the answer is passed on");
    assert!(!answer.contains(CREDENTIAL));
    let sent = p.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].head.contains(&format!("authorization: Bearer {CREDENTIAL}")), "{}", sent[0].head);
    assert!(!sent[0].head.contains(STAND_IN), "the stand-in goes no further than the proxy");
    assert!(sent[0].head.contains("anthropic-beta: oauth-2025-04-20"), "other headers pass");
    assert!(sent[0].head.contains("accept-encoding: identity"), "an answer the proxy can read");
    assert_eq!(sent[0].path, "/v1/messages?beta=true");
    assert_eq!(sent[0].body, BODY.as_bytes());
    // counted: 1,000 in and 500 out on Haiku 5.5 is 100 + 250 millionths
    let m = l.metered();
    assert_eq!((m["calls"], m["input"], m["output"], m["cost"]), (1, 1000, 500, 350));
    assert_eq!(ledger.spent(), (350, 0), "spent, and nothing held once the call is over");
}

#[test]
fn a_call_without_the_stand_in_is_refused_and_sent_nowhere() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    for header in [String::new(), bearer("someone-else"), bearer(&format!("{STAND_IN}x")), format!("x-api-key: {STAND_IN}\r\n"), format!("authorization: {STAND_IN}\r\n")] {
        let answer = call(l.port(), &header, BODY);
        assert!(answer.starts_with("HTTP/1.1 401"), "{header:?}: {answer}");
    }
    assert!(p.sent.lock().unwrap().is_empty());
    assert!(!l.metered().contains_key("calls"));
}

#[test]
fn a_call_that_could_pass_the_ceiling_is_refused_before_it_is_sent() {
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    // Haiku 5.5: what a call may cost is far more than a ceiling of 400 leaves
    ledger.set(Some(Ceiling { per_day: 400, day_starts: 0, reserve: 0 }), 0);
    let l = lease(p.port, &ledger);
    let answer = call(l.port(), &bearer(STAND_IN), BODY);
    assert!(answer.starts_with("HTTP/1.1 400") && answer.contains("ceiling"), "{answer}");
    assert!(p.sent.lock().unwrap().is_empty(), "nothing went out");
    assert_eq!(l.metered()["refused"], 1);
    assert_eq!(ledger.spent(), (0, 0));
}

#[test]
fn once_the_day_is_spent_the_next_call_is_refused() {
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    // a call holds the most it can cost, about 64,012 on Haiku 5.5 (128,000 tokens out), and
    // costs 350: a ceiling of 64,500 lets two through and not a third
    ledger.set(Some(Ceiling { per_day: 64_500, day_starts: 0, reserve: 0 }), 0);
    let l = lease(p.port, &ledger);
    assert!(call(l.port(), &bearer(STAND_IN), BODY).starts_with("HTTP/1.1 200"));
    assert_eq!(ledger.spent(), (350, 0));
    assert!(call(l.port(), &bearer(STAND_IN), BODY).starts_with("HTTP/1.1 200"));
    assert!(call(l.port(), &bearer(STAND_IN), BODY).starts_with("HTTP/1.1 400"));
    assert_eq!(p.sent.lock().unwrap().len(), 2);
    assert!(ledger.spent().0 <= 64_500);
}

#[test]
fn an_answer_that_does_not_say_what_it_used_is_charged_what_was_held_and_an_error_nothing() {
    let p = provider(SILENT);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    call(l.port(), &bearer(STAND_IN), BODY);
    let m = l.metered();
    assert_eq!(m["unread"], 1);
    assert!(m["cost"] >= 350, "the reservation: never less than the call could have cost");
    let p = provider(ERROR);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    let answer = call(l.port(), &bearer(STAND_IN), BODY);
    assert!(answer.starts_with("HTTP/1.1 529"), "{answer}");
    assert_eq!(l.metered()["cost"], 0);
}

#[test]
fn a_model_with_no_price_is_charged_the_most_a_listed_one_costs() {
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    call(l.port(), &bearer(STAND_IN), &BODY.replace("claude-haiku-5-5", "some-new-model"));
    let m = l.metered();
    assert_eq!(m["unpriced"], 1);
    // 1,000 in at $10 and 500 out at $50 a million
    assert_eq!(m["cost"], 10_000 + 25_000);
}

#[test]
fn what_a_body_sends_is_bounded_before_it_is_read() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    let port = l.port();
    let head = |extra: &str| format!("POST /v1/messages HTTP/1.1\r\n{}{extra}\r\n", bearer(STAND_IN));
    // a length past the bound is refused before a byte of the body is read
    assert!(ask_raw(port, head(&format!("content-length: {}\r\n", 64 << 20)).as_bytes()).starts_with("HTTP/1.1 413"));
    assert!(ask_raw(port, head("transfer-encoding: chunked\r\n").as_bytes()).starts_with("HTTP/1.1 411"));
    // Codex asks for a WebSocket first: refused, so that it makes plain calls
    assert!(ask_raw(port, b"GET /v1/responses HTTP/1.1\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n").starts_with("HTTP/1.1 400"));
    let huge = format!("POST / HTTP/1.1\r\nx: {}\r\n\r\n", "a".repeat(100 << 10));
    assert!(ask_raw(port, huge.as_bytes()).starts_with("HTTP/1.1 431"));
    assert!(ask_raw(port, b"POST http://elsewhere/ HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 400"), "a path, not an address");
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn a_session_has_no_more_calls_at_once_than_it_may() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    // calls that say nothing yet hold their places
    let held: Vec<TcpStream> = (0..CALLS_MAX).map(|_| TcpStream::connect(("127.0.0.1", l.port())).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(200));
    let answer = ask_raw(l.port(), b"POST / HTTP/1.1\r\n\r\n");
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    drop(held);
}

#[test]
fn a_lease_that_is_dropped_takes_no_more_calls() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    let port = l.port();
    let waiting = TcpStream::connect(("127.0.0.1", port)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    drop(l);
    // the call that was waiting is ended, and the port is closed
    waiting.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = [0u8; 16];
    assert!(matches!((&waiting).read(&mut buf), Ok(0) | Err(_)));
    std::thread::sleep(Duration::from_millis(100));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err() || call(port, &bearer(STAND_IN), BODY).is_empty());
}

#[test]
fn a_route_goes_over_tls_or_to_this_machine_only() {
    let ok = |upstream: &str| Route { upstream: upstream.into(), ..route(1) }.check().is_ok();
    assert!(ok("https://api.anthropic.com") && ok("https://api.anthropic.com:8443") && ok("http://127.0.0.1:9"));
    assert!(!ok("http://api.anthropic.com"), "a credential is never sent in the clear");
    assert!(!ok("https://api.anthropic.com/v1") && !ok("https://user@evil.example") && !ok("https://"));
    assert!(Route { header: "cookie".into(), ..route(1) }.check().is_err());
}

#[test]
fn what_was_counted_is_written_down_after_each_call() {
    let p = provider(STREAM);
    let dir = common::folder("model-journal");
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("w.json");
    let ask = Ask { route: route(p.port), credential: CREDENTIAL.into(), stand_in: STAND_IN.into(), session: "w".into(), ledger: Arc::new(Ledger::default()), prices: Prices::default(), journal: Some(Arc::new(Mutex::new(Some(journal.clone())))) };
    let l = Forward.lease(ask).unwrap();
    call(l.port(), &bearer(STAND_IN), BODY);
    let read = kernel::model::read_journal(&journal).unwrap();
    assert_eq!(read["cost"], 350);
    assert!(!std::fs::read_to_string(&journal).unwrap().contains(CREDENTIAL));
}

// ---------------------------------------------------------------- cheap on paper

/// A ceiling a call fits under only if what the body says about it is believed.
fn under(per_day: u64) -> Arc<Ledger> {
    let ledger = Arc::new(Ledger::default());
    ledger.set(Some(Ceiling { per_day, day_starts: 0, reserve: 0 }), 0);
    ledger
}

#[test]
fn an_output_limit_a_body_names_does_not_lower_what_is_held() {
    // one token of output asked for: believed, a call would hold about 12 millionths
    let p = provider(STREAM);
    let l = lease(p.port, &under(5_000));
    let small = BODY.replace("\"max_tokens\":1000", "\"max_tokens\":1");
    assert!(call(l.port(), &bearer(STAND_IN), &small).starts_with("HTTP/1.1 400"), "a provider may not hold to it: the most a model gives is held");
    let none = BODY.replace("\"max_tokens\":1000,", "");
    assert!(call(l.port(), &bearer(STAND_IN), &none).starts_with("HTTP/1.1 400"));
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn a_call_that_refers_to_what_the_provider_holds_is_held_at_a_whole_context() {
    // a short request whose input is a conversation or a file kept at the provider
    let p = provider(STREAM);
    let ledger = under(100_000);
    let l = lease(p.port, &ledger);
    for body in [
        r#"{"model":"claude-haiku-5-5","max_tokens":1,"thread":{"id":"t"},"messages":[]}"#,
        r#"{"model":"claude-haiku-5-5","max_tokens":1,"messages":[{"role":"user","content":[{"type":"document","source":{"type":"file","file_id":"f"}}]}]}"#,
        r#"{"model":"claude-haiku-5-5","max_tokens":1,"messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://x"}}]}]}"#,
        r#"{"model":"claude-haiku-5-5","max_tokens":1,"previous_response_id":"r","input":[]}"#,
    ] {
        assert!(call(l.port(), &bearer(STAND_IN), body).starts_with("HTTP/1.1 400"), "{body}");
    }
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn a_call_is_charged_for_the_model_that_answered_when_it_is_dearer_than_the_one_named() {
    let p = provider(STREAM_OPUS);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    call(l.port(), &bearer(STAND_IN), BODY);
    // 1,000 in at $4 and 500 out at $20 a million, not Haiku's 350
    assert_eq!(l.metered()["cost"], 4_000 + 10_000);
}

// ---------------------------------------------------------------- the review of step 4

#[test]
fn s4_f1_calls_that_arrive_together_cannot_all_fit_under_one_ceiling() {
    for _ in 0..20 {
        let ledger = Arc::new(Ledger::default());
        ledger.set(Some(Ceiling { per_day: 100, day_starts: 0, reserve: 0 }), 0);
        let gate = Arc::new(std::sync::Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let (ledger, gate) = (ledger.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    ledger.reserve(&format!("s{i}"), 100)
                })
            })
            .collect();
        let passed = threads.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count();
        assert_eq!(passed, 1, "one call fits under the ceiling, and only one");
        assert_eq!(ledger.spent(), (0, 100));
    }
}

#[test]
fn s4_f2_only_the_calls_a_model_session_makes_go_to_the_provider() {
    use kernel::model::admitted;
    let ok = |p: Provider, m: &str, path: &str| admitted(p, m, path, &serde_json::json!({})).is_ok();
    // what the three harnesses were seen to ask for
    assert!(ok(Provider::Anthropic, "POST", "/v1/messages?beta=true"));
    assert!(ok(Provider::Anthropic, "POST", "/v1/messages"));
    assert!(ok(Provider::Anthropic, "POST", "/v1/messages/count_tokens?beta=true"));
    assert!(ok(Provider::Openai, "POST", "/v1/responses"));
    assert!(ok(Provider::Openai, "POST", "/v1/chat/completions"));
    assert!(ok(Provider::Gemini, "POST", "/v1beta/models/gemini-3.6-flash:streamGenerateContent?alt=sse"));
    assert!(ok(Provider::Gemini, "POST", "/v1beta/models/gemini-3.6-flash:generateContent"));
    assert!(ok(Provider::Gemini, "POST", "/v1beta/models/gemini-3.6-flash:countTokens"));
    for (p, m, path) in [
        (Provider::Anthropic, "DELETE", "/v1/files/file_owner_data"),
        (Provider::Anthropic, "GET", "/v1/files"),
        (Provider::Anthropic, "GET", "/v1/organization/api_keys"),
        (Provider::Anthropic, "POST", "/v1/messages/batches"),
        (Provider::Anthropic, "GET", "/v1/messages"),
        (Provider::Anthropic, "PUT", "/v1/messages"),
        (Provider::Anthropic, "POST", "/v1/messages/../files"),
        (Provider::Anthropic, "POST", "/v1/messages%2f..%2ffiles"),
        (Provider::Anthropic, "POST", "/v1/%6dessages"),
        (Provider::Anthropic, "POST", "/v1/messages?beta=true&x=1"),
        (Provider::Anthropic, "POST", "/v1/messages?url=https://elsewhere"),
        (Provider::Anthropic, "POST", "/v1/messages\t"),
        (Provider::Anthropic, "POST", "/v1/responses"),
        (Provider::Openai, "GET", "/v1/responses"),
        (Provider::Openai, "POST", "/v1/batches"),
        (Provider::Openai, "POST", "/v1/files"),
        (Provider::Openai, "GET", "/v1/responses/resp_1"),
        (Provider::Openai, "POST", "/v1/responses/resp_1/cancel"),
        (Provider::Gemini, "POST", "/v1beta/models/gemini-3.6-flash:batchGenerateContent"),
        (Provider::Gemini, "POST", "/v1beta/models/../files:generateContent"),
        (Provider::Gemini, "POST", "/v1beta/models/a/b:generateContent"),
        (Provider::Gemini, "POST", "/v1beta/cachedContents"),
        (Provider::Gemini, "GET", "/v1beta/files"),
        (Provider::Gemini, "POST", "/v1beta/models/gemini-3.6-flash:generateContent?key=x"),
    ] {
        assert!(!ok(p, m, path), "{m} {path} was let through");
    }
}

#[test]
fn s4_f2_a_refused_call_never_reaches_the_provider_with_the_credential() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    for (method, path) in [("DELETE", "/v1/files/f"), ("GET", "/v1/organization/api_keys"), ("POST", "/v1/messages/batches")] {
        let request = format!("{method} {path} HTTP/1.1\r\n{}content-length: 2\r\n\r\n{{}}", bearer(STAND_IN));
        let answer = ask_raw(l.port(), request.as_bytes());
        assert!(answer.starts_with("HTTP/1.1 403"), "{method} {path}: {answer}");
    }
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn s4_f2_inside_an_allowed_call_work_the_proxy_does_not_count_is_refused() {
    use kernel::model::admitted;
    let a = |p: Provider, path: &str, body: serde_json::Value| admitted(p, "POST", path, &body);
    let msg = "/v1/messages";
    // what a harness sends: its own tools, and Anthropic's tools that run on the caller's side
    assert!(a(Provider::Anthropic, msg, serde_json::json!({ "tools": [{ "name": "Bash", "input_schema": {} }, { "type": "bash_20250124", "name": "bash" }, { "type": "custom", "name": "x" }] })).is_ok());
    for body in [
        serde_json::json!({ "tools": [{ "type": "web_search_20260209", "name": "web_search" }] }),
        serde_json::json!({ "tools": [{ "type": "code_execution_20260521", "name": "code_execution" }] }),
        serde_json::json!({ "tools": [{ "type": "mcp_toolset", "mcp_server_name": "m" }] }),
        serde_json::json!({ "mcp_servers": [{ "type": "url", "url": "https://elsewhere", "name": "m" }] }),
        serde_json::json!({ "container": { "skills": [] } }),
        serde_json::json!({ "speed": "fast" }),
    ] {
        assert!(a(Provider::Anthropic, msg, body.clone()).is_err(), "{body}");
    }
    let resp = "/v1/responses";
    assert!(a(Provider::Openai, resp, serde_json::json!({ "tools": [{ "type": "function", "name": "f" }, { "type": "custom", "name": "apply_patch" }] })).is_ok());
    for body in [
        serde_json::json!({ "background": true }),
        serde_json::json!({ "prompt": { "id": "pmpt_1" } }),
        serde_json::json!({ "tools": [{ "type": "web_search" }] }),
        serde_json::json!({ "tools": [{ "type": "file_search" }] }),
        serde_json::json!({ "tools": [{ "type": "code_interpreter" }] }),
        serde_json::json!({ "tools": [{ "type": "mcp", "server_url": "https://elsewhere" }] }),
        serde_json::json!({ "service_tier": "priority" }),
    ] {
        assert!(a(Provider::Openai, resp, body.clone()).is_err(), "{body}");
    }
    assert!(a(Provider::Openai, "/v1/chat/completions", serde_json::json!({ "web_search_options": {} })).is_err());
    let gem = "/v1beta/models/gemini-3.6-flash:generateContent";
    assert!(a(Provider::Gemini, gem, serde_json::json!({ "tools": [{ "functionDeclarations": [] }] })).is_ok());
    for body in [
        serde_json::json!({ "tools": [{ "googleSearch": {} }] }),
        serde_json::json!({ "tools": [{ "google_search": {} }] }),
        serde_json::json!({ "tools": [{ "codeExecution": {} }] }),
        serde_json::json!({ "tools": [{ "urlContext": {} }] }),
    ] {
        assert!(a(Provider::Gemini, gem, body.clone()).is_err(), "{body}");
    }
}

#[test]
fn s4_f3_a_stream_cut_after_its_first_usage_figure_is_charged_what_was_held() {
    let p = provider(CUT);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    call(l.port(), &bearer(STAND_IN), BODY);
    let m = l.metered();
    assert_eq!(m.get("unread"), Some(&1), "{m:?}");
    assert!(m["cost"] >= 64_000, "the reservation, not one token of output: {m:?}");
}

#[test]
fn s4_f3_a_session_that_ends_while_a_call_is_at_the_provider_is_charged_for_it() {
    // the provider answers after the session is over: what was held is charged, not dropped
    let p = slow_provider(STREAM, 1_000);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    let port = l.port();
    let caller = std::thread::spawn(move || call(port, &bearer(STAND_IN), BODY));
    std::thread::sleep(Duration::from_millis(300));
    let m = l.finish(Duration::from_millis(200));
    assert_eq!(m.get("unsettled"), Some(&1), "{m:?}");
    assert!(m["cost"] >= 64_000, "{m:?}");
    assert_eq!(ledger.close("w"), m["cost"], "and the day counts it");
    assert_eq!(ledger.spent(), (m["cost"], 0));
    let _ = caller.join();
    // the call's own thread reaches its end after the provider answers: it does not settle again
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(ledger.spent(), (m["cost"], 0));
    assert_eq!(l.metered()["cost"], m["cost"]);
    drop(l);

    // a call that ends within the wait is settled as it was answered
    let p = slow_provider(STREAM, 200);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    let port = l.port();
    let caller = std::thread::spawn(move || call(port, &bearer(STAND_IN), BODY));
    std::thread::sleep(Duration::from_millis(100));
    let m = l.finish(Duration::from_secs(5));
    assert_eq!((m["cost"], m.get("unsettled")), (350, None), "{m:?}");
    let _ = caller.join();
}

/// A body the proxy cannot read as JSON is a body it cannot vet for work it does not count:
/// a request that names a content-encoding, or is not JSON at all, would pass every check of
/// `admitted` with its tools unseen, and go to the provider with the credential on it.
#[test]
fn a_body_the_proxy_cannot_read_is_not_sent_to_the_provider() {
    let p = provider(STREAM);
    let l = lease(p.port, &Arc::new(Ledger::default()));
    for (extra, body) in [("content-encoding: gzip\r\n", "\u{1f}\u{8b}opaque"), ("", "not json at all"), ("", r#"["tools"]"#)] {
        let request = format!("POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\n{}{extra}content-length: {}\r\n\r\n{body}", bearer(STAND_IN), body.len());
        let answer = ask_raw(l.port(), request.as_bytes());
        assert!(answer.starts_with("HTTP/1.1 403"), "{extra}{body}: {answer}");
    }
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn a_call_still_being_read_when_the_session_ends_is_not_sent_afterwards() {
    // The trace the model in ekip/models/model_proxy_session.qnt finds: a call is accepted
    // (Reading), the session finishes (Closing, Closed), and only then the call reserves and
    // goes to the provider with the credential. Finishing closes the session to new calls.
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    let l = lease(p.port, &ledger);
    let mut s = TcpStream::connect(("127.0.0.1", l.port())).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let head = format!("POST /v1/messages?beta=true HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\nauthorization: Bearer {STAND_IN}\r\ncontent-length: {}\r\n\r\n", BODY.len());
    s.write_all(head.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let m = l.finish(Duration::from_millis(50));
    assert_eq!(ledger.close("w"), m.get("cost").copied().unwrap_or(0));
    // the body arrives after the end
    s.write_all(BODY.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    std::thread::sleep(Duration::from_millis(300));
    assert!(p.sent.lock().unwrap().is_empty(), "a call that began before the end was sent after it");
    assert_eq!(ledger.spent(), (0, 0), "and the day counts nothing for the closed session");
}

#[test]
fn upstream_outage_rate_limit_and_refusal_are_distinct_from_local_errors() {
    use kernel::recovery::Reason;
    let ledger = Arc::new(Ledger::default());
    for (wire, expected, retry) in [
        ("HTTP/1.1 503 Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", Reason::ProviderUnavailable, None),
        ("HTTP/1.1 429 Rate Limited\r\nretry-after: 13\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", Reason::RateLimited, Some(13_000)),
        ("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", Reason::AuthenticationRequired, None),
        ("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n", Reason::PolicyRefusal, None),
    ] {
        let p = provider(wire);
        let l = lease(p.port, &ledger);
        let _ = call(l.port(), &bearer(STAND_IN), BODY);
        l.finish(Duration::from_secs(2));
        let stop = l.provider_stop().unwrap();
        assert_eq!((stop.reason, stop.retry_after_ms), (expected, retry));
    }
    // a harness calls again by itself: every answer an outage is still an outage
    for wire in ["HTTP/1.1 503 Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", "HTTP/1.1 529 Overloaded\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"] {
        let p = provider(wire);
        let l = lease(p.port, &ledger);
        for _ in 0..3 {
            let _ = call(l.port(), &bearer(STAND_IN), BODY);
        }
        l.finish(Duration::from_secs(2));
        assert_eq!(l.provider_stop().map(|s| s.reason), Some(Reason::ProviderUnavailable), "{wire}");
    }
    // and one call that got through, or that the proxy turned away, is not
    let two = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = two.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for wire in ["HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}", "HTTP/1.1 503 Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"] {
            let (mut s, _) = two.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(wire.as_bytes());
        }
    });
    let l = lease(port, &ledger);
    assert!(call(l.port(), &bearer(STAND_IN), BODY).starts_with("HTTP/1.1 200"));
    assert!(call(l.port(), &bearer(STAND_IN), BODY).starts_with("HTTP/1.1 503"));
    l.finish(Duration::from_secs(2));
    assert_eq!(l.provider_stop(), None);
    let p = provider(STREAM);
    let l = lease(p.port, &ledger);
    let _ = call(l.port(), &bearer("wrong"), BODY);
    l.finish(Duration::from_secs(2));
    assert_eq!(l.provider_stop(), None);
}
