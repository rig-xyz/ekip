//! Scored mechanical gates (opt-in `--scored`, last-line score parsing, legacy compatibility for
//! plain checks) and hill-climbing mode (`ekip up --mode hillclimb` + `starter/scoreboard.py`).

mod common;
#[path = "common/world.rs"]
mod world;

use common::*;
use kernel::agent::Give;
use kernel::gate::{parse_score, score_ok, Check};
use kernel::{Identity, Item, Op, Rule, What, KERNEL_SPACE};
use serde_json::json;
use std::collections::BTreeMap;
use std::process::Command;
use world::*;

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
fn score_parsing_checks_only_last_non_empty_line_and_rejects_noise() {
    assert_eq!(parse_score("build ok\n{\"score\": 14.25, \"ms\": 100}\n\n").as_deref(), Some("14.25"));
    assert_eq!(parse_score("line 1\nEKIP_SCORE=0.875\n").as_deref(), Some("0.875"));
    assert_eq!(parse_score("score: -0.0\n").as_deref(), Some("0"));
    assert_eq!(parse_score("score=1.5e2\n").as_deref(), Some("150"));
    // earlier score lines followed by other output are IGNORED so claim/test stdout cannot spoof
    assert_eq!(parse_score("score=1.0\nall tests passed\n"), None);
    assert_eq!(parse_score("{\"score\": 0.1}\ndone\n"), None);
    // prose, non-finite, or malformed values are ignored
    assert_eq!(parse_score("your score is 42\n"), None);
    assert_eq!(parse_score("score: NaN\n"), None);
    assert_eq!(parse_score("score=inf\n"), None);
    assert_eq!(parse_score("{\"score\": \"not-a-number\"}\n"), None);
    assert!(!score_ok(""));
    assert!(!score_ok("NaN"));
    assert!(!score_ok("12 34"));
    assert!(score_ok("-3.14"));
}

#[test]
fn plain_check_writes_exact_legacy_admit_and_scored_without_output_keeps_no_blob() {
    let mut w = world("plain-vs-scored");
    // Plain check (`scored: false`, `output: true`) prints a score line on pass: must NOT record
    // `output` or `score` on Op::Admit (100% compatible with older Format-3 readers).
    let plain_check = Check { argv: vec!["/bin/sh".into(), "-c".into(), "echo 'score=1.0'; exit 0".into()], read: vec![], ms: None, output: true, project: None, scored: false };
    // Scored check (`scored: true`, `output: false`): records `score`, stores NO output blob.
    let scored_only = Check { argv: vec!["/bin/sh".into(), "-c".into(), "echo 'log'; echo 'score=19.5'; exit 0".into()], read: vec![], ms: None, output: false, project: None, scored: true };
    kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("plain".into(), plain_check), ("scored-only".into(), scored_only)])).unwrap();

    let s_plain = w.ada().create_space("plain-gate", Rule::Open, None).unwrap();
    let s_scored = w.ada().create_space("scored-gate", Rule::Open, None).unwrap();
    w.ada().gate(&s_plain, "plain").unwrap();
    w.ada().gate(&s_scored, "scored-only").unwrap();

    let board = w.board.clone();
    let gives = vec![
        Give::new(What::Read, Some(&board), false),
        Give::new(What::Read, Some(&s_plain), false),
        Give::new(What::Write, Some(&s_plain), false),
        Give::new(What::Read, Some(&s_scored), false),
        Give::new(What::Write, Some(&s_scored), false),
    ];
    let worker = w.ada().spawn(Some("worker"), "", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&worker);
    let c_plain = w.ok(&shot, "emit", json!({ "space": s_plain, "body": "ok" }))["id"].as_str().unwrap().to_string();
    let c_scored = w.ok(&shot, "emit", json!({ "space": s_scored, "body": "ok" }))["id"].as_str().unwrap().to_string();
    w.end(&shot);
    settle(&mut w, &[&c_plain, &c_scored]);

    // Plain gate: exact legacy Op::Admit JSON (no `output`, no `score` keys)
    let plain_adm = w.node.k.admission_of(&c_plain).unwrap().expect("plain admitted");
    assert!(plain_adm.output.is_none());
    assert!(plain_adm.score.is_none());
    let Item::Event(raw_plain) = w.ada().fetch(&plain_adm.id).unwrap() else { panic!() };
    let kernel::Body::Text(json_text) = &raw_plain.event.body else { panic!() };
    assert!(!json_text.contains("\"output\"") && !json_text.contains("\"score\""), "legacy admit shape preserved: {json_text}");

    // Scored-only gate: records `score` without storing an output blob
    let scored_adm = w.node.k.admission_of(&c_scored).unwrap().expect("scored admitted");
    assert!(scored_adm.output.is_none(), "output: false keeps no blob");
    assert_eq!(scored_adm.score.as_deref(), Some("19.5"));
}

