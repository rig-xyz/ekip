//! A node on a clock the test holds, with a stand-in body the test ends by hand. Shared by the
//! test files that drive `Node` without a process and without HTTP.
#![allow(dead_code)]

use crate::common::*;
use kernel::agent::{Agent, Give, Woke};
use kernel::body::{Body as BodyTrait, Ended, Habitat, Opening, Running};
use kernel::lens::Digest;
use kernel::node::{token_hash, Node, Options, Reply, Tokens};
use kernel::wake::Config;
use kernel::{Error, Filter, Item, Kernel, Refusal, Rule, Session, Setup, What};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const WINDOW: u64 = 100;
pub const JITTER: u64 = 50;
/// Past any window and any jitter.
pub const SETTLE: u64 = WINDOW + JITTER + 1;

/// One opening of the stand-in body: what it was handed, and the switch that ends it.
#[derive(Clone)]
pub struct Shot {
    pub agent: String,
    pub wake: String,
    pub digest: Digest,
    pub token: String,
    pub over: Arc<Mutex<Option<Ended>>>,
}

#[derive(Clone, Default)]
pub struct Stage(pub Arc<Mutex<Vec<Shot>>>, pub Arc<Mutex<Knobs>>);

/// What a test can set on the stand-in body, and what the body saw.
#[derive(Default)]
pub struct Knobs {
    /// How many of the next openings fail.
    pub fail: u32,
    /// How many times the node tried to open the body, failed ones included.
    pub tried: u32,
    /// The node's table of live tokens, to look at from inside `open`.
    pub tokens: Option<Tokens>,
    /// For each opening: was the token already known to the server when the body got it?
    pub known: Vec<bool>,
    /// The node's dials that a test may want off their test defaults.
    pub tuning: Tuning,
}

/// The dials of a test's node. By default nothing slows a test down: no floor under a timer,
/// no rest between sessions.
#[derive(Clone, Copy)]
pub struct Tuning {
    pub timer_floor_ms: u64,
    pub rest_ms: u64,
    pub max_agents: usize,
    pub mentions: usize,
    /// The experimental previews of peers' mentions on a running session's next result.
    pub peer_notices: bool,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning { timer_floor_ms: 0, rest_ms: 0, max_agents: 16, mentions: 20, peer_notices: false }
    }
}

pub struct Act(pub Arc<Mutex<Option<Ended>>>);

impl BodyTrait for Stage {
    fn open(&self, o: &Opening, _habitat: &dyn Habitat) -> kernel::Result<Box<dyn Running>> {
        {
            let mut knobs = self.1.lock().unwrap();
            knobs.tried += 1;
            if knobs.fail > 0 {
                knobs.fail -= 1;
                return Err(Error::Bad("the stand-in body was told to fail".into()));
            }
            let known = knobs.tokens.as_ref().is_some_and(|t| t.lock().unwrap().contains(&token_hash(o.token)));
            knobs.known.push(known);
        }
        let over = Arc::new(Mutex::new(None));
        self.0.lock().unwrap().push(Shot { agent: o.agent.to_string(), wake: o.wake.to_string(), digest: serde_json::from_str(o.digest).unwrap(), token: o.token.to_string(), over: over.clone() });
        Ok(Box::new(Act(over)))
    }
}

impl Running for Act {
    fn poll(&mut self) -> Option<Ended> {
        self.0.lock().unwrap().clone()
    }
    fn stop(&mut self) {
        *self.0.lock().unwrap() = Some(Ended::new(false, "stopped"));
    }
}

pub struct World {
    pub dir: std::path::PathBuf,
    pub node: Node,
    pub time: Arc<AtomicU64>,
    pub stage: Stage,
    pub board: String,
}

pub fn node_on(dir: &std::path::Path, time: &Arc<AtomicU64>, stage: &Stage, k: Kernel) -> Node {
    try_node_on(dir, time, stage, k).unwrap()
}

pub fn try_node_on(dir: &std::path::Path, time: &Arc<AtomicU64>, stage: &Stage, k: Kernel) -> kernel::Result<Node> {
    let clock = time.clone();
    let bodies: BTreeMap<String, Box<dyn BodyTrait>> = BTreeMap::from([("stand-in".to_string(), Box::new(stage.clone()) as Box<dyn BodyTrait>)]);
    let t = stage.1.lock().unwrap().tuning;
    let wake = Config { window_ms: WINDOW, jitter_ms: JITTER, max_running: 8, session_cap_ms: 60_000, timer_floor_ms: t.timer_floor_ms, rest_ms: t.rest_ms, person_slots: 0 };
    let options = Options { wake, habitats: Some(dir.join("habitats")), max_agents: t.max_agents, caps: kernel::lens::Caps { mentions: t.mentions }, profile: kernel::body::Profile::Plain, peer_notices: t.peer_notices, ..Options::default() };
    let tokens = stage.1.lock().unwrap().tokens.get_or_insert_with(Tokens::default).clone();
    Node::new(k, Arc::new(move || clock.load(Ordering::SeqCst)), options, bodies, "http://127.0.0.1:0/mcp".into(), tokens)
}

