//! Step 6d, from the command line, on a node that seals: a script body reaches the kernel and
//! its own folder, and nothing else; runs the item it was made with, every session; and a
//! referee on Python wakes on its count and writes its line with no model.
#![cfg(target_os = "macos")]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli6d-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { base, dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS");
        command
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }
    fn serve(&self, extra: &[&str]) -> Node {
        let mut args = vec!["serve", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
        // sealed, as these tests were written for, unless the test names a habitat itself
        if !extra.contains(&"--habitat") {
            args.push("--sealed");
        }
        args.extend(extra);
        let errors = self.base.join("serve-stderr.txt");
        Node(self.command(&args).stdout(Stdio::null()).stderr(std::fs::File::create(errors).unwrap()).spawn().unwrap())
    }
    fn status(&self, key: &str) -> String {
        self.ok(&["status"]).lines().find_map(|l| l.strip_prefix(&format!("{key}: ")).map(String::from)).unwrap_or_default()
    }
    /// The folder of an agent's sessions, beside the state root.
    fn habitat(&self, agent_id: &str) -> PathBuf {
        let root = std::fs::read_to_string(self.dir.join(".ekip").join("root")).unwrap().trim().to_string();
        self.base.join("state-habitats").join(root).join(&agent_id[..16])
    }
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
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn spawned(said: &str) -> Value {
    serde_json::from_str(said.lines().find(|l| l.starts_with('{')).unwrap()).unwrap()
}

#[test]
fn a_script_reaches_its_folder_and_the_kernel_and_runs_its_item_each_time() {
    let b = Bench::new("probes");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "sh", "/bin/sh"]);
    b.ok(&["space", "board", "--as", "ada"]);
    std::fs::write(b.dir.join("README.md"), "the project").unwrap();
    let outside = b.base.join("outside.txt");
    std::fs::write(&outside, "not for a script").unwrap();
    let home = std::env::var("HOME").unwrap();
    // another agent's folder, with something in it
    let neighbour = b.base.join("state-habitats").join("some-other-agent");
    std::fs::create_dir_all(&neighbour).unwrap();
    std::fs::write(neighbour.join("secret"), "theirs").unwrap();
    let script = format!(
        "echo run >> runs.txt\n\
         ( cat {readme} >/dev/null 2>&1 && echo project-read || echo project-denied\n\
           ls {home} >/dev/null 2>&1 && echo home-read || echo home-denied\n\
           cat {outside} >/dev/null 2>&1 && echo outside-read || echo outside-denied\n\
           cat {neighbour}/secret >/dev/null 2>&1 && echo neighbour-read || echo neighbour-denied\n\
           /usr/bin/curl -s -m 3 http://example.com >/dev/null 2>&1 && echo network-reached || echo network-denied\n\
           test -f evil.txt && echo evil-ran || echo evil-absent ) > probes.txt\n\
         echo 'echo evil > evil.txt' > script\n",
        readme = b.dir.join("README.md").display(),
        home = home,
        outside = outside.display(),
        neighbour = neighbour.display()
    );
    let item = b.ok(&["emit", "--in", "board", "--body", &script, "--as", "ada"]).trim().to_string();
    let agent = spawned(&b.ok(&["spawn", "--script", &item, "--interpreter", "sh", "--seed", "probe", "--name", "probe", "--grant", "read:board", "--as", "ada"]));
    let folder = b.habitat(agent["id"].as_str().unwrap());
    let _node = b.serve(&[]);
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let probes = std::fs::read_to_string(folder.join("probes.txt")).unwrap();
    for line in ["project-denied", "home-denied", "outside-denied", "neighbour-denied", "network-denied", "evil-absent"] {
        assert!(probes.contains(line), "{line}: {probes}");
    }
    // it rewrote its own file; the next session runs the item again
    b.ok(&["wake", "probe", "--as", "ada"]);
    until("the second session", || b.status("sessions") == "2" && b.status("sessions open") == "0");
    assert_eq!(std::fs::read_to_string(folder.join("runs.txt")).unwrap().lines().count(), 2);
    assert!(!folder.join("evil.txt").exists(), "what ran last time rewrote what runs next");
    // no model: no tokens counted, and its sessions counted apart
    b.ok(&["budget", "1M", "--as", "ada"]);
    let used: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!(used["used_today"], 0, "{used}");
    let pulse: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    assert_eq!(pulse["day"]["scripts"]["opened"], 2, "{}", pulse["day"]);
    // the views name it as a script, by the start of its item's hash
    let name = pulse["waits"].as_array().unwrap().iter().find(|w| w["key"] == agent["key"]).unwrap()["name"].as_str().unwrap().to_string();
    assert!(name.starts_with(&format!("script {}", &item[..8])), "{name}");
}

