//! Official ACP Registry discovery and installation (`https://cdn.agentclientprotocol.com`).
//!
//! Fetches the public ACP Registry index, installs pinned binary or npm distributions into
//! `<ekip-tools>/registry/<id>/<version>/`, and builds sealed `body::Spec` entries so any
//! registered ACP agent runs under ekip's sandbox with zero custom protocol drivers.

use crate::body::{Limits, Spec};
use crate::{bad, Error, Result, NAME};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The public official ACP Registry index URL.
pub const DEFAULT_REGISTRY_URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

const MAX_REGISTRY_BYTES: u64 = 2 << 20;
const MAX_ARCHIVE_BYTES: u64 = 256 << 20;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub version: String,
    pub agents: Vec<RegistryAgent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: Option<String>,
    pub distribution: Distribution,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Distribution {
    #[serde(default)]
    pub binary: Option<BTreeMap<String, BinaryTarget>>,
    #[serde(default)]
    pub npx: Option<PackageDist>,
    #[serde(default)]
    pub uvx: Option<PackageDist>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BinaryTarget {
    pub archive: String,
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageDist {
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// What is recorded inside `<tools>/registry/<id>/installed.json` after a registry agent is installed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    pub distribution: String,
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<PathBuf>,
}

/// Validate a registry agent id: lowercase letters, digits, dot, dash, underscore; no traversal.
pub fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && !id.contains("..")
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// Validate a registry version string so it can safely name a directory.
pub fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version.as_bytes()[0].is_ascii_alphanumeric()
        && !version.contains("..")
        && version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Validate that a URL is HTTPS (or loopback HTTP for tests), with no embedded credentials.
pub fn url_ok(url: &str) -> bool {
    if url.is_empty() || url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return false;
    }
    let local = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|p| url.starts_with(p));
    if !url.starts_with("https://") && !local {
        return false;
    }
    let after = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@')
}

/// Current host target string matching the ACP Registry binary target table.
pub fn platform_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin-aarch64"),
        ("macos", "x86_64") => Some("darwin-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        _ => None,
    }
}

/// The registry URL to fetch: `EKIP_ACP_REGISTRY_URL` if set, otherwise the official CDN URL.
pub fn registry_url() -> Result<String> {
    let url = std::env::var(format!("{}_ACP_REGISTRY_URL", NAME.to_uppercase())).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_string());
    if !url_ok(&url) {
        return bad("the ACP registry URL must use https (or loopback http for tests) without embedded credentials");
    }
    Ok(url)
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Fetch and parse the ACP Registry index.
pub fn fetch_index(url: &str) -> Result<RegistryIndex> {
    if !url_ok(url) {
        return bad("the ACP registry URL must use https (or loopback http for tests)");
    }
    let response = http_agent().get(url).call().map_err(|e| Error::Bad(format!("could not fetch ACP registry: {e}")))?;
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        return bad(format!("ACP registry returned HTTP {status}"));
    }
    let body = response.into_body().with_config().limit(MAX_REGISTRY_BYTES).read_to_string().map_err(|e| Error::Bad(format!("could not read ACP registry: {e}")))?;
    let index: RegistryIndex = serde_json::from_str(&body).map_err(|e| Error::Bad(format!("ACP registry JSON is malformed: {e}")))?;
    Ok(index)
}

/// Filter registry agents by an optional case-insensitive substring on id, name, or description.
pub fn search<'a>(index: &'a RegistryIndex, query: Option<&str>) -> Vec<&'a RegistryAgent> {
    let needle = query.map(|q| q.trim().to_ascii_lowercase()).filter(|q| !q.is_empty());
    index
        .agents
        .iter()
        .filter(|a| id_ok(&a.id) && version_ok(&a.version))
        .filter(|a| match &needle {
            None => true,
            Some(q) => a.id.to_ascii_lowercase().contains(q) || a.name.to_ascii_lowercase().contains(q) || a.description.to_ascii_lowercase().contains(q),
        })
        .collect()
}

/// Folder holding installed registry agents under `<tools>/registry/`.
pub fn registry_dir(tools_folder: &Path) -> PathBuf {
    tools_folder.join("registry")
}

