//! Companion state-model tests for the log-core index & writer-file lifecycle
//! (`ekip/models/log_core_index.qnt`, `invCore`).
//!
//! Covers the invariants that hold on the real kernel: single-writer scope of `accept`,
//! persistence of `heads` across index deletion, `unknown` kernel records halting even
//! after `accept` and index deletion, and rollback of `heads` on failing `tx()` vs commit
//! on `inspect()`.

mod common;

use common::*;
use kernel::{Cursor, Error, Identity, Kernel, Rule, Session, What, KERNEL_SPACE};

fn say(s: &Session, space: &str, body: &str) {
    s.emit(space, body, &[], &[], None, None).unwrap();
}

fn assert_went_backwards<T: std::fmt::Debug>(r: kernel::Result<T>) {
    match r {
        Err(Error::Bad(why)) if why.contains("went backwards") => {}
        other => panic!("expected went backwards error, got {other:?}"),
    }
}

fn assert_not_understood<T: std::fmt::Debug>(r: kernel::Result<T>) {
    match r {
        Err(Error::Bad(why)) if why.contains("does not understand") => {}
        other => panic!("expected unknown-record error, got {other:?}"),
    }
}

#[test]
fn accepting_one_lost_writer_leaves_other_lost_and_second_loss_is_caught() {
    let dir = folder("log-core-sm-accept");
    let k = Kernel::init(&dir, "ada").unwrap();
    let (w1, w2) = (Identity::generate(), Identity::generate());
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    for who in [&w1, &w2] {
        ada.grant(&who.id(), What::Write, Some(&board), false).unwrap();
        ada.grant(&who.id(), What::Read, Some(&board), false).unwrap();
    }
    let (s1, s2) = (k.session(w1.clone()), k.session(w2.clone()));
    for b in ["a", "b", "c"] {
        say(&s1, &board, b);
    }
    say(&s2, &board, "o1");
    let w1_whole = lines(&k, &w1.id());
    let w2_whole = lines(&k, &w2.id());

    // Whole -> Lost for both writers.
    write_lines(&k, &w1.id(), &w1_whole[..2]);
    write_lines(&k, &w2.id(), &[]);
    assert_went_backwards(ada.query(&within(&board), &Cursor::default(), 10));
    assert_eq!(k.lost().unwrap().len(), 2);

    // Accepting w1 forgets only w1's head; w2 remains lost and still halts calls.
    assert_went_backwards(k.accept(&w1.id()));
    let lost = k.lost().unwrap();
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].0, w2.id());

    // Restoring w2 returns the node to Healthy with no accept needed for w2.
    write_lines(&k, &w2.id(), &w2_whole);
    assert_eq!(bodies(&all(&ada, &within(&board))), ["a", "b", "o1"]);
    assert!(k.lost().unwrap().is_empty());

    // Second loss against w1's new accepted head (2 events) is still caught.
    write_lines(&k, &w1.id(), &w1_whole[..1]);
    assert_went_backwards(ada.query(&within(&board), &Cursor::default(), 10));
    assert!(k.lost().unwrap()[0].1.contains("holds 1 events where this node has seen 2"));
}

#[test]
fn unknown_kernel_record_halts_even_after_accept_and_index_deletion() {
    let dir = folder("log-core-sm-unknown");
    let k = Kernel::init(&dir, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let w1 = Identity::generate();
    let grant = ada.grant(&w1.id(), What::Write, Some(&board), false).unwrap();
    ada.grant(&w1.id(), What::Read, Some(&board), false).unwrap();
    let s1 = k.session(w1.clone());
    say(&s1, &board, "before-unknown");
    let clean_lines = lines(&k, &w1.id());

    // Append an unknown kernel record resting on w1's valid write grant.
    forge(&k, &w1, KERNEL_SPACE, Some(&grant.id), "{\"op\":\"future_op\",\"x\":1}", &[], None, None);

    // Normal call fails and rolls back (heads not yet advanced past clean_lines).
    assert_not_understood(ada.query(&within(&board), &Cursor::default(), 10));

    // Diagnostic inspect commits the unknown entry and advances heads.
    assert_eq!(k.not_understood().unwrap(), vec![(w1.id(), 1)]);
    assert_eq!(k.head(&w1.id()).unwrap().map(|(n, _)| n), Some(2));

    // accept(w1) cannot clear HaltedUnknown while the unknown record remains on disk.
    assert_not_understood(k.accept(&w1.id()));
    assert_not_understood(ada.query(&within(&board), &Cursor::default(), 10));

    // Deleting index.sqlite does not clear HaltedUnknown either.
    let index = k.store.index_path();
    drop(s1);
    drop(ada);
    drop(k);
    std::fs::remove_file(&index).unwrap();
    let k = Kernel::open(&dir).unwrap();
    let ada = k.session_as("ada").unwrap();
    assert_not_understood(ada.query(&within(&board), &Cursor::default(), 10));
    assert_eq!(k.not_understood().unwrap(), vec![(w1.id(), 1)]);

    // Removing the unknown record after inspect() committed heads triggers Lost (cannot
    // silently erase an unknown record without an explicit accept).
    write_lines(&k, &w1.id(), &clean_lines);
    assert_went_backwards(ada.query(&within(&board), &Cursor::default(), 10));
    k.accept(&w1.id()).unwrap();
    assert_eq!(bodies(&all(&ada, &within(&board))), ["before-unknown"]);
}

#[test]
fn deleting_index_preserves_heads_and_accepting_fork_catches_old_history() {
    let dir = folder("log-core-sm-fork");
    let k = Kernel::init(&dir, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let w1 = Identity::generate();
    let grant = ada.grant(&w1.id(), What::Write, Some(&board), false).unwrap();
    ada.grant(&w1.id(), What::Read, Some(&board), false).unwrap();
    let s1 = k.session(w1.clone());
    let first = s1.emit(&board, "first", &[], &[], None, None).unwrap();
    say(&s1, &board, "orig-2");
    let orig_lines = lines(&k, &w1.id());

    // Replace with a same-length fork and delete index.sqlite before reopening.
    write_lines(&k, &w1.id(), &orig_lines[..1]);
    forge_after(&k, &w1, Some(first.id.clone()), &board, Some(&grant.id), kernel::Body::Text("fork-2".into()), &[], None, None);
    let index = k.store.index_path();
    drop(s1);
    drop(ada);
    drop(k);
    std::fs::remove_file(&index).unwrap();

    let k = Kernel::open(&dir).unwrap();
    let ada = k.session_as("ada").unwrap();
    assert_went_backwards(ada.query(&within(&board), &Cursor::default(), 10));
    assert!(k.lost().unwrap()[0].1.contains("fork"));

    // Accept the fork: now putting the original history back is caught as a fork too.
    k.accept(&w1.id()).unwrap();
    assert_eq!(bodies(&all(&ada, &within(&board))), ["first", "fork-2"]);

    write_lines(&k, &w1.id(), &orig_lines);
    assert_went_backwards(ada.query(&within(&board), &Cursor::default(), 10));
    assert!(k.lost().unwrap()[0].1.contains("fork"));
}
