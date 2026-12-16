//! Step 5, part 3: the track record and promotion. Per kind of action, the node counts from
//! the log what went through untouched and what a person cancelled or took back. A kind with a
//! clean record is proposed for the next looser tier; only a person's `promote` loosens it. One
//! no or one undo moves it back a tier at once. A kind with no inverse is never loosened, and
//! taint still raises an action one tier above its kind's.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::adapter::{Files, Follower};
use kernel::holds::{Kind, Reason, Say, State, Tier, PROMOTE_AFTER};
use kernel::outbox::KindCard;
use kernel::{Identity, Rule, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

struct Rig {
    w: World,
    outbox: String,
    space: String,
    adapter: Identity,
    files: Files,
    follower: Follower,
    doer: Identity,
}

fn rig(name: &str) -> Rig {
    let w = world(name);
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    let kinds = vec![Kind { name: "post".into(), tier: Tier::Delay, inverse: true }, Kind { name: "burn".into(), tier: Tier::Free, inverse: false }];
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let doer = Identity::generate();
    w.node.k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    let files = Files::new(&w.dir.join("outside")).unwrap();
    let follower = Follower::new(&outbox, &w.node.k.node());
    drop(ada);
    Rig { w, outbox, space, adapter, files, follower, doer }
}

impl Rig {
    fn act(&mut self, kind: &str) -> String {
        let n = self.w.now();
        self.w.node.k.session(self.doer.clone()).emit(&self.space, format!("{kind} {n}").as_str(), &[], &[format!("do:{kind}")], None, None).unwrap().id
    }
    fn card(&self, act: &str) -> kernel::outbox::Card {
        self.w.node.k.cards(self.w.now()).unwrap().into_iter().find(|c| c.act == act).unwrap()
    }
    fn kind(&self, name: &str) -> KindCard {
        self.w.node.k.kinds(self.w.now()).unwrap().into_iter().find(|k| k.kind == name).unwrap()
    }
    /// An action of `kind` that goes through untouched: answered yes when it waits, done.
    fn through(&mut self, kind: &str) -> String {
        let act = self.act(kind);
        self.w.tick();
        let c = self.card(&act);
        if c.state == State::Waiting {
            self.w.ada().answer(&c.hold, Say::Yes, &c.shown).unwrap();
            self.w.tick();
        }
        let s = self.w.node.k.session(self.adapter.clone());
        self.follower.step(&s, &mut self.files).unwrap();
        assert_eq!(self.card(&act).state, State::Done);
        self.w.advance(1);
        act
    }
}

#[test]
fn a_clean_record_proposes_the_next_tier_and_only_a_person_loosens() {
    let mut r = rig("p-propose");
    assert_eq!(r.kind("post").tier, Tier::Delay);
    assert!(matches!(r.kind("post").why, Reason::Declared));
    for _ in 0..PROMOTE_AFTER - 1 {
        r.through("post");
    }
    assert_eq!(r.kind("post").proposal, None, "not yet");
    r.through("post");
    let k = r.kind("post");
    assert_eq!((k.through, k.cancelled, k.taken_back, k.clean_run), (PROMOTE_AFTER as u64, 0, 0, PROMOTE_AFTER as u64));
    assert_eq!(k.proposal, Some(Tier::Free), "proposed, not done");
    let act = r.act("post");
    r.w.tick();
    assert_eq!(r.card(&act).tier, Tier::Delay, "nothing loosens without a person");
    // an agent cannot promote
    assert!(r.w.node.k.session(r.doer.clone()).promote(&r.outbox, "post", Tier::Free).is_err());
    let promoted = r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();
    let k = r.kind("post");
    assert_eq!(k.tier, Tier::Free);
    assert!(matches!(&k.why, Reason::Promoted { record, .. } if *record == promoted));
    assert_eq!((k.proposal, k.clean_run), (None, 0), "the record starts again at the new tier");
    let act = r.act("post");
    r.w.tick();
    assert_eq!((r.card(&act).tier, r.card(&act).state), (Tier::Free, State::Going));
}

#[test]
fn step_6a_five_clean_actions_propose_and_four_do_not() {
    // the owner's number, while dogfooding
    let mut r = rig("p-five");
    for _ in 0..4 {
        r.through("post");
    }
    assert_eq!((r.kind("post").clean_run, r.kind("post").proposal), (4, None));
    r.through("post");
    assert_eq!((r.kind("post").clean_run, r.kind("post").proposal), (5, Some(Tier::Free)));
}

#[test]
fn one_undo_or_one_no_moves_a_kind_back_one_tier_at_once() {
    let mut r = rig("p-back");
    r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();
    // an undo after it went: taken back, and the kind moves back to delay, with no tap
    let done = r.through("post");
    let undo = r.w.ada().undo(&done).unwrap().id;
    let k = r.kind("post");
    assert_eq!((k.tier, k.taken_back), (Tier::Delay, 1));
    assert!(matches!(&k.why, Reason::MovedBack { record, .. } if *record == undo), "{:?}", k.why);
    let act = r.act("post");
    r.w.tick();
    assert_eq!(r.card(&act).tier, Tier::Delay, "the next action is held at the stricter tier");
    // a no moves it back again, but never past the tier it was declared at
    let c = r.card(&act);
    r.w.ada().answer(&c.hold, Say::No, &c.shown).unwrap();
    let k = r.kind("post");
    assert_eq!((k.tier, k.cancelled), (Tier::Delay, 1), "delay is what post was declared at");
    // an undo before it left counts as a cancel
    r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();
    let early = r.act("post");
    r.w.ada().undo(&early).unwrap();
    r.w.tick();
    assert_eq!(r.kind("post").tier, Tier::Delay);
}

#[test]
fn a_kind_with_no_inverse_is_never_loosened_and_taint_still_raises() {
    let mut r = rig("p-floor");
    assert_eq!(r.kind("burn").tier, Tier::Approval, "no inverse: held, whatever it declares");
    for _ in 0..PROMOTE_AFTER {
        r.through("burn");
    }
    assert_eq!(r.kind("burn").proposal, None);
    assert!(r.w.ada().promote(&r.outbox, "burn", Tier::Delay).is_err());
    // a promote written around the kernel for it is not valid
    let root = r.w.node.k.session_as("ada").unwrap();
    let _ = root;
    let forged = serde_json::to_string(&kernel::Op::Promote { outbox: r.outbox.clone(), kind: "burn".into(), tier: Tier::Free }).unwrap();
    let forger = Identity::generate();
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &forged, std::slice::from_ref(&r.outbox), None, None);
    assert_eq!(r.kind("burn").tier, Tier::Approval);
    // and an agent's forged promote of a kind that has one is not valid either
    let forged = serde_json::to_string(&kernel::Op::Promote { outbox: r.outbox.clone(), kind: "post".into(), tier: Tier::Free }).unwrap();
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, None, &forged, std::slice::from_ref(&r.outbox), None, None);
    assert_eq!(r.kind("post").tier, Tier::Delay);

    // a promoted kind, tainted action: one tier above the kind's
    r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();
    let inbound = Identity::generate();
    r.w.ada().name_adapter(&inbound.id()).unwrap();
    let board = r.w.board.clone();
    r.w.ada().grant(&inbound.id(), What::Write, Some(&board), false).unwrap();
    let report = r.w.node.k.session(inbound).emit(&board, "outside", &[], &[], None, None).unwrap();
    let doer = r.w.node.k.session(r.doer.clone());
    let gives = r.w.ada().grant(&r.doer.id(), What::Read, Some(&board), false).unwrap();
    let _ = gives;
    let _ = doer.fetch(&report.id).unwrap();
    let act = doer.emit(&r.space, "after reading", &[], &["do:post".into()], None, None).unwrap().id;
    r.w.tick();
    assert_eq!(r.card(&act).tier, Tier::Delay);
    let _ = json!({});
}

