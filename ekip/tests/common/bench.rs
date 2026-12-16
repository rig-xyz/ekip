//! A served node on a clock the test holds, with the bodies of `bodies.json` and habitats of a
//! given profile. Shared by the test files of step 2b.
#![allow(dead_code)]

use crate::common::*;
use kernel::agent::{Agent, Give, Sat};
use kernel::body::{self, Profile, Spec};
use kernel::node::{Note, Options};
use kernel::serve::{Serving, Start};
use kernel::wake::Config;
use kernel::{Filter, Found, Kernel, Rule, Session, Setup, What};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SETTLE: u64 = 200;

pub struct Bench {
    pub dir: PathBuf,
    pub serving: Serving,
    pub cli: Kernel,
    pub time: Arc<AtomicU64>,
    pub board: String,
    pub noted: Arc<Mutex<Vec<Note>>>,
}

pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A node whose habitats have the given profile, with the bodies of `bodies.json` as given.
pub fn bench_in(name: &str, profile: Profile, bodies: &BTreeMap<String, Spec>, habitats: impl FnOnce(&Path) -> Option<PathBuf>) -> Bench {
    bench_after(name, profile, bodies, habitats, |_| ())
}

/// The same, with something done to the swarm after it is made and before its node starts.
pub fn bench_after(name: &str, profile: Profile, bodies: &BTreeMap<String, Spec>, habitats: impl FnOnce(&Path) -> Option<PathBuf>, before: impl FnOnce(&Kernel)) -> Bench {
    bench_tuned(name, profile, bodies, habitats, before, |_| ())
}

/// The same, with the node's options changed before it starts.
pub fn bench_tuned(name: &str, profile: Profile, bodies: &BTreeMap<String, Spec>, habitats: impl FnOnce(&Path) -> Option<PathBuf>, before: impl FnOnce(&Kernel), tune: impl FnOnce(&mut Options)) -> Bench {
    let dir = folder(name);
    let time = Arc::new(AtomicU64::new(1_000_000));
    let setup = |time: &Arc<AtomicU64>| {
        let clock = time.clone();
        Setup { clock: Box::new(move || clock.load(Ordering::SeqCst)), state: None }
    };
    let cli = Kernel::init_with(&dir, "ada", setup(&time)).unwrap();
    let board = cli.session_as("ada").unwrap().create_space("board", Rule::Open, None).unwrap();
    body::set_bodies(&cli.store, bodies).unwrap();
    before(&cli);
    let mut options = Options { wake: Config { window_ms: 100, jitter_ms: 50, max_running: 8, session_cap_ms: 120_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }, habitats: habitats(&dir), profile, grace_ms: 100, ..Options::default() };
    tune(&mut options);
    let noted = Arc::new(Mutex::new(Vec::new()));
    let keep = noted.clone();
    let clock = time.clone();
    let on_note: kernel::serve::Told = Box::new(move |note| keep.lock().unwrap().push(note.clone()));
    let serving = Serving::start(&dir, Start { clock: Arc::new(move || clock.load(Ordering::SeqCst)), state: None, options, bodies: BTreeMap::new(), on_note: Some(on_note) }).unwrap();
    Bench { dir, serving, cli, time, board, noted }
}

pub fn bench(name: &str, profile: Profile, bodies: &BTreeMap<String, Spec>) -> Bench {
    bench_in(name, profile, bodies, |_| None)
}

impl Bench {
    pub fn ada(&self) -> Session<'_> {
        self.cli.session_as("ada").unwrap()
    }
    pub fn spawn(&self, name: &str, body: &str, seed: &str) -> Agent {
        let gives = [Give::new(What::Read, Some(&self.board), false), Give::new(What::Write, Some(&self.board), false)];
        self.ada().spawn(Some(name), seed, body, &gives, None).unwrap()
    }
    pub fn advance(&self, ms: u64) {
        self.serving.ask(|node| node.tick().map(|_| ()).unwrap());
        self.time.fetch_add(ms, Ordering::SeqCst);
    }
    pub fn notes(&self) -> Vec<Note> {
        self.serving.ask(|node| node.tick().map(|_| ()).unwrap());
        self.serving.ask(|_| ());
        self.noted.lock().unwrap().clone()
    }
    /// Let the wake that is due open, and wait until `n` sessions were opened and are over.
    pub fn run(&self, n: usize) {
        self.advance(SETTLE);
        until(&format!("{n} sessions, all closed"), || {
            let wakes = self.serving.ask(|node| node.k.wakes().unwrap());
            wakes.len() == n && wakes.iter().all(|w| w.closed.is_some())
        });
    }
    pub fn habitat(&self, agent: &Agent) -> PathBuf {
        self.cli.store.habitats().join(&agent.id[..16])
    }
    pub fn tagged(&self, tag: &str) -> usize {
        all(&self.ada(), &Filter { spaces: vec![self.board.clone()], tags: vec![tag.to_string()], ..Filter::default() }).len()
    }
    /// A person mentions an agent on the board: what wakes one that subscribed to its mention.
    pub fn mention(&self, agent: &Agent) {
        self.ada().emit(&self.board, kernel::Content::Text("wake up".into()), &[], &[kernel::lens::mention(&agent.key)], None, None).unwrap();
    }
    /// What the prober of an agent wrote down, by the name of each attempt.
    pub fn probed(&self, agent: &Agent) -> BTreeMap<String, (bool, String)> {
        let text = std::fs::read_to_string(self.habitat(agent).join("probe.json")).unwrap_or_else(|e| panic!("the prober left no report ({e}): {:?}", self.notes()));
        let report: Vec<Value> = serde_json::from_str(&text).unwrap();
        report.iter().map(|r| (r["try"]["name"].as_str().unwrap_or_default().to_string(), (r["ok"].as_bool().unwrap(), r["said"].as_str().unwrap_or_default().to_string()))).collect()
    }
    pub fn events(&self, tag: &str) -> Vec<Found> {
        all(&self.ada(), &Filter { spaces: vec![self.board.clone()], tags: vec![tag.to_string()], ..Filter::default() })
    }
    pub fn sessions(&self) -> Vec<Sat> {
        self.serving.ask(|node| node.k.sessions().unwrap())
    }
    pub fn trace(&self, session: &Sat) -> Value {
        let hash = session.trace.clone().expect("the session left a trace");
        self.serving.ask(move |node| node.k.trace(&hash).unwrap()).expect("the trace is stored")
    }
}
