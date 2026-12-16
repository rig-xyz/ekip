//! Step 5, part 2: holds, with the stand-in adapter. An agent writes actions into an outbox;
//! the node holds each by its kind and its taint; a person answers or undoes; the adapter does
//! what the node released, and takes back what a person undid.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::adapter::{Files, Follower};
use kernel::holds::{Kind, Say, State, Tier, DELAY_MS, EXPIRY_MS};
use kernel::outbox::Card;
use kernel::{Filter, Identity, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

struct Rig {
    w: World,
    outbox: String,
    space: String,
    adapter: Identity,
    files: Files,
    follower: Follower,
    agent: kernel::agent::Agent,
}

fn kinds() -> Vec<Kind> {
    vec![
        Kind { name: "note".into(), tier: Tier::Free, inverse: true },
        Kind { name: "post".into(), tier: Tier::Delay, inverse: true },
        Kind { name: "publish".into(), tier: Tier::Approval, inverse: true },
        Kind { name: "burn".into(), tier: Tier::Free, inverse: false },
    ]
}

fn rig(name: &str) -> Rig {
    let w = world(name);
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds()).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let gives = vec![kernel::agent::Give::new(What::Read, Some(&w.board), false), kernel::agent::Give::new(What::Write, Some(&w.board), false), kernel::agent::Give::new(What::Write, Some(&space), false)];
    let agent = ada.spawn(Some("doer"), "act", "stand-in", &gives, None).unwrap();
    let files = Files::new(&w.dir.join("outside")).unwrap();
    let follower = Follower::new(&outbox, &w.node.k.node());
    drop(ada);
    Rig { w, outbox, space, adapter, files, follower, agent }
}

