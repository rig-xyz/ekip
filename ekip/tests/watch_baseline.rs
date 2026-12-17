//! Step 4: a watched folder keeps its last look across a node that stops and starts again,
//! and across a look that fails, so what changed in between is still said.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::{Kernel, Origin};
use serde_json::Value;
use world::*;

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        kernel::Body::Text(t) => t.clone(),
        kernel::Body::Blob(_) => String::new(),
    }
}

/// What the watch wrote on the board, as (tags, body).
fn written(w: &World) -> Vec<(Vec<String>, Value)> {
    all(&w.ada(), &within(&w.board)).iter().filter(|f| f.origin == Origin::Outside).map(|f| (f.event.tags.clone(), serde_json::from_str(&text(f)).unwrap())).collect()
}

fn restart(w: World) -> World {
    let World { dir, node, time, stage, board } = w;
    drop(node);
    let node = node_on(&dir, &time, &stage, Kernel::open_with(&dir, setup(&time)).unwrap());
    World { dir, node, time, stage, board }
}

fn tags(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn what_changed_while_no_node_looked_is_said_on_return_and_tagged_offline() {
    let mut w = world("baseline-restart");
    let files = folder("baseline-restart-files");
    std::fs::write(files.join("kept.txt"), "same").unwrap();
    std::fs::write(files.join("edited.txt"), "before").unwrap();
    std::fs::write(files.join("gone.txt"), "bye").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    assert!(written(&w).is_empty(), "the first look of a new watch only remembers");

    // the node stops; the folder changes; a node starts again
    let w0 = w;
    std::fs::write(files.join("edited.txt"), "after, and longer").unwrap();
    std::fs::remove_file(files.join("gone.txt")).unwrap();
    std::fs::write(files.join("new.txt"), "hello").unwrap();
    let mut w = restart(w0);
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    let seen: Vec<(Vec<String>, &str)> = said.iter().map(|(t, b)| (t.clone(), b["path"].as_str().unwrap())).collect();
    assert_eq!(seen, [(tags(&["file", "changed", "offline"]), "edited.txt"), (tags(&["file", "removed", "offline"]), "gone.txt"), (tags(&["file", "added", "offline"]), "new.txt")]);

    // once looked at again, changes are seen as they come, not offline
    std::fs::write(files.join("kept.txt"), "no longer the same").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    assert_eq!(said.len(), 4);
    assert_eq!(said[3].0, tags(&["file", "changed"]));
    assert_eq!(said[3].1["path"], "kept.txt");
}

#[test]
fn a_look_that_fails_keeps_the_last_one_and_says_gap_once_per_episode() {
    let mut w = world("baseline-gap");
    let files = folder("baseline-gap-files");
    let aside = files.with_extension("aside");
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::write(files.join("a.txt"), "a").unwrap();
    std::fs::write(files.join("b.txt"), "b").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);

    // the folder goes away for several looks: one gap
    std::fs::rename(&files, &aside).unwrap();
    for _ in 0..3 {
        w.advance(kernel::watch::EVERY_MS);
    }
    let said = written(&w);
    assert_eq!(said, [(tags(&["file", "gap"]), serde_json::json!({ "gap": "unreadable" }))]);

    // it comes back changed: the changes against the kept look are said
    std::fs::remove_file(aside.join("b.txt")).unwrap();
    std::fs::write(aside.join("c.txt"), "c").unwrap();
    std::fs::rename(&aside, &files).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    let seen: Vec<(Vec<String>, &str)> = said[1..].iter().map(|(t, b)| (t.clone(), b["path"].as_str().unwrap())).collect();
    assert_eq!(seen, [(tags(&["file", "removed"]), "b.txt"), (tags(&["file", "added"]), "c.txt")]);

    // a second failure is a second episode
    std::fs::rename(&files, &aside).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    w.advance(kernel::watch::EVERY_MS);
    let gaps = written(&w).into_iter().filter(|(t, _)| t.contains(&"gap".to_string())).count();
    assert_eq!(gaps, 2);
    std::fs::rename(&aside, &files).unwrap();
}

#[test]
fn a_folder_unreadable_when_a_node_starts_again_still_keeps_the_stored_look() {
    let mut w = world("baseline-gap-restart");
    let files = folder("baseline-gap-restart-files");
    let aside = files.with_extension("aside");
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::write(files.join("a.txt"), "a").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let w0 = w;
    std::fs::rename(&files, &aside).unwrap();
    let mut w = restart(w0);
    w.advance(kernel::watch::EVERY_MS);
    std::fs::write(aside.join("a.txt"), "a, changed").unwrap();
    std::fs::rename(&aside, &files).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    assert_eq!(said[0].0, tags(&["file", "gap"]));
    assert_eq!(said[1].0, tags(&["file", "changed", "offline"]));
    assert_eq!(said.len(), 2);
}

