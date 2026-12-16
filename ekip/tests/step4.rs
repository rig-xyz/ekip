//! Step 4 without a process: repeating schedules, the records a person writes for the day's
//! ceiling and for an adapter, and the views a surface reads. The model proxy has its own
//! file, `tests/model.rs`.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::meter::Ceiling;
use kernel::node::Note;
use kernel::{Filter, Identity, Origin, Refusal, KERNEL_SPACE};
use serde_json::json;
use world::*;

// ---------------------------------------------------------------- repeating schedules

#[test]
fn a_repeating_timer_wakes_again_without_being_armed_again() {
    let mut w = world("repeat-timer");
    let a = w.spawn("a", "every second, look");
    let first = w.first_wake(&a, Some(json!({ "timer": 1_000, "repeat": true })));
    assert!(!w.node.notes.contains(&Note::Unarmed { agent: a.key.clone(), wake: first.wake.clone() }), "a schedule is armed");
    for n in 2..=4 {
        w.advance(999);
        assert_eq!(w.shots(&a).len(), n - 1, "not before its time");
        w.advance(1);
        let shot = w.last_shot(&a, n);
        // nothing subscribed in the session, and it still wakes next time
        w.end(&shot);
    }
}

#[test]
fn a_repeating_filter_wakes_on_each_new_event_and_never_twice_for_one() {
    let mut w = world("repeat-filter");
    let a = w.spawn("a", "answer the board");
    let board = w.board.clone();
    w.first_wake(&a, Some(json!({ "filter": { "in": [board] }, "repeat": true })));
    let ada = w.ada();
    ada.emit(&w.board, "one", &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    let second = w.last_shot(&a, 2);
    w.end(&second);
    w.advance(SETTLE * 3);
    assert_eq!(w.shots(&a).len(), 2, "the same event does not wake it again");
    w.ada().emit(&w.board, "two", &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    w.last_shot(&a, 3);
}

#[test]
fn a_repeating_subscription_takes_no_cursor_and_says_true() {
    let mut w = world("repeat-shape");
    let a = w.spawn("a", "x");
    w.advance(SETTLE);
    let shot = w.last(&a);
    let r = w.call(&shot, "subscribe", json!({ "filter": {}, "repeat": true, "cursor": "" }));
    assert!(!r.ok);
    // the record itself: a repeat of false, or with a cursor, is not a valid event
    let s = w.as_agent("a");
    assert!(s.repeat(None, None).is_err());
}

#[test]
fn a_schedule_is_stopped_by_its_writer_and_then_wakes_nobody() {
    let mut w = world("repeat-stop");
    let a = w.spawn("a", "x");
    w.advance(SETTLE);
    let shot = w.last(&a);
    let id = w.ok(&shot, "subscribe", json!({ "timer": 1_000, "repeat": true }))["id"].as_str().unwrap().to_string();
    w.end(&shot);
    w.advance(1_000);
    let second = w.last_shot(&a, 2);
    let stopped = w.ok(&second, "subscribe", json!({ "stop": id }));
    assert_eq!(stopped["stopped"], id);
    // twice is refused: a stop always stops something
    assert!(!w.call(&second, "subscribe", json!({ "stop": id })).ok);
    w.end(&second);
    assert!(w.node.notes.contains(&Note::Unarmed { agent: a.key.clone(), wake: second.wake.clone() }));
    w.advance(5_000);
    assert_eq!(w.shots(&a).len(), 2);
}

#[test]
fn only_its_writer_or_a_person_with_root_stops_a_subscription() {
    let mut w = world("repeat-who");
    let a = w.spawn("a", "x");
    let b = w.spawn("b", "y");
    w.advance(SETTLE);
    let shot_a = w.last(&a);
    let id = w.ok(&shot_a, "subscribe", json!({ "timer": 1_000, "repeat": true }))["id"].as_str().unwrap().to_string();
    let shot_b = w.last(&b);
    assert!(!w.call(&shot_b, "subscribe", json!({ "stop": id })).ok, "another agent cannot");
    w.end(&shot_a);
    w.end(&shot_b);
    // a person can
    w.ada().unsubscribe(&id).unwrap();
    w.advance(5_000);
    assert_eq!(w.shots(&a).len(), 1);
}

#[test]
fn a_repeating_timer_has_the_floor_and_a_view_lists_it() {
    let mut w = world_with("repeat-floor", Tuning { timer_floor_ms: 10_000, ..Tuning::default() });
    let a = w.spawn("a", "x");
    let first = w.first_wake(&a, Some(json!({ "timer": 0, "repeat": true })));
    let _ = first;
    let schedules = w.node.k.schedules(10_000).unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!((schedules[0].by.as_str(), schedules[0].every), (a.key.as_str(), Some(0)));
    let next = schedules[0].next.unwrap();
    w.advance(9_000);
    assert_eq!(w.shots(&a).len(), 1);
    w.time.store(next, std::sync::atomic::Ordering::SeqCst);
    w.tick();
    w.last_shot(&a, 2);
}

#[test]
fn a_subscription_that_does_not_repeat_is_spent_as_before() {
    let mut w = world("repeat-not");
    let a = w.spawn("a", "x");
    w.first_wake(&a, Some(json!({ "timer": 1_000 })));
    w.advance(1_000);
    let second = w.last_shot(&a, 2);
    w.end(&second);
    w.advance(5_000);
    assert_eq!(w.shots(&a).len(), 2);
    assert!(w.node.k.schedules(0).unwrap().is_empty());
}

// ---------------------------------------------------------------- what a person writes

#[test]
fn only_a_person_who_holds_root_sets_the_ceiling() {
    let w = world("ceiling-who");
    w.spawn("a", "x");
    let c = Ceiling { per_day: 40_000_000, day_starts: 0, reserve: 2_000_000 };
    assert!(w.as_agent("a").set_ceiling(&c).is_err());
    assert!(w.ada().set_ceiling(&Ceiling { reserve: 50_000_000, ..c }).is_err(), "a reserve larger than the ceiling");
    w.ada().set_ceiling(&c).unwrap();
    assert_eq!(w.node.k.ceiling().unwrap(), Some(c));
    let later = Ceiling { per_day: 15_000_000, ..c };
    w.ada().set_ceiling(&later).unwrap();
    assert_eq!(w.node.k.ceiling().unwrap(), Some(later), "the latest counts");
    let day = w.node.k.day(w.now()).unwrap();
    assert_eq!((day.ceiling, day.spent), (Some(later), 0));
}

#[test]
fn a_ceiling_or_an_adapter_written_around_the_kernel_by_anyone_but_a_root_person_is_no_record() {
    let w = world("ceiling-forged");
    w.spawn("a", "x");
    let agent = w.node.k.store.load_agent_key("a").unwrap();
    let ada = w.node.k.store.load_key("ada").unwrap();
    let root = w.node.k.root();
    let ceiling = json!({ "op": "ceiling", "per_day": 1_000_000_000_000u64, "day_starts": 0, "reserve": 0 }).to_string();
    let adapter = json!({ "op": "adapter", "key": agent.id() }).to_string();
    for record in [&ceiling, &adapter] {
        forge(&w.node.k, &agent, KERNEL_SPACE, None, record, std::slice::from_ref(&root), None, None); // an agent
        forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), record, &[], None, None); // no root grant named
        forge(&w.node.k, &ada, KERNEL_SPACE, None, record, std::slice::from_ref(&root), None, None); // no person's record
    }
    // a repeat that says false, and one with a cursor
    forge(&w.node.k, &agent, KERNEL_SPACE, None, &json!({ "op": "subscribe", "timer": 5, "repeat": false }).to_string(), &[], None, None);
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.rejected().unwrap().len(), 7, "{:?}", w.node.k.rejected().unwrap());
    assert_eq!(w.node.k.ceiling().unwrap(), None);
    // and with all of it, both are records
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&root), &ceiling, std::slice::from_ref(&root), None, None);
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.ceiling().unwrap().map(|c| c.per_day), Some(1_000_000_000_000));
    let _ = Refusal::NotPerson;
}

