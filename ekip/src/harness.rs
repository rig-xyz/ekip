//! The harnesses this node can run through their ACP adapters: where the adapters are kept,
//! how they are installed, and the entry of `bodies.json` each harness gets.
//!
//! An entry says everything that runs and everything it may reach, in the file, with full
//! paths: nothing is looked up when a session opens. The adapters are Node programs from npm,
//! at versions pinned here, in a folder beside the node's state, outside every habitat.

use kernel::body::{Harness, Limits, Spec};
use kernel::{Error, Result, NAME};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The adapters and the versions this build was tried with.
pub const PINNED: [(&str, &str); 2] = [("@agentclientprotocol/claude-agent-acp", "0.88.0"), ("@agentclientprotocol/codex-acp", "2.1.1")];

/// Where the adapters are kept: the folder `<NAME>_TOOLS` names, else beside the folder that
/// holds every swarm's state.
pub fn folder() -> Result<PathBuf> {
    match std::env::var_os(format!("{}_TOOLS", NAME.to_uppercase())).filter(|v| !v.is_empty()) {
        Some(given) => Ok(PathBuf::from(given)),
        None => kernel::store::beside_state("tools"),
    }
}

/// The program of an adapter.
pub fn adapter(folder: &Path, package: &str) -> PathBuf {
    folder.join("node_modules").join(package).join("dist").join("index.js")
}

/// A program on the person's PATH, as a full path with no link in it.
fn on_path(name: &str) -> Result<PathBuf> {
    let found = std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| candidate.is_file()));
    let Some(found) = found else { return Err(Error::Bad(format!("no program named \"{name}\" is on your PATH: install it, or give its path where the command takes one"))) };
    Ok(std::fs::canonicalize(found)?)
}

fn real(given: Option<&Path>, name: &str) -> Result<PathBuf> {
    match given {
        Some(path) => Ok(std::fs::canonicalize(path).map_err(|e| Error::Bad(format!("{}: {e}", path.display())))?),
        None => on_path(name),
    }
}

/// The bridge: the program beside this one that a harness which takes MCP servers over
/// standard input and output only is given to start. As a full path with no link in it.
pub fn bridge() -> Result<PathBuf> {
    let name = format!("{NAME}-bridge");
    let beside = std::env::current_exe().and_then(std::fs::canonicalize)?.with_file_name(&name);
    if !beside.is_file() {
        return Err(Error::Bad(format!("the program {name} is not beside this one ({}): it is built and installed with it", beside.display())));
    }
    Ok(beside)
}

/// Install the adapters with npm, at the pinned versions, running no script of any package.
pub fn install(folder: &Path) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let npm = on_path("npm")?;
    let packages: Vec<String> = PINNED.iter().map(|(package, version)| format!("{package}@{version}")).collect();
    eprintln!("{NAME}: npm install --prefix {} --ignore-scripts --save-exact {}", folder.display(), packages.join(" "));
    let status = std::process::Command::new(npm).arg("install").arg("--prefix").arg(folder).args(["--ignore-scripts", "--no-audit", "--no-fund", "--save-exact"]).args(&packages).status()?;
    if !status.success() {
        return Err(Error::Bad(format!("npm could not install the adapters: {status}")));
    }
    Ok(())
}

/// The folder of the package a program belongs to: the nearest folder above it that holds a
/// `package.json` (npm) or `codex-package.json` (standalone Codex releases with sibling
/// helpers like `codex-code-mode-host` and `codex-exec-server`).
fn package_of(program: &Path) -> Option<PathBuf> {
    program
        .ancestors()
        .skip(1)
        .find(|folder| folder.join("package.json").is_file() || folder.join("codex-package.json").is_file())
        .map(Path::to_path_buf)
}