#[test]
fn kept_looks_that_cannot_be_read_are_said_put_aside_and_never_a_silent_reset() {
    let mut w = world("baseline-bad");
    let one = folder("baseline-bad-one");
    let two = folder("baseline-bad-two");
    std::fs::write(one.join("x"), "x").unwrap();
    kernel::watch::add(&w.node.k, "ada", &one, &w.board).unwrap();
    kernel::watch::add(&w.node.k, "ada", &two, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let state = w.node.k.store.state.clone();
    assert!(state.join("watched.json").exists());

    let w0 = w;
    std::fs::write(state.join("watched.json"), "{ not json").unwrap();
    std::fs::write(one.join("x"), "changed while no node looked").unwrap();
    let mut w = restart(w0);
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    // one gap for each watch, and the first look only remembers
    assert_eq!(said, vec![(tags(&["file", "gap"]), serde_json::json!({ "gap": "baseline unreadable" })); 2]);
    assert_eq!(std::fs::read_to_string(state.join("watched.json.bad")).unwrap(), "{ not json");
    // and the looks are kept again from here
    assert_eq!(kernel::watch::baselines(&state).unwrap().len(), 2);
    std::fs::write(two.join("y"), "y").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    assert_eq!(said.len(), 3);
    assert_eq!(said[2].0, tags(&["file", "added"]));
}

#[test]
fn a_watch_taken_out_of_watches_json_drops_its_kept_look() {
    let mut w = world("baseline-removed");
    let one = folder("baseline-removed-one");
    let two = folder("baseline-removed-two");
    kernel::watch::add(&w.node.k, "ada", &one, &w.board).unwrap();
    kernel::watch::add(&w.node.k, "ada", &two, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let state = w.node.k.store.state.clone();
    assert_eq!(kernel::watch::baselines(&state).unwrap().len(), 2);
    let mut watches = kernel::watch::watches(&state).unwrap();
    let kept = watches.remove(0);
    kernel::watch::set_watches(&state, &watches).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let left = kernel::watch::baselines(&state).unwrap();
    assert_eq!(left.len(), 1);
    assert_ne!(left[0].folder, kept.folder);
}

#[test]
fn a_failed_save_is_retried_even_when_nothing_else_changes() {
    let mut w = world("baseline-retry");
    let files = folder("baseline-retry-files");
    std::fs::write(files.join("roadmap.md"), "one").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    let state = w.node.k.store.state.clone();
    let path = state.join("watched.json");
    w.advance(kernel::watch::EVERY_MS);
    std::fs::rename(&path, state.join("previous.json")).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(files.join("roadmap.md"), "revision two").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(written(&w).len(), 1);
    std::fs::remove_dir(&path).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(kernel::watch::baselines(&state).unwrap().len(), 1);
    let mut w = restart(w);
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(written(&w).len(), 1);
}

#[test]
fn an_unreadable_child_keeps_the_baseline_through_restart() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    let mut w = world("baseline-child");
    let files = folder("baseline-child-files");
    let child = files.join("sub");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("kept"), "a").unwrap();
    fs::write(child.join("gone"), "b").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let path = w.node.k.store.state.join("watched.json");
    let saved = fs::read(&path).unwrap();
    fs::set_permissions(&child, Permissions::from_mode(0o000)).unwrap();
    let denied = fs::read_dir(&child).is_err();
    w.advance(kernel::watch::EVERY_MS);
    let mut w = restart(w);
    w.advance(kernel::watch::EVERY_MS);
    w.advance(kernel::watch::EVERY_MS);
    fs::set_permissions(&child, Permissions::from_mode(0o700)).unwrap();
    if !denied {
        return; // privileged test user
    }
    assert_eq!(written(&w), vec![(tags(&["file", "gap"]), serde_json::json!({"gap":"unreadable"})); 2]);
    assert_eq!(fs::read(path).unwrap(), saved);
    fs::remove_file(child.join("gone")).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    assert_eq!(said.len(), 3);
    assert_eq!(said[2].0, tags(&["file", "removed", "offline"]));
    assert_eq!(said[2].1["path"], "sub/gone");
}

#[test]
fn partial_first_scan_still_tracks_readable_files() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    let mut w = world("partial-first");
    let files = folder("partial-first-files");
    let child = files.join("sub");
    fs::create_dir(&child).unwrap();
    fs::set_permissions(&child, Permissions::from_mode(0o000)).unwrap();
    fs::write(files.join("roadmap.md"), "v1").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    fs::write(files.join("roadmap.md"), "version two").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    fs::set_permissions(&child, Permissions::from_mode(0o700)).unwrap();
    let said = written(&w);
    let edit = said.last().unwrap();
    assert_eq!(edit.0, tags(&["file", "changed"]));
    assert_eq!(edit.1["path"], "roadmap.md");
}

