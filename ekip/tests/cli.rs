//! The binary itself: `ekip serve` as a process on real time, and the person's command line
//! beside it. Everything else is tested through the library; this checks that the commands a
//! person types reach it. Keys go to a folder of the test's own, through `EKIP_STATE`.

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state);
        command
    }
    /// Run a command to its end: its exit status and what it printed.
    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(args).output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn ok(&self, args: &[&str]) -> String {
        let (code, out) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {out}");
        out
    }
    /// Start the node and wait until it says where it serves.
    fn serve(&self) -> Child {
        let mut child = self.command(&["serve", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("serving http://127.0.0.1:"), "{line}");
        child
    }
    fn status(&self, key: &str) -> String {
        let out = self.ok(&["status"]);
        out.lines().find_map(|l| l.strip_prefix(&format!("{key}: "))).unwrap_or_default().to_string()
    }
    fn count(&self, tag: &str) -> u64 {
        let out = self.ok(&["query", "--in", "board", "--tag", tag, "--count", "--as", "ada"]);
        serde_json::from_str::<Value>(out.trim()).unwrap()["count"].as_u64().unwrap()
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn subscribe_accepts_a_count_from_the_command_line() {
    let b = Bench::new("counted-subscribe");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);

    b.ok(&["subscribe", "--in", "board", "--tag", "ready", "--count", "3", "--as", "ada"]);
    // as through the kernel's tool: a count needs a filter, or it would count every event
    let (code, out) = b.run(&["subscribe", "--count", "3", "--as", "ada"]);
    assert!(code == 1 && out.contains("there is no filter"), "{out}");
    let (code, out) = b.run(&["subscribe", "--count", "3", "--timer", "1000", "--as", "ada"]);
    assert!(code == 1 && out.contains("there is no filter"), "{out}");
    let help = b.ok(&["subscribe", "--help"]);
    assert!(help.contains("--count <COUNT>"), "{help}");
    assert!(help.contains("distinct matching events"), "{help}");
}

fn scripted() -> &'static str {
    env!("CARGO_BIN_EXE_scripted")
}

