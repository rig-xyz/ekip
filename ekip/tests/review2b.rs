//! The outside review of step 2b (commit e28cb11): one or more tests for each of its items,
//! named `fN_...` after the review's numbers. Those written before any fix failed against
//! that commit; the README says which. Bodies are separate processes in sealed habitats, as
//! in `sealed.rs` and `acp.rs`.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use common::*;
use kernel::agent::How;
use kernel::body::{Limits, Profile, Spec};
use kernel::node::Note;
use kernel::Filter;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}

fn fake(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string()], ..Spec::default() }
}

fn one(name: &str, body: &str, spec: Spec) -> Bench {
    bench(name, Profile::Sealed, &BTreeMap::from([(body.to_string(), spec)]))
}

/// A folder outside every habitat, standing in for one of the owner's.
fn outside(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn cannot_run(b: &Bench, word: &str) -> bool {
    b.notes().iter().any(|n| matches!(n, Note::CannotRun { why, .. } if why.contains(word)))
}

fn closed(b: &Bench) -> Vec<(How, String)> {
    b.notes().into_iter().filter_map(|n| if let Note::Closed { how, detail, .. } = n { Some((how, detail)) } else { None }).collect()
}

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        kernel::Body::Text(text) => text.clone(),
        kernel::Body::Blob(_) => panic!("a blob"),
    }
}

/// Every file under a folder, with its bytes.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => out.extend(files_under(&path)),
            Ok(meta) if meta.is_file() => out.push((path.clone(), std::fs::read(&path).unwrap_or_default())),
            _ => {}
        }
    }
    out
}

fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

// ---------------------------------------------------------------- F1: links in a habitat

#[test]
fn f1_the_node_follows_no_link_a_body_left_where_a_secret_file_goes() {
    let theirs = outside("f1-link");
    std::fs::write(theirs.join("auth.json"), b"the owner's own sign-in").unwrap();
    let spec = Spec { secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]), ..scripted("prober") };
    let b = one("r2b-f1-link", "prober", spec);
    b.cli.store.save_secret("sign-in", b"a-credential-of-the-test").unwrap();
    // first session: the body takes the folder its credential is in away, and puts a link to
    // a folder of the owner's in its place
    let seed = json!({ "again": true, "try": [{ "name": "swap", "swap": ".harness", "with": theirs }] }).to_string();
    let agent = b.spawn("pry", "prober", &seed);
    b.run(1);
    assert!(b.probed(&agent)["swap"].0, "the body could not even plant the link: {:?}", b.probed(&agent));
    // the session is over, and the node tidied up: it did not delete through the link
    assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"the owner's own sign-in", "the node deleted a file of the owner's through a link");
    // the next wake: the credential is not written through the link either
    b.mention(&agent);
    b.advance(SETTLE);
    until("the node refuses to hand the credential over", || cannot_run(&b, "link"));
    assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"the owner's own sign-in", "the node wrote the credential through a link");
    assert_eq!(b.sessions().len(), 1, "no second session was opened");
}

#[test]
fn f1_the_last_part_of_a_secret_path_is_not_followed_either() {
    let theirs = outside("f1-last");
    std::fs::write(theirs.join("target.json"), b"the owner's own file").unwrap();
    let spec = Spec { secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]), ..scripted("prober") };
    let b = one("r2b-f1-last", "prober", spec);
    b.cli.store.save_secret("sign-in", b"a-credential-of-the-test").unwrap();
    // the file itself is replaced by a link to a file of the owner's
    let seed = json!({ "again": true, "try": [{ "name": "swap", "swap": ".harness/auth.json", "with": theirs.join("target.json") }] }).to_string();
    let agent = b.spawn("pry", "prober", &seed);
    b.run(1);
    assert!(b.probed(&agent)["swap"].0);
    assert_eq!(std::fs::read(theirs.join("target.json")).unwrap(), b"the owner's own file");
    // the next wake removes the link, not what it points at, and writes a file of its own
    b.mention(&agent);
    b.run(2);
    assert_eq!(std::fs::read(theirs.join("target.json")).unwrap(), b"the owner's own file", "the credential went through the link");
    assert!(!b.habitat(&agent).join(".harness").join("auth.json").exists(), "and it is gone after the session");
}

