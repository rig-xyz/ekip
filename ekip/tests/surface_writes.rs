//! Step 5, part 2: the surface's first write path. A person answers held actions and undoes
//! actions from the page, only with the cookie the launch address gave out once, only from the
//! page's own origin, and only with JSON. Started without a person, the surface writes nothing.

mod common;

use common::*;
use kernel::holds::{Kind, State, Tier};
use kernel::{Identity, Kernel, Rule, What};
use serde_json::{json, Value};
use std::io::{Read, Write};

fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        text += &format!("{name}: {value}\r\n");
    }
    text += &format!("Content-Length: {}\r\n\r\n{body}", body.len());
    stream.write_all(text.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).unwrap_or("0").parse().unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
    (status, head.to_lowercase(), body.to_string())
}

struct Swarm {
    folder: std::path::PathBuf,
    k: Kernel,
    acts: Vec<String>,
    /// An ordinary event on a board: the page cannot undo it.
    note: String,
    space: String,
    adapter: Identity,
    doer: Identity,
}

fn swarm(name: &str) -> Swarm {
    let folder = folder(name);
    let k = Kernel::init(&folder, "ada").unwrap();
    let ada = k.session_as("ada").unwrap();
    let space = ada.create_space("outbox", Rule::Open, None).unwrap();
    let adapter = Identity::generate();
    ada.declare_outbox(&space, &adapter.id(), &[Kind { name: "publish".into(), tier: Tier::Approval, inverse: true }]).unwrap();
    let doer = Identity::generate();
    k.store.save_key("doer", &doer).unwrap();
    ada.grant(&doer.id(), What::Write, Some(&space), false).unwrap();
    let s = k.session(doer.clone());
    let acts = (0..3).map(|i| s.emit(&space, format!("<b>publish</b> {i}").as_str(), &[], &["do:publish".into()], None, None).unwrap().id).collect();
    k.step_holds(k.now()).unwrap();
    let board = ada.create_space("board", Rule::Open, None).unwrap();
    let note = ada.emit(&board, "a note", &[], &[], None, None).unwrap().id;
    drop(ada);
    drop(s);
    Swarm { folder, k, acts, note, space, adapter, doer }
}

/// Step 6a: the kind's record earns a proposal: actions a person let go, each done.
fn earn(s: &Swarm) {
    let ada = s.k.session_as("ada").unwrap();
    let outbox = s.k.outboxes().unwrap()[0].id.clone();
    ada.grant(&s.adapter.id(), What::Read, Some(&s.space), false).unwrap();
    let mut files = kernel::adapter::Files::new(&s.folder.join("outside")).unwrap();
    let mut follower = kernel::adapter::Follower::new(&outbox, &s.k.node());
    for i in 0..kernel::holds::PROMOTE_AFTER + 3 {
        if i >= 3 {
            s.k.session(s.doer.clone()).emit(&s.space, format!("more {i}").as_str(), &[], &["do:publish".into()], None, None).unwrap();
        }
        s.k.step_holds(s.k.now()).unwrap();
    }
    for c in s.k.cards(s.k.now()).unwrap() {
        if c.state == State::Waiting && c.whole {
            ada.answer(&c.hold, kernel::holds::Say::Yes, &c.shown).unwrap();
        }
    }
    s.k.step_holds(s.k.now()).unwrap();
    follower.step(&s.k.session(s.adapter.clone()), &mut files).unwrap();
    assert_eq!(s.k.kinds(s.k.now()).unwrap()[0].proposal, Some(Tier::Delay));
}

fn port_of(url: &str) -> u16 {
    url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap()
}

