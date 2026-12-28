//! One group of tests per item of the outside review of commit 455fa68. The first test of each
//! group was written before its fix and failed against that commit.

mod common;

use common::*;
use kernel::event::{blob_id, event_id, Draft, CLOCK_AHEAD_MS, MAX_SAFE};
use kernel::kernel::wall_clock;
use kernel::store::{self, Store};
use kernel::{At, Body, Content, Cursor, Error, Event, Filter, Identity, Item, Kernel, Line, Op, Origin, Refusal, Rule, Session, Setup, What, KERNEL_SPACE};

struct World {
    dir: std::path::PathBuf,
    k: Kernel,
    board: String,
    scout: Identity,
    /// the scout's grants on the board
    may_write: String,
    may_read: String,
}

fn world(name: &str) -> World {
    let dir = folder(name);
    let k = Kernel::init(&dir, "ada").unwrap();
    let scout = Identity::generate();
    let (board, may_write, may_read) = {
        let ada = k.session_as("ada").unwrap();
        let board = ada.create_space("board", Rule::Open, None).unwrap();
        let write = ada.grant(&scout.id(), What::Write, Some(&board), false).unwrap().id;
        let read = ada.grant(&scout.id(), What::Read, Some(&board), false).unwrap().id;
        (board, write, read)
    };
    World { dir, k, board, scout, may_write, may_read }
}

fn note(s: &Session, space: &str, body: &str) -> Event {
    s.emit(space, body, &[], &[], None, None).unwrap()
}

fn refused<T: std::fmt::Debug>(result: kernel::Result<T>) -> Refusal {
    match result {
        Err(Error::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn reasons(k: &Kernel) -> Vec<String> {
    k.rejected().unwrap().into_iter().map(|r| r.2).collect()
}

// 1 ---------------------------------------------------------------- the clock

#[test]
fn item_1_a_clock_at_the_end_of_its_range_does_not_stop_the_node() {
    let w = world("review-clock");
    let scout = w.k.session(w.scout.clone());
    note(&scout, &w.board, "before");
    // a writer nobody gave a grant to: its line is signed, so pass 1 keeps it, and pass 2 rejects it
    let stranger = Identity::generate();
    forge(&w.k, &stranger, &w.board, None, "from the end of time", &[], Some(At(MAX_SAFE, u32::MAX)), None);

    let after = note(&scout, &w.board, "after");
    let again = note(&scout, &w.board, "and again");
    assert!(after.at.0 <= wall_clock() + CLOCK_AHEAD_MS, "the node's clock was dragged to {:?}", after.at);
    assert!(again.at > after.at);
    w.k.rebuild().expect("the node reads back what it wrote");
    assert_eq!(bodies(&all(&scout, &within(&w.board))), ["before", "after", "and again"]);
    assert_eq!(reasons(&w.k), ["not allowed: no write grant on the space"], "the far event is rejected for what it is, not for its clock");
}

#[test]
fn item_1_a_valid_event_far_in_the_future_is_kept_and_followed_by_nobody() {
    let w = world("review-clock-valid");
    let scout = w.k.session(w.scout.clone());
    let ada = w.k.session_as("ada").unwrap();
    note(&scout, &w.board, "before");
    // a writer with a grant, whose clock is a year ahead: a valid event, wherever its clock puts it
    let ahead = Identity::generate();
    let grant = ada.grant(&ahead.id(), What::Write, Some(&w.board), false).unwrap().id;
    let far = wall_clock() + 365 * 24 * 3_600_000;
    forge(&w.k, &ahead, &w.board, Some(&grant), "from next year", &[], Some(At(far, 7)), None);

    let after = note(&scout, &w.board, "after");
    assert!(after.at.0 < far, "nobody's clock follows it");
    assert!(w.k.rejected().unwrap().is_empty(), "and nothing is rejected for being far ahead");
    // it sorts where its clock puts it: last, until the wall clock gets there
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["before", "after", "from next year"]);
    // what the node wrote while it was there is exactly what it reads back
    let more = note(&ada, &w.board, "and the person");
    assert!(more.at > after.at && more.at.0 < far);
    let dump = w.k.dump().unwrap();
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["before", "after", "and the person", "from next year"]);

    // an event only a little ahead does move the clock, as any event read does
    let near = wall_clock() + CLOCK_AHEAD_MS / 2;
    let slightly = Identity::generate();
    let grant = ada.grant(&slightly.id(), What::Write, Some(&w.board), false).unwrap().id;
    forge(&w.k, &slightly, &w.board, Some(&grant), "from two minutes ahead", &[], Some(At(near, 0)), None);
    assert!(note(&scout, &w.board, "after that").at > At(near, 0));
}

#[test]
fn item_1_the_clock_never_wraps() {
    // the counter runs out: the milliseconds move on
    assert_eq!(At(10, u32::MAX).tick(5), Some(At(11, 0)));
    assert_eq!(At(10, 3).tick(5), Some(At(10, 4)));
    assert_eq!(At(10, u32::MAX).tick(99), Some(At(99, 0)));
    // the very end of the range: there is no next value, and nothing wraps to the beginning
    assert_eq!(At(MAX_SAFE, u32::MAX - 1).tick(0), Some(At(MAX_SAFE, u32::MAX)));
    assert_eq!(At(MAX_SAFE, u32::MAX).tick(0), None);
    assert_eq!(At(0, 0).tick(MAX_SAFE + 1), None, "a wall clock beyond the range is not written down");

    // a writer whose own file is at the end can write no more, and says so; the others go on
    let w = world("review-clock-end");
    forge(&w.k, &w.scout, &w.board, Some(&w.may_write), "the scout's last word", &[], Some(At(MAX_SAFE, u32::MAX)), None);
    let scout = w.k.session(w.scout.clone());
    let lines_before = lines(&w.k, &scout.id()).len();
    assert!(matches!(scout.emit(&w.board, "one more", &[], &[], None, None), Err(Error::Bad(why)) if why.contains("end of its range")));
    assert_eq!(lines(&w.k, &scout.id()).len(), lines_before);
    let ada = w.k.session_as("ada").unwrap();
    assert!(note(&ada, &w.board, "the person goes on").at.0 <= wall_clock() + CLOCK_AHEAD_MS);
    w.k.rebuild().unwrap();
}

#[test]
fn item_1_a_node_never_writes_a_line_its_own_reader_rejects() {
    // the wall clock jumps back an hour between two events of the same writer
    let clock = Clock::at(1_800_000_000_000);
    let dir = folder("review-clock-back");
    let k = Kernel::init_with(&dir, "ada", clock.setup(None)).unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let first = note(&ada, &board, "first");
    clock.set(1_800_000_000_000 - 3_600_000);
    let second = note(&ada, &board, "second");
    assert!(second.at > first.at);
    k.rebuild().unwrap();
    assert!(k.rejected().unwrap().is_empty());
    assert_eq!(bodies(&all(&ada, &within(&board))), ["first", "second"]);
}

// 2 ---------------------------------------------------------------- order and validity

#[test]
fn item_2_a_subscription_is_valid_whatever_its_clock_says() {
    let w = world("review-order");
    // the scout's first event, written by a node whose clock is far behind the grant's
    let body = format!("{{\"op\":\"subscribe\",\"filter\":{{\"in\":[\"{}\"]}}}}", w.board);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &body, &[w.may_read.clone(), w.board.clone()], Some(At(5, 0)), None);
    w.k.rebuild().unwrap();
    assert_eq!(w.k.rejected().unwrap(), vec![], "the read grant exists; only the clocks disagree");
    assert!(w.k.summary().unwrap().contains(&("subscriptions".to_string(), "1".to_string())));
}