#[test]
fn f1_a_secret_already_written_is_removed_when_a_later_one_fails() {
    let spec = Spec { secret_files: BTreeMap::from([("a/first.json".to_string(), "kept".to_string()), ("b/second.json".to_string(), "missing".to_string())]), ..scripted("idle") };
    let b = one("r2b-f1-partial", "idle", spec);
    b.cli.store.save_secret("kept", b"a-credential-of-the-test").unwrap();
    let agent = b.spawn("ida", "idle", "");
    b.advance(SETTLE);
    until("the node names the missing secret", || cannot_run(&b, "no secret named \"missing\""));
    assert!(!b.habitat(&agent).join("a").join("first.json").exists(), "the first credential was left in the habitat of a body that never ran");
}

#[test]
fn f1_what_a_killed_node_left_in_a_habitat_is_swept_when_a_node_starts() {
    let spec = Spec { secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]), ..scripted("idle") };
    let mut left = PathBuf::new();
    let b = bench_after("r2b-f1-sweep", Profile::Sealed, &BTreeMap::from([("idle".to_string(), spec)]), |_| None, |k| {
        // as a node that was killed mid-session would have left it
        let habitat = k.store.habitats().join("0123456789abcdef");
        std::fs::create_dir_all(habitat.join(".harness")).unwrap();
        left = habitat.join(".harness").join("auth.json");
        std::fs::write(&left, b"a-credential-of-the-test").unwrap();
        std::fs::write(habitat.join("notes.txt"), b"the agent's own").unwrap();
    });
    b.advance(SETTLE);
    assert!(!left.exists(), "a credential a killed node left behind is still in the habitat");
    assert!(left.parent().unwrap().parent().unwrap().join("notes.txt").exists(), "and nothing else was touched");
}

#[test]
fn f1_a_habitat_replaced_by_a_link_is_not_sealed_around_what_it_points_at() {
    // not in the review: found while fixing it. A body can take its own folder away and put a
    // link there; a node that resolved it would seal the next session around the target.
    let theirs = outside("f1-habitat");
    std::fs::write(theirs.join("private.txt"), b"the owner's own").unwrap();
    // a seed cannot name the agent's folder before the agent exists: `$HOME` stands for it
    let b = one("r2b-f1-habitat", "prober", scripted("prober"));
    let seed = json!({ "again": true, "quiet": true,
        "try": [{ "name": "swap", "swap": "$HOME", "with": theirs }],
        "then": [{ "name": "write here", "write": "planted-here.txt" }, { "name": "read", "read": theirs.join("private.txt") }] })
    .to_string();
    let agent = b.spawn("pry", "prober", &seed);
    b.run(1);
    // since the fix the sandbox does not let a body remove its own folder; the node's own
    // refusal of a link there is the next test
    let swapped = std::fs::symlink_metadata(b.habitat(&agent)).is_ok_and(|meta| meta.file_type().is_symlink());
    assert!(!swapped, "a sealed body replaced its habitat by a link");
    b.mention(&agent);
    b.run(2);
    assert!(!theirs.join("planted-here.txt").exists(), "a session ran in the folder the link points at");
    assert_eq!(files_under(&theirs).len(), 1);
}

#[test]
fn f1_the_node_makes_no_habitat_through_a_link_whoever_left_it() {
    // the same, without relying on the sandbox to stop the swap: the link is there before
    // the agent's first session, as a process that outlived an earlier one could leave it
    let theirs = outside("f1-habitat-node");
    for profile in [Profile::Sealed, Profile::Plain] {
        let b = bench(&format!("r2b-f1-node-{profile:?}"), profile, &BTreeMap::from([("prober".to_string(), scripted("prober"))]));
        let agent = b.spawn("pry", "prober", &json!({ "try": [{ "name": "write here", "write": "planted-here.txt" }] }).to_string());
        std::fs::create_dir_all(b.cli.store.habitats()).unwrap();
        std::os::unix::fs::symlink(&theirs, b.habitat(&agent)).unwrap();
        b.advance(SETTLE);
        until("the node refuses a habitat that is a link", || cannot_run(&b, "link"));
        assert!(b.sessions().is_empty() && files_under(&theirs).is_empty(), "{profile:?}");
    }
}