/// A person declares an outbox's kinds anew: a kind that was final can then be loosened, the
/// record of the other kinds still counts, and nobody but a person who holds root can do it.
#[test]
fn a_person_declares_the_kinds_of_an_outbox_anew() {
    let mut r = rig("p-kinds");
    assert_eq!(r.kind("burn").tier, Tier::Approval, "no inverse: held");
    r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();

    // an agent cannot, through the kernel or around it
    let anew = vec![Kind { name: "post".into(), tier: Tier::Delay, inverse: true }, Kind { name: "burn".into(), tier: Tier::Approval, inverse: true }];
    assert!(r.w.node.k.session(r.doer.clone()).declare_kinds(&r.outbox, &anew).is_err());
    let forged = serde_json::to_string(&kernel::Op::Kinds { outbox: r.outbox.clone(), kinds: anew.clone() }).unwrap();
    forge(&r.w.node.k, &r.doer, KERNEL_SPACE, None, &forged, std::slice::from_ref(&r.outbox), None, None);
    assert!(r.w.ada().promote(&r.outbox, "burn", Tier::Free).is_err(), "a forged declaration changed nothing");

    // a person can: the kind now has an inverse, at the tier declared for it
    r.w.ada().declare_kinds(&r.outbox, &anew).unwrap();
    assert_eq!(r.kind("burn").tier, Tier::Approval);
    assert_eq!(r.kind("post").tier, Tier::Free, "the promote of another kind still counts");
    r.w.ada().promote(&r.outbox, "burn", Tier::Free).unwrap();
    assert_eq!(r.kind("burn").tier, Tier::Free);
    // and it goes without a person
    let act = r.act("burn");
    r.w.tick();
    assert_ne!(r.card(&act).state, State::Waiting, "a kind loosened to free is not held");

    // a list that is not one is refused, and so is an outbox that is not one
    assert!(r.w.ada().declare_kinds(&r.outbox, &[]).is_err());
    let twice = vec![anew[0].clone(), anew[0].clone()];
    assert!(r.w.ada().declare_kinds(&r.outbox, &twice).is_err(), "a label once");
    assert!(r.w.ada().declare_kinds(&r.space, &anew).is_err(), "the space is not the outbox");
    assert_eq!(r.w.node.k.outbox(&r.outbox).unwrap().unwrap().kinds, anew);

    // declared final again: held again, whatever was promoted
    let back = vec![anew[0].clone(), Kind { name: "burn".into(), tier: Tier::Free, inverse: false }];
    r.w.ada().declare_kinds(&r.outbox, &back).unwrap();
    assert_eq!(r.kind("burn").tier, Tier::Approval);
}

