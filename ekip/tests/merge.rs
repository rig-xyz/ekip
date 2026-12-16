//! Merge on read: the order of events from several writers whose clocks disagree.

mod common;

use common::*;
use kernel::merge::{order, Node};
use kernel::{At, Filter, Identity, Kernel, Origin, Rule, What};
use std::collections::HashMap;

/// A small deterministic generator, so a failing case can be run again from its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Made {
    id: String,
    by: String,
    at: At,
    prev: Option<String>,
    refs: Vec<String>,
}

/// A history as it really happened: events are made one after another, each by one of a few
/// writers whose wall clocks are wrong by up to twenty minutes either way, each referring to
/// some events made before it. A disciplined writer moves its clock past whatever it refers
/// to, as the kernel does for everything it has read. An undisciplined one never does.
fn history(seed: u64, all_disciplined: bool) -> Vec<Made> {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let writers = 2 + rng.below(4) as usize;
    let skew: Vec<i64> = (0..writers).map(|_| rng.below(2_400_000) as i64 - 1_200_000).collect();
    let disciplined: Vec<bool> = (0..writers).map(|_| all_disciplined || rng.below(2) == 0).collect();
    let mut last = vec![At(0, 0); writers];
    let mut head: Vec<Option<String>> = vec![None; writers];
    let mut made: Vec<Made> = Vec::new();
    let mut real = 1_800_000_000_000i64;
    for i in 0..(20 + rng.below(50)) {
        real += rng.below(40) as i64; // often the same millisecond
        let w = rng.below(writers as u64) as usize;
        let mut refs: Vec<usize> = Vec::new();
        for _ in 0..rng.below(4) {
            if !made.is_empty() {
                refs.push(rng.below(made.len() as u64) as usize);
            }
        }
        let mut floor = last[w];
        if disciplined[w] {
            for r in &refs {
                floor = floor.max(made[*r].at);
            }
        }
        let at = floor.tick((real + skew[w]) as u64).expect("far from the end of the range");
        last[w] = at;
        // ids in no particular order, as hashes are
        let id = format!("{:064x}", (i + 1).wrapping_mul(0xd6e8_feb8_6659_fd93u64).rotate_left(17));
        // every event names its writer's previous one, as in a real file
        let prev = head[w].replace(id.clone());
        made.push(Made { id, by: format!("{:064x}", w + 1), at, prev, refs: refs.iter().map(|r| made[*r].id.clone()).collect() });
    }
    made
}

fn merged(made: &[Made], shuffle: u64) -> Vec<String> {
    let mut input: Vec<&Made> = made.iter().collect();
    let mut rng = Rng(shuffle | 1);
    for i in (1..input.len()).rev() {
        input.swap(i, rng.below(i as u64 + 1) as usize);
    }
    let nodes: Vec<Node> = input.iter().map(|m| Node { id: &m.id, by: &m.by, at: m.at, deps: m.refs.iter().chain(&m.prev).map(String::as_str).collect() }).collect();
    order(&nodes).into_iter().map(|i| nodes[i].id.to_string()).collect()
}

#[test]
fn merged_order_respects_causality_whatever_the_clocks_say() {
    let mut clock_was_wrong = 0;
    for seed in 1..=400 {
        let made = history(seed, false);
        let out = merged(&made, seed);
        let place: HashMap<&str, usize> = out.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
        assert_eq!(place.len(), made.len(), "seed {seed}: every event exactly once");
        let mut previous: HashMap<&str, &Made> = HashMap::new();
        for m in &made {
            for r in &m.refs {
                assert!(place[r.as_str()] < place[m.id.as_str()], "seed {seed}: an event came before one it refers to");
                let target = made.iter().find(|x| &x.id == r).unwrap();
                if (target.at, &target.by, &target.id) > (m.at, &m.by, &m.id) {
                    clock_was_wrong += 1;
                }
            }
            if let Some(before) = previous.insert(m.by.as_str(), m) {
                assert!(place[before.id.as_str()] < place[m.id.as_str()], "seed {seed}: a writer's own events changed order");
            }
        }
        for shuffle in [seed + 1, seed * 7919, !seed] {
            assert_eq!(merged(&made, shuffle), out, "seed {seed}: the order depends on how the files were read");
        }
    }
    assert!(clock_was_wrong > 1000, "the histories must include many references the clocks alone would order wrongly, got {clock_was_wrong}");
}

#[test]
fn when_every_clock_follows_what_it_reads_the_merged_order_is_the_clock_order() {
    for seed in 1..=200 {
        let made = history(seed, true);
        let mut by_clock: Vec<&Made> = made.iter().collect();
        by_clock.sort_by(|a, b| (a.at, &a.by, &a.id).cmp(&(b.at, &b.by, &b.id)));
        let by_clock: Vec<String> = by_clock.iter().map(|m| m.id.clone()).collect();
        assert_eq!(merged(&made, seed), by_clock, "seed {seed}");
    }
}

