//! Step 6b: the set-up, from the command line. A body that reads a project; a readable root
//! that is a link, resolved when the entry is written; a secret kept once for the machine;
//! `login`; and `up` in a repository, with a terminal to talk to the swarm from.
#![cfg(target_os = "macos")]

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    dir: PathBuf,
    state: PathBuf,
    base: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli6b-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state, base }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS").env_remove("EKIP_LOGIN_URL");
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
    fn fed(&self, args: &[&str], input: &[u8]) -> (i32, String) {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn entry(&self, name: &str) -> Value {
        serde_json::from_str(self.ok(&["body", name]).trim()).unwrap()
    }
}

// ---------------------------------------------------------------- 1: --project

#[test]
fn a_body_reads_a_project_as_up_writes_it() {
    let b = Bench::new("project");
    b.ok(&["init", "--as", "ada"]);
    let project = b.base.join("repo");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join(".env"), "KEY=x").unwrap();
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["body", "w", "--acp", "--project", project.to_str().unwrap(), "--", fake, "worker"]);
    assert_eq!(PathBuf::from(b.entry("w")["project"].as_str().unwrap()), project.canonicalize().unwrap());
    let profile = b.ok(&["seal", "w"]);
    assert!(profile.contains("\\.[eE][nN][vV]("), "credentials denied by name: {profile}");
    assert!(profile.contains("/\\.[gG][iI][tT](/.*)?$"), "the .git folder denied: {profile}");
    // a wide folder is refused, and nothing is written
    let wide = b.base.join("bin");
    std::fs::create_dir_all(&wide).unwrap();
    let (code, said) = b.run(&["body", "x", "--acp", "--project", wide.to_str().unwrap(), "--", fake, "worker"]);
    assert!(code == 1 && said.contains("not let read"), "{said}");
    assert!(b.run(&["body", "x"]).0 != 0);
    // a folder that is not there is refused
    let (code, _) = b.run(&["body", "y", "--acp", "--project", "/nowhere/at/all", "--", fake, "worker"]);
    assert_eq!(code, 1);
}

// ---------------------------------------------------------------- 2: a root that is a link

#[test]
fn a_readable_root_that_is_a_link_is_resolved_and_said() {
    let b = Bench::new("link");
    b.ok(&["init", "--as", "ada"]);
    let real = b.base.join("toolchain-1.2.3");
    std::fs::create_dir_all(&real).unwrap();
    let link = b.base.join("toolchain");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let said = b.ok(&["body", "w", "--acp", "--read", link.to_str().unwrap(), "--", fake, "worker"]);
    let real = real.canonicalize().unwrap();
    assert!(said.contains("is a link") && said.contains(real.to_str().unwrap()), "{said}");
    let read: Vec<PathBuf> = b.entry("w")["read"].as_array().unwrap().iter().map(|p| PathBuf::from(p.as_str().unwrap())).collect();
    assert_eq!(read, std::slice::from_ref(&real));
    // a link to a wide folder is refused by where it leads
    let wide = b.base.join("bin");
    std::fs::create_dir_all(&wide).unwrap();
    let innocent = b.base.join("libs");
    std::os::unix::fs::symlink(&wide, &innocent).unwrap();
    let (code, said) = b.run(&["body", "v", "--acp", "--read", innocent.to_str().unwrap(), "--", fake, "worker"]);
    assert!(code == 1 && said.contains("not let read"), "{said}");
    // a root that is no link is kept as given, and nothing is said
    let said = b.ok(&["body", "u", "--acp", "--read", real.to_str().unwrap(), "--", fake, "worker"]);
    assert!(!said.contains("is a link"), "{said}");
}

// ---------------------------------------------------------------- 3: a secret for the machine

