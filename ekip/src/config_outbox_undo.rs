//! Undo of a budget or ceiling change when it is not the last one.

use super::*;

struct Swarm {
    folder: PathBuf,
    applier: ConfigApplier,
}

/// Keys of these swarms never go to the user's own state folder.
pub(super) fn scratch_state() {
    kernel::store::set_state_root(&std::env::temp_dir().join(format!("ekip-undo-state-{}", std::process::id())));
}

impl Swarm {
    fn new(name: &str) -> Swarm {
        let folder = std::env::temp_dir().join(format!("ekip-undo-{name}-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        std::fs::create_dir_all(&folder).unwrap();
        scratch_state();
        Kernel::init(&folder, "ada").unwrap();
        let applier = ConfigApplier::new(&folder, Some("ada".to_string()));
        Swarm { folder, applier }
    }
    fn act(n: char) -> String {
        n.to_string().repeat(64)
    }
    /// One change through the outbox, of both.
    fn change(&mut self, n: char, tokens: u64, usd: u64) {
        let op = format!(r#"{{"op":"batch","changes":[{{"op":"set_budget","tokens_per_day":{tokens}}},{{"op":"set_ceiling","usd_per_day":{usd}}}]}}"#);
        self.applier.apply(&Swarm::act(n), KIND, op.as_bytes(), &[]).unwrap();
    }
    fn undo(&mut self, n: char) {
        self.applier.revert(&Swarm::act(n), KIND, None).unwrap();
    }
    /// A person's own change, outside the outbox.
    fn person(&self, tokens: u64, usd: u64) {
        let k = Kernel::open(&self.folder).unwrap();
        let ada = k.session_as("ada").unwrap();
        ada.set_budget(tokens).unwrap();
        ada.set_ceiling(&kernel::meter::Ceiling { per_day: usd * 1_000_000, day_starts: 0, reserve: 0 }).unwrap();
    }
    fn now(&self) -> (Option<u64>, Option<u64>) {
        let k = Kernel::open(&self.folder).unwrap();
        (k.budget().unwrap(), k.ceiling().unwrap().map(|c| c.per_day / 1_000_000))
    }
}

impl Drop for Swarm {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn undoing_an_older_change_leaves_a_newer_one() {
    let mut s = Swarm::new("older");
    s.person(100, 1);
    s.change('a', 200, 2);
    s.change('b', 300, 3);
    s.undo('a');
    assert_eq!(s.now(), (Some(300), Some(3)), "the newer change was overwritten");
    // and the newer one, undone in turn, goes back past the one already undone
    s.undo('b');
    assert_eq!(s.now(), (Some(100), Some(1)));
}

#[test]
fn undoing_the_newest_first_goes_back_one_change_at_a_time() {
    let mut s = Swarm::new("newest");
    s.person(100, 1);
    s.change('a', 200, 2);
    s.change('b', 300, 3);
    s.change('c', 400, 4);
    s.undo('c');
    assert_eq!(s.now(), (Some(300), Some(3)));
    s.undo('b');
    assert_eq!(s.now(), (Some(200), Some(2)));
    s.undo('a');
    assert_eq!(s.now(), (Some(100), Some(1)));
}

#[test]
fn a_persons_later_change_stays_even_when_it_sets_the_same_value() {
    let mut s = Swarm::new("person");
    s.person(100, 1);
    s.change('a', 200, 2);
    s.person(200, 2);
    s.undo('a');
    assert_eq!(s.now(), (Some(200), Some(2)));
}

#[test]
fn a_backup_an_older_build_kept_is_restored() {
    let mut s = Swarm::new("legacy");
    s.person(200, 2);
    let k = Kernel::open(&s.folder).unwrap();
    let bdir = ConfigApplier::backup_dir(&k);
    std::fs::create_dir_all(&bdir).unwrap();
    std::fs::write(bdir.join(format!("{}.budget", Swarm::act('a'))), "100").unwrap();
    std::fs::write(bdir.join(format!("{}.ceiling", Swarm::act('a'))), r#"{"per_day":1000000,"day_starts":0,"reserve":0}"#).unwrap();
    drop(k);
    s.undo('a');
    assert_eq!(s.now(), (Some(100), Some(1)));
}

#[test]
fn undo_brings_back_no_ceiling() {
    let mut s = Swarm::new("none");
    let ceiling = r#"{"op":"set_ceiling","usd_per_day":5.0}"#;
    s.applier.apply(&Swarm::act('a'), KIND, ceiling.as_bytes(), &[]).unwrap();
    assert_eq!(s.now(), (None, Some(5)));
    s.undo('a');
    assert_eq!(s.now(), (None, None), "there was no ceiling before the change");
    let k = Kernel::open(&s.folder).unwrap();
    k.rebuild().unwrap();
    assert_eq!(k.ceiling().unwrap(), None);
    // and one may be set again
    s.applier.apply(&Swarm::act('b'), KIND, ceiling.as_bytes(), &[]).unwrap();
    assert_eq!(s.now(), (None, Some(5)));
}

/// A swarm of an older format, whose log has no record for "no ceiling".
fn older(name: &str) -> (Swarm, PathBuf) {
    use kernel::event::{At, Draft};
    let folder = std::env::temp_dir().join(format!("ekip-undo-{name}-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
    let founder = kernel::Identity::generate();
    let body = kernel::Body::Text(r#"{"op":"root","format":3}"#.into());
    let root = kernel::Event::sign(&founder, Draft { at: At(1, 0), via: None, space: kernel::KERNEL_SPACE.into(), prev: None, refs: vec![], tags: vec![], weight: None, verdict: None, body });
    scratch_state();
    let store = kernel::store::Store::new(kernel::store::dir_in(&folder), &root.id, None).unwrap();
    store.create(&root.id).unwrap();
    store.append(&founder.id(), &[serde_json::to_string(&kernel::Line { event: root, stamp: None }).unwrap()]).unwrap();
    store.save_key("ada", &founder).unwrap();
    (Swarm { applier: ConfigApplier::new(&folder, Some("ada".into())), folder }, store.state.clone())
}

/// 0.2.2's format has no record for it. The undo says so, where it used to say it was done, and
/// what else the batch changed stays as it is: an undo is done whole or not at all.
#[test]
fn in_an_older_swarm_the_undo_of_a_first_ceiling_fails_and_changes_nothing() {
    let (mut s, state) = older("old");
    Kernel::open(&s.folder).unwrap().session_as("ada").unwrap().set_budget(100).unwrap();
    let batch = br#"{"op":"batch","changes":[{"op":"set_budget","tokens_per_day":200},{"op":"set_ceiling","usd_per_day":5.0},{"op":"set_limits","max_agents":7}]}"#;
    s.applier.apply(&Swarm::act('a'), KIND, batch, &[]).unwrap();
    let limits = |s: &Swarm| kernel::node::read_limits(&Kernel::open(&s.folder).unwrap().store).unwrap();
    let changed = limits(&s);
    for _ in 0..2 {
        let said = s.applier.revert(&Swarm::act('a'), KIND, None).unwrap_err();
        assert!(said.contains("the ceiling stays"), "{said}");
        assert_eq!(s.now(), (Some(200), Some(5)), "a failed undo changed part of the batch");
        assert!(limits(&s) == changed, "a failed undo changed the limits");
    }
    // a newer ceiling stays in any case, so nothing stands in the way of the rest
    s.person(300, 9);
    s.undo('a');
    assert_eq!(s.now(), (Some(300), Some(9)));
    assert!(limits(&s) != changed);
    let _ = std::fs::remove_dir_all(&state);
}
