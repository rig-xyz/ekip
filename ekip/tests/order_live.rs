//! The order the index gives events as they are written is the order it gives them when it is
//! built again from the files. What it decides includes the last budget set, so a disagreement
//! changes what a swarm may spend after a restart. The hard case is an allowed event that names
//! a line which is not allowed, with a clock far ahead.

mod common;

use common::*;
use kernel::event::{Draft, Line, KERNEL_SPACE};
use kernel::{At, Body, Event, Filter, Identity, Kernel, Op, Rule, What};
use std::path::PathBuf;

const NOW: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

/// Two people who hold root, an agent that may write the board, and someone who holds nothing.
struct Two {
    k: Kernel,
    dir: PathBuf,
    clock: Clock,
    board: String,
    /// The agent's write grant on the board.
    write: String,
    agent: Identity,
    nobody: Identity,
}

fn two(name: &str) -> Two {
    let clock = Clock::at(NOW);
    let dir = folder(name);
    let k = Kernel::init_with(&dir, "ada", clock.setup(None)).unwrap();
    let (bea, agent) = (Identity::generate(), Identity::generate());
    k.store.save_key("bea", &bea).unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    ada.name_person(&bea.id()).unwrap();
    ada.grant(&bea.id(), What::Root, None, false).unwrap();
    let write = ada.grant(&agent.id(), What::Write, Some(&board), false).unwrap().id;
    drop(ada);
    Two { k, dir, clock, board, write, agent, nobody: Identity::generate() }
}

impl Two {
    /// A line another machine wrote: signed and chained, and not checked by this node first.
    fn foreign(&self, who: &Identity, at: At, via: Option<&str>, space: &str, refs: &[&str], body: &str) -> String {
        let mut lines = if self.k.store.log_path(&who.id()).exists() { lines(&self.k, &who.id()) } else { Vec::new() };
        let prev = lines.last().map(|l| serde_json::from_str::<Line>(l).unwrap().event.id);
        let draft = Draft { at, via: via.map(String::from), space: space.to_string(), prev, refs: strings(refs), tags: vec![], weight: None, verdict: None, body: Body::Text(body.to_string()) };
        let event = Event::sign(who, draft);
        let id = event.id.clone();
        lines.push(serde_json::to_string(&Line { event, stamp: None }).unwrap());
        write_lines(&self.k, &who.id(), &lines);
        id
    }

    fn tick(&self, ms: u64) {
        self.clock.set(NOW + ms);
    }

    /// Ada answers `event` and sets one budget, then Bea sets another. Hers is the last.
    fn budgets_after(&self, event: &str) {
        self.tick(100);
        let ada = self.k.session_as("ada").unwrap();
        ada.emit(&self.board, "seen", &[event.to_string()], &[], None, None).unwrap();
        ada.set_budget(1_000).unwrap();
        self.tick(200);
        self.k.session_as("bea").unwrap().set_budget(2_000).unwrap();
    }

    fn agrees(&self) {
        let (live, dump) = (self.k.budget().unwrap(), self.k.dump().unwrap());
        assert_eq!(live, Some(2_000), "the last budget set is the one that holds");
        self.k.rebuild().unwrap();
        assert_eq!(self.k.budget().unwrap(), live, "a rebuild changed the budget");
        assert_eq!(self.k.dump().unwrap(), dump, "a rebuild changed the index");
    }

    /// Put a mark in the index that only a rebuild removes.
    fn mark(&self) {
        self.index().execute("INSERT INTO meta(key, value) VALUES('test', 'here')", []).unwrap();
    }
    fn marked(&self) -> bool {
        self.index().query_row("SELECT COUNT(*) FROM meta WHERE key = 'test'", [], |r| r.get::<_, i64>(0)).unwrap() == 1
    }
    fn index(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.join(".ekip").join("index.sqlite")).unwrap()
    }
}

/// The replay of the backlog's history.
#[test]
fn the_last_budget_set_is_the_same_after_a_rebuild() {
    let t = two("live-budget");
    let ahead = t.foreign(&t.nobody, At(NOW + HOUR, 0), None, &t.board, &[], "not allowed");
    let names_it = t.foreign(&t.agent, At(NOW + 50, 0), Some(&t.write), &t.board, &[&ahead], "look at this");
    t.budgets_after(&names_it);
    assert_eq!(t.k.rejected().unwrap().len(), 1);
    t.agrees();
}

