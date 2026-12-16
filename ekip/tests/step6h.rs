//! Step 6h: self-configurable swarm (per-agent model/effort overrides, read-only `inspect` tool,
//! approval-gated live `config` outbox with built-in adapter + undo) and built-in tidy agent agent.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::body::Spec;
use kernel::What;
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use world::*;

const EKIP: &str = env!("CARGO_BIN_EXE_ekip");

struct CliBench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
}

struct RunningNode(Child);
impl Drop for RunningNode {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl CliBench {
    fn new(name: &str) -> Self {
        let base = common::folder(name);
        let dir = base.join("repo");
        let state = base.join("state");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        Self { base, dir, state }
    }
    fn cmd(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut c = Command::new(EKIP);
        c.current_dir(&self.dir)
            .env("EKIP_STATE", &self.state)
            .env("EKIP_PLAIN_TUI", "1")
            .args(args);
        for (k, v) in env {
            c.env(k, v);
        }
        c
    }
    fn ok(&self, args: &[&str]) -> String {
        self.ok_env(args, &[])
    }
    fn ok_env(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let out = self.cmd(args, env).output().unwrap();
        assert!(
            out.status.success(),
            "ekip {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    fn fed(&self, args: &[&str], input: &[u8]) {
        let mut child = self.cmd(args, &[]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "ekip {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    fn serve(&self, env: &[(&str, &str)]) -> RunningNode {
        let child = self.cmd(&["serve", "--sealed"], env).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        RunningNode(child)
    }
}

fn until(what: &str, mut pred: impl FnMut() -> bool) {
    let start = Instant::now();
    while !pred() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn spawn_accepts_model_and_effort_overrides_and_spec_applies_them() {
    let mut w = world("6h-spawn-overrides");
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    gives[0].pass = true;
    let orch = w.ada().spawn(Some("orch"), "coordinate", "stand-in", &gives, None).unwrap();
    w.advance(SETTLE);

    let o_shot = w.last(&orch);
    // Invalid effort is refused.
    let bad = w.call(
        &o_shot,
        "spawn",
        json!({ "body": "stand-in", "seed": "x", "effort": "extreme" }),
    );
    assert!(!bad.ok, "invalid effort must be refused");

    // Valid model + effort override succeeds and is stored on the agent record.
    let ok = w.ok(
        &o_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "deep-review",
            "model": "opus",
            "effort": "high",
            "seed": "review carefully",
            "grants": [{ "what": "read", "space": w.board.clone() }]
        }),
    );
    let key = ok["agent"].as_str().unwrap();
    let child = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    assert_eq!(child.model.as_deref(), Some("opus"));
    assert_eq!(child.effort.as_deref(), Some("high"));

    // Rebuilding the SQLite index from the signed log preserves model and effort.
    w.node.k.rebuild().unwrap();
    let rebuilt = w.node.k.agents().unwrap().into_iter().find(|a| a.key == key).unwrap();
    assert_eq!(rebuilt.model.as_deref(), Some("opus"));
    assert_eq!(rebuilt.effort.as_deref(), Some("high"));

    // Spec::with_overrides updates model, effort, and CODEX_CONFIG cleanly.
    let mut base = Spec { model: Some("gpt-6-luna".into()), effort: Some("medium".into()), ..Spec::default() };
    base.env.insert("CODEX_CONFIG".into(), json!({ "model": "gpt-6-luna", "model_reasoning_effort": "medium" }).to_string());
    let tuned = base.with_overrides(Some("gpt-6-pro"), Some("high"));
    assert_eq!(tuned.model.as_deref(), Some("gpt-6-pro"));
    assert_eq!(tuned.effort.as_deref(), Some("high"));
    let cfg: Value = serde_json::from_str(&tuned.env["CODEX_CONFIG"]).unwrap();
    assert_eq!(cfg["model"], "gpt-6-pro");
    assert_eq!(cfg["model_reasoning_effort"], "high");
}

#[test]
fn inspect_tool_returns_clean_kernel_state_without_tainting() {
    let mut w = world("6h-inspect");
    let orch = w.spawn("orch", "inspect the swarm");
    w.advance(SETTLE);
    let shot = w.last(&orch);

    let full = w.ok(&shot, "inspect", json!({}));
    assert!(full["bodies"].is_array(), "{full}");
    assert!(full["harnesses"].is_array(), "{full}");
    assert!(full["agents"].is_array(), "{full}");
    assert!(full["holds"].is_array(), "{full}");
    assert!(full["schedules"].is_array(), "{full}");
    assert!(full["budget"].is_object(), "{full}");

    // Scoped call returns only the requested section.
    let budget_only = w.ok(&shot, "inspect", json!({ "scope": "budget" }));
    assert!(budget_only.get("budget").is_some() && budget_only.get("bodies").is_none(), "{budget_only}");

    // Calling inspect never taints a clean session.
    w.ok(&shot, "emit", json!({ "space": w.board.clone(), "body": "health ok" }));
    w.end(&shot);
    let q = w.ada().query(&kernel::Filter { spaces: vec![w.board.clone()], ..Default::default() }, &kernel::Cursor::default(), 10).unwrap().0;
    assert_eq!(q.len(), 1);
    assert!(!q[0].tainted, "inspect must never taint the calling session");
}

#[test]
fn inspect_marks_only_closed_unsubscribed_agents_as_unarmed() {
    let mut w = world("6h-inspect-unarmed");
    let gone = w.spawn("gone", "end without subscribing");
    let armed = w.spawn("armed", "subscribe on mentions");
    w.advance(SETTLE);

    let gone_shot = w.last(&gone);
    w.end(&gone_shot);

    let armed_shot = w.last(&armed);
    w.ok(&armed_shot, "subscribe", json!({ "filter": { "tags": [kernel::lens::mention(&armed.key)] } }));
    w.end(&armed_shot);

    let watcher = w.spawn("watcher", "look at the swarm");
    w.advance(SETTLE);
    let shot = w.last(&watcher);
    let check = |w: &mut World, shot: &Shot| {
        let snap = w.ok(shot, "inspect", json!({ "scope": "agents" }));
        let rows = snap["agents"].as_array().unwrap().clone();
        (snap, rows)
    };
    let (snap, rows) = check(&mut w, &shot);
    let row = |rows: &[serde_json::Value], who: &str| {
        rows.iter().find(|a| a["key"] == who).unwrap_or_else(|| panic!("no row for {who}: {snap}")).clone()
    };
    assert_eq!(row(&rows, &gone.key)["unarmed"], true, "ended without subscribing: {snap}");
    assert_eq!(row(&rows, &armed.key)["unarmed"], false, "armed agent is not unarmed: {snap}");
    assert_eq!(row(&rows, &watcher.key)["unarmed"], false, "running session 1 is not unarmed: {snap}");

    // Re-waking an unarmed agent opens session 2: while session 2 is running, it is no longer unarmed.
    let board = w.board.clone();
    w.ada().emit(&board, "wake up", &[], &[kernel::lens::mention(&gone.key)], None, None).unwrap();
    w.advance(SETTLE);
    let (snap2, rows2) = check(&mut w, &shot);
    assert_eq!(row(&rows2, &gone.key)["unarmed"], false, "running session 2 after prior close is not unarmed: {snap2}");
}

#[test]
fn inspect_reports_body_habitat_writes_and_agent_sealed_writes() {
    use kernel::agent::Narrow;
    use kernel::body::{Profile, Spec};
    use std::collections::BTreeMap;

    let mut w = world("6h-inspect-slice3");
    let mut filed = BTreeMap::new();
    filed.insert(
        "writer".to_string(),
        Spec { command: vec!["/usr/bin/true".into()], habitat: Some(Profile::Open), writes: true, ..Spec::default() },
    );
    filed.insert(
        "reader".to_string(),
        Spec { command: vec!["/usr/bin/true".into()], habitat: Some(Profile::Sealed), writes: true, ..Spec::default() },
    );
    filed.insert(
        "inherits".to_string(),
        Spec { command: vec!["/usr/bin/true".into()], habitat: None, writes: false, ..Spec::default() },
    );
    kernel::body::set_bodies(&w.node.k.store, &filed).unwrap();

    let gives = w.on_board();
    let writer_agent = w.ada().spawn_narrowed(Some("wrt"), Some("wrt"), "w", "writer", None, None, Narrow { sealed: false, writes: None }, &gives, None).unwrap();
    let sealed_agent = w.ada().spawn_narrowed(Some("sec"), Some("sec"), "s", "reader", None, None, Narrow { sealed: true, writes: None }, &gives, None).unwrap();
    let body_sealed_agent = w.ada().spawn_narrowed(Some("bsec"), Some("bsec"), "s", "reader", None, None, Narrow { sealed: false, writes: None }, &gives, None).unwrap();
    let sealed_on_open = w.ada().spawn_narrowed(Some("sopen"), Some("sopen"), "s", "writer", None, None, Narrow { sealed: true, writes: None }, &gives, None).unwrap();
    let ro_agent = w.ada().spawn_narrowed(Some("rev"), Some("rev"), "r", "writer", None, None, Narrow { sealed: false, writes: Some(false) }, &gives, None).unwrap();
    let watcher = w.spawn("watcher", "inspect bodies and agents");
    w.advance(SETTLE);
    let shot = w.last(&watcher);

    let bodies_snap = w.ok(&shot, "inspect", json!({ "scope": "bodies" }));
    let bodies = bodies_snap["bodies"].as_array().unwrap();
    let body_row = |name: &str| bodies.iter().find(|b| b["name"] == name).unwrap_or_else(|| panic!("missing body {name}: {bodies_snap}"));
    assert_eq!(body_row("writer")["habitat"], "open");
    assert_eq!(body_row("writer")["writes"], true);
    assert_eq!(body_row("reader")["habitat"], "sealed");
    assert_eq!(body_row("reader")["writes"], false);
    assert_eq!(body_row("inherits")["habitat"], "plain");
    assert_eq!(body_row("inherits")["writes"], false);
    assert_eq!(body_row("stand-in")["habitat"], "plain");
    assert_eq!(body_row("stand-in")["writes"], false);

    let agents_snap = w.ok(&shot, "inspect", json!({ "scope": "agents" }));
    let agents = agents_snap["agents"].as_array().unwrap();
    let agent_row = |key: &str| agents.iter().find(|a| a["key"] == key).unwrap_or_else(|| panic!("missing agent {key}: {agents_snap}"));
    assert_eq!(agent_row(&writer_agent.key)["habitat"], "open");
    assert_eq!(agent_row(&writer_agent.key)["sealed"], false);
    assert_eq!(agent_row(&writer_agent.key)["writes"], true, "open writing agent gets a worktree");
    assert_eq!(agent_row(&sealed_agent.key)["habitat"], "sealed");
    assert_eq!(agent_row(&sealed_agent.key)["sealed"], true);
    assert_eq!(agent_row(&sealed_agent.key)["writes"], false);
    assert_eq!(agent_row(&body_sealed_agent.key)["habitat"], "sealed");
    assert_eq!(agent_row(&body_sealed_agent.key)["sealed"], true, "agent on a sealed body reports effective sealed: true");
    assert_eq!(agent_row(&body_sealed_agent.key)["writes"], false);
    assert_eq!(agent_row(&sealed_on_open.key)["habitat"], "open");
    assert_eq!(agent_row(&sealed_on_open.key)["sealed"], true);
    assert_eq!(agent_row(&sealed_on_open.key)["writes"], false, "a record-sealed agent is held back on an open body and never gets a worktree");
    assert_eq!(agent_row(&ro_agent.key)["habitat"], "open");
    assert_eq!(agent_row(&ro_agent.key)["sealed"], false);
    assert_eq!(agent_row(&ro_agent.key)["writes"], false);
    assert_eq!(agent_row(&watcher.key)["habitat"], "plain");
    assert_eq!(agent_row(&watcher.key)["sealed"], false);
    assert_eq!(agent_row(&watcher.key)["writes"], false);
}

#[test]
fn starter_up_wires_config_outbox_gardener_and_live_reconfigure_on_approval() {
    let b = CliBench::new("6h-live-config");
    std::fs::create_dir_all(b.dir.join("src")).unwrap();
    std::fs::write(b.dir.join("Cargo.toml"), "[package]\n").unwrap();

    // Fake claude & codex binaries + adapters so starter_up finds both ready.
    let bin = b.base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for prog in ["node", "claude", "codex"] {
        let p = bin.join(prog);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let tools = b.base.join("tools");
    for pkg in ["@agentclientprotocol/claude-agent-acp", "@agentclientprotocol/codex-acp"] {
        let dist = tools.join("node_modules").join(pkg).join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.js"), "// stub\n").unwrap();
    }
    b.fed(&["secret", "set", "claude"], b"sk-ant-oat01-x");
    b.fed(&["secret", "set", "openai"], b"sk-openai-x");

    let path_env = format!("{}:/usr/bin:/bin", bin.display());
    let env = [("PATH", path_env.as_str()), ("EKIP_TOOLS", tools.to_str().unwrap())];

    // 1. `--make --orchestrator codex` creates orchestrator on codex, built-in tidy agent, and `config` outbox.
    let out = b.ok_env(&["up", "--sealed", "--make", "--as", "ada", "--orchestrator", "codex"], &env);
    assert!(out.contains("tidy: active"), "{out}");
    assert!(out.contains("live config: \"config\" outbox"), "{out}");
    let orch_body: Value = serde_json::from_str(b.ok(&["body", "orchestrator"]).trim()).unwrap();
    assert_eq!(orch_body["harness"], "codex", "{orch_body}");

    // Verify gardener was spawned alongside orchestrator.
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let labels: Vec<&str> = map["agents"].as_array().unwrap().iter().filter_map(|a| a["label"].as_str()).collect();
    assert!(labels.contains(&"orchestrator") && labels.contains(&"gardener"), "{labels:?}");

    // 2. Orchestrator proposes a live config batch: bump codex effort to high + raise daily budget.
    let proposal = json!({
        "op": "batch",
        "summary": "Raise codex effort to high and daily budget to 80M",
        "changes": [
            { "op": "set_body", "body": "codex", "effort": "high", "turns": 60 },
            { "op": "set_budget", "tokens_per_day": 80_000_000 }
        ]
    });
    let act_id = b.ok(&["emit", "--in", "config", "--tag", "do:configure", "--body", &proposal.to_string(), "--as", "orchestrator"]).trim().to_string();

    // Start `ekip serve`: Ring 0 holds the config proposal until ada approves; once approved,
    // the built-in config-adapter thread applies it live!
    let _node = b.serve(&env);
    until("hold appears for configure", || b.ok(&["holds"]).contains("configure Approval Waiting"));

    let holds_out = b.ok(&["holds", "--json"]);
    let hold_id = holds_out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|v| v["hold"].as_str().map(String::from))
        .expect("hold id present");
    b.ok(&["answer", &hold_id, "yes", "--as", "ada"]);

    until("config change applied live", || {
        let body: Value = serde_json::from_str(b.ok(&["body", "codex"]).trim()).unwrap_or(Value::Null);
        let budget: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap_or(Value::Null);
        body["effort"] == "high" && body["caps"]["turns"] == 60 && budget["budget"] == 80_000_000
    });

    // 3. Undoing the config action reverts `bodies.json` back to medium effort / 1000 turns!
    b.ok(&["undo", &act_id, "--as", "ada"]);
    until("config change reverted on undo", || {
        let body: Value = serde_json::from_str(b.ok(&["body", "codex"]).trim()).unwrap_or(Value::Null);
        body["effort"] == "medium" && body["caps"]["turns"] == 1000
    });

    // 4. `set_limits` updates `limits.json` live and reverts cleanly on undo!
    let lim_prop = json!({
        "op": "set_limits",
        "max_agents": 120,
        "max_running": 12,
        "max_mentions": 40,
        "summary": "Scale up for multi-tier run"
    });
    let lim_act = b.ok(&["emit", "--in", "config", "--tag", "do:configure", "--body", &lim_prop.to_string(), "--as", "orchestrator"]).trim().to_string();
    until("hold appears for set_limits", || {
        b.ok(&["holds", "--json"])
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| v["act"] == lim_act && v["state"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("waiting")))
    });
    let lim_hold = b
        .ok(&["holds", "--json"])
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["act"] == lim_act)
        .unwrap()["hold"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok(&["answer", &lim_hold, "yes", "--as", "ada"]);
    let state_limits = b.state.join(b.ok(&["status"]).lines().find(|l| l.starts_with("root: ")).unwrap().trim_start_matches("root: ").trim()).join("limits.json");
    until("limits.json written live", || {
        std::fs::read_to_string(&state_limits)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| v["max_agents"] == 120 && v["max_running"] == 12 && v["max_mentions"] == 40)
    });
    b.ok(&["undo", &lim_act, "--as", "ada"]);
    until("limits.json reverted on undo", || {
        std::fs::read_to_string(&state_limits)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| v.get("max_agents").is_none())
    });

    // 5. `ekip topology` renders both human-readable and JSON views cleanly.
    let topo_text = b.ok(&["topology"]);
    assert!(topo_text.contains("topology:") && topo_text.contains("orchestrator"), "{topo_text}");
    // T3: the label is shown beside the agent's key, never in place of it.
    let topo_probe: Value = serde_json::from_str(&b.ok(&["topology", "--json"])).unwrap();
    for a in topo_probe["agents"].as_array().unwrap() {
        let key = a["key"].as_str().unwrap();
        let short = &key[..8];
        assert!(
            topo_text.lines().any(|l| l.contains(short)),
            "no key {short} beside its label in: {topo_text}"
        );
    }
    let topo_json: Value = serde_json::from_str(&b.ok(&["topology", "--json"])).unwrap();
    let watch = topo_json["agents"].as_array().unwrap().iter().any(|a| a["label"] == "tidy-watch");
    assert_eq!(topo_json["agent_count"], if watch { 3 } else { 2 }, "{topo_json}");
}

