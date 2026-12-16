//! Step 3a: `emit` from a file in the caller's folder and `fetch` into one. No process and no
//! HTTP: tool calls go straight to `Node::call`, and the folder is the plain habitat the node
//! made for the agent. The same calls from a sealed body are in `tests/step3a.rs`.
#![cfg(unix)]

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Agent;
use kernel::tools::FILE_MAX;
use kernel::{Body, Identity, Item, Origin, What};
use serde_json::{json, Value};
use std::path::PathBuf;
use world::*;

fn habitat(w: &World, agent: &Agent) -> PathBuf {
    w.dir.join("habitats").join(&agent.id[..16])
}

/// An agent on the board, awake, and its folder.
fn awake(w: &mut World, name: &str) -> (Agent, Shot, PathBuf) {
    let agent = w.spawn(name, "hand files over");
    w.advance(SETTLE);
    let shot = w.last(&agent);
    let folder = habitat(w, &agent);
    (agent, shot, folder)
}

fn event(w: &World, id: &str) -> kernel::Found {
    match w.ada().fetch(id).unwrap() {
        Item::Event(found) => found,
        Item::Blob(_) => panic!("not an event"),
    }
}

fn blob(w: &World, hash: &str) -> Vec<u8> {
    match w.ada().fetch(hash).unwrap() {
        Item::Blob(bytes) => bytes,
        Item::Event(_) => panic!("not a blob"),
    }
}

fn error(reply: &kernel::node::Reply) -> String {
    assert!(!reply.ok, "{}", reply.value);
    reply.value["error"].as_str().unwrap_or_default().to_string()
}

#[test]
fn emit_from_a_file_carries_the_bytes_of_the_file() {
    let mut w = world("files-emit");
    let (agent, shot, folder) = awake(&mut w, "bea");
    let board = w.board.clone();
    // a small text is the body of the event, as if it had been typed
    std::fs::create_dir_all(folder.join("out")).unwrap();
    std::fs::write(folder.join("out/report.md"), "# Report\nall five cases pass\n").unwrap();
    let said = w.ok(&shot, "emit", json!({ "space": board, "file": "out/report.md", "tags": ["report"] }));
    assert_eq!(said["bytes"], 29);
    let found = event(&w, said["id"].as_str().unwrap());
    assert_eq!((found.event.by.clone(), found.event.body.clone()), (agent.key.clone(), Body::Text("# Report\nall five cases pass\n".into())));
    assert_eq!((found.origin, found.tainted), (Origin::Internal, false));
    // a long text and bytes that are no text are stored as an item of their own, whole
    let long = "a line of a patch\n".repeat(1000);
    std::fs::write(folder.join("change.patch"), &long).unwrap();
    let bytes: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    std::fs::write(folder.join("crate.bundle"), &bytes).unwrap();
    for (file, whole) in [("change.patch", long.as_bytes()), ("crate.bundle", bytes.as_slice())] {
        let said = w.ok(&shot, "emit", json!({ "space": board, "file": file }));
        assert_eq!(said["bytes"], whole.len());
        let Body::Blob(named) = event(&w, said["id"].as_str().unwrap()).event.body else { panic!("{file} is stored by its hash") };
        assert_eq!(blob(&w, &named.blob), whole, "{file}");
    }
    // the file is read and left as it was
    assert_eq!(std::fs::read(folder.join("crate.bundle")).unwrap(), bytes);
}

