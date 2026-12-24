//! Teams (0.2.3): a starter folder added to a swarm whose node is running, and what `ekip team`
//! builds on it. Everything is offline: the harnesses are empty programs, the agents are
//! `scripted`, and the node is the real `ekip serve`.

use kernel::body::{self, Spec};
use kernel::{Filter, Found, Kernel, Setup};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
}

struct Node(Child);
impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

impl Bench {
    /// A project folder, and a machine on which the named harnesses look installed.
    fn new(name: &str, harnesses: &[&str]) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("teams-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("project"), base.join("state"));
        write(&dir.join("src/lib.rs"), "pub fn ok() {}\n");
        std::fs::create_dir_all(&state).unwrap();
        write(&base.join("tools/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"), "");
        for harness in harnesses.iter().chain(&["node"]) {
            use std::os::unix::fs::PermissionsExt;
            let path = base.join("bin").join(harness);
            write(&path, "#!/bin/sh\nexit 0\n");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // python3 is what a script body runs on, and nothing else of this machine's is looked for
        if let Some(python) = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|p| p.join("python3")).find(|p| p.is_file()) {
            std::os::unix::fs::symlink(python, base.join("bin/python3")).unwrap();
        }
        Bench { base, dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env("EKIP_TOOLS", self.base.join("tools")).env("PATH", format!("{}:/usr/bin:/bin", self.base.join("bin").display()));
        command
    }
    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = self.command(args).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn ok(&self, args: &[&str]) -> String {
        let (ok, said) = self.run(args);
        assert!(ok, "{args:?}: {said}");
        said
    }
    /// The built-in swarm, made and not started, with every body turned into a stand-in.
    fn made(name: &str, harnesses: &[&str], script: &str) -> Bench {
        let b = Bench::new(name, harnesses);
        b.ok(&["up", "--make", "--as", "ada", "--no-tidy"]);
        b.stand_in(script);
        b
    }
    fn stand_in(&self, script: &str) {
        let k = self.k();
        let spec = Spec::command(vec![env!("CARGO_BIN_EXE_scripted").into(), script.into()], BTreeMap::new());
        let all = body::bodies(&k.store).unwrap().into_keys().map(|name| (name, spec.clone())).collect();
        body::set_bodies(&k.store, &all).unwrap();
    }
    /// One body, as another stand-in than the rest.
    fn stand_in_for(&self, name: &str, script: &str) {
        let k = self.k();
        let mut all = body::bodies(&k.store).unwrap();
        all.insert(name.into(), Spec::command(vec![env!("CARGO_BIN_EXE_scripted").into(), script.into()], BTreeMap::new()));
        body::set_bodies(&k.store, &all).unwrap();
    }
    /// Every body as the stand-in that does what a team's page says, and these bodies besides.
    fn crew(name: &str, more: &[&str]) -> Bench {
        let b = Bench::made(name, &["claude"], "idle");
        b.stand_in_crew(&["claude"]);
        b.stand_in_crew(more);
        b
    }
    fn stand_in_crew(&self, names: &[&str]) {
        let k = self.k();
        let python = std::fs::canonicalize(self.base.join("bin/python3")).unwrap().display().to_string();
        let mut all = body::bodies(&k.store).unwrap();
        for name in names {
            all.insert(name.to_string(), Spec::command(vec![python.clone(), concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/crew.py").into()], BTreeMap::new()));
        }
        body::set_bodies(&k.store, &all).unwrap();
    }
    fn serve(&self) -> Node {
        self.serve_in("plain")
    }
    fn serve_in(&self, habitat: &str) -> Node {
        let said = self.base.join("serve.txt");
        let log = std::fs::File::create(&said).unwrap();
        let node = Node(self.command(&["serve", "--habitat", habitat, "--window", "0", "--jitter", "0", "--timer-floor", "500", "--rest", "0"]).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
        until("the node serves", || std::fs::read_to_string(&said).unwrap().contains("serving http"));
        node
    }
    fn k(&self) -> Kernel {
        let root = std::fs::read_to_string(self.dir.join(".ekip/root")).unwrap().trim().to_string();
        Kernel::open_with(&self.dir, Setup { state: Some(self.state.join(root)), ..Setup::default() }).unwrap()
    }
    fn folder(&self, name: &str, manifest: &Value, files: &[(&str, &str)]) -> String {
        let dir = self.base.join("folders").join(name);
        write(&dir.join("starter.json"), &manifest.to_string());
        for (file, text) in files {
            write(&dir.join(file), text);
        }
        dir.display().to_string()
    }
    /// What is written in a space, in the log's order.
    fn events(&self, space: &str, tags: &[&str]) -> Vec<Found> {
        let k = self.k();
        let filter = Filter { spaces: vec![k.space_id(space).unwrap()], tags: tags.iter().map(|t| t.to_string()).collect(), ..Filter::default() };
        k.session_as("ada").unwrap().query(&filter, &Default::default(), 1000).unwrap().0
    }
    /// How many sessions an agent, by the name of its key on this node, was opened for.
    fn wakes(&self, name: &str) -> usize {
        let k = self.k();
        let Ok(key) = k.store.load_agent_key(name) else { return 0 };
        let agent = k.agent_of(&key.id()).unwrap();
        agent.map_or(0, |a| k.wakes().unwrap().iter().filter(|w| w.agent == a.id).count())
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }
}

/// The trial. A folder is applied to a swarm whose node runs. The node takes a turn every
/// fifth of a second, and ten times that often while a session is open: with the agents
/// written one transaction each, the first ones woke before the last ones existed.
#[test]
fn a_folder_added_to_a_running_node_appears_whole_before_any_of_it_wakes() {
    let b = Bench::made("live-whole", &["claude"], "idle");
    // a session that stays open, so that the node takes its turns often
    b.stand_in_for("orchestrator", "steered");
    let _node = b.serve();
    until("a session is open", || b.wakes("orchestrator") == 1);
    let agents: Vec<Value> = (0..90).map(|i| json!({ "name": format!("a{i}"), "body": "claude", "seed_json": { "in": "{space_id:desk}" }, "read": ["desk"], "write": ["desk"] })).collect();
    let folder = b.folder("many", &json!({ "spaces": [{ "name": "desk" }], "items": [{ "space": "desk", "file": "page.md" }], "watches": [{ "folder": "src", "space": "desk" }], "agents": agents }), &[("page.md", "a page")]);
    b.ok(&["up", "--make", "--as", "ada", "--starter", &folder]);

    until("every agent woke, with no restart", || (0..90).all(|i| b.wakes(&format!("a{i}")) == 1));
    let index = rusqlite::Connection::open(b.k().store.index_path()).unwrap();
    let last_agent: i64 = index.query_row("SELECT MAX(seq) FROM agents", [], |r| r.get(0)).unwrap();
    let woke_early: i64 = index.query_row("SELECT COUNT(*) FROM wakes w JOIN agents a ON a.id = w.agent WHERE w.seq < ?1 AND a.label LIKE 'a%'", [last_agent], |r| r.get(0)).unwrap();
    assert_eq!(woke_early, 0, "agents of the folder woke before all of it was written");

    // the watch it brought is looked at by the node that was already running
    std::thread::sleep(Duration::from_millis(2500));
    write(&b.dir.join("src/new.rs"), "// new\n");
    until("the watched folder is heard", || b.events("desk", &[]).iter().any(|f| matches!(&f.event.body, kernel::Body::Text(t) if t.contains("new.rs"))));
}

/// Two commands that each add a watch at the same moment: both watches are kept, and neither
/// command fails because the other renamed the file it was writing.
#[test]
fn watches_added_at_the_same_moment_are_all_kept() {
    let b = Bench::made("watch-race", &["claude"], "idle");
    for round in 0..5 {
        let mut running = Vec::new();
        for i in 0..8 {
            let folder = b.base.join(format!("watched-{round}-{i}"));
            std::fs::create_dir_all(&folder).unwrap();
            running.push(b.command(&["watch", folder.to_str().unwrap(), "--in", "work", "--as", "ada"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
        }
        for child in running {
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        assert_eq!(kernel::watch::watches(&b.k().store.state).unwrap().len(), (round + 1) * 8, "a watch was lost");
    }
}

fn text(found: &Found) -> String {
    match &found.event.body {
        kernel::Body::Text(text) => text.clone(),
        _ => String::new(),
    }
}

impl Bench {
    fn teams(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["teams", "--json"])).unwrap()
    }
    fn team(&self, name: &str) -> Value {
        self.teams().into_iter().find(|t| t["team"] == name).unwrap_or_else(|| panic!("no team {name}"))
    }
    /// How many records the log holds.
    fn records(&self) -> i64 {
        rusqlite::Connection::open(self.k().store.index_path()).unwrap().query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap()
    }
    /// The reviewer team of the index under another name, as a person would copy it.
    fn copied(&self, name: &str) -> String {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teams/reviewer");
        let read = |file: &str| std::fs::read_to_string(from.join(file)).unwrap();
        self.folder(name, &serde_json::from_str(&read("starter.json")).unwrap(), &[("builder.md", &read("builder.md")), ("reviewer.md", &read("reviewer.md"))])
    }
    fn say(&self, space: &str, line: &str, tag: &str) -> String {
        let k = self.k();
        let space = k.space_id(space).unwrap();
        k.session_as("ada").unwrap().emit(&space, line, &[], &[tag.to_string()], None, None).unwrap().id
    }
}

/// The two teams of the reviewer's shape at once, on a node that is running: each reviewer first
/// wakes after its own builder posted, and its verdict points at that post.
#[test]
fn two_reviewer_teams_work_side_by_side_and_each_reviewer_waits_for_its_builder() {
    let b = Bench::crew("two", &["codex"]);
    let dials = |b: &Bench| (b.k().budget().unwrap(), format!("{:?}", kernel::node::read_limits(&b.k().store).unwrap()), b.k().agent_of(&b.k().store.load_agent_key("orchestrator").unwrap().id()).unwrap().map(|a| format!("{a:?}")));
    let before = dials(&b);
    let _node = b.serve();
    let said = b.ok(&["team", "add", "reviewer"]);
    assert!(said.contains("codex") && !said.contains("instead"), "{said}");
    b.ok(&["team", "add", &b.copied("second")]);
    for team in ["reviewer", "second"] {
        let desk = format!("{team}.desk");
        until("the verdict", || !b.events(&desk, &["verdict"]).is_empty());
        let (ready, verdict) = (b.events(&desk, &["ready"]), b.events(&desk, &["verdict"]));
        assert_eq!((ready.len(), verdict.len()), (1, 1));
        assert_eq!(verdict[0].event.refs, [ready[0].event.id.clone()]);
        let k = b.k();
        let key = |role: &str| k.store.load_agent_key(&format!("{team}.{role}")).unwrap().id();
        assert_eq!((ready[0].event.by.clone(), verdict[0].event.by.clone()), (key("builder"), key("reviewer")));
        let woke: i64 = rusqlite::Connection::open(k.store.index_path())
            .unwrap()
            .query_row("SELECT (SELECT MIN(w.seq) FROM wakes w JOIN agents a ON a.id = w.agent WHERE a.key = ?1) - (SELECT seq FROM events WHERE id = ?2)", [key("reviewer"), ready[0].event.id.clone()], |r| r.get(0))
            .unwrap();
        assert!(woke > 0, "the reviewer woke before there was anything to review");
    }
    until("both builders settled", || b.events("main", &["settled"]).len() == 2);
    assert_eq!(before, dials(&b), "adding a team changes neither the limits nor the swarm's orchestrator");
    let t = b.team("reviewer");
    assert_eq!((t["state"].as_str(), t["roles"][1]["role"].as_str(), t["roles"][1]["body"].as_str()), (Some("running"), Some("reviewer"), Some("codex")));
    assert!(t["roles"][1]["same_model_as"].is_null());

    // added again while it runs: nothing is written, even with other words
    until("all is quiet", || {
        let n = b.records();
        std::thread::sleep(Duration::from_millis(1500));
        n == b.records()
    });
    let n = b.records();
    assert!(b.ok(&["team", "add", "reviewer", "and", "this"]).contains("running already"));
    assert_eq!(n, b.records());
}

/// Stop ends the team, what it started, its schedule and its watch, also after a restart; the
/// other team goes on; and adding it again goes on from what it had written.
#[test]
fn a_stopped_team_stays_stopped_until_it_is_added_again() {
    let b = Bench::crew("stop", &["codex"]);
    let page = json!({ "do": "busy", "space": "{space_id:yard}" });
    let folder = b.folder("busy", &json!({
        "spaces": [{ "name": "yard" }],
        "watches": [{ "folder": "src", "space": "yard" }],
        "agents": [{ "name": "worker", "lead": true, "body": "claude", "seed_json": page, "read": ["yard"], "write": ["yard"] }]
    }), &[]);
    let node = b.serve();
    b.ok(&["team", "add", &folder]);
    b.ok(&["team", "add", "reviewer"]);
    until("the helper it started ran", || !b.events("busy.yard", &["helper"]).is_empty());
    until("its schedule came round", || b.events("busy.yard", &["busy"]).len() > 2);
    assert_eq!(b.team("busy")["helpers"], 1);
    until("the review is done", || !b.events("main", &["settled"]).is_empty());

    assert!(b.ok(&["team", "stop", "busy"]).contains("is stopped"));
    assert!(kernel::watch::watches(&b.k().store.state).unwrap().is_empty());
    let closed = || b.k().wakes().unwrap().iter().all(|w| w.closed.is_some());
    until("its sessions are closed", closed);
    let quiet = |why: &str| {
        let count = || (b.events("busy.yard", &["busy"]).len(), b.events("busy.yard", &["helper"]).len(), b.k().wakes().unwrap().len());
        let before = count();
        b.say("busy.yard", "anyone?", "poke");
        write(&b.dir.join("src/lib.rs"), why);
        std::thread::sleep(Duration::from_millis(3000));
        assert_eq!(before, count(), "a stopped team ran: {why}");
    };
    quiet("// a trigger after the stop\n");
    drop(node);
    let _node = b.serve();
    quiet("// a trigger after a restart\n");
    let (busy, other) = (b.team("busy"), b.team("reviewer"));
    assert_eq!((busy["state"].as_str(), busy["helpers"].as_u64(), busy["roles"][0]["state"].as_str()), (Some("stopped"), Some(0), Some("stopped")));
    assert_eq!(other["state"], "running", "the other team is not touched");
    assert!(b.ok(&["team", "stop", "busy"]).contains("stopped already"));

    // again: the same space with all that was in it, one worker, told that it ran before
    let had = b.events("busy.yard", &[]).len();
    let space = b.k().space_id("busy.yard").unwrap();
    b.ok(&["team", "add", &folder]);
    let told = || b.events("busy.yard", &["busy"]).iter().filter(|f| text(f).contains("ran here before")).count();
    until("it is back", || told() > 0);
    assert_eq!(space, b.k().space_id("busy.yard").unwrap());
    assert!(b.events("busy.yard", &[]).len() > had);
    let t = b.team("busy");
    assert_eq!((t["state"].as_str(), t["roles"].as_array().unwrap().len()), (Some("running"), 1));
    assert_eq!(kernel::watch::watches(&b.k().store.state).unwrap().len(), 1);
}

/// A change posted while the team was stopped is what its reviewer wakes for when it is back,
/// once; what it had judged before is not judged again. A restart brings nothing twice.
#[test]
fn a_team_added_again_picks_up_what_was_left_and_does_nothing_twice() {
    let b = Bench::crew("again", &["codex"]);
    let node = b.serve();
    b.ok(&["team", "add", "reviewer"]);
    until("the first verdict", || !b.events("main", &["settled"]).is_empty());
    b.ok(&["team", "stop", "reviewer"]);
    let left = b.say("reviewer.desk", "another change", "ready");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(b.events("reviewer.desk", &["verdict"]).len(), 1);
    b.ok(&["team", "add", "reviewer"]);
    until("the change that was left is judged", || b.events("reviewer.desk", &["verdict"]).iter().any(|v| v.event.refs == [left.clone()]));
    drop(node);
    let _node = b.serve();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!((b.events("reviewer.desk", &["ready"]).len(), b.events("reviewer.desk", &["verdict"]).len()), (2, 2));
    // and it still listens
    let new = b.say("reviewer.desk", "a third", "ready");
    until("a new change is judged", || b.events("reviewer.desk", &["verdict"]).iter().any(|v| v.event.refs == [new.clone()]));
    assert_eq!(b.teams().len(), 1);
}

/// With no swarm in the folder, `team add` starts one with that team, and its node.
#[test]
fn adding_a_team_where_no_swarm_is_starts_one() {
    let b = Bench::new("nothing", &["claude"]);
    let said = b.base.join("said.txt");
    let log = std::fs::File::create(&said).unwrap();
    let _node = Node(b.command(&["team", "add", "reviewer", "look", "at", "it", "--as", "ada"]).stdin(Stdio::piped()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
    until("the team is there and the node serves", || {
        let said = std::fs::read_to_string(&said).unwrap();
        said.contains("reviewer: running") && b.dir.join(".ekip/root").exists() && b.k().store.is_served()
    });
    assert_eq!(b.team("reviewer")["state"], "running");
}

/// A folder with one page is one lead with that page and the person's words.
#[test]
fn a_page_of_words_is_a_team_and_starts_a_swarm() {
    let b = Bench::new("words", &["claude"]);
    let page = b.base.join("folders/scribe");
    write(&page.join("page.md"), "You keep the notes in {space_id:desk}.\n");
    // nothing is made for a team that is not one
    assert!(!b.run(&["up", "--make", "--as", "ada", "--team", "nosuch"]).0);
    assert!(!b.dir.join(".ekip").exists());
    let said = b.ok(&["up", "--make", "--as", "ada", "--no-tidy", "--team", page.to_str().unwrap(), "tidy", "the", "notes"]);
    assert!(said.contains("scribe: running"), "{said}");
    b.stand_in_crew(&["claude", "orchestrator"]);
    let _node = b.serve();
    until("the lead ran", || !b.events("scribe.desk", &["told"]).is_empty());
    let told = text(&b.events("scribe.desk", &["told"])[0]);
    assert!(told.starts_with("You keep the notes in") && told.contains("tidy the notes"), "{told}");
    let t = b.team("scribe");
    assert_eq!((t["roles"][0]["role"].as_str(), t["roles"][0]["agent"].as_str()), (Some("lead"), Some("scribe.lead")));
    // two pages say nothing of which is the team
    write(&page.join("other.md"), "another");
    assert!(b.run(&["team", "add", page.to_str().unwrap()]).1.contains("just one page"));
}

#[test]
fn a_role_runs_on_what_was_asked_or_says_what_it_runs_on_instead() {
    let b = Bench::crew("with", &["codex", "third"]);
    assert!(b.run(&["team", "add", "reviewer", "--with", "boss=codex"]).1.contains("builder, reviewer"));
    // asked and there: no notice
    let said = b.ok(&["team", "add", "reviewer", "--with", "reviewer=third:some-model"]);
    assert!(!said.contains("instead"), "{said}");
    let r = &b.team("reviewer")["roles"][1];
    assert_eq!((r["body"].as_str(), r["model"].as_str(), r["asked_model"].as_str()), (Some("third"), Some("some-model"), Some("some-model")));
    assert!(b.events("main", &["team", "fallback"]).is_empty());

    // asked and not there: it runs on another that no role of the team has, and says so twice
    let said = b.ok(&["team", "add", &b.copied("second"), "--with", "reviewer=absent"]);
    let notices = b.events("main", &["team", "fallback"]);
    assert_eq!(notices.len(), 1);
    let line = text(&notices[0]);
    assert!(said.contains(&line) && line.contains("reviewer") && line.contains("absent") && line.contains("codex"), "{line} / {said}");
    let r = &b.team("second")["roles"][1];
    assert_eq!((r["body"].as_str(), r["asked_model"].as_str()), (Some("codex"), Some("absent")));

    // on the builder's own model it is shown as such
    let said = b.ok(&["team", "add", &b.copied("same"), "--with", "reviewer=claude"]);
    assert!(said.contains("not an independent review"), "{said}");
    assert_eq!(b.team("same")["roles"][1]["same_model_as"], "builder");
}

/// An addition that fails leaves a stopped team as it was, to be added again.
#[test]
fn an_addition_that_fails_changes_nothing() {
    let b = Bench::crew("frail", &[]);
    let agent = json!({ "name": "worker", "body": "claude", "seed_json": { "do": "helper", "space": "{space_id:yard}" }, "read": ["yard"], "write": ["yard"] });
    let sound = json!({ "spaces": [{ "name": "yard" }], "agents": [agent] });
    let script = json!({ "name": "s", "script": { "interpreter": "perl", "item_file": "s.pl" }, "seed": "s.pl", "read": ["yard"] });
    let broken = json!({ "spaces": [{ "name": "yard" }], "items": [{ "space": "yard", "file": "s.pl" }], "agents": [agent, script] });
    let folder = b.folder("frail", &sound, &[("s.pl", "1;")]);
    b.ok(&["team", "add", &folder]);
    b.ok(&["team", "stop", "frail"]);
    let (records, key) = (b.records(), b.k().store.load_agent_key("frail.worker").unwrap().id());
    b.folder("frail", &broken, &[]);
    let (ok, said) = b.run(&["team", "add", &folder]);
    assert!(!ok && said.contains("perl"), "{said}");
    assert_eq!((records, key), (b.records(), b.k().store.load_agent_key("frail.worker").unwrap().id()));
    assert_eq!(b.team("frail")["state"], "stopped");
    b.folder("frail", &sound, &[]);
    b.ok(&["team", "add", &folder]);
    assert_eq!(b.team("frail")["state"], "running");
}

/// The hill climb: the lead starts the scoreboard and three attempts, the scoreboard ranks them
/// and stops it on the target. A script runs sealed, which is this system's sandbox.
#[cfg(target_os = "macos")]
#[test]
fn the_hill_climb_keeps_score_and_stops_by_itself() {
    let b = Bench::crew("climb", &["orchestrator"]);
    let _node = b.serve_in("open");
    b.ok(&["team", "add", "hillclimb", "make", "it", "faster"]);
    until("it stopped by itself", || !b.events("main", &["climbed"]).is_empty());
    let end: Value = serde_json::from_str(&text(&b.events("main", &["climbed"])[0])).unwrap();
    assert_eq!(b.events("hillclimb.climb", &["attempt"]).len(), 3);
    assert!(end["stop"] != json!(false) && end.to_string().contains("target"), "{end}");
}
