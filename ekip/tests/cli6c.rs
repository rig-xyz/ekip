//! Step 6c, from the command line: a daily budget in tokens, `up --make`, and grants to an
//! agent by its local name.
#![cfg(target_os = "macos")]

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli6c-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state }
    }
    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_ekip")).args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS").output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn ok(&self, args: &[&str]) -> String {
        let (code, out) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {out}");
        out
    }
}

#[test]
fn a_person_sets_and_reads_the_days_budget() {
    let b = Bench::new("budget");
    b.ok(&["init", "--as", "ada"]);
    let shown: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!((shown["budget"].clone(), shown["used_today"].clone()), (Value::Null, Value::from(0)));
    assert_eq!(shown["basis"], "total");
    let preview: Value = serde_json::from_str(b.ok(&["budget", "--budget-basis", "uncached"]).trim()).unwrap();
    assert_eq!(preview["basis"], "uncached");
    assert_eq!(preview["closed_usage"]["sessions"], 0);
    assert_ne!(b.run(&["budget", "--budget-basis", "free"]).0, 0);
    b.ok(&["budget", "2M/day", "--as", "ada"]);
    let shown: Value = serde_json::from_str(b.ok(&["budget"]).trim()).unwrap();
    assert_eq!(shown["budget"], 2_000_000);
    let pulse: Value = serde_json::from_str(b.ok(&["pulse", "--budget-basis", "uncached"]).trim()).unwrap();
    assert_eq!(pulse["day"]["budget"]["basis"], "uncached");
    assert_eq!(pulse["day"]["budget"]["per_day"], 2_000_000);
    b.ok(&["budget", "750k", "--as", "ada"]);
    assert_eq!(serde_json::from_str::<Value>(b.ok(&["budget"]).trim()).unwrap()["budget"], 750_000);
    b.ok(&["budget", "1234567/day", "--as", "ada"]);
    assert_eq!(serde_json::from_str::<Value>(b.ok(&["budget"]).trim()).unwrap()["budget"], 1_234_567);
    assert_eq!(b.run(&["budget", "lots", "--as", "ada"]).0, 1);
}

#[test]
fn up_make_makes_the_swarm_and_starts_nothing() {
    let b = Bench::new("make");
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let said = b.ok(&["up", "--sealed", "--make", "--as", "ada", "--acp", "--", fake, "explorer"]);
    assert!(said.contains("first light in") && said.contains("a budget of 50000000 tokens"), "{said}");
    assert!(said.contains("made, and not started") && said.contains("ekip up"), "{said}");
    assert!(!said.contains("serving"), "{said}");
    // the swarm is there, with its agent, and no session ran
    let status = b.ok(&["status"]);
    assert!(status.contains("agents: 1") && status.contains("sessions: 0"), "{status}");
    // made once: in a folder that has a swarm there is nothing to make
    let (code, said) = b.run(&["up", "--sealed", "--make"]);
    assert!(code == 1 && said.contains("has a swarm already"), "{said}");
}

#[test]
fn a_person_grants_to_an_agent_by_its_local_name_with_the_right_to_pass_it_on() {
    // the form the orchestrating session needs after `up --make`: no new command
    let b = Bench::new("grant");
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["up", "--sealed", "--make", "--as", "ada", "--acp", "--", fake, "explorer"]);
    b.ok(&["space", "results", "--as", "ada"]);
    b.ok(&["grant", "read", "--to", "first", "--in", "results", "--pass", "--as", "ada"]);
    b.ok(&["grant", "write", "--to", "first", "--in", "results", "--pass", "--as", "ada"]);
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let agent = map["agents"].as_array().unwrap().iter().find(|a| a["name"].as_str().unwrap().starts_with("first ")).unwrap().clone();
    let holds: Vec<(String, bool)> = agent["grants"].as_array().unwrap().iter().filter(|g| g["space_name"] == "results").map(|g| (g["what"].as_str().unwrap().to_string(), g["pass"].as_bool().unwrap())).collect();
    assert_eq!(holds, [("read".to_string(), true), ("write".to_string(), true)], "{agent}");
}

