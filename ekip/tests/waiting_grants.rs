//! A grant written by a tainted session counts for nothing, live, after a rebuild, and for a line
//! written around the kernel. A person who wants it gives the same, by the command they are shown.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::{Agent, Give, Narrow};
use kernel::{Error, Identity, Op, Refusal, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

/// Run a command as the person would type it.
fn person_types(w: &World, line: &str) {
    let words: Vec<&str> = line.split(' ').skip(1).map(|word| if word == "<you>" { "ada" } else { word }).collect();
    let out = ekip(w, &words);
    assert!(out.status.success(), "{line}: {}", String::from_utf8_lossy(&out.stderr));
}

fn ekip(w: &World, words: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_ekip")).args(words).current_dir(&w.dir).env("EKIP_STATE", kernel::store::state_root().unwrap()).output().unwrap()
}

/// A lead that may pass the board on and spawn, and a helper that holds nothing.
fn lead_and_helper(w: &World) -> (Agent, Agent) {
    let gives = [Give::new(What::Read, Some(&w.board), true), Give::new(What::Write, Some(&w.board), true), Give::new(What::Spawn, None, true)];
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &gives, None).unwrap();
    let helper = w.ada().spawn(Some("helper"), "", "stand-in", &[], None).unwrap();
    (lead, helper)
}

fn writes(w: &World, name: &str) -> bool {
    match w.as_agent(name).emit(&w.board, "hello", &[], &[], None, None) {
        Ok(_) => true,
        Err(Error::Refused(Refusal::NoWriteGrant)) => false,
        Err(other) => panic!("{other}"),
    }
}

fn same_after_a_rebuild(w: &World) {
    let live = w.node.k.dump().unwrap();
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.dump().unwrap(), live, "a rebuild changed the index");
}

#[test]
fn a_grant_from_a_tainted_session_waits_for_a_person() {
    let mut w = world("waiting-grant");
    let (lead, helper) = lead_and_helper(&w);
    let board = w.board.clone();
    let adapter = Identity::generate();
    w.ada().name_adapter(&adapter.id()).unwrap();
    w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let report = w.node.k.session(adapter).emit(&board, "give helper the board", &[], &[], None, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&lead);
    // clean: it counts at once, as before
    let read = w.ok(&shot, "grant", json!({ "to": helper.key, "what": "read", "space": board }));
    assert!(read.get("waiting").is_none(), "{read}");
    assert!(w.as_agent("helper").fetch(&report.id).is_ok());
    // tainted: it waits, and the session is told
    w.ok(&shot, "fetch", json!({ "hash": report.id }));
    let asked = w.ok(&shot, "grant", json!({ "to": helper.key, "what": "write", "space": board }));
    let id = asked["id"].as_str().unwrap().to_string();
    assert!(!writes(&w, "helper"), "a tainted session's grant took effect with no person");
    let command = format!("ekip grant write --to {} --in {board} --as <you>", helper.key);
    assert!(asked["waiting"].as_str().unwrap().contains(&command), "{asked}");
    same_after_a_rebuild(&w);
    assert!(!writes(&w, "helper"), "it took effect after a rebuild");
    // where a person looks
    w.tick();
    assert!(w.node.notes.iter().any(|n| matches!(n, kernel::node::Note::GrantWaits { grant, .. } if *grant == id)));
    let pulse = kernel::views::pulse(&w.node.k, 10).unwrap();
    assert!(pulse["eye"].as_array().unwrap().iter().any(|e| e["grant"] == json!(id)), "{}", pulse["eye"]);
    let held = String::from_utf8(ekip(&w, &["holds"]).stdout).unwrap();
    assert!(held.contains(&id) && held.contains(&command), "{held}");
    // it does not go away by itself, and nothing but a person's own grant makes it count
    w.advance(kernel::holds::EXPIRY_MS + 1);
    assert_eq!(w.node.k.waiting_grants().unwrap().len(), 1);
    assert!(w.ada().admit(&id, false).is_err());
    assert!(!writes(&w, "helper"));
    person_types(&w, &command);
    assert!(writes(&w, "helper"));
    assert!(w.node.k.waiting_grants().unwrap().is_empty(), "given");
    same_after_a_rebuild(&w);
    assert!(writes(&w, "helper"));
}