#[test]
fn a_person_answers_from_one_browser_with_the_launch_cookie_and_nothing_else_writes() {
    let s = swarm("surface-writes");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let enter = surface.enter.clone().unwrap();
    let token = enter.rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let card = |act: &str| s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    let c0 = card(&s.acts[0]);
    let body = json!({ "hold": c0.hold, "say": "yes", "shown": c0.shown }).to_string();
    let json_type = ("Content-Type", "application/json");

    // no cookie yet: refused before anything is read
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), json_type], &body);
    assert_eq!(status, 401);
    // cards are shown, and the page is told it cannot answer
    let (status, _, cards) = request(port, "GET", "/api/cards", &[("Host", &host)], "");
    assert_eq!(status, 200);
    let cards: Value = serde_json::from_str(&cards).unwrap();
    assert_eq!((cards["cards"].as_array().unwrap().len(), cards["answering"].as_bool()), (3, Some(false)));

    // a wrong token, then the right one once, then never again
    let (status, ..) = request(port, "GET", &format!("/enter/{}", "0".repeat(64)), &[("Host", &host)], "");
    assert_eq!(status, 403);
    let (status, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    assert_eq!(status, 303);
    assert!(head.contains("httponly") && head.contains("samesite=strict"), "{head}");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let (status, ..) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    assert_eq!(status, 403, "the launch address works once");

    // with the cookie, still not from another origin, nor with no origin, nor as a form
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 403);
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", "http://evil.example"), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 403);
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), ("Content-Type", "application/x-www-form-urlencoded")], &body);
    assert_eq!(status, 415);
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &format!("ekip_surface={}", "1".repeat(64))), json_type], &body);
    assert_eq!(status, 401, "another cookie is no cookie");
    let (status, ..) = request(port, "POST", "/api/pulse", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], "{}");
    assert_eq!(status, 405, "only the two write paths take a POST");
    assert_eq!(card(&s.acts[0]).state, State::Waiting);

    // what was shown must be what the action asks for
    let wrong = json!({ "hold": c0.hold, "say": "yes", "shown": "0".repeat(64) }).to_string();
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &wrong);
    assert_eq!(status, 422);

    // the page's own answer
    let (status, _, said) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 200, "{said}");
    let (_, _, cards) = request(port, "GET", "/api/cards", &[("Host", &host), ("Cookie", &cookie)], "");
    assert_eq!(serde_json::from_str::<Value>(&cards).unwrap()["answering"], json!(true));
    s.k.step_holds(s.k.now()).unwrap();
    assert_eq!(card(&s.acts[0]).state, State::Going);

    // an undo, of an action only
    let undo = json!({ "act": s.acts[1] }).to_string();
    let (status, ..) = request(port, "POST", "/api/undo", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &undo);
    assert_eq!(status, 200);
    assert_eq!(card(&s.acts[1]).state, State::Cancelled);
    let not_an_act = json!({ "act": card(&s.acts[2]).hold }).to_string();
    let (status, ..) = request(port, "POST", "/api/undo", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &not_an_act);
    assert_eq!(status, 422);
    let note = json!({ "act": s.note }).to_string();
    let (status, _, said) = request(port, "POST", "/api/undo", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &note);
    assert_eq!(status, 422, "the page undoes actions and nothing else: {said}");
}

#[test]
fn a_surface_started_for_nobody_writes_nothing() {
    let s = swarm("surface-no-writes");
    let surface = kernel::surface::Surface::start(&s.folder, Some(&s.k.node()), None).unwrap();
    assert!(surface.enter.is_none());
    let port = port_of(&surface.url);
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let c0 = s.k.cards(s.k.now()).unwrap().remove(0);
    let body = json!({ "hold": c0.hold, "say": "yes", "shown": c0.shown }).to_string();
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Content-Type", "application/json")], &body);
    assert_eq!(status, 405);
    let (status, ..) = request(port, "GET", &format!("/enter/{}", "0".repeat(64)), &[("Host", &host)], "");
    assert_eq!(status, 404);
    let (status, _, cards) = request(port, "GET", "/api/cards", &[("Host", &host)], "");
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&cards).unwrap()["answering"], json!(false));
}

