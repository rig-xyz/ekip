//! Helpers shared by the test files. Everything here is synthetic: no test reads a real log.
#![allow(dead_code)]

pub mod plain;

use kernel::event::{Draft, Line};
use kernel::{At, Body, Cursor, Event, Filter, Found, Identity, Kernel, Session, Setup, Stamp};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A fresh, empty folder under the build's temporary directory. Keys and what a node has seen
/// go to a folder beside it, never to the real state folder of whoever runs the tests.
pub fn folder(name: &str) -> PathBuf {
    plain::process();
    kernel::store::set_state_root(&PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("state-{}", std::process::id())));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A wall clock the test sets by hand.
#[derive(Clone)]
pub struct Clock(Rc<Cell<u64>>);

impl Clock {
    pub fn at(ms: u64) -> Clock {
        Clock(Rc::new(Cell::new(ms)))
    }
    pub fn set(&self, ms: u64) {
        self.0.set(ms)
    }
    pub fn boxed(&self) -> Box<dyn Fn() -> u64> {
        let cell = self.0.clone();
        Box::new(move || cell.get())
    }
    /// A kernel on this clock. `own_state` gives the node a state folder of its own, for a
    /// second node of the same swarm on this machine.
    pub fn setup(&self, own_state: Option<&str>) -> Setup {
        Setup { clock: self.boxed(), state: own_state.map(folder) }
    }
}

pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub fn within(space: &str) -> Filter {
    Filter { spaces: vec![space.to_string()], ..Filter::default() }
}

/// Everything a filter matches, from the beginning.
pub fn all(session: &Session, filter: &Filter) -> Vec<Found> {
    session.query(filter, &Cursor::default(), 1_000_000).unwrap().0
}

pub fn bodies(found: &[Found]) -> Vec<String> {
    found
        .iter()
        .map(|f| match &f.event.body {
            Body::Text(t) => t.clone(),
            Body::Blob(b) => format!("blob:{}", b.blob),
        })
        .collect()
}

pub fn lines(k: &Kernel, by: &str) -> Vec<String> {
    std::fs::read_to_string(k.store.log_path(by)).unwrap().lines().map(String::from).collect()
}

pub fn write_lines(k: &Kernel, by: &str, lines: &[String]) {
    std::fs::write(k.store.log_path(by), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
}

/// The clock value after the last line of a writer's file.
pub fn after_last(k: &Kernel, by: &str) -> At {
    let last = std::fs::read_to_string(k.store.log_path(by)).ok().and_then(|text| text.lines().last().and_then(|l| serde_json::from_str::<Line>(l).ok()));
    last.map(|l| At(l.event.at.0 + 1, 0)).unwrap_or(At(1, 0))
}

/// Write a line straight into a writer's file, around the kernel: what a writer with its key
/// and no scruples can do. The event is properly hashed, signed and chained to the writer's last
/// kept line; the stamp is whatever is given.
#[allow(clippy::too_many_arguments)]
pub fn forge(k: &Kernel, who: &Identity, space: &str, via: Option<&str>, body: &str, refs: &[String], at: Option<At>, stamp: Option<Stamp>) -> Event {
    let prev = k.head(&who.id()).unwrap().map(|head| head.1);
    forge_after(k, who, prev, space, via, Body::Text(body.to_string()), refs, at, stamp)
}

/// The same, naming any `prev` and carrying any body.
#[allow(clippy::too_many_arguments)]
pub fn forge_after(k: &Kernel, who: &Identity, prev: Option<String>, space: &str, via: Option<&str>, body: Body, refs: &[String], at: Option<At>, stamp: Option<Stamp>) -> Event {
    let at = at.unwrap_or_else(|| after_last(k, &who.id()));
    let draft = Draft { at, via: via.map(String::from), space: space.to_string(), prev, refs: refs.to_vec(), tags: vec![], weight: None, verdict: None, body };
    let event = Event::sign(who, draft);
    k.store.append(&who.id(), &[serde_json::to_string(&Line { event: event.clone(), stamp }).unwrap()]).unwrap();
    event
}
