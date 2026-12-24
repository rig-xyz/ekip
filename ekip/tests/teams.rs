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
    fn serve(&self) -> Node {
        let said = self.base.join("serve.txt");
        let log = std::fs::File::create(&said).unwrap();
        let node = Node(self.command(&["serve", "--habitat", "plain", "--window", "0", "--jitter", "0", "--timer-floor", "500", "--rest", "0"]).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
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
