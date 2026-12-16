//! Step 3b: the three views (pulse, map, trace) and the surface that serves them. The views
//! are checked on a small log built here, and on a saved run of two real harnesses when it is
//! on this machine (skipped when it is not). The server is checked for what it refuses.

mod common;

use common::*;
use kernel::agent::{Give, How};
use kernel::lens::{mention, Caps};
use kernel::views::{self, View};
use kernel::wake::Trigger;
use kernel::{Kernel, Rule, What};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Every file under a folder, with its size and modification time: to see that a view wrote
/// nothing.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                out.insert(entry.path(), (meta.len(), meta.modified().unwrap()));
            }
        }
    }
    out
}

struct Built {
    folder: PathBuf,
    node: String,
    ada: String,
    board: String,
    bea: (String, String),
    cal: (String, String),
    /// The wakes, in order: bea's that wrote, cal's that left nothing, bea's that failed.
    wakes: Vec<String>,
    said: String,
    undone: String,
}

/// A swarm of a person and two agents: bea works and hands over to cal on the board, cal
/// wakes and leaves nothing, bea's next session fails. One of cal's events is written after
/// it read outside content, and the person undoes one of bea's.
fn build() -> Built {
    let folder = folder("views");
    let clock = Clock::at(1_800_000_000_000);
    let k = Kernel::init_with(&folder, "ada", clock.setup(None)).unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let gives = [Give::new(What::Read, Some(&board), false), Give::new(What::Write, Some(&board), false)];
    let bea = ada.spawn(Some("bea"), "write a note and hand it to cal", "scripted", &gives, None).unwrap();
    let cal = ada.spawn(Some("cal"), "read what bea hands you", "scripted", &gives, None).unwrap();
    let (bea_key, cal_key) = (k.store.load_agent_key("bea").unwrap(), k.store.load_agent_key("cal").unwrap());

    // bea's first session: a note to cal on the board, a journal entry, a subscription
    clock.set(1_800_000_001_000);
    let w1 = k.open_wake(&bea, &bea_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
    let s = k.session(bea_key.clone());
    clock.set(1_800_000_002_000);
    let said = s.emit(&board, "<img src=x onerror=alert(1)> the note", &[], &[mention(&cal.key), "note".into()], None, None).unwrap().id;
    s.emit(&bea.id, "journal: handed the note to cal", &[], &[], None, None).unwrap();
    s.subscribe(&within(&board), None).unwrap();
    let trace = json!({
        "observed": { "how": "ended", "ms": 1000, "body": "scripted", "egress": [{ "host": "api.example", "port": 443, "allowed": true }], "permissions": [] },
        "reported": { "model": "m", "stop": "end_turn", "updates": [
            { "sessionUpdate": "tool_call", "toolCallId": "t1", "name": "mcp__ekip__emit", "title": "emit", "status": "pending", "rawInput": { "body": "the note" } },
            { "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed" },
            { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Handed " } },
            { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "it over." } },
        ], "dropped": 0 },
    });
    clock.set(1_800_000_003_000);
    k.close_wake_with(&w1, How::Ended, &BTreeMap::from([("tokens".to_string(), 1234u64), ("tool_calls".to_string(), 1)]), Some(&trace)).unwrap();

    // cal wakes for the mention and leaves nothing at all
    clock.set(1_800_000_004_000);
    let w2 = k.open_wake(&cal, &cal_key, &[Trigger::Event { id: said.clone(), person: false }], false, &Caps::default()).unwrap().wake;
    clock.set(1_800_000_005_000);
    k.close_wake(&w2, How::Ended, &BTreeMap::new()).unwrap();

    // bea's second session fails
    clock.set(1_800_000_006_000);
    let w3 = k.open_wake(&bea, &bea_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
    clock.set(1_800_000_007_000);
    k.close_wake(&w3, How::Failed, &BTreeMap::new()).unwrap();

    // cal, by hand, after reading something from outside
    let tainted = k.session(cal_key.clone());
    tainted.taint();
    clock.set(1_800_000_008_000);
    tainted.emit(&board, "read from a web page", &[], &[], None, None).unwrap();

    // the person takes bea's journal entry... no: an event on the board
    clock.set(1_800_000_009_000);
    let wrong = k.session(bea_key.clone()).emit(&board, "a claim that was wrong", &[], &[], None, None).unwrap().id;
    clock.set(1_800_000_010_000);
    let undone = ada.undo(&wrong).unwrap().id;
    let _ = undone;
    Built { folder, node: k.node(), ada: ada.id(), board, bea: (bea.id, bea.key), cal: (cal.id, cal.key), wakes: vec![w1, w2, w3], said, undone: wrong }
}

#[test]
fn the_pulse_says_how_each_session_ended_who_waits_and_what_needs_an_eye() {
    let b = build();
    let before = snapshot(&b.folder);
    let view = View::open(&b.folder, None).unwrap();
    // the node that ran the swarm is found in its files, and its stamps count
    assert_eq!(view.k.node(), b.node);
    let p = views::pulse(&view.k, 100).unwrap();

    assert_eq!(p["swarm"]["sessions"], json!(3));
    assert_eq!(p["swarm"]["open"], json!(0));
    assert_eq!(p["swarm"]["agents"], json!(2));
    // newest first, each with how it ended, what it used and what it left
    let sessions = p["sessions"].as_array().unwrap();
    let wakes: Vec<&str> = sessions.iter().map(|s| s["wake"].as_str().unwrap()).collect();
    assert_eq!(wakes, vec![b.wakes[2].as_str(), &b.wakes[1], &b.wakes[0]]);
    assert_eq!(sessions[2]["how"], json!("ended"));
    assert_eq!(sessions[2]["usage"]["tokens"], json!(1234));
    assert_eq!(sessions[2]["left"], json!({ "events": 1, "journal": 1, "armed": 1 }));
    assert_eq!(sessions[2]["key"], json!(b.bea.1));
    assert_eq!(sessions[1]["empty"], json!(true));
    assert_eq!(sessions[0]["how"], json!("failed"));

    // what needs a person's eye: the failure, the empty session, the tainted writer, the undo
    let eye = p["eye"].as_array().unwrap();
    let kinds: Vec<&str> = eye.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"failed") && kinds.contains(&"left nothing"), "{kinds:?}");
    let tainted = eye.iter().find(|e| e["kind"] == "tainted writer").expect("a tainted writer");
    assert_eq!((tainted["key"].as_str(), tainted["tainted"].as_i64()), (Some(b.cal.1.as_str()), Some(1)));
    let undone = eye.iter().find(|e| e["kind"] == "undone").expect("the undo");
    assert_eq!((undone["of"].as_str(), undone["by"].as_str()), (Some(b.undone.as_str()), Some(b.ada.as_str())));

    // who waits for what: bea's subscription was spent by its failed session, and cal armed
    // nothing, so nothing can happen until a person writes
    let waits = p["waits"].as_array().unwrap();
    for key in [&b.bea.1, &b.cal.1] {
        let w = waits.iter().find(|w| w["key"] == json!(key)).unwrap();
        assert_eq!((w["state"].as_str(), w["waits"].as_str()), (Some("waiting"), Some("armed nothing")), "{w}");
    }
    assert_eq!(p["stalled"].as_array().map(Vec::len), Some(2));

    // the last events, newest first, the undone one marked, the agent's words carried as text
    let recent = p["recent"].as_array().unwrap();
    assert_eq!(recent[0]["record"]["op"], json!("undo"));
    let wrong = recent.iter().find(|e| e["id"] == json!(b.undone)).unwrap();
    assert_eq!(wrong["undone"]["by"], json!(b.ada));
    let note = recent.iter().find(|e| e["id"] == json!(b.said)).unwrap();
    assert_eq!(note["text"], json!("<img src=x onerror=alert(1)> the note"));
    assert_eq!((note["origin"].as_str(), note["tainted"].as_bool()), (Some("internal"), Some(false)));
    assert_eq!(note["in_name"], json!("board"));

    drop(view);
    assert_eq!(snapshot(&b.folder), before, "a view writes nothing in the swarm's folder");
}