/// The same with a record of the kernel, and with a chain of lines none of which is allowed.
#[test]
fn a_chain_of_lines_that_are_not_allowed_holds_nothing_back() {
    let t = two("live-chain");
    let op = serde_json::to_string(&Op::Budget { per_day: 5 }).unwrap();
    let first = t.foreign(&t.nobody, At(NOW + HOUR, 0), None, KERNEL_SPACE, &[], &op);
    let second = t.foreign(&t.nobody, At(NOW + 2 * HOUR, 0), Some(&first), KERNEL_SPACE, &[&first], &op);
    let names_it = t.foreign(&t.agent, At(NOW + 50, 0), Some(&t.write), &t.board, &[&second], "look at this");
    t.budgets_after(&names_it);
    assert_eq!(t.k.rejected().unwrap().len(), 2);
    t.agrees();
}

/// A refused line of someone who holds nothing changes no order and causes no rebuild, whoever
/// names it. (A record that takes no grant, such as a timer, is not refused, and one dated ahead
/// does cause them: `review/BACKLOG.md`.)
#[test]
fn a_refused_line_of_a_writer_with_no_grant_changes_no_order_and_forces_no_rebuild() {
    let t = two("live-no-grant");
    let op = serde_json::to_string(&Op::Budget { per_day: 5 }).unwrap();
    let a = t.foreign(&t.nobody, At(NOW + HOUR, 0), None, &t.board, &[], "not allowed");
    let b = t.foreign(&t.nobody, At(NOW + 2 * HOUR, 0), None, KERNEL_SPACE, &[], &op);
    let early = t.foreign(&t.agent, At(NOW + 50, 0), Some(&t.write), &t.board, &[&a, &b], "early");
    let late = t.k.session_as("ada").unwrap();
    t.tick(100);
    let late = late.emit(&t.board, "late", &[], &[], None, None).unwrap().id;
    // the files are read once more for the lines put there, and not again
    t.mark();
    t.budgets_after(&early);
    assert!(t.marked(), "writing after a line that is not allowed read every file again");
    t.k.rebuild().unwrap();
    assert!(!t.marked());
    let order: Vec<String> = all(&t.k.session_as("ada").unwrap(), &Filter { spaces: vec![t.board.clone()], ..Filter::default() }).into_iter().map(|f| f.event.id).collect();
    assert_eq!(order[..2], [early, late], "in the order of their own clocks");
}

/// Nor does a refused record of a person who holds no grant, or one that is refused for what it
/// says: neither could be allowed at any place in the order.
#[test]
fn a_record_that_could_never_be_allowed_forces_no_rebuild_whoever_wrote_it() {
    let t = two("live-person-no-grant");
    let cy = Identity::generate();
    let named = t.k.session_as("ada").unwrap().name_person(&cy.id()).unwrap().id;
    let too_much = serde_json::to_string(&Op::Budget { per_day: u64::MAX }).unwrap();
    let a = t.foreign(&cy, At(NOW + HOUR, 0), Some(&named), KERNEL_SPACE, &[], &too_much);
    let bea = t.k.store.load_any("bea").unwrap();
    // what she rests on, as a budget of hers that is allowed names it
    let hers = t.k.session_as("bea").unwrap().set_budget(500).unwrap();
    let b = t.foreign(&bea, At(NOW + HOUR, 0), hers.via.as_deref(), KERNEL_SPACE, &[&hers.refs[0]], &too_much);
    let names_them = t.foreign(&t.agent, At(NOW + 50, 0), Some(&t.write), &t.board, &[&a, &b], "look at these");
    t.tick(100);
    let ada = t.k.session_as("ada").unwrap();
    ada.emit(&t.board, "seen", &[names_them], &[], None, None).unwrap();
    assert_eq!(t.k.rejected().unwrap().len(), 2);
    t.mark();
    ada.set_budget(1_000).unwrap();
    t.tick(200);
    ada.set_budget(2_000).unwrap();
    assert!(t.marked(), "writing after a record that can never be allowed read every file again");
    t.agrees();
}