#[test]
fn item_2_a_subscription_rests_on_the_grants_it_names() {
    let w = world("review-order-grants");
    let ada = w.k.session_as("ada").unwrap();
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let sub = |space: &str| format!("{{\"op\":\"subscribe\",\"filter\":{{\"in\":[\"{space}\"]}}}}");
    let on = |space: &str, grant: &str| vec![grant.to_string(), space.to_string()];
    // names no grant; names a write grant; names a grant for another space; names someone
    // else's grant; names the grant and not the space
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&w.board), std::slice::from_ref(&w.board), None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&w.board), &on(&w.board, &w.may_write), None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&vault), &on(&vault, &w.may_read), None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&w.board), &on(&w.board, &w.k.root()), None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&w.board), std::slice::from_ref(&w.may_read), None, None);
    // and one that is in order
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&w.board), &on(&w.board, &w.may_read), None, None);
    w.k.rebuild().unwrap();
    assert_eq!(reasons(&w.k), vec!["not allowed: no read grant on the space"; 5]);
    // through the call, the kernel names them itself
    let scout = w.k.session(w.scout.clone());
    let made = scout.subscribe(&within(&w.board), None).unwrap();
    let Body::Text(body) = &made.body else { panic!("inline") };
    assert_eq!(serde_json::from_str::<Op>(body).unwrap(), Op::Subscribe { filter: Some(within(&w.board)), timer: None, cursor: None, repeat: None, count: None });
    assert_eq!(made.refs, on(&w.board, &w.may_read));
}

// 3 ---------------------------------------------------------------- blobs and taint

#[test]
fn item_3_a_reference_does_not_taint_a_clean_blob() {
    let w = world("review-blob-taint");
    let ada = w.k.session_as("ada").unwrap();
    let clean = ada.emit(&w.board, vec![7u8; 9], &[], &[], None, None).unwrap();
    let blob = clean.body.blob().unwrap().to_string();
    // an event this node never stamped names the blob, and another carries the same bytes
    forge(&w.k, &w.scout, &w.board, Some(&w.may_write), "names it", std::slice::from_ref(&blob), None, None);
    let carried = Body::Blob(kernel::event::BlobRef { blob: blob.clone() });
    let head = w.k.head(&w.scout.id()).unwrap().map(|h| h.1);
    forge_after(&w.k, &w.scout, head, &w.board, Some(&w.may_write), carried, &[], None, None);
    w.k.rebuild().unwrap();

    let reader = w.k.session(w.scout.clone());
    assert_eq!(reader.fetch(&blob).unwrap(), Item::Blob(vec![7u8; 9]));
    assert!(!reader.tainted(), "the bytes are what a person wrote; who else points at them changes nothing");
    // a tainted session that refers to it, through the kernel this time, changes nothing either
    all(&reader, &within(&w.board));
    assert!(reader.tainted());
    reader.emit(&w.board, "a tainted mention", std::slice::from_ref(&blob), &[], None, None).unwrap();
    let fresh = w.k.session(w.scout.clone());
    fresh.fetch(&blob).unwrap();
    assert!(!fresh.tainted());
}