#[test]
fn what_an_adapter_writes_is_stamped_outside() {
    let w = world("adapter");
    let watcher = Identity::generate();
    w.node.k.store.save_key("watcher", &watcher).unwrap();
    let ada = w.ada();
    ada.grant(&watcher.id(), kernel::What::Write, Some(&w.board), false).unwrap();
    ada.grant(&watcher.id(), kernel::What::Read, Some(&w.board), false).unwrap();
    // before it is named, what it writes is internal
    let before = w.node.k.session_as("watcher").unwrap().emit(&w.board, "a file changed", &[], &[], None, None).unwrap();
    ada.name_adapter(&watcher.id()).unwrap();
    let after = w.node.k.session_as("watcher").unwrap().emit(&w.board, "another changed", &[], &[], None, None).unwrap();
    let origin = |id: &str| match w.ada().fetch(id).unwrap() {
        kernel::Item::Event(found) => found.origin,
        _ => panic!(),
    };
    assert_eq!(origin(&before.id), Origin::Internal);
    assert_eq!(origin(&after.id), Origin::Outside);
    // and only a person names one
    let other = Identity::generate();
    assert!(w.node.k.session_as("watcher").unwrap().name_adapter(&other.id()).is_err());
    let _ = (Filter::default(), KERNEL_SPACE);
}