#[test]
fn a_person_loosens_a_proposed_kind_from_the_page_and_only_with_the_cookie() {
    let s = swarm("surface-promote");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let json_type = ("Content-Type", "application/json");
    // the kinds are shown with the cards
    let (_, _, cards) = request(port, "GET", "/api/cards", &[("Host", &host)], "");
    let cards: Value = serde_json::from_str(&cards).unwrap();
    let kind = &cards["kinds"][0];
    assert_eq!((kind["kind"].as_str(), kind["tier"].as_str(), kind["why"]["how"].as_str()), (Some("publish"), Some("approval"), Some("declared")));
    let outbox = kind["outbox"].as_str().unwrap().to_string();
    let body = json!({ "outbox": outbox, "kind": "publish", "tier": "delay" }).to_string();
    let (status, ..) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", &own), json_type], &body);
    assert_eq!(status, 401);
    let (_, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    // step 6a (S5P3-B3): with no proposal earned, the page loosens nothing
    let (status, _, said) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 422, "{said}");
    assert!(said.contains("proposed"), "{said}");
    earn(&s);
    // and once one is, only to the tier proposed
    let further = json!({ "outbox": outbox, "kind": "publish", "tier": "free" }).to_string();
    let (status, _, said) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &further);
    assert_eq!(status, 422, "{said}");
    assert_eq!(s.k.kinds(s.k.now()).unwrap()[0].tier, Tier::Approval);
    let (status, ..) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", "http://evil.example"), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 403);
    let (status, _, said) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 200, "{said}");
    assert_eq!(s.k.kinds(s.k.now()).unwrap()[0].tier, Tier::Delay);
    // a promote that does not loosen is refused
    let (status, ..) = request(port, "POST", "/api/promote", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], &body);
    assert_eq!(status, 422);
}

#[test]
fn s5p2_f2_the_page_approves_only_a_body_it_showed_whole() {
    let s = swarm("surface-blob");
    let doer = s.k.store.load_key("doer").unwrap();
    let space = s.k.outboxes().unwrap()[0].space.clone();
    let session = s.k.session(doer);
    let shown_whole = session.emit(&space, "a".repeat(5_000).as_str(), &[], &["do:publish".into()], None, None).unwrap().id;
    let too_long = session.emit(&space, "b".repeat(kernel::outbox::SHOWN_MAX + 1).as_str(), &[], &["do:publish".into()], None, None).unwrap().id;
    let not_text = session.emit(&space, vec![0xffu8, 0xfe, 0x00, 0x01], &[], &["do:publish".into()], None, None).unwrap().id;
    s.k.step_holds(s.k.now()).unwrap();
    let card = |act: &str| s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    assert!(card(&shown_whole).whole && card(&shown_whole).text.as_deref().map(str::len) == Some(5_000), "a blob of text under the cap is shown whole");
    assert!(!card(&too_long).whole && card(&too_long).text.is_none());
    assert!(!card(&not_text).whole && card(&not_text).text.is_none());
    // an inline body is whole, as before
    assert!(card(&s.acts[0]).whole);

    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let (_, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let say = |act: &str, say: &str| {
        let c = card(act);
        let body = json!({ "hold": c.hold, "say": say, "shown": c.shown }).to_string();
        request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), ("Content-Type", "application/json")], &body)
    };
    let (status, _, said) = say(&too_long, "yes");
    assert_eq!(status, 422);
    assert!(said.contains("ekip fetch") && said.contains("ekip answer"), "{said}");
    assert_eq!(say(&not_text, "yes").0, 422);
    assert_eq!(say(&shown_whole, "yes").0, 200);
    assert_eq!(say(&too_long, "no").0, 200, "a no is always possible");
}

#[test]
fn s5p2_b1_b2_a_head_spends_nothing_and_a_writes_origin_is_its_own_host() {
    let s = swarm("surface-b1b2");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let (status, ..) = request(port, "HEAD", &format!("/enter/{token}"), &[("Host", &host)], "");
    assert_ne!(status, 303, "a HEAD does not spend the token");
    let (status, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    assert_eq!(status, 303, "the token is still there");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let c = s.k.cards(s.k.now()).unwrap().remove(0);
    let body = json!({ "hold": c.hold, "say": "no", "shown": c.shown }).to_string();
    // the other spelling of this machine is another origin
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &format!("http://localhost:{port}")), ("Cookie", &cookie), ("Content-Type", "application/json")], &body);
    assert_eq!(status, 403);
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &format!("http://127.0.0.1:{port}")), ("Cookie", &cookie), ("Content-Type", "application/json")], &body);
    assert_eq!(status, 200);
}

