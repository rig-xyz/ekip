//! Repro for 0.2.1 command watch defect (`ekip/src/watch.rs:623-631, 711`):
//! `PipeBuf::start` drops `pipe.take(HASH_MAX + 1)` immediately after reading `HASH_MAX + 1`
//! bytes, closing the pipe's read end while the watched command is still writing. A healthy
//! command that writes more than `HASH_MAX` (4 MiB) to stdout is killed by `SIGPIPE` and
//! recorded with `exit_code == -1` instead of its real exit code `0` with `truncated == true`.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use serde_json::Value;
use std::time::{Duration, Instant};
use world::*;

fn run_due_cmd(w: &mut World) {
    let _ = w.tick();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(15));
        let next = w.tick();
        if next.is_none_or(|at| at > w.now() + 50) {
            break;
        }
    }
}

#[test]
fn cmd_watch_output_over_hash_max_must_not_kill_command_with_sigpipe() {
    let mut w = world_with("repro-021-2", Tuning::default());
    let work = folder("repro-021-2-work");
    let big = work.join("big.log");
    // 5 MiB (> HASH_MAX = 4 MiB) of plain ASCII text.
    let bytes = vec![b'a'; kernel::watch::HASH_MAX as usize + 1_024 * 1_024];
    std::fs::write(&big, &bytes).unwrap();

    kernel::watch::add_cmd(
        &w.node.k,
        "ada",
        vec!["/bin/cat".into(), big.to_string_lossy().into_owned()],
        &work,
        &w.board,
        5_000,
        5_000,
    )
    .unwrap();

    run_due_cmd(&mut w);

    let evs = all(&w.ada(), &within(&w.board));
    assert_eq!(evs.len(), 1, "expected 1 initial cmd event");
    assert_eq!(evs[0].event.tags, vec!["cmd", "initial"]);

    // Fetch full text (event > INLINE_MAX is stored as a blob).
    let raw = match &evs[0].event.body {
        kernel::Body::Text(t) => t.clone(),
        kernel::Body::Blob(bref) => {
            let blob = w.node.k.store.get(&bref.blob).unwrap().unwrap();
            String::from_utf8(blob).unwrap()
        }
    };
    let body: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(body["truncated"], Value::Bool(true), "output over HASH_MAX should be marked truncated: {body}");
    assert_eq!(
        body["exit_code"].as_i64(),
        Some(0),
        "/bin/cat on a readable 5 MiB file must exit 0, not be killed by SIGPIPE (exit_code -1): exit_code={:?}",
        body["exit_code"]
    );
}