#[test]
fn a_secret_kept_for_the_machine_serves_every_swarm_and_a_swarms_own_wins() {
    let b = Bench::new("machine-secret");
    // outside any swarm: kept for the machine, in the state folder, and nothing printed
    let (code, out) = b.fed(&["secret", "set", "shared"], b"sk-machine-value\n");
    assert_eq!((code, out.as_str()), (0, ""));
    let kept = b.state.join("secrets").join("shared");
    assert_eq!(std::fs::read(&kept).unwrap(), b"sk-machine-value\n");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // "this swarm only" needs a swarm
    assert_eq!(b.fed(&["secret", "set", "mine", "--swarm"], b"x").0, 1);
    b.ok(&["init", "--as", "ada"]);
    let listed = b.ok(&["secret"]);
    assert!(listed.contains("shared: 17 bytes, for every swarm of this machine"), "{listed}");
    assert!(!listed.contains("sk-machine"), "{listed}");
    // a body that names it finds it
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["body", "keyed", "--acp", "--secret-env", "LOGIN=shared", "--", fake, "worker"]);
    let checked = b.ok(&["body", "keyed", "--check"]);
    assert!(!checked.contains("no secret named"), "{checked}");
    // a swarm's own, of the same name, is listed as the one used
    assert_eq!(b.fed(&["secret", "set", "shared", "--swarm"], b"sk-swarm-value").0, 0);
    let listed = b.ok(&["secret"]);
    assert!(listed.contains("shared: 14 bytes, this swarm only") && listed.contains("shared: 17 bytes, for every swarm of this machine, not used here"), "{listed}");
    // removing the swarm's leaves the machine's
    b.ok(&["secret", "rm", "shared", "--swarm"]);
    assert!(b.ok(&["secret"]).contains("shared: 17 bytes, for every swarm of this machine"));
    b.ok(&["secret", "rm", "shared"]);
    assert_eq!(b.ok(&["secret"]), "");
}

// ---------------------------------------------------------------- 4: login, and a check that the model answers

/// A stand-in for the provider: it answers each call once, 200 for the one token it knows and
/// 401 for any other, and keeps what it was sent.
fn provider(good: &'static str) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = std::io::Read::read(&mut stream, &mut buf).unwrap_or(0);
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                    if body.len() >= len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&got).to_string();
            let ok = text.lines().any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {good}")));
            keep.lock().unwrap().push(text);
            let (status, body) = if ok { ("200 OK", r#"{"type":"message","content":[{"type":"text","text":"ok"}]}"#) } else { ("401 Unauthorized", r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#) };
            let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    (url, seen)
}

#[test]
fn login_claude_keeps_a_token_only_once_the_provider_took_it() {
    let b = Bench::new("login-claude");
    let (url, seen) = provider("sk-ant-oat01-the-whole-token");
    let login = |input: &[u8]| {
        let mut child = b.command(&["login", "claude"]).env("EKIP_LOGIN_URL", &url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    // cut short: refused by the provider, and not kept
    let (code, said) = login(b"sk-ant-oat01-the-who\n");
    assert!(code == 1 && said.contains("refused") && said.contains("not kept"), "{said}");
    assert!(!said.contains("sk-ant-oat01"), "the value is never printed: {said}");
    assert!(!b.state.join("secrets").join("claude").exists());
    // whitespace around and inside it, as a paste across lines leaves it: stripped, proven, kept
    let (code, said) = login(b"  sk-ant-oat01-the-whole\n-token \n");
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("answered") && !said.contains("sk-ant-oat01"), "{said}");
    assert_eq!(std::fs::read(b.state.join("secrets").join("claude")).unwrap(), b"sk-ant-oat01-the-whole-token");
    // one small call each, to the messages endpoint, signed in as Claude Code is
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].starts_with("POST /v1/messages ") && calls[1].to_lowercase().contains("anthropic-beta: oauth-2025-04-20"), "{}", calls[1]);
    assert!(calls[1].contains("\"max_tokens\":1"), "{}", calls[1]);
    // the address of a provider is https, or this machine for a stand-in: never plain http elsewhere
    let mut child = b.command(&["login", "claude"]).env("EKIP_LOGIN_URL", "http://example.com").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"sk-ant-oat01-the-whole-token\n").unwrap();
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(1));
}