/// C2 (review of 6f/6g): an action sends what it refers to, so the page approves only an action
/// whose body and every referred item it showed whole. A short body pointing at a large item is
/// not approved from the page; the card carries what the page shows.
#[test]
fn c2_the_page_approves_only_what_it_showed_whole_refs_included() {
    let s = swarm("surface-refs");
    let ada = s.k.session_as("ada").unwrap();
    let board = s.k.space_id("board").unwrap();
    ada.grant(&s.doer.id(), What::Read, Some(&board), false).unwrap();
    ada.grant(&s.doer.id(), What::Write, Some(&board), false).unwrap();
    let session = s.k.session(s.doer.clone());
    let big = session.emit(&board, "c".repeat(kernel::outbox::SHOWN_MAX + 1).as_str(), &[], &[], None, None).unwrap().id;
    let small = session.emit(&board, "a small diff", &[], &[], None, None).unwrap().id;
    let points_far = session.emit(&s.space, "send it", std::slice::from_ref(&big), &["do:publish".into()], None, None).unwrap().id;
    let points_near = session.emit(&s.space, "send this", std::slice::from_ref(&small), &["do:publish".into()], None, None).unwrap().id;
    s.k.step_holds(s.k.now()).unwrap();
    let card = |act: &str| s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    let far = card(&points_far);
    assert!(far.whole && !far.all_whole() && far.refs[0].id == big && far.refs[0].text.is_none());
    let near = card(&points_near);
    assert!(near.all_whole() && near.refs[0].text.as_deref() == Some("a small diff"));

    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let (_, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let say = |act: &str, say: &str| {
        let c = card(act);
        let body = json!({ "hold": c.hold, "say": say, "shown": c.shown }).to_string();
        request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), ("Content-Type", "application/json")], &body)
    };
    let (status, _, said) = say(&points_far, "yes");
    assert_eq!(status, 422, "{said}");
    assert!(said.contains(&big), "{said}");
    assert_eq!(say(&points_near, "yes").0, 200);
    assert_eq!(say(&points_far, "no").0, 200, "a no is always possible");
}

#[test]
fn surface_cards_report_revert_failed_and_gate_undo_on_inverse() {
    let s = swarm("surface-revert-failed");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let host = format!("127.0.0.1:{port}");
    // approve first action, mark forward done, undo it, then record a refused inverse done
    s.k.session_as("ada").unwrap().grant(&s.adapter.id(), What::Read, Some(&s.space), false).unwrap();
    let card = s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == s.acts[0]).unwrap();
    s.k.session_as("ada").unwrap().answer(&card.hold, kernel::holds::Say::Yes, &card.shown).unwrap();
    s.k.step_holds(s.k.now()).unwrap();
    let adapter_session = s.k.session(s.adapter.clone());
    let mut follower = kernel::adapter::Follower::new(&card.outbox, &s.k.node());
    struct FailRevert;
    impl kernel::adapter::Outside for FailRevert {
        fn apply(&mut self, act: &str, _kind: &str, _body: &[u8], _refs: &[kernel::adapter::Sent]) -> Result<String, String> {
            Ok(format!("ext-{act}"))
        }
        fn revert(&mut self, _act: &str, _kind: &str, _outside: Option<&str>) -> Result<(), String> {
            Err("take-back refused".into())
        }
    }
    let mut out = FailRevert;
    assert_eq!(follower.step(&adapter_session, &mut out).unwrap(), 1);
    s.k.session_as("ada").unwrap().undo(&s.acts[0]).unwrap();
    s.k.step_holds(s.k.now()).unwrap();
    assert_eq!(follower.step(&adapter_session, &mut out).unwrap(), 1);

    let (status, _, body) = request(port, "GET", "/api/cards", &[("Host", &host)], "");
    assert_eq!(status, 200);
    let data: Value = serde_json::from_str(&body).unwrap();
    let c = data["cards"].as_array().unwrap().iter().find(|c| c["act"] == s.acts[0]).unwrap();
    assert_eq!(c["state"], json!("revert_failed"));
    assert_eq!(c["error"], json!("take-back refused"));
    assert_eq!(c["outside"], json!(format!("ext-{}", s.acts[0])));

    let (status, _, js) = request(port, "GET", "/app.js", &[("Host", &host)], "");
    assert_eq!(status, 200);
    assert!(js.contains("revert_failed:"), "STATE5 should map revert_failed");
    assert!(js.contains("kind && kind.inverse"), "Undo button for going/done cards should check kind.inverse");
}