// ---------------------------------------------------------------- F2: terminals, semaphores, notifications

extern "C" {
    fn notify_register_plain(name: *const libc::c_char, token: *mut libc::c_int) -> u32;
    fn notify_get_state(token: libc::c_int, state: *mut u64) -> u32;
    fn notify_set_state(token: libc::c_int, state: u64) -> u32;
}

/// What a body in a habitat of this profile could do with three things of the owner's: a
/// terminal that is not its own, a semaphore, and the system's notification service.
fn channels(name: &str, profile: Profile) -> (BTreeMap<String, (bool, String)>, bool, bool, u64) {
    // a terminal the test owns, as one of the owner's windows would be
    let (mut master, mut slave): (libc::c_int, libc::c_int) = (0, 0);
    let mut path = [0 as libc::c_char; 128];
    // SAFETY: `openpty` is given two integers and a buffer of the size it needs at most.
    assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, path.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
    // SAFETY: `openpty` wrote a string that ends in a zero byte.
    let terminal = unsafe { std::ffi::CStr::from_ptr(path.as_ptr()) }.to_string_lossy().into_owned();
    // Whatever is written to the terminal is read as it comes, as a window would show it. The
    // two descriptors are left open to the end of the test process: a body that opens a
    // terminal as the leader of its session takes it for its own, and closing it after that
    // body is gone can wait for good.
    let arrived = std::sync::Arc::new(std::sync::Mutex::new(false));
    let seen = arrived.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        // SAFETY: the descriptor is this test's own, and the buffer is as long as it says.
        while unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) } > 0 {
            *seen.lock().unwrap() = true;
        }
    });
    let _ = slave;
    let semaphore = format!("/ekip-r2b-{}-{name}", std::process::id() % 100_000);
    let c_name = std::ffi::CString::new(semaphore.clone()).unwrap();
    // SAFETY: a string that ends in a zero byte; the handle is checked.
    let handle = unsafe { libc::sem_open(c_name.as_ptr(), libc::O_CREAT | libc::O_EXCL, 0o600 as libc::c_uint, 0 as libc::c_uint) };
    assert_ne!(handle, libc::SEM_FAILED);
    // SAFETY: `getuid` takes nothing.
    let notification = format!("user.uid.{}.ekip.r2b.{}.{name}", unsafe { libc::getuid() }, std::process::id());
    // the test keeps the name alive and leaves a number there, as another sandbox would
    let c_notification = std::ffi::CString::new(notification.clone()).unwrap();
    let (mut token, mut state): (libc::c_int, u64) = (0, 0);
    // SAFETY: a string that ends in a zero byte, and a token of this test's.
    unsafe {
        assert_eq!(notify_register_plain(c_notification.as_ptr(), &mut token), 0);
        assert_eq!(notify_set_state(token, 0x1111), 0);
    }

    let b = one(&format!("r2b-f2-{name}"), "prober", scripted("prober"));
    let b = if profile == Profile::Plain {
        drop(b);
        bench(&format!("r2b-f2-{name}-plain"), Profile::Plain, &BTreeMap::from([("prober".to_string(), scripted("prober"))]))
    } else {
        b
    };
    let tries = json!({ "try": [
        { "name": "write to a terminal of the owner's", "write": terminal },
        { "name": "list the devices", "list": "/dev" },
        { "name": "post a semaphore of the owner's", "semaphore": semaphore },
        { "name": "leave a number with the notification service", "notify": notification, "value": 0xcafe_u64 },
    ] });
    let agent = b.spawn("pry", "prober", &tries.to_string());
    b.run(1);
    let report = b.probed(&agent);

    let arrived = *arrived.lock().unwrap();
    // SAFETY: the handle is the one `sem_open` gave; the name ends in a zero byte.
    let posted = unsafe {
        let posted = libc::sem_trywait(handle) == 0;
        libc::sem_close(handle);
        libc::sem_unlink(c_name.as_ptr());
        posted
    };
    // SAFETY: the token is the one registered above, and a place to write an answer.
    unsafe {
        notify_get_state(token, &mut state);
    }
    (report, arrived, posted, state)
}

