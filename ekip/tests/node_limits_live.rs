//! `limits.json` and `live.json` in a node's state folder: the readers and the writer the
//! node, the TUI and `do:configure` depend on.

mod common;
use common::folder;
use kernel::node::{read_limits, read_live, set_limits, LiveSession, NodeLimits};
use kernel::store::Store;

fn store(dir: &std::path::Path) -> Store {
    Store { dir: dir.join("swarm"), state: dir.join("state") }
}

#[test]
fn limits_round_trip_and_absent_is_default() {
    let t = folder("limits-live");
    let s = store(&t);
    assert_eq!(read_limits(&s).unwrap(), NodeLimits::default());
    let want = NodeLimits { max_agents: Some(7), max_running: Some(3), max_mentions: None };
    set_limits(&s, &want).unwrap();
    assert_eq!(read_limits(&s).unwrap(), want);
    assert!(s.state.join("limits.json").is_file());
    assert!(std::fs::read_dir(&s.state).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp")), "no temp file is left behind");
}

#[test]
fn unreadable_limits_are_an_error_not_defaults() {
    let t = folder("limits-live");
    let s = store(&t);
    std::fs::create_dir_all(&s.state).unwrap();
    // A directory where the file should be: a read error other than NotFound must surface.
    std::fs::create_dir(s.state.join("limits.json")).unwrap();
    assert!(read_limits(&s).is_err());
    std::fs::remove_dir(s.state.join("limits.json")).unwrap();
    std::fs::write(s.state.join("limits.json"), b"not json").unwrap();
    assert!(read_limits(&s).is_err());
}

#[test]
fn live_sessions_are_read_and_bad_or_oversized_files_are_empty() {
    let t = folder("limits-live");
    let state = &t;
    assert!(read_live(state).is_empty());
    let one = LiveSession {
        progress: Default::default(),
        budget_estimate: Some(5),
        budget_basis: Default::default(),
        wake: "w1".into(),
        agent: "a1".into(),
        key: "k1".into(),
        label: None,
        body: "scripted".into(),
        opened_at: 42,
        turns: 3,
        tool_calls: 4,
        last_tool: None,
        model: None,
    };
    std::fs::write(state.join("live.json"), serde_json::to_vec(&vec![one.clone()]).unwrap()).unwrap();
    assert_eq!(read_live(state), vec![one.clone()]);
    std::fs::write(state.join("live.json"), b"{nope").unwrap();
    assert!(read_live(state).is_empty());
    // Over the 256 KiB bound it is ignored, just under it is read.
    let mut big = serde_json::to_vec(&vec![one.clone()]).unwrap();
    big.resize(256 << 10, b' ');
    std::fs::write(state.join("live.json"), &big).unwrap();
    assert!(read_live(state).is_empty(), "exactly the bound is refused");
    big.truncate((256 << 10) - 1);
    std::fs::write(state.join("live.json"), &big).unwrap();
    assert_eq!(read_live(state), vec![one]);
}
