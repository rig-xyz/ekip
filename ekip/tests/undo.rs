//! Step 3a, second part: undo of a free action. A person takes back an event, or a spawn. The
//! log keeps everything: an undo is a record a person writes, and what it does is a rule about
//! what counts in the end. No process and no HTTP, as in `agents.rs`.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::How;
use kernel::lens::mention;
use kernel::node::Note;
use kernel::{Body, Cursor, Filter, Identity, Item, Refusal, What, KERNEL_SPACE};
use serde_json::json;
use world::*;

fn ids(found: &[kernel::Found]) -> Vec<String> {
    found.iter().map(|f| f.event.id.clone()).collect()
}

#[test]
fn an_undone_event_stays_in_the_log_and_counts_no_more() {
    let mut w = world("undo-event");
    let (bea, cal) = (w.spawn("bea", ""), w.spawn("cal", ""));
    let board = w.board.clone();
    // cal waits for anything on the board; bea is awake and writes
    w.first_wake(&cal, Some(json!({ "filter": { "in": [board] } })));
    let b = w.last(&bea);
    let wrong = w.ok(&b, "emit", json!({ "space": board, "body": "the tests pass (they do not)" }))["id"].as_str().unwrap().to_string();
    let lines_before = lines(&w.node.k, &bea.key).len();

    // a person takes it back before cal's wake is due
    let undo = w.ada().undo(&wrong).unwrap();
    assert_eq!((undo.space.as_str(), undo.by.clone()), (KERNEL_SPACE, w.ada().id()));
    assert_eq!(undo.body, Body::Text(format!("{{\"op\":\"undo\",\"of\":\"{wrong}\"}}")), "the record, as it is written");
    assert!(undo.refs.contains(&wrong), "what it rests on is in its envelope");

    // it is in the log as it was: the same line of the same file, still a valid event
    assert_eq!(lines(&w.node.k, &bea.key).len(), lines_before);
    assert!(lines(&w.node.k, &bea.key).iter().any(|line| line.contains(&wrong)));
    w.node.k.rebuild().unwrap();
    assert!(w.node.k.rejected().unwrap().is_empty());
    // and it is left out of what a query returns, unless the query asks for it
    assert!(!ids(&all(&w.ada(), &within(&board))).contains(&wrong));
    let (with, _) = w.ada().query_all(&within(&board), &Cursor::default(), 100).unwrap();
    let found = with.iter().find(|f| f.event.id == wrong).expect("asked for, it is there");
    let mark = found.undone.as_ref().expect("and says that it was undone");
    assert_eq!((mark.by.clone(), mark.id.clone()), (w.ada().id(), undo.id.clone()));
    // fetched by its id it is there too, with the same mark: asking by id is asking
    let Item::Event(fetched) = w.ada().fetch(&wrong).unwrap() else { panic!() };
    assert_eq!(fetched.undone.as_ref().map(|m| m.by.clone()), Some(w.ada().id()));

    // a session that is running is not shown it by a query of its own, unless it asks
    let seen = w.ok(&b, "query", json!({ "filter": { "in": [board] } }));
    assert!(!seen.to_string().contains(&wrong));
    let asked = w.ok(&b, "query", json!({ "filter": { "in": [board] }, "undone": true }));
    assert_eq!(asked["events"].as_array().unwrap().iter().find(|e| e["event"]["id"] == json!(wrong)).unwrap()["undone"]["by"], json!(w.ada().id()));
    // and it wakes nobody: cal was waiting for exactly such an event
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&cal).len(), 1, "an undone event is no trigger");
}

