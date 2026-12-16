//! Round 2 of slice 1: a swarm made before agents ran open does not turn open when its node is
//! started by this build. An entry with no habitat that names a credential runs sealed on any
//! node; a swarm with bodies and no kept habitat runs sealed unless `--open` is given; a swarm
//! made by this build runs open. Through the binary, with scripted agents: no model runs.
#![cfg(target_os = "macos")]

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

struct Served {
    child: Child,
    stderr: std::thread::JoinHandle<String>,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("upgrade-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS");
        command
    }
    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(args).output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn ok(&self, args: &[&str]) -> String {
        let (code, out) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {out}");
        out
    }
    fn fed(&self, args: &[&str], input: &[u8]) {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        assert!(child.wait_with_output().unwrap().status.success(), "{args:?}");
    }
    /// Start the node with these flags; stderr is drained live so the pipe never blocks and
    /// every note printed before shutdown is captured.
    fn serve(&self, flags: &[&str]) -> Served {
        let mut args = vec!["serve", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
        args.extend_from_slice(flags);
        let mut child = self.command(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let stderr = std::thread::spawn(move || {
            let mut said = String::new();
            let _ = stderr.read_to_string(&mut said);
            said
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("serving http://127.0.0.1:"), "{line}");
        Served { child, stderr }
    }
    /// How each session ended, by agent name, once `n` have.
    fn ended(&self, n: usize) -> Vec<(String, String, String)> {
        let started = Instant::now();
        loop {
            let all: Vec<Value> = self.ok(&["sessions", "--json"]).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            let done: Vec<(String, String, String)> = all.iter().filter_map(|v| Some((v["name"].as_str()?.to_string(), v["session"]["how"].as_str()?.to_string(), v.to_string()))).collect();
            if done.len() >= n {
                return done;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "timed out waiting for {n} sessions: {all:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    /// The habitat this node keeps, as a file in its state folder, if any.
    fn record(&self) -> Option<PathBuf> {
        fn walk(at: &Path) -> Option<PathBuf> {
            for entry in std::fs::read_dir(at).ok()?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if let Some(found) = walk(&path) {
                        return Some(found);
                    }
                } else if path.file_name().is_some_and(|n| n == "habitat") {
                    return Some(path);
                }
            }
            None
        }
        walk(&self.state)
    }
}

fn stop(mut served: Served) -> String {
    // Ask `ekip serve` to stop cleanly via SIGINT so any in-progress tick finishes and flushes
    // its queued `Note::Closed` stderr lines before exit (avoiding a SIGKILL-before-stderr race).
    let pid = served.child.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGINT);
    }
    let started = Instant::now();
    loop {
        match served.child.try_wait().unwrap() {
            Some(_) => break,
            None if started.elapsed() >= Duration::from_secs(10) => {
                let _ = served.child.kill();
                let _ = served.child.wait();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    served.stderr.join().unwrap()
}

fn scripted() -> &'static str {
    env!("CARGO_BIN_EXE_scripted")
}

const SEALED_BEFORE: &str = "Agents of this swarm stay sealed, as it ran before. `--open` runs them as you.";
const OPEN_NOTICE: &str = "Agents run as you: your files, your sign-ins, your connectors.";

/// A swarm as one made before this build left it: an entry that hands a credential, one that
/// names nothing, and no habitat kept. Two agents: `kept` emits its environment, which holds the
/// credential when it was handed; `bare` writes a file where it works.
fn old_swarm(name: &str) -> Bench {
    let b = Bench::new(name);
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "kept", "--secret-env", "HANDED=token", "--", scripted(), "environment"]);
    b.ok(&["body", "bare", scripted(), "prober"]);
    b.fed(&["secret", "set", "token"], b"handed-from-the-old-swarm\n");
    // made before this build: no node kept its habitat
    std::fs::remove_file(b.record().expect("init keeps the node's habitat")).unwrap();
    for (agent, body, seed) in [("kim", "kept", "x"), ("bo", "bare", r#"{"try":[{"write":"where-bo-works.txt"}]}"#)] {
        b.ok(&["spawn", "--seed", seed, "--body", body, "--name", agent, "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    }
    b
}

/// Was the credential handed to `kim`? Then the guard refused the environment it emitted, its
/// session failed, and the node said why.
fn handed(ended: &[(String, String, String)], said: &str) -> bool {
    let kim = ended.iter().find(|(name, ..)| name.starts_with("kim")).unwrap();
    kim.1 == "failed" && said.contains("holds a credential that was handed to this session")
}

#[test]
fn an_old_swarm_started_with_no_flag_runs_sealed_and_hands_its_secret_as_before() {
    let b = old_swarm("no-flag");
    // the commands that run no node call it sealed too
    let listed = b.ok(&["body"]);
    assert!(listed.contains("bare:") && listed.contains("(sealed, the node's)") && !listed.contains("open"), "{listed}");
    assert!(!b.ok(&["holds"]).contains("Holds bind sealed agents only"));
    let node = b.serve(&[]);
    let ended = b.ended(2);
    let said = stop(node);
    assert_eq!(said.matches(SEALED_BEFORE).count(), 1, "{said}");
    assert!(!said.contains(OPEN_NOTICE), "{said}");
    assert!(handed(&ended, &said), "{ended:?}\nstderr:\n{said}");
    // bare ran sealed too: it worked in its own folder, not in the project
    assert!(!b.dir.join("where-bo-works.txt").exists());
    // and it is kept as the habitat it ran with: the next start with no flag is the same
    assert_eq!(std::fs::read_to_string(b.record().unwrap()).unwrap(), "sealed");
}

#[test]
fn an_old_swarm_started_open_keeps_its_credentialed_entry_sealed_and_runs_a_bare_entry_open() {
    let b = old_swarm("open-flag");
    let node = b.serve(&["--open"]);
    let ended = b.ended(2);
    let said = stop(node);
    assert!(!said.contains(SEALED_BEFORE), "{said}");
    assert!(said.contains(OPEN_NOTICE), "{said}");
    assert!(handed(&ended, &said), "the entry that hands a credential ran sealed: {ended:?}\nstderr:\n{said}");
    assert!(b.dir.join("where-bo-works.txt").exists(), "bare ran open, in the project: {ended:?}");
    let listed = b.ok(&["body"]);
    assert!(listed.lines().any(|l| l.starts_with("kept:") && l.ends_with("(sealed)")), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("bare:") && l.contains("(open, the node's)")), "{listed}");
}

#[test]
fn a_swarm_made_by_this_build_runs_open_with_no_flag() {
    let b = Bench::new("fresh");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "bare", scripted(), "prober"]);
    // an entry written for a sandbox, with no habitat, is listed sealed, not as the node's
    b.ok(&["body", "kept", "--secret-env", "HANDED=token", "--", scripted(), "environment"]);
    let listed = b.ok(&["body"]);
    assert!(listed.lines().any(|l| l.starts_with("kept:") && l.ends_with("(sealed)")), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("bare:") && l.ends_with("(open, the node's)")), "{listed}");
    b.ok(&["spawn", "--seed", r#"{"try":[{"write":"where-bo-works.txt"}]}"#, "--body", "bare", "--name", "bo", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    let node = b.serve(&[]);
    b.ended(1);
    let said = stop(node);
    assert!(said.contains(OPEN_NOTICE) && !said.contains(SEALED_BEFORE), "{said}");
    assert!(b.dir.join("where-bo-works.txt").exists());
}