/// What both harnesses' entries share: the adapter run by node, a PATH that holds node, and
/// leave to read what that takes and nothing around it. Three things, each by name: the
/// adapters' own `node_modules`, the one program `node`, and the harness's own package, or
/// its one program when it is not in a package. Not node's whole prefix, which holds every
/// package installed beside it and their settings, and not the folder the harness's program
/// sits in, which may be a `bin` full of the owner's own scripts.
fn through_adapter(package: &str, harness: Harness, cli: &Path, node: Option<&Path>) -> Result<Spec> {
    let folder = folder()?;
    let entry = adapter(&folder, package);
    if !entry.is_file() {
        return Err(Error::Bad(format!("the adapter {package} is not in {}: `{NAME} harness install` puts it there", folder.display())));
    }
    let node = real(node, "node")?;
    let bin = node.parent().unwrap_or(Path::new("/")).to_path_buf();
    let own = match package_of(cli) {
        Some(package) if kernel::seal::wide(&package).is_none() => package,
        _ => cli.to_path_buf(),
    };
    let read = vec![std::fs::canonicalize(folder.join("node_modules"))?, node.clone(), own];
    // a script that starts with `env node` finds node here; nothing else in that folder can be read
    let env = BTreeMap::from([("PATH".to_string(), format!("{}:{}", bin.display(), kernel::body::DEFAULT_PATH))]);
    Ok(Spec { acp: vec![node.display().to_string(), std::fs::canonicalize(entry)?.display().to_string()], env, harness: Some(harness), read, ..Spec::default() })
}

/// The tools of its own that Claude Code keeps in a session: a shell and files.
pub const CLAUDE_TOOLS: [&str; 4] = ["Bash", "Read", "Edit", "Write"];

