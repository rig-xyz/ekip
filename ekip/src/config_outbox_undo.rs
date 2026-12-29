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

/// Bodies that run `/usr/bin/true` open, by name, and the limits of a swarm.
fn with_bodies(name: &str, names: &[&str]) -> Swarm {
    let s = Swarm::new(name);
    let k = Kernel::open(&s.folder).unwrap();
    let mut spec = Spec::command(vec!["/usr/bin/true".into()], BTreeMap::new());
    spec.habitat = Some(body::Profile::Open);
    body::set_bodies(&k.store, &names.iter().map(|n| (n.to_string(), spec.clone())).collect()).unwrap();
    s
}

impl Swarm {
    fn apply(&mut self, n: char, op: &str) {
        self.applier.apply(&Swarm::act(n), KIND, op.as_bytes(), &[]).unwrap();
    }
    fn refused(&mut self, n: char) -> String {
        self.applier.revert(&Swarm::act(n), KIND, None).unwrap_err()
    }
    fn bodies(&self) -> BTreeMap<String, Spec> {
        body::bodies(&Kernel::open(&self.folder).unwrap().store).unwrap()
    }
    /// A person's own change of a body, as `ekip body` writes it.
    fn edit(&self, name: &str, f: impl FnOnce(&mut Spec)) {
        let mut all = self.bodies();
        f(all.entry(name.into()).or_insert_with(|| Spec::command(vec!["/usr/bin/true".into()], BTreeMap::new())));
        body::set_bodies(&Kernel::open(&self.folder).unwrap().store, &all).unwrap();
    }
    fn limits(&self) -> kernel::node::NodeLimits {
        kernel::node::read_limits(&Kernel::open(&self.folder).unwrap().store).unwrap()
    }
    fn limit(&self, f: impl FnOnce(&mut kernel::node::NodeLimits)) {
        let mut limits = self.limits();
        f(&mut limits);
        kernel::node::set_limits(&Kernel::open(&self.folder).unwrap().store, &limits).unwrap();
    }
}

/// Undo takes back the request's change, not what a person did to that body afterwards: a body
/// sealed since does not run open again. The undo is refused, whole: what else the request
/// changed stays too.
#[test]
fn undo_of_a_body_change_is_refused_after_a_persons_later_seal() {
    let mut s = with_bodies("seal-later", &["worker"]);
    let was = s.bodies();
    let op = r#"{"op":"batch","changes":[{"op":"set_body","body":"worker","turns":7},{"op":"set_limits","max_agents":7},{"op":"set_ceiling","usd_per_day":5}]}"#;
    // the control: with nothing changed since, undo takes all of it back
    s.apply('a', op);
    s.undo('a');
    assert!(s.bodies() == was && s.limits() == Default::default() && s.now() == (None, None));

    s.apply('b', op);
    s.edit("worker", |spec| spec.habitat = Some(body::Profile::Sealed));
    let sealed = s.bodies();
    for _ in 0..2 {
        let said = s.refused('b');
        assert!(said.contains("\"worker\" was changed after this request") && said.contains("Nothing"), "{said}");
        assert!(s.bodies() == sealed, "the undo changed a body");
        assert_eq!((s.limits().max_agents, s.now()), (Some(7), (None, Some(5))), "a refused undo changed part of the batch");
    }
}