/// List all registry agents currently installed under `<tools>/registry/`.
pub fn list_installed(tools_folder: &Path) -> Result<Vec<Installed>> {
    let root = registry_dir(tools_folder);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let receipt = entry.path().join("installed.json");
        if receipt.is_file() {
            if let Ok(text) = std::fs::read_to_string(&receipt) {
                if let Ok(item) = serde_json::from_str::<Installed>(&text) {
                    out.push(item);
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Load one installed registry agent by its id.
pub fn load_installed(tools_folder: &Path, id: &str) -> Result<Installed> {
    if !id_ok(id) {
        return bad(format!("\"{id}\" is not a valid ACP registry agent id"));
    }
    let receipt = registry_dir(tools_folder).join(id).join("installed.json");
    let text = std::fs::read_to_string(&receipt).map_err(|_| Error::Bad(format!("ACP Registry harness \"{id}\" is not installed: `{NAME} harness install {id}` installs it")))?;
    let item: Installed = serde_json::from_str(&text).map_err(|e| Error::Bad(format!("installed receipt for \"{id}\" is damaged: {e}")))?;
    if !item.executable.is_file() {
        return bad(format!("installed executable for \"{id}\" is missing ({}): run `{NAME} harness install {id}` again", item.executable.display()));
    }
    Ok(item)
}

/// Check that a relative path inside an archive or package has no traversal or absolute components.
fn safe_rel(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return bad(format!("unsafe relative path \"{raw}\""));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(part) => out.push(part),
            _ => return bad(format!("unsafe path component in \"{raw}\"")),
        }
    }
    if out.as_os_str().is_empty() {
        return bad(format!("empty relative path \"{raw}\""));
    }
    Ok(out)
}

fn on_path(name: &str) -> Result<PathBuf> {
    let found = std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|c| c.is_file()));
    let Some(found) = found else { return bad(format!("no program named \"{name}\" is on your PATH")) };
    Ok(std::fs::canonicalize(found)?)
}

/// Install an agent from the ACP Registry into `<tools>/registry/<id>/<version>/`.
/// Prefers native binary targets for the current platform, then pinned `npx` packages.
pub fn install_agent(tools_folder: &Path, agent: &RegistryAgent) -> Result<Installed> {
    if !id_ok(&agent.id) {
        return bad(format!("invalid registry agent id \"{}\"", agent.id));
    }
    if !version_ok(&agent.version) {
        return bad(format!("invalid registry agent version \"{}\"", agent.version));
    }
    let base = registry_dir(tools_folder).join(&agent.id);
    let version_dir = base.join(&agent.version);
    std::fs::create_dir_all(&version_dir)?;

    let installed = if let Some(target_key) = platform_target() {
        if let Some(target) = agent.distribution.binary.as_ref().and_then(|m| m.get(target_key)) {
            install_binary(agent, target, &version_dir)?
        } else if let Some(npx) = &agent.distribution.npx {
            install_npx(agent, npx, &version_dir)?
        } else {
            return bad(format!("agent \"{}\" has no binary for {target_key} and no npx distribution", agent.id));
        }
    } else if let Some(npx) = &agent.distribution.npx {
        install_npx(agent, npx, &version_dir)?
    } else {
        return bad(format!("agent \"{}\" has no supported distribution for this platform", agent.id));
    };

    let receipt = base.join("installed.json");
    let tmp = base.join(format!("installed.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&installed)?)?;
    std::fs::rename(&tmp, &receipt)?;
    Ok(installed)
}

fn install_binary(agent: &RegistryAgent, target: &BinaryTarget, dest: &Path) -> Result<Installed> {
    if !url_ok(&target.archive) {
        return bad(format!("binary archive URL for \"{}\" must use https", agent.id));
    }
    let rel_cmd = safe_rel(&target.cmd)?;
    let extract_dir = dest.join("dist");
    if extract_dir.exists() {
        std::fs::remove_dir_all(&extract_dir)?;
    }
    std::fs::create_dir_all(&extract_dir)?;

    let response = http_agent().get(&target.archive).call().map_err(|e| Error::Bad(format!("could not download archive for \"{}\": {e}", agent.id)))?;
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        return bad(format!("archive download for \"{}\" returned HTTP {status}", agent.id));
    }
    let mut bytes = Vec::new();
    response.into_body().into_reader().take(MAX_ARCHIVE_BYTES + 1).read_to_end(&mut bytes).map_err(|e| Error::Bad(format!("could not read archive: {e}")))?;
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return bad("archive exceeds the 256 MiB limit");
    }

    let archive_path = dest.join("archive.tmp");
    std::fs::write(&archive_path, &bytes)?;
    let lower = target.archive.to_ascii_lowercase();
    let extract = if lower.ends_with(".zip") {
        // verify entries have no path traversal before extracting
        let list = std::process::Command::new("/usr/bin/unzip").args(["-Z1"]).arg(&archive_path).output()?;
        if !list.status.success() {
            let _ = std::fs::remove_file(&archive_path);
            return bad("could not inspect zip archive");
        }
        for line in String::from_utf8_lossy(&list.stdout).lines() {
            let trimmed = line.trim_end_matches('/');
            if !trimmed.is_empty() && trimmed != "." {
                safe_rel(trimmed)?;
            }
        }
        std::process::Command::new("/usr/bin/unzip").args(["-oq"]).arg(&archive_path).arg("-d").arg(&extract_dir).status()?
    } else {
        // verify tar entries have no path traversal or absolute paths before extracting
        let list = std::process::Command::new("/usr/bin/tar").args(["-tf"]).arg(&archive_path).output()?;
        if !list.status.success() {
            let _ = std::fs::remove_file(&archive_path);
            return bad("could not inspect tar archive");
        }
        for line in String::from_utf8_lossy(&list.stdout).lines() {
            let trimmed = line.trim_end_matches('/');
            if !trimmed.is_empty() && trimmed != "." {
                safe_rel(trimmed)?;
            }
        }
        std::process::Command::new("/usr/bin/tar").args(["-xf"]).arg(&archive_path).arg("-C").arg(&extract_dir).status()?
    };
    let _ = std::fs::remove_file(&archive_path);
    if !extract.success() {
        return bad(format!("could not extract archive for \"{}\"", agent.id));
    }

    let root = std::fs::canonicalize(&extract_dir)?;
    let candidate = root.join(&rel_cmd);
    let executable = std::fs::canonicalize(&candidate).map_err(|_| Error::Bad(format!("archive for \"{}\" did not contain \"{}\"", agent.id, target.cmd)))?;
    if !executable.starts_with(&root) || !executable.is_file() {
        return bad(format!("executable for \"{}\" escapes its install folder", agent.id));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&executable)?.permissions();
        perms.set_mode(perms.mode() | 0o111);
        let _ = std::fs::set_permissions(&executable, perms);
    }

    Ok(Installed {
        id: agent.id.clone(),
        name: agent.name.clone(),
        version: agent.version.clone(),
        distribution: "binary".into(),
        executable,
        args: target.args.clone(),
        env: target.env.clone(),
        root,
        node: None,
    })
}

