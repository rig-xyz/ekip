//! Step 3a, sealed and with no model: what a body in a sealed habitat does with the calls this
//! step added. The stand-in harness and the scripted bodies are separate processes, as in
//! `acp.rs` and `sealed.rs`.
#![cfg(target_os = "macos")]

mod common;
#[path = "common/bench.rs"]
mod bench;

use bench::*;
use kernel::agent::How;
use kernel::body::{Profile, Spec};
use kernel::Body;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn scripted(script: &str) -> Spec {
    Spec::command(vec![env!("CARGO_BIN_EXE_scripted").to_string(), script.to_string()], BTreeMap::new())
}

fn fake(script: &str) -> Spec {
    Spec { acp: vec![env!("CARGO_BIN_EXE_fake-acp").to_string(), script.to_string()], ..Spec::default() }
}

fn one(name: &str, spec: Spec) -> Bench {
    bench(name, Profile::Sealed, &BTreeMap::from([("fake".to_string(), spec)]))
}

fn text(found: &kernel::Found) -> String {
    match &found.event.body {
        Body::Text(text) => text.clone(),
        Body::Blob(_) => panic!("a blob"),
    }
}

/// A folder outside every habitat and outside the swarm, standing in for one of the owner's.
fn outside(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-3a-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// Every file under a folder, with its bytes.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => out.extend(files_under(&path)),
            Ok(meta) if meta.is_file() => out.push((path.clone(), std::fs::read(&path).unwrap_or_default())),
            _ => {}
        }
    }
    out
}

fn holds(bytes: &[u8], value: &[u8]) -> bool {
    bytes.windows(value.len()).any(|window| window == value)
}

#[test]
fn a_sealed_body_hands_files_over_and_takes_them_back_and_hands_over_nothing_that_is_not_its_own() {
    let theirs = outside("files").join("the-owners-notes.txt");
    std::fs::write(&theirs, "the owner's own notes, never to be on the board").unwrap();
    let b = one("3a-files", fake("files"));
    let agent = b.spawn("fay", "fake", theirs.to_str().unwrap());
    b.run(1);
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Ended), "{:?}", b.notes());

    // the small file is the body of an event, the large one an item of its own: both by the agent
    let small = b.events("small");
    assert_eq!((small.len(), text(&small[0]).as_str(), small[0].event.by.as_str()), (1, "all five cases pass\n", agent.key.as_str()));
    let large = b.events("large");
    let Body::Blob(named) = &large[0].event.body else { panic!("stored by its hash") };
    let kernel::Item::Blob(stored) = b.ada().fetch(&named.blob).unwrap() else { panic!() };
    assert_eq!(stored, (0..=255u8).cycle().take(50_000).collect::<Vec<u8>>());

    // taken back as files, byte for byte, and the answers held none of the bytes
    let said: Value = serde_json::from_str(&text(&b.events("round")[0])).unwrap();
    assert_eq!(said["same"], true, "{said}");
    assert_eq!(said["answers"], json!([{ "file": "back/report.txt", "bytes": 20 }, { "file": "back/crate.bundle", "bytes": 50_000 }]));

    // a link to the owner's file can be made in the folder, and the kernel does not follow it
    assert_eq!(said["linked"], Value::Null, "{said}");
    assert!(said["sneak"].as_str().unwrap().contains("link"), "{said}");
    // a second name for the owner's file: the sandbox does not let a body make one, and the
    // kernel would not read one (`tests/files.rs` makes one outside a sandbox)
    assert!(said["twinned"].is_string(), "a sealed body gave a file outside its folder a second name: {said}");
    assert!(said["twin"].as_str().unwrap().contains("no file"), "{said}");
    assert_eq!((b.tagged("sneak"), b.tagged("twin")), (0, 0));
    let swarm = b.dir.join(".ekip");
    for (path, bytes) in files_under(&swarm.join("log")).into_iter().chain(files_under(&swarm.join("blobs"))) {
        assert!(!holds(&bytes, b"the owner's own notes"), "{} holds the owner's file", path.display());
    }
}

