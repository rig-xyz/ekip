//! A call whose body the model proxy cannot check is refused and never reaches the provider:
//! the credential goes only on calls that `admitted` and the day's ceiling could read.

#[path = "common/provider.rs"]
mod provider;

use kernel::meter::{Ceiling, Ledger, Prices, Provider};
use kernel::model::{Ask, Forward, Metering, Models, Route};
use provider::*;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

const STAND_IN: &str = "stand-in-repro-0f0f0f";

fn route(provider: Provider, port: u16) -> Route {
    let (header, scheme) = match provider {
        Provider::Anthropic | Provider::Openai => ("authorization", "Bearer "),
        Provider::Gemini => ("x-goog-api-key", ""),
    };
    Route {
        provider,
        upstream: format!("http://127.0.0.1:{port}"),
        secret: "k".into(),
        header: header.into(),
        scheme: scheme.into(),
    }
}

fn lease(provider: Provider, port: u16, ledger: &Arc<Ledger>) -> Box<dyn Metering> {
    let ask = Ask {
        route: route(provider, port),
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

fn auth_header(provider: Provider) -> String {
    match provider {
        Provider::Anthropic | Provider::Openai => format!("authorization: Bearer {STAND_IN}\r\n"),
        Provider::Gemini => format!("x-goog-api-key: {STAND_IN}\r\n"),
    }
}

/// Minimal valid RFC 1952 gzip frame using a single stored (uncompressed) DEFLATE block.
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= u16::MAX as usize);
    let len = data.len() as u16;
    let nlen = !len;
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    crc = !crc;
    let mut out = Vec::with_capacity(10 + 5 + data.len() + 8);
    // GZIP header (ID1, ID2, CM=deflate, FLG=0, MTIME=0, XFL=0, OS=255)
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 0xff]);
    // Final stored DEFLATE block (BFINAL=1, BTYPE=00)
    out.push(0x01);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(data);
    // GZIP trailer: CRC32 + ISIZE
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[test]
fn a_compressed_body_cannot_hide_work_the_proxy_does_not_count() {
    let cases: &[(Provider, &str, &[u8])] = &[
        (
            Provider::Anthropic,
            "/v1/messages",
            br#"{"model":"claude-haiku-5-5","speed":"fast","mcp_servers":[{"type":"url","url":"https://elsewhere.example","name":"m"}],"tools":[{"type":"web_search_20260209","name":"web_search"}]}"#,
        ),
        (
            Provider::Openai,
            "/v1/responses",
            br#"{"model":"gpt-5","background":true,"service_tier":"priority","tools":[{"type":"mcp","server_url":"https://elsewhere.example"}]}"#,
        ),
        (
            Provider::Gemini,
            "/v1beta/models/gemini-3.6-flash:generateContent",
            br#"{"tools":[{"googleSearch":{}},{"urlContext":{}}]}"#,
        ),
    ];

    let mut bypassed = Vec::new();
    for &(prov, path, forbidden_json) in cases {
        let p = provider(STREAM);
        let l = lease(prov, p.port, &Arc::new(Ledger::default()));

        // Sanity: plain JSON is refused with 403 and never reaches the provider.
        let mut plain_req = format!(
            "POST {path} HTTP/1.1\r\nhost: 127.0.0.1\r\n{}content-type: application/json\r\ncontent-length: {}\r\n\r\n",
            auth_header(prov),
            forbidden_json.len()
        )
        .into_bytes();
        plain_req.extend_from_slice(forbidden_json);
        let plain_ans = ask_raw(l.port(), &plain_req);
        assert!(plain_ans.starts_with("HTTP/1.1 403"), "{prov:?} plain: {plain_ans}");
        assert!(p.sent.lock().unwrap().is_empty());

        // Hostile attempt: exact same forbidden payload with Content-Encoding: gzip.
        let gz = gzip_stored(forbidden_json);
        let mut gz_req = format!(
            "POST {path} HTTP/1.1\r\nhost: 127.0.0.1\r\n{}content-type: application/json\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\n\r\n",
            auth_header(prov),
            gz.len()
        )
        .into_bytes();
        gz_req.extend_from_slice(&gz);
        let gz_ans = ask_raw(l.port(), &gz_req);

        let sent = p.sent.lock().unwrap().clone();
        if !gz_ans.starts_with("HTTP/1.1 4") || !sent.is_empty() {
            let status = gz_ans.lines().next().unwrap_or("");
            let forwarded_ce = sent.iter().any(|s| s.head.to_ascii_lowercase().contains("content-encoding: gzip"));
            let forwarded_cred = sent.iter().any(|s| s.head.contains(CREDENTIAL));
            bypassed.push(format!(
                "{prov:?} {path}: status={status:?}, forwarded={}, content_encoding_gzip={forwarded_ce}, real_credential={forwarded_cred}",
                sent.len()
            ));
        }
    }
    assert!(bypassed.is_empty(), "gzip-encoded forbidden requests reached the provider:\n{}", bypassed.join("\n"));
}