/// An npm package spec that names an exact version: `name@1.2.3`, or `@scope/name@1.2.3`.
/// Not a bare name, a scope with no version, a tag such as `latest`, or a range.
fn pinned(package: &str) -> bool {
    if package.starts_with('-') || package.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((name, version)) = package.rsplit_once('@').filter(|(name, _)| !name.is_empty()) else { return false };
    if name.contains('@') && !name.starts_with('@') || name.matches('@').count() > 1 {
        return false;
    }
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && version_ok(version)
}

fn install_npx(agent: &RegistryAgent, npx: &PackageDist, dest: &Path) -> Result<Installed> {
    if !pinned(&npx.package) {
        return bad(format!("npx package \"{}\" must pin an exact version", npx.package));
    }
    let npm = on_path("npm")?;
    let node = on_path("node")?;
    let pkg_dir = dest.join("npm");
    std::fs::create_dir_all(&pkg_dir)?;
    let status = std::process::Command::new(&npm)
        .arg("install")
        .arg("--prefix")
        .arg(&pkg_dir)
        .args(["--ignore-scripts", "--no-audit", "--no-fund", "--save-exact"])
        .arg(&npx.package)
        .status()?;
    if !status.success() {
        return bad(format!("npm could not install \"{}\": {status}", npx.package));
    }
    // find the package name (strip trailing @version)
    let pkg_name = match npx.package.rfind('@') {
        Some(idx) if idx > 0 => &npx.package[..idx],
        _ => return bad(format!("npx package \"{}\" has no version pin", npx.package)),
    };
    let root = std::fs::canonicalize(pkg_dir.join("node_modules"))?;
    let manifest_path = root.join(pkg_name).join("package.json");
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).map_err(|e| Error::Bad(format!("missing package.json for {pkg_name}: {e}")))?)?;
    let bin_rel = match &manifest["bin"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => map.values().next().and_then(serde_json::Value::as_str).ok_or_else(|| Error::Bad(format!("{pkg_name} declares no bin entry")))?.to_string(),
        _ => return bad(format!("{pkg_name} declares no bin entry")),
    };
    let rel = safe_rel(&bin_rel)?;
    let executable = std::fs::canonicalize(root.join(pkg_name).join(rel))?;
    if !executable.starts_with(&root) || !executable.is_file() {
        return bad(format!("executable for \"{}\" escapes node_modules", agent.id));
    }
    Ok(Installed {
        id: agent.id.clone(),
        name: agent.name.clone(),
        version: agent.version.clone(),
        distribution: "npx".into(),
        executable,
        args: npx.args.clone(),
        env: npx.env.clone(),
        root,
        node: Some(node),
    })
}