#[test]
fn a_readable_sibling_keeps_reporting_while_a_child_is_unreadable() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    let mut w = world("partial-sibling");
    let files = folder("partial-sibling-files");
    let child = files.join("sub");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("same"), "a").unwrap();
    fs::write(files.join("roadmap.md"), "v1").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let mut w = restart(w);
    fs::set_permissions(&child, Permissions::from_mode(0o000)).unwrap();
    let denied = fs::read_dir(&child).is_err();
    w.advance(kernel::watch::EVERY_MS);
    fs::write(files.join("roadmap.md"), "version two").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let during = written(&w);
    fs::set_permissions(&child, Permissions::from_mode(0o700)).unwrap();
    if denied {
        assert!(w.node.notes.iter().any(|n| n.to_string().contains("Still watching readable files")));
    }
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(during.len(), 1 + usize::from(denied));
    let edit = during.last().unwrap();
    assert_eq!(edit.0, tags(&["file", "changed"]));
    assert_eq!(edit.1["path"], "roadmap.md");
    assert_eq!(written(&w), during);
}

#[test]
fn over_capacity_keeps_tracking_known_files_without_admitting_arbitrary_replacements() {
    use std::fs;
    let mut w = world("growth");
    let files = folder("growth-files");
    fs::write(files.join("roadmap.md"), "initial").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let deps = files.join("deps");
    fs::create_dir(&deps).unwrap();
    for n in 0..kernel::watch::FILES + 2 {
        fs::File::create(deps.join(n.to_string())).unwrap();
    }
    fs::write(files.join("roadmap.md"), "edited during overflow").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    fs::remove_file(deps.join("1")).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    let rejected = kernel::watch::add(&w.node.k, "ada", &deps, &w.board);
    fs::remove_dir_all(deps).unwrap();
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].1["gap"], "file limit");
    assert_eq!(said[1].1["path"], "roadmap.md");
    assert_eq!(written(&w), said);
    assert!(rejected.unwrap_err().to_string().contains("10000"));
}

/// A v0.1.0 watch has no saved file list. Its first truncated scan establishes
/// a bounded baseline, including across a restart before full discovery.
#[test]
fn an_oversized_watch_without_a_baseline_tracks_edits_and_recovers_without_false_additions() {
    use std::fs;
    let mut w = world("upgrade-over-limit");
    let files = folder("upgrade-files");
    let deps = files.join("deps");
    fs::create_dir(&deps).unwrap();
    fs::write(files.join("roadmap.md"), "v1").unwrap();
    kernel::watch::add(&w.node.k, "ada", &files, &w.board).unwrap();
    for n in 0..kernel::watch::FILES + 2 {
        fs::File::create(deps.join(n.to_string())).unwrap();
    }
    w.advance(kernel::watch::EVERY_MS);
    assert_eq!(written(&w), vec![(tags(&["file", "gap"]), serde_json::json!({"gap":"file limit"}))]);
    fs::write(files.join("roadmap.md"), "version two").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let said = written(&w);
    assert_eq!(said.len(), 2);
    assert_eq!(said[1].0, tags(&["file", "changed"]));
    assert_eq!(said[1].1["path"], "roadmap.md");

    // Choose an omitted path without assuming a filesystem enumeration order.
    let saved = kernel::watch::baselines(&w.node.k.store.state).unwrap();
    let known = &saved[0].files;
    assert_eq!(known.len(), kernel::watch::FILES);
    let missed = (0..kernel::watch::FILES + 2).map(|n| format!("deps/{n}"))
        .find(|p| !known.contains_key(p)).unwrap();
    let mut w = restart(w);
    fs::write(files.join("roadmap.md"), "edited offline").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    assert!(written(&w).iter().any(|(t, e)| *t == tags(&["file", "changed", "offline"]) && e["path"] == "roadmap.md"));
    for p in known.keys().filter(|p| p.starts_with("deps/")).take(4) {
        fs::remove_file(files.join(p)).unwrap();
    }
    w.advance(kernel::watch::EVERY_MS);
    let recovered = written(&w);
    assert_eq!(recovered.iter().filter(|(_, e)| e["change"] == "removed").count(), 4);
    assert!(!recovered.iter().any(|(_, e)| e["change"] == "added"));
    fs::write(files.join(&missed), "now visible").unwrap();
    fs::write(files.join("new.txt"), "new").unwrap();
    w.advance(kernel::watch::EVERY_MS);
    let after = written(&w);
    assert!(after.iter().any(|(_, e)| e["change"] == "changed" && e["path"] == missed));
    assert!(after.iter().any(|(_, e)| e["change"] == "added" && e["path"] == "new.txt"));
    fs::remove_dir_all(files).unwrap();
}