/// A promotion is judged by the kinds its outbox was last given, which it does not name. Refused
/// when what it names is placed, it keeps its turn, and is allowed there when they changed.
#[test]
fn a_promotion_keeps_its_turn_until_the_kinds_of_its_outbox_are_known() {
    let t = two("live-promote");
    let ada = t.k.session_as("ada").unwrap();
    let adapter = Identity::generate();
    let kind = |name: &str| kernel::holds::Kind { name: name.to_string(), tier: kernel::holds::Tier::Approval, inverse: true };
    let outbox = ada.declare_outbox(&t.board, &adapter.id(), &[kind("mail")]).unwrap();
    let op = serde_json::to_string(&Op::Promote { outbox: outbox.clone(), kind: "post".into(), tier: kernel::holds::Tier::Free }).unwrap();
    t.tick(10);
    let bea = t.k.store.load_any("bea").unwrap();
    let hers = t.k.session_as("bea").unwrap().set_budget(1_500).unwrap();
    t.foreign(&bea, At(NOW + HOUR, 0), hers.via.as_deref(), KERNEL_SPACE, &[&hers.refs[0], &outbox], &op);
    assert_eq!(t.k.rejected().unwrap().len(), 1, "no such kind yet");
    t.tick(20);
    ada.declare_kinds(&outbox, &[kind("mail"), kind("post")]).unwrap();
    assert!(t.k.rejected().unwrap().is_empty(), "it comes after the new kinds, and is allowed there");
    let dump = t.k.dump().unwrap();
    t.k.rebuild().unwrap();
    assert_eq!(t.k.dump().unwrap(), dump, "a rebuild changed the index");
}

/// A record refused only because of where it comes in the order (a space past the cap of its
/// maker's grant) keeps its place, and the events written after it are placed around it.
#[test]
fn a_record_refused_for_its_place_is_counted_when_the_next_event_is_placed() {
    let t = two("live-cap");
    let grant = t.k.session_as("ada").unwrap().grant_spaces(&t.agent.id(), Some(1)).unwrap().id;
    let space = |name: &str| serde_json::to_string(&Op::Space { name: name.to_string(), rule: Rule::Open, owner: None }).unwrap();
    let other = Identity::generate();
    let other_write = t.k.session_as("ada").unwrap().grant(&other.id(), What::Write, Some(&t.board), false).unwrap().id;
    t.foreign(&t.agent, At(NOW + 40, 0), Some(&grant), KERNEL_SPACE, &[], &space("one"));
    let over = t.foreign(&t.agent, At(NOW + HOUR, 0), Some(&grant), KERNEL_SPACE, &[], &space("two"));
    let names_it = t.foreign(&other, At(NOW + 50, 0), Some(&other_write), &t.board, &[&over], "look at this");
    t.tick(100);
    let ada = t.k.session_as("ada").unwrap();
    ada.emit(&t.board, "seen", &[names_it], &[], None, None).unwrap();
    ada.set_budget(1_000).unwrap();
    t.tick(200);
    t.k.session_as("bea").unwrap().set_budget(2_000).unwrap();
    let (live, dump) = (t.k.budget().unwrap(), t.k.dump().unwrap());
    assert_eq!(t.k.rejected().unwrap().len(), 1);
    t.k.rebuild().unwrap();
    assert_eq!(t.k.budget().unwrap(), live, "a rebuild changed the budget");
    assert_eq!(t.k.dump().unwrap(), dump, "a rebuild changed the index");
}

/// The known issue in `review/BACKLOG.md`, as it stands: an allowed record dated far ahead, a
/// timer of someone who holds nothing, makes each write read the files again. What refers to it
/// comes after it, so the budget Ada set first wins over Bea's. Live and rebuilt agree on that.
/// One within the five minutes a clock may be ahead does neither.
#[test]
fn an_allowed_record_dated_far_ahead_slows_writes_and_holds_back_what_names_it() {
    for (n, (ahead, budget, reads_again)) in [(50, 2_000, false), (4 * 60_000, 2_000, false), (HOUR, 1_000, true)].into_iter().enumerate() {
        let t = two(&format!("live-timer-{n}"));
        let timer = t.foreign(&t.nobody, At(NOW + ahead, 0), None, KERNEL_SPACE, &[], r#"{"op":"subscribe","timer":5}"#);
        t.k.session_as("ada").unwrap();
        assert!(t.k.rejected().unwrap().is_empty());
        t.budgets_after(&timer);
        t.mark();
        t.tick(300);
        t.k.session_as("bea").unwrap().emit(&t.board, "one more", &[], &[], None, None).unwrap();
        assert_eq!(t.marked(), !reads_again, "{ahead} ms ahead");
        assert_eq!(t.k.budget().unwrap(), Some(budget), "{ahead} ms ahead");
        let dump = t.k.dump().unwrap();
        t.k.rebuild().unwrap();
        assert_eq!(t.k.budget().unwrap(), Some(budget), "{ahead} ms ahead, rebuilt");
        assert_eq!(t.k.dump().unwrap(), dump, "a rebuild changed the index");
    }
}
