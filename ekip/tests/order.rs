//! The invariant behind merge on read: whether an event is valid depends only on the events it
//! names, never on where the clocks happen to put anything. Tested as a property: the same
//! history, written again with every clock reassigned at random within each file's order, has
//! the same valid events.

mod common;

use common::*;
use kernel::event::Draft;
use kernel::{At, Body, Cursor, Event, Filter, Identity, Kernel, Line, Op, Rule, Setup, What, KERNEL_SPACE};
use std::collections::{BTreeSet, HashMap};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> Option<T> {
        (!from.is_empty()).then(|| from[self.below(from.len())])
    }
}

/// An earlier event of the history: the root, or the one a step wrote.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ref {
    Root,
    Step(usize),
}

/// One step of a history. Actor 0 is the person who started the swarm.
#[derive(Clone, Debug)]
enum Step {
    Space { by: usize, via: Ref, owner: Option<usize> },
    Grant { by: usize, via: Ref, to: usize, what: What, space: Option<usize>, pass: bool },
    Emit { by: usize, via: Ref, space: usize, refs: Vec<usize> },
    Subscribe { by: usize, spaces: Vec<usize>, grants: Vec<Ref> },
    Person { by: usize, via: Ref, key: usize },
}

impl Step {
    fn by(&self) -> usize {
        match self {
            Step::Space { by, .. } | Step::Grant { by, .. } | Step::Emit { by, .. } | Step::Subscribe { by, .. } | Step::Person { by, .. } => *by,
        }
    }
}

const ACTORS: usize = 5;

/// A history of steps that mostly make sense and sometimes do not: a grant resting on a grant
/// its writer does not hold, an event in a space it may not write, and so on. What matters is
/// not which steps are valid but that the answer does not depend on the clocks.
fn history(seed: u64) -> Vec<Step> {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    // what each actor would hold if every step so far were valid: (grant, what, space)
    let mut holds: Vec<Vec<(Ref, What, Option<usize>)>> = vec![Vec::new(); ACTORS];
    holds[0].push((Ref::Root, What::Root, None));
    let mut persons: Vec<Vec<Ref>> = vec![Vec::new(); ACTORS];
    persons[0].push(Ref::Root);
    let mut spaces: Vec<usize> = Vec::new();
    let mut all_grants: Vec<Ref> = vec![Ref::Root];
    let mut steps: Vec<Step> = Vec::new();
    for i in 0..(25 + rng.below(30)) {
        let by = if rng.chance(35) { 0 } else { rng.below(ACTORS) };
        let held = rng.pick(&holds[by]);
        let any = rng.pick(&all_grants).unwrap_or(Ref::Root);
        let kind = rng.below(100);
        let step = if spaces.is_empty() || kind < 12 {
            let roots: Vec<Ref> = holds[by].iter().filter(|h| h.1 == What::Root).map(|h| h.0).collect();
            let via = if rng.chance(90) { rng.pick(&roots).unwrap_or(any) } else { any };
            spaces.push(i);
            Step::Space { by, via, owner: rng.chance(30).then(|| rng.below(ACTORS)) }
        } else if kind < 50 {
            let (via, what, space) = match held {
                Some((via, What::Root, _)) if rng.chance(85) => {
                    let what = [What::Root, What::Read, What::Read, What::Write, What::Write][rng.below(5)];
                    (via, what, if what == What::Root { None } else { rng.pick(&spaces) })
                }
                Some((via, what, space)) if rng.chance(85) => (via, what, space),
                _ => (any, [What::Read, What::Write][rng.below(2)], rng.pick(&spaces)),
            };
            let (to, pass) = (rng.below(ACTORS), rng.chance(60));
            holds[to].push((Ref::Step(i), what, space));
            all_grants.push(Ref::Step(i));
            Step::Grant { by, via, to, what, space, pass }
        } else if kind < 78 {
            let writes: Vec<(Ref, Option<usize>)> = holds[by].iter().filter(|h| h.1 != What::Read).map(|h| (h.0, h.2)).collect();
            let (via, space) = match rng.pick(&writes) {
                Some((via, space)) if rng.chance(85) => (via, space.or(rng.pick(&spaces)).unwrap_or(0)),
                _ => (any, rng.pick(&spaces).unwrap_or(0)),
            };
            let refs = (0..rng.below(3)).map(|_| rng.below(i.max(1))).filter(|r| *r < i).collect();
            Step::Emit { by, via, space, refs }
        } else if kind < 90 {
            let reads: Vec<(Ref, Option<usize>)> = holds[by].iter().filter(|h| h.1 != What::Write).map(|h| (h.0, h.2)).collect();
            let (mut wanted, mut grants) = (Vec::new(), Vec::new());
            for _ in 0..rng.below(3) {
                match rng.pick(&reads) {
                    Some((grant, space)) if rng.chance(85) => {
                        wanted.push(space.or(rng.pick(&spaces)).unwrap_or(0));
                        grants.push(grant);
                    }
                    _ => {
                        wanted.push(rng.pick(&spaces).unwrap_or(0));
                        grants.push(any);
                    }
                }
            }
            Step::Subscribe { by, spaces: wanted, grants }
        } else {
            let via = if rng.chance(85) { rng.pick(&persons[by]).unwrap_or(any) } else { any };
            let key = rng.below(ACTORS);
            persons[key].push(Ref::Step(i));
            Step::Person { by, via, key }
        };
        steps.push(step);
    }
    steps
}