#[test]
fn start_for_validates_person_root_and_node_and_app_js_flags_unseen_card_chars() {
    let s = swarm("surface-start-for");
    // non-person key (doer is not named a person) is refused at start_for
    let err = kernel::surface::Surface::start_for(&s.folder, None, None, "doer").err().expect("non-person must be refused at startup");
    assert!(err.to_string().contains("not a person"), "{err}");

    // person without root grant is refused at start_for
    let bob = Identity::generate();
    s.k.store.save_key("bob", &bob).unwrap();
    s.k.session_as("ada").unwrap().name_person(&bob.id()).unwrap();
    let err = kernel::surface::Surface::start_for(&s.folder, None, None, "bob").err().expect("person without root must be refused at startup");
    assert!(err.to_string().contains("root grant"), "{err}");

    // --as combined with a different --node is refused at start_for
    let other_node = "a".repeat(64);
    let err = kernel::surface::Surface::start_for(&s.folder, Some(&other_node), None, "ada").err().expect("mismatched --node with --as must be refused");
    assert!(err.to_string().contains("--node"), "{err}");

    // valid root person starts cleanly and serves app.js with bidi/unseen flagging for cards
    let surface = kernel::surface::Surface::start_for(&s.folder, None, None, "ada").unwrap();
    let port = port_of(&surface.url);
    let host = format!("127.0.0.1:{port}");
    let (status, _, js) = request(port, "GET", "/app.js", &[("Host", &host)], "");
    assert_eq!(status, 200);
    assert!(js.contains("visibleText") && js.contains("hidden characters"), "app.js should sanitize and flag hidden/bidi characters in card text");
}

/// History pass: three rules of the write path that had no check of their own. Each is shown
/// to fail when the line that carries it is removed (see the commit message).
#[test]
fn a_write_with_every_credential_is_still_refused_when_the_browser_says_cross_site_the_cookie_name_is_exact_and_bad_bodies_change_nothing() {
    let s = swarm("surface-history-rules");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    assert!(surface.url.starts_with("http://127.0.0.1:"), "the surface listens on the loopback address: {}", surface.url);
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let json_type = ("Content-Type", "application/json");
    let (_, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let secret = cookie.split_once('=').unwrap().1.to_string();
    let c0 = s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == s.acts[0]).unwrap();
    let body = json!({ "hold": c0.hold, "say": "yes", "shown": c0.shown }).to_string();
    let still_waiting = || s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == s.acts[0]).unwrap().state == State::Waiting;

    // rule 1: a request a browser marks as made by a page of another site is no write, even
    // with the cookie, the page's own Origin and JSON
    for site in ["cross-site", "same-site"] {
        let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), ("Sec-Fetch-Site", site), json_type], &body);
        assert_eq!(status, 403, "{site}");
    }
    assert!(still_waiting());

    // rule 2: the cookie is found by its exact name: a name that merely ends in it is no cookie
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &format!("x{cookie}")), json_type], &body);
    assert_eq!(status, 401, "another name is no cookie");
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &format!("ekip_surface={secret}0")), json_type], &body);
    assert_eq!(status, 401, "a secret with more after it is no secret");
    assert!(still_waiting());

    // rule 3: a body that is not what a write names is refused before the kernel is asked
    let hold = c0.hold.clone();
    let bad = [
        ("/api/answer", "not json".to_string()),
        ("/api/answer", json!({ "hold": hold, "say": "maybe", "shown": c0.shown }).to_string()),
        ("/api/answer", json!({ "hold": "abc", "say": "yes", "shown": c0.shown }).to_string()),
        ("/api/answer", json!({ "hold": hold, "say": "yes" }).to_string()),
        ("/api/undo", json!({ "act": "../../etc" }).to_string()),
        ("/api/promote", json!({ "outbox": s.space, "kind": "line\nbreak", "tier": "delay" }).to_string()),
        ("/api/promote", json!({ "outbox": s.space, "kind": "k".repeat(65), "tier": "delay" }).to_string()),
        ("/api/promote", json!({ "outbox": s.space, "kind": "publish", "tier": "nonsense" }).to_string()),
    ];
    for (path, text) in &bad {
        let (status, head, _) = request(port, "POST", path, &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], text);
        assert_eq!(status, 400, "{path} {text}");
        assert!(head.contains("content-security-policy") && head.contains("no-store"), "a refusal is as hardened as an answer: {head}");
    }
    assert!(still_waiting());

    // and the right cookie among others still writes
    let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", &format!("a=b; {cookie}; c=d")), json_type], &body);
    assert_eq!(status, 200);
}