#[test]
fn login_codex_copies_the_owners_sign_in_only_when_asked_by_name() {
    let b = Bench::new("login-codex");
    let home = b.base.join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let auth = r#"{"tokens":{"access_token":"at","refresh_token":"rt"}}"#;
    std::fs::write(home.join(".codex").join("auth.json"), auth).unwrap();
    let out = b.command(&["login", "codex"]).env("HOME", &home).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.code() == Some(1) && said.contains("--codex-main-sign-in") && said.contains("openai"), "{said}");
    assert!(!b.state.join("secrets").join("codex").exists());
    let out = b.command(&["login", "codex", "--codex-main-sign-in"]).env("HOME", &home).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(said.contains("not a credential for the model only") && !said.contains("\"rt\""), "{said}");
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("codex")).unwrap(), auth);
}

#[test]
fn a_check_says_whether_the_model_answered() {
    let b = Bench::new("check-answers");
    b.ok(&["init", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["body", "good", "--acp", "--", fake, "worker"]);
    assert!(b.ok(&["body", "good", "--check"]).contains("the model answered"));
    // a session opens, and the provider refused its credential: the check fails and says so
    b.ok(&["body", "refused", "--acp", "--", fake, "refused"]);
    let (code, said) = b.run(&["body", "refused", "--check"]);
    assert!(code == 1 && said.contains("a session opens") && said.contains("FAILED: the model did not answer as asked") && said.contains("Invalid API key"), "{said}");
}

// ---------------------------------------------------------------- 5: `up` in a repository

/// Claude Code, Codex and their adapters, as files where `up` looks for them: enough to write
/// entries, not to run a session.
fn harnesses(b: &Bench, which: &[&str]) -> (String, PathBuf) {
    let tools = b.base.join("tools");
    for adapter in ["claude-agent-acp", "codex-acp"] {
        let entry = tools.join("node_modules").join("@agentclientprotocol").join(adapter).join("dist");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("index.js"), "").unwrap();
    }
    let bin = b.base.join("prefix").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(b.base.join("prefix").join("etc")).unwrap();
    for program in which.iter().chain(&["node"]) {
        let path = bin.join(program);
        std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (format!("{}:/usr/bin:/bin", bin.display()), tools)
}

/// A node `up` started, ended when the test ends, whether it passed or not.
struct Node(Child);

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `up`, read until the node serves; what it printed before.
#[allow(clippy::zombie_processes)] // the child goes into `Node`, which ends it on drop
fn up(b: &Bench, args: &[&str], env: &[(&str, &str)]) -> (Node, std::sync::mpsc::Receiver<String>, String) {
    let mut all = vec!["up", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
    all.extend(args);
    let mut command = b.command(&all);
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut printed = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            let mut err = String::new();
            let _ = std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err);
            let _ = child.kill();
            let _ = child.wait();
            panic!("it ended before it served: {printed}{err}");
        }
        if line.starts_with("serving http://127.0.0.1:") {
            // what the terminal prints next, a line at a time, read where a test can wait on it
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || loop {
                let mut line = Vec::new();
                if reader.read_until(b'\n', &mut line).unwrap_or(0) == 0 || tx.send(String::from_utf8_lossy(&line).to_string()).is_err() {
                    return;
                }
            });
            return (Node(child), rx, printed);
        }
        printed += &line;
    }
}

/// Lines the terminal prints, until one holds `wanted`; all of them, raw.
fn until_line(lines: &std::sync::mpsc::Receiver<String>, wanted: &str) -> String {
    let started = Instant::now();
    let mut seen = String::new();
    loop {
        let left = Duration::from_secs(60).saturating_sub(started.elapsed());
        match lines.recv_timeout(left) {
            Ok(line) => {
                seen += &line;
                if line.contains(wanted) {
                    return seen;
                }
            }
            Err(_) => panic!("no line with {wanted:?} in: {seen:?}"),
        }
    }
}

