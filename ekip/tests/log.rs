//! The log on disk: tampering, forged stamps, the refusals of each call, taint, cursors, and
//! the index being nothing more than a cache of the files.

mod common;

use common::*;
use kernel::{Body, Content, Cursor, Error, Filter, Identity, Item, Kernel, Origin, Refusal, Rule, Session, Stamp, Verdict, What, KERNEL_SPACE};

/// A swarm with a person ("ada"), an open space ("board") and an agent that may read and write it.
struct World {
    dir: std::path::PathBuf,
    k: Kernel,
    board: String,
    scout: Identity,
}

fn world(name: &str) -> World {
    let dir = folder(name);
    let k = Kernel::init(&dir, "ada").unwrap();
    let scout = Identity::generate();
    let board = {
        let ada = k.session_as("ada").unwrap();
        let board = ada.create_space("board", Rule::Open, None).unwrap();
        ada.grant(&scout.id(), What::Write, Some(&board), false).unwrap();
        ada.grant(&scout.id(), What::Read, Some(&board), false).unwrap();
        board
    };
    World { dir, k, board, scout }
}

fn note(s: &Session, space: &str, body: &str) -> kernel::Event {
    s.emit(space, body, &[], &[], None, None).unwrap()
}

fn refused<T: std::fmt::Debug>(result: kernel::Result<T>) -> Refusal {
    match result {
        Err(Error::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn reasons(k: &Kernel) -> Vec<(u64, String)> {
    k.rejected().unwrap().into_iter().map(|(_, n, why)| (n, why)).collect()
}

// ---------------------------------------------------------------- tampering

#[test]
fn a_tampered_line_is_detected() {
    let w = world("tamper-body");
    let scout = w.k.session(w.scout.clone());
    for body in ["first", "second", "third"] {
        note(&scout, &w.board, body);
    }
    let mut lines = lines(&w.k, &scout.id());
    assert!(lines[1].contains("\"second\""));
    lines[1] = lines[1].replace("\"second\"", "\"sEcond\"");
    write_lines(&w.k, &scout.id(), &lines);

    // the changed line no longer hashes to its id, and what was chained to it goes with it
    assert!(w.k.rebuild().is_err());
    assert_eq!(reasons(&w.k), vec![(1, "id is not the hash of the fields".to_string()), (2, "does not follow the previous event".to_string())]);
    // two events this node had seen are gone, so it answers nothing until a person decides
    let ada = w.k.session_as("ada").unwrap();
    assert!(matches!(ada.query(&within(&w.board), &Cursor::default(), 10), Err(Error::Bad(_))));
    assert_eq!(w.k.lost().unwrap().len(), 1);
    w.k.accept(&scout.id()).unwrap();
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first"]);
}

#[test]
fn tampering_is_noticed_without_asking_for_a_rebuild() {
    let w = world("tamper-open");
    let scout = w.scout.clone();
    for body in ["first", "second"] {
        note(&w.k.session(scout.clone()), &w.board, body);
    }
    let mut lines = lines(&w.k, &scout.id());
    lines[0] = lines[0].replace("\"first\"", "\"forged, and longer\"");
    let file = w.k.store.log_path(&scout.id());
    drop(w.k);
    std::fs::write(file, lines.join("\n") + "\n").unwrap();

    let k = Kernel::open(&w.dir).unwrap();
    let refused = k.session_as("ada").unwrap().query(&within(&w.board), &Cursor::default(), 10);
    assert!(matches!(refused, Err(Error::Bad(why)) if why.contains("went backwards")));
    assert_eq!(reasons(&k), vec![(0, "id is not the hash of the fields".to_string()), (1, "does not follow the previous event".to_string())]);
}

#[test]
fn a_changed_signature_stamp_or_order_is_detected() {
    let w = world("tamper-other");
    let scout = w.k.session(w.scout.clone());
    for body in ["first", "second", "third", "fourth"] {
        note(&scout, &w.board, body);
    }
    let original = lines(&w.k, &scout.id());
    let broken = "does not follow the previous event".to_string();
    // write a damaged version of the file, read what the node makes of it, put the file back
    let damaged = |changed: Vec<String>| -> (Vec<(u64, String)>, bool) {
        write_lines(&w.k, &scout.id(), &changed);
        let lost = w.k.rebuild().is_err();
        let found = reasons(&w.k);
        write_lines(&w.k, &scout.id(), &original);
        w.k.rebuild().expect("the restored file is whole again");
        (found, lost)
    };

    // a signature from another event, on the first line: nothing after it can be trusted
    let sig = |line: &str| line.split("\"sig\":\"").nth(1).unwrap()[..128].to_string();
    let mut changed = original.clone();
    changed[0] = changed[0].replacen(&sig(&original[0]), &sig(&original[1]), 1);
    assert_eq!(damaged(changed), (vec![(0, "signature".to_string()), (1, broken.clone()), (2, broken.clone()), (3, broken.clone())], true));

    // a stamp edited to claim a person wrote it, on the last line
    let mut changed = original.clone();
    assert!(changed[3].contains("\"origin\":\"internal\""));
    changed[3] = changed[3].replace("\"origin\":\"internal\"", "\"origin\":\"person\"");
    assert_eq!(damaged(changed), (vec![(3, "stamp signature".to_string())], true));

    // two lines swapped: the one that jumped ahead does not follow, the other one still does
    let mut changed = original.clone();
    changed.swap(2, 3);
    assert_eq!(damaged(changed), (vec![(2, broken.clone())], true));

    // a line removed from the middle
    let mut changed = original.clone();
    changed.remove(1);
    assert_eq!(damaged(changed), (vec![(1, broken.clone()), (2, broken.clone())], true));

    // a line that is not an event: skipped, and nothing is lost
    let mut changed = original.clone();
    changed.push("{\"event\":{},\"origin\":\"person\"}".to_string());
    assert_eq!(damaged(changed), (vec![(4, "not an event line".to_string())], false));

    // a line copied into another writer's file: not that writer's
    let ada_id = w.k.session_as("ada").unwrap().id();
    let mut theirs = lines(&w.k, &ada_id);
    let before = theirs.len() as u64;
    theirs.push(original[0].clone());
    write_lines(&w.k, &ada_id, &theirs);
    w.k.rebuild().unwrap();
    assert_eq!(w.k.rejected().unwrap(), vec![(ada_id, before, "written by another writer than the file's".to_string())]);
}

// ---------------------------------------------------------------- a file is a chain

fn went_backwards<T: std::fmt::Debug>(result: kernel::Result<T>) -> String {
    match result {
        Err(Error::Bad(why)) if why.contains("went backwards") => why,
        other => panic!("expected the file to be reported as gone backwards, got {other:?}"),
    }
}

#[test]
fn every_event_names_the_one_its_writer_wrote_before() {
    let w = world("chain");
    let scout = w.k.session(w.scout.clone());
    let ada = w.k.session_as("ada").unwrap();
    let first = note(&scout, &w.board, "first");
    let between = note(&ada, &w.board, "someone else, in between");
    let second = note(&scout, &w.board, "second");
    let journal = ada.create_space("journal", Rule::Private, Some(&scout.id())).unwrap();
    let third = note(&scout, &journal, "third, in another space");
    let sub = scout.subscribe(&within(&w.board), None).unwrap();
    assert_eq!(first.prev, None, "a writer's first event names nothing");
    assert_eq!(second.prev, Some(first.id));
    assert_eq!(third.prev, Some(second.id), "one chain per writer, across spaces");
    assert_eq!(sub.prev, Some(third.id), "the kernel's records are links of it too");
    assert!(between.prev.is_some() && between.prev != second.prev);
    assert_eq!(w.k.head(&scout.id()).unwrap(), Some((4, sub.id)));
    // the root event is the first of the person who started the swarm
    let root = all(&ada, &within(KERNEL_SPACE)).remove(0);
    assert_eq!((root.event.id.clone(), root.event.prev.clone()), (w.k.root(), None));
}

#[test]
fn a_file_that_lost_its_last_lines_is_detected() {
    let w = world("truncate");
    let scout = w.k.session(w.scout.clone());
    for body in ["first", "second", "third"] {
        note(&scout, &w.board, body);
    }
    let whole = lines(&w.k, &scout.id());
    write_lines(&w.k, &scout.id(), &whole[..2]);
    // What is left is a perfectly signed, perfectly chained file. Only the node's memory of
    // having seen a third event gives it away.
    let ada = w.k.session_as("ada").unwrap();
    let why = went_backwards(ada.query(&within(&w.board), &Cursor::default(), 10));
    assert!(why.contains(&scout.id()) && why.contains("holds 2 events where this node has seen 3"), "{why}");
    went_backwards(scout.emit(&w.board, "fourth", &[], &[], None, None));
    went_backwards(ada.fetch(&w.k.root()));
    went_backwards(w.k.rebuild());
    assert!(w.k.rejected().unwrap().is_empty(), "no line is invalid: lines are missing");
    assert_eq!(w.k.lost().unwrap().len(), 1);
    assert_eq!(lines(&w.k, &scout.id()).len(), 2, "and nothing was appended to the damaged file");

    // the missing lines come back: nothing to decide
    write_lines(&w.k, &scout.id(), &whole);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first", "second", "third"]);

    // or they are gone for good, and a person accepts the file as it is
    write_lines(&w.k, &scout.id(), &whole[..2]);
    went_backwards(ada.query(&within(&w.board), &Cursor::default(), 10));
    w.k.accept(&scout.id()).unwrap();
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first", "second"]);
    // and the chain goes on from the line that is now the last
    let second: kernel::Line = serde_json::from_str(&whole[1]).unwrap();
    assert_eq!(note(&scout, &w.board, "fourth").prev, Some(second.event.id));
}

#[test]
fn a_file_replaced_by_an_older_copy_is_detected_even_without_the_index() {
    let w = world("rollback");
    let scout = w.scout.clone();
    for body in ["first", "second"] {
        note(&w.k.session(scout.clone()), &w.board, body);
    }
    let file = w.k.store.log_path(&scout.id());
    let older = std::fs::read(&file).unwrap();
    for body in ["third", "fourth"] {
        note(&w.k.session(scout.clone()), &w.board, body);
    }
    let newer = std::fs::read(&file).unwrap();
    let index = w.k.store.index_path();
    drop(w.k);

    // an older copy of the file arrives over the newer one, and the index is gone as well
    std::fs::write(&file, &older).unwrap();
    std::fs::remove_file(&index).unwrap();
    let k = Kernel::open(&w.dir).unwrap();
    let ada = k.session_as("ada").unwrap();
    let why = went_backwards(ada.query(&within(&w.board), &Cursor::default(), 10));
    assert!(why.contains("holds 2 events where this node has seen 4") && why.contains("older copy"), "{why}");
    assert_eq!(k.lost().unwrap().len(), 1);
    // the whole file missing is the same thing, further back
    std::fs::remove_file(&file).unwrap();
    let why = went_backwards(ada.query(&within(&w.board), &Cursor::default(), 10));
    assert!(why.contains("holds 0 events where this node has seen 4"), "{why}");

    // the newer copy comes back, and the node goes on as if nothing happened
    std::fs::write(&file, &newer).unwrap();
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first", "second", "third", "fourth"]);
    assert!(k.lost().unwrap().is_empty());
}

#[test]
fn a_fork_is_detected() {
    let w = world("fork");
    let scout = w.k.session(w.scout.clone());
    let first = note(&scout, &w.board, "first");
    let via = first.via.clone().unwrap();
    let second = note(&scout, &w.board, "second");
    note(&scout, &w.board, "third");
    let ada = w.k.session_as("ada").unwrap();
    let whole = lines(&w.k, &scout.id());
    let text = |body: &str| Body::Text(body.to_string());

    // 1. Inside one file: a second event that names "first" as the one before it, and one
    //    built on that. The branch that was there first stands, the other is refused.
    let branch = forge_after(&w.k, &w.scout, Some(first.id.clone()), &w.board, Some(&via), text("another second"), &[], None, None);
    forge_after(&w.k, &w.scout, Some(branch.id.clone()), &w.board, Some(&via), text("another third"), &[], None, None);
    // and a second "first event": one that names nothing
    forge_after(&w.k, &w.scout, None, &w.board, Some(&via), text("another first"), &[], None, None);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first", "second", "third"]);
    assert_eq!(
        reasons(&w.k),
        vec![
            (3, "fork: a second event after the same one".to_string()),
            (4, "does not follow the previous event".to_string()),
            (5, "fork: a second event after the same one".to_string()),
        ]
    );
    assert!(w.k.lost().unwrap().is_empty(), "nothing the node had seen is gone");

    // 2. A whole other history in place of the file: the same first event, then different
    //    ones, as long as the history this node has seen. Every line of it is valid.
    write_lines(&w.k, &scout.id(), &whole[..1]);
    let mut prev = first.id.clone();
    for body in ["b2", "b3", "b4"] {
        prev = forge_after(&w.k, &w.scout, Some(prev), &w.board, Some(&via), text(body), &[], None, None).id;
    }
    let why = went_backwards(ada.query(&within(&w.board), &Cursor::default(), 10));
    assert!(why.contains("event number 3 is not the one this node has seen") && why.contains("fork"), "{why}");
    assert!(w.k.rejected().unwrap().is_empty());
    assert_ne!(second.id, prev);

    // the history the node knew comes back, and it goes on
    write_lines(&w.k, &scout.id(), &whole);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["first", "second", "third"]);
}

#[test]
fn a_blob_that_no_longer_matches_its_hash_is_an_error() {
    let w = world("tamper-blob");
    let ada = w.k.session_as("ada").unwrap();
    let e = ada.emit(&w.board, vec![1u8, 2, 3], &[], &[], None, None).unwrap();
    let hash = e.body.blob().unwrap().to_string();
    assert_eq!(ada.fetch(&hash).unwrap(), Item::Blob(vec![1, 2, 3]));
    let path = w.k.store.dir.join("blobs").join(&hash[..2]).join(&hash[2..]);
    std::fs::write(path, [1u8, 2, 4]).unwrap();
    assert!(matches!(ada.fetch(&hash), Err(Error::Bad(_))));
}

// ---------------------------------------------------------------- stamps

#[test]
fn a_writer_cannot_forge_origin_or_tainted() {
    let w = world("forge");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let via = note(&scout, &w.board, "through the kernel").via.unwrap();
    let from_ada = note(&ada, &w.board, "from the person");

    // 1. the call has no way to say where an event came from: the kernel decides
    let seen = all(&ada, &within(&w.board));
    assert_eq!((seen[0].origin, seen[0].tainted), (Origin::Internal, false));
    assert_eq!((seen[1].origin, seen[1].tainted), (Origin::Person, false));

    // 2. writing around the kernel with a stamp the writer signed itself: not this node's, so outside
    let own = forge(&w.k, &w.scout, &w.board, Some(&via), "self-stamped", &[], None, None);
    let mut all_lines = lines(&w.k, &scout.id());
    let last = all_lines.pop().unwrap();
    let self_stamp = Stamp::sign(&w.scout, &own.id, Origin::Person, false);
    all_lines.push(last.replace("}}", &format!("}},\"stamp\":{}}}", serde_json::to_string(&self_stamp).unwrap())));
    write_lines(&w.k, &scout.id(), &all_lines);

    // 3. no stamp at all: outside
    forge(&w.k, &w.scout, &w.board, Some(&via), "unstamped", &[], None, None);

    // 4. the node's real stamp for the person's event, pasted onto the writer's own: rejected
    let ada_line = lines(&w.k, &ada.id()).pop().unwrap();
    let real: kernel::Line = serde_json::from_str(&ada_line).unwrap();
    assert_eq!(real.event.id, from_ada.id);
    forge(&w.k, &w.scout, &w.board, Some(&via), "borrowed stamp", &[], None, real.stamp);

    // 5. stamp fields slipped in among the writer's own fields: not an event line
    let good = forge(&w.k, &w.scout, &w.board, Some(&via), "extra fields", &[], None, None);
    let mut all_lines = lines(&w.k, &scout.id());
    let last = all_lines.pop().unwrap();
    all_lines.push(last.replacen("{\"event\":{", "{\"event\":{\"origin\":\"person\",\"tainted\":false,", 1));
    write_lines(&w.k, &scout.id(), &all_lines);

    w.k.rebuild().unwrap();
    let seen = all(&ada, &within(&w.board));
    // (the forged lines carry whatever clock the forger chose, so their place in the order is not the point)
    let mut by_body: Vec<(String, Origin, bool)> = bodies(&seen).into_iter().zip(&seen).map(|(b, f)| (b, f.origin, f.tainted)).collect();
    by_body.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        by_body,
        vec![
            ("from the person".to_string(), Origin::Person, false),
            ("self-stamped".to_string(), Origin::Outside, true),
            ("through the kernel".to_string(), Origin::Internal, false),
            ("unstamped".to_string(), Origin::Outside, true),
        ]
    );
    let why: Vec<String> = reasons(&w.k).into_iter().map(|(_, why)| why).collect();
    assert_eq!(why, ["stamp signature", "not an event line"]);
    assert!(!seen.iter().any(|f| f.event.id == good.id));
    // and no query for person-written events returns anything the writer wrote
    let persons = all(&ada, &Filter { origin: Some(Origin::Person), by: vec![scout.id()], ..Filter::default() });
    assert!(persons.is_empty());
}

#[test]
fn a_stamp_from_another_node_counts_as_outside() {
    let w = world("foreign-node");
    let scout = w.k.session(w.scout.clone());
    note(&scout, &w.board, "stamped here");
    let before = all(&scout, &within(&w.board));
    assert_eq!(before[0].origin, Origin::Internal);
    drop(scout);
    let state = w.k.store.state.clone();
    drop(w.k);
    // the same files read by a node with another key: nothing it did not stamp is trusted
    std::fs::remove_file(state.join("node.key")).unwrap();
    let k = Kernel::open(&w.dir).unwrap();
    let ada = k.session_as("ada").unwrap();
    let after = all(&ada, &within(&w.board));
    assert_eq!((after[0].origin, after[0].tainted), (Origin::Outside, true));
    assert!(k.rejected().unwrap().is_empty(), "a foreign stamp is not an error, it is just not believed");
}

#[test]
fn reading_outside_content_taints_what_an_agent_writes_next() {
    let w = world("taint");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let via = note(&scout, &w.board, "clean").via.unwrap();
    assert!(!scout.tainted());

    forge(&w.k, &w.scout, &w.board, Some(&via), "came in around the kernel", &[], None, None);
    w.k.rebuild().unwrap();

    // a fresh session that has read nothing writes clean events
    let fresh = w.k.session(w.scout.clone());
    note(&fresh, &w.board, "written before reading");
    assert!(!fresh.tainted());
    // once it reads the outside event, what it writes is tainted
    all(&fresh, &within(&w.board));
    assert!(fresh.tainted());
    let after = note(&fresh, &w.board, "written after reading");
    // a person reads the same and is still a person
    all(&ada, &within(&w.board));
    let persons = note(&ada, &w.board, "the person, after reading");

    let seen = all(&ada, &within(&w.board));
    let stamp = |id: &str| seen.iter().find(|f| f.event.id == id).map(|f| (f.origin, f.tainted)).unwrap();
    assert_eq!(stamp(&after.id), (Origin::Internal, true));
    assert_eq!(stamp(&persons.id), (Origin::Person, false));
    let tainted = all(&ada, &Filter { tainted: Some(true), ..within(&w.board) });
    assert_eq!(bodies(&tainted), ["came in around the kernel", "written after reading"]);
}

// ---------------------------------------------------------------- the refusals of each call

#[test]
fn emit_is_refused_without_a_write_grant() {
    let w = world("refuse-emit");
    let ada = w.k.session_as("ada").unwrap();
    let stranger = w.k.session(Identity::generate());
    let reader = Identity::generate();
    ada.grant(&reader.id(), What::Read, Some(&w.board), true).unwrap();
    let reader = w.k.session(reader);

    assert_eq!(refused(stranger.emit(&w.board, "x", &[], &[], None, None)), Refusal::NoWriteGrant);
    assert_eq!(refused(reader.emit(&w.board, "x", &[], &[], None, None)), Refusal::NoWriteGrant, "a read grant does not write");
    assert_eq!(refused(ada.emit(&"0".repeat(64), "x", &[], &[], None, None)), Refusal::NoWriteGrant, "no such space");
    assert_eq!(refused(ada.emit(KERNEL_SPACE, "{\"op\":\"root\"}", &[], &[], None, None)), Refusal::NoWriteGrant, "nobody emits into the kernel's space");
    // a verdict needs an assigned verifier, and nothing can assign one yet
    assert_eq!(refused(ada.emit(&w.board, "x", &[], &[], None, Some(Verdict::Holds))), Refusal::NoVerifier);
    // nothing was written by any of these
    assert!(all(&ada, &within(&w.board)).is_empty());
    assert!(!w.k.store.log_path(&stranger.id()).exists());

    // with the grant, the same call is accepted and names the grant it used
    let scout = w.k.session(w.scout.clone());
    let e = scout.emit(&w.board, "x", &[], &strings(&["a", "b"]), Some(-3), None).unwrap();
    let grants = all(&ada, &within(KERNEL_SPACE));
    assert!(grants.iter().any(|g| Some(&g.event.id) == e.via.as_ref()));
}

#[test]
fn a_private_space_has_one_writer() {
    let w = world("refuse-private");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let journal = ada.create_space("journal", Rule::Private, Some(&scout.id())).unwrap();

    note(&scout, &journal, "mine");
    assert_eq!(refused(ada.emit(&journal, "x", &[], &[], None, None)), Refusal::NotOwner, "not even the root holder");
    let other = Identity::generate();
    assert_eq!(refused(ada.grant(&other.id(), What::Write, Some(&journal), false)), Refusal::NotOwner);
    // reading it is a grant like any other
    ada.grant(&other.id(), What::Read, Some(&journal), false).unwrap();
    assert_eq!(bodies(&all(&w.k.session(other), &within(&journal))), ["mine"]);
    // only a root holder creates spaces
    assert_eq!(refused(scout.create_space("mine too", Rule::Open, None)), Refusal::NoWriteGrant);
}

#[test]
fn query_is_refused_without_a_read_grant() {
    let w = world("refuse-query");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    note(&ada, &vault, "secret");
    note(&ada, &w.board, "public");
    let writer_only = Identity::generate();
    ada.grant(&writer_only.id(), What::Write, Some(&vault), false).unwrap();
    let writer_only = w.k.session(writer_only);

    let none = Cursor::default();
    assert_eq!(refused(scout.query(&within(&vault), &none, 10)), Refusal::NoReadGrant);
    assert_eq!(refused(writer_only.query(&within(&vault), &none, 10)), Refusal::NoReadGrant, "a write grant does not read");
    assert_eq!(refused(scout.query(&within(KERNEL_SPACE), &none, 10)), Refusal::NoReadGrant);
    assert_eq!(refused(scout.query(&within(&"0".repeat(64)), &none, 10)), Refusal::NoReadGrant, "no such space");
    let both = Filter { spaces: vec![w.board.clone(), vault.clone()], ..Filter::default() };
    assert_eq!(refused(scout.query(&both, &none, 10)), Refusal::NoReadGrant, "one unreadable space refuses the whole query");

    // a filter that names no space is never refused: it covers what the caller can read, no more
    assert_eq!(bodies(&all(&scout, &Filter::default())), ["public"]);
    assert!(all(&writer_only, &Filter::default()).is_empty());
    assert!(all(&ada, &Filter::default()).len() > 2, "the root holder reads everything, the kernel's space included");
}

#[test]
fn fetch_is_refused_unless_a_readable_space_refers_to_the_item() {
    let w = world("refuse-fetch");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();

    let hidden = ada.emit(&vault, "x".repeat(5000), &[], &[], None, None).unwrap();
    let blob = hidden.body.blob().expect("a long body is kept as a blob").to_string();

    assert_eq!(refused(scout.fetch(&blob)), Refusal::NotReferred, "only an unreadable space refers to it");
    assert_eq!(refused(scout.fetch(&hidden.id)), Refusal::NotReferred, "an event in an unreadable space");
    assert_eq!(refused(scout.fetch(&"0".repeat(64))), Refusal::NotReferred, "unknown");
    assert_eq!(refused(scout.fetch("not a hash")), Refusal::NotReferred);
    assert_eq!(refused(ada.fetch(&"0".repeat(64))), Refusal::NotReferred, "unknown to the root holder too");
    assert_eq!(ada.fetch(&blob).unwrap(), Item::Blob("x".repeat(5000).into_bytes()));

    // someone who can fetch it refers to it from a space the caller reads: now it is served
    let shown = ada.emit(&w.board, "see attached", std::slice::from_ref(&blob), &[], None, None).unwrap();
    assert_eq!(scout.fetch(&blob).unwrap(), Item::Blob("x".repeat(5000).into_bytes()));
    match scout.fetch(&shown.id).unwrap() {
        Item::Event(found) => assert_eq!(found.event, shown),
        other => panic!("expected the event, got {other:?}"),
    }
    assert_eq!(refused(scout.fetch(&hidden.id)), Refusal::NotReferred, "still nothing readable refers to the event itself");
}

#[test]
fn emit_is_refused_when_a_ref_names_something_the_writer_could_not_fetch() {
    let w = world("refuse-refs");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let hidden = ada.emit(&vault, vec![42u8; 10], &[], &[], None, None).unwrap();
    let blob = hidden.body.blob().unwrap().to_string();
    let seen = note(&ada, &w.board, "something the scout can read");
    let own = note(&scout, &w.board, "the scout's own");
    let before = lines(&w.k, &scout.id()).len();
    let emit = |who: &Session, refs: &[String]| who.emit(&w.board, "refers", refs, &[], None, None);

    assert_eq!(refused(emit(&scout, &["9".repeat(64)])), Refusal::RefNotFetchable, "a hash nobody has seen");
    assert_eq!(refused(emit(&scout, &strings(&["not a hash"]))), Refusal::RefNotFetchable);
    assert_eq!(refused(emit(&scout, std::slice::from_ref(&hidden.id))), Refusal::RefNotFetchable, "an event in a space it cannot read");
    assert_eq!(refused(emit(&scout, std::slice::from_ref(&blob))), Refusal::RefNotFetchable, "a blob only that space refers to");
    assert_eq!(refused(emit(&scout, &[seen.id.clone(), blob.clone()])), Refusal::RefNotFetchable, "one bad ref refuses the event");
    let grant = own.via.clone().unwrap();
    assert_eq!(refused(emit(&scout, std::slice::from_ref(&grant))), Refusal::RefNotFetchable, "its own grant: a record in the kernel's space");
    assert_eq!(refused(emit(&ada, &["9".repeat(64)])), Refusal::RefNotFetchable, "unknown to the root holder too");
    // a writer that cannot read a space cannot refer to what is in it, its own events included
    let writer_only = Identity::generate();
    ada.grant(&writer_only.id(), What::Write, Some(&w.board), false).unwrap();
    let writer_only = w.k.session(writer_only);
    let blind = note(&writer_only, &w.board, "written without reading");
    assert_eq!(refused(emit(&writer_only, std::slice::from_ref(&blind.id))), Refusal::RefNotFetchable);
    // none of the refused calls wrote anything
    assert_eq!(lines(&w.k, &scout.id()).len(), before);

    // what it can fetch, it can refer to: events it reads, and its grant is used without being a ref
    emit(&scout, &[seen.id.clone(), own.id.clone()]).unwrap();
    // the root holder can fetch the hidden items, so it can publish them, and then others can build on them
    emit(&ada, &[hidden.id.clone(), blob.clone()]).unwrap();
    emit(&scout, &[hidden.id.clone(), blob]).unwrap();
}

/// The gap the first version of this crate pinned with a test, now closed. Then: anyone who knew
/// a hash and could write to a space it read could refer to the item and fetch it.
#[test]
fn knowing_a_hash_is_not_enough_to_fetch() {
    let w = world("fetch-gap");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let hidden = ada.emit(&vault, vec![42u8; 10], &[], &[], None, None).unwrap();
    let blob = hidden.body.blob().unwrap().to_string();
    let via = note(&scout, &w.board, "allowed").via.unwrap();

    // through the kernel: the reference itself is refused
    assert_eq!(refused(scout.emit(&w.board, "mine now", std::slice::from_ref(&blob), &[], None, None)), Refusal::RefNotFetchable);
    assert_eq!(refused(scout.fetch(&blob)), Refusal::NotReferred);

    // around the kernel: the writer puts the hash in `refs` of one line and as the body of
    // another. Both are valid events of a space it reads, and neither opens anything, because
    // this node's kernel did not check them.
    let by_ref = forge(&w.k, &w.scout, &w.board, Some(&via), "refers to it", &[blob.clone(), hidden.id.clone()], None, None);
    let head = Some(by_ref.id.clone());
    let as_body = forge_after(&w.k, &w.scout, head, &w.board, Some(&via), Body::Blob(kernel::event::BlobRef { blob: blob.clone() }), &[], None, None);
    let seen: Vec<String> = all(&scout, &within(&w.board)).into_iter().map(|f| f.event.id).collect();
    assert!(seen.contains(&by_ref.id) && seen.contains(&as_body.id), "the forged lines are in the log");
    assert!(w.k.rejected().unwrap().is_empty());
    assert_eq!(refused(scout.fetch(&blob)), Refusal::NotReferred);
    assert_eq!(refused(scout.fetch(&hidden.id)), Refusal::NotReferred);
    // and they cannot be built on to get there either
    let again = w.k.session(w.scout.clone());
    assert_eq!(refused(again.emit(&w.board, "once more", std::slice::from_ref(&blob), &[], None, None)), Refusal::RefNotFetchable);
    // the forged events themselves are events of the board like any other
    assert!(matches!(scout.fetch(&by_ref.id), Ok(Item::Event(_))));
}

#[test]
fn subscribe_is_refused_when_the_filter_names_an_unreadable_space() {
    let w = world("refuse-subscribe");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();

    assert_eq!(refused(scout.subscribe(&within(&vault), None)), Refusal::NoReadGrant);
    let both = Filter { spaces: vec![w.board.clone(), vault], ..Filter::default() };
    assert_eq!(refused(scout.subscribe(&both, Some(1000))), Refusal::NoReadGrant);

    // an allowed subscription is recorded as an event in the kernel's space, and wakes nothing
    let filter = Filter { tags: strings(&["mention"]), ..within(&w.board) };
    let sub = scout.subscribe(&filter, Some(60_000)).unwrap();
    assert_eq!(sub.space, KERNEL_SPACE);
    assert_eq!(sub.body, Body::Text(format!("{{\"op\":\"subscribe\",\"filter\":{{\"in\":[\"{}\"],\"tags\":[\"mention\"]}},\"timer\":60000}}", w.board)));
    // the record names in refs the read grant it rests on and the space, so no clock decides it
    assert_eq!((sub.refs.len(), sub.refs.last()), (2, Some(&w.board)));
    let summary = w.k.summary().unwrap();
    assert!(summary.contains(&("subscriptions".to_string(), "1".to_string())));
    scout.subscribe(&Filter::default(), None).unwrap();
}

#[test]
fn grant_is_refused_unless_held_with_the_right_to_pass_it_on() {
    let w = world("refuse-grant");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let (friend, third) = (Identity::generate(), Identity::generate());

    // the scout holds read and write on the board, without the right to pass them on
    assert_eq!(refused(scout.grant(&friend.id(), What::Read, Some(&w.board), false)), Refusal::NotPassable);
    assert_eq!(refused(scout.grant(&friend.id(), What::Root, None, false)), Refusal::NotPassable, "it holds no root grant at all");

    // read with the right to pass on: it can pass read, equal or narrowed, and nothing wider
    ada.grant(&friend.id(), What::Read, Some(&w.board), true).unwrap();
    let friend = w.k.session(friend);
    assert_eq!(refused(friend.grant(&third.id(), What::Write, Some(&w.board), false)), Refusal::NotPassable, "wider than what it holds");
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    assert_eq!(refused(friend.grant(&third.id(), What::Read, Some(&vault), false)), Refusal::NotPassable, "another space");
    let passed = friend.grant(&third.id(), What::Read, Some(&w.board), false).unwrap();
    assert!(passed.via.is_some());
    let third = w.k.session(third);
    note(&ada, &w.board, "hello");
    assert_eq!(bodies(&all(&third, &within(&w.board))), ["hello"]);
    // and the one who received it without that right cannot pass it further
    assert_eq!(refused(third.grant(&scout.id(), What::Read, Some(&w.board), false)), Refusal::NotPassable);
}

#[test]
fn an_event_written_around_the_kernel_is_held_to_the_same_rules() {
    let w = world("refuse-files");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let board_grant = note(&scout, &w.board, "allowed").via.unwrap();
    let root = w.k.root();
    let stranger = Identity::generate();

    forge(&w.k, &w.scout, &vault, Some(&board_grant), "a grant for another space", &[], None, None);
    forge(&w.k, &w.scout, &vault, Some(&root), "someone else's grant", &[], None, None);
    forge(&w.k, &w.scout, &w.board, None, "no grant", &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&board_grant), &format!("{{\"op\":\"grant\",\"to\":\"{}\",\"what\":\"root\",\"pass\":true}}", scout.id()), &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, "{\"op\":\"root\",\"format\":2}", &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&board_grant), "{\"op\":\"space\",\"name\":\"mine\",\"rule\":\"open\"}", &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &format!("{{\"op\":\"subscribe\",\"filter\":{{\"in\":[\"{vault}\"]}}}}"), &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, "{\"op\":\"grant\",\"surprise\":1}", &[], None, None);
    forge(&w.k, &stranger, &w.board, Some(&root), "a stranger", &[], None, None);

    w.k.rebuild().unwrap();
    let rejected = w.k.rejected().unwrap();
    let of = |who: &str| -> Vec<String> { rejected.iter().filter(|r| r.0 == who).map(|r| r.2.clone()).collect() };
    assert_eq!(
        of(&scout.id()),
        [
            "not allowed: no write grant on the space",
            "not allowed: no write grant on the space",
            "not allowed: no write grant on the space",
            "not allowed: the caller does not hold it with the right to pass it on",
            "not allowed: not a kernel record: not the root of this swarm",
            "not allowed: no write grant on the space",
            "not allowed: no read grant on the space",
            "not allowed: not a kernel record: the body is not a known record",
        ]
    );
    assert_eq!(of(&stranger.id()), ["not allowed: no write grant on the space"]);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["allowed"]);
    assert!(all(&ada, &within(&vault)).is_empty());
    assert!(!w.k.session(w.scout.clone()).query(&Filter::default(), &Cursor::default(), 10).unwrap().0.iter().any(|f| f.event.space == vault));
}