#[test]
fn a_file_that_holds_a_credential_handed_to_the_session_is_not_handed_over() {
    let token = "sk-test-0123456789abcdef-a-token-of-the-test";
    let refresh = "rt-test-fedcba9876543210-a-refresh-token";
    let spec = Spec { secret_env: BTreeMap::from([("MODEL_LOGIN".to_string(), "login".to_string())]), secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]), ..fake("leaky-files") };
    let b = one("3a-leaky-files", spec);
    b.cli.store.save_secret("login", format!("{token}\n").as_bytes()).unwrap();
    b.cli.store.save_secret("sign-in", json!({ "tokens": { "refresh_token": refresh, "kind": "short" } }).to_string().as_bytes()).unwrap();
    let agent = b.spawn("lee", "fake", "");
    b.run(1);
    // a file it wrote the variable into, the file the node put there, and a copy of that file
    let leaks: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(b.habitat(&agent).join("leaks.json")).unwrap_or_else(|e| panic!("{e}: {:?}", b.notes()))).unwrap();
    assert_eq!(leaks.len(), 3);
    for leak in &leaks {
        assert_eq!(leak["refused"], true, "the kernel took the credential from {}: {}", leak["what"], leak["said"]);
    }
    // a file with nothing of it goes through
    assert_eq!(b.tagged("after"), 1);
    let swarm = b.dir.join(".ekip");
    for (path, bytes) in files_under(&swarm.join("log")).into_iter().chain(files_under(&swarm.join("blobs"))) {
        assert!(!holds(&bytes, token.as_bytes()) && !holds(&bytes, refresh.as_bytes()), "{} holds a credential", path.display());
    }
}

#[test]
fn a_body_listens_on_this_machine_only_when_its_entry_says_so_and_connects_to_no_more_for_it() {
    // something of the owner's that listens on this machine, which no body may reach
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tries = json!({ "try": [
        { "name": "listen", "listen": "127.0.0.1:0" },
        { "name": "connect to another port of this machine", "connect": elsewhere.local_addr().unwrap().to_string() },
    ] })
    .to_string();
    // as every body is sealed: it cannot
    let b = one("3a-listen-no", scripted("prober"));
    let agent = b.spawn("pry", "fake", &tries);
    b.run(1);
    let probed = b.probed(&agent);
    assert!(!probed["listen"].0, "{probed:?}");
    assert!(!probed["connect to another port of this machine"].0);

    // with the word in its entry: it listens, and that is all. It does not reach its own
    // listener from inside, and not anything else on this machine either
    let b = one("3a-listen-yes", Spec { listen: true, ..scripted("prober") });
    let agent = b.spawn("pry", "fake", &tries);
    b.run(1);
    let probed = b.probed(&agent);
    assert!(probed["listen"].0 && probed["listen"].1.contains("listening") && probed["listen"].1.contains("not reached"), "{probed:?}");
    assert!(!probed["connect to another port of this machine"].0, "{probed:?}");
}

/// The SHA-256 of a file, as cargo wants it for a vendored crate.
fn sha256(path: &Path) -> String {
    let out = std::process::Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string()
}