#[test]
fn an_event_that_refers_to_an_undone_one_says_so_in_a_digest() {
    let mut w = world("undo-refs");
    let (bea, cal) = (w.spawn("bea", ""), w.spawn("cal", ""));
    let board = w.board.clone();
    w.first_wake(&cal, Some(json!({ "filter": { "in": [board] } })));
    let b = w.last(&bea);
    let claim = w.ok(&b, "emit", json!({ "space": board, "body": "the tests pass" }))["id"].as_str().unwrap().to_string();
    let built_on = w.ok(&b, "emit", json!({ "space": board, "body": "so I merged it", "refs": [claim] }))["id"].as_str().unwrap().to_string();
    w.ada().undo(&claim).unwrap();
    w.advance(SETTLE);
    // cal is woken by the event that stands, is shown it, and is told that what it refers to
    // was undone. The undone event itself is not in the digest.
    let c = w.last_shot(&cal, 2);
    let shown: Vec<&kernel::lens::Shown> = c.digest.pinned.iter().chain(&c.digest.items).collect();
    assert!(shown.iter().all(|s| s.id != claim));
    let standing = shown.iter().find(|s| s.id == built_on).expect("what was built on it stands");
    assert_eq!(standing.undone_refs, std::slice::from_ref(&claim));
    let text = c.digest.render();
    assert!(text.contains(&format!("refs {claim} (undone by a person)")), "{text}");
    assert!(!text.contains("the tests pass"));
    // what was built on an undone event is not undone with it: each is taken back by itself
    assert!(ids(&all(&w.ada(), &within(&board))).contains(&built_on));
}

#[test]
fn only_a_person_who_holds_root_undoes_and_only_an_event_or_a_spawn_and_only_once() {
    let mut w = world("undo-who");
    let bea = w.spawn("bea", "");
    let board = w.board.clone();
    w.advance(SETTLE);
    let b = w.last(&bea);
    let said = w.ok(&b, "emit", json!({ "space": board, "body": "something" }))["id"].as_str().unwrap().to_string();
    let sub = w.ok(&b, "subscribe", json!({ "filter": { "in": [board] } }))["id"].as_str().unwrap().to_string();

    // an agent does not undo: not its own event, and not with root in its hands either
    assert!(w.as_agent("bea").undo(&said).unwrap_err().to_string().contains("only a person"));
    w.ada().grant(&bea.key, What::Root, None, false).unwrap();
    assert!(w.as_agent("bea").undo(&said).unwrap_err().to_string().contains("only a person"));
    // a person who holds no root grant does not either
    let eve = Identity::generate();
    w.ada().name_person(&eve.id()).unwrap();
    let as_eve = w.node.k.session(eve.clone());
    assert!(as_eve.undo(&said).unwrap_err().to_string().contains("root"));
    // what is neither an event in a space nor a spawn is not undone this way: a subscription,
    // a grant, a space, and something that is not there
    let grant = w.ada().grant(&bea.key, What::Read, Some(&board), false).unwrap().id;
    for (what, id) in [("a subscription", sub.as_str()), ("a grant", grant.as_str()), ("a space", board.as_str()), ("nothing", &"0".repeat(64))] {
        assert!(w.ada().undo(id).is_err(), "{what}");
    }
    assert!(w.node.k.undone().unwrap().is_empty(), "nothing was written by a call that was refused");

    // with root, a person does; once
    w.ada().grant(&eve.id(), What::Root, None, false).unwrap();
    let undo = as_eve.undo(&said).unwrap();
    assert!(w.ada().undo(&said).unwrap_err().to_string().contains("already undone"));
    // an undo is not undone: it is a record of the kernel's, and no event in a space
    assert!(w.ada().undo(&undo.id).is_err());
    // what was undone, and by whom
    let undone = w.node.k.undone().unwrap();
    assert_eq!(undone.len(), 1);
    assert_eq!((undone[0].of.clone(), undone[0].by.clone(), undone[0].what), (said.clone(), eve.id(), "event"));
}