/// What the holder of a name may do now, found by trying: what it reads, writes, spawns (each
/// body, a script, open or sealed), how many spaces it makes, and what it passes on.
fn may(w: &World, name: &str) -> Vec<String> {
    let s = w.as_agent(name);
    let third = Identity::generate().id();
    let mut can = Vec::new();
    let mut tried = |what: &str, yes: bool| can.extend(yes.then(|| what.to_string()));
    let there = w.ada().emit(&w.board, "there", &[], &[], None, None).unwrap().id;
    tried("read", s.fetch(&there).is_ok());
    tried("write", s.emit(&w.board, "hello", &[], &[], None, None).is_ok());
    let gives = [
        Give::new(What::Root, None, false),
        Give::new(What::Read, Some(&w.board), false),
        Give::new(What::Write, Some(&w.board), false),
        Give::new(What::Space, None, false),
        Give::new(What::Spawn, None, false),
        Give { bodies: Some(vec!["stand-in".into()]), ..Give::new(What::Spawn, None, false) },
        Give { scripts: true, ..Give::new(What::Spawn, None, false) },
        Give { bodies: Some(vec!["--pass".into()]), scripts: true, ..Give::new(What::Spawn, None, false) },
    ];
    for give in &gives {
        tried(&format!("pass on {give:?}"), s.give_with(&third, give).is_ok());
    }
    for body in ["stand-in", "--pass", "other"] {
        if let Ok(child) = s.spawn(None, "", body, &[], None) {
            tried(&format!("spawn {body}, sealed {}", child.sealed), true);
        }
    }
    let script = w.ada().emit(&w.board, "true", &[], &[], None, None).unwrap().id;
    w.ada().give_with(&s.id(), &Give::new(What::Read, Some(&w.board), false)).unwrap();
    tried("spawn a script", s.spawn_script(None, None, "", "sh", &script, &[], None).is_ok());
    let spaces = (0..10).filter(|n| s.create_space(&format!("{name}-{n}"), kernel::Rule::Open, None).is_ok()).count();
    tried(&format!("make {spaces} spaces"), true);
    can
}

/// A lead that may pass everything on, sealed or not.
fn able_lead(w: &World, sealed: bool) -> Agent {
    let sh = kernel::body::Interpreter { path: "/bin/sh".into(), read: vec![] };
    kernel::body::set_interpreters(&w.node.k.store, &[("sh".to_string(), sh)].into()).unwrap();
    let gives = [Give::new(What::Root, None, true), Give { scripts: true, ..Give::new(What::Spawn, None, true) }];
    let narrow = Narrow { sealed, writes: None };
    w.ada().spawn_narrowed(Some("lead"), None, "", "stand-in", None, None, narrow, &gives, None).unwrap()
}

/// Every kind of grant with every restriction it can carry: the command shown gives those terms
/// and no others. The receiver may then do what a twin may that a person gave the same terms
/// directly, and the request is no longer listed.
#[test]
fn the_command_a_person_is_shown_gives_exactly_what_was_asked() {
    let bodies = |names: &[&str]| Some(strings(names));
    let mut cases = Vec::new();
    for pass in [false, true] {
        cases.extend([What::Root, What::Read, What::Write].map(|what| (what, None, false, None, pass)));
        cases.extend([None, Some(1), Some(3), Some(9)].map(|cap| (What::Space, None, false, cap, pass)));
        for scripts in [false, true] {
            // the name of a body may look like a flag
            cases.extend([None, bodies(&["stand-in"]), bodies(&["stand-in", "--pass"])].map(|b| (What::Spawn, b, scripts, None, pass)));
        }
    }
    for (n, (what, bodies, scripts, cap, pass)) in cases.into_iter().enumerate() {
        let w = world(&format!("waiting-exact-{n}"));
        let lead = able_lead(&w, false);
        let [helper, twin] = ["helper", "twin"].map(|name| w.ada().spawn(Some(name), "", "stand-in", &[], None).unwrap());
        let op = |to: &Agent| Op::Grant { to: to.key.clone(), what, space: what.on_a_space().then(|| w.board.clone()), pass, bodies: bodies.clone(), scripts: scripts.then_some(true), spaces: cap };
        // written as a record: no call lets an agent name a cap
        let spaces = w.ada().grant_spaces_passable(&lead.key, Some(9), true).unwrap().id;
        let via = if what == What::Space { spaces } else { grant_to(&w, &lead.key, if what == What::Spawn { what } else { What::Root }) };
        let refs: Vec<String> = what.on_a_space().then(|| w.board.clone()).into_iter().collect();
        let asked = forge(&w.node.k, &w.node.k.store.load_agent_key("lead").unwrap(), KERNEL_SPACE, Some(&via), &serde_json::to_string(&op(&helper)).unwrap(), &refs, None, None);
        let waiting = w.node.k.waiting_grants().unwrap();
        assert_eq!(waiting.iter().map(|g| &g.id).collect::<Vec<_>>(), [&asked.id], "{:?}", w.node.k.rejected());
        let command = waiting[0].command().unwrap_or_else(|| panic!("{:?}: {}", op(&helper), waiting[0].how()));
        person_types(&w, &command);
        assert!(w.node.k.waiting_grants().unwrap().is_empty(), "still waits after `{command}`");
        let given = lines(&w.node.k, &w.ada().id()).last().map(|l| serde_json::from_str::<kernel::Line>(l).unwrap().event).unwrap();
        let kernel::Body::Text(given) = given.body else { panic!() };
        assert_eq!(given, serde_json::to_string(&op(&helper)).unwrap(), "`{command}`");
        match what {
            What::Space => w.ada().grant_spaces_passable(&twin.key, cap, pass).unwrap(),
            _ => w.ada().give_with(&twin.key, &Give { what, space: what.on_a_space().then(|| w.board.clone()), pass, bodies: bodies.clone(), scripts }).unwrap(),
        };
        assert_eq!(may(&w, "helper"), may(&w, "twin"), "`{command}`");
    }
}

