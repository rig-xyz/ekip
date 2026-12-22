//! Step 4, served and with no model: a body whose entry routes its model through the node's
//! proxy, against a stand-in provider and a dummy credential. The body is a shell script that
//! calls its model with curl, as a harness would, and writes down what it was given.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;
#[path = "common/provider.rs"]
mod provider;

use bench::*;
use kernel::body::{Profile, Spec};
use kernel::meter::{Ceiling, Provider};
use kernel::model::Route;
use kernel::node::Note;
use provider::*;
use std::collections::BTreeMap;

const ASK: &str = r#"{"model":"claude-haiku-5-5","max_tokens":1000,"messages":[]}"#;

/// A body that writes down its environment, calls its model once through the proxy, and ends.
fn caller(port: u16) -> Spec {
    let script = format!("cat > /dev/null; env > env.txt; /usr/bin/curl -s -o answer.txt -H \"authorization: Bearer $KEY\" -H 'content-type: application/json' --data '{ASK}' \"$MODEL/v1/messages\"; echo $? > curl.txt");
    let mut spec = Spec::command(vec!["/bin/sh".into(), "-c".into(), script], BTreeMap::from([("MODEL".to_string(), "{model_proxy}".to_string()), ("KEY".to_string(), "{stand_in}".to_string())]));
    spec.metered = Some(Route { provider: Provider::Anthropic, upstream: format!("http://127.0.0.1:{port}"), secret: "claude".into(), header: "authorization".into(), scheme: "Bearer ".into() });
    spec
}

fn served(name: &str, profile: Profile, bodies: BTreeMap<String, Spec>) -> Bench {
    let b = bench(name, profile, &bodies);
    b.cli.store.save_secret("claude", CREDENTIAL.as_bytes()).unwrap();
    b
}

fn a_session_calls_its_model_and_never_holds_the_credential(profile: Profile, name: &str) {
    let p = provider(STREAM);
    let b = served(name, profile, BTreeMap::from([("caller".to_string(), caller(p.port))]));
    let a = b.spawn("a", "caller", "call once");
    b.run(1);
    let home = b.habitat(&a);
    assert_eq!(std::fs::read_to_string(home.join("curl.txt")).unwrap().trim(), "0", "the call went through");
    assert!(std::fs::read_to_string(home.join("answer.txt")).unwrap().contains("message_delta"));
    let env = std::fs::read_to_string(home.join("env.txt")).unwrap();
    assert!(!env.contains(CREDENTIAL), "the body never had the credential");
    assert!(env.contains("KEY=ekip-stand-in-") && env.contains("MODEL=http://127.0.0.1:"), "{env}");
    // the provider had it, and only it
    let sent = p.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].head.contains(&format!("authorization: Bearer {CREDENTIAL}")));
    // counted in the close record, apart from what the body said
    let s = &b.sessions()[0];
    assert_eq!((s.metered["calls"], s.metered["cost"]), (1, 350));
    let day = b.serving.ask(|node| node.k.day(node.now()).unwrap());
    assert_eq!(day.spent, 350);
    // and the credential is nowhere in the log
    let lines: String = std::fs::read_dir(b.dir.join(format!(".{}", kernel::NAME)).join("log")).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert!(!lines.contains(CREDENTIAL));
    assert!(!lines.contains("ekip-stand-in-"), "nor the stand-in");
}

#[test]
fn a_plain_session_calls_its_model_through_the_proxy() {
    a_session_calls_its_model_and_never_holds_the_credential(Profile::Plain, "metered-plain");
}

#[test]
fn a_sealed_session_reaches_its_proxy_and_nothing_else() {
    a_session_calls_its_model_and_never_holds_the_credential(Profile::Sealed, "metered-sealed");
}

#[test]
fn with_a_ceiling_a_body_whose_model_the_proxy_cannot_count_does_not_run() {
    let mut tunnel = Spec::command(vec!["/bin/sh".into(), "-c".into(), "cat > /dev/null".into()], BTreeMap::new());
    tunnel.model_hosts = vec!["api.anthropic.com".into()];
    let b = served("ceiling-tunnel", Profile::Plain, BTreeMap::from([("tunnel".to_string(), tunnel)]));
    b.ada().set_ceiling(&Ceiling { per_day: 10_000_000, day_starts: 0, reserve: 0 }).unwrap();
    b.spawn("t", "tunnel", "x");
    b.advance(SETTLE);
    until("the node says why", || b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains("ceiling"))));
    assert!(b.sessions().is_empty());
}