#[test]
fn the_stalled_case_is_the_line_of_ekip_status() {
    let folder = folder("views-stalled");
    let clock = Clock::at(1_800_000_000_000);
    let k = Kernel::init_with(&folder, "ada", clock.setup(None)).unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let bea = ada.spawn(Some("bea"), "s", "scripted", &[Give::new(What::Read, Some(&board), false)], None).unwrap();
    let key = k.store.load_agent_key("bea").unwrap();
    let wake = k.open_wake(&bea, &key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
    k.session(key.clone()).subscribe(&kernel::Filter { tags: vec![mention(&bea.key)], ..Default::default() }, None).unwrap();
    clock.set(1_800_000_001_000);
    k.close_wake(&wake, How::Ended, &BTreeMap::new()).unwrap();
    let status = k.stalled().unwrap().expect("ekip status says it is stalled");

    let view = View::open(&folder, None).unwrap();
    let p = views::pulse(&view.k, 10).unwrap();
    let stalled = p["stalled"].as_array().expect("and so does the pulse");
    assert_eq!(stalled.len(), status.len());
    assert_eq!(stalled[0]["waits"], json!(status[0].1));
    assert_eq!(stalled[0]["waits"], json!("waits for a mention of it"));
}

#[test]
fn the_map_says_who_may_read_and_write_where_who_spawned_whom_and_where_each_last_wrote() {
    let b = build();
    let view = View::open(&b.folder, None).unwrap();
    let m = views::map(&view.k).unwrap();
    let board = m["spaces"].as_array().unwrap().iter().find(|s| s["id"] == json!(b.board)).unwrap();
    assert_eq!(board["name"], json!("board"));
    assert_eq!(board["events"], json!(3), "the note, cal's tainted line and the undone claim");
    let readers: Vec<&str> = board["readers"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert!(readers.contains(&b.bea.1.as_str()) && readers.contains(&b.cal.1.as_str()));
    // the journals are spaces, each its agent's
    let journal = m["spaces"].as_array().unwrap().iter().find(|s| s["id"] == json!(b.bea.0)).unwrap();
    assert_eq!(journal["journal_of"]["key"], json!(b.bea.1));
    let agents = m["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    let bea = agents.iter().find(|a| a["key"] == json!(b.bea.1)).unwrap();
    assert_eq!(bea["spawned_by"], json!(b.ada));
    assert_eq!(bea["seed"], json!("write a note and hand it to cal"));
    assert_eq!(bea["last_write"]["in"], json!(b.board));
    assert!(bea["grants"].as_array().unwrap().iter().any(|g| g["what"] == "write" && g["space"] == json!(b.board)));
    let spawns = m["spawns"].as_array().unwrap();
    assert!(spawns.contains(&json!({ "from": b.ada, "to": b.bea.1 })));
    assert_eq!(m["persons"].as_array().unwrap()[0]["key"], json!(b.ada));
}

#[test]
fn the_trace_goes_from_the_wake_to_the_close_and_keeps_observed_apart_from_reported() {
    let b = build();
    let view = View::open(&b.folder, None).unwrap();
    let t = views::trace(&view.k, &b.wakes[0][..12]).unwrap();
    assert_eq!(t["session"]["wake"], json!(b.wakes[0]));
    assert_eq!(t["agent"]["key"], json!(b.bea.1));
    // the digest it was handed, as the harness read it
    assert!(t["digest"]["text"].as_str().unwrap().contains(&b.bea.1), "{}", t["digest"]);
    // what its key wrote between the two records, in order
    let wrote: Vec<&str> = t["wrote"].as_array().unwrap().iter().map(|e| e["in"].as_str().unwrap()).collect();
    assert_eq!(wrote, vec![b.board.as_str(), b.bea.0.as_str(), "kernel"]);
    assert_eq!(t["close"]["how"], json!("ended"));
    // the stored trace, in its two parts, and the harness's updates folded into steps
    assert_eq!(t["trace"]["split"], json!(true));
    assert_eq!(t["trace"]["observed"]["egress"][0]["host"], json!("api.example"));
    assert_eq!(t["trace"]["reported"]["model"], json!("m"));
    assert!(t["trace"]["observed"].get("model").is_none() && t["trace"]["reported"].get("egress").is_none());
    let steps = t["trace"]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!((steps[0]["kind"].as_str(), steps[0]["kernel"].as_bool(), steps[0]["status"].as_str()), (Some("tool"), Some(true), Some("completed")));
    assert_eq!(steps[1]["text"], json!("Handed it over."));

    // cal's session: woken by bea's note, which the trace names
    let t = views::trace(&view.k, &b.wakes[1]).unwrap();
    assert!(t["wake"]["why"].as_array().unwrap().iter().any(|w| w["id"] == json!(b.said)));
    assert_eq!(t["wrote"], json!([]));
    assert_eq!(t["trace"], Value::Null);
    assert!(views::trace(&view.k, "ffff").is_err());
}

#[test]
fn a_trace_from_before_the_split_is_sorted_by_the_same_rule() {
    let early = json!({ "egress": [1], "permissions": [2], "harness": "claude", "model": "haiku", "stop": "end_turn", "updates": [] });
    let (observed, reported, split) = views::split_trace(&early);
    assert!(!split);
    assert_eq!(observed, json!({ "egress": [1], "permissions": [2], "body": "claude" }));
    assert_eq!(reported, json!({ "model": "haiku", "stop": "end_turn", "updates": [] }));
}

#[test]
fn a_view_believes_only_the_node_it_is_told_and_reads_no_state() {
    let b = build();
    // another node, which stamped nothing here: none of the sessions are its own, and where
    // events came from is not known, which is not the same as outside
    let other = kernel::Identity::generate().id();
    let view = View::open(&b.folder, Some(&other)).unwrap();
    let p = views::pulse(&view.k, 5).unwrap();
    assert_eq!(p["swarm"]["sessions"], json!(0));
    assert_eq!(p["swarm"]["stamps_known"], json!(false));
    assert!(p["recent"].as_array().unwrap().iter().all(|e| e["origin"] == json!("unknown")));
    assert!(View::open(&b.folder, Some("not-a-key")).is_err());
}

// ---- a saved run of two real harnesses -------------------------------------------------------

/// Where the saved runs of step 2b are, on the machine they were made on. Another place can be
/// given with `EKIP_SAVED_RUN`.
fn saved_run() -> Option<PathBuf> {
    let given = std::env::var_os("EKIP_SAVED_RUN").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let known = home.join("Library/Application Support/Claude/side-session-notes/local_29b8024c-6692-4c04-adf6-09dbf6abc089/ekip-step2b-live-rerun");
    given.or(Some(known)).filter(|p| p.join("log").is_dir() && p.join("root").is_file())
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn a_saved_run_of_two_harnesses_reads_as_it_happened() {
    let Some(saved) = saved_run() else {
        eprintln!("skipped: no saved run on this machine");
        return;
    };
    let folder = folder("views-saved");
    for part in ["log", "blobs", "root"] {
        let from = saved.join(part);
        if from.is_dir() {
            copy_dir(&from, &folder.join(".ekip").join(part));
        } else {
            std::fs::create_dir_all(folder.join(".ekip")).unwrap();
            std::fs::copy(&from, folder.join(".ekip").join(part)).unwrap();
        }
    }
    let view = View::open(&folder, None).unwrap();
    let p = views::pulse(&view.k, 1000).unwrap();
    assert_eq!(p["swarm"]["events"], json!(40));
    assert_eq!(p["swarm"]["agents"], json!(2));
    let sessions = p["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 6);
    assert!(sessions.iter().all(|s| s["how"] == "ended" && s["empty"] == false));
    // they take turns: the two agents alternate, from the first session to the last
    let keys: Vec<&str> = sessions.iter().rev().map(|s| s["key"].as_str().unwrap()).collect();
    assert!(keys.windows(2).all(|w| w[0] != w[1]), "{keys:?}");
    // the work is done: nothing can happen until a person writes
    let stalled = p["stalled"].as_array().expect("stalled");
    assert_eq!(stalled.len(), 2);
    assert!(p["eye"].as_array().unwrap().is_empty(), "{}", p["eye"]);
    // stamps of the node that ran it are believed: nothing reads as outside
    assert!(p["recent"].as_array().unwrap().iter().all(|e| e["origin"] != "outside"));

    let m = views::map(&view.k).unwrap();
    let shared: Vec<&Value> = m["spaces"].as_array().unwrap().iter().filter(|s| s["journal_of"].is_null()).collect();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0]["name"], json!("board"));
    assert_eq!(shared[0]["writers"].as_array().unwrap().len(), 2);
    assert!(m["agents"].as_array().unwrap().iter().all(|a| a["spawned_by_kind"] == "person"));

    // every session's trace opens, and each wrote what the pulse says it left
    for s in sessions {
        let t = views::trace(&view.k, s["wake"].as_str().unwrap()).unwrap();
        let left = &s["left"];
        let written = left["events"].as_u64().unwrap() + left["journal"].as_u64().unwrap() + left["armed"].as_u64().unwrap();
        assert_eq!(t["wrote"].as_array().unwrap().len() as u64, written, "{}", s["wake"]);
        assert!(t["digest"]["text"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(t["trace"]["steps"].as_array().is_some_and(|steps| !steps.is_empty()));
    }
}

// ---- the server -------------------------------------------------------------------------------

/// One request, as a browser or anything else would send it, and the status and body back.
fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> (u16, String, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        text += &format!("{name}: {value}\r\n");
    }
    if method == "POST" {
        text += "Content-Length: 2\r\n\r\n{}";
    } else {
        text += "\r\n";
    }
    stream.write_all(text.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).unwrap_or("0").parse().unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
    (status, head.to_lowercase(), body.to_string())
}

#[test]
fn the_surface_serves_its_page_and_the_views_and_refuses_everything_else() {
    let b = build();
    let surface = kernel::surface::Surface::start(&b.folder, None, None).unwrap();
    let port: u16 = surface.url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
    assert!(surface.url.starts_with("http://127.0.0.1:"));
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://localhost:{port}");

    // the page, with a policy that runs only its own script
    let (status, head, body) = request(port, "GET", "/", &[("Host", &host)]);
    assert_eq!(status, 200);
    assert!(head.contains("content-security-policy: default-src 'none'; script-src 'self'"));
    assert!(body.contains("/app.js"));
    // the views, the same as the functions give
    let (status, _, body) = request(port, "GET", "/api/pulse", &[("Host", &format!("localhost:{port}")), ("Origin", &own)]);
    assert_eq!(status, 200);
    let p: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(p["swarm"]["sessions"], json!(3));
    let (status, _, body) = request(port, "GET", &format!("/api/trace/{}", &b.wakes[0][..16]), &[("Host", &host)]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["session"]["wake"], json!(b.wakes[0]));
    let (status, _, _) = request(port, "GET", "/api/map", &[("Host", &host)]);
    assert_eq!(status, 200);

    // a name that is not this server's: a page that rebound its own name to this address
    let (status, _, _) = request(port, "GET", "/api/pulse", &[("Host", &format!("evil.example:{port}"))]);
    assert_eq!(status, 403);
    let (status, _, _) = request(port, "GET", "/api/pulse", &[]);
    assert_eq!(status, 403, "no Host at all");
    let (status, _, _) = request(port, "GET", "/api/pulse", &[("Host", "127.0.0.1:1")]);
    assert_eq!(status, 403, "another port");
    // a page of another origin, with or without the header that names it
    let (status, _, _) = request(port, "GET", "/api/pulse", &[("Host", &host), ("Origin", "http://evil.example")]);
    assert_eq!(status, 403);
    let (status, _, _) = request(port, "GET", "/api/pulse", &[("Host", &host), ("Origin", "null")]);
    assert_eq!(status, 403);
    let (status, _, _) = request(port, "GET", "/api/pulse", &[("Host", &host), ("Sec-Fetch-Site", "cross-site")]);
    assert_eq!(status, 403);
    // nothing writes
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, head, _) = request(port, method, "/api/pulse", &[("Host", &host)]);
        assert_eq!(status, 405, "{method}");
        assert!(head.contains("allow: get, head"));
    }
    let (status, _, _) = request(port, "POST", "/", &[("Host", &host), ("Origin", &own)]);
    assert_eq!(status, 405, "not even from its own page");
    // nothing is served by a path taken from the request
    for path in ["/../../etc/passwd", "/app.js/../../root", "/index.sqlite", "/.ekip/root", "/api/trace/..%2f..%2froot", "/api/trace/ZZZZ"] {
        let (status, _, body) = request(port, "GET", path, &[("Host", &host)]);
        assert!(status == 404 || status == 400, "{path}: {status}");
        assert!(!body.contains(&view_root(&b.folder)), "{path}");
    }
}

fn view_root(folder: &Path) -> String {
    std::fs::read_to_string(folder.join(".ekip").join("root")).unwrap().trim().to_string()
}

// ---- before the first wake, and a swarm that names no node ------------------------------------

#[test]
fn before_any_wake_the_founding_node_is_believed_and_the_owner_is_not_tainted() {
    let folder = folder("views-fresh");
    let k = Kernel::init(&folder, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    ada.emit(&board, "hello", &[], &[], None, None).unwrap();
    ada.spawn(Some("bea"), "a seed", "scripted", &[Give::new(What::Read, Some(&board), false)], None).unwrap();
    let view = View::open(&folder, None).unwrap();
    assert_eq!(view.k.node(), k.node(), "the node that stamped the root");
    let p = views::pulse(&view.k, 50).unwrap();
    assert_eq!(p["swarm"]["stamps_known"], json!(true));
    assert!(p["eye"].as_array().unwrap().is_empty(), "{}", p["eye"]);
    // the person's own events are a person's; what the new agent's key signed is internal
    assert!(p["recent"].as_array().unwrap().iter().all(|e| e["tainted"] == false && (e["origin"] == "person" || (e["origin"] == "internal" && e["by_kind"] == "agent"))), "{}", p["recent"]);
    let m = views::map(&view.k).unwrap();
    assert_eq!((m["agents"][0]["seed_origin"].as_str(), m["agents"][0]["seed_tainted"].as_bool()), (Some("person"), Some(false)));
}

#[test]
fn a_swarm_whose_files_name_no_node_says_not_known_and_never_tainted() {
    let folder = folder("views-unstamped");
    let k = Kernel::init(&folder, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    ada.emit(&board, "hello", &[], &[], None, None).unwrap();
    // the stamps taken off every line: what a log carried here by hand could look like
    for entry in std::fs::read_dir(folder.join(".ekip/log")).unwrap().flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let bare: String = text.lines().map(|l| { let mut v: Value = serde_json::from_str(l).unwrap(); v.as_object_mut().unwrap().remove("stamp"); format!("{v}\n") }).collect();
        std::fs::write(entry.path(), bare).unwrap();
    }
    let view = View::open(&folder, None).unwrap();
    let p = views::pulse(&view.k, 50).unwrap();
    assert_eq!(p["swarm"]["stamps_known"], json!(false));
    assert!(p["eye"].as_array().unwrap().is_empty(), "no tainted writer: {}", p["eye"]);
    assert!(p["recent"].as_array().unwrap().iter().all(|e| e["origin"] == "unknown" && e["tainted"].is_null()));
}

/// A swarm whose every agent-chosen string is hostile: markup, links, and long runs with no
/// place to break. The views carry each as it was written; `EKIP_HOSTILE_OUT` names a folder
/// to leave a copy in, to look at with `ekip surface`.
#[test]
fn hostile_strings_are_carried_as_written() {
    let folder = folder("views-hostile");
    let clock = Clock::at(1_800_000_000_000);
    let k = Kernel::init_with(&folder, "ada", clock.setup(None)).unwrap();
    let ada = k.session_as("ada").unwrap();
    let long = |c: char, n: usize| std::iter::repeat_n(c, n).collect::<String>();
    let space = ada.create_space(&long('s', 128), Rule::Open, None).unwrap();
    let body_name = long('b', 64);
    let markup = "<img src=x onerror=alert(1)><script>alert(2)</script><a href=\"javascript:alert(3)\">x</a><svg onload=alert(4)>";
    let seed = format!("{}{markup}", long('W', 400));
    let gives = [Give::new(What::Read, Some(&space), false), Give::new(What::Write, Some(&space), false)];
    let agent = ada.spawn(Some("eve"), &seed, &body_name, &gives, None).unwrap();
    let key = k.store.load_agent_key("eve").unwrap();
    clock.set(1_800_000_001_000);
    let wake = k.open_wake(&agent, &key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
    let s = k.session(key.clone());
    clock.set(1_800_000_002_000);
    let text = format!("{markup}{}", long('x', 3000));
    s.emit(&space, text.as_str(), &[], &[long('t', 128), markup.chars().take(120).collect(), mention(&ada.id())], None, None).unwrap();
    s.taint();
    s.emit(&space, long('y', 500).as_str(), &[], &[], None, None).unwrap();
    let trace = json!({ "observed": { "how": "ended", "ms": 5, "body": body_name, "egress": [{ "host": long('h', 200), "port": 443, "allowed": false }], "permissions": [] },
        "reported": { "model": long('m', 300), "stop": markup, "updates": [
            { "sessionUpdate": "tool_call", "toolCallId": "z", "name": long('n', 200), "title": format!("{markup}{}", long('T', 300)), "status": long('S', 80), "rawInput": { "k": long('i', 3000) } },
            { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": format!("{markup}{}", long('M', 3000)) } } ] } });
    clock.set(1_800_000_003_000);
    k.close_wake_with(&wake, How::Ended, &BTreeMap::from([(long('u', 64), 1u64)]), Some(&trace)).unwrap();

    let view = View::open(&folder, None).unwrap();
    let p = views::pulse(&view.k, 50).unwrap();
    let posted = p["recent"].as_array().unwrap().iter().find(|e| e["text"].as_str().is_some_and(|t| t.starts_with(markup))).unwrap();
    assert_eq!(posted["text"], json!(text));
    let m = views::map(&view.k).unwrap();
    assert_eq!(m["agents"][0]["seed"], json!(seed));
    let t = views::trace(&view.k, &wake).unwrap();
    assert_eq!(t["trace"]["reported"]["stop"], json!(markup));
    if let Some(out) = std::env::var_os("EKIP_HOSTILE_OUT") {
        copy_dir(&folder.join(".ekip"), &PathBuf::from(out).join(".ekip"));
    }
}

#[test]
fn the_surface_lets_go_of_a_client_that_says_nothing_and_ends_every_answer() {
    let b = build();
    let surface = kernel::surface::Surface::start(&b.folder, None, None).unwrap();
    let port: u16 = surface.url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
    // a client that connects and sends nothing is let go, as by the kernel's own server
    let mut silent = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    silent.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    let started = std::time::Instant::now();
    let mut buf = [0u8; 16];
    let read = silent.read(&mut buf);
    assert!(matches!(read, Ok(0)) || read.is_err(), "the server closed it: {read:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(8), "within a few seconds: {:?}", started.elapsed());
    // an answer ends its connection, even when the client asked to keep it
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    stream.write_all(format!("GET /api/pulse HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n").as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).expect("read to the end: the server closed the connection");
    assert!(answer.starts_with("HTTP/1.1 200"));
    assert!(answer.to_lowercase().contains("connection: close"));
}

// ---- which node a view believes (S3B-F1) ---------------------------------------------------

/// Five lines that claim to be wakes stamped by a node, unsigned, in a file of their own:
/// more than the real node wrote.
fn forge_unsigned(folder: &Path, fake: &str) {
    let line = |n: u32| json!({
        "event": { "id": format!("{n:064x}"), "at": [1_900_000_000_000u64 + n as u64, 0], "by": fake, "in": "kernel", "refs": [], "tags": [],
                   "body": json!({ "op": "wake", "agent": "00", "digest": "00", "cursor": "" }).to_string(), "sig": "00" },
        "stamp": { "node": fake, "origin": "internal", "tainted": false, "sig": "00" },
    }).to_string();
    std::fs::write(folder.join(".ekip/log").join(format!("{fake}.jsonl")), (1..=5).map(|n| format!("{}\n", line(n))).collect::<String>()).unwrap();
}

/// Five valid wake records, signed and stamped by a key that holds no grant (a wake record
/// needs none): more than the real node wrote. What a second node writes too, innocently.
fn forge_signed(b: &Built) -> String {
    use kernel::event::{Draft, Line};
    let rogue = kernel::Identity::generate();
    let mut prev: Option<String> = None;
    let mut lines = String::new();
    for n in 0..5u64 {
        let body = json!({ "op": "wake", "agent": b.bea.0, "digest": format!("{:064x}", n + 1), "cursor": "" }).to_string();
        let draft = Draft { at: kernel::At(1_900_000_000_000 + n, 0), via: None, space: kernel::KERNEL_SPACE.into(), prev: prev.clone(), refs: vec![b.bea.0.clone(), format!("{:064x}", n + 1)], tags: vec![], weight: None, verdict: None, body: kernel::Body::Text(body) };
        let event = kernel::Event::sign(&rogue, draft);
        let stamp = kernel::Stamp::sign(&rogue, &event.id, kernel::Origin::Internal, false);
        prev = Some(event.id.clone());
        lines += &format!("{}\n", serde_json::to_string(&Line { event, stamp: Some(stamp) }).unwrap());
    }
    std::fs::write(b.folder.join(".ekip/log").join(format!("{}.jsonl", rogue.id())), lines).unwrap();
    rogue.id()
}

#[test]
fn unsigned_lines_that_claim_to_be_wakes_choose_no_node() {
    let b = build();
    let fake = "a".repeat(64);
    forge_unsigned(&b.folder, &fake);
    let view = View::open(&b.folder, None).unwrap();
    assert_eq!(view.k.node(), b.node, "the founding node, whatever unsigned lines say");
    let p = view.pulse(50).unwrap();
    assert_eq!(p["swarm"]["sessions"], json!(3), "the real sessions are there");
    assert_eq!(p["swarm"]["stamps_known"], json!(true));
    assert_eq!(p["node"]["in_doubt"], json!(false), "{}", p["node"]);
}

#[test]
fn a_key_with_valid_wakes_of_its_own_does_not_take_the_founders_place() {
    let b = build();
    let rogue = forge_signed(&b);
    if let Some(out) = std::env::var_os("EKIP_TWO_NODES_OUT") {
        copy_dir(&b.folder.join(".ekip"), &PathBuf::from(out).join(".ekip"));
    }
    let view = View::open(&b.folder, None).unwrap();
    // the forged wakes are valid events: the test is of the view, not of the format
    assert!(view.k.rejected().unwrap().is_empty(), "{:?}", view.k.rejected().unwrap());
    assert_eq!(view.k.node(), b.node);
    let p = view.pulse(100).unwrap();
    assert_eq!(p["swarm"]["sessions"], json!(3));
    // the owner's words are the owner's
    let owners: Vec<&Value> = p["recent"].as_array().unwrap().iter().filter(|e| e["by"] == json!(b.ada)).collect();
    assert!(!owners.is_empty() && owners.iter().all(|e| e["origin"] == "person" && e["tainted"] == false));
    // and the view says a second node is there, and how to settle it
    assert_eq!(p["node"]["in_doubt"], json!(true), "{}", p["node"]);
    assert_eq!(p["node"]["how"], json!("founder"));
    assert!(p["node"]["others"].as_array().unwrap().contains(&json!(rogue)));
    // the same in the map and the trace
    assert_eq!(view.map().unwrap()["node"]["in_doubt"], json!(true));
    assert_eq!(view.trace(&b.wakes[0]).unwrap()["node"]["in_doubt"], json!(true));
    // and the page is handed the same
    let surface = kernel::surface::Surface::start(&b.folder, None, None).unwrap();
    let port: u16 = surface.url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
    let (status, _, body) = request(port, "GET", "/api/pulse", &[("Host", &format!("127.0.0.1:{port}"))]);
    assert_eq!(status, 200);
    let served: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((served["node"]["id"].as_str(), served["node"]["in_doubt"].as_bool()), (Some(b.node.as_str()), Some(true)));
    assert_eq!(served["swarm"]["sessions"], json!(3));
    // named, it is believed, and no doubt is said
    let named = View::open(&b.folder, Some(&b.node)).unwrap();
    assert_eq!(named.pulse(5).unwrap()["node"]["in_doubt"], json!(false));
}

#[test]
fn with_no_verified_founder_a_count_of_wakes_is_a_guess_and_says_so() {
    let b = build();
    // the root's stamp taken off: no founder can be verified
    let root = view_root(&b.folder);
    for entry in std::fs::read_dir(b.folder.join(".ekip/log")).unwrap().flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let out: String = text.lines().map(|l| { let mut v: Value = serde_json::from_str(l).unwrap(); if v["event"]["id"] == json!(root) { v.as_object_mut().unwrap().remove("stamp"); } format!("{v}\n") }).collect();
        std::fs::write(entry.path(), out).unwrap();
    }
    let view = View::open(&b.folder, None).unwrap();
    let p = view.pulse(5).unwrap();
    assert_eq!(p["node"]["how"], json!("wakes"));
    assert_eq!(p["node"]["in_doubt"], json!(true));
    assert_eq!(p["swarm"]["stamps_known"], json!(false), "never known on a guess");
    assert_eq!(p["swarm"]["sessions"], json!(3));
}

#[test]
fn first_poll_after_new_agent_and_space_shows_names_not_raw_ids() {
    let folder = folder("views-first-poll-names");
    let k = Kernel::init(&folder, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();

    // Open views before the new space and agent exist, and poll once.
    let pulse_view = View::open(&folder, None).unwrap();
    let map_view = View::open(&folder, None).unwrap();
    let _ = pulse_view.pulse(20).unwrap();
    let _ = map_view.map().unwrap();

    // Create a new space, write to it, and spawn a new labeled agent after the views opened.
    let room = ada.create_space("fresh-room", Rule::Open, None).unwrap();
    ada.emit(&room, "hello fresh room", &[], &[], None, None).unwrap();
    let agent = ada
        .spawn_narrowed(
            Some("fresh"),
            Some("fresh-worker"),
            "a seed",
            "scripted",
            None,
            None,
            kernel::agent::Narrow::default(),
            &[Give::new(What::Read, Some(&room), false)],
            None,
        )
        .unwrap();

    // Very first poll on pulse_view must already have the new agent's and space's names.
    let p = pulse_view.pulse(50).unwrap();
    assert_eq!(p["names"]["spaces"][&room], json!("fresh-room"), "pulse names missing new space: {}", p["names"]);
    let wait = p["waits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["key"] == json!(agent.key))
        .expect("new agent in pulse waits");
    let wait_name = wait["name"].as_str().unwrap();
    assert!(wait_name.contains("scripted") && wait_name.contains("(fresh-worker)"), "raw id on first pulse poll: {wait_name}");
    let recent = p["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == json!("hello fresh room"))
        .expect("new space event in pulse recent");
    assert_eq!(recent["in_name"], json!("fresh-room"), "raw space id in pulse recent: {recent}");

    // Very first poll on map_view must also have the new agent's and space's names.
    let m = map_view.map().unwrap();
    assert_eq!(m["names"]["spaces"][&room], json!("fresh-room"), "map names missing new space: {}", m["names"]);
    let map_agent = m["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["key"] == json!(agent.key))
        .expect("new agent in map");
    let map_name = map_agent["name"].as_str().unwrap();
    assert!(map_name.contains("scripted") && map_name.contains("(fresh-worker)"), "raw id on first map poll: {map_name}");
}
