//! The binary, for what step 2b added to the command line: secrets, bodies that speak ACP, the
//! sandbox profile a body would get, and what a session left behind. `ekip serve` seals
//! habitats unless told otherwise, so the stand-in harness here runs sealed.
#![cfg(target_os = "macos")]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli2b-{name}-{}", std::process::id()));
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
    /// Run a command with something on its standard input.
    fn fed(&self, args: &[&str], input: &[u8]) -> (i32, String) {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    /// Run a command that should end by itself, and end it if it does not: `up` serves for
    /// as long as it is left to, and a test of what it refuses must not wait on that.
    fn run_bounded(&self, args: &[&str]) -> (i32, String) {
        let mut child = self.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(20) {
                child.kill().unwrap();
                child.wait().unwrap();
                return (-2, "it did not end by itself: it was refused nothing".to_string());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn serve(&self) -> Child {
        let mut child = self.command(&["serve", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.starts_with("serving http://127.0.0.1:"), "{line}");
        child
    }
    fn status(&self, key: &str) -> String {
        self.ok(&["status"]).lines().find_map(|l| l.strip_prefix(&format!("{key}: ")).map(String::from)).unwrap_or_default()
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
fn a_secret_is_kept_and_never_shown() {
    let b = Bench::new("secret");
    b.ok(&["init", "--as", "ada"]);
    // step 6b: for this swarm alone, with --swarm; the machine's is tested in cli6b
    let (code, out) = b.fed(&["secret", "set", "login", "--swarm"], b"sk-a-token-of-the-test\n");
    assert_eq!((code, out.as_str()), (0, ""), "setting a secret prints nothing");
    let listed = b.ok(&["secret"]);
    assert_eq!(listed.trim(), "login: 23 bytes, this swarm only");
    assert!(!b.ok(&["status"]).contains("sk-a-token"));
    // it is in the state folder, readable by its owner alone, and nowhere in the swarm's folder
    let kept = std::fs::read_dir(&b.state).unwrap().next().unwrap().unwrap().path().join("secrets").join("login");
    assert_eq!(std::fs::read(&kept).unwrap(), b"sk-a-token-of-the-test\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // nothing on standard input keeps nothing; a name that is a path is refused
    assert_eq!(b.fed(&["secret", "set", "empty"], b"\n").0, 1);
    assert_eq!(b.fed(&["secret", "set", "../outside"], b"x").0, 1);
    b.ok(&["secret", "rm", "login", "--swarm"]);
    assert_eq!(b.ok(&["secret"]), "");
}

#[test]
fn a_person_names_an_acp_body_reads_its_sandbox_and_sees_what_its_sessions_left() {
    let b = Bench::new("acp");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "wren", "--acp", "--model", "small", "--turns", "30", "--model-host", "localhost:1", "--", env!("CARGO_BIN_EXE_fake-acp"), "worker"]);
    let entry: Value = serde_json::from_str(b.ok(&["body", "wren"]).trim()).unwrap();
    assert_eq!((entry["acp"][1].clone(), entry["model"].clone(), entry["caps"]["turns"].clone(), entry["model_hosts"][0].clone()), ("worker".into(), "small".into(), 30.into(), "localhost:1".into()));
    // a harness's entry needs its adapter, and says how to get it when it is not there
    let (code, out) = b.run(&["body", "claude", "--harness", "claude"]);
    assert!(code == 1 && (out.contains("harness install") || out.contains("on your PATH")), "{out}");
    assert!(b.ok(&["harness"]).contains("not installed"));

    // the profile a session of the body would run under: deny by default, the keys never
    let profile = b.ok(&["seal", "wren"]);
    let mut habitats = b.state.clone().into_os_string();
    habitats.push("-habitats");
    assert!(!PathBuf::from(&habitats).exists(), "looking at a profile made a folder (the review of step 2b, F12)");
    assert!(profile.starts_with("(version 1)\n(deny default)\n"), "{profile}");
    let state = b.state.canonicalize().unwrap();
    assert!(profile.lines().last().unwrap().starts_with("(deny ") && profile.lines().last().unwrap().contains(state.to_str().unwrap()), "{profile}");

    let mut node = b.serve();
    b.ok(&["spawn", "--seed", "acknowledge whoever mentions you", "--body", "wren", "--name", "wren", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let listed = b.ok(&["sessions"]);
    assert!(listed.contains("wren ended") && listed.contains("turns 2") && listed.contains("reported_tokens 1700"), "{listed}");
    let session: Value = serde_json::from_str(b.ok(&["sessions", "--json"]).trim()).unwrap();
    let wake = session["session"]["wake"].as_str().unwrap();
    let trace: Value = serde_json::from_str(&b.ok(&["trace", &wake[..12]])).unwrap();
    assert_eq!(trace["reported"]["updates"][0]["content"]["text"], "I am awake. I will do my part.");
    assert_eq!((trace["reported"]["stop"].clone(), trace["observed"]["how"].clone()), (json!("end_turn"), json!("ended")));
    // the habitat is beside the state folder, not in the swarm's
    assert!(!b.dir.join(".ekip").join("habitats").exists());
    let mut habitats = b.state.clone().into_os_string();
    habitats.push("-habitats");
    assert!(PathBuf::from(habitats).is_dir());

    node.kill().unwrap();
    node.wait().unwrap();
    assert!(b.ok(&["verify"]).contains("every line of every file is a valid event"));
}

/// A folder of the test's own with what an entry for a harness needs to be written: an adapter
/// where the tools are kept, a node in a prefix of its own, and a harness's program.
struct Installed {
    tools: PathBuf,
    node: PathBuf,
    prefix: PathBuf,
}

fn installed(b: &Bench, adapter: &str) -> Installed {
    let base = b.dir.parent().unwrap().to_path_buf();
    let (tools, prefix) = (base.join("tools"), base.join("prefix"));
    let entry = tools.join("node_modules").join("@agentclientprotocol").join(adapter).join("dist");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("index.js"), "").unwrap();
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::create_dir_all(prefix.join("etc")).unwrap();
    std::fs::write(prefix.join("bin").join("node"), "").unwrap();
    std::fs::write(prefix.join("etc").join("npmrc"), "//registry/:_authToken=not-for-a-body").unwrap();
    Installed { tools, node: prefix.join("bin").join("node"), prefix }
}

#[test]
fn f7_an_entry_for_a_harness_lets_it_read_its_own_package_and_one_node_and_no_folder_around_them() {
    let b = Bench::new("f7");
    b.ok(&["init", "--as", "ada"]);
    let i = installed(&b, "claude-agent-acp");
    let base = b.dir.parent().unwrap().canonicalize().unwrap();
    // the harness as npm installs it: a program inside a package
    let package = base.join("prefix").join("lib").join("node_modules").join("claude-code");
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::write(package.join("package.json"), "{}").unwrap();
    std::fs::write(package.join("bin").join("claude"), "").unwrap();
    let run = |cli: &std::path::Path| {
        let out = b.command(&["body", "claude", "--harness", "claude", "--node", i.node.to_str().unwrap(), "--cli", cli.to_str().unwrap()]).env("EKIP_TOOLS", &i.tools).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_str::<Value>(b.ok(&["body", "claude"]).trim()).unwrap()
    };
    let entry = run(&package.join("bin").join("claude"));
    let read: Vec<PathBuf> = entry["read"].as_array().unwrap().iter().map(|p| PathBuf::from(p.as_str().unwrap())).collect();
    assert_eq!(read, [base.join("tools").join("node_modules"), base.join("prefix").join("bin").join("node"), package.clone()]);
    let prefix = i.prefix.canonicalize().unwrap();
    assert!(!read.contains(&prefix) && !read.iter().any(|root| prefix.join("etc").join("npmrc").starts_with(root)), "node's whole prefix, settings and all, is not a body's to read");
    assert_eq!(entry["tools"], json!(["Bash", "Read", "Edit", "Write"]), "and the harness's own tools are in the entry");
    assert_eq!(entry["caps"], json!({ "turns": 1000, "ms": 1_800_000 }), "a thousand turns as a backstop, half an hour of silence: a build and its tests fit");

    // the harness as a bare program in a folder of programs: that one file, not the folder
    let shared = base.join("local").join("bin");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("claude"), "").unwrap();
    std::fs::write(shared.join("my-script"), "TOKEN=not-for-a-body").unwrap();
    let entry = run(&shared.join("claude"));
    assert_eq!(entry["read"][2], json!(shared.join("claude")), "{entry}");
}

#[test]
fn f7_and_f12_a_mistake_in_an_entry_is_said_when_it_is_written() {
    let b = Bench::new("f12-entry");
    b.ok(&["init", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let home = std::env::var("HOME").unwrap();
    for (what, args) in [
        ("a folder everything is installed in", vec!["--read", "/usr/local"]),
        ("the root", vec!["--read", "/"]),
        ("the home folder", vec!["--read", home.as_str()]),
        ("a folder of programs", vec!["--read", "/usr/bin"]),
        ("the temporary folder everyone shares, by its link", vec!["--read", "/tmp"]),
        ("the same by its resolved name", vec!["--read", "/private/tmp"]),
        ("what /var is a link to", vec!["--read", "/var"]),
        ("a folder that is not there", vec!["--read", "/nowhere/at/all"]),
        ("a host that is an address of a page", vec!["--model-host", "https://api.example.com/v1"]),
        ("a host with a pattern", vec!["--other-host", "*.example.com"]),
        ("a secret file outside the habitat", vec!["--secret-file", "../auth.json=login"]),
    ] {
        let mut full = vec!["body", "x", "--acp"];
        full.extend(args);
        full.extend(["--", fake, "worker"]);
        let (code, out) = b.run(&full);
        assert_eq!(code, 1, "{what} was taken: {out}");
    }
    // a program that is not named by its full path, or is not there
    assert_eq!(b.run(&["body", "x", "--acp", "--", "fake-acp", "worker"]).0, 1);
    assert_eq!(b.run(&["body", "x", "--", "/nowhere/program"]).0, 1);
    assert_eq!(b.ok(&["body"]), "", "nothing was written");
    // and one that is right is taken
    b.ok(&["body", "x", "--acp", "--model-host", "api.example.com", "--other-host", "[::1]:8080", "--tool", "Bash", "--forget", ".cache/login", "--", fake, "worker"]);
}

#[test]
fn codex_is_handed_an_api_key_unless_the_owners_own_sign_in_is_asked_for_by_name() {
    let b = Bench::new("codex-entry");
    b.ok(&["init", "--as", "ada"]);
    let i = installed(&b, "codex-acp");
    let cli = b.dir.parent().unwrap().join("codex");
    std::fs::write(&cli, "").unwrap();
    let write = |more: &[&str]| {
        let mut args = vec!["body", "codex", "--harness", "codex", "--node", i.node.to_str().unwrap(), "--cli", cli.to_str().unwrap()];
        args.extend(more);
        let out = b.command(&args).env("EKIP_TOOLS", &i.tools).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        (serde_json::from_str::<Value>(b.ok(&["body", "codex"]).trim()).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (entry, said) = write(&[]);
    assert_eq!((entry["secret_env"].clone(), entry["model_hosts"].clone(), entry["forget"].clone()), (json!({ "OPENAI_API_KEY": "openai" }), json!(["api.openai.com"]), json!([".codex/auth.json"])));
    assert!(entry.get("secret_files").is_none() && said.is_empty(), "{said}");
    assert_eq!(entry["caps"]["ms"], 1_800_000);
    assert_eq!(entry["env"]["DEFAULT_AUTH_REQUEST"], r#"{"methodId":"api-key"}"#);
    let config: Value = serde_json::from_str(entry["env"]["CODEX_CONFIG"].as_str().unwrap()).unwrap();
    assert_eq!((config["web_search"].clone(), config["features"]["apps"].clone()), (json!("disabled"), json!(false)));

    let (entry, said) = write(&["--codex-main-sign-in"]);
    assert_eq!((entry["secret_files"].clone(), entry["model_hosts"].clone()), (json!({ ".codex/auth.json": "codex" }), json!(["chatgpt.com"])));
    assert!(entry.get("secret_env").is_none() && entry["env"].get("DEFAULT_AUTH_REQUEST").is_none());
    assert!(said.contains("not a credential for the model only") && said.contains("refresh token"), "the warning is printed when the entry is written: {said}");
}

#[test]
fn f11_a_person_can_check_that_a_body_is_what_its_entry_says() {
    let b = Bench::new("check");
    b.ok(&["init", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["body", "good", "--acp", "--model", "small", "--", fake, "worker"]);
    let said = b.ok(&["body", "good", "--check"]);
    assert!(said.contains("started in its habitat and answered: fake-acp") && said.contains("on the model its entry names: small") && said.contains("lists no tools"), "{said}");

    // a model the harness does not offer
    b.ok(&["body", "wrong-model", "--acp", "--model", "enormous", "--", fake, "worker"]);
    let (code, said) = b.run(&["body", "wrong-model", "--check"]);
    assert!(code == 1 && said.contains("FAILED: a session opens on \"default\", and its entry names \"enormous\""), "{said}");

    // a harness that says which tools it has, and has one its entry does not allow
    let all = b.state.join(std::fs::read_dir(&b.state).unwrap().next().unwrap().unwrap().file_name()).join("bodies.json");
    let mut bodies: Value = serde_json::from_str(&std::fs::read_to_string(&all).unwrap()).unwrap();
    bodies["tells"] = json!({ "acp": [fake, "announces"], "env": {}, "harness": "claude", "tools": ["Bash", "Read"] });
    bodies["mute"] = json!({ "acp": [fake, "mute"], "env": {}, "caps": { "start_ms": 300 } });
    std::fs::write(&all, bodies.to_string()).unwrap();
    let (code, said) = b.run(&["body", "tells", "--check"]);
    assert!(code == 1 && said.contains("it says it has these tools: Bash, Read, WebSearch, mcp__ekip__emit") && said.contains("FAILED: its entry does not allow WebSearch"), "{said}");
    // and one that does not get as far as answering: the check says where it stopped
    let (code, said) = b.run(&["body", "mute", "--check"]);
    assert!(code == 1 && said.contains("FAILED at initialize"), "{said}");
    // a secret its entry names and nobody kept is said, and the check goes on
    b.ok(&["body", "keyed", "--acp", "--secret-env", "LOGIN=nobody-kept-this", "--", fake, "worker"]);
    assert!(b.ok(&["body", "keyed", "--check"]).contains("no secret named \"nobody-kept-this\" is kept: going on without it"));
}

#[test]
fn a_check_of_a_body_whose_model_goes_through_the_proxy_gives_it_a_stand_in() {
    // step 6b: `check_body` handed secrets but started no model proxy, so a metered body was
    // checked with `{stand_in}` and `{model_proxy}` as they are written in its entry
    let b = Bench::new("check-metered");
    b.ok(&["init", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    assert_eq!(b.fed(&["secret", "set", "model-key", "--swarm"], b"sk-a-model-key-of-the-test-0123456789\n").0, 0);
    let all = b.state.join(std::fs::read_dir(&b.state).unwrap().next().unwrap().unwrap().file_name()).join("bodies.json");
    // a harness that prints its login and falls over: what it prints is what it was given.
    // The model is never called: the check opens no prompt, and this one does not get that far
    let route = json!({ "provider": "anthropic", "upstream": "http://127.0.0.1:9", "secret": "model-key", "header": "x-api-key" });
    let bodies = json!({ "metered": { "acp": [fake, "blabs"], "env": { "MODEL_LOGIN": "{stand_in}", "BASE": "{model_proxy}" }, "metered": route } });
    std::fs::write(&all, bodies.to_string()).unwrap();
    let (code, said) = b.run(&["body", "metered", "--check"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("its model goes through the proxy, on port") && said.contains("fatal: bad login ekip-stand-in-"), "{said}");
    assert!(!said.contains("{stand_in}") && !said.contains("sk-a-model-key-of-the-test"), "{said}");
}

#[test]
fn r2_f5_a_check_shows_no_credential_and_leaves_none_behind() {
    // the second review of step 2b, R2-F5
    let b = Bench::new("r2f5");
    b.ok(&["init", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    assert_eq!(b.fed(&["secret", "set", "login", "--swarm"], b"sk-a-token-of-the-test-0123456789\n").0, 0);
    assert_eq!(b.fed(&["secret", "set", "sign-in", "--swarm"], b"{\"tokens\":{\"refresh_token\":\"rt-a-refresh-token-of-the-test\"}}").0, 0);
    let all = b.state.join(std::fs::read_dir(&b.state).unwrap().next().unwrap().unwrap().file_name()).join("bodies.json");
    // a harness that prints what it was handed and falls over; and one whose second secret
    // file cannot be written, since its path runs through the first
    let bodies = json!({
        "blabs": { "acp": [fake, "blabs"], "env": {}, "secret_env": { "MODEL_LOGIN": "login" } },
        "partial": { "acp": [fake, "worker"], "env": {}, "secret_files": { "a/one": "sign-in", "a/one/two": "sign-in" } },
    });
    std::fs::write(&all, bodies.to_string()).unwrap();
    let (code, said) = b.run(&["body", "blabs", "--check"]);
    assert!(code == 1 && said.contains("last words") && said.contains("fatal: bad login ["), "{said}");
    assert!(!said.contains("sk-a-token-of-the-test"), "the check printed a credential: {said}");

    let (code, said) = b.run(&["body", "partial", "--check"]);
    assert_eq!(code, 1, "{said}");
    let mut habitats = b.state.clone().into_os_string();
    habitats.push("-habitats");
    let left: Vec<PathBuf> = walk(&PathBuf::from(habitats)).into_iter().filter(|p| std::fs::read(p).is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains("rt-a-refresh-token"))).collect();
    assert!(left.is_empty(), "a secret file written before the one that failed was left: {left:?}");
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => out.extend(walk(&path)),
            Ok(meta) if meta.is_file() => out.push(path),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------- step 3a

#[test]
fn step_3a_a_person_names_a_bridged_body_and_wakes_its_agent_by_hand() {
    let b = Bench::new("3a");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    // a harness that takes MCP servers as programs only: its entry names the bridge, which
    // is the program beside this one, by its full path
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    b.ok(&["body", "quiet", "--acp", "--bridge", "--", fake, "asks", "stdio"]);
    let entry: Value = serde_json::from_str(b.ok(&["body", "quiet"]).trim()).unwrap();
    let bridge = PathBuf::from(env!("CARGO_BIN_EXE_ekip-bridge")).canonicalize().unwrap();
    assert_eq!(PathBuf::from(entry["bridge"].as_str().unwrap()), bridge);
    // a sealed session of it may read and run the bridge, and the check says how it reaches the kernel
    assert!(b.ok(&["seal", "quiet"]).contains(bridge.to_str().unwrap()));
    assert!(b.ok(&["body", "quiet", "--check"]).contains("it takes no MCP server over HTTP: its sessions reach the kernel through"));
    // the same harness with no bridge in its entry is told what it lacks
    b.ok(&["body", "bare", "--acp", "--", fake, "asks", "stdio"]);
    let (code, said) = b.run(&["body", "bare", "--check"]);
    assert!(code == 1 && said.contains("--bridge"), "{said}");

    let mut node = b.serve();
    b.ok(&["spawn", "--seed", "answer", "--body", "quiet", "--name", "quin", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    // it ended with nothing armed. A person wakes it, by its name, with a line; and again with none
    let woke = b.ok(&["wake", "quin", "say it again", "--as", "ada"]);
    until("the second session", || b.status("sessions") == "2" && b.status("sessions open") == "0");
    let found: Value = serde_json::from_str(b.ok(&["fetch", woke.trim(), "--as", "ada"]).trim()).unwrap();
    assert_eq!((found["origin"].clone(), found["event"]["body"].clone()), (json!("person"), json!("say it again")));
    assert!(found["event"]["tags"][0].as_str().unwrap().starts_with('@'));
    b.ok(&["wake", "quin", "--in", "board", "--as", "ada"]);
    until("the third session", || b.status("sessions") == "3" && b.status("sessions open") == "0");
    // an agent cannot wake another this way
    let (code, said) = b.run(&["wake", "quin", "--as", "quin"]);
    assert!(code == 1 && said.contains("only a person"), "{said}");

    node.kill().unwrap();
    node.wait().unwrap();
    assert!(b.ok(&["verify"]).contains("every line of every file is a valid event"));
}

#[test]
fn step_3a_an_entry_for_antigravity_names_one_program_one_host_one_key_the_bridge_and_that_it_listens() {
    let b = Bench::new("3a-agy");
    b.ok(&["init", "--as", "ada"]);
    // a program standing in for `agy`: an entry is written from where it is, and never runs it
    let agy = b.dir.parent().unwrap().join("agy-home").join("agy");
    std::fs::create_dir_all(agy.parent().unwrap()).unwrap();
    std::fs::write(&agy, "#!/bin/sh\n").unwrap();
    let (code, said) = b.run(&["body", "rev", "--harness", "agy", "--cli", agy.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    // writing it says what it opens
    assert!(said.contains("listen on ports of this machine's loopback address"), "{said}");
    let entry: Value = serde_json::from_str(b.ok(&["body", "rev"]).trim()).unwrap();
    let agy = agy.canonicalize().unwrap();
    assert_eq!(entry["acp"], json!([agy, "acp", "--disable-telemetry"]));
    assert_eq!((entry["harness"].clone(), entry["listen"].clone()), (json!("agy"), json!(true)));
    // one credential, for the model, as a variable; one host; the one program to read; the bridge
    assert_eq!(entry["secret_env"], json!({ "GEMINI_API_KEY": "gemini" }));
    assert!(entry.get("secret_files").is_none(), "no sign-in file of the owner's account");
    assert_eq!(entry["caps"]["ms"], 1_800_000);
    assert_eq!(entry["model_hosts"], json!(["generativelanguage.googleapis.com"]));
    assert_eq!(entry["read"], json!([agy]));
    assert_eq!(PathBuf::from(entry["bridge"].as_str().unwrap()), PathBuf::from(env!("CARGO_BIN_EXE_ekip-bridge")).canonicalize().unwrap());
    // the profile: it may listen, and the only ports it connects to are the two it is given
    let profile = b.ok(&["seal", "rev"]);
    assert!(profile.contains("(allow network-bind (local ip \"localhost:*\"))") && profile.contains("(allow network-inbound (local ip \"localhost:*\"))"), "{profile}");
    assert_eq!(profile.matches("network-outbound").count(), 2, "{profile}");
    assert!(!profile.contains("(remote ip"), "{profile}");
    // and a body whose entry does not say so cannot
    b.ok(&["body", "plain", "--acp", "--", env!("CARGO_BIN_EXE_fake-acp"), "worker"]);
    assert!(!b.ok(&["seal", "plain"]).contains("network-bind"));
}

#[test]
fn step_3a_what_did_not_happen_is_said_and_an_agents_folder_is_found() {
    let b = Bench::new("3a-seen");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    // one harness that answers on the board and arms nothing, and one that ends a turn in
    // which its model could not be called as a turn that finished
    b.ok(&["body", "asks", "--acp", "--", fake, "asks"]);
    b.ok(&["body", "empty", "--acp", "--", fake, "empty"]);
    let mut node = b.serve();
    for name in ["asks", "empty"] {
        b.ok(&["spawn", "--seed", "answer", "--body", name, "--name", name, "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    }
    until("both sessions", || b.status("sessions") == "2" && b.status("sessions open") == "0");

    let listed = b.ok(&["sessions"]);
    let after = |name: &str| listed.lines().skip_while(|line| !line.contains(&format!(" {name} ended"))).nth(1).unwrap_or_else(|| panic!("{listed}")).trim().to_string();
    assert_eq!(after("asks"), "left 1 event, 0 journal entries, nothing armed");
    let empty = after("empty");
    assert!(empty.starts_with("LEFT NOTHING") && empty.contains("an empty context (0 of 1048576 tokens)") && empty.contains("no model read the prompt"), "{empty}");
    let json: Vec<Value> = b.ok(&["sessions", "--json"]).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(json.iter().find(|s| s["name"] == "asks").unwrap()["session"]["left"], json!({ "events": 1, "journal": 0, "armed": 0 }));
    // nothing can happen now, and status says so in one line, with who waits for what
    let status = b.ok(&["status"]);
    let line = status.lines().find(|line| line.starts_with("nothing can happen")).unwrap_or_else(|| panic!("{status}"));
    assert!(line.contains("asks armed nothing") && line.contains("empty armed nothing") && line.contains("wake"), "{line}");
    assert_eq!(status.lines().filter(|line| line.starts_with("nothing can happen")).count(), 1);

    // where an agent's folder is, for a person who has to put something there
    let folder = PathBuf::from(b.ok(&["habitat", "asks"]).trim());
    assert!(folder.join("session-new.json").is_file(), "{}", folder.display());
    let (code, said) = b.run(&["habitat", "nobody"]);
    assert_eq!(code, 1, "{said}");

    // a person wakes one: something can happen, and the line is gone while it does
    b.ok(&["wake", "asks", "--as", "ada"]);
    until("the third session", || b.status("sessions") == "3" && b.status("sessions open") == "0");
    node.kill().unwrap();
    node.wait().unwrap();
}

#[test]
fn step_3a_a_person_undoes_an_event_and_a_spawn_from_the_command_line() {
    let b = Bench::new("3a-undo");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["space", "board", "--as", "ada"]);
    b.ok(&["body", "asks", "--acp", "--", env!("CARGO_BIN_EXE_fake-acp"), "asks"]);
    let mut node = b.serve();
    b.ok(&["spawn", "--seed", "answer", "--body", "asks", "--name", "quin", "--grant", "read:board", "--grant", "write:board", "--as", "ada"]);
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let listed = |extra: &[&str]| -> Vec<Value> {
        let mut args = vec!["query", "--in", "board", "--tag", "answered", "--as", "ada"];
        args.extend(extra);
        b.ok(&args).lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).filter(|v| v.get("event").is_some()).collect()
    };
    let said = listed(&[])[0]["event"]["id"].as_str().unwrap().to_string();

    // an agent's event: taken back by its id, kept in the log, left out unless asked for
    let record = b.ok(&["undo", &said, "--as", "ada"]);
    assert_eq!(record.trim().len(), 64);
    assert!(listed(&[]).is_empty());
    let asked = listed(&["--undone"]);
    assert_eq!((asked.len(), asked[0]["undone"]["id"].clone()), (1, json!(record.trim())));
    assert!(b.ok(&["status"]).contains(&format!("undone event {said} by ada")));
    // an agent does not undo, and nothing is undone twice
    let (code, out) = b.run(&["undo", &said, "--as", "quin"]);
    assert!(code == 1 && out.contains("only a person"), "{out}");
    let (code, out) = b.run(&["undo", &said, "--as", "ada"]);
    assert!(code == 1 && out.contains("already undone"), "{out}");

    // a spawn: by the agent's name. It is woken no more
    b.ok(&["undo", "quin", "--as", "ada"]);
    let status = b.ok(&["status"]);
    assert!(status.lines().any(|line| line.starts_with("undone spawn ") && line.contains(" by ada")), "{status}");
    assert_eq!(b.status("agents"), "0");
    let (code, out) = b.run(&["wake", "quin", "--as", "ada"]);
    assert_eq!(code, 1, "{out}");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(b.status("sessions"), "1");
    node.kill().unwrap();
    node.wait().unwrap();
    assert!(b.ok(&["verify"]).contains("every line of every file is a valid event"));
}

/// `ekip up`, left running: what it printed before it began to serve, and the node. Whoever
/// calls this ends the node and waits for it.
#[allow(clippy::zombie_processes)]
fn up(b: &Bench, args: &[&str]) -> (Child, String) {
    let mut all = vec!["up", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
    all.extend(args);
    let mut child = b.command(&all).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut printed = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            let _ = child.kill();
            let _ = child.wait();
            panic!("it ended before it served: {printed}");
        }
        if line.starts_with("serving http://127.0.0.1:") {
            return (child, printed);
        }
        printed += &line;
    }
}

#[test]
fn step_3a_up_in_a_folder_with_no_swarm_makes_one_and_wakes_one_agent_that_says_what_is_here() {
    let b = Bench::new("3a-up");
    // a project, with something an agent should not read
    std::fs::write(b.dir.join("README.md"), "# A project\n").unwrap();
    std::fs::write(b.dir.join(".env"), "API_KEY=never-on-the-board\n").unwrap();
    std::fs::create_dir_all(b.dir.join("deploy")).unwrap();
    std::fs::write(b.dir.join("deploy/prod.pem"), "-----BEGIN PRIVATE KEY-----\n").unwrap();
    let fake = env!("CARGO_BIN_EXE_fake-acp");

    // energy is a later step: asked for, it is refused, and nothing is made
    let (code, said) = b.run_bounded(&["up", "--energy", "40/day", "--acp", "--", fake, "explorer"]);
    assert!(code == 1 && said.contains("energy is not built yet"), "{said}");
    assert!(!b.dir.join(".ekip").exists());

    let (mut node, printed) = up(&b, &["--as", "ada", "--acp", "--", fake, "explorer"]);
    // said before the agent starts: what it may read, and what is kept from it, by name and here
    assert!(printed.contains("first light in ") && printed.contains("write nothing in it"), "{printed}");
    assert!(printed.contains(".env and .env.*") && printed.contains("no guarantee"), "{printed}");
    assert!(printed.contains("of those, here now: .env, deploy/prod.pem"), "{printed}");
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");

    // one agent, one note, in the space the swarm began with
    let found: Vec<Value> = b.ok(&["query", "--in", "main", "--tag", "first-light", "--as", "ada"]).lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).filter(|v| v.get("event").is_some()).collect();
    assert_eq!(found.len(), 1);
    let note: Value = serde_json::from_str(found[0]["event"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(PathBuf::from(note["folder"].as_str().unwrap()), b.dir.canonicalize().unwrap());
    assert_eq!(note["holds"], json!([".ekip", ".env", "README.md", "deploy"]));
    // it read the folder, and not what is private there, not the swarm's own folder; it wrote nothing
    assert_eq!((note["read the readme"].clone(), note["read .env"].clone(), note["read the swarm"].clone(), note["wrote"].clone()), (json!(true), json!(false), json!(false), json!(false)));
    assert!(!b.dir.join("left-by-the-agent.txt").exists());
    assert_eq!((b.status("agents").as_str(), b.status("persons").as_str()), ("1", "1"));
    let listed = b.ok(&["sessions"]);
    assert!(listed.contains("first ended") && listed.contains("left 1 event, 1 journal entry, nothing armed"), "{listed}");
    // the entry it runs on names the folder, and its profile reads it and denies what is private
    let entry: Value = serde_json::from_str(b.ok(&["body", "first"]).trim()).unwrap();
    assert_eq!(PathBuf::from(entry["project"].as_str().unwrap()), b.dir.canonicalize().unwrap());
    assert!(b.ok(&["seal", "first"]).contains("\\.[eE][nN][vV]("));
    // a person answers it, and it wakes
    b.ok(&["wake", "first", "this is a test project", "--as", "ada"]);
    until("the second session", || b.status("sessions") == "2" && b.status("sessions open") == "0");
    node.kill().unwrap();
    node.wait().unwrap();

    // in a folder that has a swarm, `up` is `serve`: it makes nothing, and takes no body
    let (code, said) = b.run_bounded(&["up", "--sealed", "--acp", "--", fake, "explorer"]);
    assert!(code == 1 && said.contains("has a swarm already"), "{said}");
    let (mut node, printed) = up(&b, &[]);
    assert_eq!(printed, "");
    b.ok(&["wake", "first", "--as", "ada"]);
    until("a third session, on the node that `up` started", || b.status("sessions") == "3" && b.status("sessions open") == "0");
    assert_eq!(b.status("agents"), "1");
    node.kill().unwrap();
    node.wait().unwrap();
}

#[test]
fn step_3a_up_refuses_a_folder_an_agent_should_not_read_and_says_so_of_an_empty_one() {
    // A folder that is wide by the rule there is: here one named `bin`, of the test's own,
    // so that a test that fails makes nothing anywhere else. Refused, and nothing made there.
    // (That a home folder and a temporary folder are wide is tested where the rule is.)
    let w = Bench::new("3a-up-wide");
    let wide = w.dir.join("bin");
    std::fs::create_dir_all(&wide).unwrap();
    let (code, said) = w.run_bounded(&["--dir", wide.to_str().unwrap(), "up", "--sealed", "--acp", "--", env!("CARGO_BIN_EXE_fake-acp"), "explorer"]);
    assert!(code == 1 && said.contains("not a folder to start in"), "{said}");
    assert!(!wide.join(".ekip").exists());

    // an empty folder: the agent says that it is empty
    let b = Bench::new("3a-up-empty");
    let (mut node, printed) = up(&b, &["--as", "ada", "--acp", "--", env!("CARGO_BIN_EXE_fake-acp"), "explorer"]);
    assert!(printed.contains("of those, here now: none"), "{printed}");
    until("the first session", || b.status("sessions") == "1" && b.status("sessions open") == "0");
    let found: Vec<Value> = b.ok(&["query", "--in", "main", "--tag", "first-light", "--as", "ada"]).lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).filter(|v| v.get("event").is_some()).collect();
    let note: Value = serde_json::from_str(found[0]["event"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(note["empty"], true);
    node.kill().unwrap();
    node.wait().unwrap();
}

#[test]
fn step4_metered_moves_each_harness_credential_to_the_proxy_and_gives_the_session_a_stand_in() {
    let b = Bench::new("metered-entry");
    b.ok(&["init", "--as", "ada"]);
    let claude = installed(&b, "claude-agent-acp");
    installed(&b, "codex-acp");
    let cli = b.dir.parent().unwrap().join("harness");
    std::fs::write(&cli, "").unwrap();
    let write = |harness: &str, more: &[&str]| {
        let mut args = vec!["body", harness, "--harness", harness, "--node", claude.node.to_str().unwrap(), "--cli", cli.to_str().unwrap(), "--metered"];
        if harness == "agy" {
            args.drain(4..6);
        }
        args.extend(more);
        let out = b.command(&args).env("EKIP_TOOLS", &claude.tools).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let entry = |name: &str| serde_json::from_str::<Value>(b.ok(&["body", name]).trim()).unwrap();
    for (harness, variable, secret, header, base) in [
        ("claude", "CLAUDE_CODE_OAUTH_TOKEN", "claude", "authorization", "ANTHROPIC_BASE_URL"),
        ("codex", "OPENAI_API_KEY", "openai", "authorization", "CODEX_CONFIG"),
        ("agy", "GEMINI_API_KEY", "gemini", "x-goog-api-key", "GOOGLE_GEMINI_BASE_URL"),
    ] {
        let (ok, said) = write(harness, &[]);
        assert!(ok, "{harness}: {said}");
        let e = entry(harness);
        assert!(e.get("secret_env").is_none(), "{harness}: the session is handed no secret: {e}");
        assert!(e.get("model_hosts").is_none(), "{harness}: and no tunnel to its model");
        assert_eq!(e["env"][variable], "{stand_in}");
        assert!(e["env"][base].as_str().unwrap().contains("{model_proxy}"), "{harness}: {e}");
        assert_eq!((e["metered"]["secret"].clone(), e["metered"]["header"].clone()), (json!(secret), json!(header)));
        assert!(e["metered"]["upstream"].as_str().unwrap().starts_with("https://"));
    }
    let config: Value = serde_json::from_str(entry("codex")["env"]["CODEX_CONFIG"].as_str().unwrap()).unwrap();
    assert_eq!(config["openai_base_url"], "{model_proxy}/v1");
    assert_eq!(config["web_search"], "disabled", "the rest of its configuration is kept");
    // the owner's own Codex sign-in is not routed
    let (ok, _) = write("codex", &["--codex-main-sign-in"]);
    assert!(!ok);
}