#[test]
fn an_undo_that_does_not_rest_on_a_person_and_a_root_grant_is_no_undo() {
    let mut w = world("undo-forged");
    let bea = w.spawn("bea", "");
    let board = w.board.clone();
    w.advance(SETTLE);
    let b = w.last(&bea);
    let said = w.ok(&b, "emit", json!({ "space": board, "body": "something" }))["id"].as_str().unwrap().to_string();
    let record = json!({ "op": "undo", "of": said }).to_string();
    let ada = w.node.k.store.load_key("ada").unwrap();
    let root = w.node.k.root();
    let person = root.clone();
    // written around the kernel, each short of one thing the rule asks for
    let by_an_agent = w.node.k.store.load_agent_key("bea").unwrap();
    forge(&w.node.k, &by_an_agent, KERNEL_SPACE, None, &record, std::slice::from_ref(&said), None, None);
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&person), &record, std::slice::from_ref(&said), None, None); // no root grant named
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&person), &record, std::slice::from_ref(&root), None, None); // what it undoes is not named
    forge(&w.node.k, &ada, KERNEL_SPACE, None, &record, &[said.clone(), root.clone()], None, None); // no person's record
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.rejected().unwrap().len(), 4, "{:?}", w.node.k.rejected().unwrap());
    assert!(w.node.k.undone().unwrap().is_empty());
    assert!(ids(&all(&w.ada(), &within(&board))).contains(&said), "the event counts as before");
    // and one that has all of it and names what is not undone this way: a grant, here
    let grant = w.ada().grant(&bea.key, What::Read, Some(&board), false).unwrap().id;
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&person), &json!({ "op": "undo", "of": grant }).to_string(), &[grant.clone(), root.clone()], None, None);
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.rejected().unwrap().len(), 5, "{:?}", w.node.k.rejected().unwrap());
    assert!(w.node.k.undone().unwrap().is_empty());
    // and the same record with all of it is one: by a person, as via; the event and a root
    // grant the person holds, in refs
    forge(&w.node.k, &ada, KERNEL_SPACE, Some(&person), &record, &[said.clone(), root.clone()], None, None);
    w.node.k.rebuild().unwrap();
    assert_eq!(w.node.k.undone().unwrap().len(), 1);
    assert!(!ids(&all(&w.ada(), &within(&board))).contains(&said));
}

#[test]
fn an_undone_spawn_is_woken_no_more_and_its_open_session_ends_and_its_grants_stop_counting() {
    let mut w = world("undo-spawn");
    let (bea, cal) = (w.spawn("bea", ""), w.spawn("cal", ""));
    let board = w.board.clone();
    w.advance(SETTLE);
    let (b, c) = (w.last(&bea), w.last(&cal));
    let before = w.ok(&b, "emit", json!({ "space": board, "body": "written while it was an agent" }))["id"].as_str().unwrap().to_string();
    w.ok(&b, "subscribe", json!({ "filter": { "tags": [mention(&bea.key)] } }));

    // the spawn is undone by the id of the agent's record, while its session is open
    let undo = w.ada().undo(&bea.id).unwrap();
    w.tick();
    // the session is ended by the node, and the log says how
    let closed: Vec<&Note> = w.node.notes.iter().filter(|n| matches!(n, Note::Closed { agent, .. } if *agent == bea.key)).collect();
    assert!(matches!(closed.as_slice(), [Note::Closed { how: How::Capped, detail, .. }] if detail.contains("undone")), "{closed:?}");
    assert!(w.wakes().iter().all(|wake| wake.agent != bea.id || wake.closed.is_some()));
    // its token is dead, like any closed session's
    assert!(!w.call(&b, "emit", json!({ "space": board, "body": "after" })).ok);
    // the other agent is as it was
    assert!(w.call(&c, "emit", json!({ "space": board, "body": "still here" })).ok);
    w.end(&c);
    // it is no agent: not listed, not woken by a person's mention, not there to be woken by hand
    assert!(w.node.k.agents().unwrap().iter().all(|a| a.id != bea.id));
    w.ada().emit(&board, "bea?", &[], &[mention(&bea.key)], None, None).unwrap();
    w.advance(10 * 60_000);
    assert_eq!(w.shots(&bea).len(), 1);
    assert!(w.ada().wake(&bea.key, None, None).is_err());
    // what it was granted stops counting: its key writes nothing and reads nothing through the kernel
    assert_eq!(refused(w.as_agent("bea").emit(&board, "with my old grant", &[], &[], None, None)), Refusal::NoWriteGrant);
    assert_eq!(refused(w.as_agent("bea").query(&within(&board), &Cursor::default(), 10)), Refusal::NoReadGrant);
    assert!(all(&w.as_agent("bea"), &Filter::default()).is_empty());
    // what it wrote before stands, until someone undoes that too
    assert!(ids(&all(&w.ada(), &within(&board))).contains(&before));
    // what was undone, and by whom; and the swarm does not wait for the one that is gone
    let undone = w.node.k.undone().unwrap();
    assert_eq!((undone[0].id.clone(), undone[0].of.clone(), undone[0].what, undone[0].by.clone()), (undo.id.clone(), bea.id.clone(), "spawn", w.ada().id()));
    let waits = w.node.k.stalled().unwrap().expect("only cal is left, and it armed nothing");
    assert_eq!(waits.iter().map(|(agent, _)| agent.key.clone()).collect::<Vec<_>>(), std::slice::from_ref(&cal.key));
    // a spawn is not undone twice, and the log reads the same after it is read again
    assert!(w.ada().undo(&bea.id).unwrap_err().to_string().contains("already undone"));
    w.node.k.rebuild().unwrap();
    assert!(w.node.k.rejected().unwrap().is_empty());
    assert!(w.node.k.agents().unwrap().iter().all(|a| a.id != bea.id));
}