/// Claude Code. It signs in with a token for the model only, made by `claude setup-token` and
/// kept as the secret `claude`. Nothing of the owner's own Claude Code reaches a session: its
/// home is the habitat, and the connectors of the account are switched off.
pub fn claude(cli: Option<&Path>, node: Option<&Path>) -> Result<Spec> {
    let cli = real(cli, "claude")?;
    let mut spec = through_adapter(PINNED[0].0, Harness::Claude, &cli, node)?;
    spec.env.extend(
        [
            ("CLAUDE_CODE_EXECUTABLE", cli.display().to_string()),
            ("ENABLE_CLAUDEAI_MCP_SERVERS", "false".to_string()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
            ("DISABLE_AUTOUPDATER", "1".to_string()),
            ("DISABLE_TELEMETRY", "1".to_string()),
            ("DISABLE_ERROR_REPORTING", "1".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value)),
    );
    spec.model = Some("haiku".to_string());
    spec.tools = CLAUDE_TOOLS.map(String::from).to_vec();
    spec.model_hosts = vec!["api.anthropic.com".to_string()];
    spec.secret_env = BTreeMap::from([("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "claude".to_string())]);
    spec.caps = Limits::of_a_harness();
    Ok(spec)
}

/// What is said when an entry is written whose sealed sessions may listen on this machine.
pub const LISTENS: &str = "This entry lets each sealed session listen on ports of this machine's loopback address (127.0.0.1), at any port it finds free. It cannot connect to a port of this machine for it: only programs outside the sandbox reach what it listens on. So a session can put a server of its own where a program of yours expects another one, on a port that is free at that moment: a database, a development server, a model served on this machine. Do not run such a body while something of yours that connects to this machine by a fixed port is stopped.";

/// Antigravity, through `agy acp`, its own ACP server: no adapter and no node.
///
/// It takes MCP servers as programs to start and none over HTTP, so its sessions reach the
/// kernel through the bridge. It signs in with a Gemini API key and nothing else: the key is
/// kept as the secret `gemini`, handed as the variable `GEMINI_API_KEY`, and the session
/// asks for the sign-in method that reads it. Never its Google sign-in: that is the owner's
/// account, far wider than a model. Its home is the habitat, where it keeps `.gemini`.
///
/// It keeps a server of its own on a loopback port the system picks, and does not start
/// without: its entry lets it listen (`listen`, see `LISTENS`).
pub fn agy(cli: Option<&Path>) -> Result<Spec> {
    let cli = real(cli, "agy")?;
    Ok(Spec {
        acp: vec![cli.display().to_string(), "acp".to_string(), "--disable-telemetry".to_string()],
        // it checks certificates through the system's trust service, which a sealed habitat
        // cannot reach: it is told to use the system's file of authorities instead, as Codex is
        env: BTreeMap::from([("SSL_CERT_FILE".to_string(), "/etc/ssl/cert.pem".to_string())]),
        harness: Some(Harness::Agy),
        model: Some("gemini-4-neon".to_string()),
        effort: Some("high".to_string()),
        // one program, and nothing of the folder it is in
        read: vec![cli],
        model_hosts: vec!["generativelanguage.googleapis.com".to_string()],
        secret_env: BTreeMap::from([("GEMINI_API_KEY".to_string(), "gemini".to_string())]),
        bridge: Some(bridge()?),
        listen: true,
        caps: Limits::of_a_harness(),
        ..Spec::default()
    })
}

/// What is said when an entry is written that hands Codex the owner's own sign-in.
pub const MAIN_SIGN_IN: &str = "This entry hands each session a copy of your own Codex sign-in file. It is not a credential for the model only: it is your ChatGPT sign-in for the Codex client, with an access token that chatgpt.com accepts for more than the model, and a refresh token. A body can read it while its session runs. The kernel refuses to write it into the log and cuts it from traces, which stops an accident and not an agent that means to. Use it only with an account whose history does not matter. The default, an API key kept as the secret `openai`, does not have this problem.";

/// Codex. By default it signs in with an API key, kept as the secret `openai` and handed as a
/// variable: a credential for the model and nothing else, which can carry a spending limit.
/// With `main_sign_in` it is handed a copy of the owner's own sign-in file instead, kept as
/// the secret `codex`: see `MAIN_SIGN_IN`. Either way its own sandbox is off: macOS refuses a
/// sandbox inside a sandbox, and the habitat's is the boundary.
pub fn codex(cli: Option<&Path>, node: Option<&Path>, model: Option<&str>, main_sign_in: bool) -> Result<Spec> {
    let cli = real(cli, "codex")?;
    let mut spec = through_adapter(PINNED[1].0, Harness::Codex, &cli, node)?;
    let model = model.unwrap_or("gpt-6-luna");
    // The kernel's tools are shown at once and not behind a search. Nothing of the account's
    // own connectors is offered. No web search: it runs at the model's host, where no sandbox
    // reaches, and a session would read what is outside without the kernel knowing.
    let config = json!({ "model": model, "model_reasoning_effort": "medium", "web_search": "disabled", "features": { "apps": false, "code_mode": { "direct_only_tool_namespaces": [format!("mcp__{NAME}")] } } });
    spec.env.extend(
        [
            ("CODEX_PATH", cli.display().to_string()),
            ("CODEX_CONFIG", config.to_string()),
            ("DISABLE_MCP_CONFIG_FILTERING", "true".to_string()),
            ("INITIAL_AGENT_MODE", "agent-full-access".to_string()),
            // Codex checks certificates through the system's trust service, which a sealed
            // habitat cannot reach: it is told to use the system's file of authorities instead
            ("SSL_CERT_FILE", "/etc/ssl/cert.pem".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value)),
    );
    spec.model = Some(model.to_string());
    spec.effort = Some("medium".to_string());
    if main_sign_in {
        spec.model_hosts = vec!["chatgpt.com".to_string()];
        spec.secret_files = BTreeMap::from([(".codex/auth.json".to_string(), "codex".to_string())]);
    } else {
        // the adapter signs Codex in with the key it finds in its environment
        spec.env.insert("DEFAULT_AUTH_REQUEST".to_string(), json!({ "methodId": "api-key" }).to_string());
        spec.model_hosts = vec!["api.openai.com".to_string()];
        spec.secret_env = BTreeMap::from([("OPENAI_API_KEY".to_string(), "openai".to_string())]);
        // Codex writes the key it was handed into its home: the node takes it out again
        spec.forget = vec![".codex/auth.json".to_string()];
    }
    spec.caps = Limits::of_a_harness();
    Ok(spec)
}

/// Step 4: route a harness's model through the node's model proxy. The secret its entry
/// handed over is kept by the proxy instead, and the session is given the proxy's address as
/// its harness's base address and a stand-in in the credential's place. Each harness was seen,
/// with a recorder and a dummy token and no model, to send its calls to a base address it is
/// given: Claude Code by `ANTHROPIC_BASE_URL`, Codex by `openai_base_url` in its configuration
/// (not by `OPENAI_BASE_URL`, which it ignores), Antigravity by `GOOGLE_GEMINI_BASE_URL`.
/// Codex on the owner's own sign-in is not routed: it keeps its tunnel.
pub fn metered(spec: &mut Spec) -> Result<()> {
    use kernel::meter::Provider;
    use kernel::model::Route;
    let (variable, secret, route) = match spec.harness {
        Some(Harness::Claude) => ("CLAUDE_CODE_OAUTH_TOKEN", "claude", Route { provider: Provider::Anthropic, upstream: "https://api.anthropic.com".into(), secret: "claude".into(), header: "authorization".into(), scheme: "Bearer ".into() }),
        Some(Harness::Codex) if !spec.secret_files.is_empty() => return Err(Error::Bad("Codex on your own sign-in is not routed through the model proxy: it keeps its tunnel".into())),
        Some(Harness::Codex) => ("OPENAI_API_KEY", "openai", Route { provider: Provider::Openai, upstream: "https://api.openai.com".into(), secret: "openai".into(), header: "authorization".into(), scheme: "Bearer ".into() }),
        Some(Harness::Agy) => ("GEMINI_API_KEY", "gemini", Route { provider: Provider::Gemini, upstream: "https://generativelanguage.googleapis.com".into(), secret: "gemini".into(), header: "x-goog-api-key".into(), scheme: String::new() }),
        None => return Err(Error::Bad("only a harness's entry is routed through the model proxy by name: for another body, write its route in bodies.json".into())),
    };
    if spec.secret_env.get(variable).map(String::as_str) != Some(secret) {
        return Err(Error::Bad(format!("the entry does not sign in with the secret \"{secret}\" as {variable}: it is not one this build writes")));
    }
    spec.secret_env.remove(variable);
    spec.env.insert(variable.to_string(), "{stand_in}".to_string());
    match spec.harness {
        Some(Harness::Claude) => {
            spec.env.insert("ANTHROPIC_BASE_URL".into(), "{model_proxy}".into());
        }
        Some(Harness::Codex) => {
            let mut config: serde_json::Value = spec.env.get("CODEX_CONFIG").map(|c| serde_json::from_str(c)).transpose()?.unwrap_or_else(|| json!({}));
            config["openai_base_url"] = json!("{model_proxy}/v1");
            spec.env.insert("CODEX_CONFIG".into(), config.to_string());
        }
        _ => {
            spec.env.insert("GOOGLE_GEMINI_BASE_URL".into(), "{model_proxy}".into());
        }
    }
    // the model is reached through the proxy, and by no tunnel
    spec.model_hosts.clear();
    spec.metered = Some(route);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{metered, package_of};
    use kernel::body::{Harness, Spec};
    use kernel::meter::Provider;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    #[test]
    fn package_of_detects_npm_and_standalone_codex_roots() {
        let dir = std::env::temp_dir().join(format!("ekip-harness-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let standalone = dir.join("releases/0.174.0-aarch64-apple-darwin");
        let bin = standalone.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(standalone.join("codex-package.json"), "{}").unwrap();
        let codex_bin = bin.join("codex");
        std::fs::write(&codex_bin, "").unwrap();
        assert_eq!(package_of(&codex_bin), Some(standalone));

        let npm = dir.join("node_modules/@openai/codex");
        let npm_bin = npm.join("bin");
        std::fs::create_dir_all(&npm_bin).unwrap();
        std::fs::write(npm.join("package.json"), "{}").unwrap();
        let npm_js = npm_bin.join("codex.js");
        std::fs::write(&npm_js, "").unwrap();
        assert_eq!(package_of(&npm_js), Some(npm));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metered_routes_each_api_key_harness_and_refuses_codex_main_sign_in() {
        // Claude: ANTHROPIC_BASE_URL + stand-in, model_hosts cleared
        let mut claude = Spec {
            harness: Some(Harness::Claude),
            model_hosts: vec!["api.anthropic.com".into()],
            secret_env: BTreeMap::from([("CLAUDE_CODE_OAUTH_TOKEN".into(), "claude".into())]),
            ..Spec::default()
        };
        metered(&mut claude).unwrap();
        assert!(claude.secret_env.is_empty() && claude.model_hosts.is_empty());
        assert_eq!(claude.env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str), Some("{stand_in}"));
        assert_eq!(claude.env.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("{model_proxy}"));
        assert_eq!(claude.metered.as_ref().unwrap().provider, Provider::Anthropic);

        // Codex API key: CODEX_CONFIG.openai_base_url (never OPENAI_BASE_URL) + stand-in
        let mut codex = Spec {
            harness: Some(Harness::Codex),
            env: BTreeMap::from([("CODEX_CONFIG".into(), json!({ "model": "gpt-6-luna" }).to_string())]),
            model_hosts: vec!["api.openai.com".into()],
            secret_env: BTreeMap::from([("OPENAI_API_KEY".into(), "openai".into())]),
            ..Spec::default()
        };
        metered(&mut codex).unwrap();
        assert!(codex.secret_env.is_empty() && codex.model_hosts.is_empty());
        assert_eq!(codex.env.get("OPENAI_API_KEY").map(String::as_str), Some("{stand_in}"));
        assert!(!codex.env.contains_key("OPENAI_BASE_URL"), "Codex ignores OPENAI_BASE_URL");
        let cfg: Value = serde_json::from_str(codex.env.get("CODEX_CONFIG").unwrap()).unwrap();
        assert_eq!(cfg["openai_base_url"], "{model_proxy}/v1");
        assert_eq!(codex.metered.as_ref().unwrap().provider, Provider::Openai);

        // Antigravity: GOOGLE_GEMINI_BASE_URL + stand-in + x-goog-api-key header
        let mut agy = Spec {
            harness: Some(Harness::Agy),
            model_hosts: vec!["generativelanguage.googleapis.com".into()],
            secret_env: BTreeMap::from([("GEMINI_API_KEY".into(), "gemini".into())]),
            ..Spec::default()
        };
        metered(&mut agy).unwrap();
        assert!(agy.secret_env.is_empty() && agy.model_hosts.is_empty());
        assert_eq!(agy.env.get("GEMINI_API_KEY").map(String::as_str), Some("{stand_in}"));
        assert_eq!(agy.env.get("GOOGLE_GEMINI_BASE_URL").map(String::as_str), Some("{model_proxy}"));
        let route = agy.metered.as_ref().unwrap();
        assert_eq!((route.provider, route.header.as_str(), route.scheme.as_str()), (Provider::Gemini, "x-goog-api-key", ""));

        // Codex on the owner's own sign-in is refused and keeps its tunnel untouched
        let mut main_sign_in = Spec {
            harness: Some(Harness::Codex),
            model_hosts: vec!["chatgpt.com".into()],
            secret_files: BTreeMap::from([(".codex/auth.json".into(), "codex".into())]),
            ..Spec::default()
        };
        let err = metered(&mut main_sign_in).unwrap_err().to_string();
        assert!(err.contains("keeps its tunnel"), "{err}");
        assert!(main_sign_in.metered.is_none() && main_sign_in.model_hosts == vec!["chatgpt.com"]);

        // Non-harness body and mismatched secret name are both refused
        assert!(metered(&mut Spec::default()).is_err());
        let mut wrong_secret = Spec {
            harness: Some(Harness::Codex),
            secret_env: BTreeMap::from([("OPENAI_API_KEY".into(), "other".into())]),
            ..Spec::default()
        };
        assert!(metered(&mut wrong_secret).is_err() && wrong_secret.metered.is_none());
    }
}