/// Build a sealed `body::Spec` from an installed ACP Registry agent.
pub fn spec_for(item: &Installed, bridge: Option<PathBuf>) -> Spec {
    let mut acp = Vec::new();
    let mut read = vec![item.root.clone()];
    let mut env = item.env.clone();
    if let Some(node) = &item.node {
        acp.push(node.display().to_string());
        acp.push(item.executable.display().to_string());
        read.push(node.clone());
        let bin = node.parent().unwrap_or(Path::new("/"));
        env.insert("PATH".to_string(), format!("{}:{}", bin.display(), crate::body::DEFAULT_PATH));
    } else {
        acp.push(item.executable.display().to_string());
    }
    acp.extend(item.args.iter().cloned());
    env.entry("SSL_CERT_FILE".to_string()).or_insert_with(|| "/etc/ssl/cert.pem".to_string());
    Spec {
        acp,
        env,
        read,
        bridge,
        caps: Limits::of_a_harness(),
        ..Spec::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_npx_package_must_name_an_exact_version() {
        for good in ["pkg@1.2.3", "@scope/pkg@1.2.3", "pkg@0.10.0-beta.1", "@scope/pkg@2.0.0+build5"] {
            assert!(pinned(good), "{good} is pinned");
        }
        for bad in ["pkg", "@scope/pkg", "pkg@latest", "pkg@^1.2.3", "pkg@~1.2.3", "pkg@>=1", "pkg@1", "pkg@1.2", "pkg@", "@scope/pkg@", "pkg@1.x", "pkg@*", "-g@1.2.3", "pkg @1.2.3", "pkg@1.2.3 other", "pkg@git+https://example.com/x.git", "pkg@file:../x", "pkg@npm:other@1.2.3"] {
            assert!(!pinned(bad), "{bad} is not pinned");
        }
    }

    #[test]
    fn a_path_from_an_archive_cannot_leave_the_install_folder() {
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/..", "..", "./", "//x"] {
            assert!(safe_rel(bad).is_err(), "{bad:?} must be refused");
        }
        assert_eq!(safe_rel("./bin/agent").unwrap(), PathBuf::from("bin/agent"));
        assert_eq!(safe_rel("agent").unwrap(), PathBuf::from("agent"));
    }

    #[test]
    fn a_registry_or_archive_url_is_https_or_loopback_without_credentials() {
        for good in ["https://cdn.example.com/a.json", "http://127.0.0.1:8080/r.json", "http://localhost:1/r", "http://[::1]:9/r"] {
            assert!(url_ok(good), "{good}");
        }
        for bad in ["", "http://example.com/r", "ftp://example.com/r", "https://user:pw@example.com/r", "https://user@example.com/r", "https:///path", "https://example.com/a b", "http://127.0.0.1.evil.com/r", "http://localhost.evil.com:80/r", "https://", "file:///etc/passwd"] {
            assert!(!url_ok(bad), "{bad:?} must be refused");
        }
        assert!(!url_ok(&format!("https://example.com/{}", "a".repeat(2100))));
    }

    #[test]
    fn an_id_or_version_that_names_a_folder_cannot_climb() {
        for bad in ["", ".x", "../x", "a/b", "a..b", "A", "-x", "a b"] {
            assert!(!id_ok(bad), "{bad:?}");
        }
        for bad in ["", ".1", "..", "1/2", "1..2", "-1", "1 2"] {
            assert!(!version_ok(bad), "{bad:?}");
        }
        assert!(id_ok("claude-acp") && version_ok("1.2.3-rc.1+b5"));
    }

    #[test]
    fn spec_for_carries_what_the_install_needs() {
        let item = Installed {
            id: "a".into(),
            name: "A".into(),
            version: "1".into(),
            distribution: "npx".into(),
            executable: PathBuf::from("/t/a/bin/a"),
            args: vec!["--x".into()],
            env: BTreeMap::from([("K".to_string(), "V".to_string())]),
            root: PathBuf::from("/t/a"),
            node: Some(PathBuf::from("/t/node/bin/node")),
        };
        let spec = spec_for(&item, Some(PathBuf::from("/b")));
        assert_eq!(spec.acp, ["/t/node/bin/node", "/t/a/bin/a", "--x"]);
        assert_eq!(spec.env.get("K").map(String::as_str), Some("V"));
        assert_eq!(spec.env.get("SSL_CERT_FILE").map(String::as_str), Some("/etc/ssl/cert.pem"));
        assert!(spec.env["PATH"].starts_with("/t/node/bin:"));
        assert_eq!(spec.read, [PathBuf::from("/t/a"), PathBuf::from("/t/node/bin/node")]);
        assert_eq!(spec.bridge, Some(PathBuf::from("/b")));
        assert_eq!(spec.caps, crate::body::Limits::of_a_harness());
        // without node the executable is run itself, and the cert file of the install is kept
        let mut plain = item.clone();
        plain.node = None;
        plain.env.insert("SSL_CERT_FILE".into(), "/mine".into());
        let spec = spec_for(&plain, None);
        assert_eq!(spec.acp, ["/t/a/bin/a", "--x"]);
        assert_eq!(spec.env["SSL_CERT_FILE"], "/mine");
        assert_eq!(spec.bridge, None);
    }
}