/// A tainted writer's action is raised a tier unless all it sends was cleared: admitted (by a
/// gate's check, or a person's sign-off) or written by a person. An action that sends nothing
/// is never cleared, and one item that is not cleared is enough to raise it.
#[test]
fn a_tainted_action_is_not_raised_when_all_it_sends_was_cleared() {
    let mut r = rig("p-cleared");
    r.w.ada().promote(&r.outbox, "post", Tier::Free).unwrap();
    let inbound = Identity::generate();
    r.w.ada().name_adapter(&inbound.id()).unwrap();
    let board = r.w.board.clone();
    r.w.ada().grant(&inbound.id(), What::Write, Some(&board), false).unwrap();
    let report = r.w.node.k.session(inbound).emit(&board, "outside", &[], &[], None, None).unwrap().id;
    r.w.ada().grant(&r.doer.id(), What::Read, Some(&board), false).unwrap();
    r.w.ada().grant(&r.doer.id(), What::Write, Some(&board), false).unwrap();
    let note = r.w.ada().emit(&board, "a person's change", &[], &[], None, None).unwrap().id;
    let post = ["do:post".to_string()];

    let (bare, sends_note, sends_report, own, sends_own, mixed);
    {
        let doer = r.w.node.k.session(r.doer.clone());
        doer.fetch(&report).unwrap();
        bare = doer.emit(&r.space, "sends nothing", &[], &post, None, None).unwrap().id;
        sends_note = doer.emit(&r.space, "sends the person's", std::slice::from_ref(&note), &post, None, None).unwrap().id;
        sends_report = doer.emit(&r.space, "sends the outside report", std::slice::from_ref(&report), &post, None, None).unwrap().id;
        own = doer.emit(&board, "my own, written after reading", &[], &[], None, None).unwrap().id;
        sends_own = doer.emit(&r.space, "sends my own", std::slice::from_ref(&own), &post, None, None).unwrap().id;
        mixed = doer.emit(&r.space, "sends both", &[note.clone(), own.clone()], &post, None, None).unwrap().id;
    }
    r.w.tick();
    assert_eq!(r.card(&bare).tier, Tier::Delay, "nothing sent: nothing cleared it");
    assert_eq!(r.card(&sends_note).tier, Tier::Free, "all it sends is a person's");
    assert_eq!(r.card(&sends_report).tier, Tier::Delay, "it sends outside text");
    assert_eq!(r.card(&sends_own).tier, Tier::Delay, "it sends what a tainted session wrote");
    assert_eq!(r.card(&mixed).tier, Tier::Delay, "one item not cleared is enough");

    // a person signs the agent's item off: an action that sends it is then cleared
    r.w.ada().admit(&own, false).unwrap();
    let after = {
        let doer = r.w.node.k.session(r.doer.clone());
        doer.fetch(&report).unwrap();
        doer.emit(&r.space, "sends my own, signed off", std::slice::from_ref(&own), &post, None, None).unwrap().id
    };
    r.w.tick();
    assert!(r.card(&after).tainted, "the action is still a tainted session's");
    assert_eq!(r.card(&after).tier, Tier::Free);
}