#[test]
fn item_3_a_blob_is_as_clean_as_its_cleanest_carrier() {
    let w = world("review-blob-carriers");
    let ada = w.k.session_as("ada").unwrap();
    // outside content, read by an agent, which then writes bytes: tainted bytes
    forge(&w.k, &w.scout, &w.board, Some(&w.may_write), "came in around the kernel", &[], None, None);
    w.k.rebuild().unwrap();
    let dirty = w.k.session(w.scout.clone());
    all(&dirty, &within(&w.board));
    let carried = dirty.emit(&w.board, vec![9u8; 9], &[], &[], None, None).unwrap();
    let blob = carried.body.blob().unwrap().to_string();
    let reader = w.k.session(w.scout.clone());
    reader.fetch(&blob).unwrap();
    assert!(reader.tainted(), "its only carrier is tainted");
    // the same bytes written by a person: now there is a clean carrier
    assert_eq!(ada.emit(&w.board, vec![9u8; 9], &[], &[], None, None).unwrap().body.blob(), Some(blob.as_str()));
    let reader = w.k.session(w.scout.clone());
    reader.fetch(&blob).unwrap();
    assert!(!reader.tainted());
}

// 4 ---------------------------------------------------------------- refused calls

#[test]
fn item_4_a_refused_call_writes_nothing() {
    let w = world("review-atomic");
    let ada = w.k.session_as("ada").unwrap();
    let eve = Identity::generate();
    // root, without the right to pass anything on: it can create a space and cannot grant
    ada.grant(&eve.id(), What::Root, None, false).unwrap();
    let eve = w.k.session(eve);

    assert_eq!(refused(eve.create_space("den", Rule::Private, None)), Refusal::NotPassable);
    assert!(!w.k.store.log_path(&eve.id()).exists(), "the space record was left in the file");
    assert!(w.k.space_id("den").is_err());
    w.k.rebuild().unwrap();
    assert!(w.k.space_id("den").is_err(), "and a rebuild brought the space into being");
    // an open space needs no grant, and does get written
    eve.create_space("yard", Rule::Open, None).unwrap();
    assert_eq!(lines(&w.k, &eve.id()).len(), 1);
}

#[test]
fn item_4_no_blob_and_no_line_survive_a_call_that_fails() {
    let w = world("review-atomic-blob");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let journal = ada.create_space("journal", Rule::Private, Some(&scout.id())).unwrap();
    let blobs = || std::fs::read_dir(w.k.store.dir.join("blobs")).unwrap().count();
    let dump = w.k.dump().unwrap();
    let ada_lines = lines(&w.k, &ada.id()).len();

    // refused after the body was already taken as a blob: the root holder is not the owner
    assert_eq!(refused(ada.emit(&journal, vec![1u8; 5000], &[], &[], None, None)), Refusal::NotOwner);
    // a batch is one call: its third step is refused, so its first two did not happen
    let batch = w.k.batch(|| {
        note(&scout, &w.board, "first of three");
        scout.emit(&w.board, vec![2u8; 5000], &[], &[], None, None)?;
        scout.emit(&journal, "x", &["9".repeat(64)], &[], None, None)?;
        Ok(())
    });
    assert_eq!(refused(batch), Refusal::RefNotFetchable);
    assert_eq!((blobs(), lines(&w.k, &ada.id()).len()), (0, ada_lines));
    assert!(!w.k.store.log_path(&scout.id()).exists());
    assert_eq!(w.k.dump().unwrap(), dump);
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump, "the files agree");

    // a batch that carries on after a refused step keeps the steps that succeeded, and only those
    w.k.batch(|| {
        note(&scout, &w.board, "kept");
        assert_eq!(refused(ada.create_space("den", Rule::Private, Some("not a key"))), Refusal::Malformed("a private space names its owner, an open space has none"));
        assert_eq!(refused(scout.emit(&w.board, vec![3u8; 10], &["9".repeat(64)], &[], None, None)), Refusal::RefNotFetchable);
        let kept = scout.emit(&w.board, vec![4u8; 10], &[], &[], None, None)?;
        // what the call wrote is there for the rest of the call, before it is on disk
        assert_eq!(scout.fetch(kept.body.blob().unwrap())?, Item::Blob(vec![4u8; 10]));
        Ok(())
    })
    .unwrap();
    assert_eq!((blobs(), lines(&w.k, &scout.id()).len(), lines(&w.k, &ada.id()).len()), (1, 2, ada_lines));
    let dump = w.k.dump().unwrap();
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump);
}

// 5 ---------------------------------------------------------------- one hash, two meanings

#[test]
fn item_5_a_blob_cannot_carry_the_id_of_an_event() {
    let w = world("review-domains");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let hidden = note(&ada, &vault, "not for the scout");
    // the scout stores, as a blob, the exact bytes the hidden event's id is the hash of
    let canonical = hidden.canonical();
    let carrier = scout.emit(&w.board, Content::Bytes(canonical.clone().into_bytes()), &[], &[], None, None).unwrap();
    assert_ne!(carrier.body.blob(), Some(hidden.id.as_str()), "a blob and an event share a hash");
    assert_eq!(refused(scout.fetch(&hidden.id)), Refusal::NotReferred);
    assert_eq!(refused(scout.emit(&w.board, "x", std::slice::from_ref(&hidden.id), &[], None, None)), Refusal::RefNotFetchable);
    assert_eq!((event_id(&canonical), blob_id(canonical.as_bytes())), (hidden.id.clone(), carrier.body.blob().unwrap().to_string()));
    assert_eq!(scout.fetch(carrier.body.blob().unwrap()).unwrap(), Item::Blob(canonical.into_bytes()));
}