// ---------------------------------------------------------------- cursors and filters

#[test]
fn a_cursor_pages_through_results_without_gaps_or_repeats() {
    let w = world("cursor");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    for i in 0..7 {
        let who = if i % 2 == 0 { &ada } else { &scout };
        who.emit(&w.board, format!("n{i}"), &[], &strings(&[if i < 4 { "early" } else { "late" }]), None, None).unwrap();
    }
    let filter = within(&w.board);
    let mut cursor = Cursor::default();
    let mut pages = Vec::new();
    loop {
        let (found, next) = scout.query(&filter, &cursor, 3).unwrap();
        cursor = next.to_string().parse().unwrap(); // a cursor survives being written down
        if found.is_empty() {
            break;
        }
        pages.push(bodies(&found));
    }
    assert_eq!(pages, [vec!["n0", "n1", "n2"], vec!["n3", "n4", "n5"], vec!["n6"]]);
    // nothing new: the same cursor comes back, and the call does not wait
    let (found, again) = scout.query(&filter, &cursor, 3).unwrap();
    assert!(found.is_empty());
    assert_eq!(again, cursor);
    // something new: only that
    note(&ada, &w.board, "n7");
    assert_eq!(bodies(&scout.query(&filter, &cursor, 3).unwrap().0), ["n7"]);

    // filters over the envelope
    let late = Filter { tags: strings(&["late"]), by: vec![ada.id()], ..within(&w.board) };
    assert_eq!(bodies(&all(&scout, &late)), ["n4", "n6"]);
    assert_eq!(scout.query(&filter, &Cursor::default(), 0).unwrap().0.len(), 0);
}