#[test]
fn a_person_runs_a_node_and_two_agents_from_the_command_line() {
    let b = Bench::new("two-agents");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    // the keys are where the test said, not in the swarm's folder
    assert!(b.state.is_dir() && !Path::new(&b.dir).join(".ekip").join("keys").exists());

    // an agent cannot be created for a body this node does not have
    let (code, out) = b.run(&["spawn", "--seed", "x", "--body", "answerer", "--as", "ada"]);
    assert!(code == 1 && out.contains("no body named"), "{out}");
    b.ok(&["body", "answerer", scripted(), "answerer"]);
    b.ok(&["body", "asker", scripted(), "asker"]);
    assert_eq!(b.ok(&["body"]).lines().count(), 2);

    let mut node = b.serve();
    // a second node on the same swarm does not start
    let (code, out) = b.run(&["serve"]);
    assert!(code == 1 && out.contains("already running"), "{out}");

    let bea: Value = serde_json::from_str(b.ok(&["spawn", "--seed", "answer whoever mentions you", "--body", "answerer", "--name", "bea", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]).trim()).unwrap();
    until("the answerer's first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let seed = serde_json::json!({ "ask": bea["key"], "question": "what is six times seven?" }).to_string();
    b.ok(&["spawn", "--seed", &seed, "--body", "asker", "--name", "ann", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("the result", || b.count("result") == 1);
    until("four sessions, all closed", || b.status("sessions") == "4" && b.status("sessions open") == "0");
    assert_eq!((b.count("question"), b.count("answer")), (1, 1));

    // the asker is done and armed nothing: the status says so. The answerer still listens.
    let status = b.ok(&["status"]);
    let ann = b.ok(&["status"]).lines().find_map(|l| l.strip_prefix("agent key ann: ").map(String::from)).unwrap();
    assert_eq!(status.lines().filter(|l| l.starts_with("unarmed ")).collect::<Vec<_>>(), [format!("unarmed {ann}")]);

    // what the answerer would be handed now: the asker's result, which nothing woke it for
    let digest = b.ok(&["digest", "bea"]);
    assert!(digest.contains("## New since your last wake") && digest.contains("result: you asked"), "{digest}");
    let as_json: Value = serde_json::from_str(b.ok(&["digest", "bea", "--json"]).trim()).unwrap();
    assert_eq!((as_json["agent"].clone(), as_json["why"].clone()), (bea["key"].clone(), serde_json::json!([])));

    // a lens, and a timer alone, from the command line
    b.ok(&["lens", "{\"filters\":[{\"tags\":[\"nothing\"]}]}", "--as", "bea"]);
    assert!(!b.ok(&["digest", "bea"]).contains("## New since your last wake"));
    b.ok(&["subscribe", "--timer", "0", "--as", "ann"]);
    until("the asker woken by hand", || b.status("sessions") == "5" && b.status("sessions open") == "0");

    node.kill().unwrap();
    node.wait().unwrap();
    // nothing the node or the agents wrote is anything but a valid event
    assert!(b.ok(&["verify"]).contains("every line of every file is a valid event"));
    // and with the first node gone, another starts
    let mut again = b.serve();
    again.kill().unwrap();
    again.wait().unwrap();
}

#[test]
fn ekip_spawn_says_when_the_agent_cannot_answer_or_hear_its_spawner() {
    let b = Bench::new("spawn-warns");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "answerer", scripted(), "answerer"]);

    // no grant on any space ada writes in: said on stderr, and stdout stays one JSON value (ada
    // reads every journal, so the agent can answer her in its own)
    let out = b.command(&["spawn", "--seed", "x", "--body", "answerer", "--as", "ada"]).output().unwrap();
    assert!(out.status.success());
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(serde_json::from_str::<Value>(stdout.trim()).unwrap()["key"].is_string(), "{stdout}");
    assert!(stderr.contains("no mention of yours can reach it") && !stderr.contains("it cannot answer you"), "{stderr}");
    assert!(stderr.contains("`ekip grant`"), "{stderr}");

    // given read and write on board, nothing to say
    let out = b.command(&["spawn", "--seed", "x", "--body", "answerer", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]).output().unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn recovery_command_can_pause_inspect_and_release_a_space() {
    let b = Bench::new("recovery-policy");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    let cmd = ["recovery", "--in", "board", "--as", "ada"];
    b.ok(&[&cmd[..], &["--set", r#"{"paused":true}"#]].concat());
    let read = || serde_json::from_str::<Value>(b.ok(&cmd).trim()).unwrap();
    assert_eq!(read()["human"]["paused"], true);
    assert_ne!(b.run(&[&cmd[..], &["--set", r#"{"cooldown_ms":-1}"#]].concat()).0, 0);
    assert_eq!(read()["effective"]["paused"], true);
    b.ok(&[&cmd[..], &["--clear"]].concat());
    assert_eq!(read()["human"], serde_json::json!({}));
}

struct Serving(Child);
impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn live_recovery_steering_reaches_a_standalone_coordinator_over_mcp() {
    let b = Bench::new("recovery-live");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "planner", scripted(), "recovery-coordinator"]);
    let node = Serving(b.serve());
    b.ok(&["spawn", "--seed", "plan", "--body", "planner", "--name", "lead", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("the coordinator's defaults", || b.count("saw-defaults") == 1 && b.status("sessions open") == "0");
    let cmd = ["recovery", "--in", "board", "--as", "ada"];
    let inspect = || serde_json::from_str::<Value>(b.ok(&[&cmd[..], &["--for","lead"]].concat()).trim()).unwrap();
    let pause = [&cmd[..], &["--set", r#"{"paused":true,"prefer":["second"]}"#]].concat();
    assert_eq!(b.ok(&pause), b.ok(&pause));
    until("a single pause wake", || b.count("saw-pause") == 1 && b.status("sessions open") == "0");
    let before = inspect();
    assert_eq!(before["effective"],serde_json::json!({"paused":true,"prefer":["second"],"max_attempts":2}));
    drop(node);
    let _again = Serving(b.serve());
    assert_eq!(before, inspect());
    b.ok(&[&cmd[..], &["--clear"]].concat());
    until("the coordinator's own choices again", || b.count("saw-defaults") == 2 && b.status("sessions open") == "0");
    assert_eq!(inspect()["effective"], serde_json::json!({"prefer":["local"],"max_attempts":2}));
    assert_eq!(b.status("sessions"), "3");
}

#[test]
fn plain_language_steering_edits_one_layer_and_wakes_the_coordinator_once() {
    let b = Bench::new("recovery-say");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    for name in ["codex", "claude"] {
        b.ok(&["body", name, scripted(), "recovery-coordinator"]);
    }
    let _node = Serving(b.serve());
    b.ok(&["spawn", "--seed", "plan", "--body", "codex", "--name", "lead", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("bootstrap", || b.count("saw-defaults") == 1 && b.status("sessions open") == "0");
    let cmd = ["recovery","--as","ada","--in","board"];
    let read = || serde_json::from_str::<Value>(b.ok(&[&cmd[..], &["--for","lead"]].concat()).trim()).unwrap();
    let request = [&cmd[..], &["--say","Prefer Claude over Codex and wait two minutes between attempts and use three workers."]].concat();
    assert!(b.ok(&request).contains("prefer claude then codex"));
    let after = read();
    assert_eq!(after["effective"],serde_json::json!({"max_attempts":2,"prefer":["claude","codex"],"cooldown_ms":120000,"target_parallelism":3}));
    b.ok(&request);
    for bad in ["prefer claude until Friday", "allow 3 attempts and prefer missing", "use zero workers", "pause recovery in #other"] {
        assert_ne!(b.run(&[&cmd[..], &["--say",bad]].concat()).0, 0);
    }
    assert_eq!(read(), after);
    // Even a person's identical words as an event are data to the local parser.
    b.ok(&["emit", "--in", "board", "--as", "ada", "--body", "Pause recovery"]);
    assert_eq!(read(), after);
    until("one wake for a multi-field edit", || b.count("saw-defaults") == 2 && b.status("sessions open") == "0");
    assert_eq!(b.status("sessions"), "2");
}