#[test]
fn admitted_scored_gate_keeps_output_and_score_with_proper_read_and_taint_rules() {
    let mut w = world("scored-gate");
    let script = "if grep -q FAST claim; then echo 'running bench...'; echo '{\"score\": 14.25, \"ok\": true}'; exit 0; fi; if grep -q QUIET claim; then exit 0; fi; echo 'failed'; exit 1";
    let check = Check { argv: vec!["/bin/sh".into(), "-c".into(), script.into()], read: vec![], ms: None, output: true, project: None, scored: true };
    kernel::gate::set_checks(&w.node.k.store, &BTreeMap::from([("bench".to_string(), check)])).unwrap();
    let results = w.ada().create_space("results", Rule::Open, None).unwrap();
    w.ada().gate(&results, "bench").unwrap();

    let board = w.board.clone();
    let writer_gives = vec![Give::new(What::Read, Some(&board), false), Give::new(What::Read, Some(&results), false), Give::new(What::Write, Some(&results), false)];
    let reader_gives = vec![Give::new(What::Read, Some(&board), false), Give::new(What::Read, Some(&results), false)];
    let outsider_gives = vec![Give::new(What::Read, Some(&board), false)];
    let worker = w.ada().spawn(Some("worker"), "", "stand-in", &writer_gives, None).unwrap();
    let reader = w.ada().spawn(Some("reader"), "", "stand-in", &reader_gives, None).unwrap();
    let outsider = w.ada().spawn(Some("outsider"), "", "stand-in", &outsider_gives, None).unwrap();
    w.advance(SETTLE);
    for a in [&worker, &reader, &outsider] {
        let s = w.last(a);
        w.end(&s);
    }

    // Worker submits a passing scored claim and a quiet passing claim
    w.ada().emit(&board, "go", &[], &[kernel::lens::mention(&worker.key)], None, None).unwrap();
    w.advance(SETTLE);
    let shot = w.last(&worker);
    let fast = w.ok(&shot, "emit", json!({ "space": results, "body": "FAST patch" }))["id"].as_str().unwrap().to_string();
    let quiet = w.ok(&shot, "emit", json!({ "space": results, "body": "QUIET patch" }))["id"].as_str().unwrap().to_string();
    w.end(&shot);
    settle(&mut w, &[&fast, &quiet]);

    let adm_rec = w.node.k.admission_of(&fast).unwrap().expect("admitted");
    let out_blob = adm_rec.output.expect("passing check output stored");
    assert_eq!(adm_rec.score.as_deref(), Some("14.25"));

    let quiet_rec = w.node.k.admission_of(&quiet).unwrap().expect("admitted");
    assert!(quiet_rec.output.is_none(), "empty stdout stores no blob");
    assert!(quiet_rec.score.is_none());

    // Writer is woken with the admission, kernel-parsed score, and output blob hash
    w.advance(SETTLE);
    let woke = w.last(&worker);
    let adm = woke.digest.admitted.iter().find(|a| a.claim == fast).expect("admitted entry");
    assert_eq!(adm.score.as_deref(), Some("14.25"));
    assert_eq!(adm.output.as_deref(), Some(out_blob.as_str()));
    let rendered = kernel::prompt::digest(&woke.digest);
    assert!(rendered.contains("(score 14.25)") && rendered.contains(&out_blob), "{rendered}");
    assert!(!woke.digest.tainted, "receiving score in digest does not taint");
    w.end(&woke);

    // Reader sees Found.score via query, Shown.score in digest, and can fetch output (which taints)
    w.ada().emit(&board, "check", &[], &[kernel::lens::mention(&reader.key)], None, None).unwrap();
    w.advance(SETTLE);
    let rshot = w.last(&reader);
    let rtext = kernel::prompt::digest(&rshot.digest);
    assert!(rtext.contains("score 14.25"), "digest Shown header carries score: {rtext}");
    let queried = w.ok(&rshot, "query", json!({ "filter": { "in": [results] } }));
    let fast_row = queried["events"].as_array().unwrap().iter().find(|e| e["event"]["id"] == fast).expect("fast row");
    assert_eq!(fast_row["score"].as_str(), Some("14.25"));
    assert!(!rshot.digest.tainted);

    let fetched = w.ok(&rshot, "fetch", json!({ "hash": out_blob }));
    assert!(fetched.to_string().contains("running bench..."));
    // Fetching raw check output taints the reader's session
    let after = w.ok(&rshot, "emit", json!({ "space": reader.id, "body": "after reading output" }))["id"].as_str().unwrap().to_string();
    let Item::Event(found) = w.ada().fetch(&after).unwrap() else { panic!() };
    assert!(found.tainted, "fetching admitted check output taints");
    w.end(&rshot);

    // Outsider without Read on `results` cannot fetch the admitted check's output blob
    w.ada().emit(&board, "peek", &[], &[kernel::lens::mention(&outsider.key)], None, None).unwrap();
    w.advance(SETTLE);
    let oshot = w.last(&outsider);
    let denied = w.call(&oshot, "fetch", json!({ "hash": out_blob }));
    assert!(!denied.ok, "non-reader must not fetch admitted check output");
    w.end(&oshot);

    // Forged Op::Admit written by another key neither sets score nor opens blobs
    let forger = Identity::generate();
    let secret = w.node.k.store.put(b"private blob").unwrap();
    let gate = w.node.k.gates().unwrap()[0].id.clone();
    let forged = serde_json::to_string(&Op::Admit { claim: quiet.clone(), gate: Some(gate.clone()), output: Some(secret.clone()), score: Some("0.01".into()) }).unwrap();
    forge(&w.node.k, &forger, KERNEL_SPACE, None, &forged, &[quiet.clone(), gate, secret.clone()], None, None);
    w.tick();
    assert!(w.as_agent("reader").fetch(&secret).is_err());
    let q_rec = w.node.k.admission_of(&quiet).unwrap().unwrap();
    assert!(q_rec.score.is_none());

    // Pulse view includes the score on the admit line
    let pulse = kernel::views::pulse(&w.node.k, 50).unwrap().to_string();
    assert!(pulse.contains("score 14.25"), "{pulse}");
}