/// Five requests at once wait in the order they were asked, and each command shown takes its own
/// request off the list and leaves the others.
#[test]
fn five_requests_at_once_wait_in_order_and_are_given_one_by_one() {
    let w = world("waiting-five");
    let (lead, helper) = lead_and_helper(&w);
    w.ada().give_with(&lead.key, &Give { scripts: true, ..Give::new(What::Spawn, None, true) }).unwrap();
    let spaces = w.ada().grant_spaces_passable(&lead.key, None, true).unwrap().id;
    let session = w.as_agent("lead");
    session.taint();
    let some = Give { bodies: Some(strings(&["stand-in", "other"])), scripts: true, ..Give::new(What::Spawn, None, true) };
    let capped = serde_json::to_string(&Op::Grant { to: helper.key.clone(), what: What::Space, space: None, pass: false, bodies: None, scripts: None, spaces: Some(3) }).unwrap();
    let mut asked = vec![
        session.grant(&helper.key, What::Read, Some(&w.board), true).unwrap().id,
        session.give_with(&helper.key, &some).unwrap().id,
        session.give_with(&helper.key, &Give::new(What::Spawn, None, false)).unwrap().id,
        session.give_with(&helper.key, &Give::new(What::Space, None, true)).unwrap().id,
        // no call lets an agent name a cap, and the record can say one
        forge(&w.node.k, &w.node.k.store.load_agent_key("lead").unwrap(), KERNEL_SPACE, Some(&spaces), &capped, &[], None, None).id,
    ];
    let waiting = || w.node.k.waiting_grants().unwrap();
    while !asked.is_empty() {
        assert_eq!(waiting().into_iter().map(|g| g.id).collect::<Vec<_>>(), asked);
        // from the middle, so that the order of what is left is not the order it is given in
        let at = asked.len() / 2;
        person_types(&w, &waiting()[at].command().unwrap());
        asked.remove(at);
    }
    assert!(waiting().is_empty());
    same_after_a_rebuild(&w);
}

/// The record of the grant of `what` that `to` holds from a person.
fn grant_to(w: &World, to: &str, what: What) -> String {
    let given = lines(&w.node.k, &w.ada().id()).into_iter().map(|l| serde_json::from_str::<kernel::Line>(&l).unwrap().event);
    let is = |e: &kernel::Event| matches!(&e.body, kernel::Body::Text(t) if matches!(serde_json::from_str(t), Ok(Op::Grant { to: t, what: w, .. }) if t == to && w == what));
    given.into_iter().find(is).unwrap().id
}