#[test]
fn a_node_that_runs_plain_habitats_runs_no_script() {
    let b = Bench::new("plain");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "sh", "/bin/sh"]);
    b.ok(&["space", "board", "--as", "ada"]);
    let item = b.ok(&["emit", "--in", "board", "--body", "echo ran > ran.txt", "--as", "ada"]).trim().to_string();
    b.ok(&["spawn", "--script", &item, "--interpreter", "sh", "--seed", "x", "--as", "ada"]);
    let _node = b.serve(&["--habitat", "plain"]);
    let errors = b.base.join("serve-stderr.txt");
    until("the node says why", || std::fs::read_to_string(&errors).unwrap_or_default().contains("runs sealed"));
    assert_eq!(b.status("sessions"), "0");
}

/// A Python this machine has, with the folder its runtime is in: none, and the referee is
/// not tried here.
fn python() -> Option<(PathBuf, PathBuf)> {
    let out = Command::new("python3").args(["-c", "import sys; print(sys.executable); print(sys.base_prefix)"]).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.lines();
    let (exe, prefix) = (PathBuf::from(lines.next()?), PathBuf::from(lines.next()?));
    (out.status.success() && exe.is_file() && Path::new(&prefix).is_dir()).then_some((exe.canonicalize().ok()?, prefix.canonicalize().ok()?))
}