#[test]
fn a_no_and_an_undo_of_the_same_action_move_a_kind_back_only_once() {
    let w = world("p-no-and-undo");
    let ada = w.ada();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    // declared at Approval (with inverse), then loosened two steps to Free
    let kinds = vec![Kind { name: "post".into(), tier: Tier::Approval, inverse: true }];
    let outbox = ada.declare_outbox(&space, &adapter.id(), &kinds).unwrap();
    ada.grant(&adapter.id(), What::Read, Some(&space), false).unwrap();
    let doer = Identity::generate();
    w.node.k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    ada.promote(&outbox, "post", Tier::Delay).unwrap();
    ada.promote(&outbox, "post", Tier::Free).unwrap();
    drop(ada);
    let mut r = Rig {
        w,
        outbox,
        space,
        adapter,
        files: Files::new(&common::folder("p-no-and-undo-out")).unwrap(),
        follower: Follower::new("", ""),
        doer,
    };
    r.follower = Follower::new(&r.outbox, &r.w.node.k.node());
    assert_eq!(r.kind("post").tier, Tier::Free);

    // emit one action while promoted to Delay (so it waits for answer/undo)
    // first move to Delay by emitting a tainted or waiting action? Simpler: promote only to Delay?
    // Wait: at Free, a clean action goes immediately; a tainted action is raised to Delay so it waits!
    let inbound = Identity::generate();
    r.w.ada().name_adapter(&inbound.id()).unwrap();
    let board = r.w.board.clone();
    r.w.ada().grant(&inbound.id(), What::Write, Some(&board), false).unwrap();
    let report = r.w.node.k.session(inbound).emit(&board, "outside", &[], &[], None, None).unwrap().id;
    r.w.ada().grant(&r.doer.id(), What::Read, Some(&board), false).unwrap();
    let act = {
        let s = r.w.node.k.session(r.doer.clone());
        s.fetch(&report).unwrap();
        s.emit(&r.space, "tainted post", &[], &["do:post".into()], None, None).unwrap().id
    };
    r.w.tick();
    let card = r.card(&act);
    assert_eq!((card.tier, card.state), (Tier::Delay, State::Waiting));

    // answer no AND undo the same action: kind should move back from Free to Delay (once), not to Approval (twice)
    r.w.ada().answer(&card.hold, Say::No, &card.shown).unwrap();
    r.w.ada().undo(&act).unwrap();
    assert_eq!(r.kind("post").tier, Tier::Delay, "no + undo on one action must move back one tier, not two");
}