/// State model of the write path (found by drawing the states, not by a defect): a card moves
/// Waiting -> Going | Cancelled, and the page may write again to a card that already moved.
/// A second answer, an answer after an undo, and a second undo must each leave the log as the
/// first write left it. And before the launch address is opened, an empty or guessed cookie is
/// no cookie.
#[test]
fn a_card_that_moved_is_not_moved_again_from_the_page() {
    let s = swarm("surface-states");
    let surface = kernel::surface::Surface::start_for(&s.folder, Some(&s.k.node()), None, "ada").unwrap();
    let port = port_of(&surface.url);
    let token = surface.enter.clone().unwrap().rsplit('/').next().unwrap().to_string();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://127.0.0.1:{port}");
    let json_type = ("Content-Type", "application/json");
    let card = |act: &str| s.k.cards(s.k.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
    let (c0, c1) = (card(&s.acts[0]), card(&s.acts[1]));
    let yes0 = json!({ "hold": c0.hold, "say": "yes", "shown": c0.shown }).to_string();
    let no0 = json!({ "hold": c0.hold, "say": "no", "shown": c0.shown }).to_string();
    let yes1 = json!({ "hold": c1.hold, "say": "yes", "shown": c1.shown }).to_string();

    // armed, not entered: an empty cookie value is no cookie
    for cookie in ["ekip_surface=", "ekip_surface", ""] {
        let (status, ..) = request(port, "POST", "/api/answer", &[("Host", &host), ("Origin", &own), ("Cookie", cookie), json_type], &yes0);
        assert_eq!(status, 401, "cookie {cookie:?} before entry");
    }
    let (_, head, _) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let post = |path: &str, body: &str| request(port, "POST", path, &[("Host", &host), ("Origin", &own), ("Cookie", &cookie), json_type], body).0;
    // a refused second entry does not rotate the cookie
    let (status, ..) = request(port, "GET", &format!("/enter/{token}"), &[("Host", &host)], "");
    assert_eq!(status, 403);

    // answered yes, then yes again, then no: one answer in the log
    let before = s.k.cards(s.k.now()).unwrap().len();
    assert_eq!(post("/api/answer", &yes0), 200);
    let (second, third) = (post("/api/answer", &yes0), post("/api/answer", &no0));
    assert_eq!((second, third), (422, 422), "a hold answered is not answered again");
    assert_eq!(s.k.cards(s.k.now()).unwrap().len(), before);

    // undone, then undone again, then answered
    assert_eq!(post("/api/undo", &json!({ "act": s.acts[1] }).to_string()), 200);
    assert_eq!(card(&s.acts[1]).state, State::Cancelled);
    assert_eq!(post("/api/undo", &json!({ "act": s.acts[1] }).to_string()), 422, "undone twice");
    assert_eq!(post("/api/answer", &yes1), 422, "a cancelled action is not approved after");
    assert_eq!(card(&s.acts[1]).state, State::Cancelled);
}
