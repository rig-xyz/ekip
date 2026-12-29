//! Repro (holds sweep, 4): a `configure` batch is applied step by step, and a budget or
//! ceiling step writes its record to the log at once. When a later step of the same batch is
//! refused, `apply` reports the action failed, yet the budget it changed stays changed, with
//! no backup kept: the action reads Failed, it cannot be taken back, and the swarm's budget is
//! not what it was.
//!
//! Invariant: an action the adapter reports failed changed nothing outside (a batch applies
//! whole or not at all).

use super::*;

#[test]
fn a_batch_refused_at_a_later_step_leaves_the_budget_as_it_was() {
    let folder = std::env::temp_dir().join(format!("ekip-repro-holds-4-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
    std::fs::create_dir_all(&folder).unwrap();
    undo_order::scratch_state();
    let k = Kernel::init(&folder, "ada").unwrap();
    k.session_as("ada").unwrap().set_budget(1_000).unwrap();
    assert_eq!(k.budget().unwrap(), Some(1_000));
    drop(k);

    let mut applier = ConfigApplier::new(&folder, Some("ada".to_string()));
    let act = "a".repeat(64);
    let batch = r#"{"op":"batch","changes":[{"op":"set_budget","tokens_per_day":5000},{"op":"set_limits","max_agents":9999}]}"#;
    let said = applier.apply(&act, KIND, batch.as_bytes(), &[]);

    let k = Kernel::open(&folder).unwrap();
    let budget = k.budget().unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(said.is_err(), "the second step is out of range, so the batch fails: {said:?}");
    assert_eq!(budget, Some(1_000), "a batch that failed left the budget changed");
}

/// A value the log refuses (a ceiling or a budget past what a record holds, or a ceiling of less
/// than a millionth of a dollar) leaves nothing of its batch, whatever comes before it: the
/// budget, the ceiling, the limits are as they were.
#[test]
fn a_batch_refused_by_the_log_leaves_the_budget_and_ceiling_as_they_were() {
    let cases = [
        ("control", r#"{"op":"set_budget","tokens_per_day":5000},{"op":"set_ceiling","usd_per_day":0}"#),
        ("ceiling too large", r#"{"op":"set_budget","tokens_per_day":5000},{"op":"set_ceiling","usd_per_day":1e10}"#),
        ("ceiling too small", r#"{"op":"set_budget","tokens_per_day":5000},{"op":"set_ceiling","usd_per_day":1e-7}"#),
        ("a limit first", r#"{"op":"set_limits","max_agents":7},{"op":"set_ceiling","usd_per_day":1e300}"#),
        ("budget too large", r#"{"op":"set_ceiling","usd_per_day":5},{"op":"set_budget","tokens_per_day":10000000000000000}"#),
    ];
    let mut wrong = Vec::new();
    for (i, (name, changes)) in cases.iter().enumerate() {
        let folder = std::env::temp_dir().join(format!("ekip-repro-live-{i}-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        std::fs::create_dir_all(&folder).unwrap();
        undo_order::scratch_state();
        let k = Kernel::init(&folder, "ada").unwrap();
        k.session_as("ada").unwrap().set_budget(1_000).unwrap();
        drop(k);

        let mut applier = ConfigApplier::new(&folder, Some("ada".to_string()));
        let batch = format!(r#"{{"op":"batch","changes":[{changes}]}}"#);
        let said = applier.apply(&"a".repeat(64), KIND, batch.as_bytes(), &[]);

        let k = Kernel::open(&folder).unwrap();
        let now = (k.budget().unwrap(), k.ceiling().unwrap().map(|c| c.per_day));
        assert_eq!(kernel::node::read_limits(&k.store).unwrap(), Default::default(), "{name}");
        assert!(!ConfigApplier::backup_dir(&k).exists(), "{name}: something is kept to undo");
        let _ = std::fs::remove_dir_all(&folder);
        assert!(said.is_err(), "{name}: {said:?}");
        if now != (Some(1_000), None) {
            wrong.push(format!("{name}: (budget, ceiling) = {now:?}"));
        }
    }
    assert!(wrong.is_empty(), "a refused batch changed a limit: {wrong:?}");
}

/// Nor does one refused for who asks: the key the node changes spending with holds no root grant.
#[test]
fn a_batch_the_nodes_person_may_not_make_changes_nothing() {
    let folder = std::env::temp_dir().join(format!("ekip-repro-no-root-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
    std::fs::create_dir_all(&folder).unwrap();
    undo_order::scratch_state();
    let k = Kernel::init(&folder, "ada").unwrap();
    let bea = kernel::Identity::generate();
    k.store.save_key("bea", &bea).unwrap();
    k.session_as("ada").unwrap().name_person(&bea.id()).unwrap();
    drop(k);
    let batch = br#"{"op":"batch","changes":[{"op":"set_limits","max_agents":7},{"op":"set_budget","tokens_per_day":5000}]}"#;
    let said = ConfigApplier::new(&folder, Some("bea".into())).apply(&"a".repeat(64), KIND, batch, &[]);
    let k = Kernel::open(&folder).unwrap();
    let now = (k.budget().unwrap(), kernel::node::read_limits(&k.store).unwrap());
    let _ = std::fs::remove_dir_all(&folder);
    assert!(said.is_err(), "{said:?}");
    assert_eq!(now, (None, Default::default()));
}