// ---------------------------------------------------------------- the wrap-up reserve

#[test]
fn inside_the_reserve_a_session_is_told_to_wrap_up_and_writes_only_its_journal() {
    let mut w = world("reserve-wrap-up");
    let a = w.spawn("a", "x");
    w.advance(SETTLE);
    let shot = w.last(&a);
    let board = w.board.clone();
    assert!(w.call(&shot, "emit", json!({ "space": board, "body": "before" })).ok);
    // a person sets a ceiling whose reserve is all of it: the day is in its reserve at once
    w.ada().set_ceiling(&Ceiling { per_day: 100, day_starts: 0, reserve: 100 }).unwrap();
    w.tick();
    let r = w.call(&shot, "emit", json!({ "space": board, "body": "after" }));
    assert!(!r.ok, "{}", r.value);
    assert!(r.warning.is_some(), "the first call inside the reserve is told to wrap up");
    assert!(r.value["error"].as_str().unwrap().contains("journal"));
    assert!(w.call(&shot, "emit", json!({ "space": a.id, "body": "done: x; next: y" })).ok, "the hand-off note is written");
    assert!(!w.call(&shot, "spawn", json!({ "seed": "s", "body": "stand-in" })).ok);
    // a subscription for the next day still arms
    assert!(w.call(&shot, "subscribe", json!({ "timer": 60_000 })).ok);
}

// ---------------------------------------------------------------- a watched folder

fn tags_of(found: &kernel::Found) -> Vec<String> {
    found.event.tags.clone()
}