#[test]
fn emit_takes_a_body_or_a_file_and_a_file_only_from_inside_the_callers_folder() {
    let mut w = world("files-refused");
    let (_, shot, folder) = awake(&mut w, "cy");
    let board = w.board.clone();
    let outside = w.dir.join("outside.txt");
    std::fs::write(&outside, "the owner's own file").unwrap();
    std::fs::write(folder.join("mine.txt"), "mine").unwrap();
    let before = w.events_total();

    assert!(error(&w.call(&shot, "emit", json!({ "space": board, "body": "both", "file": "mine.txt" }))).contains("a body or a file"));
    assert!(error(&w.call(&shot, "emit", json!({ "space": board }))).contains("a body or a file"));
    // a path that leaves the folder, by its words
    for path in ["../outside.txt", outside.to_str().unwrap(), "", ".", "a/../../outside.txt"] {
        assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": path }))).contains("not a path inside"), "{path}");
    }
    assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": "nothing-here.txt" }))).contains("no file"));
    // a path that leaves it by a link: at the name, and on the way
    std::os::unix::fs::symlink(&outside, folder.join("sneak.txt")).unwrap();
    std::os::unix::fs::symlink(&w.dir, folder.join("up")).unwrap();
    for path in ["sneak.txt", "up/outside.txt"] {
        assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": path }))).contains("link"), "{path}");
    }
    // a file that has a second name: the same file as the owner's, under a name in the folder
    std::fs::hard_link(&outside, folder.join("twin.txt")).unwrap();
    assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": "twin.txt" }))).contains("another name"));
    // what is not a file: a folder, and a pipe nobody writes to, which must not hold the node
    std::fs::create_dir(folder.join("dir")).unwrap();
    let pipe = std::ffi::CString::new(folder.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    for path in ["dir", "pipe"] {
        assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": path }))).contains("not a file"), "{path}");
    }
    // a file larger than an event carries: said by its size, and not read
    std::fs::File::create(folder.join("huge.bin")).unwrap().set_len(FILE_MAX as u64 + 1).unwrap();
    assert!(error(&w.call(&shot, "emit", json!({ "space": board, "file": "huge.bin" }))).contains("at most"));
    std::fs::File::create(folder.join("full.bin")).unwrap().set_len(FILE_MAX as u64).unwrap();
    assert_eq!(w.ok(&shot, "emit", json!({ "space": board, "file": "full.bin" }))["bytes"], FILE_MAX);

    assert_eq!(w.events_total(), before + 1, "nothing was written by a call that was refused");
    assert!(!all(&w.ada(), &within(&board)).iter().any(|f| matches!(&f.event.body, Body::Text(t) if t.contains("the owner's own file"))));
}

#[test]
fn fetch_into_a_file_writes_the_item_there_and_returns_none_of_it() {
    let mut w = world("files-fetch");
    let (_, shot, folder) = awake(&mut w, "dov");
    let board = w.board.clone();
    let small = w.ada().emit(&board, "a short note", &[], &[], None, None).unwrap();
    let long = "a long text\n".repeat(2000);
    let large = w.ada().emit(&board, long.as_str(), &[], &[], None, None).unwrap();
    let Body::Blob(named) = &large.body else { panic!("a long body is stored by its hash") };
    let bytes: Vec<u8> = (0..=255u8).rev().cycle().take(9_000).collect();
    let binary = w.ada().emit(&board, bytes.clone(), &[], &[], None, None).unwrap();

    // of an event, its body; of a stored item, its bytes: the same bytes either way
    for (hash, file, whole) in [(&small.id, "in/note.txt", b"a short note".as_slice()), (&large.id, "in/long.txt", long.as_bytes()), (&named.blob, "in/long-by-hash.txt", long.as_bytes()), (&binary.id, "in/data.bin", bytes.as_slice())] {
        let said = w.ok(&shot, "fetch", json!({ "hash": hash, "file": file }));
        assert_eq!(said, json!({ "file": file, "bytes": whole.len() }), "the answer names the file and holds nothing of it");
        assert_eq!(std::fs::read(folder.join(file)).unwrap(), whole, "{file}");
    }
    // what was at the name is replaced; a link at the name is replaced too, and not followed
    let outside = w.dir.join("outside.txt");
    std::fs::write(&outside, "the owner's own file").unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("in/link.txt")).unwrap();
    w.ok(&shot, "fetch", json!({ "hash": small.id, "file": "in/link.txt" }));
    w.ok(&shot, "fetch", json!({ "hash": small.id, "file": "in/long.txt" }));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "the owner's own file");
    assert_eq!(std::fs::read_to_string(folder.join("in/long.txt")).unwrap(), "a short note");
    assert!(std::fs::symlink_metadata(folder.join("in/link.txt")).unwrap().is_file());
    // a path outside the folder, by its words or by a link on the way, is refused
    std::os::unix::fs::symlink(&w.dir, folder.join("up")).unwrap();
    for path in ["../x.txt", "/tmp/x.txt", "up/x.txt"] {
        assert!(!w.call(&shot, "fetch", json!({ "hash": small.id, "file": path })).ok, "{path}");
    }
    assert!(!w.dir.join("x.txt").exists());
    // and what the caller could not fetch, it cannot fetch into a file either
    let elsewhere = w.ada().create_space("elsewhere", kernel::Rule::Open, None).unwrap();
    let hidden = w.ada().emit(&elsewhere, "not for dov", &[], &[], None, None).unwrap();
    let reply = w.call(&shot, "fetch", json!({ "hash": hidden.id, "file": "in/hidden.txt" }));
    assert!(!reply.ok && reply.value["refused"] == true && !folder.join("in/hidden.txt").exists());
}

