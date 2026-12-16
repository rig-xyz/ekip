//! Slice 3, through the binary: `ekip spawn --sealed` and `--no-writes`, and a spawn written
//! with the key of an agent recorded sealed.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::process::Command;

struct Bench {
    dir: PathBuf,
    state: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("s3cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state) = (base.join("swarm"), base.join("state"));
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir, state }
    }
    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_ekip")).args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env_remove("EKIP_TOOLS").output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
    fn ok(&self, args: &[&str]) -> String {
        let (ok, said) = self.run(args);
        assert!(ok, "{args:?}: {said}");
        said
    }
}

#[test]
fn ekip_spawn_narrows_and_an_agent_recorded_sealed_spawns_sealed_only() {
    let b = Bench::new("spawn");
    let scripted = env!("CARGO_BIN_EXE_scripted");
    b.ok(&["init", "--as", "ada"]);
    b.ok(&["body", "w", "--open", "--writes", "--", scripted, "idle"]);
    b.ok(&["body", "s", "--sealed", "--", scripted, "idle"]);
    // on an open body: refused, naming the one that runs sealed
    let (ok, said) = b.run(&["spawn", "--seed", "x", "--body", "w", "--sealed", "--as", "ada"]);
    assert!(!ok && said.contains("runs open on this node") && said.contains("The bodies that run sealed here: s."), "{said}");
    let made = b.ok(&["spawn", "--seed", "x", "--body", "s", "--sealed", "--name", "kid", "--grant", "spawn", "--as", "ada"]);
    assert!(made.contains("\"sealed\":true") || made.contains("\"sealed\": true"), "{made}");
    let reader = b.ok(&["spawn", "--seed", "x", "--body", "w", "--no-writes", "--as", "ada"]);
    assert!(reader.contains("\"writes\":false") || reader.contains("\"writes\": false"), "{reader}");
    let plain = b.ok(&["spawn", "--seed", "x", "--body", "w", "--as", "ada"]);
    assert!(!plain.contains("sealed") && !plain.contains("writes"), "{plain}");
    // with the key of the agent recorded sealed: sealed without asking, and never open
    let (ok, said) = b.run(&["spawn", "--seed", "y", "--body", "w", "--as", "kid"]);
    assert!(!ok && said.contains("runs open on this node"), "{said}");
    let grandchild = b.ok(&["spawn", "--seed", "y", "--body", "s", "--as", "kid"]);
    assert!(grandchild.contains("sealed"), "{grandchild}");
}

#[test]
fn ekip_spawn_script_is_refused_on_a_plain_habitat_node() {
    let b = Bench::new("plain-script");
    b.ok(&["init", "--as", "ada"]);
    let space = b.ok(&["space", "work", "--as", "ada"]).trim().to_string();
    let script_ev = b.ok(&["emit", "--in", &space, "--body", "print('hi')", "--as", "ada"]).trim().to_string();
    b.ok(&["interpreter", "python", "--", "/bin/sh"]);
    let swarm_dir = b.dir.join(".ekip");
    let root = kernel::store::root_of(&swarm_dir).unwrap();
    let k = kernel::Kernel::open_with(&swarm_dir, kernel::Setup { state: Some(b.state.join(root)), ..Default::default() }).unwrap();
    kernel::body::set_node_habitat(&k.store, kernel::body::Profile::Plain).unwrap();

    for extra in [&[][..], &["--sealed"][..]] {
        let mut args = vec!["spawn", "--seed", "run", "--script", &script_ev, "--interpreter", "python", "--as", "ada"];
        args.extend_from_slice(extra);
        let (ok, said) = b.run(&args);
        assert!(!ok, "{args:?}: {said}");
        assert!(said.contains("plain habitats"), "{args:?}: {said}");
    }
}