// 6 ---------------------------------------------------------------- persons

#[test]
fn item_6_holding_a_root_grant_does_not_make_a_person() {
    let w = world("review-person");
    let ada = w.k.session_as("ada").unwrap();
    let (bot, second) = (Identity::generate(), Identity::generate());
    ada.grant(&bot.id(), What::Root, None, true).unwrap();
    let bot = w.k.session(bot);
    let written = note(&bot, &w.board, "from an agent that holds root");
    let stamp_of = |id: &str| all(&ada, &Filter::default()).into_iter().find(|f| f.event.id == id).map(|f| (f.origin, f.tainted)).unwrap();
    assert_eq!(stamp_of(&written.id), (Origin::Internal, false));
    assert!(!bot.is_person().unwrap() && ada.is_person().unwrap());

    // root still lets it do what root does, and pass root on: none of it makes a person
    let space = bot.create_space("the bot's", Rule::Open, None).unwrap();
    let passed = bot.grant(&second.id(), What::Root, None, true).unwrap();
    let second = w.k.session(second);
    for id in [&space, &passed.id, &note(&second, &w.board, "from the second").id] {
        assert_eq!(stamp_of(id).0, Origin::Internal);
    }
    // and it cannot name a person, itself included
    assert_eq!(refused(bot.name_person(&bot.id())), Refusal::NotPerson);
    assert_eq!(refused(second.name_person(&bot.id())), Refusal::NotPerson);

    // a root holder that is not a person is tainted by what it reads, like any agent
    forge(&w.k, &w.scout, &w.board, Some(&w.may_write), "came in around the kernel", &[], None, None);
    w.k.rebuild().unwrap();
    all(&bot, &within(&w.board));
    assert!(bot.tainted());
    assert_eq!(stamp_of(&note(&bot, &w.board, "after reading").id), (Origin::Internal, true));
    all(&ada, &within(&w.board));
    assert_eq!(stamp_of(&note(&ada, &w.board, "the person, after reading").id), (Origin::Person, false));
}

#[test]
fn item_6_only_a_person_names_a_person() {
    let w = world("review-person-named");
    let ada = w.k.session_as("ada").unwrap();
    let (bea, cy) = (Identity::generate(), Identity::generate());
    let naming = ada.name_person(&bea.id()).unwrap();
    assert_eq!(naming.via, Some(w.k.root()), "the record rests on the one that makes its writer a person");
    let bea_s = w.k.session(bea.clone());
    assert!(bea_s.is_person().unwrap());
    // being a person gives no permission
    assert_eq!(refused(bea_s.emit(&w.board, "x", &[], &[], None, None)), Refusal::NoWriteGrant);
    assert_eq!(refused(bea_s.create_space("mine", Rule::Open, None)), Refusal::NoWriteGrant);
    ada.grant(&bea.id(), What::Write, Some(&w.board), false).unwrap();
    let written = note(&bea_s, &w.board, "from a second person");
    let seen = all(&ada, &within(&w.board));
    assert_eq!(seen.iter().find(|f| f.event.id == written.id).unwrap().origin, Origin::Person);
    // a person names a person in turn; the record names what made its writer one
    let by_bea = bea_s.name_person(&cy.id()).unwrap();
    assert_eq!(by_bea.via, Some(naming.id.clone()));
    assert!(w.k.session(cy).is_person().unwrap());

    // around the kernel: an agent writes the record itself, resting on nothing, on its grant,
    // or on a record that makes someone else a person
    let person = |key: &str| format!("{{\"op\":\"person\",\"key\":\"{key}\"}}");
    let me = w.scout.id();
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &person(&me), &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&w.may_write), &person(&me), &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&w.k.root()), &person(&me), &[], None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&naming.id), &person(&me), &[], None, None);
    w.k.rebuild().unwrap();
    assert_eq!(reasons(&w.k), vec!["not allowed: only a person names another person"; 4]);
    assert!(!w.k.session(w.scout.clone()).is_person().unwrap());
    assert!(w.k.summary().unwrap().contains(&("persons".to_string(), "3".to_string())));
}

// 7 ---------------------------------------------------------------- secrets

fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let (mut pending, mut found) = (vec![dir.to_path_buf()], Vec::new());
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn item_7_no_secret_and_no_memory_lives_in_the_swarm_folder() {
    let w = world("review-secrets");
    note(&w.k.session(w.scout.clone()), &w.board, "something");
    w.k.store.save_key("scout", &w.scout).unwrap();
    let inside: Vec<_> = files_under(&w.dir).into_iter().filter(|p| p.extension().is_some_and(|e| e == "key") || p.file_name().is_some_and(|n| n == "heads")).collect();
    assert_eq!(inside, Vec::<std::path::PathBuf>::new());
    // nor does any file in the folder hold a secret key, under whatever name
    let secrets = [w.k.store.load_key("ada").unwrap().seed_hex(), w.scout.seed_hex()];
    for file in files_under(&w.dir) {
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        assert!(!secrets.iter().any(|s| text.contains(s.as_str())), "{} holds a secret key", file.display());
    }

    // they are in a folder of the user's own, under the swarm's root id
    let state = &w.k.store.state;
    assert!(!state.starts_with(&w.dir) && state.ends_with(w.k.root()));
    for kept in ["node.key", "heads", "keys/ada.key", "keys/scout.key"] {
        assert!(state.join(kept).is_file(), "{kept}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(state), mode(&state.join("keys")), mode(&state.join("node.key")), mode(&state.join("keys/ada.key"))), (0o700, 0o700, 0o600, 0o600));
    }
    // what is left in the folder is what nodes share, and the index
    let mut left: Vec<String> = std::fs::read_dir(&w.k.store.dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["blobs", "index.sqlite", "log", "root"]);

    // the swarm reopens from its folder alone, finding its keys by its root
    let (dir, root) = (w.dir.clone(), w.k.root());
    drop(w.k);
    let k = Kernel::open(&dir).unwrap();
    assert_eq!(k.root(), root);
    assert!(k.session_as("ada").unwrap().is_person().unwrap());
    // and keys are never accepted inside it
    let inside = Setup { state: Some(k.store.dir.join("state")), ..Setup::default() };
    assert!(matches!(Kernel::open_with(&dir, inside), Err(Error::Bad(why)) if why.contains("outside")));
}

// 8 ---------------------------------------------------------------- versions

#[test]
fn item_8_a_swarm_of_an_unknown_format_is_not_opened() {
    for (body, named) in [("{\"op\":\"root\",\"format\":5}", "format 5"), ("{\"op\":\"root\",\"format\":1}", "format 1"), ("{\"op\":\"root\"}", "an unknown format")] {
        let dir = folder("review-format");
        let founder = Identity::generate();
        let draft = Draft { at: At(1, 0), via: None, space: KERNEL_SPACE.into(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body: Body::Text(body.to_string()) };
        let root = Event::sign(&founder, draft);
        let store = Store::new(store::dir_in(&dir), &root.id, None).unwrap();
        store.create(&root.id).unwrap();
        store.append(&founder.id(), &[serde_json::to_string(&Line { event: root.clone(), stamp: None }).unwrap()]).unwrap();

        let opened = Kernel::open(&dir);
        assert!(matches!(&opened, Err(Error::Bad(why)) if why.contains(named) && why.contains("reads formats 2, 3 and 4") && why.contains("install the latest release") == (named == "format 5")), "a swarm of {named} was opened");
    }
}

#[test]
fn item_8_the_root_says_the_format_and_an_unknown_record_is_not_valid() {
    let w = world("review-format-known");
    let ada = w.k.session_as("ada").unwrap();
    let Item::Event(root) = ada.fetch(&w.k.root()).unwrap() else { panic!("the root is an event") };
    assert_eq!(root.event.body, Body::Text("{\"op\":\"root\",\"format\":4}".to_string()));
    assert_eq!(kernel::FORMAT, 4);

    // A record of a kind this format does not have, or a known one with a member it does not
    // have, from a writer it rests on nothing for: not valid, does nothing, and still a link of
    // its writer's chain. (Resting on a real grant, it stops the node: see item 12.)
    let unknown = forge(&w.k, &w.scout, KERNEL_SPACE, None, "{\"op\":\"teleport\",\"to\":\"elsewhere\"}", &[], None, None);
    let extra = forge(&w.k, &w.scout, KERNEL_SPACE, None, "{\"op\":\"space\",\"name\":\"x\",\"rule\":\"open\",\"colour\":\"red\"}", &[], None, None);
    assert_eq!(extra.prev, Some(unknown.id.clone()));
    w.k.rebuild().unwrap();
    assert_eq!(reasons(&w.k), vec!["not allowed: not a kernel record: the body is not a known record"; 2]);
    assert!(w.k.space_id("x").is_err());
    let next = note(&w.k.session(w.scout.clone()), &w.board, "the scout goes on");
    assert_eq!(next.prev, Some(extra.id));
    assert!(matches!(ada.query(&within(&w.board), &Cursor::default(), 10), Ok((found, _)) if found.len() == 1));
}

// ================================================================ the rest of the review
//
// Items 9 to 15 come from the full text of the same review. As above, the first test of each
// was written before its fix and failed, except where its comment says otherwise.

fn person_key(w: &World) -> Identity {
    w.k.store.load_key("ada").unwrap()
}

/// The last line of a writer's file, rewritten by `change`, with nothing else touched.
fn rewrite_last_line(k: &Kernel, by: &str, change: impl Fn(&str) -> String) {
    let mut all = lines(k, by);
    let last = all.pop().unwrap();
    all.push(change(&last));
    write_lines(k, by, &all);
}

// 9 ---------------------------------------------------------------- a strict reader

#[test]
fn item_9_an_open_space_has_no_owner() {
    let w = world("review-open-owner");
    let ada = person_key(&w);
    let root = w.k.root();
    let space = |rest: &str| format!("{{\"op\":\"space\",\"name\":\"x\",\"rule\":{rest}}}");
    forge(&w.k, &ada, KERNEL_SPACE, Some(&root), &space("\"open\",\"owner\":\"not-a-hash\""), &[], None, None);
    forge(&w.k, &ada, KERNEL_SPACE, Some(&root), &space(&format!("\"open\",\"owner\":\"{}\"", ada.id())), &[], None, None);
    forge(&w.k, &ada, KERNEL_SPACE, Some(&root), &space("\"private\",\"owner\":\"not-a-hash\""), &[], None, None);
    forge(&w.k, &ada, KERNEL_SPACE, Some(&root), &space("\"private\""), &[], None, None);
    w.k.rebuild().unwrap();
    assert_eq!(reasons(&w.k), vec!["not allowed: not a kernel record: a private space names its owner, an open space has none"; 4]);
    assert!(w.k.space_id("x").is_err());
}

#[test]
fn item_9_null_never_stands_for_absent() {
    let w = world("review-null");
    let scout = w.k.session(w.scout.clone());
    let me = scout.id();
    // An optional member written as null leaves the canonical form, and so the id and the
    // signature, untouched. The line must still not be read.
    type Change = Box<dyn Fn(&str) -> String>;
    fn with(member: &'static str) -> Change {
        Box::new(move |line| line.replacen("{\"event\":{", &format!("{{\"event\":{{{member},"), 1))
    }
    let cases: Vec<(&str, Change)> = vec![
        ("weight", with("\"weight\":null")),
        ("verdict", with("\"verdict\":null")),
        ("stamp", Box::new(|line: &str| format!("{},\"stamp\":null}}", line.rsplit_once(",\"stamp\":").unwrap().0))),
    ];
    for (member, change) in cases {
        note(&scout, &w.board, "a line");
        rewrite_last_line(&w.k, &me, change);
        let _ = w.k.rebuild();
        assert_eq!(reasons(&w.k).last().map(String::as_str), Some("not an event line"), "{member}: null was read as absent");
        w.k.accept(&me).unwrap();
    }
    // `via` and `prev` are absent on a writer's first subscription: null there is no better
    let fresh = Identity::generate();
    let line = |event: &Event| serde_json::to_string(&Line { event: event.clone(), stamp: None }).unwrap();
    let draft = |body: &str| Draft { at: At(9, 0), via: None, space: KERNEL_SPACE.into(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body: Body::Text(body.into()) };
    let sub = Event::sign(&fresh, draft("{\"op\":\"subscribe\",\"filter\":{}}"));
    for member in ["\"via\":null", "\"prev\":null"] {
        write_lines(&w.k, &fresh.id(), &[line(&sub).replacen("{\"event\":{", &format!("{{\"event\":{{{member},"), 1)]);
        let _ = w.k.rebuild();
        assert!(reasons(&w.k).contains(&"not an event line".to_string()), "{member} was read as absent");
    }
    // the same subscription without the null is fine
    write_lines(&w.k, &fresh.id(), &[line(&sub)]);
    w.k.rebuild().unwrap();
    assert!(w.k.rejected().unwrap().iter().all(|r| r.0 != fresh.id()));

    // and in the kernel's own records: an optional member of a record or of a filter
    let other = Identity::generate();
    let bodies = ["{\"op\":\"subscribe\",\"filter\":{},\"timer\":null}", "{\"op\":\"subscribe\",\"filter\":{\"refs\":null}}", "{\"op\":\"subscribe\",\"filter\":{\"origin\":null,\"tainted\":null}}"];
    let mut prev = None;
    for (i, body) in bodies.iter().enumerate() {
        let event = Event::sign(&other, Draft { at: At(9 + i as u64, 0), prev: prev.clone(), ..draft(body) });
        prev = Some(event.id.clone());
        w.k.store.append(&other.id(), &[line(&event)]).unwrap();
    }
    w.k.rebuild().unwrap();
    let theirs: Vec<String> = w.k.rejected().unwrap().into_iter().filter(|r| r.0 == other.id()).map(|r| r.2).collect();
    assert_eq!(theirs, vec!["not allowed: not a kernel record: the body is not a known record"; 3]);
}

#[test]
fn item_9_a_line_ends_with_a_line_feed_and_nothing_else() {
    let w = world("review-crlf");
    let scout = w.k.session(w.scout.clone());
    note(&scout, &w.board, "first");
    note(&scout, &w.board, "second");
    let file = w.k.store.log_path(&scout.id());
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace('\n', "\r\n")).unwrap();
    let _ = w.k.rebuild();
    assert_eq!(reasons(&w.k), vec!["ends with a carriage return"; 2]);
}

// 10 ---------------------------------------------------------------- what the node has seen

#[test]
fn item_10_a_heads_file_that_counts_nothing_is_damaged_not_fatal() {
    let w = world("review-heads-zero");
    let heads = w.k.store.state.join("heads");
    let text = std::fs::read_to_string(&heads).unwrap();
    let first = text.lines().next().unwrap();
    let (by, rest) = first.split_once(' ').unwrap();
    let head = rest.split_once(' ').unwrap().1;
    std::fs::write(&heads, format!("{by} 0 {head}\n")).unwrap();
    // something for the node to read again
    forge(&w.k, &Identity::generate(), &w.board, None, "anything", &[], Some(At(1, 0)), None);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.k.rebuild()));
    assert!(matches!(outcome, Ok(Err(Error::Bad(why))) if why.contains("heads")), "a count of zero must be an error the node reports");
}