impl Rig {
    /// The agent's session writes an action.
    fn act(&mut self, shot: &Shot, kind: &str, body: &str) -> String {
        let space = self.space.clone();
        self.w.ok(shot, "emit", json!({ "space": space, "body": body, "tags": [format!("do:{kind}")] }))["id"].as_str().unwrap().to_string()
    }
    fn adapt(&mut self) -> usize {
        let session = self.w.node.k.session(self.adapter.clone());
        self.follower.step(&session, &mut self.files).unwrap()
    }
    fn card(&self, act: &str) -> Card {
        self.w.node.k.cards(self.w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap_or_else(|| panic!("no card for {act}"))
    }
    fn file(&self, act: &str) -> Option<String> {
        std::fs::read_to_string(self.w.dir.join("outside").join(act)).ok()
    }
    fn shot(&mut self) -> Shot {
        self.w.advance(SETTLE);
        self.w.last(&self.agent)
    }
}

#[test]
fn a_free_action_goes_at_once_and_an_undo_takes_it_back() {
    let mut r = rig("h-free");
    let shot = r.shot();
    let act = r.act(&shot, "note", "hello outside");
    r.w.tick();
    let card = r.card(&act);
    assert_eq!((card.tier, card.state), (Tier::Free, State::Going));
    assert_eq!(r.adapt(), 1);
    assert_eq!(r.file(&act).as_deref(), Some("hello outside"));
    let card = r.card(&act);
    assert_eq!((card.state, card.outside.as_deref()), (State::Done, Some(act.as_str())));
    // the adapter answers each go once
    assert_eq!(r.adapt(), 0);

    r.w.ada().undo(&act).unwrap();
    r.w.tick();
    assert_eq!(r.card(&act).state, State::Reverting);
    assert_eq!(r.adapt(), 1);
    assert_eq!(r.file(&act), None);
    assert_eq!(r.card(&act).state, State::Reverted);
    r.w.tick();
    assert_eq!(r.adapt(), 0, "taken back once");
}

#[test]
fn a_delayed_action_goes_after_its_window_unless_cancelled() {
    let mut r = rig("h-delay");
    let shot = r.shot();
    let goes = r.act(&shot, "post", "goes later");
    let cancelled = r.act(&shot, "post", "cancelled");
    let undone = r.act(&shot, "post", "undone before it left");
    let now = r.act(&shot, "post", "let go now");
    r.w.tick();
    assert_eq!(r.card(&goes).tier, Tier::Delay);
    let c = r.card(&cancelled);
    r.w.ada().answer(&c.hold, Say::No, &c.shown).unwrap();
    r.w.ada().undo(&undone).unwrap();
    let n = r.card(&now);
    r.w.ada().answer(&n.hold, Say::Yes, &n.shown).unwrap();
    r.w.advance(DELAY_MS - 1_000);
    assert_eq!(r.card(&goes).state, State::Waiting);
    assert_eq!(r.card(&now).state, State::Going, "a yes lets it go before its window");
    r.w.advance(1_000);
    assert_eq!(r.card(&goes).state, State::Going);
    assert_eq!(r.card(&cancelled).state, State::Cancelled);
    assert_eq!(r.card(&undone).state, State::Cancelled);
    r.adapt();
    assert!(r.file(&goes).is_some() && r.file(&now).is_some() && r.file(&cancelled).is_none() && r.file(&undone).is_none());
}

#[test]
fn a_held_action_waits_for_a_person_and_expires_to_not_done() {
    let mut r = rig("h-approval");
    let shot = r.shot();
    let yes = r.act(&shot, "publish", "approved");
    let never = r.act(&shot, "publish", "never answered");
    let no_inverse = r.act(&shot, "burn", "cannot be taken back");
    r.w.tick();
    assert_eq!(r.card(&yes).tier, Tier::Approval);
    assert_eq!(r.card(&no_inverse).tier, Tier::Approval, "a kind with no inverse is held whatever it declares");
    r.w.advance(DELAY_MS * 2);
    assert_eq!(r.card(&yes).state, State::Waiting);
    // an answer names what was shown: anything else is refused
    let c = r.card(&yes);
    assert!(r.w.ada().answer(&c.hold, Say::Yes, &"0".repeat(64)).is_err());
    r.w.ada().answer(&c.hold, Say::Yes, &c.shown).unwrap();
    assert!(r.w.ada().answer(&c.hold, Say::No, &c.shown).is_err(), "the first answer counts");
    r.w.tick();
    assert_eq!(r.card(&yes).state, State::Going);
    r.w.advance(EXPIRY_MS);
    assert_eq!(r.card(&never).state, State::Expired);
    let late = r.card(&never);
    assert!(r.w.ada().answer(&late.hold, Say::Yes, &late.shown).is_err(), "an expired card is not answered");
    r.w.tick();
    r.adapt();
    assert!(r.file(&yes).is_some() && r.file(&never).is_none());
    // an agent does not answer
    let doer = r.w.as_agent("doer");
    assert!(doer.answer(&late.hold, Say::Yes, &late.shown).is_err());
}

#[test]
fn taint_on_the_action_raises_its_hold_one_step() {
    let mut r = rig("h-taint");
    let adapter_in = Identity::generate();
    let board = r.w.board.clone();
    let g = r.w.ada().grant(&adapter_in.id(), What::Write, Some(&board), false).unwrap();
    let report = forge(&r.w.node.k, &adapter_in, &board, Some(&g.id), "a report from outside", &[], None, None);
    let shot = r.shot();
    let clean_note = r.act(&shot, "note", "before reading");
    r.w.ok(&shot, "fetch", json!({ "hash": report.id }));
    let note = r.act(&shot, "note", "after reading");
    let post = r.act(&shot, "post", "after reading");
    r.w.tick();
    assert_eq!(r.card(&clean_note).tier, Tier::Free);
    assert_eq!((r.card(&note).tier, r.card(&note).tainted), (Tier::Delay, true));
    assert_eq!(r.card(&post).tier, Tier::Approval);
}

#[test]
fn a_persons_own_action_goes_at_once_and_a_plain_event_is_no_action() {
    let mut r = rig("h-person");
    let space = r.space.clone();
    let mine = r.w.ada().emit(&space, "from a person", &[], &["do:publish".to_string()], None, None).unwrap();
    let plain = r.w.ada().emit(&space, "no kind", &[], &["hello".to_string()], None, None).unwrap();
    // a do: tag of no declared kind is refused at the call (S5P2-F1)
    assert!(r.w.ada().emit(&space, "unknown kind", &[], &["do:launch".to_string()], None, None).is_err());
    r.w.tick();
    assert_eq!(r.card(&mine.id).state, State::Going);
    let cards = r.w.node.k.cards(r.w.now()).unwrap();
    assert!(cards.iter().all(|c| c.act != plain.id));
}

#[test]
fn the_adapter_acts_only_on_the_nodes_go_and_reads_only_its_outboxs_records() {
    let mut r = rig("h-trust");
    let shot = r.shot();
    let act = r.act(&shot, "publish", "held");
    r.w.tick();
    let card = r.card(&act);
    // a go written around the kernel by another key is a valid event, and nobody acts on it
    let forger = Identity::generate();
    let go = serde_json::to_string(&kernel::Op::Go { act: act.clone(), hold: card.hold.clone(), kind: "publish".into(), inverse: false }).unwrap();
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &go, &[act.clone(), card.hold.clone(), r.outbox.clone()], None, None);
    assert_eq!(r.adapt(), 0);
    assert_eq!(r.card(&act).state, State::Waiting);
    assert!(r.file(&act).is_none());
    // the agent cannot read the outbox's records, nor any other of the kernel's
    let doer = r.w.as_agent("doer");
    let filter = Filter { spaces: vec![KERNEL_SPACE.to_string()], refs: Some(r.outbox.clone()), ..Filter::default() };
    assert!(doer.query(&filter, &kernel::Cursor::default(), 10).is_err());
    // the adapter reads only those naming its outbox
    let session = r.w.node.k.session(r.adapter.clone());
    assert!(session.query(&Filter { spaces: vec![KERNEL_SPACE.to_string()], ..Filter::default() }, &kernel::Cursor::default(), 10).is_err());
    // a done from a key that is not the outbox's adapter is refused
    let doer = r.w.as_agent("doer");
    assert!(doer.done(&r.outbox, &card.hold, true, None, None).is_err());
}