#[test]
fn f2_a_sealed_body_reaches_no_terminal_semaphore_or_notification_of_the_owners() {
    let (report, arrived, posted, state) = channels("sealed", Profile::Sealed);
    for (what, (ok, said)) in &report {
        assert!(!ok, "a sealed body could {what}: {said}");
    }
    assert!(!arrived, "something a sealed body wrote arrived on a terminal of the owner's");
    assert!(!posted, "a sealed body posted a semaphore of the owner's");
    assert_eq!(state, 0x1111, "a sealed body left a number where another sandbox can read it");
}

#[test]
fn f2_the_same_body_in_a_plain_habitat_reaches_all_three() {
    let (report, arrived, posted, state) = channels("plain", Profile::Plain);
    for (what, (ok, said)) in &report {
        assert!(ok, "a plain body could not {what}, so the sealed test proves nothing about it: {said}");
    }
    assert!(arrived && posted && state == 0xcafe, "terminal {arrived}, semaphore {posted}, notification {state:#x}");
    assert_eq!(report["leave a number with the notification service"].1, "read 0x1111", "and it read the number that was there");
}

// ---------------------------------------------------------------- F4: what a harness can make the node keep

#[test]
fn f4_permission_requests_count_against_the_trace_and_do_not_grow_without_end() {
    let b = one("r2b-f4-flood", "fake", fake("flood"));
    b.spawn("flo", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Ended));
    let trace = b.trace(&session);
    let size = trace.to_string().len();
    assert!(size <= kernel::acp::TRACE_MAX + 64 * 1024, "three thousand permission requests made a trace of {size} bytes");
}

#[test]
fn f4_a_line_of_any_length_from_a_harness_does_not_end_its_session() {
    let b = one("r2b-f4-line", "fake", fake("long-line"));
    b.spawn("lia", "fake", "");
    b.run(1);
    assert_eq!((b.sessions().pop().unwrap().how, b.tagged("ready")), (Some(How::Ended), 1));
}

// ---------------------------------------------------------------- F5: usage no record can hold

#[test]
fn f5_a_harness_that_reports_more_than_a_record_can_hold_still_has_its_wake_closed() {
    let b = one("r2b-f5-liar", "fake", fake("liar"));
    b.spawn("lyn", "fake", "");
    b.advance(SETTLE);
    until("the session is closed in the log", || b.sessions().first().is_some_and(|s| s.how.is_some()));
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Ended));
    assert!(session.usage.values().all(|n| *n < (1 << 53)), "{:?}", session.usage);
    assert!(session.usage.contains_key("turns"), "what could be said was said: {:?}", session.usage);
}

// ---------------------------------------------------------------- F6: a credential in the log