/// Write the history into a fresh swarm with the given clocks, read it, and say which steps
/// are valid events. The lines are written straight into the files, so the clocks are free.
fn valid_steps(name: &str, steps: &[Step], root_at: u64, clocks: &[At]) -> BTreeSet<usize> {
    let dir = folder(name);
    let k = Kernel::init_with(&dir, "ada", Setup { clock: Box::new(move || root_at), state: None }).unwrap();
    let mut actors: Vec<Identity> = vec![k.store.load_key("ada").unwrap()];
    actors.extend((1..ACTORS).map(|_| Identity::generate()));
    let mut head: HashMap<usize, String> = HashMap::from([(0, k.root())]);
    let mut ids: Vec<String> = Vec::new();
    let mut lines: HashMap<usize, Vec<String>> = HashMap::new();
    for (i, step) in steps.iter().enumerate() {
        let id_of = |r: &Ref| match r {
            Ref::Root => k.root(),
            Ref::Step(s) => ids[*s].clone(),
        };
        let record = |op: Op| (KERNEL_SPACE.to_string(), serde_json::to_string(&op).unwrap());
        let (via, (space, body), refs): (Option<String>, (String, String), Vec<String>) = match step {
            Step::Space { via, owner, .. } => {
                let rule = if owner.is_some() { Rule::Private } else { Rule::Open };
                (Some(id_of(via)), record(Op::Space { name: format!("s{i}"), rule, owner: owner.map(|o| actors[o].id()) }), vec![])
            }
            // a record names in `refs` what it rests on: a grant its space, a subscription its
            // grants and its spaces
            Step::Grant { via, to, what, space, pass, .. } => {
                let on = space.map(|s| ids[s].clone());
                (Some(id_of(via)), record(Op::Grant { to: actors[*to].id(), what: *what, space: on.clone(), pass: *pass, bodies: None, scripts: None, spaces: None }), on.into_iter().collect())
            }
            Step::Emit { via, space, refs, .. } => (Some(id_of(via)), (ids[*space].clone(), format!("step {i}")), refs.iter().map(|r| ids[*r].clone()).collect()),
            Step::Subscribe { spaces, grants, .. } => {
                let filter = Filter { spaces: spaces.iter().map(|s| ids[*s].clone()).collect(), ..Filter::default() };
                let rests_on = grants.iter().map(id_of).chain(filter.spaces.iter().cloned()).collect();
                (None, record(Op::Subscribe { filter: Some(filter), timer: None, cursor: None, repeat: None, count: None }), rests_on)
            }
            Step::Person { via, key, .. } => (Some(id_of(via)), record(Op::Person { key: actors[*key].id() }), vec![]),
        };
        let by = step.by();
        let draft = Draft { at: clocks[i], via, space, prev: head.get(&by).cloned(), refs, tags: vec![], weight: None, verdict: None, body: Body::Text(body) };
        let event = Event::sign(&actors[by], draft);
        head.insert(by, event.id.clone());
        ids.push(event.id.clone());
        lines.entry(by).or_default().push(serde_json::to_string(&Line { event, stamp: None }).unwrap());
    }
    for (by, lines) in lines {
        k.store.append(&actors[by].id(), &lines).unwrap();
    }
    k.rebuild().unwrap();
    // every line is signed and chained: whatever is rejected is rejected for what it says
    assert!(k.rejected().unwrap().iter().all(|r| r.2.starts_with("not allowed")), "{:?}", k.rejected().unwrap());
    let ada = k.session_as("ada").unwrap();
    let valid: BTreeSet<String> = ada.query(&Filter::default(), &Cursor::default(), 1_000_000).unwrap().0.into_iter().map(|f| f.event.id).collect();
    (0..steps.len()).filter(|i| valid.contains(&ids[*i])).collect()
}