/// A person's later change of another body, or a body they added or removed, is no conflict, and
/// it stays.
#[test]
fn undo_of_a_body_change_leaves_the_other_bodies() {
    let mut s = with_bodies("others", &["worker", "other", "gone"]);
    s.apply('a', r#"{"op":"set_body","body":"worker","turns":7}"#);
    s.edit("other", |spec| spec.habitat = Some(body::Profile::Sealed));
    s.edit("new", |spec| spec.caps.turns = Some(3));
    let mut want = s.bodies();
    want.remove("gone");
    body::set_bodies(&Kernel::open(&s.folder).unwrap().store, &want).unwrap();
    want.get_mut("worker").unwrap().caps.turns = None;
    s.undo('a');
    assert!(s.bodies() == want);
}

/// Two requests on one body are taken back newest first. The older one alone is not: the newer
/// one was made on top of it. The adapter is asked for the older one twice here, to show that a
/// refusal changes nothing it needs; a person has one undo of a request
/// (`tests/open_configure.rs`).
#[test]
fn two_requests_on_one_body_are_undone_newest_first() {
    let mut s = with_bodies("stacked", &["worker"]);
    let was = s.bodies();
    s.apply('a', r#"{"op":"set_body","body":"worker","turns":7}"#);
    s.apply('b', r#"{"op":"set_body","body":"worker","tokens":9000}"#);
    let both = s.bodies();
    s.refused('a');
    assert!(s.bodies() == both);
    s.undo('b');
    s.undo('a');
    assert!(s.bodies() == was);
}

/// The same for the limits, each by itself.
#[test]
fn undo_of_a_limit_leaves_a_persons_later_limit() {
    let mut s = Swarm::new("limits");
    s.limit(|l| (l.max_agents, l.max_running) = (Some(20), Some(8)));
    s.apply('a', r#"{"op":"set_limits","max_agents":40}"#);
    s.limit(|l| l.max_running = Some(2));
    s.undo('a');
    assert_eq!((s.limits().max_agents, s.limits().max_running), (Some(20), Some(2)), "the other limit was changed");
    s.apply('b', r#"{"op":"set_limits","max_agents":40}"#);
    s.limit(|l| l.max_agents = Some(5));
    let said = s.refused('b');
    assert!(said.contains("max_agents was changed after"), "{said}");
    assert_eq!(s.limits().max_agents, Some(5));
}

/// A backup of an older build says what was there before, and not what the request made of it:
/// a later change cannot be told from the request's own, so nothing is restored over either.
#[test]
fn a_backup_of_an_older_build_restores_no_body_and_no_limit() {
    let mut s = with_bodies("legacy-bodies", &["worker"]);
    let applied = format!("{}.applied", Swarm::act('a'));
    let bdir = ConfigApplier::backup_dir(&Kernel::open(&s.folder).unwrap());
    s.apply('a', r#"{"op":"set_body","body":"worker","turns":7}"#);
    std::fs::remove_file(bdir.join(&applied)).unwrap();
    s.edit("worker", |spec| spec.habitat = Some(body::Profile::Sealed));
    let sealed = s.bodies();
    assert!(s.refused('a').contains("an older ekip"));
    assert!(s.bodies() == sealed);
    s.apply('a', r#"{"op":"set_limits","max_agents":40}"#);
    std::fs::remove_file(bdir.join(&applied)).unwrap();
    std::fs::remove_file(bdir.join(Swarm::act('a'))).unwrap();
    assert!(s.refused('a').contains("an older ekip"));
    // back as it was by a person's hand: nothing is left to undo
    s.limit(|l| l.max_agents = None);
    s.undo('a');
}

/// An action run again, after a crash took its "done", changes nothing more, and its undo still
/// goes back to what was there before the first run.
#[test]
fn a_request_run_twice_is_undone_whole() {
    let mut s = with_bodies("twice", &["worker"]);
    let was = s.bodies();
    let op = r#"{"op":"batch","changes":[{"op":"set_body","body":"worker","turns":7},{"op":"set_limits","max_agents":7}]}"#;
    s.apply('a', op);
    let once = s.bodies();
    s.apply('a', op);
    assert!(s.bodies() == once && s.limits().max_agents == Some(7));
    s.undo('a');
    assert!(s.bodies() == was && s.limits() == Default::default());
}

/// Two requests for one limit, as (before, first, second), values that repeat included. Undoing
/// the older one first is refused, and undoing the newer one goes back to what it found: never
/// is an undo said to be done whose value a later undo brings back.
#[test]
fn requests_for_one_limit_are_undone_newest_first_even_when_values_repeat() {
    for (i, (start, first, second)) in [(5, 40, 5), (5, 40, 40), (5, 40, 7), (5, 5, 40)].into_iter().enumerate() {
        let mut s = Swarm::new(&format!("repeat-{i}"));
        let ask = |n: usize| format!(r#"{{"op":"set_limits","max_agents":{n}}}"#);
        s.limit(|l| l.max_agents = Some(start));
        s.apply('a', &ask(first));
        s.apply('b', &ask(second));
        if first == start {
            // the older one changed nothing, so its undo has nothing to do in either order
            s.undo('a');
            s.undo('b');
            assert_eq!(s.limits().max_agents, Some(start));
            continue;
        }
        let said = s.refused('a');
        assert!(said.contains("asked for the limit max_agents too") && said.contains("newest first"), "{start} {first} {second}: {said}");
        assert_eq!(s.limits().max_agents, Some(second), "a refused undo changed the limit");
        s.undo('b');
        assert_eq!(s.limits().max_agents, Some(first));
        s.undo('a');
        assert_eq!(s.limits().max_agents, Some(start), "{start} {first} {second}");
    }
}

/// The same for bodies: one changed and changed back, and one added and then changed.
#[test]
fn requests_for_one_body_are_undone_newest_first_even_when_values_repeat() {
    let mut s = with_bodies("repeat-body", &["worker", "other"]);
    s.edit("worker", |spec| spec.caps.turns = Some(5));
    let was = s.bodies();
    s.apply('a', r#"{"op":"set_body","body":"worker","turns":40}"#);
    s.apply('b', r#"{"op":"batch","changes":[{"op":"set_body","body":"worker","turns":5},{"op":"set_limits","max_agents":7}]}"#);
    assert!(s.bodies() == was);
    let said = s.refused('a');
    assert!(said.contains("asked for the body \"worker\" too"), "{said}");
    // a later request for something else is no obstacle
    s.apply('c', r#"{"op":"set_body","body":"other","turns":3}"#);
    s.undo('b');
    assert_eq!(s.bodies()["worker"].caps.turns, Some(40));
    s.undo('a');
    assert_eq!(s.bodies()["worker"].caps.turns, Some(5));
    s.undo('c');
    assert!(s.bodies() == was && s.limits() == Default::default());
}

/// Nor does a request an older build applied slip past a later one, when the later one set the
/// value back.
#[test]
fn an_older_builds_request_is_not_undone_before_a_later_one() {
    let mut s = Swarm::new("legacy-order");
    s.limit(|l| l.max_agents = Some(5));
    s.apply('a', r#"{"op":"set_limits","max_agents":40}"#);
    let bdir = ConfigApplier::backup_dir(&Kernel::open(&s.folder).unwrap());
    std::fs::remove_file(bdir.join(format!("{}.applied", Swarm::act('a')))).unwrap();
    s.apply('b', r#"{"op":"set_limits","max_agents":5}"#);
    assert!(s.refused('a').contains("newest first"));
    assert_eq!(s.limits().max_agents, Some(5));
}

/// A request run again keeps its place among the others.
#[test]
fn a_request_run_twice_keeps_its_place() {
    let mut s = Swarm::new("place");
    s.limit(|l| l.max_agents = Some(5));
    s.apply('a', r#"{"op":"set_limits","max_agents":40}"#);
    s.apply('a', r#"{"op":"set_limits","max_agents":40}"#);
    s.apply('b', r#"{"op":"set_limits","max_agents":5}"#);
    s.refused('a');
    s.undo('b');
    s.undo('a');
    assert_eq!(s.limits().max_agents, Some(5));
}
