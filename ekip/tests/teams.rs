//! Teams (0.2.3): a starter folder added to a swarm whose node is running, and what `ekip team`
//! builds on it. Everything is offline: the harnesses are empty programs, the agents are
//! `scripted`, and the node is the real `ekip serve`.

#[path = "common/plain.rs"]
mod plain;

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
            // node runs the adapter: a stand-in that opens a session, as a harness that is signed in does
            let runs = if *harness == "node" { format!("exec '{}' worker sonnet haiku", env!("CARGO_BIN_EXE_fake-acp")) } else { "exit 0".into() };
            write(&path, &format!("#!/bin/sh\n{runs}\n"));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // python3 is what a script body runs on, and nothing else of this machine's is looked for
        if let Some(python) = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|p| p.join("python3")).find(|p| p.is_file()) {
            std::os::unix::fs::symlink(python, base.join("bin/python3")).unwrap();
        }
        Bench { base, dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = plain::command(env!("CARGO_BIN_EXE_ekip"));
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
        self.copy_of("reviewer", name, |_| ())
    }
    /// A team of the index under another name, with its config changed.
    fn copy_of(&self, team: &str, name: &str, change: impl Fn(&mut Value)) -> String {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teams").join(team);
        let files: Vec<(String, String)> = std::fs::read_dir(from).unwrap().map(|e| e.unwrap().path()).map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap())).collect();
        let mut manifest = serde_json::from_str(&files.iter().find(|f| f.0 == "starter.json").unwrap().1).unwrap();
        change(&mut manifest);
        self.folder(name, &manifest, &files.iter().filter(|f| f.0 != "starter.json").map(|(f, t)| (f.as_str(), t.as_str())).collect::<Vec<_>>())
    }
    /// The swarm's dials and its orchestrator, which a team never changes.
    fn dials(&self) -> String {
        let k = self.k();
        let orchestrator = k.agent_of(&k.store.load_agent_key("orchestrator").unwrap().id()).unwrap();
        format!("{:?} {:?} {orchestrator:?}", k.budget().unwrap(), kernel::node::read_limits(&k.store).unwrap())
    }
    /// The project as a git repository, with one commit on `main`.
    fn git(&self, args: &[&str]) -> String {
        let who = ["-c", "user.name=t", "-c", "user.email=t@users.noreply.github.com", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"];
        let out = plain::command("git").args(who).args(args).current_dir(&self.dir).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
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
    let before = b.dials();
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
    assert_eq!(before, b.dials(), "adding a team changes neither the limits nor the swarm's orchestrator");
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

/// A swarm started for a team runs that team and nothing else that costs tokens: ekip's own two
/// agents open no session until a person speaks to them, and what a person says to a role is not
/// said to them.
#[test]
fn a_swarm_started_for_a_team_is_quiet_about_everything_else() {
    let b = Bench::new("quiet-start", &["claude"]);
    b.ok(&["up", "--make", "--as", "ada", "--team", "reviewer", "look", "at", "my", "change"]);
    b.stand_in("idle");
    b.stand_in_crew(&["claude"]);
    let _node = b.serve();
    until("the team did its work", || !b.events("main", &["settled"]).is_empty());
    b.ok(&["wake", "reviewer.builder", "thank you", "--in", "main", "--as", "ada"]);
    until("the role was woken", || b.wakes("reviewer.builder") >= 3);
    b.ok(&["team", "add", &b.copied("second")]);
    until("a second team works too", || b.events("main", &["settled"]).len() >= 2);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!((b.wakes("orchestrator"), b.wakes("gardener")), (0, 0));
    let k = b.k();
    let page = |name: &str| kernel_seed(&k, name);
    assert!(page("orchestrator").contains("started for a team") && !page("orchestrator").contains("greet the person"), "{}", page("orchestrator"));
    assert!(page("gardener").contains("your first wake is a person's mention of you") && !page("gardener").contains("just created"), "{}", page("gardener"));
    // an agent that names them wakes neither: only a person starts what costs tokens
    for name in ["orchestrator", "gardener"] {
        let key = k.store.load_agent_key(name).unwrap().id();
        k.session_as("reviewer.builder").unwrap().emit(&k.space_id("main").unwrap(), "look at this", &[], &[kernel::lens::mention(&key)], None, None).unwrap();
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!((b.wakes("orchestrator"), b.wakes("gardener")), (0, 0));
    // a line typed in the terminal is a person's, and names the one it is for
    for (name, other) in [("orchestrator", 0), ("gardener", 1)] {
        let key = k.store.load_agent_key(name).unwrap().id();
        k.session_as("ada").unwrap().emit(&k.space_id("main").unwrap(), "are you there?", &[], &[kernel::lens::mention(&key)], None, None).unwrap();
        until("it answers a person", || b.wakes(name) == 1);
        assert_eq!(b.wakes(if other == 0 { "gardener" } else { "orchestrator" }), other);
    }
}

fn kernel_seed(k: &Kernel, name: &str) -> String {
    let key = k.store.load_agent_key(name).unwrap();
    let agent = k.agent_of(&key.id()).unwrap().unwrap();
    k.digest(&agent, &key, Vec::new(), false, &kernel::lens::Caps::default()).unwrap().seed.body.unwrap()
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
    let b = Bench::crew("with", &["codex"]);
    b.harness("third", "worker");
    assert!(b.run(&["team", "add", "reviewer", "--with", "boss=codex"]).1.contains("builder, reviewer"));
    // asked and there: no notice
    let said = b.ok(&["team", "add", "reviewer", "--with", "reviewer=third:small"]);
    assert!(!said.contains("instead"), "{said}");
    let r = &b.team("reviewer")["roles"][1];
    assert_eq!((r["body"].as_str(), r["model"].as_str(), r["asked_model"].as_str()), (Some("third"), Some("small"), Some("small")));
    assert!(b.events("main", &["team", "fallback"]).is_empty());

    // asked and not there: it runs on another that no role of the team has, and says so twice
    let said = b.ok(&["team", "add", &b.copied("second"), "--with", "reviewer=absent"]);
    let notices = b.events("main", &["team", "fallback"]);
    assert_eq!(notices.len(), 1);
    let told: Value = serde_json::from_str(&text(&notices[0])).unwrap();
    assert_eq!((told["role"].as_str(), told["asked_model"].as_str(), told["used_model"].as_str()), (Some("reviewer"), Some("absent"), Some("codex")));
    let line = told["says"].as_str().unwrap().to_string();
    assert!(said.contains(&line) && line.contains("reviewer") && line.contains("absent") && line.contains("codex"), "{line} / {said}");
    let r = &b.team("second")["roles"][1];
    assert_eq!((r["body"].as_str(), r["asked_model"].as_str()), (Some("codex"), Some("absent")));

    // a plain command has no model to choose, and an agent put on one would never run
    let said = b.ok(&["team", "add", &b.copied("plain"), "--with", "reviewer=codex:small"]);
    assert!(said.contains("codex:small, which is not ready here, and runs on codex instead"), "{said}");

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

/// The hill climb: the lead starts the scoreboard and sends out attempts, the scoreboard ranks
/// them, and it stops on the target, on a plateau or on the last attempt, whichever is first.
/// A script runs sealed, which is this system's sandbox.
#[cfg(target_os = "macos")]
#[test]
fn the_hill_climb_keeps_score_and_stops_by_itself() {
    let b = Bench::crew("climb", &["orchestrator"]);
    let _node = b.serve_in("open");
    for (words, attempts, why) in [("make it faster", 3, "target reached"), ("until a plateau", 4, "stalled"), ("four attempts", 4, "max_attempts reached")] {
        let before = b.events("main", &["climbed"]).len();
        let name = format!("climb{before}");
        b.ok(&["team", "add", &b.copy_of("hillclimb", &name, |_| ()), words]);
        until(why, || b.events("main", &["climbed"]).len() > before);
        let end: Value = serde_json::from_str(&text(&b.events("main", &["climbed"])[before])).unwrap();
        assert_eq!(b.events(&format!("{name}.climb"), &["attempt"]).len(), attempts);
        assert!(end["stop"].as_str().unwrap().starts_with(why), "{end}");
    }
}

/// A verdict that does not hold sends the builder round again, and the second change is judged.
#[test]
fn a_verdict_that_does_not_hold_brings_a_second_round() {
    let b = Bench::crew("rounds", &["codex"]);
    let _node = b.serve();
    b.ok(&["team", "add", "reviewer", "one with a defect"]);
    until("it is settled", || !b.events("main", &["settled"]).is_empty());
    let (ready, verdict) = (b.events("reviewer.desk", &["ready"]), b.events("reviewer.desk", &["verdict"]));
    assert_eq!(verdict.iter().map(text).collect::<Vec<_>>(), ["does not hold", "holds"]);
    assert_eq!(ready[1].event.refs, [verdict[0].event.id.clone()]);
    assert_eq!(verdict[1].event.refs, [ready[1].event.id.clone()]);
    assert_eq!(b.events("main", &["settled"])[0].event.refs, [verdict[1].event.id.clone()]);
}

/// What a folder states of the swarm's own dials is said to be left out, and is.
#[test]
fn a_team_that_states_a_budget_is_told_the_swarms_is_kept() {
    let b = Bench::crew("dials", &["codex"]);
    let before = b.dials();
    let folder = b.copy_of("reviewer", "thrifty", |m| {
        m["budget"] = json!("1M/day");
        m["limits"] = json!({ "max_agents": 3 });
    });
    let said = b.ok(&["team", "add", &folder]);
    assert!(said.contains("left out, since the swarm's own are kept: budget, limits"), "{said}");
    assert_eq!(before, b.dials());
    assert!(!b.ok(&["team", "add", "reviewer"]).contains("left out"));
}

/// The config that `docs/teams.md` shows is a team as it stands.
#[test]
fn the_example_of_the_docs_is_a_team() {
    let b = Bench::crew("docs", &["codex"]);
    let page = include_str!("../../docs/teams.md");
    let shown = page.split("```json\n").nth(1).unwrap().split("```").next().unwrap();
    b.ok(&["team", "add", &b.folder("letters", &serde_json::from_str(shown).unwrap(), &[("writer.md", "You write."), ("editor.md", "You edit.")])]);
    assert_eq!(b.team("letters")["roles"][1]["waiting_for"], "a post tagged draft in letters.desk");
}

/// What a role waits for is in words, and a role that came back is not said to wait twice.
#[test]
fn what_a_role_waits_for_reads_as_words() {
    let b = Bench::crew("words-waits", &["codex"]);
    b.ok(&["team", "add", "reviewer"]);
    let waits = |b: &Bench| b.team("reviewer")["roles"][1]["waiting_for"].as_str().unwrap().to_string();
    assert_eq!(waits(&b), "a post tagged ready in reviewer.desk");
    b.ok(&["team", "stop", "reviewer"]);
    b.ok(&["team", "add", "reviewer"]);
    assert_eq!(waits(&b), "a post tagged ready in reviewer.desk");
}

/// A model its harness does not take is as good as a body that is not ready: the role runs on
/// another and says so, and when no body is left the message says what to do.
#[test]
fn a_model_the_harness_refuses_falls_back_with_the_same_notice() {
    let b = Bench::crew("refused", &[]);
    let harness = |b: &Bench, name: &str, script: &str| {
        let k = b.k();
        let mut all = body::bodies(&k.store).unwrap();
        all.insert(name.into(), Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").into(), script.into()], ..Spec::default() });
        body::set_bodies(&k.store, &all).unwrap();
    };
    harness(&b, "codex", "worker");
    // `small` is one of the two models the stand-in offers
    let said = b.ok(&["team", "add", "reviewer", "--with", "reviewer=codex:small"]);
    assert!(!said.contains("instead"), "{said}");
    assert_eq!(b.team("reviewer")["roles"][1]["model"], "small");

    let said = b.ok(&["team", "add", &b.copied("second"), "--with", "reviewer=codex:no-such-model"]);
    assert!(said.contains("reviewer was asked to run on codex:no-such-model, which is not ready here, and runs on codex instead"), "{said}");
    let told: Value = serde_json::from_str(&text(&b.events("main", &["team", "fallback"])[0])).unwrap();
    assert_eq!((told["asked_model"].as_str(), told["used_model"].as_str()), (Some("codex:no-such-model"), Some("codex")));

    // a harness that opens no session at all is no place to fall back to either
    harness(&b, "codex", "unsigned");
    let said = b.ok(&["team", "add", &b.copied("third"), "--with", "reviewer=codex:small"]);
    assert!(said.contains("runs on claude instead"), "{said}");
    let k = b.k();
    let codex = body::bodies(&k.store).unwrap().remove("codex").unwrap();
    body::set_bodies(&k.store, &BTreeMap::from([("codex".to_string(), codex)])).unwrap();
    let records = b.records();
    let (ok, said) = b.run(&["team", "add", &b.copied("fourth"), "--with", "reviewer=codex:small"]);
    assert!(!ok && said.contains("no harness is ready") && said.contains("codex is installed"), "{said}");
    assert_eq!(records, b.records());
}

/// A team whose script needs Python says so where there is none, before a swarm is made or a
/// harness is opened, with the command that names it.
#[test]
fn a_team_that_needs_python_asks_for_it_before_anything_is_made() {
    let b = Bench::new("no-python", &["claude"]);
    std::fs::remove_file(b.base.join("bin/python3")).unwrap();
    write(&b.base.join("bin/python3"), "#!/bin/sh\nexit 1\n");
    std::fs::set_permissions(b.base.join("bin/python3"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let quality = b.copy_of("quality", "quality", |_| ());
    let (ok, said) = b.run(&["up", "--as", "ada", "--team", &quality]);
    assert!(!ok && said.contains("ekip interpreter python") && said.contains("ekip up --make"), "{said}");
    assert!(!said.contains("checking") && !b.dir.join(".ekip").exists() && b.state.read_dir().unwrap().next().is_none(), "{said}");

    b.ok(&["up", "--make", "--as", "ada", "--no-tidy"]);
    let (ok, said) = b.run(&["team", "add", &quality]);
    assert!(!ok && said.contains("ekip interpreter python") && !said.contains("checking"), "{said}");
}

/// A team's script runs on a schedule in the project's folder, posts in the team's own space, and
/// is gone with the team. It runs on an interpreter this node has, and is a file of the folder.
#[test]
fn a_team_watches_a_command_and_stop_takes_it_out() {
    let b = Bench::crew("command", &[]);
    let script = "import pathlib, sys\nprint(pathlib.Path('src/lib.rs').read_text().strip(), len(sys.argv[1]))\n";
    let watching = |interpreter: &str, file: &str, space: &str| {
        json!({
            "spaces": [{ "name": "yard" }],
            "items": [{ "space": "yard", "file": "look.py" }],
            "watches": [{ "script": { "item_file": file, "interpreter": interpreter }, "every_ms": 1000, "space": space }],
            "agents": [{ "name": "worker", "body": "claude", "seed_json": { "do": "helper", "space": "{space_id:yard}" }, "wakes_on": { "space": "yard", "tags": ["cmd"] }, "read": ["yard"], "write": ["yard"] }]
        })
    };
    let records = b.records();
    for (manifest, why) in [(watching("perl", "look.py", "yard"), "ekip interpreter perl"), (watching("python", "/bin/ls", "yard"), "not in `items`"), (watching("python", "look.py", "work"), "a space of its own")] {
        let (ok, said) = b.run(&["team", "add", &b.folder("look", &manifest, &[("look.py", script)])]);
        assert!(!ok && said.contains(why), "{said}");
    }
    assert_eq!(records, b.records());
    let watches = || kernel::watch::cmd_watches(&b.k().store.state).unwrap();
    assert!(watches().is_empty());

    let _node = b.serve();
    let folder = b.folder("look", &watching("python", "look.py", "yard"), &[("look.py", script)]);
    b.ok(&["team", "add", &folder]);
    // the folder may go: the node keeps the script
    std::fs::remove_dir_all(&folder).unwrap();
    until("the script is heard, and wakes who waits for it", || b.wakes("look.worker") == 1);
    write(&b.dir.join("src/lib.rs"), "// changed\n");
    until("what it prints changed", || b.events("look.yard", &["cmd"]).len() == 2);
    let last: Value = serde_json::from_str(&text(&b.events("look.yard", &["cmd"])[1])).unwrap();
    assert_eq!(last["output"], "// changed 64\n");
    b.ok(&["team", "stop", "look"]);
    assert!(watches().is_empty());
    write(&b.dir.join("src/lib.rs"), "// after the stop\n");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(b.events("look.yard", &["cmd"]).len(), 2);

    b.ok(&["team", "add", &b.folder("look", &watching("python", "look.py", "yard"), &[("look.py", script)])]);
    until("it is back", || b.events("look.yard", &["cmd"]).len() == 3);
    assert_eq!(watches().len(), 1);
}

/// The quality team: its own lead, woken by its pulse; and a defect that was found by one and
/// reproduced by another stays to be fixed when a third says all holds.
#[test]
fn the_quality_team_keeps_a_confirmed_defect_and_leaves_the_orchestrator_alone() {
    let b = Bench::crew("quality", &["orchestrator"]);
    b.git(&["init", "-q", "-b", "main"]);
    b.git(&["add", "src"]);
    b.git(&["commit", "-qm", "base"]);
    let base = b.git(&["rev-parse", "HEAD"]);
    b.git(&["checkout", "-qb", "qf/red"]);
    write(&b.dir.join("red.sh"), "exit 1\n");
    b.git(&["add", "red.sh"]);
    b.git(&["commit", "-qm", "red"]);
    let red = b.git(&["rev-parse", "HEAD"]);
    b.git(&["checkout", "-q", "main"]);
    let before = b.dials();
    let _node = b.serve();
    let folder = b.copy_of("quality", "quality", |m| m["watches"][0]["every_ms"] = json!(1000));
    b.ok(&["team", "add", &folder, &json!({ "base": base, "red": red }).to_string()]);

    let pulses = || b.events("quality.grid", &["cmd"]).iter().map(|f| serde_json::from_str::<Value>(serde_json::from_str::<Value>(&text(f)).unwrap()["output"].as_str().unwrap()).unwrap()).collect::<Vec<_>>();
    until("a third looked again and the pulse saw it", || {
        let looked = b.events("quality.grid", &["cell"]);
        looked.len() == 2 && pulses().last().is_some_and(|p| p["unreadable"][0] == json!(looked[0].event.id))
    });
    let next = |p: &Value| p["next"][0]["why"].as_str().unwrap_or("survey").to_string();
    let mut seen: Vec<String> = pulses().iter().map(next).collect();
    seen.dedup();
    assert_eq!(seen, ["survey", "empty", "review", "fix"]);
    let last = pulses().pop().unwrap();
    assert_eq!((last["next"][0]["commit"].as_str(), last["next"][0]["event"].as_str()), (Some(red.as_str()), Some(b.events("quality.changes", &["change"])[0].event.id.as_str())));
    let k = b.k();
    let lead = k.store.load_agent_key("quality.lead").unwrap().id();
    assert_eq!(b.events("quality.desk", &["mission"])[0].event.by, lead);
    let index = rusqlite::Connection::open(k.store.index_path()).unwrap();
    let early: i64 = index.query_row("SELECT (SELECT MIN(w.seq) FROM wakes w JOIN agents a ON a.id = w.agent WHERE a.key = ?1) - (SELECT seq FROM events WHERE id = ?2)", [&lead, &b.events("quality.grid", &["cmd"])[0].event.id], |r| r.get(0)).unwrap();
    assert!(early > 0, "the lead woke before its pulse");
    assert_eq!(before, b.dials(), "the swarm's orchestrator and its dials are as they were");

    // stopped and added again, what was confirmed is still there to be fixed
    b.ok(&["team", "stop", "quality"]);
    assert!(kernel::watch::cmd_watches(&k.store.state).unwrap().is_empty());
    b.ok(&["team", "add", &folder, &json!({ "base": base, "red": red }).to_string()]);
    until("its lead looked at what was left", || b.wakes("quality.lead") > 0);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(next(&pulses().pop().unwrap()), "fix");
}

/// All four of the build team are told in the same words which commit is judged, each of them once,
/// and the reviewer that its verdict names that one.
#[test]
fn the_build_team_is_told_once_which_commit_is_judged() {
    let rule = "The commit to judge is the implementer's: the full commit on the first line of the `change` post. The verifier's checks go on top of it, in a commit of their own on the verifier's branch, and are not part of it.";
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teams/build");
    let page = |role: &str| std::fs::read_to_string(dir.join(role).with_extension("md")).unwrap();
    for role in ["coordinator", "implementer", "verifier", "reviewer"] {
        assert_eq!((page(role).matches(rule).count(), page(role).matches("commit to judge is").count()), (1, 1), "{role}");
    }
    assert!(page("reviewer").contains("The second is the commit to judge, in full"));
}

/// The build team: four roles on four bodies; a request goes to the coordinator, the implementer,
/// the verifier and the reviewer in that order, and the verdict names the implementer's commit.
#[test]
fn the_build_team_passes_a_request_through_its_four_roles() {
    let b = Bench::crew("build", &["orchestrator", "agy", "codex"]);
    let _node = b.serve();
    let (commit, with_checks) = ("4".repeat(40), "5".repeat(40));
    let said = b.ok(&["team", "add", "build", &json!({ "goal": "a flag", "commit": commit, "with_checks": with_checks }).to_string()]);
    assert!(!said.contains("instead"), "{said}");
    until("the verdict is with the person", || !b.events("main", &["built"]).is_empty());
    let roles = b.team("build")["roles"].as_array().unwrap().clone();
    assert_eq!(roles.iter().map(|r| r["body"].as_str().unwrap()).collect::<Vec<_>>(), ["orchestrator", "claude", "agy", "codex"]);
    let k = b.k();
    let mut log = Vec::new();
    for (tag, role) in [("brief", "coordinator"), ("change", "implementer"), ("checked", "verifier"), ("verdict", "reviewer")] {
        let posts = b.events("build.desk", &[tag]);
        assert_eq!((posts.len(), &posts[0].event.by), (1, &k.store.load_agent_key(&format!("build.{role}")).unwrap().id()), "{tag}");
        log.push(posts[0].clone());
    }
    let all: Vec<String> = b.events("build.desk", &[]).into_iter().map(|f| f.event.id).collect();
    let at: Vec<usize> = log.iter().map(|f| all.iter().position(|id| *id == f.event.id).unwrap()).collect();
    assert!(at.is_sorted(), "{at:?}");
    let check = b.events("build.desk", &["check"]);
    assert_eq!(check[0].event.by, log[2].event.by, "the verifier adds the check");
    assert!(text(&log[2]).contains(&with_checks), "the verifier has a commit of its own");
    assert_eq!(text(&log[3]), format!("pass\n{commit}"), "the verdict is on the implementer's");
    assert!(log[3].event.refs.contains(&log[1].event.id));

    // with one harness ready, the four share it, and it says which role shares with which
    let few = Bench::crew("build-few", &["orchestrator"]);
    let said = few.ok(&["team", "add", "build"]);
    assert!(said.contains("verifier was asked to run on agy") && said.contains("the implementer's own model: not an independent review") && said.contains("the same as implementer"), "{said}");
}

/// Only `wakes_on` makes an agent wait for its first session. One that was given a subscription in
/// any other way runs at once, as it always did.
#[test]
fn only_an_agent_that_asks_for_it_waits_for_its_first_session() {
    let b = Bench::made("first-wake", &["claude"], "idle");
    let agent = |name: &str, on: Value| json!({ "name": name, "body": "claude", "seed_json": { "a": 1 }, "read": ["yard"], "write": ["yard"], "wakes_on": on });
    let folder = b.folder("both", &json!({ "spaces": [{ "name": "yard" }], "agents": [agent("eager", Value::Null), agent("patient", json!({ "space": "yard", "tags": ["go"] }))] }), &[]);
    b.ok(&["up", "--make", "--as", "ada", "--starter", &folder]);
    b.ok(&["spawn", "--name", "scout", "--body", "claude", "--seed", "look", "--grant", "read:yard", "--as", "ada"]);
    for name in ["eager", "scout"] {
        b.ok(&["subscribe", "--in", "yard", "--tag", "go", "--repeat", "--as", name]);
    }
    let _node = b.serve();
    until("the two that did not ask ran", || b.wakes("eager") == 1 && b.wakes("scout") == 1);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(b.wakes("patient"), 0);
    b.say("yard", "now", "go");
    until("all three are woken by the post", || (b.wakes("eager"), b.wakes("scout"), b.wakes("patient")) == (2, 2, 1));
}

/// A folder of which one part cannot be is refused whole, by `team add` and by `up --starter`, on
/// a new swarm and on one that is there: no watch, key, script or record of it stays, and what
/// was watched before still is.
#[test]
fn a_refused_folder_leaves_no_watch_behind() {
    let b = Bench::new("refused-whole", &["claude"]);
    for i in 0..=10_000 {
        write(&b.dir.join(format!("big/f{i}")), "");
    }
    let manifest = |second: Value| {
        json!({
            "spaces": [{ "name": "yard" }],
            "items": [{ "space": "yard", "file": "look.py" }],
            "watches": [{ "folder": "src", "space": "yard" }, second],
            "agents": [{ "name": "worker", "body": "claude", "seed_json": {}, "read": ["yard"] }]
        })
    };
    let files = [("look.py", "print(1)")];
    let big = b.folder("big", &manifest(json!({ "folder": "big", "space": "yard" })), &files);
    let refused = |args: &[&str], why: &str| {
        let (ok, said) = b.run(args);
        assert!(!ok && said.contains(why), "{args:?}: {said}");
    };
    refused(&["up", "--make", "--as", "ada", "--starter", &big], "more than 10000 files");
    assert!(!b.dir.join(".ekip").exists(), "a swarm was made for a folder that cannot be applied");

    b.ok(&["up", "--make", "--as", "ada", "--no-tidy"]);
    b.ok(&["watch", "src", "--in", "main", "--as", "ada"]);
    let state = b.k().store.state.clone();
    let there = || {
        let mut keys = b.k().store.agent_keys().unwrap();
        keys.sort();
        let scripts = std::fs::read_dir(state.join("watch-scripts")).map_or(0, |all| all.flat_map(|d| std::fs::read_dir(d.unwrap().path()).unwrap()).count());
        (b.records(), keys, kernel::watch::watches(&state).unwrap(), kernel::watch::cmd_watches(&state).unwrap(), scripts)
    };
    let before = there();
    refused(&["team", "add", &big], "more than 10000 files");
    refused(&["up", "--make", "--as", "ada", "--starter", &big], "more than 10000 files");
    assert_eq!(before, there());

    // and one that fails only once the first watch and the script are written
    let late = b.folder("late", &manifest(json!({ "script": { "item_file": "look.py", "interpreter": "python" }, "space": "yard" })), &files);
    write(&state.join("cmd_watches.json"), "not a list");
    let before = (b.records(), kernel::watch::watches(&state).unwrap(), b.k().store.agent_keys().unwrap().len());
    let (ok, _) = b.run(&["team", "add", &late]);
    assert!(!ok);
    assert_eq!(before, (b.records(), kernel::watch::watches(&state).unwrap(), b.k().store.agent_keys().unwrap().len()));
    assert_eq!(std::fs::read_to_string(state.join("cmd_watches.json")).unwrap(), "not a list");
    std::fs::remove_file(state.join("cmd_watches.json")).unwrap();
    b.ok(&["team", "add", &late]);
    assert_eq!((kernel::watch::watches(&state).unwrap().len(), kernel::watch::cmd_watches(&state).unwrap().len()), (2, 1));
}

/// What makes an agent a role of a team is that a person's `team add` made it: an agent whose name
/// has a dot, a watch a person put into a team's space, and a post in which an agent says that
/// another is a team are none of a team's.
#[test]
fn only_what_an_addition_made_belongs_to_a_team() {
    let b = Bench::crew("belongs", &[]);
    let agent = |name: &str| json!({ "name": name, "label": "bot", "body": "claude", "seed_json": {}, "read": ["main"], "write": ["main"] });
    b.ok(&["up", "--make", "--as", "ada", "--starter", &b.folder("plain", &json!({ "agents": [agent("legacy.bot"), agent("busy.other")] }), &[])]);
    let live = |name: &str| {
        let k = b.k();
        k.agent_of(&k.store.load_agent_key(name).unwrap().id()).unwrap()
    };
    assert!(b.teams().is_empty());
    let (ok, said) = b.run(&["team", "stop", "legacy", "--as", "ada"]);
    assert!(!ok && said.contains("no team \"legacy\""), "{said}");
    // an agent does not make a team of another by saying so
    let bot = live("legacy.bot").unwrap();
    {
        let k = b.k();
        let main = k.space_id("main").unwrap();
        let tags = ["team", "added", "team:legacy"].map(String::from);
        k.session(k.store.load_agent_key("busy.other").unwrap()).emit(&main, "mine", &[], &tags, None, None).unwrap();
    }
    assert!(b.teams().is_empty());

    let folder = |name: &str| b.folder(name, &json!({ "spaces": [{ "name": "yard" }], "watches": [{ "folder": "src", "space": "yard" }], "agents": [agent("worker")] }), &[]);
    b.ok(&["team", "add", &folder("busy")]);
    assert_eq!(b.team("busy")["roles"].as_array().unwrap().len(), 1);
    // a person's own watch into the team's space stays when the team goes
    std::fs::create_dir_all(b.dir.join("more")).unwrap();
    b.ok(&["watch", "more", "--in", "busy.yard", "--as", "ada"]);
    b.ok(&["team", "stop", "busy"]);
    let left: Vec<PathBuf> = kernel::watch::watches(&b.k().store.state).unwrap().into_iter().map(|w| w.folder).collect();
    assert_eq!(left, [std::fs::canonicalize(b.dir.join("more")).unwrap()]);
    assert_eq!((live("legacy.bot"), live("busy.worker")), (Some(bot), None));
    assert!(live("busy.other").is_some());

    // and a team cannot take over an agent that is there
    let records = b.records();
    let taken = b.folder("legacy", &json!({ "agents": [agent("bot")] }), &[]);
    let (ok, said) = b.run(&["team", "add", &taken]);
    assert!(!ok && said.contains("another name"), "{said}");
    assert_eq!(records, b.records());
}

impl Bench {
    fn harness(&self, name: &str, script: &str) {
        let k = self.k();
        let mut all = body::bodies(&k.store).unwrap();
        all.insert(name.into(), Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").into(), script.into()], ..Spec::default() });
        body::set_bodies(&k.store, &all).unwrap();
    }
}

/// A harness that is installed and signed out is not ready, whether or not a model is named: the
/// role runs on another, and with no other the message says to sign in and nothing is added.
#[test]
fn a_signed_out_harness_is_as_good_as_one_that_is_not_there() {
    let b = Bench::crew("signed-out", &[]);
    b.harness("codex", "unsigned");
    let said = b.ok(&["team", "add", "reviewer"]);
    assert!(said.contains("reviewer was asked to run on codex, which is not ready here, and runs on claude instead"), "{said}");
    let told: Value = serde_json::from_str(&text(&b.events("main", &["team", "fallback"])[0])).unwrap();
    assert_eq!((told["role"].as_str(), told["asked_model"].as_str(), told["used_model"].as_str()), (Some("reviewer"), Some("codex"), Some("claude")));
    for name in ["claude", "orchestrator"] {
        b.harness(name, "unsigned");
    }
    let records = b.records();
    let (ok, said) = b.run(&["team", "add", &b.copied("second")]);
    assert!(!ok && said.contains("no harness is ready") && said.contains("sign in to claude"), "{said}");
    assert_eq!(records, b.records());
}

/// A role whose last session failed is shown as failed, with why, and not as one that waits.
#[test]
fn a_role_whose_session_failed_is_shown_as_failed() {
    let b = Bench::crew("failed", &[]);
    let k = b.k();
    let mut all = body::bodies(&k.store).unwrap();
    all.insert("codex".into(), Spec::command(vec!["/usr/bin/false".into()], BTreeMap::new()));
    body::set_bodies(&k.store, &all).unwrap();
    drop(k);
    let _node = b.serve();
    b.ok(&["team", "add", "reviewer"]);
    until("the reviewer failed", || b.team("reviewer")["roles"][1]["state"] == "failed");
    let why = b.team("reviewer")["roles"][1]["why"].as_str().unwrap().to_string();
    assert!(why.contains("broke off with an error"), "{why}");
    let said = b.ok(&["teams"]);
    assert!(said.contains(&format!("failed: {why}. It said: \"")) && said.contains("a post tagged ready"), "{said}");
}

/// A harness takes a model at the addition and refuses it once work starts: the role is shown as
/// failed with what the harness said, also when the terminal where ekip ran is closed.
#[test]
fn a_model_refused_after_the_addition_is_said_after_the_terminal_is_closed() {
    let b = Bench::made("late-refusal", &["claude"], "idle");
    let k = b.k();
    let mut all = body::bodies(&k.store).unwrap();
    all.insert("claude".into(), Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").into(), "refuses-model".into(), "sonnet".into()], model: Some("sonnet".into()), habitat: Some(body::Profile::Open), ..Spec::default() });
    body::set_bodies(&k.store, &all).unwrap();
    drop(k);
    let node = b.serve();
    let said = b.ok(&["team", "add", "reviewer"]);
    assert!(said.contains("builder      claude (sonnet)"), "the addition finds nothing wrong: {said}");
    until("the builder failed", || b.team("reviewer")["roles"][0]["state"] == "failed");
    drop(node);
    let t = b.team("reviewer");
    assert!(t["roles"][0]["said"].as_str().unwrap().contains("The model 'sonnet' is not available on your plan"), "{t}");
    let said = b.ok(&["teams"]);
    assert!(said.contains("failed: its last session ended before it did anything. It said: \"session/prompt") && said.contains("not available on your plan"), "{said}");
}

/// A harness's own words are kept and shown without a credential in them: one it was handed,
/// wherever the words are shortened, and one it signed in with by itself.
#[test]
fn a_credential_in_a_harness_s_words_is_neither_kept_nor_shown() {
    const HANDED: &str = "EXAMPLE-CREDENTIAL";
    let b = Bench::made("no-credential", &["claude"], "idle");
    let k = b.k();
    k.store.save_secret("sample", HANDED.as_bytes()).unwrap();
    let mut all = body::bodies(&k.store).unwrap();
    // "exit status: 1: " stands before the words, and 1,000 bytes are kept
    let xs = |n: usize| "x".repeat(n);
    let words = [
        ("across", format!("echo {} $SAMPLE >&2", xs(970))),
        ("one-past", format!("echo {} $SAMPLE >&2", xs(1_001 - 16 - 1 - HANDED.len()))),
        ("dropped", format!("echo $SAMPLE {} >&2; echo the reason >&2", xs(2_048 - 12 - 8))),
        ("its-own", "echo 'refused with Authorization: Bearer abc123def456, key sk-ant-short99 and TOKEN=hunter2' >&2".to_string()),
        // whatever its length and its signs: one handed over, and three that are named
        ("short", "echo \"it was given $TINY\" 'password=correcthorse Bearer abcdefghijkl password=p@ssword!' >&2".to_string()),
        // one letter was handed over, and it stands in both names
        ("letter", "echo 'password=rosebud Bearer violet password=bAsIc retrying' >&2".to_string()),
        // a password that is a scheme's name, alone on its line, and the same as a header
        ("scheme", "echo 'password=bAsIc retrying\nAuthorization: Basic crimson\nthe reason\ntoken: \"BEARER mauve\"' >&2".to_string()),
        // kept as JSON, and printed without its quotes and its names
        ("root-text", "echo \"received $TINY\" | tr -d '\"' >&2".to_string()),
        ("long-number", "echo \"received $TINY\" | tr -cd '0-9' >&2".to_string()),
        // the name of what is kept was in the part that was not, and no line starts after it
        ("one-line", format!("echo 'password: {}after-the-name' >&2", " ".repeat(2_048))),
    ];
    k.store.save_secret("tiny", b"tiny777").unwrap();
    k.store.save_secret("letter", b"a").unwrap();
    k.store.save_secret("root-text", b"\"Q7z\"").unwrap();
    k.store.save_secret("long-number", br#"{"id":12345678901234567890123}"#).unwrap();
    for (name, says) in &words {
        let spec = Spec { secret_env: BTreeMap::from([("SAMPLE".to_string(), "sample".to_string()), ("TINY".to_string(), if ["letter", "root-text", "long-number"].contains(name) { *name } else { "tiny" }.to_string())]), ..Spec::command(vec!["/bin/sh".into(), "-c".into(), format!("{says}; exit 1")], BTreeMap::new()) };
        all.insert(name.to_string(), spec);
    }
    body::set_bodies(&k.store, &all).unwrap();
    drop(k);
    let agents: Vec<Value> = words.iter().map(|(name, _)| json!({ "name": name, "body": name, "seed": "page.md", "read": ["yard"], "write": ["yard"] })).collect();
    let folder = b.folder("leaky", &json!({ "spaces": [{ "name": "yard" }], "agents": agents }), &[("page.md", "Do it.")]);
    let _node = b.serve();
    b.ok(&["team", "add", &folder]);
    until("each has failed", || b.team("leaky")["roles"].as_array().unwrap().iter().all(|r| r["state"] == "failed"));
    let k = b.k();
    let traces: Vec<String> = k.sessions().unwrap().iter().filter_map(|s| s.trace.clone()).map(|hash| k.trace(&hash).unwrap().unwrap().to_string()).collect();
    assert_eq!(traces.iter().filter(|t| t.contains("\"detail\"")).count(), words.len(), "{traces:?}");
    let screen = std::fs::read_to_string(b.base.join("serve.txt")).unwrap();
    for (place, said) in [("the traces", traces.join("\n")), ("the JSON", b.team("leaky").to_string()), ("the list", b.ok(&["teams"])), ("the screen", screen)] {
        // no piece of it either
        for piece in ["EXAM", "DENTIAL", "abc123", "sk-ant", "hunter2", "tiny777", "correcthorse", "abcdefghijkl", "p@ss", "rosebud", "violet", "bAsIc", "BEARER", "mauve", "crimson", "Q7z", "12345678901234567890123", "after-the-name"] {
            assert!(!said.contains(piece), "{place} says {piece}: {said}");
        }
    }
    let said = |role: &str| b.team("leaky")["roles"].as_array().unwrap().iter().find(|r| r["role"] == role).unwrap()["said"].as_str().unwrap().to_string();
    assert!(said("short").contains("it was given [a credential") && said("one-line").contains("one long line, left out"), "{} {}", said("short"), said("one-line"));
    assert!(said("root-text").contains("received [a credential") && said("long-number").contains("[a credential"), "{} {}", said("root-text"), said("long-number"));
    assert!(said("scheme").contains("Authorization: Basic [taken out") && said("scheme").contains("the reason"), "{}", said("scheme"));
    assert!(said("dropped").contains("the reason") && said("its-own").contains("refused with Authorization: Bearer [taken out"), "{} {}", said("dropped"), said("its-own"));
}

/// A node that counts the budget in other tokens than the total says which, and `ekip teams` holds
/// the budget against what the node counts, whatever it was asked to show.
#[test]
fn the_budget_is_what_the_node_counts() {
    let b = Bench::crew("other-basis", &["codex"]);
    let log = std::fs::File::create(b.base.join("serve.txt")).unwrap();
    let node = Node(b.command(&["serve", "--habitat", "plain", "--window", "0", "--jitter", "0", "--budget-basis", "output"]).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
    until("the node serves", || std::fs::read_to_string(b.base.join("serve.txt")).unwrap().contains("serving http"));
    let read = |args: &[&str]| b.run(args).1;
    let plain = read(&["budget"]);
    assert!(plain.contains("\"node_basis\":\"output\"") && plain.contains("`ekip budget --budget-basis output` shows what it counts"), "{plain}");
    assert!(!read(&["budget", "--budget-basis", "output"]).contains("shows what it counts"));
    until("a session that counts is over", || b.k().wakes().unwrap().iter().any(|w| w.closed.is_some()));
    b.ok(&["budget", "50k/day", "--as", "ada"]);
    b.ok(&["team", "add", "reviewer"]);
    until("it is held", || b.team("reviewer")["budget_spent"]["basis"] == "output");
    assert!(b.ok(&["teams"]).contains("budget is spent (100k of 50k output tokens)"));

    // the node is killed, and one from before 0.2.4 takes its place: it holds the same file, and
    // leaves in it what the other wrote. What it counts in is not known, with no session open too
    drop(node);
    assert_eq!(b.k().store.served_basis(), None, "no node runs");
    let earlier = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(b.k().store.state.join("serving")).unwrap();
    earlier.try_lock().unwrap();
    assert_eq!(std::fs::read_to_string(b.k().store.state.join("serving")).unwrap(), "output");
    let said: Value = serde_json::from_slice(&b.command(&["budget"]).output().unwrap().stdout).unwrap();
    assert!(said["node_basis"].is_null(), "{said}");
    assert!(read(&["budget"]).contains("does not say what it counts the budget in"));
    let t = b.team("reviewer");
    assert!(t["budget_spent"].is_null() && t["roles"].as_array().unwrap().iter().any(|r| r["held_by_budget"].is_null()), "{t}");
    let said = b.ok(&["teams"]);
    assert!(!said.contains("budget is spent") && !said.contains("budget, which is spent") && said.contains("holds a role back is not known"), "{said}");
    drop(earlier);
    // and a node of this build says it again
    let _node = b.serve();
    assert_eq!(b.k().store.served_basis(), Some(kernel::usage::Basis::Total));
}

/// What a role falls back to is the harness the fewest other roles of its team are on.
#[test]
fn a_role_falls_back_to_the_harness_the_fewest_others_are_on() {
    let b = Bench::crew("fewest", &["codex"]);
    // agy, the verifier's, is not here: the implementer is on claude, the reviewer on codex, and
    // the coordinator on the orchestrator's body, which is claude under another name
    let k = b.k();
    let mut all = body::bodies(&k.store).unwrap();
    for name in ["claude", "orchestrator"] {
        all.insert(name.into(), Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").into(), "worker".into()], harness: Some(body::Harness::Claude), ..Spec::default() });
    }
    body::set_bodies(&k.store, &all).unwrap();
    drop(k);
    b.ok(&["team", "add", "build"]);
    let t = b.team("build");
    let on = |role: &str| t["roles"].as_array().unwrap().iter().find(|r| r["role"] == role).unwrap()["body"].clone();
    assert_eq!((on("implementer"), on("verifier"), on("reviewer")), (json!("claude"), json!("codex"), json!("codex")));
}

/// What the person asks may be a page or more: it is posted for the lead, which is told where, and
/// neither the lead's seed nor anything of the person's words is cut or filled in.
#[test]
fn a_page_of_words_reaches_the_lead_whole() {
    let b = Bench::crew("long-words", &["orchestrator", "codex"]);
    let page = b.base.join("folders/scribe");
    write(&page.join("page.md"), &format!("You keep the notes in {{space_id:desk}}. {}\n", "Keep them well. ".repeat(200)));
    let words = format!("tidy {{project}} \"{}\" end", "every note of last week, ".repeat(400));
    let _node = b.serve();
    b.ok(&["team", "add", page.to_str().unwrap(), &words]);
    let asked = b.events("scribe.desk", &["asked"]);
    assert_eq!((asked.len(), &asked[0].event.by), (1, &b.k().session_as("ada").unwrap().id()));
    until("the lead ran", || !b.events("scribe.desk", &["told"]).is_empty());
    let k = b.k();
    let told = b.events("scribe.desk", &["told"]).remove(0).event.body;
    let kernel::Item::Blob(told) = k.session_as("ada").unwrap().fetch(told.blob().unwrap()).unwrap() else { panic!() };
    assert!(String::from_utf8(told).unwrap().ends_with(&words));
}

/// Stopped after a change was posted and before it was judged, with the node started again since:
/// added again, the team brings that change to its end, once.
#[test]
fn a_team_stopped_before_the_verdict_goes_on_to_one_verdict() {
    let b = Bench::crew("unjudged", &["codex"]);
    b.stand_in_for("codex", "idle");
    let node = b.serve();
    b.ok(&["team", "add", "reviewer"]);
    until("the reviewer looked and said nothing", || b.wakes("reviewer.reviewer") == 1 && b.team("reviewer")["roles"][1]["state"] == "waiting");
    assert_eq!((b.events("reviewer.desk", &["ready"]).len(), b.events("reviewer.desk", &["verdict"]).len()), (1, 0));
    assert!(b.ok(&["team", "stop", "reviewer"]).contains("ends within moments"));
    drop(node);
    b.stand_in_crew(&["codex"]);
    let _node = b.serve();
    b.ok(&["team", "add", "reviewer"]);
    until("it is settled", || !b.events("main", &["settled"]).is_empty());
    std::thread::sleep(Duration::from_secs(1));
    let count = |space: &str, tag: &str| b.events(space, &[tag]).len();
    assert_eq!((count("reviewer.desk", "ready"), count("reviewer.desk", "verdict"), count("main", "settled")), (1, 1, 1));
}

/// The reviewer of a team whose first session hangs, before it does what its page says or after,
/// so that a stop of the node cuts it off there.
fn hangs_once(name: &str, after: bool) -> Bench {
    let b = Bench::crew(name, &["codex"]);
    let k = b.k();
    let mut all = body::bodies(&k.store).unwrap();
    let (python, flag) = (std::fs::canonicalize(b.base.join("bin/python3")).unwrap(), b.base.join("hung"));
    let crew = format!("'{}' '{}/tests/common/crew.py'", python.display(), env!("CARGO_MANIFEST_DIR"));
    let hang = format!("if mkdir '{}' 2>/dev/null; then exec sleep 20; fi", flag.display());
    let runs = if after { format!("{crew} && {hang}") } else { format!("{hang}; exec {crew}") };
    all.insert("codex".into(), Spec::command(vec!["/bin/sh".into(), "-c".into(), runs], BTreeMap::new()));
    body::set_bodies(&k.store, &all).unwrap();
    b
}

/// The node is stopped while a role works, in order or killed, before it posts its verdict or just
/// after. `ekip up` brings the team to its one outcome, and nobody wakes anyone.
#[test]
fn a_role_cut_off_by_a_stop_goes_on_by_itself() {
    for (killed, after) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("cut-off-{killed}-{after}");
        let b = hangs_once(&what, after);
        let mut node = b.serve();
        b.ok(&["team", "add", "reviewer"]);
        until("the reviewer hangs", || b.base.join("hung").exists());
        assert_eq!(b.events("reviewer.desk", &["verdict"]).len(), usize::from(after), "{what}");
        if !killed {
            assert!(Command::new("kill").args(["-INT", &node.0.id().to_string()]).status().unwrap().success());
            until("the node stops", || node.0.try_wait().unwrap().is_some());
        }
        drop(node);
        if !killed {
            assert!(b.team("reviewer")["roles"][1]["waiting_for"].as_str().unwrap().contains("cut off"), "{}", b.team("reviewer"));
        }
        let _node = b.serve();
        until("it is settled", || !b.events("main", &["settled"]).is_empty());
        let said = || std::fs::read_to_string(b.base.join("serve.txt")).unwrap();
        until("it is said on screen", || said().contains("reviewer.reviewer was cut off when the node stopped, and is woken again"));
        until("the reviewer went on", || b.wakes("reviewer.reviewer") == 2);
        until("every session is over", || b.k().wakes().unwrap().iter().all(|w| w.closed.is_some()));
        std::thread::sleep(Duration::from_secs(1));
        let count = |space: &str, tag: &str| b.events(space, &[tag]).len();
        assert_eq!((count("reviewer.desk", "ready"), count("reviewer.desk", "verdict"), count("main", "settled")), (1, 1, 1), "{what}");
        assert_eq!(b.wakes("reviewer.reviewer"), 2, "{what}");
    }
}

/// Stopped by a person after the node cut it off, a team stays stopped; added again, it brings the
/// work to its end, once.
#[test]
fn a_cut_off_team_that_is_stopped_stays_stopped_until_it_is_added_again() {
    let b = hangs_once("cut-off-stopped", false);
    let node = b.serve();
    b.ok(&["team", "add", "reviewer"]);
    until("the reviewer hangs", || b.base.join("hung").exists());
    drop(node);
    b.ok(&["team", "stop", "reviewer"]);
    let _node = b.serve();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!((b.team("reviewer")["state"].as_str(), b.events("reviewer.desk", &["verdict"]).len()), (Some("stopped"), 0));
    b.ok(&["team", "add", "reviewer"]);
    until("it is settled", || !b.events("main", &["settled"]).is_empty());
    std::thread::sleep(Duration::from_secs(1));
    let count = |space: &str, tag: &str| b.events(space, &[tag]).len();
    assert_eq!((count("reviewer.desk", "ready"), count("reviewer.desk", "verdict"), count("main", "settled")), (1, 1, 1));
}

/// The day's budget is spent while a team works: who waits for it is said, with how to raise it, and
/// the screen quotes what each held wake was for. Raised, the team goes on by itself.
#[test]
fn a_spent_budget_is_said_where_a_person_looks() {
    let b = Bench::crew("spent", &["codex"]);
    let _node = b.serve();
    until("a session that counts is over", || b.k().wakes().unwrap().iter().any(|w| w.closed.is_some()));
    b.ok(&["budget", "50k/day", "--as", "ada"]);
    b.ok(&["team", "add", "reviewer"]);
    let k = b.k();
    let desk = k.space_id("reviewer.desk").unwrap();
    k.session_as("reviewer.builder").unwrap().emit(&desk, "The flag\n is in \u{1b}[31msrc/lib.rs", &[], &["ready".into()], None, None).unwrap();
    until("both are held", || b.team("reviewer")["roles"].as_array().unwrap().iter().all(|r| r["held_by_budget"] == true));
    let t = b.team("reviewer");
    assert!(t["roles"].as_array().unwrap().iter().all(|r| r["state"] == "waiting" && r["waiting_for"].as_str().unwrap().contains("the day's budget")), "{t}");
    assert_eq!((&t["budget_spent"]["used"], &t["budget_spent"]["per_day"]), (&json!(100_000), &json!(50_000)));
    let said = b.ok(&["teams"]);
    assert!(said.contains("waiting: the day's budget, which is spent") && said.contains("The day's token budget is spent (100k of 50k). To raise it, run `ekip budget 1M/day --as ada`. Automatic model sessions can resume when budget is available if nothing else blocks them."), "{said}");
    let screen = || std::fs::read_to_string(b.base.join("serve.txt")).unwrap();
    until("the notice quotes the post", || screen().contains("reviewer.reviewer is not started, as the day's budget is spent. What waits for it: a post by reviewer.builder in reviewer.desk: \"The flag is in src/lib.rs\""));
    until("and says what is no post", || screen().contains("reviewer.builder is not started, as the day's budget is spent. What waits for it: its first session"));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(screen().matches("reviewer.reviewer is not started").count(), 1, "said once");
    assert!(b.events("main", &[]).iter().all(|f| !text(f).contains("The flag")), "nothing is posted again");
    b.ok(&["budget", "5M/day", "--as", "ada"]);
    until("it goes on by itself", || !b.events("main", &["settled"]).is_empty());
    let t = b.team("reviewer");
    assert!(t["budget_spent"].is_null() && !b.ok(&["teams"]).contains("budget is spent"), "{t}");
}

/// `ekip budget` counts the sessions that are over and those still open apart, and says both.
#[test]
fn the_budget_shows_what_open_sessions_use_too() {
    let b = Bench::made("open-use", &["claude"], "idle");
    b.stand_in_for("orchestrator", "steered");
    let _node = b.serve();
    until("a session is open", || b.wakes("orchestrator") == 1);
    let k = b.k();
    // the node's own account of it, with a figure: a stand-in gives none
    let read = || serde_json::from_str::<Value>(&b.ok(&["budget"])).unwrap();
    let silent = read();
    assert_eq!((&silent["used_today"], &silent["open_sessions"], &silent["open_sessions_with_no_figure"]), (&json!(0), &json!(1), &json!(1)), "{silent}");
    let live = k.store.state.join("live.json");
    let mut rows: Value = serde_json::from_slice(&std::fs::read(&live).unwrap()).unwrap();
    rows[0]["budget_estimate"] = json!(1_970_000);
    std::fs::write(&live, rows.to_string()).unwrap();
    let said = read();
    assert_eq!((&said["used_today"], &said["used_by_finished_sessions"], &said["used_by_open_sessions"], &said["used_with_open_sessions"]), (&json!(0), &json!(0), &json!(1_970_000), &json!(1_970_000)), "{said}");
    assert!(said["closed_usage"].is_object() && said["basis"] == "total");
}

/// What a team used is what the sessions of its roles and of all they started used since it was
/// added, those of a finished helper too, and no other team's. What is not known is counted apart.
#[test]
fn a_team_says_what_it_used_since_it_was_added() {
    let b = Bench::crew("spend", &["codex"]);
    let run = |agent: &str, used: Option<Value>| {
        let k = b.k();
        let key = k.store.load_agent_key(agent).unwrap();
        let a = k.agent_of(&key.id()).unwrap().unwrap();
        let wake = k.open_wake(&a, &key, &[], false, &kernel::lens::Caps::default()).unwrap().wake;
        if let Some(used) = used {
            k.close_wake(&wake, kernel::agent::How::Ended, &serde_json::from_value(used).unwrap()).unwrap();
        }
    };
    let reported = |n: u64| Some(json!({ "reported_tokens": n, "reported_input": n / 2, "reported_output": n / 2, "reported_cached_read": 0 }));
    for name in ["fanout", "debate"] {
        b.ok(&["team", "add", name]);
    }
    assert!(!b.ok(&["teams"]).contains("tokens"), "nothing ran yet");
    b.ok(&["spawn", "--name", "helper", "--body", "claude", "--seed", "one piece", "--as", "fanout.lead"]);
    b.ok(&["spawn", "--name", "outsider", "--body", "claude", "--seed", "something else", "--as", "ada"]);
    run("fanout.lead", reported(1_000_000));
    run("helper", reported(400_000));
    run("outsider", reported(7_000_000));
    run("debate.for", reported(30_000));
    run("orchestrator", reported(9_000_000));
    // the helper is done, and its lead ended it
    let k = b.k();
    let helper = k.agent_of(&k.store.load_agent_key("helper").unwrap().id()).unwrap().unwrap();
    k.session_as("fanout.lead").unwrap().undo(&helper.id).unwrap();
    let t = b.team("fanout");
    assert_eq!((&t["helpers"], &t["tokens"]["reported_total"], &t["tokens"]["sessions"], &t["open_sessions"]), (&json!(0), &json!(1_400_000), &json!(2), &json!(0)), "{t}");
    assert_eq!((&t["roles"][0]["tokens"]["reported_total"], &t["roles"][0]["tokens"]["output"]), (&json!(1_400_000), &json!(700_000)));
    let said = b.ok(&["teams"]);
    assert!(said.contains("fanout: running · 1.40M tokens, since it was added\n") && said.contains("debate: running · 30k tokens, since it was added\n"), "{said}");

    // a session that reported nothing, and one that is open, are not nothing
    run("debate.against", Some(json!({})));
    run("debate.against", Some(json!({})));
    run("debate.for", None);
    let t = b.team("debate");
    assert_eq!((&t["tokens"]["reported_total"], &t["tokens"]["unreported_sessions"], &t["open_sessions"]), (&json!(30_000), &json!(2), &json!(1)), "{t}");
    let said = b.ok(&["teams"]);
    assert!(said.contains("debate: running · 30k tokens (1 session still open, 2 reported nothing), since it was added"), "{said}");
    assert!(said.contains("no tokens reported yet (2 sessions reported nothing)"), "{said}");

    // added again it is new, and counts from there
    b.ok(&["team", "stop", "fanout"]);
    assert_eq!(b.team("fanout")["tokens"]["reported_total"], 1_400_000, "stopped, it still says what it used");
    b.ok(&["team", "add", "fanout"]);
    assert_eq!(b.team("fanout")["tokens"]["sessions"], 0);
}

/// What a person reads about a team says what to do next, and what they are told to type works.
#[test]
fn what_is_said_of_a_team_can_be_acted_on() {
    let b = Bench::crew("said", &["codex"]);
    let said = b.ok(&["team", "add", "reviewer"]);
    for next in ["ekip teams ", "ekip wake reviewer.builder \"...\" --in main --as ada ", "ekip team stop reviewer "] {
        assert!(said.contains(next) && b.ok(&["team", "add", "reviewer"]).contains(next), "{next}: {said}");
    }
    assert!(b.ok(&["team", "add", "reviewer", "and this"]).contains("nothing was passed on to it"));
    b.ok(&["wake", "reviewer.builder", "look at my change", "--in", "main", "--as", "ada"]);
    assert!(b.ok(&["teams"]).contains("ekip is not running here"));
    let _node = b.serve();
    assert!(!b.ok(&["teams"]).contains("ekip is not running here"));

    let bare = Bench::new("bare", &[]);
    std::fs::remove_file(bare.base.join("bin/node")).unwrap();
    let (ok, said) = bare.run(&["up", "--make", "--as", "ada"]);
    assert!(!ok && said.contains("nothing was made") && said.contains("sign in by running `claude`") && said.contains("ekip harness install"), "{said}");
}

impl Bench {
    /// Who a role is in the log.
    fn key(&self, name: &str) -> String {
        self.k().store.load_agent_key(name).unwrap().id()
    }
    /// Nothing is written for a while, and no session is open.
    fn quiet(&self) {
        until("all is quiet", || {
            let n = self.records();
            std::thread::sleep(Duration::from_millis(1500));
            n == self.records() && self.k().wakes().unwrap().iter().all(|w| w.closed.is_some())
        });
    }
}

/// The fan-out: the lead starts three helpers, is woken once, when the last of them has reported,
/// and posts one answer that rests on every part.
#[test]
fn the_fanout_lead_wakes_once_when_all_its_helpers_are_in_and_answers_once() {
    let b = Bench::crew("fanout", &["orchestrator"]);
    let _node = b.serve();
    b.ok(&["team", "add", "fanout", "look at every folder"]);
    until("the answer", || !b.events("main", &["synthesis"]).is_empty());
    b.quiet();
    let (parts, answer) = (b.events("fanout.desk", &["part"]), b.events("main", &["synthesis"]));
    let k = b.k();
    let lead = b.key("fanout.lead");
    let helpers: Vec<_> = k.agents_ever().unwrap().into_iter().filter(|a| a.by == lead).collect();
    assert_eq!((helpers.len(), parts.len(), answer.len(), b.wakes("fanout.lead")), (3, 3, 1, 2));
    assert!(helpers.iter().all(|h| parts.iter().filter(|p| p.event.by == h.key).count() == 1), "each helper brings its own part");
    assert_eq!(answer[0].event.by, lead);
    assert!(parts.iter().all(|p| answer[0].event.refs.contains(&p.event.id)));
    let index = rusqlite::Connection::open(k.store.index_path()).unwrap();
    let after: i64 = index
        .query_row("SELECT (SELECT MAX(w.seq) FROM wakes w JOIN agents a ON a.id = w.agent WHERE a.key = ?1) - (SELECT MAX(e.seq) FROM events e JOIN tags t ON t.seq = e.seq WHERE t.tag = 'part')", [&lead], |r| r.get(0))
        .unwrap();
    assert!(after > 0, "the lead woke before the last part was in");
}

/// The mesh: three with no lead. Each question and each answer goes from the one who wrote it to
/// the one it is for, and every two of them speak to each other.
#[test]
fn the_mesh_peers_address_each_other_with_nobody_between_them() {
    let b = Bench::crew("mesh", &["codex", "agy"]);
    let _node = b.serve();
    let said = b.ok(&["team", "add", "mesh", "why is it slow?"]);
    assert!(!said.contains("instead"), "{said}");
    until("the answer", || !b.events("main", &["answer"]).is_empty());
    b.quiet();
    assert_eq!(b.events("main", &["answer"]).len(), 1);
    let roles = ["interface", "core", "tests"].map(|role| (role, b.key(&format!("mesh.{role}"))));
    let name = |key: &str| roles.iter().find(|r| r.1 == key).map(|r| r.0);
    let spoke: std::collections::BTreeSet<(&str, &str)> = b
        .events("mesh.room", &[])
        .iter()
        .filter_map(|f| Some((name(&f.event.by)?, f)))
        .flat_map(|(from, f)| f.event.tags.iter().filter_map(|t| t.strip_prefix('@')).map(move |to| (from, name(to).expect("only peers are addressed"))).collect::<Vec<_>>())
        .collect();
    let every = roles.iter().flat_map(|a| roles.iter().filter(move |b| b.0 != a.0).map(move |b| (a.0, b.0))).collect();
    assert_eq!(spoke, every, "one of them reached another only through the third");
    assert!(b.k().agents_ever().unwrap().iter().all(|a| name(&a.by).is_none()), "none of them starts others");
    for tag in ["question", "reply"] {
        assert!(b.events("mesh.room", &[tag]).iter().all(|f| f.event.tags.iter().any(|t| t.starts_with('@'))), "a {tag} for nobody");
    }
}

/// The debate: the two take turns, for three rounds at most, and what comes of it is one conclusion
/// when one gives way or one escalation when neither does. Then neither waits for anything.
#[test]
fn the_debaters_take_turns_and_stop_with_one_outcome_and_nothing_armed() {
    let b = Bench::crew("debate", &["codex"]);
    let _node = b.serve();
    for (name, question, outcome, rounds) in [("debate", "a table or a file?", "conclusion", 2), ("stubborn", "they never agree", "escalation", 3)] {
        b.ok(&["team", "add", &b.copy_of("debate", name, |_| ()), question]);
        let (sides, floor) = ([b.key(&format!("{name}.for")), b.key(&format!("{name}.against"))], format!("{name}.floor"));
        let told = |tag: &str| b.events("main", &[tag]).into_iter().filter(|f| f.event.by == sides[0]).collect::<Vec<_>>();
        until(outcome, || !told(outcome).is_empty());
        b.quiet();
        assert_eq!((told("conclusion").len() + told("escalation").len(), told(outcome).len()), (1, 1));
        let turns: Vec<Found> = b.events(&floor, &[]).into_iter().filter(|f| sides.contains(&f.event.by) && !f.event.tags.contains(&"closed".into())).collect();
        assert_eq!(turns.len(), rounds * 2);
        for (at, turn) in turns.iter().enumerate() {
            assert_eq!(turn.event.by, sides[at % 2], "they take turns");
            assert!(at == 0 || turn.event.refs == [turns[at - 1].event.id.clone()], "each answers the one before");
        }
        let k = b.k();
        assert!(sides.iter().all(|key| k.live_subs(key).unwrap().is_empty()), "one of them still waits");
        assert!(b.team(name)["roles"].as_array().unwrap().iter().all(|r| r["waiting_for"] == "a word from you"));
    }
}

/// The content factory: the editor, who is not the writer and is on another harness, sends the
/// first draft back with a change, the writer makes it, and the piece that passed is posted alone.
#[test]
fn a_draft_is_revised_after_the_editors_notes_and_the_final_piece_stands_alone() {
    let b = Bench::crew("content", &["codex"]);
    let _node = b.serve();
    b.ok(&["team", "add", "content", "the announcement of this release"]);
    until("the finished piece", || !b.events("main", &["final"]).is_empty());
    b.quiet();
    let (drafts, notes, last) = (b.events("content.desk", &["draft"]), b.events("content.desk", &["notes"]), b.events("main", &["final"]));
    assert_eq!((drafts.len(), notes.len(), last.len()), (2, 2, 1));
    let (writer, editor) = (b.key("content.writer"), b.key("content.editor"));
    assert!(drafts.iter().chain(&last).all(|f| f.event.by == writer) && notes.iter().all(|f| f.event.by == editor));
    assert_ne!(b.team("content")["roles"][0]["body"], b.team("content")["roles"][1]["body"]);
    // draft, notes, draft, notes, final: each rests on the one before
    let line = [&drafts[0], &notes[0], &drafts[1], &notes[1], &last[0]];
    assert!(line.windows(2).all(|two| two[1].event.refs == [two[0].event.id.clone()]));
    assert!(text(&notes[0]).starts_with("change") && text(&notes[1]).starts_with("pass"));
    let piece = text(&last[0]);
    assert!(text(&drafts[1]).starts_with(&piece) && !text(&drafts[0]).starts_with(&piece), "{piece}");
    assert!(!piece.contains("---") && !piece.contains("CHANGELOG"), "{piece}");
}

impl Bench {
    /// What `ekip team export` writes of a team: each file and what is in it.
    fn exported(&self, team: &str, to: &str) -> (String, BTreeMap<String, String>) {
        let folder = self.base.join("exported").join(to);
        self.ok(&["team", "export", team, folder.to_str().unwrap()]);
        (folder.display().to_string(), read_all(&folder, &folder))
    }
    /// The team's shape and the other swarm's, as the verifier's comparison (`teams/check/shape.py`)
    /// has them.
    fn shapes(&self, other: &Bench, team: &str) -> [Value; 2] {
        let state = |b: &Bench| b.k().store.state.display().to_string();
        let out = plain::command(self.base.join("bin/python3"))
            .args(["-I", "-B", concat!(env!("CARGO_MANIFEST_DIR"), "/../teams/check/shape.py")])
            .args([&self.dir, &other.dir])
            .args(["--json", "--team", team, "--state-a", &state(self), "--state-b", &state(other)])
            .output()
            .unwrap();
        let mut both: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        ["a", "b"].map(|side| both[side].take())
    }
}

fn read_all(root: &Path, dir: &Path) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
        match path.is_dir() {
            true => all.extend(read_all(root, &path)),
            false => drop(all.insert(path.strip_prefix(root).unwrap().display().to_string(), std::fs::read_to_string(&path).unwrap())),
        }
    }
    all
}

/// Every team of the index, written out and added to another swarm in another project, is the same
/// team, and its pages are the ones it came from.
#[test]
fn every_team_of_the_index_survives_an_export() {
    let (a, b) = (Bench::crew("export-from", &["codex", "agy"]), Bench::crew("export-to", &["codex", "agy"]));
    let index = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teams");
    let names: BTreeMap<String, String> = serde_json::from_str(&std::fs::read_to_string(index.join("index.json")).unwrap()).unwrap();
    for team in names.keys() {
        a.ok(&["team", "add", team]);
        let (folder, files) = a.exported(team, team);
        b.ok(&["team", "add", &folder]);
        let [here, there] = a.shapes(&b, team);
        assert_eq!(here, there, "{team}");
        assert_eq!(b.exported(team, team).1, files, "{team}");
        let from = read_all(&index.join(team), &index.join(team));
        assert_eq!(files.keys().collect::<Vec<_>>(), from.keys().collect::<Vec<_>>(), "{team}");
        for (file, text) in from.iter().filter(|(file, _)| *file != "starter.json") {
            // a bare word is not told from the placeholder that stood for it
            assert_eq!(files[file], text.replace("{main}", "main"), "{team}/{file}");
        }
        let config = |all: &BTreeMap<String, String>| serde_json::from_str::<Value>(&all["starter.json"]).unwrap();
        let mut asked = config(&from);
        asked.as_object_mut().unwrap().remove("name");
        assert_eq!(config(&files), asked, "{team}");
    }
}

/// A folder that uses everything a folder can: written out it is the same whether the team is new
/// or was used, asked for something, stopped and added again; it holds what was asked for and not
/// what stood in; and it needs nothing of the folder it came from.
#[test]
fn an_export_holds_what_was_asked_for_and_nothing_of_what_was_done() {
    let (a, b) = (Bench::crew("export-used", &[]), Bench::crew("export-fresh", &[]));
    a.stand_in("idle");
    b.stand_in("idle");
    for bench in [&a, &b] {
        std::fs::create_dir_all(bench.dir.join("docs")).unwrap();
    }
    let page = |who: &str| format!("You are {who} of {{project}}.\n\nWrite in {{space_id:yard}} and tell {{main_id}}. Read {{item_id:pages/guide.md}}.\n");
    let config = json!({
        "description": "One of everything.\nOn two lines",
        "spaces": [{ "name": "yard" }, { "name": "den", "rule": "private" }, { "name": "gate", "rule": "gated", "check": "lint" }],
        "items": [
            { "space": "yard", "file": "pages/guide.md", "tags": ["reference"] },
            { "space": "work", "file": "look.py" },
            { "space": "yard", "file": "clerk.md" }
        ],
        "watches": [
            { "folder": "docs", "space": "yard" },
            { "script": { "item_file": "look.py", "interpreter": "python" }, "every_ms": 5000, "space": "yard" }
        ],
        "agents": [
            { "name": "boss", "lead": true, "seed": "boss.md", "read": ["main", "yard", "den"], "write": ["yard"] },
            { "name": "clerk", "label": "desk-clerk", "body": "claude", "effort": "low", "writes": false, "seed": "hers.md", "wakes_on": { "space": "yard", "tags": ["a", "b"] }, "read": ["yard"], "write": ["yard"], "pass": true },
            { "name": "far", "body": "absent", "model": "large", "seed": "far.md", "read": ["yard"] },
            { "name": "free", "seed": "free.md", "read": ["yard"] },
            { "name": "count", "script": { "item_file": "look.py", "interpreter": "python" }, "seed_json": { "in": "{space_id:yard}", "n": 3, "at": "{project}/x" }, "read": ["yard"], "write": ["yard"] }
        ]
    });
    let long = "a long guide\n".repeat(1000);
    let pages: Vec<(String, String)> = [("boss.md", "the boss"), ("hers.md", "the clerk"), ("far.md", "far"), ("free.md", "free")].map(|(f, who)| (f.to_string(), page(who))).into();
    let mut files: Vec<(&str, &str)> = pages.iter().map(|(f, t)| (f.as_str(), t.as_str())).collect();
    files.extend([("pages/guide.md", long.as_str()), ("look.py", "print(1)\n"), ("clerk.md", "an item")]);
    let folder = a.folder("all", &config, &files);
    assert!(a.ok(&["team", "add", &folder, "--with", "boss=claude"]).contains("instead"));
    let (_, new) = a.exported("all", "new");

    let mut asked = config.clone();
    asked["agents"][0]["body"] = json!("claude");
    // the item has the name the clerk's page would have
    asked["agents"][1]["seed"] = json!("clerk.page.md");
    assert_eq!(serde_json::from_str::<Value>(&new["starter.json"]).unwrap(), asked);
    assert_eq!(new["boss.md"], page("the boss"));
    assert_eq!(new["clerk.page.md"], page("the clerk"));
    assert_eq!((&new["pages/guide.md"], new["clerk.md"].as_str(), new.len()), (&long, "an item", 8));

    // asked for something, run, stopped, and back with other words
    let node = a.serve();
    a.say("all.yard", "of no interest", "a");
    until("the roles ran", || a.wakes("all.boss") > 0 && a.wakes("all.free") > 0);
    drop(node);
    a.ok(&["team", "stop", "all"]);
    assert_eq!(a.exported("all", "stopped").1, new);
    a.ok(&["team", "add", &folder, "do this", "--with", "boss=claude"]);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(a.exported("all", "again").1, new);

    // sent to another project, under the team's own name
    let sent = b.base.join("folders/all");
    std::fs::create_dir_all(sent.parent().unwrap()).unwrap();
    std::fs::rename(a.base.join("exported/again"), &sent).unwrap();
    b.ok(&["team", "add", sent.to_str().unwrap()]);
    assert_eq!(b.exported("all", "back").1, new);
    // and what never was is said, with nothing written
    for (team, to, why) in [("nosuch", "x", "no team \"nosuch\""), ("all", "new", "is there already"), ("all", "Not A Name", "cannot name one")] {
        let to = a.base.join("exported").join(to);
        let (ok, said) = a.run(&["team", "export", team, to.to_str().unwrap()]);
        assert!(!ok && said.contains(why), "{said}");
    }
    assert!(!a.base.join("exported/x").exists());
}

/// A team that is one page of words is written out as a folder with that page and a config.
#[test]
fn a_page_of_words_is_exported_with_its_page() {
    let b = Bench::crew("export-words", &["orchestrator"]);
    let page = "You keep the notes in {space_id:desk} of {project}.\n\nStop when they are tidy.\n";
    write(&b.base.join("folders/scribe/page.md"), page);
    b.ok(&["team", "add", b.base.join("folders/scribe").to_str().unwrap(), "tidy the notes"]);
    let (folder, files) = b.exported("scribe", "notary");
    assert_eq!((files.len(), files["lead.md"].as_str()), (2, page));
    b.ok(&["team", "add", &folder]);
    assert_eq!(b.team("notary")["roles"][0]["role"], "lead");
    assert_eq!(b.exported("notary", "back").1, files);
}

/// A team added by a build that did not write down what an export needs is said to be one, and no
/// folder is written of it.
#[test]
fn a_team_of_an_earlier_build_is_not_exported_wrong() {
    let b = Bench::crew("export-old", &[]);
    let old = json!({ "agents": [{ "name": "old.worker", "label": "old-worker", "body": "claude", "seed_json": {}, "read": ["main"] }] });
    b.ok(&["up", "--make", "--as", "ada", "--starter", &b.folder("plain", &old, &[])]);
    {
        let k = b.k();
        let worker = k.agent_of(&k.store.load_agent_key("old.worker").unwrap().id()).unwrap().unwrap().id;
        let tags = ["team", "added", "team:old"].map(String::from);
        k.session_as("ada").unwrap().emit(&k.space_id("main").unwrap(), "The team old was added: worker.", &[worker], &tags, None, None).unwrap();
    }
    assert_eq!(b.team("old")["state"], "running");
    let to = b.base.join("exported");
    let (ok, said) = b.run(&["team", "export", "old", to.to_str().unwrap()]);
    assert!(!ok && said.contains("earlier build") && said.contains("nothing was written") && !to.exists(), "{said}");
}

/// What a person gave a team after it was added is not the folder's, on a space the team knows or on
/// another: each thing is left out, and said on one line.
#[test]
fn an_export_holds_the_permissions_the_team_was_added_with() {
    let b = Bench::crew("export-left", &["codex"]);
    b.ok(&["team", "add", "reviewer"]);
    let (_, files) = b.exported("reviewer", "before");
    b.ok(&["watch", "src", "--in", "reviewer.desk", "--as", "ada"]);
    for space in ["elsewhere", "reviewer.annex"] {
        b.ok(&["space", space, "--as", "ada"]);
    }
    let builder = ["--to", "reviewer.builder", "--as", "ada"];
    for grant in [vec!["read", "--in", "elsewhere"], vec!["write", "--in", "work"], vec!["read", "--in", "work", "--pass"], vec!["read", "--in", "reviewer.annex"], vec!["spawn"]] {
        b.ok(&[&["grant"], grant.as_slice(), &builder].concat());
    }
    let to = b.base.join("exported/after");
    let said = b.ok(&["team", "export", "reviewer", to.to_str().unwrap()]);
    // the builder leads no more than it did, and reads and writes what it did
    assert_eq!(read_all(&to, &to), files);
    let lines: Vec<&str> = said.lines().filter(|l| l.contains("left out")).collect();
    assert_eq!(lines.len(), 1, "{said}");
    for left in ["a person's watch was left out (/", "(read on elsewhere, to builder)", "(write on work, to builder)", "(read on work, to builder)", "(read on reviewer.annex, to builder)", "(spawn, to builder)", "a later space was left out (reviewer.annex)"] {
        assert!(lines[0].contains(left), "{left}: {said}");
    }
}

/// A model is asked for also when nobody named one: the entry's own, of the body a role is meant
/// for and of the one it would fall back to.
#[test]
fn a_model_that_an_entry_names_itself_is_asked_for_too() {
    let b = Bench::crew("own-model", &[]);
    let on = |name: &str, model: &str| {
        let k = b.k();
        let mut all = body::bodies(&k.store).unwrap();
        all.insert(name.into(), Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").into(), "worker".into()], model: Some(model.into()), ..Spec::default() });
        body::set_bodies(&k.store, &all).unwrap();
    };
    on("claude", "gone");
    on("codex", "small");
    on("agy", "gone");
    let said = b.ok(&["team", "add", "reviewer", "--with", "reviewer=agy"]);
    assert!(said.contains("builder was asked to run on claude, which is not ready here, and runs on codex (small) instead"), "{said}");
    assert!(b.team("reviewer")["roles"].as_array().unwrap().iter().all(|r| r["body"] == "codex"), "{said}");
    on("codex", "gone");
    on("orchestrator", "gone");
    let records = b.records();
    let (ok, said) = b.run(&["team", "add", &b.copied("second")]);
    assert!(!ok && said.contains("no harness is ready") && said.contains("codex (gone) is installed, and is signed out or does not take that model"), "{said}");
    assert_eq!(records, b.records());
}

/// A person's own post with the tags of an addition makes no team, and takes nothing from one.
#[test]
fn a_persons_post_with_the_same_tags_is_no_addition() {
    let b = Bench::crew("stray", &["codex"]);
    b.ok(&["team", "add", "reviewer"]);
    let was = b.team("reviewer");
    let post = |team: &str, refs: &[String]| {
        let k = b.k();
        let tags = ["team".to_string(), "added".into(), format!("team:{team}")];
        k.session_as("ada").unwrap().emit(&k.space_id("main").unwrap(), "a note", refs, &tags, None, None).unwrap();
    };
    let builder = b.k().agent_of(&b.key("reviewer.builder")).unwrap().unwrap().id;
    post("alias", std::slice::from_ref(&builder));
    post("reviewer", &[]);
    post("reviewer", &[builder]);
    assert_eq!(b.teams(), [was]);
    let (ok, said) = b.run(&["team", "stop", "alias"]);
    assert!(!ok && said.contains("no team \"alias\""), "{said}");
    b.ok(&["team", "stop", "reviewer"]);
    assert!(b.team("reviewer")["roles"].as_array().unwrap().iter().all(|r| r["state"] == "stopped"));
}

/// A person's post that has the tags of an addition and points at an ordinary agent, whose label
/// happens to begin as the team's do, takes neither the team's place nor a watch, and stopping the
/// team ends the team and nothing else.
#[test]
fn an_ordinary_agent_and_watch_stay_out_of_team_stop() {
    let b = Bench::crew("ordinary", &["codex"]);
    let bot = json!({ "name": "legacy.bot", "label": "reviewer-helper", "body": "claude", "seed_json": {}, "read": ["yard"] });
    b.ok(&["up", "--make", "--as", "ada", "--starter", &b.folder("plain", &json!({ "spaces": [{ "name": "yard" }], "agents": [bot] }), &[])]);
    b.ok(&["team", "add", "reviewer"]);
    b.ok(&["watch", "src", "--in", "yard", "--as", "ada"]);
    let (was, watches) = (b.team("reviewer"), || kernel::watch::watches(&b.k().store.state).unwrap());
    let agent = |name: &str| b.k().agent_of(&b.key(name)).unwrap();
    let post = |refs: &[&str]| {
        let watch = format!("watch:{}", watches()[0].key);
        let mut args = vec!["emit", "--in", "main", "--as", "ada", "--tag", "team", "--tag", "added", "--tag", "team:reviewer", "--tag", &watch, "--body", "note"];
        refs.iter().for_each(|id| args.extend(["--ref", id]));
        b.ok(&args).trim().to_string()
    };
    post(&[&agent("legacy.bot").unwrap().id]);
    assert_eq!(b.teams(), std::slice::from_ref(&was));

    // an agent a person made by hand, and named and labelled as a role of the team, is what a person's
    // post says it is, watches apart; taking the post back gives the team back
    b.ok(&["spawn", "--name", "reviewer.ghost", "--label", "reviewer-ghost", "--as", "ada", "--body", "claude", "--grant", "read:main", "--seed", "x"]);
    assert_eq!(b.teams(), std::slice::from_ref(&was));
    let claim = post(&[&agent("reviewer.ghost").unwrap().id]);
    b.ok(&["team", "stop", "reviewer"]);
    assert!(agent("reviewer.ghost").is_none() && agent("reviewer.builder").is_some() && agent("legacy.bot").is_some());
    assert_eq!(watches().len(), 1);
    b.ok(&["undo", &claim, "--as", "ada"]);
    assert_eq!(b.teams(), [was]);

    b.ok(&["team", "stop", "reviewer"]);
    assert!(agent("reviewer.builder").is_none() && agent("reviewer.reviewer").is_none() && agent("legacy.bot").is_some());
    assert_eq!(watches().len(), 1);
}

/// Two scripts whose paths differ only in how they are cut are two scripts, and both are run.
#[test]
fn two_scripts_of_a_team_are_both_kept() {
    let b = Bench::crew("two-scripts", &[]);
    let files = ["a/b.py", "a-b.py", "a%2Fb.py"];
    let config = json!({
        "spaces": [{ "name": "yard" }],
        "items": files.map(|f| json!({ "space": "yard", "file": f })),
        "watches": files.map(|f| json!({ "script": { "item_file": f, "interpreter": "python" }, "every_ms": 1000, "space": "yard" })),
        "agents": [{ "name": "worker", "body": "claude", "seed_json": {}, "read": ["yard"] }]
    });
    let says = files.map(|f| format!("print('from {f}')\n"));
    let folder = b.folder("both", &config, &[(files[0], &says[0]), (files[1], &says[1]), (files[2], &says[2])]);
    let _node = b.serve();
    b.ok(&["team", "add", &folder]);
    for file in files {
        until(file, || b.events("both.yard", &["cmd"]).iter().any(|f| text(f).contains(&format!("from {file}"))));
    }
}

/// With every harness signed out, `ekip up --team` fails and leaves neither a swarm nor its state.
#[test]
fn a_swarm_made_for_a_team_that_cannot_run_is_not_left_behind() {
    let b = Bench::new("nobody", &["claude", "codex"]);
    write(&b.base.join("bin/node"), &format!("#!/bin/sh\nexec '{}' unsigned\n", env!("CARGO_BIN_EXE_fake-acp")));
    let (ok, said) = b.run(&["up", "--make", "--as", "ada", "--team", "reviewer"]);
    assert!(!ok && said.contains("no harness is ready") && said.contains("sign in to claude"), "{said}");
    assert!(!b.dir.join(".ekip").exists());
    let left: Vec<_> = std::fs::read_dir(&b.state).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir() && std::fs::read_dir(p).unwrap().next().is_some()).collect();
    assert_eq!(left, Vec::<PathBuf>::new());
}
