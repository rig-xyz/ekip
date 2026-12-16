//! Merge on read: one order over the events of every writer.
//!
//! An event comes after everything it depends on: the events it names in `prev` (the one its own
//! writer wrote before it), `refs`, `via`, and `in` when the space is a hash. Among events that are
//! free to come next, the smallest `(at, by, id)` goes first. When every clock ran ahead of what
//! it had seen, this is simply the order of the hybrid clocks. When a clock was behind, the
//! dependencies still hold. Wall time alone never decides.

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
    let mut ready: BinaryHeap<_> = (0..nodes.len()).filter(|i| waiting[*i] == 0).map(|i| Reverse(key(i))).collect();
    let mut out = Vec::with_capacity(nodes.len());
    while let Some(Reverse((.., i))) = ready.pop() {
        out.push(i);
        for &next in &after[i] {
            waiting[next] -= 1;
            if waiting[next] == 0 {
                ready.push(Reverse(key(next)));
            }
        }
    }
    // Real ids are hashes, so a cycle of references cannot be built. Should one appear anyway,
    // its events go last in clock order instead of being dropped.
    if out.len() < nodes.len() {
        let mut rest: Vec<usize> = (0..nodes.len()).filter(|i| waiting[*i] > 0).collect();
        rest.sort_unstable_by_key(|i| key(*i));
        out.extend(rest);
    }
    out
}
