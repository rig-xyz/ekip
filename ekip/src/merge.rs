//! Merge on read: one order over the events of every writer.
//!
//! An event comes after everything it depends on: the events it names in `prev` (the one its own
//! writer wrote before it), `refs`, `via`, and `in` when the space is a hash. Among events that are
//! free to come next, the smallest `(at, by, id)` goes first. When every clock ran ahead of what
//! it had seen, this is simply the order of the hybrid clocks. When a clock was behind, the
//! dependencies still hold. Wall time alone never decides.
//!
//! An event that can never be allowed has no place in the order, and holds back nothing that
//! names it (`walk`).

use crate::event::At;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

pub struct Node<'a> {
    pub id: &'a str,
    pub by: &'a str,
    pub at: At,
    /// Ids this event names. Ids that are not among the nodes are ignored.
    pub deps: Vec<&'a str>,
}

/// Indices into `nodes`, in merged order. The result does not depend on the order of `nodes`.
pub fn order(nodes: &[Node]) -> Vec<usize> {
    let mut out = Vec::with_capacity(nodes.len());
    let walked: Result<(), std::convert::Infallible> = walk(nodes, |_| Ok(true), |i| {
        out.push(i);
        Ok(())
    });
    match walked {
        Ok(()) => out,
    }
}

/// Go through `nodes` in merged order, calling `place` on each. `stands` is asked once about each
/// node, as soon as all it depends on is placed, before its own turn by the clock. One that does
/// not stand is left out there and then: its clock holds back nothing that names it.
pub fn walk<E>(nodes: &[Node], mut stands: impl FnMut(usize) -> Result<bool, E>, mut place: impl FnMut(usize) -> Result<(), E>) -> Result<(), E> {
    let key = |i: usize| (nodes[i].at, nodes[i].by, nodes[i].id, i);
    let index: HashMap<&str, usize> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut waiting = vec![0usize; nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        let mut deps: Vec<usize> = n.deps.iter().filter_map(|d| index.get(d).copied()).filter(|d| *d != i).collect();
        deps.sort_unstable();
        deps.dedup();
        for d in deps {
            after[d].push(i);
            waiting[i] += 1;
        }
    }
    let mut ready = BinaryHeap::new();
    // nodes whose dependencies are all settled, not yet asked whether they stand
    let mut free: Vec<usize> = (0..nodes.len()).filter(|i| waiting[*i] == 0).collect();
    loop {
        while let Some(i) = free.pop() {
            if stands(i)? {
                ready.push(Reverse(key(i)));
            } else {
                settle(i, &after, &mut waiting, &mut free);
            }
        }
        let Some(Reverse((.., i))) = ready.pop() else { break };
        place(i)?;
        settle(i, &after, &mut waiting, &mut free);
    }
    // Real ids are hashes, so a cycle of references cannot be built. Should one appear anyway,
    // its events go last in clock order instead of being dropped.
    let mut rest: Vec<usize> = (0..nodes.len()).filter(|i| waiting[*i] > 0).collect();
    rest.sort_unstable_by_key(|i| key(*i));
    for i in rest {
        if stands(i)? {
            place(i)?;
        }
    }
    Ok(())
}

/// Node `i` is placed or left out: what waited for it alone is free.
fn settle(i: usize, after: &[Vec<usize>], waiting: &mut [usize], free: &mut Vec<usize>) {
    for &next in &after[i] {
        waiting[next] -= 1;
        if waiting[next] == 0 {
            free.push(next);
        }
    }
}