// ---------------------------------------------------------------- the outside review of the second part, S3A2-F1

/// An undo written around the kernel, whole by the rule: by a person, with a root grant.
fn forged_undo(w: &World, who: &Identity, person: &str, root: &str, of: &str) -> kernel::Event {
    forge(&w.node.k, who, KERNEL_SPACE, Some(person), &json!({ "op": "undo", "of": of }).to_string(), &[of.to_string(), root.to_string()], None, None)
}

#[test]
fn s3a2_f1_undoing_an_agent_record_that_made_no_agent_takes_nothing_from_anyone() {
    let mut w = world("undo-lockout");
    let (worker, cal) = (w.spawn("worker", ""), w.spawn("cal", ""));
    let board = w.board.clone();
    w.advance(SETTLE);
    // a second person with root, who will tidy up
    let bob = Identity::generate();
    let bob_is = w.ada().name_person(&bob.id()).unwrap().id;
    let bobs_root = w.ada().grant(&bob.id(), What::Root, None, false).unwrap().id;
    let as_bob = w.node.k.session(bob.clone());
    // an agent that may spawn writes agent records that name keys it does not hold: the
    // founder's, and another agent's. Neither is answered by its key, so neither makes an agent.
    let may_spawn = w.ada().grant_spawn(&worker.key, false, None).unwrap().id;
    let worker_key = w.node.k.store.load_agent_key("worker").unwrap();
    let names = |key: &str| forge(&w.node.k, &worker_key, KERNEL_SPACE, Some(&may_spawn), &json!({ "op": "agent", "key": key, "body": "stand-in", "seed": "trap" }).to_string(), &[], None, None).id;
    let (on_ada, on_cal) = (names(&w.ada().id()), names(&cal.key));
    w.node.k.rebuild().unwrap();
    assert!(w.node.k.rejected().unwrap().is_empty(), "the records are valid: {:?}", w.node.k.rejected().unwrap());

    // the call says there is nothing to take back, and writes nothing
    for bogus in [&on_ada, &on_cal] {
        assert!(as_bob.undo(bogus).unwrap_err().to_string().contains("made no agent"));
    }
    // and an undo of each that is written all the same is a valid record that takes nothing from anyone
    forged_undo(&w, &bob, &bob_is, &bobs_root, &on_ada);
    forged_undo(&w, &bob, &bob_is, &bobs_root, &on_cal);
    w.node.k.rebuild().unwrap();
    assert!(w.node.k.rejected().unwrap().is_empty());
    // the founder holds what the founder held: writes, reads, root, and can undo
    let note = w.ada().emit(&board, "still the founder", &[], &[], None, None).unwrap();
    assert!(ids(&all(&w.ada(), &within(&board))).contains(&note.id));
    w.ada().create_space("after", kernel::Rule::Open, None).unwrap();
    w.ada().undo(&note.id).unwrap();
    // the other agent is an agent as before: listed, its grants counting, woken
    assert!(w.node.k.agents().unwrap().iter().any(|a| a.id == cal.id));
    w.as_agent("cal").emit(&board, "still an agent", &[], &[], None, None).unwrap();
    let before = w.shots(&cal).len();
    let c = w.last(&cal);
    w.end(&c);
    w.ada().wake(&cal.key, None, None).unwrap();
    w.tick();
    assert_eq!(w.shots(&cal).len(), before + 1);
    // what was undone says what it was: nothing
    let undone = w.node.k.undone().unwrap();
    assert_eq!(undone.iter().filter(|u| u.what == "nothing").count(), 2, "{undone:?}");
}