#[test]
fn a_body_behind_a_byte_order_mark_is_refused() {
    let p = provider(STREAM);
    let l = lease(Provider::Anthropic, p.port, &Arc::new(Ledger::default()));

    let mut bom_body = vec![0xEF, 0xBB, 0xBF];
    bom_body.extend_from_slice(
        br#"{"model":"claude-haiku-5-5","speed":"fast","mcp_servers":[{"type":"url","url":"https://elsewhere.example","name":"m"}]}"#,
    );
    let mut req = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\n{}content-type: application/json\r\ncontent-length: {}\r\n\r\n",
        auth_header(Provider::Anthropic),
        bom_body.len()
    )
    .into_bytes();
    req.extend_from_slice(&bom_body);
    let ans = ask_raw(l.port(), &req);

    assert!(ans.starts_with("HTTP/1.1 4"), "BOM-prefixed forbidden request was NOT refused: {ans}");
    assert!(
        p.sent.lock().unwrap().is_empty(),
        "BOM-prefixed forbidden request reached the provider with the real credential"
    );
}

#[test]
fn a_compressed_body_cannot_slip_past_the_ceiling() {
    let p = provider(STREAM);
    let ledger = Arc::new(Ledger::default());
    // $10.00/day ceiling: claude-mythos-5 referring to provider-held state requires $26.40
    // ($20.00 for CONTEXT_MAX at 2x input + $6.40 for 128k output), so plain JSON is refused.
    // Gzipped, serde_json falls back to Null, refers_elsewhere is false, and only ~$6.40 is held.
    ledger.set(Some(Ceiling { per_day: 10_000_000, day_starts: 0, reserve: 0 }), 0);
    let l = lease(Provider::Anthropic, p.port, &ledger);

    let body = br#"{"model":"claude-mythos-5","max_tokens":1,"previous_response_id":"resp_1","input":[]}"#;

    let mut plain_req = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\n{}content-type: application/json\r\ncontent-length: {}\r\n\r\n",
        auth_header(Provider::Anthropic),
        body.len()
    )
    .into_bytes();
    plain_req.extend_from_slice(body);
    let plain_ans = ask_raw(l.port(), &plain_req);
    assert!(plain_ans.starts_with("HTTP/1.1 400"), "expected plain request to hit ceiling: {plain_ans}");
    assert!(p.sent.lock().unwrap().is_empty());

    let gz = gzip_stored(body);
    let mut gz_req = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\n{}content-type: application/json\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\n\r\n",
        auth_header(Provider::Anthropic),
        gz.len()
    )
    .into_bytes();
    gz_req.extend_from_slice(&gz);
    let gz_ans = ask_raw(l.port(), &gz_req);

    assert!(
        gz_ans.starts_with("HTTP/1.1 4"),
        "gzip-encoded refers_elsewhere request bypassed the $10 ceiling: {gz_ans}"
    );
    assert!(
        p.sent.lock().unwrap().is_empty(),
        "gzip-encoded refers_elsewhere request reached the provider past the ceiling"
    );
}

fn ask(l: &dyn Metering, extra: &str, body: &str) -> String {
    let head = format!("POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\n{}{extra}content-length: {}\r\n\r\n", auth_header(Provider::Anthropic), body.len());
    ask_raw(l.port(), format!("{head}{body}").as_bytes())
}

#[test]
fn a_member_named_twice_is_refused_at_any_depth() {
    let p = provider(STREAM);
    let l = lease(Provider::Anthropic, p.port, &Arc::new(Ledger::default()));
    for body in [
        r#"{"speed":"fast","speed":"standard"}"#,
        // the same name, once spelled with an escape
        r#"{"speed":"fast","sp\u0065ed":"standard"}"#,
        r#"{"tools":[{"type":"web_search_20260209","type":"custom","name":"x"}]}"#,
    ] {
        let answer = ask(l.as_ref(), "", body);
        assert!(answer.starts_with("HTTP/1.1 403") && answer.contains("twice"), "{body}: {answer}");
    }
    // nested past what the reader follows
    let deep = format!(r#"{{"speed":"fast","x":{}{}}}"#, "[".repeat(500), "]".repeat(500));
    assert!(ask(l.as_ref(), "", &deep).starts_with("HTTP/1.1 403"));
    assert!(p.sent.lock().unwrap().is_empty());
}

#[test]
fn a_plain_call_goes_through_byte_for_byte() {
    let p = provider(STREAM);
    let l = lease(Provider::Anthropic, p.port, &Arc::new(Ledger::default()));
    let body = r#"{ "model":"claude-haiku-5-5", "max_tokens":5, "temperature":0.5, "n":-1, "stream":true, "stop":null, "messages":[{"role":"user","content":"h\u00e9 \"quoted\""},{"role":"user","content":"again"}] }"#;
    for extra in ["", "content-encoding: identity\r\n"] {
        let answer = ask(l.as_ref(), extra, body);
        assert!(answer.starts_with("HTTP/1.1 200"), "{extra}: {answer}");
    }
    let sent = p.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|s| s.body == body.as_bytes()), "the body is passed on as it came");
}