#[test]
fn up_with_no_harness_ready_says_what_each_needs_and_makes_nothing() {
    let b = Bench::new("up-none");
    let (path, tools) = harnesses(&b, &["claude"]);
    let out = b.command(&["up", "--sealed"]).env("PATH", &path).env("EKIP_TOOLS", &tools).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("claude: installed, and no credential is kept: `ekip login claude`"), "{said}");
    assert!(said.contains("codex:") && said.contains("agy:"), "{said}");
    assert!(!b.dir.join(".ekip").exists());
}

#[test]
fn up_in_a_repository_writes_a_body_per_harness_and_starts_an_orchestrator() {
    let b = Bench::new("up-repo");
    std::fs::create_dir_all(b.dir.join("src")).unwrap();
    std::fs::write(b.dir.join("Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(b.dir.join(".env"), "K=v").unwrap();
    let (path, tools) = harnesses(&b, &["claude", "codex"]);
    b.fed(&["secret", "set", "claude"], b"sk-ant-oat01-x").0.eq(&0).then_some(()).unwrap();
    b.fed(&["secret", "set", "openai"], b"sk-openai-x").0.eq(&0).then_some(()).unwrap();
    let real = b.base.join("rustup-toolchain");
    std::fs::create_dir_all(&real).unwrap();
    let link = b.base.join("toolchain");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let env = [("PATH", path.as_str()), ("EKIP_TOOLS", tools.to_str().unwrap())];
    let (node, _reader, printed) = up(&b, &["--as", "ada", "--read", link.to_str().unwrap()], &env);
    assert!(printed.contains("claude: ready") && printed.contains("codex: ready") && printed.contains("agy:"), "{printed}");
    assert!(printed.contains("no ceiling in dollars is set") && printed.contains("ekip ceiling"), "{printed}");
    // step 6c: a budget in tokens instead, on by default
    assert!(printed.contains("a budget of 50000000 tokens a day is set"), "{printed}");
    assert!(printed.contains("of those, here now: .env"), "{printed}");
    drop(node);

    let entry = |name: &str| -> Value { serde_json::from_str(b.ok(&["body", name]).trim()).unwrap() };
    let project = b.dir.canonicalize().unwrap();
    // a worker body per harness, reading the project and the roots given, resolved
    for name in ["claude", "codex"] {
        let e = entry(name);
        assert_eq!(PathBuf::from(e["project"].as_str().unwrap()), project, "{name}: {e}");
        assert!(e["read"].as_array().unwrap().iter().any(|r| std::path::Path::new(r.as_str().unwrap()) == real.canonicalize().unwrap()), "{name}: {e}");
    }
    // Claude through the model proxy: no credential in the session
    assert!(entry("claude").get("metered").is_some() && entry("claude").get("secret_env").is_none());
    // the orchestrator on the cheapest model
    let o = entry("orchestrator");
    assert_eq!(o["model"], "haiku", "{o}");
    // spaces (main, work, config), an orchestrator, and a built-in gardener
    let pulse: Value = serde_json::from_str(&b.ok(&["pulse"])).unwrap();
    let agents = pulse["waits"].as_array().unwrap();
    let watch = agents.iter().any(|a| a["label"] == "tidy-watch");
    assert_eq!(agents.len(), if watch { 3 } else { 2 }, "{pulse}");
    assert!(agents.iter().any(|a| a["label"] == "orchestrator" && a["body"] == "orchestrator"), "{pulse}");
    assert!(agents.iter().any(|a| a["label"] == "gardener" && a["body"] == "orchestrator"), "{pulse}");
    // step 6d: it may make spaces
    let map: Value = serde_json::from_str(&b.ok(&["map"])).unwrap();
    let orchestrator = map["agents"].as_array().unwrap().iter().find(|a| a["body"] == "orchestrator").unwrap().clone();
    assert!(orchestrator["grants"].as_array().unwrap().iter().any(|g| g["what"] == "space"), "{orchestrator}");
    // step 6d: on the starter's exact grants (a spawn grant limited to the worker bodies, with
    // scripts), the orchestrator makes a script body from the example `up` handed it
    let example = b.ok(&["query", "--in", "work", "--tag", "example", "--as", "ada"]);
    let referee = example.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| v["event"]["id"].as_str().map(String::from)).expect("the example is stored");
    if printed.contains("scripts are off") {
        b.ok(&["interpreter", "python", "/bin/sh"]);
    } else {
        assert!(b.ok(&["interpreter"]).contains("python"), "up declared the python it found");
    }
    let made = b.ok(&["spawn", "--script", &referee, "--interpreter", "python", "--seed", "{}", "--as", "orchestrator"]);
    assert!(made.contains(&referee), "{made}");
    // what `up` printed for the person names the example in words, not by its id
    assert!(!printed.contains(&referee) && (printed.contains("tagged \"script\"") || printed.contains("scripts are off")), "{printed}");
    let seed = b.ok(&["digest", "orchestrator"]);
    assert!(seed.contains(&referee) || printed.contains("scripts are off"), "the seed names the example: {seed}");
    let seed = b.ok(&["digest", "orchestrator"]);
    assert!(seed.contains("claude") && seed.contains("codex") && seed.contains("count"), "{seed}");
    assert!(seed.contains("(main): read, write") && seed.contains("(work): read, write"), "the two spaces: {seed}");
    // step 6c: the seed gives each space by its name and its id
    let id_of = |name: &str| seed.lines().find(|l| l.ends_with(&format!("({name}): read, write"))).unwrap().trim_start_matches("- ").split(' ').next().unwrap().to_string();
    assert!(seed.contains(&format!("main, whose id is {}", id_of("main"))) && seed.contains(&format!("work, whose id is {}", id_of("work"))), "{seed}");
    // no ceiling was set
    assert!(b.ok(&["ceiling"]).contains("\"ceiling\":null"), "{}", b.ok(&["ceiling"]));
    assert_eq!(serde_json::from_str::<Value>(b.ok(&["budget"]).trim()).unwrap()["budget"], 50_000_000);
    // in a folder that has a swarm, the starter's options are refused
    let (code, said) = b.run(&["up", "--sealed", "--read", link.to_str().unwrap()]);
    assert!(code == 1 && said.contains("has a swarm already"), "{said}");
}

#[test]
fn up_talks_from_the_terminal_and_prints_no_control_sequence() {
    let b = Bench::new("up-talk");
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let (mut node, reader, _) = up(&b, &["--as", "ada", "--acp", "--", fake, "greeter"], &[]);
    // the agent's greeting, with a cursor movement and a window title in it: printed bare
    let seen = until_line(&reader, "from the starter");
    assert!(!seen.contains('\u{1b}') && !seen.contains('\u{7}') && !seen.contains("pwned"), "{seen:?}");
    assert!(seen.contains("hello"), "{seen:?}");
    // the session that said it, as it ends
    let ended = until_line(&reader, "ended");
    assert!(!ended.contains('\u{1b}'), "{ended:?}");
    // a line typed is the person's, in main, mentioning the agent, and wakes it at once
    let mut stdin = node.0.stdin.take().unwrap();
    stdin.write_all(b"what is in this folder?\n").unwrap();
    until_line(&reader, "heard you, 1 mention(s)");
    let said = b.ok(&["query", "--in", "main", "--as", "ada"]);
    assert!(said.contains("what is in this folder?"), "{said}");
    drop(node);
    // `up` again in the same folder: the node and the same terminal
    let (mut node, reader, printed) = up(&b, &[], &[]);
    assert_eq!(printed, "");
    let mut stdin = node.0.stdin.take().unwrap();
    stdin.write_all(b"again\n").unwrap();
    until_line(&reader, "heard you");
    drop(node);
}

// ---------------------------------------------------------------- open by default, slice 1

#[test]
fn up_runs_agents_open_by_default_with_no_credential_and_no_outbox() {
    let b = Bench::new("up-open");
    std::fs::write(b.dir.join("Cargo.toml"), "[package]\n").unwrap();
    let (path, tools) = harnesses(&b, &["claude", "codex"]);
    // no credential is kept for either harness: open, installed is ready
    let out = b.command(&["up", "--make", "--as", "ada"]).env("PATH", &path).env("EKIP_TOOLS", &tools).output().unwrap();
    let (printed, said) = (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string());
    assert_eq!(out.status.code(), Some(0), "{printed}{said}");
    assert_eq!(said.matches("Agents run as you: your files, your sign-ins, your connectors. `--sealed` confines them.").count(), 1, "{said}");
    assert!(printed.contains("claude: ready, an open body") && printed.contains("codex: ready, an open body"), "{printed}");
    assert!(!printed.contains("no credential is kept"), "{printed}");
    for name in ["claude", "codex", "orchestrator"] {
        let e = b.entry(name);
        assert_eq!(e["habitat"], "open", "{name}: {e}");
        assert!(e.get("secret_env").is_none() && e.get("secret_files").is_none() && e.get("forget").is_none() && e.get("metered").is_none() && e.get("tools").is_none(), "{name}: {e}");
        assert!(e["env"].get("ENABLE_CLAUDEAI_MCP_SERVERS").is_none() && e["env"].get("DEFAULT_AUTH_REQUEST").is_none(), "{name}: {e}");
        // slice 2: the bodies workers are spawned on write, each in a worktree; the orchestrator reads
        assert_eq!(e.get("writes").is_some_and(|w| w == true), name != "orchestrator", "{name}: {e}");
    }
    // no outbox but the configuration outbox, and its kind is free: `holds` says holds bind sealed agents only
    let holds = b.ok(&["holds"]);
    assert!(holds.starts_with("Holds bind sealed agents only"), "{holds}");
    assert_eq!(holds.lines().filter(|l| l.starts_with("kind ")).count(), 1, "{holds}");
    assert!(holds.contains("kind configure free"), "{holds}");
    let seed = b.ok(&["digest", "orchestrator"]);
    assert!(seed.contains("may change it") && seed.contains("just asked in") && !seed.contains("/approve"), "{seed}");

    // share and join refuse it, and say how to seal it
    let (code, said) = b.run(&["share", "start", "--space", "work", "--as", "ada"]);
    assert!(code != 0 && said.contains("open bodies") && said.contains("--sealed") && said.contains("--allow-open-agents"), "{said}");
    let (code, said) = b.run(&["join", "http://127.0.0.1:9/j/someinvite#somesecret", "--as", "ada", "--once"]);
    assert!(code != 0 && said.contains("open bodies") && said.contains("ekip join"), "{said}");
    let (code, said) = b.run(&["join", "http://127.0.0.1:9/j/someinvite#somesecret", "--as", "ada", "--once", "--allow-open-agents"]);
    assert!(code != 0 && said.contains("WARNING") && said.contains("your sign-ins and keys"), "{said}");
}

#[test]
fn up_sealed_says_nothing_of_open_agents() {
    let b = Bench::new("up-sealed-quiet");
    let (path, tools) = harnesses(&b, &["claude"]);
    b.fed(&["secret", "set", "claude"], b"sk-ant-oat01-x").0.eq(&0).then_some(()).unwrap();
    let out = b.command(&["up", "--sealed", "--make", "--as", "ada"]).env("PATH", &path).env("EKIP_TOOLS", &tools).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(!said.contains("Agents run as you") && said.contains("live config"), "{said}");
    assert_eq!(b.entry("claude")["habitat"], "sealed");
    assert!(b.entry("claude").get("writes").is_none(), "a sealed starter marks no body as writing");
    assert!(!b.ok(&["holds"]).contains("Holds bind sealed agents only"));
}