#[test]
fn s3a2_f1_a_key_that_becomes_a_persons_holds_its_grants_whichever_record_came_first() {
    // the other order of the clocks: the agent record and its undo come first, and the key
    // is named a person afterwards. And a real agent whose spawn was undone, named a person
    // afterwards: a person's grants count, whatever was undone of that key before.
    let mut w = world("undo-order");
    let (worker, dov) = (w.spawn("worker", ""), w.spawn("dov", ""));
    let board = w.board.clone();
    w.advance(SETTLE);
    let ada = w.node.k.store.load_key("ada").unwrap();
    let root = w.node.k.root();
    let eve = Identity::generate();
    w.ada().grant(&eve.id(), What::Write, Some(&board), false).unwrap();
    w.ada().grant(&eve.id(), What::Read, Some(&board), false).unwrap();
    let may_spawn = w.ada().grant_spawn(&worker.key, false, None).unwrap().id;
    let worker_key = w.node.k.store.load_agent_key("worker").unwrap();
    let on_eve = forge(&w.node.k, &worker_key, KERNEL_SPACE, Some(&may_spawn), &json!({ "op": "agent", "key": eve.id(), "body": "stand-in", "seed": "trap" }).to_string(), &[], None, None).id;
    forged_undo(&w, &ada, &root, &root, &on_eve);
    w.node.k.rebuild().unwrap();
    let as_eve = w.node.k.session(eve.clone());
    as_eve.emit(&board, "before being named a person", &[], &[], None, None).unwrap();
    w.ada().name_person(&eve.id()).unwrap();
    as_eve.emit(&board, "and after", &[], &[], None, None).unwrap();

    // a real spawn, undone: its grants stop counting. Then its key is named a person's:
    // they count, as a person's do
    w.ada().undo(&dov.id).unwrap();
    assert_eq!(refused(w.as_agent("dov").emit(&board, "undone", &[], &[], None, None)), Refusal::NoWriteGrant);
    w.ada().name_person(&dov.key).unwrap();
    w.as_agent("dov").emit(&board, "a person now", &[], &[], None, None).unwrap();
    assert!(w.node.k.agents().unwrap().iter().all(|a| a.key != dov.key), "and no agent, as no person ever is");
    // read again from the files, in whatever order the clocks give: the same
    w.node.k.rebuild().unwrap();
    assert!(w.node.k.rejected().unwrap().is_empty());
    as_eve.emit(&board, "after the log was read again", &[], &[], None, None).unwrap();
    w.as_agent("dov").emit(&board, "and again", &[], &[], None, None).unwrap();
}

#[test]
fn an_undone_agents_token_cannot_subscribe_or_set_lens_before_the_next_tick() {
    let mut w = world("undo-immediate");
    let bea = w.spawn("bea", "");
    w.advance(SETTLE);
    let b = w.last(&bea);
    let before_lens = w.node.k.lens_of(&bea.key).unwrap();

    // undo bea while its session is live, and call MCP tools WITHOUT running w.tick() first
    w.ada().undo(&bea.id).unwrap();
    let sub = w.call(&b, "subscribe", json!({ "timer": 60_000 }));
    assert!(!sub.ok, "undone agent token must be rejected immediately without waiting for tick: {sub:?}");
    assert!(sub.value["error"].as_str().unwrap_or("").contains("undone"), "{sub:?}");

    let lens = w.call(&b, "set_lens", json!({ "limit": 5 }));
    assert!(!lens.ok, "subsequent call with revoked token must also fail: {lens:?}");

    // no subscription or lens change was recorded, and the session is already closed
    assert!(w.wakes().iter().all(|wake| wake.agent != bea.id || wake.closed.is_some()));
    assert_eq!(w.node.k.lens_of(&bea.key).unwrap(), before_lens);
}