#[test]
fn a_change_in_a_watched_folder_is_an_outside_event_that_wakes_who_subscribed() {
    let mut w = world("watched");
    let folder = w.dir.parent().unwrap().join(format!("watched-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join(".git")).unwrap();
    std::fs::write(folder.join("old.txt"), "there before").unwrap();
    let a = w.spawn("a", "answer what changes");
    let board = w.board.clone();
    w.first_wake(&a, Some(json!({ "filter": { "in": [board], "origin": "outside" }, "repeat": true })));
    kernel::watch::add(&w.node.k, "ada", &folder, &w.board).unwrap();
    // the first look remembers and writes nothing
    w.advance(kernel::watch::EVERY_MS);
    assert!(all(&w.ada(), &within(&w.board)).is_empty());
    std::fs::write(folder.join("new.txt"), "hello").unwrap();
    std::fs::write(folder.join(".git").join("index"), "passed over").unwrap();
    std::fs::remove_file(folder.join("old.txt")).unwrap();
    // a link in the folder is no file of it, whatever it points to
    std::os::unix::fs::symlink("/etc/hosts", folder.join("link")).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let events = all(&w.ada(), &within(&w.board));
    let said: Vec<serde_json::Value> = events.iter().map(|f| serde_json::from_str(&text(f)).unwrap()).collect();
    assert_eq!(said.iter().map(|v| (v["change"].as_str().unwrap(), v["path"].as_str().unwrap())).collect::<Vec<_>>(), [("added", "new.txt"), ("removed", "old.txt")]);
    assert_eq!(said[0]["blake3"], blake3::hash(b"hello").to_hex().to_string());
    assert!(events.iter().all(|f| f.origin == Origin::Outside));
    assert_eq!(tags_of(&events[0]), ["file", "added"]);
    // and it wakes the agent that subscribed to outside events on the board
    w.advance(SETTLE);
    w.last_shot(&a, 2);
}

#[test]
fn a_folder_inside_the_swarm_or_the_nodes_state_is_not_watched_and_one_that_holds_them_skips_them() {
    let mut w = world("watched-own");
    assert!(kernel::watch::add(&w.node.k, "ada", &w.node.k.store.dir, &w.board).is_err());
    assert!(kernel::watch::add(&w.node.k, "ada", &w.node.k.store.state, &w.board).is_err());
    let habitats = w.node.k.store.habitats();
    let inside_hab = habitats.join("agent-box");
    std::fs::create_dir_all(&inside_hab).unwrap();
    assert!(kernel::watch::add(&w.node.k, "ada", &habitats, &w.board).is_err(), "habitats root must not be watched");
    assert!(kernel::watch::add(&w.node.k, "ada", &inside_hab, &w.board).is_err(), "folder inside habitats must not be watched");
    // an agent cannot set one up
    w.spawn("a", "x");
    let elsewhere = w.dir.parent().unwrap().join(format!("watched-own-{}", std::process::id()));
    std::fs::create_dir_all(&elsewhere).unwrap();
    assert!(kernel::watch::add(&w.node.k, "a", &elsewhere, &w.board).is_err());
    // the swarm's folder itself, which holds its log: the log's own writes are not changes
    kernel::watch::add(&w.node.k, "ada", &w.dir, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    w.ada().emit(&w.board, "a write to the log", &[], &[], None, None).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    w.advance(kernel::watch::EVERY_MS);
    let from_files = all(&w.ada(), &within(&w.board)).into_iter().filter(|f| f.origin == Origin::Outside).count();
    assert_eq!(from_files, 0, "{:?}", all(&w.ada(), &within(&w.board)).iter().map(text).collect::<Vec<_>>());
}

#[test]
fn many_changes_at_once_are_a_bounded_number_of_events() {
    let mut w = world("watched-many");
    let folder = w.dir.parent().unwrap().join(format!("watched-many-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    kernel::watch::add(&w.node.k, "ada", &folder, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    for i in 0..(kernel::watch::EVENTS + 10) {
        std::fs::write(folder.join(format!("f{i:03}")), "x").unwrap();
    }
    w.advance(kernel::watch::EVERY_MS);
    let events = all(&w.ada(), &within(&w.board));
    assert_eq!(events.len(), kernel::watch::EVENTS + 1);
    let last: serde_json::Value = serde_json::from_str(&text(events.last().unwrap())).unwrap();
    assert_eq!(last["changes"], kernel::watch::EVENTS + 10);
}

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        kernel::Body::Text(t) => t.clone(),
        kernel::Body::Blob(_) => String::new(),
    }
}

// ---------------------------------------------------------------- what the pulse shows

#[test]
fn the_pulse_shows_the_schedules_the_day_and_an_adapter_as_outside_not_as_a_tainted_writer() {
    let mut w = world("pulse-step4");
    let a = w.spawn("a", "every hour");
    w.first_wake(&a, Some(json!({ "timer": 3_600_000, "repeat": true })));
    w.ada().set_ceiling(&Ceiling { per_day: 40_000_000, day_starts: 0, reserve: 2_000_000 }).unwrap();
    let folder = w.dir.parent().unwrap().join(format!("pulse-watched-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let watch = kernel::watch::add(&w.node.k, "ada", &folder, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    std::fs::write(folder.join("x"), "y").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let p = kernel::views::pulse(&w.node.k, 50).unwrap();
    assert_eq!(p["schedules"].as_array().unwrap().len(), 1);
    assert_eq!((p["schedules"][0]["key"].as_str(), p["schedules"][0]["every"].as_u64()), (Some(a.key.as_str()), Some(3_600_000)));
    assert_eq!((p["day"]["ceiling"]["per_day"].as_u64(), p["day"]["ceiling"]["reserve"].as_u64(), p["day"]["spent"].as_u64()), (Some(40_000_000), Some(2_000_000), Some(0)));
    let adapter = w.node.k.store.load_agent_key(&watch.key).unwrap().id();
    assert_eq!(p["names"]["keys"][&adapter]["kind"], "adapter");
    assert!(p["eye"].as_array().unwrap().iter().all(|e| e["kind"] != "tainted writer"), "{}", p["eye"]);
    let waits: Vec<&str> = p["waits"].as_array().unwrap().iter().map(|w| w["waits"].as_str().unwrap()).collect();
    assert_eq!(waits, ["waits for its schedule"]);
}