/// Two laptops, one swarm. B's wall clock is two minutes behind A's, a third machine's an hour.
/// Files travel by copying.
#[test]
fn two_nodes_with_skewed_clocks_merge_in_causal_order() {
    let noon = 1_800_000_000_000u64;
    let (a_clock, b_clock) = (Clock::at(noon), Clock::at(noon - 120_000));
    let (a_dir, b_dir) = (folder("node-a"), folder("node-b"));
    let a = Kernel::init_with(&a_dir, "ada", a_clock.setup(None)).unwrap();
    let ada = a.session_as("ada").unwrap();
    let (bob, carol) = (Identity::generate(), Identity::generate());
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let mut may_write: HashMap<String, String> = HashMap::new();
    for who in [&bob, &carol] {
        may_write.insert(who.id(), ada.grant(&who.id(), What::Write, Some(&board), false).unwrap().id);
        ada.grant(&who.id(), What::Read, Some(&board), false).unwrap();
    }
    let a1 = ada.emit(&board, "a1: a question", &[], &[], None, None).unwrap();

    // Carrying files between nodes is a later step. Here: copy a writer's file when the other
    // node has a longer one, since files only grow.
    let copy = |from: &Kernel, to: &Kernel| {
        for file in std::fs::read_dir(from.store.dir.join("log")).unwrap() {
            let file = file.unwrap();
            let target = to.store.dir.join("log").join(file.file_name());
            if std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) < file.metadata().unwrap().len() {
                std::fs::copy(file.path(), target).unwrap();
            }
        }
    };

    // B joins, receives A's files, and Bob answers. B's wall clock says it is two minutes earlier.
    // B is a node of its own: its own key, its own memory of what it has seen
    let b = Kernel::join_with(&b_dir, &a.root(), b_clock.setup(Some("node-b-state"))).unwrap();
    copy(&a, &b);
    let bob_at_b = b.session(bob.clone());
    assert_eq!(bodies(&all(&bob_at_b, &within(&board))), ["a1: a question"]);
    let b1 = bob_at_b.emit(&board, "b1: an answer", std::slice::from_ref(&a1.id), &[], None, None).unwrap();
    assert!(b1.at > a1.at, "the hybrid clock moved past what the node had read, though its wall clock is behind");
    assert!(b1.at.0 >= noon);

    // Meanwhile A goes on.
    a_clock.set(noon + 60_000);
    let a2 = ada.emit(&board, "a2: a second question", &[], &[], None, None).unwrap();

    // Carol answers a2 from a third machine that never read A's files: she only has the id.
    // Her clock is an hour behind, so her event carries an earlier time than what it answers.
    let c1 = forge(&a, &carol, &board, Some(&may_write[&carol.id()]), "c1: an answer to a2", std::slice::from_ref(&a2.id), Some(At(noon - 3_600_000 + 5, 0)), None);
    assert!(c1.at < a2.at && c1.at < a1.at, "by its clock alone it would sort before everything");

    // A receives B's file.
    copy(&b, &a);
    let merged = all(&ada, &within(&board));
    assert_eq!(bodies(&merged), ["a1: a question", "b1: an answer", "a2: a second question", "c1: an answer to a2"]);
    // What A did not stamp itself, it does not believe.
    let origins: Vec<Origin> = merged.iter().map(|f| f.origin).collect();
    assert_eq!(origins, [Origin::Person, Origin::Outside, Origin::Person, Origin::Outside]);
    assert!(a.rejected().unwrap().is_empty());

    // B receives everything too, and both nodes agree on the order.
    copy(&a, &b);
    let at_b: Vec<String> = all(&bob_at_b, &within(&board)).into_iter().map(|f| f.event.id).collect();
    let at_a: Vec<String> = merged.into_iter().map(|f| f.event.id).collect();
    assert_eq!(at_a, at_b);
    assert_eq!(at_a, [a1.id, b1.id, a2.id.clone(), c1.id]);
    let to_a2 = all(&bob_at_b, &Filter { refs: Some(a2.id), ..Filter::default() });
    assert_eq!(bodies(&to_a2), ["c1: an answer to a2"]);

    // A's clock now jumps an hour ahead. What it writes is valid and B reads it, but B's clock
    // does not follow a clock that far from its own: Bob's answer carries B's time, earlier
    // than the event it answers, and the reference alone puts it after.
    a_clock.set(noon + 3_600_000);
    let a_far = ada.emit(&board, "a-far: written an hour ahead", &[], &[], None, None).unwrap();
    copy(&a, &b);
    let b2 = bob_at_b.emit(&board, "b2: an answer to it", std::slice::from_ref(&a_far.id), &[], None, None).unwrap();
    assert!(b2.at < a_far.at && b2.at > b1.at, "B's clock stayed its own");
    copy(&b, &a);
    for node in [&ada, &bob_at_b] {
        let seen = bodies(&all(node, &within(&board)));
        assert_eq!(seen[4..], ["a-far: written an hour ahead", "b2: an answer to it"]);
    }
    assert!(a.rejected().unwrap().is_empty() && b.rejected().unwrap().is_empty());
    let (at_a, at_b) = (a.dump().unwrap(), b.dump().unwrap());
    a.rebuild().unwrap();
    b.rebuild().unwrap();
    assert_eq!((a.dump().unwrap(), b.dump().unwrap()), (at_a, at_b), "each node reads back what it built as it went");

    // A file arrives from the other node that this node has already seen further along: B's
    // older copy of Ada's file, carried carelessly over A's own.
    let ada_file = a.store.log_path(&ada.id());
    let newest = std::fs::read(&ada_file).unwrap();
    ada.emit(&board, "a3: after the exchange", &[], &[], None, None).unwrap();
    std::fs::copy(b.store.log_path(&ada.id()), &ada_file).unwrap();
    let refused = ada.query(&within(&board), &kernel::Cursor::default(), 10);
    assert!(matches!(refused, Err(kernel::Error::Bad(why)) if why.contains("older copy")), "A notices its own file went backwards");
    assert_eq!(a.lost().unwrap().len(), 1);
    // B, which never saw a3, is untouched by any of this, and A recovers when the file is whole
    assert_eq!(all(&bob_at_b, &within(&board)).len(), 6);
    std::fs::write(&ada_file, newest).unwrap();
    assert!(ada.query(&within(&board), &kernel::Cursor::default(), 10).is_err(), "still one event short of what A has seen");
}