#[test]
fn history_page_and_zero_limit_query_enforce_grants_undo_reset_and_taint() {
    let w = world("undo-history-page");
    let board = w.board.clone();
    let other_space = w.ada().create_space("other", kernel::Rule::Open, None).unwrap();

    // Emit a clean event, an outside (tainted) event, and a second clean event on board.
    let e1 = w.ada().emit(&board, "clean-1", &[], &[], None, None).unwrap().id;
    let adapter = Identity::generate();
    w.ada().name_adapter(&adapter.id()).unwrap();
    w.ada().grant(&adapter.id(), What::Write, Some(&board), false).unwrap();
    let e2 = w.node.k.session(adapter).emit(&board, "outside-2", &[], &[], None, None).unwrap().id;
    let e3 = w.ada().emit(&board, "clean-3", &[], &[], None, None).unwrap().id;

    let reader_id = Identity::generate();
    w.ada().grant(&reader_id.id(), What::Read, Some(&board), false).unwrap();
    let outsider_id = Identity::generate();

    // Unauthorized caller is refused by both zero-limit query and history_page (even with limit 0).
    let outsider = w.node.k.session(outsider_id);
    assert_eq!(refused(outsider.query(&within(&board), &Cursor::default(), 0)), Refusal::NoReadGrant);
    assert_eq!(refused(outsider.history_page(&board, &kernel::kernel::HistoryPosition::default(), 0).map(|_| ())), Refusal::NoReadGrant);
    assert_eq!(refused(outsider.history_page(&board, &kernel::kernel::HistoryPosition::default(), 10).map(|_| ())), Refusal::NoReadGrant);

    // Authorized caller with limit 0 checks grants without advancing the cursor.
    let reader = w.node.k.session(reader_id.clone());
    assert_eq!(refused(reader.query(&within(&other_space), &Cursor::default(), 0)), Refusal::NoReadGrant);
    let (empty, same_cur) = reader.query(&within(&board), &Cursor::default(), 0).unwrap();
    assert!(empty.is_empty() && same_cur == Cursor::default(), "limit 0 must consume no history");
    let (all_three, _) = reader.query(&within(&board), &same_cur, 10).unwrap();
    assert_eq!(ids(&all_three), vec![e1.clone(), e2.clone(), e3.clone()]);

    // Fresh session for history_page: verify paging, taint propagation, undo reset, and hidden undone body.
    let paged = w.node.k.session(reader_id);
    assert!(!paged.tainted());
    let p1 = paged.history_page(&board, &kernel::kernel::HistoryPosition::default(), 1).unwrap();
    assert_eq!((ids(&p1.events), p1.scanned, p1.more, p1.reset), (vec![e1.clone()], 1, true, false));
    assert!(!paged.tainted(), "reading a clean page must leave the session untainted");

    let p2 = paged.history_page(&board, &p1.position, 1).unwrap();
    assert_eq!((ids(&p2.events), p2.scanned, p2.more, p2.reset), (vec![e2.clone()], 1, true, false));
    assert!(paged.tainted(), "reading an outside event via history_page must taint the session");

    // Undoing e1 invalidates the cached position on the next history_page call,
    // counts the withdrawn row in `scanned`, and omits e1 from `events`.
    w.ada().undo(&e1).unwrap();
    let p3 = paged.history_page(&board, &p2.position, 10).unwrap();
    assert!(p3.reset, "an undo must trigger a reset of the cached history position");
    assert_eq!(p3.scanned, 3, "withdrawn rows still count toward the scan bound");
    assert_eq!(ids(&p3.events), vec![e2, e3], "undone event must not be returned");
    assert!(!p3.more);

    // Grant check still fires when limit is 0 on an unreadable space.
    assert_eq!(refused(paged.history_page(&other_space, &kernel::kernel::HistoryPosition::default(), 0).map(|_| ())), Refusal::NoReadGrant);
}