#[test]
fn item_10_accepting_one_writers_loss_does_not_accept_anothers() {
    // Checked by reading before the fix: `accept` replaced what the node had seen with nothing.
    let w = world("review-accept-one");
    let scout = w.k.session(w.scout.clone());
    let ada = w.k.session_as("ada").unwrap();
    for body in ["one", "two"] {
        note(&scout, &w.board, body);
        note(&ada, &w.board, body);
    }
    let (scout_lines, ada_lines) = (lines(&w.k, &scout.id()), lines(&w.k, &ada.id()));
    // both files lose their last line: the scout's by accident, say, and the root holder's too
    write_lines(&w.k, &scout.id(), &scout_lines[..1]);
    write_lines(&w.k, &ada.id(), &ada_lines[..ada_lines.len() - 1]);
    assert_eq!(w.k.lost().unwrap().len(), 2);

    // accepting the scout's loss says nothing about the person's
    let after = w.k.accept(&scout.id());
    assert!(matches!(&after, Err(Error::Bad(why)) if why.contains(&ada.id()) && why.contains("went backwards")), "{after:?}");
    assert_eq!(w.k.lost().unwrap().iter().map(|l| l.0.clone()).collect::<Vec<_>>(), [ada.id()]);
    assert!(ada.query(&within(&w.board), &Cursor::default(), 10).is_err());
    // the person's file comes back, and only the scout's loss was taken
    write_lines(&w.k, &ada.id(), &ada_lines);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), ["one", "one", "two"]);
}