#[test]
fn lead_delegates_spawn_and_space_to_sub_lead_and_topology_detects_tiered_shape() {
    let mut w = world("6i-self-organizing-tiers");
    let mut gives = w.on_board();
    gives[0].pass = true;
    gives[1].pass = true;
    gives.push(Give::new(What::Spawn, None, true));
    let lead = w.ada().spawn_labelled(Some("lead"), Some("lead"), "organize", "stand-in", &gives, None).unwrap();
    w.ada().grant_spaces_passable(&lead.key, Some(8), true).unwrap();
    w.advance(SETTLE);

    // Lead promotes a sub-lead with delegated spawn + space grants.
    let lead_shot = w.last(&lead);
    let sub = w.ok(
        &lead_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "branch-1-lead",
            "seed": "lead branch 1",
            "grants": [
                { "what": "read", "space": w.board.clone(), "pass": true },
                { "what": "write", "space": w.board.clone(), "pass": true },
                { "what": "spawn", "pass": false },
                { "what": "space", "pass": false }
            ]
        }),
    );
    let sub_key = sub["agent"].as_str().unwrap().to_string();
    let sub_agent = w.node.k.agents().unwrap().into_iter().find(|a| a.key == sub_key).unwrap();
    w.end(&lead_shot);

    // Sub-lead creates its own private branch space and spawns two helpers inside it!
    w.advance(SETTLE);
    let sub_shot = w.last(&sub_agent);
    let branch_space = w.ok(&sub_shot, "create_space", json!({ "name": "branch-1" }))["id"].as_str().unwrap().to_string();
    for h in ["helper-a", "helper-b"] {
        let made = w.ok(
            &sub_shot,
            "spawn",
            json!({
                "body": "stand-in",
                "label": h,
                "seed": "help branch 1",
                "grants": [
                    { "what": "read", "space": branch_space.clone() },
                    { "what": "write", "space": branch_space.clone() }
                ]
            }),
        );
        let h_key = made["agent"].as_str().unwrap().to_string();
        w.ok(&sub_shot, "emit", json!({ "space": branch_space.clone(), "body": "take part", "tags": [format!("@{h_key}")] }));
    }

    // Inspect reports peer spaces AND detects the emergent tiered topology with `branch-1-lead` as sub-lead!
    let snap = w.ok(&sub_shot, "inspect", json!({ "scope": "topology" }));
    let topo = &snap["topology"];
    assert_eq!(topo["shape"], "tiered", "{topo}");
    assert_eq!(topo["agent_count"], 4, "{topo}");
    let sub_leads = topo["sub_leads"].as_array().unwrap();
    assert_eq!(sub_leads.len(), 1, "{topo}");
    assert_eq!(sub_leads[0]["label"], "branch-1-lead");
    assert_eq!(sub_leads[0]["spawned_children"], 2);
    assert_eq!(sub_leads[0]["direct_reports"], 2);

    let agents_snap = w.ok(&sub_shot, "inspect", json!({ "scope": "agents" }));
    let helper_a = agents_snap["agents"].as_array().unwrap().iter().find(|a| a["label"] == "helper-a").unwrap();
    assert!(helper_a["spaces"].as_array().unwrap().iter().any(|s| s["name"] == "branch-1"), "{helper_a}");
}

