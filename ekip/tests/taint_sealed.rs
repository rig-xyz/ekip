//! Step 5, part 1, in sealed habitats: which bodies start their sessions tainted. One that may
//! reach hosts besides its model's, every session. One that listens, and Antigravity, only
//! when a person asked for strict taint on the entry.

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::body::{Harness, Profile, Spec};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}

fn fake(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string()], ..Spec::default() }
}

fn agy() -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), "worker".to_string(), "stdio".to_string()], harness: Some(Harness::Agy), bridge: Some(PathBuf::from(env!("CARGO_BIN_EXE_ekip-bridge"))), ..Spec::default() }
}

#[test]
fn a_body_that_listens_or_searches_starts_clean_unless_taint_is_strict() {
    let bodies = BTreeMap::from([
        ("listens".to_string(), Spec { listen: true, ..scripted("environment") }),
        ("searches".to_string(), agy()),
        ("strict-listens".to_string(), Spec { listen: true, strict_taint: true, ..scripted("environment") }),
        ("strict-searches".to_string(), Spec { strict_taint: true, ..agy() }),
        ("neither".to_string(), fake("worker")),
    ]);
    let b = bench("t5-reach", Profile::Sealed, &bodies);
    let lis = b.spawn("lis", "listens", "");
    let sea = b.spawn("sea", "searches", "");
    let slis = b.spawn("slis", "strict-listens", "");
    let ssea = b.spawn("ssea", "strict-searches", "");
    let nei = b.spawn("nei", "neither", "");
    b.run(5);
    let wrote = |agent: &kernel::agent::Agent, tag: &str| b.events(tag).into_iter().find(|f| f.event.by == agent.key).unwrap_or_else(|| panic!("{:?}", b.notes()));
    assert!(!wrote(&lis, "environment").tainted, "a body that listens starts clean");
    assert!(!wrote(&sea, "ready").tainted, "an Antigravity body starts clean");
    assert!(wrote(&slis, "environment").tainted, "with strict taint, a body that listens starts tainted");
    assert!(wrote(&ssea, "ready").tainted, "with strict taint, an Antigravity body starts tainted");
    assert!(!wrote(&nei, "ready").tainted);
    assert!(!b.cli.store.state.join("tainted").exists());
    // what the entry says about itself
    assert!(Spec { listen: true, ..scripted("x") }.starts_tainted().is_none());
    assert!(Spec { listen: true, strict_taint: true, ..scripted("x") }.starts_tainted().unwrap().contains("listen"));
    assert!(Spec { other_hosts: vec!["example.com".into()], ..scripted("x") }.starts_tainted().unwrap().contains("hosts"));
    assert!(Spec { strict_taint: true, ..scripted("x") }.starts_tainted().is_none(), "strict taint on a body that neither listens nor searches changes nothing");
}

#[test]
fn a_body_that_reaches_beyond_its_model_starts_tainted_every_session() {
    let wide = Spec { model_hosts: vec!["localhost:1".to_string()], other_hosts: vec!["localhost:2".to_string()], ..scripted("environment") };
    let b = bench("t5-other-hosts", Profile::Sealed, &BTreeMap::from([("wide".to_string(), wide)]));
    let agent = b.spawn("wide", "wide", "");
    b.run(1);
    b.mention(&agent);
    b.run(2);
    let said: Vec<bool> = b.events("environment").into_iter().filter(|f| f.event.by == agent.key).map(|f| f.tainted).collect();
    assert_eq!(said, [true, true], "{:?}", b.notes());
}

#[test]
fn s5p1_b1_a_plain_habitat_honours_what_the_entry_says() {
    // a plain habitat is no taint boundary at all; what the entry says of the body still counts
    let wide = Spec { other_hosts: vec!["localhost:2".to_string()], ..scripted("environment") };
    let b = bench("t5-plain", Profile::Plain, &BTreeMap::from([("wide".to_string(), wide), ("plain".to_string(), scripted("environment"))]));
    let (wide, plain) = (b.spawn("wide", "wide", ""), b.spawn("plain", "plain", ""));
    b.run(2);
    let tainted = |agent: &kernel::agent::Agent| b.events("environment").into_iter().find(|f| f.event.by == agent.key).unwrap_or_else(|| panic!("{:?}", b.notes())).tainted;
    assert!(tainted(&wide));
    assert!(!tainted(&plain));
}