// 11 ---------------------------------------------------------------- filters and timers

#[test]
fn item_11_a_filter_names_spaces_that_exist_and_ids_that_are_ids() {
    let w = world("review-filter");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let nowhere = "0".repeat(64);
    let start = Cursor::default();
    // the root holder reads every space, and a space that does not exist is not one of them
    assert_eq!(refused(ada.query(&within(&nowhere), &start, 10)), Refusal::NoReadGrant);
    assert!(matches!(ada.query(&within("not-even-a-space"), &start, 10), Err(Error::Bad(why)) if why.contains("filter")));
    assert_eq!(refused(ada.subscribe(&within(&nowhere), None)), Refusal::NoReadGrant);
    assert!(ada.query(&within(KERNEL_SPACE), &start, 10).is_ok() && ada.subscribe(&within(KERNEL_SPACE), None).is_ok());
    // writers and references are ids
    for bad in [Filter { by: vec!["ada".into()], ..Filter::default() }, Filter { refs: Some("nope".into()), ..Filter::default() }] {
        assert!(matches!(scout.query(&bad, &start, 10), Err(Error::Bad(why)) if why.contains("filter")));
        assert!(matches!(scout.subscribe(&bad, None), Err(Error::Bad(why)) if why.contains("filter")));
    }
    // a timer is a number a reader using doubles can hold
    assert!(matches!(scout.subscribe(&within(&w.board), Some(u64::MAX)), Err(Error::Bad(why)) if why.contains("timer")));
    scout.subscribe(&within(&w.board), Some(MAX_SAFE)).unwrap();
    let dump = w.k.dump().unwrap();
    assert!(!dump.iter().any(|row| row.starts_with("subs:") && row.contains("-1")), "the timer wrapped");

    // around the kernel, the same records are not valid
    let sub = |rest: &str| format!("{{\"op\":\"subscribe\",\"filter\":{rest}}}");
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub(&format!("{{\"in\":[\"{}\"]}},\"timer\":18446744073709551615", w.board)), std::slice::from_ref(&w.may_read), None, None);
    forge(&w.k, &w.scout, KERNEL_SPACE, None, &sub("{\"by\":[\"ada\"]}"), &[], None, None);
    forge(&w.k, &person_key(&w), KERNEL_SPACE, None, &sub(&format!("{{\"in\":[\"{nowhere}\"]}}")), &[w.k.root(), nowhere.clone()], None, None);
    w.k.rebuild().unwrap();
    assert_eq!(reasons(&w.k).len(), 3, "{:?}", reasons(&w.k));
}

// 12 ---------------------------------------------------------------- records from the future

#[test]
fn item_12_a_record_the_node_does_not_understand_stops_it() {
    let w = world("review-unknown-record");
    let ada = w.k.session_as("ada").unwrap();
    // A stranger with no standing writes one: it rests on nothing, so it is nothing. A key
    // nobody gave anything to must not be able to stop a node.
    let stranger = Identity::generate();
    forge(&w.k, &stranger, KERNEL_SPACE, None, "{\"op\":\"revoke\",\"grant\":\"x\"}", &[], None, None);
    forge(&w.k, &stranger, KERNEL_SPACE, Some(&w.may_write), "{\"op\":\"revoke\",\"grant\":\"x\"}", &[], None, None);
    assert_eq!(bodies(&all(&ada, &within(&w.board))), Vec::<String>::new());
    assert_eq!(reasons(&w.k), vec!["not allowed: not a kernel record: the body is not a known record"; 2]);

    // The same record resting on a grant its writer really holds may be a revocation this build
    // is too old to know. Skipping it would be acting on permissions that may be gone.
    forge(&w.k, &w.scout, KERNEL_SPACE, Some(&w.may_write), "{\"op\":\"revoke\",\"grant\":\"x\"}", &[], None, None);
    let refused = ada.query(&within(&w.board), &Cursor::default(), 10);
    assert!(matches!(&refused, Err(Error::Bad(why)) if why.contains("does not understand") && why.contains(&w.scout.id())), "{refused:?}");
    assert!(matches!(ada.emit(&w.board, "x", &[], &[], None, None), Err(Error::Bad(_))));
    assert!(w.k.rebuild().is_err());
    // it can still be looked at
    assert!(w.k.summary().unwrap().contains(&("records not understood".to_string(), "1".to_string())));
}

// 13 ---------------------------------------------------------------- dependencies are in the envelope

