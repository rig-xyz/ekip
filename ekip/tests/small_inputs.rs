//! Every input up to a small size, for the pure functions of the log: the clock step, the
//! hash and hex checks, the label rule and the merge order. Each check compares the code with a
//! plainly written reference, not with itself. Bounds are named at each test.

use kernel::event::{hex, is_hash, label_ok, unhex, MAX_SAFE};
use kernel::merge::{order, Node};
use kernel::At;

/// Every string over `alphabet` of length 0..=len.
fn strings(alphabet: &[&str], len: usize) -> Vec<String> {
    let mut all = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..len {
        layer = layer.iter().flat_map(|s| alphabet.iter().map(move |a| format!("{s}{a}"))).collect();
        all.extend(layer.iter().cloned());
    }
    all
}

/// Bounds: ms in 0, 1, MAX_SAFE-1, MAX_SAFE, MAX_SAFE+1, u64::MAX; counter in 0, 1, u32::MAX-1,
/// u32::MAX; wall in the same ms values. 6*4*6 = 144 cases.
#[test]
fn clock_step_is_the_smallest_value_after_the_last_and_never_past_the_range() {
    let ms = [0, 1, MAX_SAFE - 1, MAX_SAFE, MAX_SAFE + 1, u64::MAX];
    let counters = [0, 1, u32::MAX - 1, u32::MAX];
    for &m in &ms {
        for &c in &counters {
            for &wall in &ms {
                let at = At(m, c);
                // Reference: the smallest (ms, counter) that is after `at` and not before the wall
                // clock, in wide integers so nothing can wrap.
                let (rm, rc): (u128, u128) = if wall > m {
                    (wall as u128, 0)
                } else if (c as u128) < u32::MAX as u128 {
                    (m as u128, c as u128 + 1)
                } else {
                    (m as u128 + 1, 0)
                };
                let want = (rm <= MAX_SAFE as u128).then_some(At(rm as u64, rc as u32));
                assert_eq!(at.tick(wall), want, "tick({at:?}, {wall})");
            }
        }
    }
}

/// Bounds: strings of length 0..=4 over `0 a f g A é -`, and the hash lengths 63, 64, 65.
#[test]
fn hex_checks_agree_with_a_plain_reference() {
    let alphabet = ["0", "a", "f", "g", "A", "é", "-"];
    for s in strings(&alphabet, 4) {
        let digits = s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        let want = (digits && s.len() % 2 == 0).then(|| {
            let v: Vec<char> = s.chars().collect();
            v.chunks(2).map(|p| (p[0].to_digit(16).unwrap() * 16 + p[1].to_digit(16).unwrap()) as u8).collect::<Vec<u8>>()
        });
        assert_eq!(unhex(&s), want, "unhex({s:?})");
        if let Some(bytes) = unhex(&s) {
            assert_eq!(hex(&bytes), s, "round trip of {s:?}");
        }
        assert!(!is_hash(&s), "{s:?} is too short to be a hash");
    }
    for n in [63, 64, 65] {
        for d in ["a", "0", "f"] {
            assert_eq!(is_hash(&d.repeat(n)), n == 64);
        }
        for bad in ["A", "g", "-", " "] {
            for at in [0, n - 1] {
                let mut s = "a".repeat(n);
                s.replace_range(at..at + 1, bad);
                assert!(!is_hash(&s), "{s}");
            }
        }
    }
    // 64 bytes that are not 64 characters: 32 two-byte letters.
    assert!(!is_hash(&"é".repeat(32)));
    for b in 0..=255u8 {
        assert_eq!(unhex(&hex(&[b])), Some(vec![b]));
    }
}

/// Bounds: strings of length 0..=3 over eight characters (letters, newline, tab, DEL, next line,
/// line and paragraph separators, a two-byte letter), limits 0..=7.
#[test]
fn a_label_never_holds_a_line_break_or_control_character() {
    let alphabet = ["a", "\n", "\t", "\u{7f}", "\u{85}", "\u{2028}", "\u{2029}", "é"];
    for s in strings(&alphabet, 3) {
        for max in 0..=7 {
            let bad = s.chars().any(|c| ["\n", "\t", "\u{7f}", "\u{85}", "\u{2028}", "\u{2029}"].contains(&c.to_string().as_str()));
            assert_eq!(label_ok(&s, max), !bad && s.len() <= max, "label_ok({s:?}, {max})");
        }
    }
}

/// Bounds: up to 3 events; clocks from three values, two writers, ids `a b c`; each event names
/// any subset of the three ids plus one unknown id, itself and cycles included. Every input
/// order of each case is tried.
#[test]
fn merge_order_is_the_greedy_order_for_every_small_graph() {
    let ids = ["a", "b", "c"];
    let ats = [At(0, 0), At(0, 1), At(1, 0)];
    let bys = ["x", "y"];
    let perms: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    for n in 1..=3usize {
        let per = ats.len() * bys.len() * (1 << 4);
        let total = per.pow(n as u32);
        for code in 0..total {
            let mut rest = code;
            let mut spec = Vec::new();
            for _ in 0..n {
                let c = rest % per;
                rest /= per;
                spec.push((ats[c % 3], bys[(c / 3) % 2], c / 6));
            }
            let make = |p: &[usize]| -> Vec<Node<'static>> {
                p.iter()
                    .map(|&k| {
                        let (at, by, mask) = spec[k];
                        let mut deps: Vec<&'static str> = (0..3).filter(|j| mask >> j & 1 == 1).map(|j| ids[j]).collect();
                        if mask >> 3 & 1 == 1 {
                            deps.push("unknown");
                        }
                        Node { id: ids[k], by, at, deps }
                    })
                    .collect()
            };
            let canonical = |nodes: &[Node]| -> Vec<&'static str> { order(nodes).iter().map(|&i| ids.iter().find(|x| **x == nodes[i].id).copied().unwrap()).collect() };
            let base: Vec<usize> = (0..n).collect();
            let base_nodes = make(&base);
            let got = canonical(&base_nodes);
            // A permutation of the events.
            let mut sorted = got.clone();
            sorted.sort();
            assert_eq!(sorted, ids[..n].to_vec(), "case {code}");
            // The order does not depend on the order of the input.
            for p in perms.iter().map(|p| p.iter().copied().filter(|k| *k < n).collect::<Vec<_>>()) {
                assert_eq!(canonical(&make(&p)), got, "case {code}, input order {p:?}");
            }
            // Reference: repeatedly take the smallest (at, by, id) among events whose named
            // events, among those present, are all taken. On a cycle, the rest go last by clock.
            let mut taken: Vec<&str> = Vec::new();
            let mut want: Vec<&str> = Vec::new();
            loop {
                let mut free: Vec<usize> = (0..n)
                    .filter(|&k| !taken.contains(&ids[k]))
                    .filter(|&k| base_nodes[k].deps.iter().all(|d| *d == ids[k] || !ids[..n].contains(d) || taken.contains(d)))
                    .collect();
                free.sort_by_key(|&k| (base_nodes[k].at, base_nodes[k].by, base_nodes[k].id));
                match free.first() {
                    Some(&k) => {
                        taken.push(ids[k]);
                        want.push(ids[k]);
                    }
                    None => break,
                }
            }
            let mut rest: Vec<usize> = (0..n).filter(|&k| !taken.contains(&ids[k])).collect();
            rest.sort_by_key(|&k| (base_nodes[k].at, base_nodes[k].by, base_nodes[k].id));
            want.extend(rest.iter().map(|&k| ids[k]));
            assert_eq!(got, want, "case {code}");
        }
    }
}