#[test]
fn a_cursor_does_not_skip_events_that_arrive_late_with_an_earlier_clock() {
    let w = world("cursor-late");
    let ada = w.k.session_as("ada").unwrap();
    let late = Identity::generate();
    let grant = ada.grant(&late.id(), What::Write, Some(&w.board), false).unwrap();
    note(&ada, &w.board, "a1");
    note(&ada, &w.board, "a2");
    let (found, cursor) = ada.query(&within(&w.board), &Cursor::default(), 10).unwrap();
    assert_eq!(bodies(&found), ["a1", "a2"]);

    // a writer whose clock was far behind, and whose file only reaches this node now
    forge(&w.k, &late, &w.board, Some(&grant.id), "written long ago", &[], Some(kernel::At(5, 0)), None);
    let (found, cursor) = ada.query(&within(&w.board), &cursor, 10).unwrap();
    assert_eq!(bodies(&found), ["written long ago"], "behind the old cursor in merged order, and still delivered");
    assert!(ada.query(&within(&w.board), &cursor, 10).unwrap().0.is_empty());
    // from the beginning, the merged order puts it after the grant it uses and before the rest
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["written long ago", "a1", "a2"]);
}

#[test]
fn refs_answer_which_events_refer_to_this_one() {
    let w = world("refs");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let question = note(&ada, &w.board, "question");
    let other = note(&ada, &w.board, "another");
    scout.emit(&w.board, "answer", std::slice::from_ref(&question.id), &[], None, None).unwrap();
    scout.emit(&w.board, "both", &[other.id.clone(), question.id.clone()], &[], None, None).unwrap();
    scout.emit(&w.board, "neither", &[], &[], None, None).unwrap();
    let to = |id: &str| Filter { refs: Some(id.to_string()), ..Filter::default() };
    assert_eq!(bodies(&all(&scout, &to(&question.id))), ["answer", "both"]);
    assert_eq!(bodies(&all(&scout, &to(&other.id))), ["both"]);
    // a reference to something this node has never seen is refused: see the refusals above
    assert_eq!(refused(scout.emit(&w.board, "dangling", &["9".repeat(64)], &[], None, None)), Refusal::RefNotFetchable);
    assert!(all(&scout, &to(&"9".repeat(64))).is_empty());
}

