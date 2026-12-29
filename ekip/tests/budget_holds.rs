//! 0.2.4: what is said of a wake that the day's budget holds back, and what the day has used: a
//! post is quoted only to a person who may read it, a wake that is over is not named, and a session
//! that ends while the day is read is counted once.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Agent, How};
use kernel::node::{About, Note, UsedToday};
use kernel::usage::Basis;
use kernel::{Body, Content, Identity, What};
use serde_json::json;
use std::path::PathBuf;
use world::*;

/// `a` waits for any post on the board, `b` can write there, and the day's budget is spent.
fn spent(name: &str) -> (World, Agent, Agent) {
    let mut w = world(name);
    let (a, b) = (w.spawn("a", ""), w.spawn("b", ""));
    let board = w.board.clone();
    w.first_wake(&a, Some(json!({ "filter": { "in": [board], "by": [b.key] }, "repeat": true })));
    let s = w.last(&b);
    w.end(&s);
    w.ada().set_budget(1).unwrap();
    w.advance(SETTLE);
    w.node.notes.clear();
    (w, a, b)
}

/// What the node says waits for `a`, once its window is over.
fn held(w: &mut World) -> Vec<About> {
    w.advance(SETTLE);
    w.advance(SETTLE);
    w.node.notes.iter().filter_map(|n| if let Note::HeldForBudget { about, .. } = n { Some(about.clone()) } else { None }).collect()
}

fn quoted(w: &World, words: &str) -> Vec<About> {
    let b = w.node.k.store.load_agent_key("b").unwrap().id();
    let by = w.node.k.store.agent_keys().unwrap().into_iter().find(|(_, key)| *key == b).unwrap().0;
    vec![About::Post { by, space: "board".into(), words: words.into(), more: 0 }]
}

const PLAIN: [About; 1] = [About::Other("a post")];

/// Another person on this machine, who may read the board or not.
fn bob(w: &World, reads: bool) {
    let bob = Identity::generate();
    w.node.k.store.save_key("bob", &bob).unwrap();
    w.ada().name_person(&bob.id()).unwrap();
    if reads {
        w.ada().grant(&bob.id(), What::Read, Some(&w.board), false).unwrap();
    }
}

fn blob_file(w: &World, hash: &str) -> PathBuf {
    fn find(dir: PathBuf, hash: &str) -> Option<PathBuf> {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|e| if e.path().is_dir() { find(e.path(), hash) } else { e.path().to_string_lossy().replace('/', "").ends_with(hash).then(|| e.path()) })
    }
    find(w.dir.join(".ekip"), hash).unwrap()
}

#[test]
fn a_held_post_is_quoted_only_when_every_person_here_may_read_it() {
    // everyone may
    let (mut w, ..) = spent("held-quoted");
    bob(&w, true);
    w.as_agent("b").emit(&w.board, "ready to look at", &[], &[], None, None).unwrap();
    assert_eq!(held(&mut w), quoted(&w, "ready to look at"));

    // a file is quoted too when the person could fetch it
    let (mut w, ..) = spent("held-file");
    w.as_agent("b").emit(&w.board, Content::Bytes(b"a page of words".to_vec()), &[], &[], None, None).unwrap();
    assert_eq!(held(&mut w), quoted(&w, "a page of words"));

    // one may not read the space: with no grant, or with one that does not count. A person's own
    // grant is never taken back, and one an agent passed on after outside reading gives nothing
    let (mut w, ..) = spent("held-no-grant");
    bob(&w, false);
    w.as_agent("b").emit(&w.board, "not for bob", &[], &[], None, None).unwrap();
    assert_eq!(held(&mut w), PLAIN);
    let (mut w, _, b) = spent("held-void-grant");
    bob(&w, false);
    w.ada().grant(&b.key, What::Read, Some(&w.board), true).unwrap();
    let tainted = w.as_agent("b");
    tainted.taint();
    tainted.grant(&w.node.k.store.load_key("bob").unwrap().id(), What::Read, Some(&w.board), false).unwrap();
    w.as_agent("b").emit(&w.board, "not yet for bob", &[], &[], None, None).unwrap();
    assert_eq!(held(&mut w), PLAIN);

    // no person's key is here
    let (mut w, ..) = spent("held-nobody");
    w.as_agent("b").emit(&w.board, "for nobody here", &[], &[], None, None).unwrap();
    std::fs::remove_file(w.node.k.store.state.join("keys/ada.key")).unwrap();
    assert_eq!(held(&mut w), PLAIN);
}