/// An outside whose answer the node refuses (too long), counting how often it was run.
struct Wordy(usize);
impl kernel::adapter::Outside for Wordy {
    fn apply(&mut self, _act: &str, _kind: &str, _body: &[u8], _refs: &[kernel::adapter::Sent]) -> Result<String, String> {
        self.0 += 1;
        Ok("x".repeat(100_000))
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn an_action_whose_done_is_refused_is_not_run_again() {
    let mut r = rig("h-wordy");
    let shot = r.shot();
    let act = r.act(&shot, "note", "hello");
    r.w.tick();
    let session = r.w.node.k.session(r.adapter.clone());
    let mut wordy = Wordy(0);
    assert!(r.follower.step(&session, &mut wordy).is_err(), "the refused done is reported");
    assert_eq!(wordy.0, 1);
    let _ = r.follower.step(&session, &mut wordy);
    assert_eq!(wordy.0, 1, "run once, not again on every step: {act}");
}

/// An outside that succeeds on apply and refuses revert.
struct Sticky;
impl kernel::adapter::Outside for Sticky {
    fn apply(&mut self, act: &str, _kind: &str, _body: &[u8], _refs: &[kernel::adapter::Sent]) -> Result<String, String> {
        Ok(format!("ext-{act}"))
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        Err("already published".into())
    }
}

#[test]
fn a_refused_take_back_does_not_leave_the_card_reverting_for_good() {
    let mut r = rig("h-revert-fail");
    let shot = r.shot();
    let act = r.act(&shot, "note", "cannot unsend");
    r.w.tick();
    let mut sticky = Sticky;
    {
        let session = r.w.node.k.session(r.adapter.clone());
        assert_eq!(r.follower.step(&session, &mut sticky).unwrap(), 1);
    }
    assert_eq!(r.card(&act).state, State::Done);

    r.w.ada().undo(&act).unwrap();
    r.w.tick();
    assert_eq!(r.card(&act).state, State::Reverting);
    {
        let session = r.w.node.k.session(r.adapter.clone());
        assert_eq!(r.follower.step(&session, &mut sticky).unwrap(), 1);
    }
    let card = r.card(&act);
    assert_eq!(card.state, State::RevertFailed, "failed take-back must not stay reverting");
    assert_eq!(serde_json::to_value(card.state).unwrap(), serde_json::json!("revert_failed"));
    assert_eq!(card.error.as_deref(), Some("already published"));
    assert_eq!(card.outside.as_deref(), Some(format!("ext-{act}").as_str()));
}

#[cfg(unix)]
#[test]
fn cards_check_blob_size_before_reading_oversized_body_and_ref_blobs() {
    use std::os::unix::fs::PermissionsExt;

    let mut r = rig("h-blob-size");
    let big = vec![b'x'; kernel::outbox::SHOWN_MAX + 128];
    let big_len = big.len() as u64;
    let body_hash = r.w.node.k.store.put(&big).unwrap();
    let ref_blob = vec![b'y'; kernel::outbox::SHOWN_MAX + 256];
    let ref_len = ref_blob.len() as u64;
    let ref_hash = r.w.node.k.store.put(&ref_blob).unwrap();

    let doer = Identity::generate();
    let board = r.w.board.clone();
    r.w.ada().grant(&doer.id(), What::Write, Some(&board), false).unwrap();
    r.w.ada().grant(&doer.id(), What::Read, Some(&board), false).unwrap();
    r.w.ada().grant(&doer.id(), What::Write, Some(&r.space), false).unwrap();
    let session = r.w.node.k.session(doer);
    let ref_ev = session.emit(&board, ref_blob, &[], &[], None, None).unwrap().id;
    let act = session.emit(&r.space, big, &[ref_ev.clone(), ref_hash.clone()], &["do:post".into()], None, None).unwrap().id;
    r.w.tick();

    // Make the oversized blobs unreadable by open()/read() while keeping metadata stat-able.
    // Checking blob_size before store.get skips reading them and still reports exact byte sizes.
    let blob_path = |hash: &str| r.w.node.k.store.dir.join("blobs").join(&hash[..2]).join(&hash[2..]);
    let body_path = blob_path(&body_hash);
    let ref_path = blob_path(&ref_hash);
    std::fs::set_permissions(&body_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::set_permissions(&ref_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    let card = r.card(&act);

    // Restore permissions before asserting so temp cleanup always succeeds.
    std::fs::set_permissions(&body_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(&ref_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert!(!card.whole && card.text.is_none() && card.size == big_len, "body card: {card:?}");
    assert_eq!(card.refs.len(), 2);
    for referred in &card.refs {
        assert!(!referred.whole && referred.text.is_none() && referred.size == ref_len, "referred blob must report size via metadata without reading: {referred:?}");
    }
}