/// No command is shown where it would give more than was asked, in any of the places that show
/// one: they say so in words.
fn has_no_command(w: &World, says: &[&str]) {
    let waiting = w.node.k.waiting_grants().unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].command(), None);
    let pulse = kernel::views::pulse(&w.node.k, 10).unwrap();
    let eye = pulse["eye"].as_array().unwrap().iter().find(|e| e["grant"] == json!(waiting[0].id)).unwrap()["why"].as_str().unwrap().to_string();
    let held = String::from_utf8(ekip(w, &["holds"]).stdout).unwrap();
    let told = kernel::prompt::grant_waits(&waiting[0].how());
    for said in [eye, held, told] {
        assert!(!said.contains("grant spawn") && !said.contains("grant root"), "a broader command: {said}");
        assert!(says.iter().all(|s| said.contains(s)), "{said}");
    }
    let line = String::from_utf8(ekip(w, &["holds", "--json"]).stdout).unwrap();
    let line: serde_json::Value = line.lines().map(|l| serde_json::from_str(l).unwrap()).find(|v: &serde_json::Value| v.get("waiting_grant").is_some()).unwrap();
    assert!(line["command"].is_null() && line["how"] == json!(waiting[0].how()), "{line}");
}

/// `ekip grant` with no `--body` allows every body, so it cannot say "none".
#[test]
fn a_spawn_grant_that_allows_no_body_is_shown_with_no_command() {
    for (n, (scripts, pass)) in [(false, false), (false, true), (true, false), (true, true)].into_iter().enumerate() {
        let w = world(&format!("waiting-no-body-{n}"));
        able_lead(&w, false);
        let helper = w.ada().spawn(Some("helper"), "", "stand-in", &[], None).unwrap();
        let lead = w.as_agent("lead");
        lead.taint();
        lead.give_with(&helper.key, &Give { what: What::Spawn, space: None, pass, bodies: Some(vec![]), scripts }).unwrap();
        has_no_command(&w, &["cannot give it as asked", "allows every body", if scripts { "beside --scripts" } else { "can be left as it is" }]);
    }
}

/// What a sealed agent passes on makes only sealed agents, and a person's grant is not so
/// limited, unless its receiver is sealed too.
#[test]
fn a_grant_limited_to_sealed_agents_has_a_command_only_for_a_sealed_receiver() {
    for (n, what) in [What::Spawn, What::Root].into_iter().enumerate() {
        for sealed in [false, true] {
            let mut w = world(&format!("waiting-sealed-{n}-{sealed}"));
            able_lead(&w, true);
            let helper = w.ada().spawn_narrowed(Some("helper"), None, "", "stand-in", None, None, Narrow { sealed, writes: None }, &[], None).unwrap();
            w.advance(SETTLE);
            let lead = w.as_agent("lead");
            lead.taint();
            lead.give_with(&helper.key, &Give::new(what, None, true)).unwrap();
            if !sealed {
                has_no_command(&w, &["cannot give it as asked", "limited to sealed agents", "ekip spawn --sealed"]);
                continue;
            }
            let command = w.node.k.waiting_grants().unwrap()[0].command().unwrap();
            person_types(&w, &command);
            assert!(w.node.k.waiting_grants().unwrap().is_empty());
            let kid = w.as_agent("helper").spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
            assert!(kid.sealed, "`{command}` gave more than was asked");
        }
    }
}

/// Nobody is asked about a grant to an agent that is no more.
#[test]
fn a_grant_to_an_undone_agent_is_not_shown() {
    let w = world("waiting-undone");
    let (_, helper) = lead_and_helper(&w);
    let lead = w.as_agent("lead");
    lead.taint();
    lead.grant(&helper.key, What::Write, Some(&w.board), false).unwrap();
    assert_eq!(w.node.k.waiting_grants().unwrap().len(), 1);
    w.ada().undo(&helper.id).unwrap();
    assert!(w.node.k.waiting_grants().unwrap().is_empty());
}

#[test]
fn a_tainted_spawn_still_hands_its_child_its_grants_and_what_the_child_passes_on_waits() {
    let w = world("waiting-spawn");
    let (_, helper) = lead_and_helper(&w);
    let lead = w.as_agent("lead");
    lead.taint();
    lead.spawn(Some("kid"), "do this", "stand-in", &[Give::new(What::Write, Some(&w.board), true)], None).unwrap();
    assert!(writes(&w, "kid"), "a child starts tainted, and works as before");
    let kid = w.as_agent("kid");
    kid.taint();
    kid.grant(&helper.key, What::Write, Some(&w.board), false).unwrap();
    assert!(!writes(&w, "helper"));
    same_after_a_rebuild(&w);
    assert!(writes(&w, "kid") && !writes(&w, "helper"));
}