#[test]
fn item_13_a_kernel_record_names_what_it_rests_on_in_its_envelope() {
    let w = world("review-envelope-deps");
    let ada = w.k.session_as("ada").unwrap();
    let scout = w.k.session(w.scout.clone());
    let vault = ada.create_space("vault", Rule::Open, None).unwrap();
    let grant = ada.grant(&scout.id(), What::Read, Some(&vault), false).unwrap();
    assert_eq!(grant.refs, std::slice::from_ref(&vault), "a grant names its space");
    assert_eq!(ada.grant(&Identity::generate().id(), What::Root, None, false).unwrap().refs, Vec::<String>::new());
    let by_root = ada.subscribe(&Filter { spaces: vec![vault.clone(), w.board.clone()], ..Filter::default() }, None).unwrap();
    assert_eq!(by_root.refs, [w.k.root(), vault.clone(), w.board.clone()], "a subscription names its grants, then its spaces");
    let fresh = Identity::generate();
    let read = ada.grant(&fresh.id(), What::Read, Some(&w.board), false).unwrap();
    let by_agent = w.k.session(fresh).subscribe(&within(&w.board), None).unwrap();
    assert_eq!(by_agent.refs, [read.id, w.board.clone()]);
    // the body carries nothing the merged order needs
    assert_eq!(by_agent.body, Body::Text(format!("{{\"op\":\"subscribe\",\"filter\":{{\"in\":[\"{}\"]}}}}", w.board)));

    // a record whose envelope does not name what its body rests on is not valid
    let other = Identity::generate();
    let wrote = ada.grant(&other.id(), What::Read, Some(&vault), true).unwrap();
    let body = format!("{{\"op\":\"grant\",\"to\":\"{}\",\"what\":\"read\",\"space\":\"{vault}\",\"pass\":false}}", scout.id());
    forge(&w.k, &other, KERNEL_SPACE, Some(&wrote.id), &body, &[], None, None);
    forge(&w.k, &other, KERNEL_SPACE, Some(&wrote.id), &body, std::slice::from_ref(&vault), None, None);
    w.k.rebuild().unwrap();
    let theirs: Vec<String> = w.k.rejected().unwrap().into_iter().filter(|r| r.0 == other.id()).map(|r| r.2).collect();
    assert_eq!(theirs, ["not allowed: not a kernel record: a grant names its space in refs"]);
    // these refs open nothing to anyone who could not already read the kernel's space
    assert_eq!(refused(scout.fetch(&vault)), Refusal::NotReferred);
}

// 14 ---------------------------------------------------------------- an import that fails midway

#[test]
fn item_14_an_import_that_fails_midway_leaves_nothing() {
    // Written after the fix for item 4, which covers it: against 455fa68 the same steps left
    // the lines written before the failure in the files (checked on a copy of that commit).
    let w = world("review-import-midway");
    let session = "0f0f0f0f-1111-2222-3333-444444444444";
    let record = |ts: &str, agent: &str, kind: &str, rest: &str| format!("{{\"v\":1,\"ts\":\"2026-01-01T10:00:{ts}Z\",\"session\":\"{session}\",\"agent\":\"{agent}\",\"kind\":\"{kind}\"{rest}}}");
    let recording = [
        record("01", "main", "human", ",\"text\":\"count the files\""),
        record("02", "main", "step", &format!(",\"say\":\"{}\"", "z".repeat(5000))),
        record("03", "sub1", "agent_start", ""),
        record("04", "main", "human", ",\"text\":\"and the folders\""),
    ]
    .join("\n");
    let file = w.dir.join("recording.jsonl");
    std::fs::write(&file, recording).unwrap();
    // the key the importer would use for the subagent exists and cannot be read
    let broken = w.k.store.state.join("keys").join("scope-0f0f0f0f-sub1.key");
    std::fs::write(&broken, "not a key\n").unwrap();

    let ada = w.k.session_as("ada").unwrap();
    let (dump, ada_lines) = (w.k.dump().unwrap(), lines(&w.k, &ada.id()).len());
    assert!(kernel::import::import(&w.k, &ada, &file, None).is_err());
    assert_eq!(lines(&w.k, &ada.id()).len(), ada_lines, "the person's messages before the failure stayed in the file");
    assert_eq!(std::fs::read_dir(w.k.store.dir.join("log")).unwrap().count(), 1, "and so did a file for the main agent");
    assert_eq!(std::fs::read_dir(w.k.store.dir.join("blobs")).unwrap().count(), 0);
    w.k.rebuild().unwrap();
    assert_eq!(w.k.dump().unwrap(), dump);
    assert!(w.k.space_id(&format!("scope:{session}")).is_err());

    // with the key out of the way the same import goes through, whole
    std::fs::remove_file(&broken).unwrap();
    let report = kernel::import::import(&w.k, &ada, &file, None).unwrap();
    assert_eq!((report.emitted, report.from_person, report.agents), (4, 2, 2));
}

// 15 ---------------------------------------------------------------- a copy of the same length

#[test]
fn item_15_an_equal_length_copy_with_its_old_time_is_noticed() {
    let w = world("review-same-length");
    let scout = w.k.session(w.scout.clone());
    note(&scout, &w.board, "first");
    note(&scout, &w.board, "second");
    let ada = w.k.session_as("ada").unwrap();
    assert_eq!(all(&ada, &within(&w.board)).len(), 2);
    let file = w.k.store.log_path(&scout.id());
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    // one byte of a body changed, the length kept, and the modification time put back
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"second\"", "\"sEcond\"")).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), modified);
    assert_eq!(std::fs::metadata(&file).unwrap().len() as usize, text.len());

    // no verify, no rebuild: the next call reads the file again and finds the damage
    let next = ada.query(&within(&w.board), &Cursor::default(), 10);
    assert!(matches!(&next, Err(Error::Bad(why)) if why.contains("went backwards")), "the changed file was served from the index: {next:?}");
    assert_eq!(reasons(&w.k), ["id is not the hash of the fields"]);
}
