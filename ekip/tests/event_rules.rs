//! Rules of the envelope that are written in comments in `event.rs` and `merge.rs`, one case each:
//! a correctly signed event is still refused when its shape is wrong, an optional field is never
//! `null`, a clock never wraps, and merging never drops an event.

use kernel::event::{Draft, MAX_SAFE, TAG_MAX};
use kernel::merge::{order, Node};
use kernel::{At, Body, Event, Identity, Line};

fn draft() -> Draft {
    Draft { at: At(1_764_770_000_000, 0), via: None, space: "ab".repeat(32), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body: Body::Text("x".into()) }
}

fn signed(change: impl FnOnce(&mut Draft)) -> Event {
    let mut d = draft();
    change(&mut d);
    Event::sign(&Identity::from_seed([7u8; 32]), d)
}

#[test]
fn a_signed_event_with_a_wrong_shape_is_refused() {
    assert_eq!(signed(|_| {}).verify(), Ok(()));
    // the control: each of these is signed correctly, only its shape is wrong
    assert_eq!(signed(|d| d.at = At(MAX_SAFE + 1, 0)).verify(), Err("number out of range"));
    assert_eq!(signed(|d| d.weight = Some(MAX_SAFE as i64 + 1)).verify(), Err("number out of range"));
    assert_eq!(signed(|d| d.weight = Some(-(MAX_SAFE as i64) - 1)).verify(), Err("number out of range"));
    assert_eq!(signed(|d| d.weight = Some(MAX_SAFE as i64)).verify(), Ok(()));
    assert_eq!(signed(|d| d.space = "AB".repeat(32)).verify(), Err("shape"), "hex is lower case");
    assert_eq!(signed(|d| d.space = "main".into()).verify(), Err("shape"), "only `kernel` is a space that is not a hash");
    assert_eq!(signed(|d| d.space = "kernel".into()).verify(), Ok(()));
    assert_eq!(signed(|d| d.refs = vec!["ab".into()]).verify(), Err("shape"));
    assert_eq!(signed(|d| d.prev = Some("a".repeat(65))).verify(), Err("shape"));
    assert_eq!(signed(|d| d.via = Some("g".repeat(64))).verify(), Err("shape"));
    assert_eq!(signed(|d| d.body = Body::Blob(kernel::event::BlobRef { blob: "zz".into() })).verify(), Err("shape"));
}

#[test]
fn a_tag_cannot_start_a_line_of_its_own() {
    let refused = "a tag holds a control character or is too long";
    for bad in ["a\nb", "a\rb", "a\u{0}b", "a\u{7f}b", "a\u{2028}b", "a\u{2029}b", "a\u{85}b"] {
        assert_eq!(signed(|d| d.tags = vec![bad.into()]).verify(), Err(refused), "{bad:?}");
    }
    assert_eq!(signed(|d| d.tags = vec!["é".repeat(TAG_MAX / 2)]).verify(), Ok(()), "the limit is in bytes: exactly TAG_MAX passes");
    assert_eq!(signed(|d| d.tags = vec!["é".repeat(TAG_MAX / 2 + 1)]).verify(), Err(refused));
    assert_eq!(signed(|d| d.tags = vec!["ok".into(), "x".repeat(TAG_MAX + 1)]).verify(), Err(refused), "one bad tag among good ones");
}

#[test]
fn an_optional_field_is_absent_never_null_and_unknown_fields_are_refused() {
    let line = serde_json::to_string(&Line { event: signed(|_| {}), stamp: None }).unwrap();
    assert!(serde_json::from_str::<Line>(&line).is_ok());
    for field in ["via", "prev", "weight", "verdict"] {
        let with_null = line.replacen("\"event\":{", &format!("\"event\":{{\"{field}\":null,"), 1);
        assert!(serde_json::from_str::<Line>(&with_null).is_err(), "`{field}: null` must not read as absent");
    }
    let with_stamp_null = line.replacen("}}", "},\"stamp\":null}", 1);
    assert!(serde_json::from_str::<Line>(&with_stamp_null).is_err(), "`stamp: null` must not read as absent");
    let unknown = line.replacen("\"event\":{", "\"event\":{\"extra\":1,", 1);
    assert!(serde_json::from_str::<Line>(&unknown).is_err());
}

#[test]
fn a_clock_never_wraps_and_never_leaves_the_safe_range() {
    assert_eq!(At(5, 0).tick(9), Some(At(9, 0)), "wall clock ahead: counter restarts");
    assert_eq!(At(5, 3).tick(5), Some(At(5, 4)));
    assert_eq!(At(5, 3).tick(1), Some(At(5, 4)), "wall clock behind: the clock still moves forward");
    assert_eq!(At(5, u32::MAX).tick(5), Some(At(6, 0)), "a used-up counter moves the milliseconds");
    assert_eq!(At(MAX_SAFE, u32::MAX).tick(0), None, "no next value at the end of the range");
    assert_eq!(At(MAX_SAFE, 0).tick(MAX_SAFE + 10), None, "the wall clock cannot push it past 2^53");
    assert_eq!(At(u64::MAX, u32::MAX).tick(0), None, "no overflow");
    let mut at = At(MAX_SAFE, u32::MAX - 2);
    let mut last = at;
    while let Some(next) = at.tick(0) {
        assert!(next > last);
        last = next;
        at = next;
    }
    assert_eq!(last, At(MAX_SAFE, u32::MAX), "it stops at the end of the range, it does not wrap");
    assert!(last.0 <= MAX_SAFE);
}

#[test]
fn merging_never_drops_an_event_even_when_references_form_a_cycle() {
    let ids = ["a", "b", "c", "d"];
    // a <-> b refer to each other; c follows b; d is free
    let nodes = vec![
        Node { id: "a", by: "w", at: At(4, 0), deps: vec!["b"] },
        Node { id: "b", by: "w", at: At(3, 0), deps: vec!["a"] },
        Node { id: "c", by: "w", at: At(1, 0), deps: vec!["b"] },
        Node { id: "d", by: "w", at: At(9, 0), deps: vec![] },
    ];
    let out = order(&nodes);
    let mut sorted = out.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![0, 1, 2, 3], "every event comes out exactly once");
    assert_eq!(out[0], 3, "what is free comes first");
    // the same answer whatever the order of the input
    let reversed: Vec<Node> = nodes.iter().rev().map(|n| Node { id: n.id, by: n.by, at: n.at, deps: n.deps.clone() }).collect();
    let names: Vec<&str> = order(&reversed).into_iter().map(|i| reversed[i].id).collect();
    let first: Vec<&str> = out.into_iter().map(|i| ids[i]).collect();
    assert_eq!(names, first);
    // an event that names itself, or an id that is not there, is ignored
    let odd = vec![Node { id: "x", by: "w", at: At(1, 0), deps: vec!["x", "nowhere"] }];
    assert_eq!(order(&odd), vec![0]);
}