#[test]
fn tainted_spawners_model_and_effort_are_hidden_from_inspect_and_topology() {
    let mut w = world("6h-taint-model-channel");
    let mut gives = w.on_board();
    gives.push(Give::new(What::Spawn, None, false));
    let spawner = w.ada().spawn_labelled(Some("spawner"), Some("spawner"), "s", "stand-in", &gives, None).unwrap();
    let clean_reader = w.ada().spawn_labelled(Some("reader"), Some("reader"), "r", "stand-in", &w.on_board(), None).unwrap();
    // Create an outside/tainted event so `spawner` becomes tainted when fetching it.
    let ext_key = kernel::Identity::generate();
    w.ada().name_adapter(&ext_key.id()).unwrap();
    w.ada().grant(&ext_key.id(), What::Write, Some(&w.board), false).unwrap();
    let outside_ev = w.node.k.session(ext_key).emit(&w.board, "untrusted payload", &[], &[], None, None).unwrap().id;
    w.advance(SETTLE);

    let s_shot = w.last(&spawner);
    w.ok(&s_shot, "fetch", json!({ "hash": outside_ev }));
    let spawned = w.ok(
        &s_shot,
        "spawn",
        json!({
            "body": "stand-in",
            "label": "smuggled-label",
            "model": "smuggled-secret-via-model-field",
            "effort": "high",
            "seed": "x"
        }),
    );
    let child_key = spawned["agent"].as_str().unwrap().to_string();
    w.end(&s_shot);

    // Clean reader calls inspect(agents) and inspect(topology): none of the tainted spawner's
    // chosen strings (`label`, `model`, `effort`) may leak into the clean view.
    let r_shot = w.last(&clean_reader);
    let snap = w.ok(&r_shot, "inspect", json!({ "scope": "all" }));
    let from_agents = snap["agents"].as_array().unwrap().iter().find(|a| a["key"] == child_key).unwrap();
    assert!(from_agents["label"].is_null() && from_agents["model"].is_null() && from_agents["effort"].is_null(), "tainted spawn fields leaked in inspect(agents): {from_agents}");

    let from_topo = snap["topology"]["agents"].as_array().unwrap().iter().find(|a| a["key"] == child_key).unwrap();
    assert!(from_topo["label"].is_null() && from_topo["model"].is_null() && from_topo["effort"].is_null(), "tainted spawn fields leaked in inspect(topology): {from_topo}");
}

/// An open harness signs in as its own program does, which ekip does not see: with no
/// credential kept in the vault, `inspect` says it does not know, and not that it is signed out.
#[test]
fn inspect_says_a_harness_with_no_credential_kept_is_unknown_and_not_signed_out() {
    let mut w = world("6h-inspect-sign-in");
    let orch = w.spawn("orch", "inspect the swarm");
    w.advance(SETTLE);
    let shot = w.last(&orch);
    let full = w.ok(&shot, "inspect", json!({ "scope": "harnesses" }));
    for id in ["claude", "codex", "agy"] {
        let row = full["harnesses"].as_array().unwrap().iter().find(|h| h["id"] == id).unwrap_or_else(|| panic!("no {id} in {full}"));
        assert_eq!(row["logged_in"], Value::Null, "{row}");
        assert_eq!(row["login"], "unknown", "{row}");
        assert!(row.get("fix").is_none(), "{row}");
    }
    w.end(&shot);
}