// ---------------------------------------------------------------- the index is a cache

fn busy_world(name: &str) -> World {
    let w = world(name);
    {
        let ada = w.k.session_as("ada").unwrap();
        let scout = w.k.session(w.scout.clone());
        let journal = ada.create_space("journal", Rule::Private, Some(&scout.id())).unwrap();
        let first = note(&ada, &w.board, "plan");
        let via = scout.emit(&w.board, "reply", std::slice::from_ref(&first.id), &strings(&["reply", "short"]), Some(4), None).unwrap().via.unwrap();
        scout.emit(&journal, Content::Bytes(vec![0, 159, 146, 150]), std::slice::from_ref(&first.id), &strings(&["raw"]), None, None).unwrap();
        scout.emit(&w.board, "y".repeat(6000), &[], &strings(&["long"]), None, None).unwrap();
        scout.subscribe(&within(&w.board), Some(5)).unwrap();
        let friend = Identity::generate();
        ada.grant(&friend.id(), What::Read, Some(&w.board), true).unwrap();
        // lines the index must also treat the same way twice: outside, unauthorised, broken
        forge(&w.k, &w.scout, &w.board, Some(&via), "around the kernel", std::slice::from_ref(&first.id), None, None);
        forge(&w.k, &w.scout, &journal, Some(&w.k.root()), "not allowed", &[], None, None);
        w.k.store.append(&scout.id(), &["{\"half\":".to_string()]).unwrap();
        note(&ada, &w.board, "after the damage");
        note(&w.k.session(w.scout.clone()), &w.board, "and the scout again");
    }
    w
}

