//! A session is ended for stalling, not for how long it has run; the day's budget ends sessions
//! that are running; each is warned first and has a grace period to write its journal. A node
//! on a clock the test holds, with a stand-in body that reports what the test tells it.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use world::setup;
use kernel::agent::How;
use kernel::body::{Body as BodyTrait, Ended, Habitat, Opening, Running};
use kernel::node::{Node, Options, Tokens};
use kernel::wake::Config;
use kernel::{Kernel, Rule};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// What a test tells a session's body, and what the node asked of it.
#[derive(Clone, Default)]
struct Probe {
    token: Arc<Mutex<String>>,
    /// Milliseconds since the body last did anything, or none when it cannot tell.
    idle: Arc<Mutex<Option<u64>>>,
    tokens: Arc<AtomicU64>,
    wound: Arc<AtomicU64>,
    over: Arc<Mutex<Option<Ended>>>,
}
struct Probing(Probe);

impl BodyTrait for Probe {
    fn open(&self, o: &Opening, _habitat: &dyn Habitat) -> kernel::Result<Box<dyn Running>> {
        *self.token.lock().unwrap() = o.token.to_string();
        Ok(Box::new(Probing(self.clone())))
    }
}

impl Running for Probing {
    fn poll(&mut self) -> Option<Ended> {
        self.0.over.lock().unwrap().clone()
    }
    fn stop(&mut self) {
        *self.0.over.lock().unwrap() = Some(Ended { ok: false, capped: true, detail: "stopped".into(), ..Ended::default() });
    }
    fn wind_down(&mut self) -> bool {
        self.0.wound.fetch_add(1, Ordering::SeqCst);
        true
    }
    fn idle_ms(&self) -> Option<u64> {
        *self.0.idle.lock().unwrap()
    }
    fn tokens(&self) -> Option<u64> {
        Some(self.0.tokens.load(Ordering::SeqCst))
    }
}

struct Rig {
    node: Node,
    time: Arc<AtomicU64>,
    probe: Probe,
}

fn rig(name: &str) -> Rig {
    let probe = Probe::default();
    let dir = folder(name);
    let time = Arc::new(AtomicU64::new(1_000_000));
    let k = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    let bodies: BTreeMap<String, Box<dyn BodyTrait>> = BTreeMap::from([("probe".to_string(), Box::new(probe.clone()) as Box<dyn BodyTrait>)]);
    // a stall limit of five seconds, and a grace of one
    let options = Options { wake: Config { window_ms: 0, jitter_ms: 0, max_running: 8, session_cap_ms: 5_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }, habitats: Some(dir.join("habitats")), profile: kernel::body::Profile::Plain, grace_ms: 1_000, ..Options::default() };
    let clock = time.clone();
    let mut node = Node::new(k, Arc::new(move || clock.load(Ordering::SeqCst)), options, bodies, "http://127.0.0.1:0/mcp".into(), Tokens::default()).unwrap();
    let gives = [kernel::agent::Give::new(kernel::What::Read, Some(&board), false), kernel::agent::Give::new(kernel::What::Write, Some(&board), false)];
    node.k.session_as("ada").unwrap().spawn(Some("kay"), "", "probe", &gives, None).unwrap();
    node.tick().unwrap();
    node.tick().unwrap();
    assert_eq!(node.running(), 1);
    Rig { node, time, probe }
}

impl Rig {
    fn after(&mut self, ms: u64) {
        self.time.fetch_add(ms, Ordering::SeqCst);
        self.node.tick().unwrap();
    }
    fn how(&self) -> Option<How> {
        self.node.k.sessions().unwrap().pop().unwrap().how
    }
    fn call(&mut self) -> kernel::node::Reply {
        let token = self.probe.token.lock().unwrap().clone();
        self.node.call(&token, "inspect", json!({ "scope": "limits" }))
    }
}

#[test]
fn a_session_that_keeps_calling_is_never_ended_for_how_long_it_has_run() {
    let mut r = rig("stall-long");
    // an hour in steps of four seconds, a call at each: far past the five-second limit
    for _ in 0..900 {
        r.after(4_000);
        assert!(r.call().warning.is_none());
    }
    assert_eq!((r.how(), r.node.running(), r.probe.wound.load(Ordering::SeqCst)), (None, 1, 0));
}

#[test]
fn a_stalled_session_is_warned_then_given_its_grace_then_ended() {
    let mut r = rig("stall-ends");
    r.after(5_000);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 0), "at the limit, not past it");
    r.after(1);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 0), "warned, and in its grace");
    r.after(1_000);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 0), "the grace is not over until it is past");
    r.after(1);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 1), "asked to end its turn");
    r.after(kernel::body::WIND_DOWN_MS + 1);
    assert_eq!(r.how(), Some(How::Capped));
}

#[test]
fn a_session_that_calls_in_its_grace_is_told_and_is_not_ended() {
    let mut r = rig("stall-recovers");
    r.after(6_000);
    r.after(500);
    let reply = r.call();
    let told = reply.warning.expect("the warning comes on its next call");
    let told = told["notice"].as_str().unwrap().to_string();
    assert!(told.contains("about to be ended") && told.contains("no tool call") && told.contains("journal"), "{told}");
    // it is told once, and a session that is working again is not ended
    r.after(900);
    assert!(r.call().warning.is_none());
    r.after(900);
    r.after(900);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 0));
    // and stalls again: a new warning, and a new grace
    r.after(6_000);
    assert_eq!(r.probe.wound.load(Ordering::SeqCst), 0);
    r.after(1_001);
    assert_eq!(r.probe.wound.load(Ordering::SeqCst), 1);
}

#[test]
fn what_the_body_sees_counts_as_a_sign_of_life() {
    let mut r = rig("stall-body");
    // no tool call for a minute, but its harness spoke a second ago
    *r.probe.idle.lock().unwrap() = Some(1_000);
    r.after(60_000);
    r.after(60_000);
    assert_eq!((r.how(), r.probe.wound.load(Ordering::SeqCst)), (None, 0));
    // and then it is quiet too
    *r.probe.idle.lock().unwrap() = Some(70_000);
    r.after(1);
    r.after(1_001);
    assert_eq!(r.probe.wound.load(Ordering::SeqCst), 1);
}

#[test]
fn the_days_budget_ends_a_session_that_is_running() {
    let mut r = rig("stall-budget");
    r.node.k.session_as("ada").unwrap().set_budget(1_000).unwrap();
    r.probe.tokens.store(999, Ordering::SeqCst);
    // it keeps calling, so it is not stalled
    r.after(1_000);
    assert!(r.call().warning.is_none(), "under the budget");
    r.probe.tokens.store(1_000, Ordering::SeqCst);
    r.after(1_000);
    assert_eq!(r.probe.wound.load(Ordering::SeqCst), 0, "warned first");
    let told = r.call().warning.expect("told on its next call")["notice"].as_str().unwrap().to_string();
    assert!(told.contains("budget") && told.contains("journal"), "{told}");
    // it goes on calling: the budget is still spent, and the grace runs out all the same
    r.after(800);
    r.call();
    r.after(400);
    assert_eq!(r.probe.wound.load(Ordering::SeqCst), 1);
    r.after(kernel::body::WIND_DOWN_MS + 1);
    assert_eq!(r.how(), Some(How::Capped));
}