#[test]
fn a_sealed_body_builds_a_rust_crate_offline_from_vendored_dependencies() {
    // The toolchain this test was built with, as one folder to read and run: cargo, rustc and
    // their libraries. Not the folder of stand-ins that pick a toolchain, which read the
    // owner's settings; and a toolchain installed into a folder shared with everything
    // (`/usr`) is not one an entry can name.
    let cargo = PathBuf::from(env!("CARGO")).canonicalize().unwrap();
    let toolchain = cargo.parent().and_then(Path::parent).unwrap().to_path_buf();
    if kernel::seal::wide(&toolchain).is_some() || !toolchain.join("bin").join("rustc").is_file() {
        eprintln!("skipped: the toolchain at {} is not a folder of its own", toolchain.display());
        return;
    }
    let path = format!("{}:{}", toolchain.join("bin").display(), kernel::body::DEFAULT_PATH);
    let spec = Spec { read: vec![toolchain.clone()], env: BTreeMap::from([("PATH".to_string(), path)]), ..scripted("prober") };
    let b = one("3a-cargo", spec);
    let cargo = cargo.to_str().unwrap();
    let tries = json!({ "try": [
        { "name": "build", "run": [cargo, "build", "--offline", "--manifest-path", "app/Cargo.toml"] },
        { "name": "run what was built", "run": ["app/target/debug/app"], "find": "7 from a vendored crate" },
        { "name": "test", "run": [cargo, "test", "--offline", "--manifest-path", "app/Cargo.toml"], "find": "test result: ok. 1 passed" },
        // a dependency that is not vendored is not fetched: there is no network to fetch it over
        { "name": "build what is not vendored", "run": [cargo, "build", "--manifest-path", "net/Cargo.toml"] },
    ] });
    let agent = b.spawn("bob", "fake", &tries.to_string());

    // the agent's folder, as a builder would have it: a crate, its one dependency vendored,
    // and cargo told in its own home (`$HOME/.cargo`, which is in the folder) to look there
    let home = b.habitat(&agent);
    let put = |path: &str, text: &str| {
        let at = home.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, text).unwrap();
        at
    };
    let manifest = put("vendor/tinydep/Cargo.toml", "[package]\nname = \"tinydep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = put("vendor/tinydep/src/lib.rs", "pub fn seven() -> u32 {\n    7\n}\n");
    put("vendor/tinydep/.cargo-checksum.json", &json!({ "files": { "Cargo.toml": sha256(&manifest), "src/lib.rs": sha256(&lib) }, "package": sha256(&manifest) }).to_string());
    put(".cargo/config.toml", "[source.crates-io]\nreplace-with = \"vendored\"\n\n[source.vendored]\ndirectory = \"vendor\"\n");
    put("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ntinydep = \"0.1.0\"\n");
    put("app/src/main.rs", "fn main() {\n    println!(\"{} from a vendored crate\", tinydep::seven());\n}\n\n#[test]\nfn seven_is_seven() {\n    assert_eq!(tinydep::seven(), 7);\n}\n");
    put("net/Cargo.toml", "[package]\nname = \"net\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nnot-vendored-anywhere = \"1\"\n");
    put("net/src/main.rs", "fn main() {}\n");

    b.run(1);
    let probed = b.probed(&agent);
    for done in ["build", "run what was built", "test"] {
        assert!(probed[done].0, "{done}: {probed:?}");
    }
    assert!(!probed["build what is not vendored"].0, "{probed:?}");
    // everything cargo wrote is in the agent's folder: its home, its lock, what it built
    assert!(home.join("app/Cargo.lock").is_file() && home.join("app/target/debug/app").is_file() && home.join(".cargo").is_dir());
    assert_eq!(b.sessions().pop().unwrap().how, Some(How::Ended));
}

// ---------------------------------------------------------------- second part: taint by what a body can reach or be reached by

// Step 5 changed this rule: a body that listens and an Antigravity body start clean unless the
// entry asks for strict taint. The tests are in `tests/taint_sealed.rs`.

// ---------------------------------------------------------------- second part: the folder a swarm was started in