fn answers(k: &Kernel, w: &World) -> Vec<String> {
    let ada = k.session_as("ada").unwrap();
    let scout = k.session(w.scout.clone());
    let mut out = Vec::new();
    let filters = [
        Filter::default(),
        within(&w.board),
        within(KERNEL_SPACE),
        Filter { tags: strings(&["reply"]), ..Filter::default() },
        Filter { origin: Some(Origin::Outside), ..Filter::default() },
        Filter { tainted: Some(false), by: vec![scout.id()], ..Filter::default() },
    ];
    for (i, filter) in filters.iter().enumerate() {
        for who in [&ada, &scout] {
            match who.query(filter, &Cursor::default(), 4) {
                Ok((found, cursor)) => {
                    let (more, end) = who.query(filter, &cursor, 100).unwrap();
                    out.push(format!("{i} {} {cursor} {end}", serde_json::to_string(&(found, more)).unwrap()));
                }
                Err(e) => out.push(format!("{i} {e}")),
            }
        }
    }
    out
}

#[test]
fn deleting_the_index_and_rebuilding_gives_identical_results() {
    let w = busy_world("rebuild");
    let (dump, replies) = (w.k.dump().unwrap(), answers(&w.k, &w));
    assert!(replies.iter().any(|r| r.contains("around the kernel")));
    assert_eq!(w.k.rejected().unwrap().len(), 2, "the broken line and the unauthorised one");

    // rebuilt in place
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump);
    assert_eq!(answers(&w.k, &w), replies);

    // deleted, and built again by a kernel that finds no index at all
    let World { dir, k, board, scout } = w;
    let index = k.store.index_path();
    drop(k);
    std::fs::remove_file(index).unwrap();
    let k = Kernel::open(&dir).unwrap();
    let w = World { dir, k, board, scout };
    assert_eq!(w.k.dump().unwrap(), dump);
    assert_eq!(answers(&w.k, &w), replies);

    // and writing continues from the rebuilt index exactly as it would have
    note(&w.k.session(w.scout.clone()), &w.board, "after the rebuild");
    let dump = w.k.dump().unwrap();
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump);
}

#[test]
fn an_index_from_other_files_is_not_trusted() {
    // the index of one swarm placed beside the files of another is noticed and rebuilt
    let a = busy_world("swap-a");
    let b = world("swap-b");
    let expected = b.k.dump().unwrap();
    let (from, to) = (a.k.store.index_path(), b.k.store.index_path());
    drop(a.k);
    drop(b.k);
    std::fs::copy(from, to).unwrap();
    assert_eq!(Kernel::open(&b.dir).unwrap().dump().unwrap(), expected);
}

#[test]
fn a_swarm_reopens_where_it_left_off() {
    let w = world("reopen");
    note(&w.k.session(w.scout.clone()), &w.board, "before");
    let (dir, root) = (w.dir.clone(), w.k.root());
    drop(w.k);
    let k = Kernel::open(&dir.join("some/folder/below")).unwrap(); // found from any folder below
    assert_eq!(k.root(), root);
    assert_eq!(k.space_id("board").unwrap(), w.board);
    let scout = k.session(w.scout.clone());
    note(&scout, &w.board, "after");
    assert_eq!(bodies(&all(&scout, &within(&w.board))), ["before", "after"]);
    assert!(Kernel::init(&dir, "ada").is_err(), "a folder holds one swarm");
}