#[test]
fn under_up_the_terminal_shows_each_session_once() {
    use std::io::BufRead;
    let b = Bench::new("terminal");
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let errors = b.dir.parent().unwrap().join("stderr.txt");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ekip"))
        .args(["up", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0", "--as", "ada", "--acp", "--", fake, "explorer"])
        .current_dir(&b.dir)
        .env("EKIP_STATE", &b.state)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut seen = Vec::new();
    while !seen.iter().any(|l: &String| l.contains("ended")) {
        match rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => seen.push(line),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(seen.iter().any(|l| l.contains("a session of first") && l.contains("opened")), "{seen:?}");
    let said = std::fs::read_to_string(&errors).unwrap();
    assert!(!said.contains("opened a session for") && !said.contains("(wake "), "the node's own lines, with their ids, are for `serve`: {said}");
}

/// A node's standard error while one session runs and fails, for a body that writes escape
/// sequences to its own: under `serve` (made first) or `up` (made by it).
fn node_stderr(b: &Bench, args: &[&str]) -> String {
    let errors = b.dir.parent().unwrap().join(format!("stderr-{}.txt", args[0]));
    let mut child = Command::new(env!("CARGO_BIN_EXE_ekip"))
        .args(args)
        .current_dir(&b.dir)
        .env("EKIP_STATE", &b.state)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while !std::fs::read_to_string(&errors).unwrap_or_default().contains("failed") && started.elapsed() < std::time::Duration::from_secs(60) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let _ = child.kill();
    let _ = child.wait();
    std::fs::read_to_string(&errors).unwrap()
}

#[test]
fn s6b_f1_what_a_body_wrote_to_its_standard_error_reaches_the_terminal_clean() {
    let script = "printf 'boom \\033]0;pwned\\007\\033[2J\\033[H after\\n' >&2; exit 3";
    let fast = ["--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0", "--habitat", "plain"];
    // under `serve`
    let b = Bench::new("f1-serve");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["body", "noisy", "--", "/bin/sh", "-c", script]);
    b.ok(&["spawn", "--seed", "x", "--body", "noisy", "--as", "ada"]);
    let mut args = vec!["serve"];
    args.extend(fast);
    let said = node_stderr(&b, &args);
    assert!(said.contains("boom") && said.contains("after"), "{said:?}");
    assert!(!said.contains('\u{1b}') && !said.contains('\u{7}') && !said.contains("pwned"), "{said:?}");
    // under `up`, where a session that did not end well keeps the node's line
    let b = Bench::new("f1-up");
    let mut args = vec!["up"];
    args.extend(fast);
    args.extend(["--as", "ada", "--", "/bin/sh", "-c", script]);
    let said = node_stderr(&b, &args);
    assert!(said.contains("boom"), "{said:?}");
    assert!(!said.contains('\u{1b}') && !said.contains('\u{7}') && !said.contains("pwned"), "{said:?}");
}

#[test]
fn the_command_line_prints_no_control_sequence_an_agent_wrote() {
    // a C0 escape (which JSON escapes anyway), an 8-bit CSI and a bidi override
    let hostile = "line \u{1b}]0;pwned\u{7} csi\u{9b}2J bidi\u{202e}evil";
    let b = Bench::new("print-clean");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["outbox", "box", "--kind", "post=approval", "--as", "ada"]);
    b.ok(&["id", "doer"]);
    b.ok(&["grant", "write", "--to", "doer", "--in", "box", "--as", "ada"]);
    b.ok(&["emit", "--in", "box", "--body", hostile, "--tag", "do:post", "--as", "doer"]);
    let note = b.ok(&["emit", "--in", "box", "--body", hostile, "--as", "doer"]).trim().to_string();
    // a node holds the action, and `holds` then shows its card
    let mut node = Command::new(env!("CARGO_BIN_EXE_ekip")).args(["serve", "--sealed", "--window", "50", "--jitter", "10"]).current_dir(&b.dir).env("EKIP_STATE", &b.state).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    let started = std::time::Instant::now();
    while !b.ok(&["holds"]).contains(" by ") && started.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = node.kill();
    let _ = node.wait();
    let printed = [
        b.ok(&["holds"]),
        b.ok(&["query", "--in", "box", "--as", "ada"]),
        b.ok(&["fetch", &note, "--as", "ada"]),
    ];
    assert!(printed[0].contains("post") && printed[0].contains("line"), "the card is shown: {}", printed[0]);
    for p in &printed {
        assert!(!p.contains('\u{1b}') && !p.contains('\u{9b}') && !p.contains('\u{202e}') && !p.contains('\u{7}'), "{p:?}");
    }
    // JSON stays JSON, with what it carried escaped
    let line = printed[1].lines().find(|l| l.contains("csi")).unwrap();
    let parsed: Value = serde_json::from_str(line).unwrap();
    assert!(parsed.to_string().contains("csi"));
}
