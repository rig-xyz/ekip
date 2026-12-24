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