/// Clocks in the order things happened, one millisecond apart.
fn as_it_happened(steps: &[Step]) -> (u64, Vec<At>) {
    (1, (0..steps.len()).map(|i| At(1_000 + i as u64, 0)).collect())
}

/// Clocks reassigned at random: each writer's own events still in order, since a file's clock
/// only moves forward, and nothing else in common with what happened.
fn scrambled(steps: &[Step], seed: u64) -> (u64, Vec<At>) {
    let mut rng = Rng(seed | 1);
    let root_at = 1 + rng.below(1_000_000_000) as u64;
    let mut last: HashMap<usize, At> = HashMap::from([(0, At(root_at, 0))]);
    let clocks = steps
        .iter()
        .map(|step| {
            let (far, start) = ([10, 1_000_000, 1_000_000_000_000][rng.below(3)], [1_000, 1_000_000_000, 1_000_000_000_000_000][rng.below(3)]);
            let next = match last.get(&step.by()) {
                // sometimes the same millisecond, sometimes years later
                Some(at) if rng.chance(30) => At(at.0, at.1 + 1),
                Some(at) => At(at.0 + 1 + rng.below(far) as u64, rng.below(3) as u32),
                None => At(1 + rng.below(start) as u64, 0),
            };
            last.insert(step.by(), next);
            next
        })
        .collect();
    (root_at, clocks)
}

#[test]
fn the_set_of_valid_events_does_not_depend_on_the_clocks() {
    let (mut valid, mut invalid, mut out_of_order) = (0, 0, 0);
    for seed in 1..=40 {
        let steps = history(seed);
        let (root_at, clocks) = as_it_happened(&steps);
        let expected = valid_steps("order-happened", &steps, root_at, &clocks);
        valid += expected.len();
        invalid += steps.len() - expected.len();
        for round in 1..=3 {
            let (root_at, clocks) = scrambled(&steps, seed * 1_000 + round);
            out_of_order += clocks.windows(2).filter(|w| w[1] < w[0]).count();
            let got = valid_steps("order-scrambled", &steps, root_at, &clocks);
            let differs: Vec<(usize, &Step)> = expected.symmetric_difference(&got).map(|i| (*i, &steps[*i])).collect();
            assert!(differs.is_empty(), "seed {seed}, round {round}: the clocks changed what is valid: {differs:?}");
        }
    }
    // the histories must be worth the name: plenty of valid events, plenty of invalid ones,
    // and clocks that really do contradict the order things happened in
    assert!(valid > 500 && invalid > 300 && out_of_order > 1_000, "valid {valid}, invalid {invalid}, out of order {out_of_order}");
}