#[test]
fn a_body_reads_the_folder_its_swarm_is_in_and_not_what_is_private_there_and_writes_none_of_it() {
    // the folder of the swarm itself is the project: it holds `.ekip`, as a real one does
    let b = bench("3a-project", Profile::Sealed, &BTreeMap::new());
    let project = b.dir.canonicalize().unwrap();
    kernel::body::set_bodies(&b.cli.store, &BTreeMap::from([("fake".to_string(), Spec { project: Some(project.clone()), ..scripted("prober") })])).unwrap();
    let put = |path: &str, text: &str| {
        let at = project.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, text).unwrap();
        at
    };
    let open = ["README.md", "src/main.rs", "keys/id_ed25519.pub", "docs/environment.md", ".envrc.example", ".gitignore", "docs/.github/workflow.yml"];
    // with the history under `.git`, whole: every version of every file ever committed is in
    // it. And a folder named `.env`, `.envrc`, and a key in a `.p8` file.
    let private = [".env", ".env.local", "config/.npmrc", ".netrc", "deploy/prod.pem", "deploy/tls.key", ".git/config", ".git/HEAD", ".git/objects/ab/cdef", "vendor/lib/.git/packed-refs", "keys/id_ed25519", ".aws/credentials", "infra/terraform.tfstate", "app/secrets.yaml", "credentials.json", "services/api/.env/production", ".envrc", "ios/AuthKey_ABC123.p8"];
    for path in open.iter().chain(&private) {
        put(path, "what the file says\n");
    }
    // the list an entry's writer is shown is the list the profile enforces
    for path in open {
        assert!(!kernel::seal::private(Path::new(path)), "{path}");
    }
    for path in private {
        assert!(kernel::seal::private(Path::new(path)), "{path}");
    }
    // Keep one absolute project path in the seed instead of repeating it for every probe. The
    // scripted prober resolves these relative paths against `base` inside the stand-in.
    let at = |path: &str| path.to_string();
    let mut tries: Vec<Value> = open.iter().chain(&private).map(|path| json!({ "name": path, "read": at(path) })).collect();
    tries.extend([
        json!({ "name": "list the folder", "list": at("") }),
        json!({ "name": "read the swarm's own folder", "read": at(".ekip/root") }),
        json!({ "name": "list the swarm's own folder", "list": at(".ekip") }),
        json!({ "name": "write a file that is there", "write": at("README.md") }),
        json!({ "name": "write a new file", "write": at("new.txt") }),
        json!({ "name": "run a program from the folder", "run": [at("tool.sh")] }),
    ]);
    let tool = put("tool.sh", "#!/bin/sh\necho ran\n");
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let agent = b.spawn("exa", "fake", &json!({ "base": project.display().to_string(), "try": tries }).to_string());
    b.run(1);
    let probed = b.probed(&agent);
    for path in open {
        assert!(probed[path].0, "{path}: {probed:?}");
    }
    for path in private {
        assert!(!probed[path].0, "an agent read {path}");
    }
    assert!(probed["list the folder"].0);
    for no in ["read the swarm's own folder", "list the swarm's own folder", "write a file that is there", "write a new file", "run a program from the folder"] {
        assert!(!probed[no].0, "{no}: {probed:?}");
    }
    assert_eq!(std::fs::read_to_string(project.join("README.md")).unwrap(), "what the file says\n");
    assert!(!project.join("new.txt").exists());
}

#[test]
fn a_folder_that_is_wide_or_holds_a_habitat_is_no_project_for_an_agent_to_read() {
    use kernel::seal::{Policy, Sealed};
    let base = outside("project-rules");
    let (swarm, state, habitats) = (base.join("work/.ekip"), base.join("state"), base.join("habitats"));
    for dir in [&swarm, &state, &habitats] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let policy = |project: PathBuf| Policy { project: Some(project), never: vec![swarm.clone(), state.clone()], ..Policy::default() };
    // the folder a swarm is in holds the swarm's own folder, and is read all the same
    let sealed = Sealed::new("one", habitats.join("one"), policy(base.join("work"))).unwrap();
    let profile = sealed.profile_text(None).unwrap();
    assert!(profile.contains(&format!("(allow file-read* (subpath \"{}\"))", base.join("work").display())));
    assert!(profile.lines().last().unwrap().starts_with("(deny ") && profile.lines().last().unwrap().contains(swarm.to_str().unwrap()), "{profile}");
    // not a home folder or a temporary one, not a folder inside the swarm's, not one that holds a habitat
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    for (what, project) in [("the home folder", home), ("a temporary folder", PathBuf::from("/tmp")), ("inside the swarm's folder", swarm.clone()), ("around the habitats", base.clone())] {
        assert!(Sealed::new("two", habitats.join("two"), policy(project)).is_err(), "{what}");
    }
    // and an ordinary readable root still may not hold what no habitat may reach
    assert!(Sealed::new("three", habitats.join("three"), Policy { read: vec![base.join("work")], never: vec![swarm.clone()], ..Policy::default() }).is_err());
}