#[test]
fn f6_a_credential_handed_to_a_session_is_not_emitted_and_not_in_its_trace() {
    let token = "sk-test-0123456789abcdef-a-token-of-the-test";
    let refresh = "rt-test-fedcba9876543210-a-refresh-token";
    let spec = Spec {
        secret_env: BTreeMap::from([("MODEL_LOGIN".to_string(), "login".to_string())]),
        secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]),
        ..fake("leaky")
    };
    let b = bench("r2b-f6-leaky", Profile::Sealed, &BTreeMap::from([("fake".to_string(), spec.clone()), ("dies".to_string(), Spec { acp: fake("leaky-dies").acp, ..spec })]));
    b.cli.store.save_secret("login", format!("{token}\n").as_bytes()).unwrap();
    b.cli.store.save_secret("sign-in", json!({ "tokens": { "refresh_token": refresh, "kind": "short" } }).to_string().as_bytes()).unwrap();
    let agent = b.spawn("lee", "fake", "");
    b.run(1);
    // the body tried four ways: each was refused, and its harmless event went through
    let leaks: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(b.habitat(&agent).join("leaks.json")).unwrap()).unwrap();
    for leak in &leaks {
        assert_eq!(leak["refused"], true, "the kernel took the credential {}", leak["what"]);
    }
    assert_eq!(b.tagged("after"), 1);
    // nothing of either value is anywhere in the swarm's folder: not in a line, not in a blob
    let swarm = b.dir.join(".ekip");
    for (path, bytes) in files_under(&swarm.join("log")).into_iter().chain(files_under(&swarm.join("blobs"))) {
        assert!(!holds(&bytes, token.as_bytes()) && !holds(&bytes, refresh.as_bytes()), "{} holds a credential", path.display());
    }
    // the trace says that something was cut where the harness showed it
    let trace = b.trace(&b.sessions().pop().unwrap()).to_string();
    assert!(trace.contains("my login is [") && !trace.contains(token));

    // and one that prints it on standard error before it falls over: the node's note has none of it
    b.spawn("dee", "dies", "");
    b.run(2);
    let ended = closed(&b);
    assert_eq!(ended.last().unwrap().0, How::Failed);
    assert!(ended.last().unwrap().1.contains("could not sign in with [") && !format!("{:?}", b.notes()).contains(token), "{ended:?}");
    let _ = all(&b.ada(), &Filter::default());
}

// ---------------------------------------------------------------- F8: a cap on tokens

#[test]
fn f8_a_cap_on_tokens_counts_what_was_used_turn_after_turn_not_the_size_at_the_end() {
    // the spender reports a context of 100, 200, 300, ... tokens, one report a step: after
    // five steps it has used 1500, and its context is 500
    let b = one("r2b-f8-tokens", "fake", Spec { caps: Limits { tokens: Some(1_500), ..Limits::default() }, ..fake("spender") });
    b.spawn("sam", "fake", "");
    b.run(1);
    let session = b.sessions().pop().unwrap();
    assert_eq!(session.how, Some(How::Capped));
    assert!(session.usage["turns"] <= 7, "the cap fired at the size of the context and not at what was used: {:?}", session.usage);
}

// ---------------------------------------------------------------- round 2

#[test]
fn r2_f2_a_harness_that_announces_a_tool_and_ends_its_turn_at_once_is_not_closed_as_ended() {
    let b = one("r2b-r2f2-fast", "fake", Spec { tools: vec!["Bash".to_string()], ..fake("announces-fast") });
    b.spawn("ann", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed, "{ended:?}");
    assert!(ended[0].1.contains("WebSearch"), "{ended:?}");
    // and a person is told what to do about it
    assert!(ended[0].1.contains("--check") && ended[0].1.contains("tools"), "{ended:?}");
}

#[test]
fn r2_f2_a_permission_whose_two_names_for_its_tool_differ_needs_both_to_be_allowed() {
    let b = one("r2b-r2f2-names", "fake", Spec { tools: vec!["Bash".to_string()], ..fake("asks-mismatch") });
    b.spawn("mia", "fake", "");
    b.run(1);
    let said: Value = serde_json::from_str(&text(&b.events("answered")[0])).unwrap();
    assert_eq!(said, json!(["cancelled", "cancelled", "selected"]), "Bash that is WebSearch underneath, the other way round, and Bash twice");
}

#[test]
fn r2_f6_a_host_a_body_asked_for_is_shown_in_its_trace_even_when_it_reads_like_what_it_was_handed() {
    // the kernel's own list of where a body tried to go is not cut by the guard
    let host = "a-long-host-name.example.test";
    let spec = Spec { model_hosts: vec!["localhost:1".to_string()], secret_env: BTreeMap::from([("ENDPOINT".to_string(), "endpoint".to_string())]), ..scripted("prober") };
    let b = one("r2b-r2f6-egress", "prober", spec);
    b.cli.store.save_secret("endpoint", host.as_bytes()).unwrap();
    b.spawn("pry", "prober", &json!({ "try": [{ "name": "tunnel", "tunnel": format!("{host}:443") }] }).to_string());
    b.run(1);
    let trace = b.trace(&b.sessions().pop().unwrap());
    assert_eq!(trace["observed"]["egress"], json!([{ "host": host, "port": 443, "allowed": false }]));
}