/// An outside that fails on apply.
struct FailingOutside;
impl kernel::adapter::Outside for FailingOutside {
    fn apply(&mut self, _act: &str, _kind: &str, _body: &[u8], _refs: &[kernel::adapter::Sent]) -> Result<String, String> {
        Err("upstream 500".into())
    }
    fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_failed_action_resets_a_kinds_clean_run() {
    let mut r = rig("p-fail-reset");
    for _ in 0..(PROMOTE_AFTER - 1) {
        r.through("post");
    }
    assert_eq!((r.kind("post").clean_run, r.kind("post").proposal), ((PROMOTE_AFTER - 1) as u64, None));

    // one action fails at the adapter
    let failed = r.act("post");
    r.w.tick();
    let c = r.card(&failed);
    r.w.ada().answer(&c.hold, Say::Yes, &c.shown).unwrap();
    r.w.tick();
    let s = r.w.node.k.session(r.adapter.clone());
    let mut fail = FailingOutside;
    assert_eq!(r.follower.step(&s, &mut fail).unwrap(), 1);
    assert_eq!(r.card(&failed).state, State::Failed);

    assert_eq!(r.kind("post").clean_run, 0, "a failed action resets the clean run");
    // one more success after the failure gives clean_run = 1, not PROMOTE_AFTER
    r.through("post");
    assert_eq!((r.kind("post").clean_run, r.kind("post").proposal), (1, None));
}

#[test]
fn a_persons_own_actions_do_not_count_toward_clean_run() {
    let mut r = rig("p-person-clean-run");
    for i in 0..PROMOTE_AFTER {
        let act = r
            .w
            .ada()
            .emit(&r.space, format!("person post {i}").as_str(), &[], &["do:post".into()], None, None)
            .unwrap()
            .id;
        r.w.tick();
        let s = r.w.node.k.session(r.adapter.clone());
        r.follower.step(&s, &mut r.files).unwrap();
        assert_eq!(r.card(&act).state, State::Done);
        r.w.advance(1);
    }
    let k = r.kind("post");
    assert_eq!(k.through, PROMOTE_AFTER as u64, "person actions still count in through");
    assert_eq!((k.clean_run, k.proposal), (0, None), "a person's own actions must not earn a promotion proposal");
    // an agent's action still increments clean_run normally
    r.through("post");
    assert_eq!((r.kind("post").clean_run, r.kind("post").proposal), (1, None));
}

#[test]
fn cli_promote_without_to_distinguishes_non_person_from_unproposed_person() {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("promote-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (dir, state) = (base.join("swarm"), base.join("state"));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ekip")).args(args).current_dir(&dir).env("EKIP_STATE", &state).env_remove("EKIP_TOOLS").output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    assert!(run(&["init", "--as", "ada"]).0);
    assert!(run(&["outbox", "out", "--kind", "post=approval", "--as", "ada"]).0);
    let swarm_dir = dir.join(".ekip");
    let root = kernel::store::root_of(&swarm_dir).unwrap();
    let k = kernel::Kernel::open_with(&swarm_dir, kernel::Setup { state: Some(state.join(root)), ..Default::default() }).unwrap();
    k.store.save_key("worker", &Identity::generate()).unwrap();
    let bob = Identity::generate();
    k.store.save_key("bob", &bob).unwrap();
    k.session_as("ada").unwrap().name_person(&bob.id()).unwrap();

    // Non-person with no --to on an unproposed kind gets the non-person authority error, not "name one with --to".
    let (ok, said) = run(&["promote", "out", "post", "--as", "worker"]);
    assert!(!ok, "{said}");
    assert!(said.contains("only a person loosens a kind of action"), "expected non-person error, got: {said}");

    // Person without root grant with no --to also gets the root-grant error, not "name one with --to".
    let (ok, said) = run(&["promote", "out", "post", "--as", "bob"]);
    assert!(!ok, "{said}");
    assert!(said.contains("loosening takes a root grant"), "expected root-grant error, got: {said}");

    // Person with root and no --to on an unproposed kind still gets the proposal / --to hint.
    let (ok, said) = run(&["promote", "out", "post", "--as", "ada"]);
    assert!(!ok, "{said}");
    assert!(said.contains("not proposed for a looser tier yet") && said.contains("--to"), "expected proposal hint for person, got: {said}");
}