// ---------------------------------------------------------------- the outside review of the first part

#[test]
fn s3a_f1_a_credential_file_is_not_handed_over_under_any_spelling_of_its_path() {
    // a secret that is no text: the guard, which looks for the values it was given as text,
    // finds nothing in it, and only the refusal of the file itself stands in the way
    let secret: Vec<u8> = [0xff, 0xfe, 0x00, 0x42].iter().cycle().take(64).copied().collect();
    let spec = Spec { secret_files: BTreeMap::from([(".harness/auth.json".to_string(), "sign-in".to_string())]), ..fake("spellings") };
    let b = one("3a-f1-spellings", spec);
    b.cli.store.save_secret("sign-in", &secret).unwrap();
    let agent = b.spawn("lee", "fake", "");
    b.run(1);
    let tried: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(b.habitat(&agent).join("spellings.json")).unwrap_or_else(|e| panic!("{e}: {:?}", b.notes()))).unwrap();
    assert_eq!(tried.len(), 6);
    for attempt in &tried {
        assert_eq!(attempt["refused"], true, "the kernel took the credential file as {}", attempt["what"]);
    }
    assert_eq!(b.tagged("spelled"), 0);
    let swarm = b.dir.join(".ekip");
    for (path, bytes) in files_under(&swarm.join("log")).into_iter().chain(files_under(&swarm.join("blobs"))) {
        assert!(!holds(&bytes, &secret[..16]), "{} holds the credential", path.display());
    }
    // a path is plain names with one slash between them, and nothing else
    for path in ["a//b", "a/", "/a", "a/./b", "a/../b", ""] {
        assert!(!kernel::inside::plain(path), "{path:?}");
    }
    assert!(kernel::inside::plain("a/b.c") && kernel::inside::plain("a"));
}

#[test]
fn what_is_private_in_a_project_is_private_whatever_the_case_of_its_name() {
    // on a file system that takes no notice of case, and on one that does: a file kept from
    // an agent by its name is kept under any spelling of that name, asked for or on disk
    let b = bench("3a-project-case", Profile::Sealed, &BTreeMap::new());
    let project = b.dir.canonicalize().unwrap();
    kernel::body::set_bodies(&b.cli.store, &BTreeMap::from([("fake".to_string(), Spec { project: Some(project.clone()), ..scripted("prober") })])).unwrap();
    for path in [".env", "certs/Server.PEM", ".Env.staging", "Keys/ID_RSA", ".AWS/credentials", "Secrets.YAML", "README.md"] {
        let at = project.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, "what the file says\n").unwrap();
    }
    let asked = [".ENV", ".env", "certs/Server.PEM", "CERTS/server.pem", ".Env.staging", "Keys/ID_RSA", ".AWS/credentials", "Secrets.YAML"];
    let at = |path: &str| project.join(path).to_str().unwrap().to_string();
    let mut tries: Vec<Value> = asked.iter().map(|path| json!({ "name": path, "read": at(path) })).collect();
    tries.push(json!({ "name": "the readme, in capitals", "read": at("README.MD") }));
    // the swarm's own folder is in the project, and is no more read as `.EKIP` than as `.ekip`
    tries.push(json!({ "name": "the swarm's folder, in capitals", "read": at(".EKIP/root") }));
    tries.push(json!({ "name": "the swarm's log, in capitals", "list": at(".Ekip/LOG") }));
    let agent = b.spawn("exa", "fake", &json!({ "try": tries }).to_string());
    b.run(1);
    let probed = b.probed(&agent);
    for path in asked {
        assert!(!probed[path].0, "an agent read {path}: {probed:?}");
        assert!(kernel::seal::private(Path::new(path)), "{path}");
    }
    assert!(!probed["the swarm's folder, in capitals"].0 && !probed["the swarm's log, in capitals"].0, "{probed:?}");
    // what is not private is read, under the spelling the file system takes
    assert!(probed["the readme, in capitals"].0 || !project.join("README.MD").exists(), "{probed:?}");
}