pub fn setup(time: &Arc<AtomicU64>) -> Setup {
    let clock = time.clone();
    Setup { clock: Box::new(move || clock.load(Ordering::SeqCst)), state: None }
}

pub fn world(name: &str) -> World {
    world_with(name, Tuning::default())
}

pub fn world_with(name: &str, tuning: Tuning) -> World {
    let dir = folder(name);
    let time = Arc::new(AtomicU64::new(1_000_000));
    let k = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = k.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    let stage = Stage::default();
    stage.1.lock().unwrap().tuning = tuning;
    let node = node_on(&dir, &time, &stage, k);
    World { dir, node, time, stage, board }
}

impl World {
    pub fn ada(&self) -> Session<'_> {
        self.node.k.session_as("ada").unwrap()
    }
    pub fn on_board(&self) -> Vec<Give> {
        vec![Give::new(What::Read, Some(&self.board), false), Give::new(What::Write, Some(&self.board), false)]
    }
    /// An agent a person creates, reading and writing the board.
    pub fn spawn(&self, name: &str, seed: &str) -> Agent {
        self.ada().spawn(Some(name), seed, "stand-in", &self.on_board(), None).unwrap()
    }
    pub fn as_agent(&self, name: &str) -> Session<'_> {
        self.node.k.session_as(name).unwrap()
    }
    pub fn tick(&mut self) -> Option<u64> {
        self.node.tick().unwrap()
    }
    /// The node looks now, the clock moves, the node looks again: so a window counts from the
    /// moment the node noticed, as it does when the node runs on real time.
    pub fn advance(&mut self, ms: u64) -> Option<u64> {
        self.tick();
        self.time.fetch_add(ms, Ordering::SeqCst);
        self.tick()
    }
    pub fn now(&self) -> u64 {
        self.time.load(Ordering::SeqCst)
    }
    pub fn shots(&self, agent: &Agent) -> Vec<Shot> {
        self.stage.0.lock().unwrap().iter().filter(|s| s.agent == agent.key).cloned().collect()
    }
    pub fn last(&self, agent: &Agent) -> Shot {
        self.shots(agent).pop().expect("the agent was opened")
    }
    /// The agent's latest opening, which must be its `n`th.
    pub fn last_shot(&self, agent: &Agent, n: usize) -> Shot {
        let shots = self.shots(agent);
        assert_eq!(shots.len(), n, "the agent was opened {} times", shots.len());
        shots[n - 1].clone()
    }
    pub fn call(&mut self, shot: &Shot, tool: &str, args: Value) -> Reply {
        self.node.call(&shot.token, tool, args)
    }
    pub fn ok(&mut self, shot: &Shot, tool: &str, args: Value) -> Value {
        let reply = self.call(shot, tool, args);
        assert!(reply.ok, "{tool} failed: {}", reply.value);
        reply.value
    }
    /// The body ends by itself, and the node notices.
    pub fn end(&mut self, shot: &Shot) {
        *shot.over.lock().unwrap() = Some(Ended::new(true, "exit 0"));
        self.tick();
    }
    pub fn wakes(&self) -> Vec<Woke> {
        self.node.k.wakes().unwrap()
    }
    /// The first wake of a new agent: it subscribes to what is given, and ends.
    pub fn first_wake(&mut self, agent: &Agent, subscribe: Option<Value>) -> Shot {
        self.advance(SETTLE);
        let shot = self.last(agent);
        if let Some(args) = subscribe {
            self.ok(&shot, "subscribe", args);
        }
        self.end(&shot);
        shot
    }
    pub fn refs_of(&self, id: &str) -> Vec<String> {
        match self.ada().fetch(id).unwrap() {
            Item::Event(found) => found.event.refs,
            Item::Blob(_) => panic!("not an event"),
        }
    }
    pub fn events_total(&self) -> usize {
        all(&self.ada(), &Filter::default()).len()
    }
}

pub fn refused<T: std::fmt::Debug>(result: kernel::Result<T>) -> Refusal {
    match result {
        Err(Error::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