#[test]
fn once_less_than_the_reserve_is_left_no_new_session_opens() {
    let p = provider(STREAM);
    let b = served("ceiling-reserve", Profile::Plain, BTreeMap::from([("caller".to_string(), caller(p.port))]));
    // a call holds about 64,012 and costs 350: with 64,500 a day and 64,200 kept back, the
    // first session opens and its one call leaves 64,150, under the reserve
    b.ada().set_ceiling(&Ceiling { per_day: 64_500, day_starts: 0, reserve: 64_200 }).unwrap();
    b.spawn("a", "caller", "call once");
    b.run(1);
    b.spawn("b", "caller", "call once");
    b.advance(SETTLE);
    let started = std::time::Instant::now();
    while !b.notes().iter().any(|n| matches!(n, Note::Ceiling { per_day: 64_500, .. })) {
        assert!(started.elapsed().as_secs() < 20, "the node did not say the day is spent: {:?}", b.notes());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    b.advance(SETTLE);
    assert_eq!(b.sessions().len(), 1, "the second agent waits");
    // a person raises the ceiling, and it runs
    b.ada().set_ceiling(&Ceiling { per_day: 1_000_000, day_starts: 0, reserve: 64_200 }).unwrap();
    b.run(2);
    assert_eq!(p.sent.lock().unwrap().len(), 2);
}

#[test]
fn an_entry_that_hands_the_body_the_secret_the_proxy_holds_is_refused() {
    let mut spec = caller(1);
    spec.secret_env.insert("ANTHROPIC_API_KEY".into(), "claude".into());
    assert!(spec.check().is_err());
}

#[test]
fn two_provider_handoff_through_real_proxy_and_mcp() {
    let bad = provider("HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let good = provider("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}");
    let fake = |name: &str| vec![env!("CARGO_BIN_EXE_fake-acp").to_string(),format!("handoff-{name}")];
    let mut bodies = BTreeMap::new();
    bodies.insert("scheduler".into(), Spec { acp: fake("scheduler"), ..Spec::default() });
    for (name, port, kind) in [("primary",bad.port,Provider::Anthropic),("backup",good.port,Provider::Openai)] {
        let template = caller(port);
        let mut route = template.metered.unwrap();
        route.provider = kind;
        bodies.insert(name.into(), Spec { acp:fake(name),env:template.env,metered:Some(route),..Spec::default() });
    }
    let b = served("022-pool-proxy", Profile::Sealed, bodies);
    let owner = b.spawn("scheduler","scheduler","");
    b.run(1);
    let primary = b.spawn("first","primary",&owner.key);
    let backup = b.spawn("second","backup",&owner.key);
    b.run(3);
    b.mention(&owner);
    b.run(4);
    assert_eq!(b.tagged("ekip-assignment-v1"),1,"{:?}",b.notes());
    b.run(5);
    let agents = b.serving.ask(|n| n.inspect(Some("agents")));
    let row = agents["agents"].as_array().unwrap().iter().find(|r| r["key"]==primary.key).unwrap();
    assert_eq!(row["last_signal"]["reason"],"provider_unavailable","{:?}",b.notes());
    assert_eq!(row["last_signal"]["no_work"],true);
    b.advance(2_000);
    b.mention(&owner);
    b.run(6);
    assert_eq!(b.tagged("ekip-assignment-v1"),2,"{:?}",b.notes());
    b.run(7);
    b.advance(61_000);
    assert_eq!(b.sessions().len(),7);
    assert_eq!(b.tagged("finished-once"),1,"{:?}",b.notes());
    assert_eq!(b.events("finished-once")[0].event.by,backup.key);
    assert_eq!(bad.sent.lock().unwrap().len(),1);
    assert_eq!(good.sent.lock().unwrap().len(),1);
}