#[test]
fn a_tainted_session_cannot_widen_a_child_it_spawned_while_clean() {
    let w = world("waiting-clean-child");
    lead_and_helper(&w);
    let kid = w.as_agent("lead").spawn(Some("kid"), "", "stand-in", &[], None).unwrap();
    let lead = w.as_agent("lead");
    lead.taint();
    lead.grant(&kid.key, What::Write, Some(&w.board), false).unwrap();
    assert!(!writes(&w, "kid"), "the child starts clean, so the grant waits");
}

#[test]
fn a_grant_written_around_the_kernel_waits_too() {
    let w = world("waiting-forged");
    let (_, helper) = lead_and_helper(&w);
    let k = &w.node.k;
    let lead = k.store.load_agent_key("lead").unwrap();
    // the grant it would rest on: ada's, of write on the board, that may be passed on
    let via = lines(k, &k.store.load_any("ada").unwrap().id())
        .iter()
        .map(|l| serde_json::from_str::<kernel::Line>(l).unwrap().event)
        .find(|e| matches!(&e.body, kernel::Body::Text(t) if matches!(serde_json::from_str(t), Ok(Op::Grant { to, what: What::Write, .. }) if to == lead.id())))
        .unwrap()
        .id;
    let op = serde_json::to_string(&Op::Grant { to: helper.key.clone(), what: What::Write, space: Some(w.board.clone()), pass: false, bodies: None, scripts: None, spaces: None }).unwrap();
    forge(k, &lead, KERNEL_SPACE, Some(&via), &op, std::slice::from_ref(&w.board), None, None);
    k.rebuild().unwrap();
    assert!(k.rejected().unwrap().is_empty(), "a valid record: {:?}", k.rejected());
    assert!(!writes(&w, "helper"), "nobody stamped it, and it took effect");
}

/// The two-tier recipe agents are given (`starter/topologies.md`), with the grants it names, from
/// a lead that has read outside content: the sub-lead makes its space, spawns a helper and shares
/// the space with it, all with no person, and can hand neither right on.
#[test]
fn the_two_tier_recipe_works_with_the_grants_it_names() {
    let w = world("waiting-two-tier");
    let recipe = include_str!("../starter/topologies.md").lines().skip_while(|l| !l.contains("Two-Tier")).find(|l| l.contains("*How:*")).unwrap();
    let named: Vec<Give> = recipe
        .split('`')
        .filter(|code| code.starts_with("{\"what\""))
        .map(|code| serde_json::from_str::<serde_json::Value>(&code.replace("[...]", "[\"stand-in\"]")).unwrap())
        .map(|v| Give { what: serde_json::from_value(v["what"].clone()).unwrap(), space: None, pass: v["pass"].as_bool().unwrap(), bodies: v.get("bodies").map(|b| serde_json::from_value(b.clone()).unwrap()), scripts: false })
        .collect();
    assert_eq!(named.iter().map(|g| g.what).collect::<Vec<_>>(), [What::Spawn, What::Space]);
    // as `ekip up` gives them to the lead (`main.rs`)
    let lead = w.ada().spawn(Some("lead"), "", "stand-in", &[Give::new(What::Spawn, None, true)], None).unwrap();
    w.ada().grant_spaces_passable(&lead.key, Some(16), true).unwrap();
    let lead = w.as_agent("lead");
    lead.taint();
    lead.spawn(Some("sub"), "", "stand-in", &named, None).unwrap();
    let sub = w.as_agent("sub");
    sub.taint();
    let branch = sub.create_space("branch", kernel::Rule::Open, None).unwrap();
    let share = [Give::new(What::Read, Some(&branch), false), Give::new(What::Write, Some(&branch), false)];
    let helper = sub.spawn(Some("sub-helper"), "", "stand-in", &share, None).unwrap();
    w.as_agent("sub-helper").emit(&branch, "found it", &[], &[], None, None).unwrap();
    sub.emit(&branch, "good", &[], &[], None, None).unwrap();
    assert!(w.node.k.waiting_grants().unwrap().is_empty(), "nothing in the recipe waits for a person");
    for right in &named {
        assert!(sub.give_with(&helper.key, right).is_err(), "{:?} can be handed on", right.what);
    }
}
