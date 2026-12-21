//! Repro (node.rs `tick` vs `reap`): the day's budget gate for opening new sessions counts only closed
//! sessions' tokens (`tokens_today`), while `reap` ends running sessions on closed + open tokens
//! (`budget_spent`). So once running sessions have used the day's budget, other agents are still
//! opened, only to be warned to wrap up at once and ended.
//! (original header of stall.rs: A session is ended for stalling, not for how long it has run; the day's budget ends sessions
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

#[allow(dead_code)]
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
fn no_new_session_opens_when_running_sessions_have_already_spent_the_days_budget() {
    let mut r = rig("sweep1-budget-open");
    r.node.k.session_as("ada").unwrap().set_budget(1_000).unwrap();
    r.probe.tokens.store(1_000, Ordering::SeqCst);
    r.after(1_000);
    // the running session is over the budget: it has been (or is being) told to wrap up
    let board = r.node.k.session_as("ada").unwrap().create_space("board2", Rule::Open, None).unwrap();
    let gives = [kernel::agent::Give::new(kernel::What::Read, Some(&board), false), kernel::agent::Give::new(kernel::What::Write, Some(&board), false)];
    r.node.k.session_as("ada").unwrap().spawn(Some("lee"), "", "probe", &gives, None).unwrap();
    r.after(10);
    r.after(10);
    assert_eq!(r.node.running(), 1, "a second agent was opened although the day's budget (1000 tokens) is already spent by the running session");
}