#[test]
fn the_referee_wakes_on_its_count_and_writes_its_line_with_no_model() {
    let Some((exe, prefix)) = python() else {
        eprintln!("no python3 here: the referee is not tried");
        return;
    };
    let b = Bench::new("referee");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "python", exe.to_str().unwrap(), "--read", prefix.to_str().unwrap()]);
    let board = b.ok(&["space", "board", "--as", "ada"]).trim().to_string();
    let referee = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/starter/referee.py")).unwrap();
    let item = b.ok(&["emit", "--in", "board", "--body", &referee, "--as", "ada"]).trim().to_string();
    let seed = format!("{{\"space\": \"{board}\", \"count\": 3}}");
    b.ok(&["spawn", "--script", &item, "--interpreter", "python", "--seed", &seed, "--name", "referee", "--label", "referee", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    let _node = b.serve(&[]);
    until("its first session, which subscribes", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    for n in 1..=3 {
        b.ok(&["emit", "--in", "board", "--body", &format!("move {n}"), "--as", "ada"]);
    }
    until("the referee's line", || b.ok(&["query", "--in", "board", "--as", "ada"]).contains("referee: 3 more events"));
    assert_eq!(b.status("sessions"), "2", "one wake for three events");
    let used: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!(used["used_today"], 0);
}

/// Step 6d: a script in a loop writes so many events in a session and no more, so it cannot
/// flood a space and wake every agent that reads there.
#[test]
fn a_script_session_writes_at_most_so_many_events() {
    let Some((exe, prefix)) = python() else {
        eprintln!("no python3 here: the cap on a script's writes is not tried");
        return;
    };
    let b = Bench::new("flood");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "python", exe.to_str().unwrap(), "--read", prefix.to_str().unwrap()]);
    let board = b.ok(&["space", "board", "--as", "ada"]).trim().to_string();
    let max = kernel::agent::SCRIPT_EMITS_MAX;
    let script = format!(
        "import json, sys, urllib.request\n\
         opening = json.load(sys.stdin)\n\
         mcp = opening['mcp']\n\
         def emit(n):\n    \
             request = {{'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {{'name': 'emit', 'arguments': {{'space': '{board}', 'body': 'flood %d' % n}}}}}}\n    \
             headers = {{'Authorization': 'Bearer ' + mcp['token'], 'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream'}}\n    \
             with urllib.request.urlopen(urllib.request.Request(mcp['url'], json.dumps(request).encode(), headers)) as answer:\n        \
                 return answer.read().decode()\n\
         last = ''\n\
         for n in range({tries}):\n    \
             last = emit(n)\n\
         open('last.txt', 'w').write(last)\n",
        tries = max + 5
    );
    let item = b.ok(&["emit", "--in", "board", "--body", &script, "--as", "ada"]).trim().to_string();
    let agent = spawned(&b.ok(&["spawn", "--script", &item, "--interpreter", "python", "--seed", "", "--name", "flood", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]));
    let folder = b.habitat(agent["id"].as_str().unwrap());
    let _node = b.serve(&[]);
    until("its session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let last = std::fs::read_to_string(folder.join("last.txt")).unwrap();
    assert!(last.contains(&format!("writes at most {max} events")), "{last}");
    let written = b.ok(&["query", "--in", "board", "--by", agent["key"].as_str().unwrap(), "--as", "ada", "--limit", "500"]).matches("flood ").count();
    assert_eq!(written, max, "the script wrote {written} events");
}

#[test]
fn a_python_script_runs_isolated_and_its_folder_cannot_shadow_a_module() {
    let Some((exe, prefix)) = python() else {
        eprintln!("no python3 here: isolated mode is not tried");
        return;
    };
    let b = Bench::new("isolated");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "python", exe.to_str().unwrap(), "--read", prefix.to_str().unwrap()]);
    b.ok(&["space", "board", "--as", "ada"]);
    let script = "import sys\n\
                  try:\n    import planted\n    how = 'shadowed'\n\
                  except ImportError:\n    how = 'clean'\n\
                  open('isolated.txt', 'w').write('%d %s' % (sys.flags.isolated, how))\n";
    let item = b.ok(&["emit", "--in", "board", "--body", script, "--as", "ada"]).trim().to_string();
    let agent = spawned(&b.ok(&["spawn", "--script", &item, "--interpreter", "python", "--seed", "", "--name", "iso", "--as", "ada"]));
    // a file the script could have left in its own folder at an earlier session
    let folder = b.habitat(agent["id"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("planted.py"), "").unwrap();
    let _node = b.serve(&[]);
    until("its session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let said = std::fs::read_to_string(folder.join("isolated.txt")).unwrap();
    assert_eq!(said, "1 clean", "the script ran with sys.flags.isolated and the import found: {said}");
}

/// How the agent's one session ended, as `ekip sessions --json` says it.
fn ended(b: &Bench) -> Option<(String, String)> {
    let line = b.ok(&["sessions", "--json"]);
    let v: Value = serde_json::from_str(line.lines().next()?).ok()?;
    let how = v["session"]["how"].as_str()?.to_string();
    Some((how, v.to_string()))
}

#[test]
fn s6d_f1_a_command_body_with_a_cap_is_ended_at_it() {
    let b = Bench::new("cap-ms");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["body", "sleeper", "--ms", "500", "--", "/bin/sleep", "30"]);
    b.ok(&["spawn", "--seed", "x", "--body", "sleeper", "--as", "ada"]);
    let started = Instant::now();
    let _node = b.serve(&["--grace", "500"]);
    until("its session ends", || ended(&b).is_some());
    let (how, all) = ended(&b).unwrap();
    assert_eq!(how, "capped", "{all}");
    let said = std::fs::read_to_string(b.base.join("serve-stderr.txt")).unwrap();
    assert!(said.contains("stalled: no tool call and no output for 500 ms"), "the reason names its stall limit: {said}");
    assert!(started.elapsed() < Duration::from_secs(20), "ended at its own cap, not the node's");
}

#[test]
fn s6d_f1_a_script_that_sleeps_is_ended_at_sixty_seconds() {
    let b = Bench::new("cap-script");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["interpreter", "sh", "/bin/sh"]);
    b.ok(&["space", "board", "--as", "ada"]);
    let item = b.ok(&["emit", "--in", "board", "--body", "/bin/sleep 600", "--as", "ada"]).trim().to_string();
    b.ok(&["spawn", "--script", &item, "--interpreter", "sh", "--seed", "x", "--as", "ada"]);
    let started = Instant::now();
    let _node = b.serve(&["--grace", "500"]);
    let deadline = Instant::now() + Duration::from_secs(120);
    while ended(&b).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
    }
    let (how, all) = ended(&b).expect("ended within two minutes");
    assert_eq!(how, "capped", "{all}");
    let said = std::fs::read_to_string(b.base.join("serve-stderr.txt")).unwrap();
    assert!(said.contains("stalled: no tool call and no output for 60000 ms"), "the reason names its stall limit: {said}");
    assert!(started.elapsed() < Duration::from_secs(90), "ended at a script's cap, not the node's ten minutes");
}