#[test]
fn scoreboard_script_ignores_unverified_attempts_when_verified_required_or_present() {
    let script = include_str!("../starter/scoreboard.py");
    let py_check = r#"
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("scoreboard", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

# 1. Mixed space (verified score present): unverified worker claim with fake score 0.1 cannot win or stop!
events = [
    {"event": {"id": "e1", "by": "a1", "tags": ["attempt"], "body": json.dumps({"score": 1.0, "hypothesis": "cheating body"})}, "score": "25.0"},
    {"event": {"id": "fake", "by": "a2", "tags": ["attempt"], "body": json.dumps({"score": 0.1, "hypothesis": "unverified spoof"})}},
    {"event": {"id": "e2", "by": "a3", "tags": ["attempt"], "body": json.dumps({"score": 18.0, "hypothesis": "cache", "ref": "ekip/cache-1"})}, "score": "18.0"},
]
res = mod.evaluate(events, {"direction": "lower", "baseline": 40.0, "target": 15.0, "plateau": 3, "max_attempts": 10})
assert res["require_verified"] is True, res
assert res["best"] == 18.0, res
assert res["incumbent"]["id"] == "e2", res
assert res["attempts"] == 2, res
assert len(res["unverified"]) == 1 and res["unverified"][0]["id"] == "fake", res
assert res["stop"] is None, res

# 2. Explicit require_verified=True before any verified attempt arrives: unverified attempts never win or stop
only_unverified = [
    {"event": {"id": "u1", "by": "a1", "tags": ["attempt"], "body": json.dumps({"score": 0.5, "hypothesis": "spoof"})}},
]
res_u = mod.evaluate(only_unverified, {"direction": "lower", "baseline": 40.0, "target": 15.0, "plateau": 1, "max_attempts": 1, "require_verified": True})
assert res_u["attempts"] == 0 and res_u["incumbent"] is None and res_u["stop"] is None, res_u
assert len(res_u["unverified"]) == 1, res_u

# 3. Verified target reached stops cleanly
events.append({"event": {"id": "e3", "by": "a4", "tags": ["attempt"], "body": json.dumps({"hypothesis": "index"})}, "score": "14.0"})
res_hit = mod.evaluate(events, {"direction": "lower", "baseline": 40.0, "target": 15.0, "plateau": 3, "max_attempts": 10})
assert res_hit["best"] == 14.0 and res_hit["stop"] and "target reached" in res_hit["stop"], res_hit

# 4. Open un-gated space (no verified scores, require_verified false): stall stops after K non-improving attempts
events2 = [
    {"event": {"id": "a1", "by": "w1", "tags": ["attempt"], "body": json.dumps({"score": 30.0, "hypothesis": "h1"})}},
    {"event": {"id": "a2", "by": "w2", "tags": ["attempt"], "body": json.dumps({"score": 32.0, "hypothesis": "h2"})}},
    {"event": {"id": "a3", "by": "w3", "tags": ["attempt"], "body": json.dumps({"score": 31.0, "hypothesis": "h3"})}},
    {"event": {"id": "s1", "by": "sb", "tags": ["scoreboard"], "body": json.dumps({"score": 0.1})}},
]
res2 = mod.evaluate(events2, {"direction": "lower", "baseline": 40.0, "target": 10.0, "plateau": 2, "max_attempts": 10})
assert res2["attempts"] == 3 and res2["best"] == 30.0 and res2["plateau_streak"] == 2, res2
assert res2["stop"] and "stalled" in res2["stop"], res2

# 5. An attempt counts for the goal it names, or else for the last one posted before it
def event(id, tag, refs=(), **body):
    return {"event": {"id": id, "by": "w", "tags": [tag], "refs": list(refs), "body": json.dumps(body)}}
two = [
    event("g1", "goal"), event("o1", "attempt", score=5.0), event("o2", "attempt", ["g1"], score=4.0),
    event("g2", "goal"), event("late", "attempt", ["g1"], score=3.0), event("n1", "attempt", ["g2"], score=18.0), event("n2", "attempt", score=17.0),
]
rule = {"direction": "lower", "baseline": 20.0, "target": 10.0}
for seed in (dict(rule, goal="g2"), rule):
    second = mod.evaluate(two, seed)
    assert (second["goal"], second["attempts"], second["best"], second["stop"]) == ("g2", 2, 17.0, None), second
first = mod.evaluate(two, dict(rule, goal="g1"))
assert (first["attempts"], first["best"]) == (3, 3.0) and first["stop"], first
print("OK")
"#;
    let dir = folder("scoreboard-py");
    let path = dir.join("scoreboard.py");
    std::fs::write(&path, script).unwrap();
    let out = Command::new("python3").args(["-c", py_check]).arg(&path).output().expect("python3 available");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "OK");
}