#[test]
fn fetching_into_a_file_taints_exactly_as_fetching_does() {
    let mut w = world("files-taint");
    let (scout, shot, folder) = awake(&mut w, "eve");
    let board = w.board.clone();
    // a line written around the kernel into the board: outside content
    let adapter = Identity::generate();
    let grant = w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let report = forge(&w.node.k, &adapter, &board, Some(&grant.id), "a report from outside", &[], None, None);
    let clean = w.ada().emit(&board, "a clean note", &[], &[], None, None).unwrap();
    let stamp = |w: &World, id: &Value| {
        let found = event(w, id.as_str().unwrap());
        (found.origin, found.tainted)
    };

    w.ok(&shot, "fetch", json!({ "hash": clean.id, "file": "clean.txt" }));
    let id = w.ok(&shot, "emit", json!({ "space": board, "body": "after a clean file" }))["id"].clone();
    assert_eq!(stamp(&w, &id), (Origin::Internal, false));

    // the bytes go to a file and not into the answer, and the session is tainted all the same:
    // the file is in its folder, to be read
    w.ok(&shot, "fetch", json!({ "hash": report.id, "file": "report.txt" }));
    assert_eq!(std::fs::read_to_string(folder.join("report.txt")).unwrap(), "a report from outside");
    let id = w.ok(&shot, "emit", json!({ "space": board, "body": "after the report" }))["id"].clone();
    assert_eq!(stamp(&w, &id), (Origin::Internal, true));
    // and a file handed on from here is built on outside content, like anything else it writes
    let id = w.ok(&shot, "emit", json!({ "space": board, "file": "report.txt" }))["id"].clone();
    assert_eq!(stamp(&w, &id), (Origin::Internal, true));
    let _ = &scout;
}

#[test]
fn seven_tools_stay_seven_and_two_of_them_say_they_take_a_file() {
    let specs = kernel::tools::specs();
    assert_eq!(specs.iter().map(|s| s.name).collect::<Vec<_>>(), ["emit", "query", "fetch", "subscribe", "spawn", "grant", "undo", "create_space", "set_lens", "inspect"]);
    let of = |name: &str| specs.iter().find(|s| s.name == name).unwrap();
    assert!(of("emit").schema["properties"]["file"]["description"].as_str().unwrap().contains("inside your folder"));
    assert!(of("fetch").schema["properties"]["file"]["description"].as_str().unwrap().contains("inside your folder"));
    assert_eq!(of("emit").schema["required"], json!(["space"]));
    // and a session is told that this is how a file is handed over
    assert!(kernel::prompt::SESSION.contains("emit with \"file\"") && kernel::prompt::SESSION.contains("fetch with \"file\""));
}
