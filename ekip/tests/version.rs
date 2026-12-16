//! What `--version` says: the version in Cargo.toml, the commit the build was made from, and
//! the format. Both programs of a release say the same, so that a person holding one file can
//! tell which build it is. A build made by `cargo` alone has no commit and says "dev"; one
//! made by `scripts/dist.sh` names it, and that script checks the line of what it built.

use std::process::Command;

fn line(program: &str, flag: &str) -> String {
    let out = Command::new(program).arg(flag).env_remove("MCP_BRIDGE_URL").env_remove("MCP_BRIDGE_TOKEN").output().unwrap();
    assert!(out.status.success(), "{program} {flag}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn both_programs_state_the_version_the_commit_and_the_format() {
    let commit = option_env!("EKIP_COMMIT").filter(|c| !c.is_empty()).unwrap_or("dev");
    let tail = format!("{} ({commit}, format {})\n", env!("CARGO_PKG_VERSION"), kernel::FORMAT);
    assert_eq!(kernel::version(), tail.trim_end());
    for flag in ["--version", "-V"] {
        assert_eq!(line(env!("CARGO_BIN_EXE_ekip"), flag), format!("ekip {tail}"));
        assert_eq!(line(env!("CARGO_BIN_EXE_ekip-bridge"), flag), format!("ekip-bridge {tail}"));
    }
}