/// A line nobody checked can name any file this node holds: who may not fetch the file does not
/// see its words, though the line is in a space they read.
#[test]
fn a_post_nobody_checked_does_not_open_the_file_it_names() {
    let (mut w, ..) = spent("held-unstamped");
    bob(&w, true);
    let secret = w.ada().create_space("closed", kernel::Rule::Private, None).unwrap();
    let kept = w.ada().emit(&secret, Content::Bytes(b"what ada keeps to herself".to_vec()), &[], &[], None, None).unwrap();
    let Body::Blob(blob) = kept.body else { panic!("a file") };
    let b = w.node.k.store.load_agent_key("b").unwrap();
    let via = w.node.k.session_as("b").unwrap().emit(&w.board, "x", &[], &[], None, None).unwrap().via;
    let prev = w.node.k.head(&b.id()).unwrap().map(|head| head.1);
    forge_after(&w.node.k, &b, prev, &w.board, via.as_deref(), Body::Blob(blob), &[], None, None);
    let said = held(&mut w);
    assert!(!said.is_empty() && !format!("{said:?}").contains("keeps to herself"), "{said:?}");
    assert_eq!(said.last(), Some(&PLAIN[0]));
}

/// A file that is damaged costs the words, and not the node's loop.
#[test]
fn a_damaged_file_does_not_stop_the_node() {
    let (mut w, ..) = spent("held-damaged");
    let post = w.as_agent("b").emit(&w.board, Content::Bytes(b"a page of words".to_vec()), &[], &[], None, None).unwrap();
    let Body::Blob(blob) = post.body else { panic!("a file") };
    let file = blob_file(&w, &blob.blob);
    let mut open = std::fs::metadata(&file).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut open, 0o644);
    std::fs::set_permissions(&file, open).unwrap();
    std::fs::write(&file, "other words").unwrap();
    assert_eq!(held(&mut w), PLAIN);
}

/// A wake whose only reason is withdrawn before its window is over is cancelled, and not held.
#[test]
fn a_wake_that_is_cancelled_is_not_said_to_be_held() {
    let (mut w, ..) = spent("held-cancelled");
    let post = w.as_agent("b").emit(&w.board, "ready", &[], &[], None, None).unwrap();
    w.tick();
    w.ada().undo(&post.id).unwrap();
    // the node looks again only when the window would be over
    w.time.fetch_add(SETTLE, std::sync::atomic::Ordering::SeqCst);
    w.tick();
    assert_eq!(held(&mut w), []);
}

/// What a node counts in is its own word only while it runs: one that stopped, however it stopped,
/// leaves the word behind, and an earlier build that serves next does not change it.
#[test]
fn what_an_earlier_node_counted_in_is_not_taken_for_what_this_one_does() {
    let w = world("stale-basis");
    let (store, dir) = (w.node.k.store.state.clone(), w.dir.clone());
    let served = || kernel::Kernel::open_with(&dir, kernel::Setup { state: Some(store.clone()), ..Default::default() }).unwrap().store.served_basis();
    assert_eq!(served(), Some(Basis::Total));
    drop(w.node);
    assert_eq!(served(), None);
    let earlier = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(store.join("serving")).unwrap();
    earlier.try_lock().unwrap();
    assert_eq!((served(), std::fs::read_to_string(store.join("serving")).unwrap().as_str()), (None, "total"));
}

/// The node's own figure for an open session is read before the log: when the session ends in
/// between, what it used is in the log, and is not counted a second time.
#[test]
fn a_session_that_ends_while_the_day_is_read_is_counted_once() {
    let mut w = world("day-once");
    let a = w.spawn("a", "");
    w.advance(SETTLE);
    let wake = w.node.k.sessions().unwrap()[0].wake.clone();
    let row = |basis: &str, used: u64| serde_json::from_value(json!({ "wake": wake, "agent": a.id, "key": a.key, "body": "stand-in", "opened_at": 1, "turns": 1, "tool_calls": 0, "budget_estimate": used, "budget_basis": basis })).unwrap();
    let day = |w: &World, row, basis| UsedToday::with(&w.node.k, w.now(), basis, vec![row]).unwrap();
    let open = day(&w, row("total", 700), Basis::Total);
    assert_eq!((open.open, open.open_sessions, open.open_silent, open.all()), (700, 1, 0, Some(700)));
    // nothing used yet is a figure too
    let none = day(&w, row("total", 0), Basis::Total);
    assert_eq!((none.open_silent, none.all()), (0, Some(0)));
    // in other units: no sum
    let other = day(&w, row("output", 700), Basis::Total);
    assert_eq!((other.open, other.open_other, other.all()), (0, 1, None));
    // written by an earlier build, which names no unit: no sum either, on any basis
    let mut unsaid = serde_json::to_value(row("total", 700)).unwrap();
    unsaid.as_object_mut().unwrap().remove("budget_basis").unwrap();
    for basis in [Basis::Total, Basis::Output] {
        let old = day(&w, serde_json::from_value(unsaid.clone()).unwrap(), basis);
        assert_eq!((old.open, old.open_other, old.all()), (0, 1, None));
    }
    let before = row("total", 700);
    let mut end = kernel::body::Ended::new(true, "exit 0");
    end.usage = serde_json::from_value(json!({ "reported_tokens": 1_000 })).unwrap();
    *w.last(&a).over.lock().unwrap() = Some(end);
    w.tick();
    let after = day(&w, before, Basis::Total);
    assert_eq!(after.sessions[0].how, Some(How::Ended));
    assert_eq!((after.open, after.open_sessions, after.all()), (0, 0, Some(1_000)));
}
