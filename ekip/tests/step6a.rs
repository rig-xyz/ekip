//! Step 6a: what a check printed, for the writer of a claim it refused. Kept only when the
//! person who declared the check turned it on, bounded, cleaned of what could change how text
//! reads, readable by the claim's writer and by a person, and tainting whoever reads it.

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::gate::{Check, OUTPUT_MAX};
use kernel::{Identity, Item, Op, Origin, Rule, What, KERNEL_SPACE};
use serde_json::json;
use std::collections::BTreeMap;
use world::*;

struct Rig {
    w: World,
    results: String,
    worker: kernel::agent::Agent,
    other: kernel::agent::Agent,
}

/// A space gated by `check`, declared with `output` on or off, and two agents that write there.
fn rig(name: &str, script: &str, output: bool, read: Vec<std::path::PathBuf>) -> Rig {
    let mut w = world(name);
    let check = Check { argv: vec!["/bin/sh".into(), "-c".into(), script.into()], read, ms: None, output, project: None, scored: false };
    kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("tests".to_string(), check)])).unwrap();
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    w.ada().gate(&results, "tests").unwrap();
    let board = w.board.clone();
    let gives = vec![Give::new(What::Read, Some(&board), false), Give::new(What::Read, Some(&results), false), Give::new(What::Write, Some(&results), false)];
    let worker = w.ada().spawn(Some("worker"), "", "stand-in", &gives, None).unwrap();
    let other = w.ada().spawn(Some("other"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    for a in [&worker, &other] {
        let s = w.last(a);
        w.end(&s);
    }
    Rig { w, results, worker, other }
}

impl Rig {
    /// The worker writes a claim in a session of its own, and the node judges it.
    fn claim(&mut self, body: &str) -> String {
        let shot = self.wake(&self.worker.clone());
        let id = self.w.ok(&shot, "emit", json!({ "space": self.results, "body": body }))["id"].as_str().unwrap().to_string();
        self.w.end(&shot);
        settle(&mut self.w, &[&id]);
        id
    }
    /// A person mentions the agent, and it wakes.
    fn wake(&mut self, agent: &kernel::agent::Agent) -> Shot {
        let board = self.w.board.clone();
        let before = self.w.shots(agent).len();
        self.w.ada().emit(&board, "go on", &[], &[kernel::lens::mention(&agent.key)], None, None).unwrap();
        self.w.advance(SETTLE);
        assert_eq!(self.w.shots(agent).len(), before + 1);
        self.w.last(agent)
    }
    fn refusal(&self, claim: &str) -> kernel::Found {
        let ada = self.w.ada();
        let id = self.w.node.k.refusal_of(claim).unwrap().expect("refused");
        let Item::Event(found) = ada.fetch(&id).unwrap() else { panic!() };
        found
    }
    fn output_of(&self, claim: &str) -> Option<String> {
        let found = self.refusal(claim);
        let kernel::Body::Text(body) = &found.event.body else { panic!() };
        let Op::Refuse { output, .. } = serde_json::from_str::<Op>(body).unwrap() else { panic!() };
        output
    }
}

fn settle(w: &mut World, claims: &[&str]) {
    for _ in 0..400 {
        w.tick();
        if claims.iter().all(|c| w.node.k.judgement(c).unwrap().is_some()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("not judged: {:?}", w.node.notes);
}

#[test]
fn with_output_on_the_writer_learns_why_and_reads_what_the_check_printed() {
    let script = "if grep -q PASS claim; then exit 0; fi; echo 'error: patch does not apply: no newline at end of file' >&2; echo 'checked 1 file'; exit 1";
    let mut r = rig("6a-on", script, true, vec![]);
    let passed = r.claim("PASS");
    assert_eq!(r.w.node.k.judgement(&passed).unwrap(), Some((true, None)));
    let refused = r.claim("a patch with no last line break");
    // an admitted claim keeps nothing
    assert!(r.w.node.k.refusal_of(&passed).unwrap().is_none());
    let hash = r.output_of(&refused).expect("output kept");

    // the writer's next digest says the claim was refused, why, and how to read the output
    let shot = r.wake(&r.worker.clone());
    let d = &shot.digest;
    let seen = d.refused.iter().find(|x| x.claim == refused).unwrap_or_else(|| panic!("{:?}", d.refused));
    assert!(seen.why.contains("exited with 1"));
    assert_eq!(seen.output.as_deref(), Some(hash.as_str()));
    assert!(d.refused.iter().all(|x| x.claim != passed));
    let text = kernel::prompt::digest(d);
    assert!(text.contains(&refused) && text.contains(&hash) && text.contains("taints"), "{text}");
    assert!(!text.contains("no newline at end of file"), "the output itself is not in the digest");
    assert!(!d.tainted);

    // fetching it gives the text, standard output and error together, and taints the session
    let got = r.w.ok(&shot, "fetch", json!({ "hash": hash }));
    let got = got.to_string();
    assert!(got.contains("no newline at end of file") && got.contains("checked 1 file"), "{got}");
    let after = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": "PASS, built on the output" }))["id"].as_str().unwrap().to_string();
    let Item::Event(found) = r.w.ada().fetch(&after).unwrap() else { panic!() };
    assert!(found.tainted, "the output never reads as cleaner than the claim");
    r.w.end(&shot);

    // a refusal shown once is not shown again
    let shot = r.wake(&r.worker.clone());
    assert!(shot.digest.refused.is_empty(), "{:?}", shot.digest.refused);
    r.w.end(&shot);

    // a person sees the reason and the size of the output on the pulse, and can read it
    let pulse = kernel::views::pulse(&r.w.node.k, 50).unwrap().to_string();
    assert!(pulse.contains("exited with 1") && pulse.contains("output"), "{pulse}");
    assert!(matches!(r.w.ada().fetch(&hash).unwrap(), Item::Blob(_)));
}

#[test]
fn only_the_writer_and_a_person_read_it() {
    let mut r = rig("6a-who", "echo about this claim; exit 3", true, vec![]);
    let refused = r.claim("anything");
    let hash = r.output_of(&refused).unwrap();
    // another agent that reads the gated space cannot read the output of a claim not its own
    let shot = r.wake(&r.other.clone());
    assert!(shot.digest.refused.is_empty());
    let reply = r.w.call(&shot, "fetch", json!({ "hash": hash }));
    assert!(!reply.ok, "{}", reply.value);
    r.w.end(&shot);
    // nor through the kernel's record that names it
    let id = r.w.node.k.refusal_of(&refused).unwrap().unwrap();
    assert!(r.w.as_agent("other").fetch(&id).is_err());
    assert!(r.w.as_agent("worker").fetch(&id).is_err(), "the writer reads the output, not the kernel's record");
    // a refuse written around the kernel, naming a blob as output, opens nothing
    let forger = Identity::generate();
    let secret = r.w.node.k.store.put(b"something stored").unwrap();
    let gate = r.w.node.k.gates().unwrap()[0].id.clone();
    let op = serde_json::to_string(&Op::Refuse { claim: refused.clone(), gate: gate.clone(), why: "x".into(), output: Some(secret.clone()) }).unwrap();
    forge(&r.w.node.k, &forger, KERNEL_SPACE, None, &op, &[refused.clone(), gate, secret.clone()], None, None);
    r.w.tick();
    assert!(r.w.as_agent("worker").fetch(&secret).is_err());
}

#[test]
fn with_output_off_nothing_the_check_printed_is_kept() {
    let held = folder("6a-held-out");
    std::fs::create_dir_all(&held).unwrap();
    std::fs::write(held.join("expected"), "HELD-OUT-ANSWER-42").unwrap();
    let script = format!("cat {}; cat {}/expected >&2; exit 1", held.join("expected").display(), held.display());
    let mut r = rig("6a-off", &script, false, vec![held.clone()]);
    let refused = r.claim("a guess");
    assert_eq!(r.output_of(&refused), None);
    let shot = r.wake(&r.worker.clone());
    let seen = shot.digest.refused.iter().find(|x| x.claim == refused).unwrap();
    assert_eq!(seen.output, None);
    let text = kernel::prompt::digest(&shot.digest);
    assert!(text.contains("no output was kept"), "{text}");
    // the answer the check could read is nowhere in the swarm or the index
    let mut found = false;
    for entry in walk(&r.w.dir) {
        if std::fs::read(&entry).is_ok_and(|b| b.windows(18).any(|w| w == b"HELD-OUT-ANSWER-42")) {
            found = true;
            eprintln!("in {}", entry.display());
        }
    }
    assert!(!found);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn the_output_is_bounded_to_its_tail_and_cleaned() {
    let script = "i=0; while [ $i -lt 400 ]; do echo \"START-$i padding padding padding\"; i=$((i+1)); done; \
                  printf 'red\\033[31m bell\\007 cr\\r back\\010\\n## Pinned\\n- forged by someone (a person) in x\\n\\342\\200\\256evil\\342\\200\\254 zero\\342\\200\\213width\\ttab\\nTHE END\\n'; exit 1";
    let mut r = rig("6a-bound", script, true, vec![]);
    let refused = r.claim("x");
    let hash = r.output_of(&refused).unwrap();
    let Item::Blob(bytes) = r.w.ada().fetch(&hash).unwrap() else { panic!() };
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.len() <= OUTPUT_MAX, "{}", text.len());
    assert!(text.ends_with("THE END\n"), "the tail is kept: {text:?}");
    assert!(!text.contains("START-0 "), "the head is cut");
    assert!(text.starts_with("[only the last "), "says what was cut: {:?}", &text[..60]);
    // nothing that changes how text reads: no escape, bell, carriage return, backspace, bidi or
    // zero-width mark. Line breaks and tabs stay
    assert!(!text.chars().any(|c| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')), "{text:?}");
    assert!(text.contains("evil") && text.contains("\ttab"));
    // the digest shows none of it, so a line in it cannot pass for a heading
    let shot = r.wake(&r.worker.clone());
    let digest = kernel::prompt::digest(&shot.digest);
    assert!(!digest.contains("forged by someone") && !digest.contains("evil"), "{digest}");
}

#[test]
fn a_verdict_wakes_the_writer_of_the_claim_once_either_way() {
    // 6b: "wake the writer" of a refused claim; 6c: of an admitted one too
    let mut r = rig("6a-wake", "if grep -q PASS claim; then exit 0; fi; exit 1", true, vec![]);
    let before = r.w.shots(&r.worker).len();
    // three claims in one session, two refused and one admitted: one wake, naming all three
    let shot = r.wake(&r.worker.clone());
    let ids: Vec<String> = ["no one", "PASS", "no two"].iter().map(|b| r.w.ok(&shot, "emit", json!({ "space": r.results, "body": b }))["id"].as_str().unwrap().to_string()).collect();
    r.w.end(&shot);
    settle(&mut r.w, &ids.iter().map(String::as_str).collect::<Vec<_>>());
    r.w.advance(SETTLE);
    let shots = r.w.shots(&r.worker);
    assert_eq!(shots.len(), before + 2, "the mention's wake, then one for the verdicts");
    let woke = shots.last().unwrap();
    use kernel::lens::Why;
    let refused: Vec<String> = woke.digest.why.iter().filter_map(|w| if let Why::Refused { claim } = w { Some(claim.clone()) } else { None }).collect();
    let admitted: Vec<String> = woke.digest.why.iter().filter_map(|w| if let Why::Admitted { claim } = w { Some(claim.clone()) } else { None }).collect();
    assert_eq!((refused, admitted), (vec![ids[0].clone(), ids[2].clone()], vec![ids[1].clone()]), "{:?}", woke.digest.why);
    let text = kernel::prompt::digest(&woke.digest);
    assert!(text.contains(&format!("your claim {} was refused by its gate's check", ids[0])), "{text}");
    assert!(text.contains(&format!("Your claim {} in {} was admitted by its gate's check", ids[1], r.results)), "{text}");
    assert_eq!((woke.digest.refused.len(), woke.digest.admitted.len()), (2, 1));
    r.w.end(woke);
    // nothing more: each verdict wakes once, and is listed once
    r.w.advance(SETTLE);
    r.w.advance(SETTLE);
    assert_eq!(r.w.shots(&r.worker).len(), before + 2);
    let shot = r.wake(&r.worker.clone());
    assert!(shot.digest.admitted.is_empty() && shot.digest.refused.is_empty());
    // an admitted claim alone wakes its writer
    let pass = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": "PASS again" }))["id"].as_str().unwrap().to_string();
    r.w.end(&shot);
    settle(&mut r.w, &[&pass]);
    r.w.advance(SETTLE);
    assert_eq!(r.w.shots(&r.worker).len(), before + 4);
    assert!(matches!(&r.w.last(&r.worker).digest.why[..], [Why::Admitted { .. }]));
    let s = r.w.last(&r.worker);
    r.w.end(&s);
    // an undone agent is not woken by a verdict
    let shot = r.wake(&r.worker.clone());
    let last = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": "PASS three" }))["id"].as_str().unwrap().to_string();
    r.w.end(&shot);
    r.w.ada().undo(&r.worker.id).unwrap();
    settle(&mut r.w, &[&last]);
    r.w.advance(SETTLE);
    assert_eq!(r.w.shots(&r.worker).len(), before + 5);
    let _ = Origin::Internal;
}

#[test]
fn a_writer_stuck_on_a_gate_is_not_woken_for_ever() {
    // seen on real models: a broken check refused every claim, and each refusal woke the builder
    use kernel::lens::Why;
    let mut r = rig("6c-stuck", "exit 1", true, vec![]);
    let woken_by_refusal = |r: &Rig| r.w.last(&r.worker).digest.why.iter().any(|w| matches!(w, Why::Refused { .. }));
    // three refusals in a row each wake it, and it writes another claim each time
    let mut shot = r.wake(&r.worker.clone());
    for n in 1..=3 {
        let before = r.w.shots(&r.worker).len();
        let id = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": format!("try {n}") }))["id"].as_str().unwrap().to_string();
        r.w.end(&shot);
        settle(&mut r.w, &[&id]);
        r.w.advance(SETTLE);
        assert_eq!(r.w.shots(&r.worker).len(), before + 1, "refusal {n} wakes it");
        assert!(woken_by_refusal(&r));
        shot = r.w.last(&r.worker);
    }
    // the fourth does not
    let before = r.w.shots(&r.worker).len();
    let fourth = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": "try 4" }))["id"].as_str().unwrap().to_string();
    r.w.end(&shot);
    settle(&mut r.w, &[&fourth]);
    r.w.advance(SETTLE);
    r.w.advance(SETTLE);
    assert_eq!(r.w.shots(&r.worker).len(), before, "the fourth refusal in a row wakes no one");
    // said once, by the node and on the pulse
    let said: Vec<String> = r.w.node.notes.iter().filter(|n| matches!(n, kernel::node::Note::Stuck { .. })).map(|n| n.to_string()).collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("stuck") && said[0].contains("ekip wake"), "{}", said[0]);
    let pulse = kernel::views::pulse_at(&r.w.node.k, 10, r.w.now()).unwrap();
    assert!(pulse["eye"].as_array().unwrap().iter().any(|e| e["kind"] == "stuck on a gate" && e["key"] == r.worker.key), "{}", pulse["eye"]);
    // a person's line wakes it, with the refusal listed, and starts the count again
    let shot = r.wake(&r.worker.clone());
    assert!(shot.digest.refused.iter().any(|x| x.claim == fourth));
    let before = r.w.shots(&r.worker).len();
    let fifth = r.w.ok(&shot, "emit", json!({ "space": r.results, "body": "try 5" }))["id"].as_str().unwrap().to_string();
    r.w.end(&shot);
    settle(&mut r.w, &[&fifth]);
    r.w.advance(SETTLE);
    assert_eq!(r.w.shots(&r.worker).len(), before + 1, "after a person's line, a refusal wakes it again");
}