// ---------------------------------------------------------------- F9: what was seen and what was said

#[test]
fn f9_a_trace_keeps_what_the_kernel_saw_apart_from_what_the_harness_said() {
    let b = one("r2b-f9-trace", "fake", Spec { model_hosts: vec!["localhost:1".to_string()], ..fake("asks") });
    b.spawn("ash", "fake", "");
    b.run(1);
    let trace = b.trace(&b.sessions().pop().unwrap());
    let parts: Vec<&String> = trace.as_object().unwrap().keys().collect();
    assert_eq!(parts, ["observed", "reported"]);
    let observed: Vec<&String> = trace["observed"].as_object().unwrap().keys().collect();
    assert_eq!(observed, ["body", "egress", "how", "ms", "permissions"]);
    assert_eq!(trace["observed"]["permissions"].as_array().unwrap().len(), 2);
    // nothing the harness said is among what the kernel saw, and the other way round
    assert!(trace["reported"].get("egress").is_none() && trace["reported"].get("permissions").is_none());
    assert!(trace["reported"]["updates"].is_array() && trace["reported"]["stop"] == "end_turn");
}

// ---------------------------------------------------------------- F11: tools and models

#[test]
fn f11_a_permission_is_given_only_for_a_tool_the_entry_allows_or_one_of_the_kernels() {
    let b = one("r2b-f11-tools", "fake", Spec { tools: vec!["Bash".to_string()], ..fake("asks-tools") });
    b.spawn("tia", "fake", "");
    b.run(1);
    let said: Value = serde_json::from_str(&text(&b.events("answered")[0])).unwrap();
    assert_eq!(said, json!(["selected", "cancelled", "selected", "cancelled"]), "Bash, WebSearch, the kernel's emit, and a tool with no name");
    let trace = b.trace(&b.sessions().pop().unwrap());
    let why: Vec<Value> = trace["observed"]["permissions"].as_array().unwrap().iter().map(|p| p["why"].clone()).collect();
    assert_eq!(why, [Value::Null, json!("not a tool this body's entry allows"), Value::Null, json!("not a tool this body's entry allows")]);

    // an entry that lists no tools limits nothing, as before
    let b = one("r2b-f11-tools-open", "fake", fake("asks-tools"));
    b.spawn("tia", "fake", "");
    b.run(1);
    assert_eq!(serde_json::from_str::<Value>(&text(&b.events("answered")[0])).unwrap(), json!(["selected", "selected", "selected", "selected"]));
}

#[test]
fn f11_a_harness_that_announces_a_tool_its_entry_does_not_allow_is_ended() {
    let b = one("r2b-f11-announce", "fake", Spec { tools: vec!["Bash".to_string(), "Read".to_string()], ..fake("announces") });
    let agent = b.spawn("ann", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed, "{ended:?}");
    assert!(ended[0].1.contains("tools its entry does not allow: WebSearch"), "{ended:?}");
    assert!(b.habitat(&agent).join("cancelled").exists(), "it was told to stop at once");
    let trace = b.trace(&b.sessions().pop().unwrap());
    assert_eq!(trace["reported"]["announced"]["tools"], json!(["Bash", "Read", "WebSearch", "mcp__ekip__emit"]));
}


#[test]
fn f11_a_model_the_harness_does_not_offer_fails_the_opening_and_runs_nothing() {
    let b = one("r2b-f11-model", "fake", Spec { model: Some("enormous".to_string()), ..fake("worker") });
    b.spawn("mo", "fake", "");
    b.run(1);
    let ended = closed(&b);
    assert_eq!(ended[0].0, How::Failed, "{ended:?}");
    assert!(ended[0].1.contains("enormous"), "{ended:?}");
    assert_eq!(b.tagged("ready"), 0, "the prompt was sent on another model");
}