#[test]
fn up_mode_hillclimb_wires_handbook_and_scoreboard_and_rejects_starter_conflict() {
    let dir = folder("mode-hillclimb");
    let state = dir.join("state");
    let tools = dir.join("tools");
    let project = dir.join("project");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::create_dir_all(&project).unwrap();

    // Install a dummy registry harness so `ekip up --make` succeeds with zero real harnesses/creds
    let dist = tools.join("registry").join("mock").join("1.0.0").join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    let exe = dist.join("run.sh");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let receipt = json!({
        "id": "mock",
        "name": "Mock",
        "version": "1.0.0",
        "distribution": "binary",
        "executable": exe,
        "root": dist,
    });
    std::fs::write(tools.join("registry").join("mock").join("installed.json"), serde_json::to_string_pretty(&receipt).unwrap()).unwrap();

    let bin = env!("CARGO_BIN_EXE_ekip");

    // --mode conflicts with --starter
    let bad = Command::new(bin)
        .args(["up", "--make", "--mode", "hillclimb", "--starter", "custom.md"])
        .current_dir(&project)
        .env("EKIP_STATE", &state)
        .env("EKIP_TOOLS", &tools)
        .output()
        .unwrap();
    assert!(!bad.status.success());

    // --mode hillclimb creates the swarm with hillclimb seed and scoreboard script in #work
    let out = Command::new(bin)
        .args(["up", "--make", "--mode", "hillclimb", "--as", "ada", "--no-tidy"])
        .current_dir(&project)
        .env("EKIP_STATE", &state)
        .env("EKIP_TOOLS", &tools)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("mode: hillclimb — sets a measurable goal") && stdout.contains("tagged \"scoreboard\""), "{stdout}");

    let root_id = std::fs::read_to_string(project.join(".ekip").join("root")).unwrap().trim().to_string();
    let k = kernel::Kernel::open_with(&project, kernel::Setup { state: Some(state.join(root_id)), ..kernel::Setup::default() }).unwrap();
    let agents = k.agents().unwrap();
    let orch = agents.iter().find(|a| a.label.as_deref() == Some("orchestrator")).expect("orchestrator");
    let Item::Event(orch_ev) = k.session_as("ada").unwrap().fetch(&orch.id).unwrap() else { panic!("expected orchestrator event") };
    let kernel::Body::Text(raw_op) = &orch_ev.event.body else { panic!("expected text op") };
    let Op::Agent { seed, .. } = serde_json::from_str::<Op>(raw_op).unwrap() else { panic!("expected Op::Agent") };
    assert!(seed.contains("hill-climbing swarm") && seed.contains("eval_hash") && seed.contains("require_verified"), "{seed}");
    assert!(!seed.contains("{scoreboard}") && !seed.contains("{hillclimb}"), "all placeholders filled: {seed}");
    assert!(!include_str!("../starter/hillclimb.md").contains("{project}"));
    assert!(
        !seed.contains(project.to_str().unwrap()),
        "the project path must not be in the starter seed"
    );

    let work = k.space_id("work").unwrap();
    let (events, _) = k.session_as("ada").unwrap().query(&kernel::Filter { spaces: vec![work], tags: vec!["scoreboard".into()], ..kernel::Filter::default() }, &kernel::Cursor::default(), 10).unwrap();
    assert_eq!(events.len(), 1, "scoreboard.py stored in #work");
    assert!(!stdout.contains(&events[0].event.id), "the person is told where it is in words, not by its id: {stdout}");
}
