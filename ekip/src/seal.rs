//! A sealed habitat: a folder, and an operating-system sandbox around whatever runs in it.
//!
//! Built on macOS Seatbelt, through `sandbox-exec`. The profile denies everything and then
//! allows by name: reading the system and the roots the body's configuration lists, reading and
//! writing the habitat's folder and its temporary folder, and connecting to loopback on the
//! ports it is given, which are the kernel's MCP server and this session's egress proxy.
//! Nothing else: not the swarm's folder, not the node's state folder, not the home folder, no
//! other host, no other port, no listening socket.
//!
//! The profile is text built from paths. A path that could not be written into it safely is
//! refused, and so is a habitat or a readable root that overlaps what must never be reachable.

use crate::body::{Habitat, Profile};
use crate::{bad, Error, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The program that applies a profile and runs a command under it.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// What every sealed body may read: the system, and nothing of any user.
const SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library/Apple",
    crate::body::DEVELOPER_TOOLS,
    "/Library/Preferences/Logging",
    "/private/etc",
    "/private/var/db/timezone",
    "/private/var/db/dyld",
    "/private/var/select",
];

/// The devices a process needs, each by name: nothing to read from, something that takes
/// what is written to it, randomness, and a process's own open descriptors. Not `/dev` as a
/// whole: the owner's terminals are devices too (`/dev/ttys*`), and any process of the same
/// account can open one, read what is typed there and write to it.
const DEVICES_READ: &[&str] = &["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/dtracehelper"];
const DEVICES_WRITE: &[&str] = &["/dev/null", "/dev/zero", "/dev/dtracehelper"];

/// Three names by which a process reaches what it already has open.
const OWN_DESCRIPTORS: &[&str] = &["/dev/stdin", "/dev/stdout", "/dev/stderr"];

/// Services of the system a process cannot start without. Each is a way out of the file rules,
/// so the list is short: who the user is, and the system's log. The notification service is
/// not on it: it keeps a number under any name for whoever asks, which two sealed bodies
/// could pass between them.
const MACH: &[&str] = &["com.apple.system.opendirectoryd.libinfo", "com.apple.logd", "com.apple.system.logger"];

/// Is a folder too wide to let a sealed body read: one that holds much besides what a body
/// needs? `/`, the home folder and whatever holds it, the folders where everything is
/// installed side by side, and any folder named `bin`, where programs of every kind sit
/// together. `Some` with the reason. A harness is let into its own package and its own
/// program, by name.
pub fn wide(path: &Path) -> Option<String> {
    // A folder is asked about under the name it was given and under the name it resolves to,
    // and each folder of the list is held against both: on macOS `/tmp`, `/var` and `/etc`
    // are links into `/private`, and whoever asks has usually resolved the path already.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let is = |folder: &Path| {
        let real = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        [path, resolved.as_path()].iter().any(|asked| *asked == folder || *asked == real)
    };
    let holds = |folder: &Path| {
        let real = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        [path, resolved.as_path()].iter().any(|asked| folder.starts_with(asked) || real.starts_with(asked))
    };
    let shared = [
        "/", "/usr", "/usr/local", "/opt", "/opt/homebrew", "/Users", "/Applications", "/Library", "/System", "/Volumes", "/bin", "/sbin", "/dev", "/home",
        "/private", "/etc", "/var", "/tmp", "/private/etc", "/private/var", "/private/tmp", "/private/var/tmp", "/private/var/folders",
    ];
    if shared.iter().any(|folder| is(Path::new(folder))) {
        return Some(format!("{} is shared by everything on this machine", path.display()));
    }
    if std::env::var_os("HOME").is_some_and(|home| holds(Path::new(&home))) {
        return Some(format!("{} is the home folder, or holds it", path.display()));
    }
    // every program of the account keeps its temporary files under this one
    if holds(&std::env::temp_dir()) {
        return Some(format!("{} is the account's temporary folder, or holds it", path.display()));
    }
    let path = resolved.as_path();
    if path.is_dir() && path.file_name().is_some_and(|name| name == "bin") {
        return Some(format!("{} is a folder of programs of every kind: name the one program", path.display()));
    }
    None
}

/// Can the operating system seal a habitat here?
pub fn available() -> bool {
    cfg!(target_os = "macos") && Path::new(SANDBOX_EXEC).exists()
}

/// What a sealed habitat allows beyond its own folder.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Files and folders the body may read and run, besides the system: its harness, the
    /// runtime of that harness.
    pub read: Vec<PathBuf>,
    /// Loopback ports the body may connect to.
    pub ports: Vec<u16>,
    /// The body may listen on ports of this machine's loopback address. It still connects to
    /// none but those in `ports`.
    pub listen: bool,
    /// The folder a swarm was started in, for a body that is to look at it: read whole, never
    /// written, nothing in it run. Except what is private there by its name (`PRIVATE`), and
    /// the swarm's own folder, which is in it and is one of `never`.
    pub project: Option<PathBuf>,
    /// What no habitat may reach, whatever else is allowed: the swarm's folder and the node's
    /// state folder. A habitat or a readable root that overlaps one of these is refused.
    pub never: Vec<PathBuf>,
}

pub struct Sealed {
    id: String,
    folder: PathBuf,
    tmp: PathBuf,
    read: Vec<PathBuf>,
    ports: Vec<u16>,
    listen: bool,
    project: Option<PathBuf>,
    never: Vec<PathBuf>,
}

/// What in a project's folder an agent with a model is not let read, by name, wherever in the
/// folder it is: what it says, and the end of a path that matches it. **A first list and no
/// guarantee.** It keeps the usual places of a credential from an agent that could put them
/// in the log, where the guard knows only what the node itself handed over. A secret in a
/// file of another name, or in a source file, is read.
pub const PRIVATE: &[(&str, &str)] = &[
    (".env and .env.*, as a file or as a folder with everything in it, and .envrc", r"/\.env(\.[^/]*)?(/.*)?"),
    (".netrc, .npmrc, .pypirc, .git-credentials, .htpasswd, .dockercfg", r"/\.(envrc|netrc|npmrc|pypirc|git-credentials|htpasswd|dockercfg)"),
    (".git, whole: its history holds every version of every file ever committed, and its config a remote's token", r"/\.git(/.*)?"),
    ("private keys by their usual names: id_rsa, id_dsa, id_ecdsa, id_ed25519", r"/id_(rsa|dsa|ecdsa|ed25519)"),
    ("*.pem, *.key, *.p8, *.p12, *.pfx, *.jks, *.keystore", r"/[^/]*\.(pem|key|p8|p12|pfx|jks|keystore)"),
    ("the folders .ssh, .aws, .gnupg, .kube and .docker", r"/\.(ssh|aws|gnupg|kube|docker)(/.*)?"),
    ("credentials.json, secrets.json, secrets.yml, secrets.yaml, terraform.tfvars, *.tfstate", r"/(credentials\.json|secrets\.(json|ya?ml)|terraform\.tfvars|[^/]*\.tfstate)"),
];

/// Is a path inside a project's folder one of `PRIVATE`? The same rule the profile's regular
/// expressions state, for whoever lists what is there before an agent starts.
pub fn private(inside: &Path) -> bool {
    let names: Vec<String> = inside.iter().map(|part| part.to_string_lossy().to_ascii_lowercase()).collect();
    let Some(last) = names.last() else { return false };
    let ext = |all: &[&str]| all.iter().any(|e| last.ends_with(&format!(".{e}")));
    names.iter().any(|name| name == ".env" || name.starts_with(".env.") || [".git", ".ssh", ".aws", ".gnupg", ".kube", ".docker"].contains(&name.as_str()))
        || [".envrc", ".netrc", ".npmrc", ".pypirc", ".git-credentials", ".htpasswd", ".dockercfg"].contains(&last.as_str())
        || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].contains(&last.as_str())
        || ext(&["pem", "key", "p8", "p12", "pfx", "jks", "keystore", "tfstate"])
        || ["credentials.json", "secrets.json", "secrets.yml", "secrets.yaml", "terraform.tfvars"].contains(&last.as_str())
}

/// A regular expression that matches in either case: each letter stands for both of its
/// forms. The sandbox matches a path as it was asked for, and a file system that takes no
/// notice of case opens `.ENV` for `.env`.
fn either_case(pattern: &str) -> String {
    pattern.chars().flat_map(|c| if c.is_ascii_alphabetic() { vec!['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']'] } else { vec![c] }).collect()
}

/// A path as the start of a regular expression of the profile language: every character that
/// means something there stands for itself.
fn literal(path: &Path) -> Result<String> {
    // refused for what cannot stand in a profile at all
    quoted(path)?;
    Ok(path.to_string_lossy().chars().flat_map(|c| if ".+*?()[]{}^$|".contains(c) { vec!['\\', c] } else { vec![c] }).collect())
}

/// A path as the sandbox sees it: resolved, with no link in it, and by its usual name.
fn real(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map(usual).map_err(|e| Error::Bad(format!("{}: {e}", path.display())))
}

/// On macOS every folder of the data volume has a second name under `/System/Volumes/Data`,
/// which resolving a path keeps as it is. The sandbox matches a file by its usual name only:
/// a rule that names the other one does nothing, and two names of one folder do not overlap
/// as text. So a resolved path under that folder is named without it, when that is the same
/// file.
fn usual(path: PathBuf) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let Ok(rest) = path.strip_prefix("/System/Volumes/Data") else { return path };
    let Ok(other) = std::fs::canonicalize(Path::new("/").join(rest)) else { return path };
    match (std::fs::metadata(&path), std::fs::metadata(&other)) {
        (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino() && other != path => other,
        _ => path,
    }
}

/// A path that does not have to be there yet, as the sandbox would see it once it is: the
/// part of it that is there resolved, and the rest as it is written.
fn real_or_planned(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    for at in path.ancestors() {
        if let Ok(found) = real(at) {
            return rest.into_iter().rev().fold(found, |acc: PathBuf, name| acc.join(name));
        }
        match at.file_name() {
            Some(name) => rest.push(name),
            None => break,
        }
    }
    path.to_path_buf()
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A path as a string of the profile language, or a refusal: a quote, a backslash or a control
/// character in a path could end the string and write a rule of its own.
fn quoted(path: &Path) -> Result<String> {
    let Some(text) = path.to_str() else { return bad("a path in a sandbox profile is UTF-8") };
    if !path.is_absolute() || text.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(Error::Bad(format!("{text:?} cannot be named in a sandbox profile")));
    }
    Ok(format!("\"{text}\""))
}

impl Sealed {
    /// A sealed habitat in `folder`, made if it is not there. Its temporary folder is beside
    /// it, and is emptied: nothing a session left there reaches the next.
    pub fn new(id: &str, folder: PathBuf, policy: Policy) -> Result<Sealed> {
        if !available() {
            return bad("this system cannot seal a habitat: sandbox-exec is not here");
        }
        // The habitat is named by the resolved path of the folder it is in, and its own name
        // as it is: its last part is never resolved. A body can take its own folder away and
        // leave a link in its place, and a profile written around what the link points at
        // would seal the next session around a folder of the owner's.
        let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else { return bad("a habitat is a folder inside another") };
        std::fs::create_dir_all(parent)?;
        let folder = real(parent)?.join(name);
        if !crate::inside::is_folder(&folder)? {
            std::fs::create_dir(&folder)?;
        }
        // a body can change the mode of its own folder, and the node needs to get in
        crate::inside::own(&folder)?;
        let mut tmp = folder.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        // Removing a tree follows no link in it, and removes a link at its own name as a
        // link. A tree can hold a folder nobody may write, with something in it: then its
        // folders are given back to their owner first, without following a link, and it is
        // removed after all. Otherwise one such folder would stop every later session.
        match std::fs::symlink_metadata(&tmp) {
            Ok(meta) if meta.is_dir() => {
                if std::fs::remove_dir_all(&tmp).is_err() {
                    crate::inside::unlock(&tmp)?;
                    std::fs::remove_dir_all(&tmp)?;
                }
            }
            Ok(_) => std::fs::remove_file(&tmp)?,
            Err(_) => {}
        }
        std::fs::create_dir(&tmp)?;
        if !crate::inside::is_folder(&folder)? || !crate::inside::is_folder(&tmp)? {
            return bad("a habitat's folder went away while it was being made");
        }
        Sealed::around(id, folder, tmp, policy)
    }

    /// The same habitat as `new` would make, to look at its profile: nothing is made, emptied
    /// or written. The folder it is in does not have to be there yet.
    pub fn shown(id: &str, folder: PathBuf, policy: Policy) -> Result<Sealed> {
        let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else { return bad("a habitat is a folder inside another") };
        // named as `new` names it once it has made the folders that are not there yet
        let folder = real_or_planned(parent).join(name);
        let mut tmp = folder.clone().into_os_string();
        tmp.push(".tmp");
        Sealed::around(id, folder, PathBuf::from(tmp), policy)
    }

    /// The checks every sealed habitat passes, whatever made its folders.
    fn around(id: &str, folder: PathBuf, tmp: PathBuf, policy: Policy) -> Result<Sealed> {
        let never: Vec<PathBuf> = policy.never.iter().map(|p| real(p)).collect::<Result<_>>()?;
        let read: Vec<PathBuf> = policy.read.iter().map(|p| real(p)).collect::<Result<_>>()?;
        for root in &read {
            if let Some(why) = wide(root) {
                return Err(Error::Bad(format!("a sealed body is not let read {}: {why}", root.display())));
            }
        }
        for kept in &never {
            for (what, path) in [("a habitat", &folder), ("a habitat's temporary folder", &tmp)].into_iter().chain(read.iter().map(|p| ("what a sealed body may read", p))) {
                if overlaps(path, kept) {
                    return Err(Error::Bad(format!("{what} ({}) overlaps what no habitat may reach ({})", path.display(), kept.display())));
                }
            }
        }
        // The folder a swarm was started in holds the swarm's own folder, which no habitat may
        // reach: the last rule of the profile takes that out again. So it may hold one of
        // `never`, where no other root may; it may not be inside one, be a wide folder, or
        // hold a habitat.
        let project = policy.project.as_deref().map(real).transpose()?;
        if let Some(project) = &project {
            if let Some(why) = wide(project) {
                return Err(Error::Bad(format!("an agent is not let read {}: {why}", project.display())));
            }
            if never.iter().any(|kept| project.starts_with(kept)) {
                return Err(Error::Bad(format!("the folder an agent may read ({}) is inside what no habitat may reach", project.display())));
            }
            if folder.starts_with(project) || tmp.starts_with(project) {
                return Err(Error::Bad(format!("a habitat ({}) is inside the folder its body may read ({}): keep habitats elsewhere", folder.display(), project.display())));
            }
        }
        Ok(Sealed { id: id.to_string(), folder, tmp, read, ports: policy.ports, listen: policy.listen, project, never })
    }

    /// The profile, for one program.
    pub fn profile_text(&self, program: Option<&Path>) -> Result<String> {
        let mut read: Vec<PathBuf> = SYSTEM_READ.iter().map(PathBuf::from).filter(|p| p.exists()).collect();
        read.extend(self.read.iter().cloned());
        if let Some(program) = program {
            for kept in &self.never {
                if overlaps(program, kept) {
                    return Err(Error::Bad(format!("the body's program ({}) is inside what no habitat may reach", program.display())));
                }
            }
            read.push(program.to_path_buf());
        }
        // a path is resolved one folder at a time, and each is looked at on the way
        let mut above: BTreeSet<PathBuf> = BTreeSet::new();
        for path in read.iter().chain([&self.folder, &self.tmp]).chain(&self.project) {
            above.extend(path.ancestors().skip(1).map(Path::to_path_buf));
        }
        // three names at the root are links into /private, and programs look at the link itself
        above.extend(["/etc", "/tmp", "/var"].map(PathBuf::from));
        let list = |paths: &[PathBuf]| -> Result<String> { Ok(paths.iter().map(|p| Ok(format!("(subpath {})", quoted(p)?))).collect::<Result<Vec<_>>>()?.join(" ")) };
        let readable = list(&read)?;
        let own = list(&[self.folder.clone(), self.tmp.clone()])?;
        let mut out = String::from("(version 1)\n(deny default)\n");
        out += "(allow process-fork)\n(allow signal (target same-sandbox))\n(allow process-info* (target same-sandbox))\n";
        out += "(allow sysctl-read)\n";
        out += &format!("(allow process-exec* {readable} {own})\n");
        out += &format!("(allow file-read* {readable})\n");
        out += &format!("(allow file-read* file-write* {own})\n");
        // The folder its swarm was started in: read, and nothing else. Then what is private
        // there by its name is taken out again, wherever in the folder it is.
        if let Some(project) = &self.project {
            out += &format!("(allow file-read* (subpath {}))\n", quoted(project)?);
            let at = literal(project)?;
            for (_, name) in PRIVATE {
                out += &format!("(deny file-read* file-write* (regex #\"^{at}(/.*)?{}$\"))\n", either_case(name));
            }
            // What no habitat may reach and is inside this folder, the swarm's own folder,
            // is denied by its name again at the end. Said here in either case as well: the
            // rule at the end names it as it is written, and the folder around it is open.
            for inside in self.never.iter().filter_map(|kept| kept.strip_prefix(project).ok()) {
                let rest = literal(&Path::new("/").join(inside))?;
                out += &format!("(deny file-read* file-write* (regex #\"^{at}{}(/.*)?$\"))\n", either_case(&rest));
            }
        }
        // Inside its two folders, and the two folders themselves may not be removed or moved:
        // a body does not take its habitat away and leave something else at its name. Only
        // that is denied: a program asks whether it may write into a folder before it puts a
        // temporary file there, and that question is about the folder itself.
        out += &format!("(deny file-write-unlink (literal {}) (literal {}))\n", quoted(&self.folder)?, quoted(&self.tmp)?);
        out += &format!("(allow file-read-metadata {})\n", above.iter().map(|p| Ok(format!("(literal {})", quoted(p)?))).collect::<Result<Vec<_>>>()?.join(" "));
        // the loader reads the root folder before anything else, and nothing starts without it
        out += "(allow file-read* (literal \"/\"))\n";
        // devices by name, and no terminal: not its own, since it has none, and not the owner's
        let literal = |names: &[&str]| names.iter().map(|name| format!("(literal \"{name}\")")).collect::<Vec<_>>().join(" ");
        out += &format!("(allow file-read* {} {} (subpath \"/dev/fd\"))\n", literal(DEVICES_READ), literal(OWN_DESCRIPTORS));
        out += &format!("(allow file-write-data file-ioctl {} {} (subpath \"/dev/fd\"))\n", literal(DEVICES_WRITE), literal(OWN_DESCRIPTORS));
        out += "(allow file-read-metadata (literal \"/dev\"))\n";
        out += &format!("(allow mach-lookup {})\n", MACH.iter().map(|name| format!("(global-name \"{name}\")")).collect::<Vec<_>>().join(" "));
        for port in &self.ports {
            out += &format!("(allow network-outbound (remote tcp \"localhost:{port}\"))\n");
        }
        // A harness that keeps a server of its own for its parts to talk to. It may listen on
        // this machine's loopback address, at any port: the language names one port or all.
        // It may still connect to none but the ports above, so what it listens on is reached
        // by programs outside the sandbox only.
        if self.listen {
            out += "(allow network-bind (local ip \"localhost:*\"))\n(allow network-inbound (local ip \"localhost:*\"))\n";
        }
        // said again last, so that no rule above can have opened them
        if !self.never.is_empty() {
            out += &format!("(deny file-read* file-write* process-exec* {})\n", list(&self.never)?);
        }
        Ok(out)
    }
}

impl Habitat for Sealed {
    fn id(&self) -> &str {
        &self.id
    }
    fn folder(&self) -> &Path {
        &self.folder
    }
    fn profile(&self) -> Profile {
        Profile::Sealed
    }
    fn tmp(&self) -> Option<&Path> {
        Some(&self.tmp)
    }
    fn command(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<Command> {
        let Some((program, args)) = argv.split_first() else { return bad("a body's command is empty") };
        if !Path::new(program).is_absolute() {
            return Err(Error::Bad(format!("in a sealed habitat a body's program is named by its full path, and \"{program}\" is not")));
        }
        let program = real(Path::new(program))?;
        let mut command = Command::new(SANDBOX_EXEC);
        command.arg("-p").arg(self.profile_text(Some(&program))?).arg("--").arg(&program).args(args);
        command.current_dir(&self.folder).env_clear().envs(env);
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_could_end_a_string_of_the_profile_is_refused() {
        assert!(quoted(Path::new("/tmp/a\") (allow default) (\"")).is_err());
        assert!(quoted(Path::new("/tmp/a\\")).is_err());
        assert!(quoted(Path::new("/tmp/a\nb")).is_err());
        assert!(quoted(Path::new("relative")).is_err());
        assert_eq!(quoted(Path::new("/tmp/a b")).unwrap(), "\"/tmp/a b\"");
    }

    #[test]
    fn r2_f1_a_wide_folder_is_wide_under_its_resolved_name_too() {
        // the callers resolve a path before they ask, and on macOS /tmp, /var and /etc are
        // links into /private
        for folder in ["/tmp", "/var", "/etc", "/private/tmp", "/private/var", "/private/etc", "/private/var/folders", "/private/var/tmp"] {
            assert!(wide(Path::new(folder)).is_some(), "{folder}");
            if let Ok(resolved) = std::fs::canonicalize(folder) {
                assert!(wide(&resolved).is_some(), "{folder} resolves to {}, which was let through", resolved.display());
            }
        }
        // the per-user temporary folder is under one of them, and a folder inside it is not wide
        assert!(wide(&std::env::temp_dir().join("ekip-some-folder-of-a-test")).is_none());
    }

    #[test]
    fn r2_f3_a_temporary_folder_a_body_locked_is_still_emptied() {
        use std::os::unix::fs::PermissionsExt;
        if !available() {
            return;
        }
        let base = std::env::temp_dir().join(format!("ekip-seal-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (habitat, theirs) = (base.join("habitats").join("one"), base.join("theirs"));
        std::fs::create_dir_all(theirs.join("kept")).unwrap();
        std::fs::write(theirs.join("kept").join("file"), b"the owner's").unwrap();
        std::fs::set_permissions(theirs.join("kept"), std::fs::Permissions::from_mode(0o500)).unwrap();
        let sealed = Sealed::new("one", habitat.clone(), Policy::default()).unwrap();
        let tmp = sealed.tmp().unwrap().to_path_buf();
        // what a session can leave: a folder it may not write, with something in it, one
        // inside another; and a link to a locked folder of someone else's
        std::fs::create_dir_all(tmp.join("locked").join("deeper")).unwrap();
        std::fs::write(tmp.join("locked").join("deeper").join("x"), b"x").unwrap();
        std::os::unix::fs::symlink(theirs.join("kept"), tmp.join("locked").join("link")).unwrap();
        std::fs::set_permissions(tmp.join("locked").join("deeper"), std::fs::Permissions::from_mode(0o500)).unwrap();
        std::fs::set_permissions(tmp.join("locked"), std::fs::Permissions::from_mode(0o500)).unwrap();
        drop(sealed);
        let again = Sealed::new("one", habitat.clone(), Policy::default());
        // put back what the test locked, whatever happened, so that it can be cleaned up
        let _ = std::fs::set_permissions(theirs.join("kept"), std::fs::Permissions::from_mode(0o700));
        let again = again.expect("the next session's habitat is made all the same");
        assert_eq!(std::fs::read_dir(again.tmp().unwrap()).unwrap().count(), 0, "and its temporary folder is empty");
        // the folder the link pointed at was not touched: not emptied, and not unlocked
        assert_eq!(std::fs::read(theirs.join("kept").join("file")).unwrap(), b"the owner's");
        // and a habitat or a temporary folder whose own mode a body took away is the node's again
        std::fs::set_permissions(&habitat, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(again.tmp().unwrap(), std::fs::Permissions::from_mode(0o000)).unwrap();
        drop(again);
        let third = Sealed::new("one", habitat.clone(), Policy::default());
        let _ = std::fs::set_permissions(&habitat, std::fs::Permissions::from_mode(0o700));
        assert!(third.is_ok(), "{:?}", third.err().map(|e| e.to_string()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_profile_denies_by_default_and_names_what_is_never_reachable_last() {
        if !available() {
            return;
        }
        let base = std::env::temp_dir().join(format!("ekip-seal-{}", std::process::id()));
        let (habitat, kept) = (base.join("habitats").join("one"), base.join("kept"));
        std::fs::create_dir_all(&kept).unwrap();
        let sealed = Sealed::new("one", habitat, Policy { read: vec![], ports: vec![4242], listen: false, project: None, never: vec![kept.clone()] }).unwrap();
        let text = sealed.profile_text(None).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(&lines[..2], ["(version 1)", "(deny default)"]);
        assert!(lines.last().unwrap().starts_with("(deny file-read* file-write* process-exec* (subpath ") && lines.last().unwrap().contains("kept"));
        assert_eq!(lines.iter().filter(|l| l.contains("network")).copied().collect::<Vec<_>>(), ["(allow network-outbound (remote tcp \"localhost:4242\"))"]);
        // a habitat inside what is kept, and a readable root around it, are both refused
        assert!(Sealed::new("two", kept.join("inside"), Policy { never: vec![kept.clone()], ..Policy::default() }).is_err());
        assert!(Sealed::new("three", base.join("habitats").join("three"), Policy { read: vec![base.clone()], never: vec![kept], ..Policy::default() }).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn what_is_never_reachable_is_held_and_named_by_its_usual_name_whatever_name_it_was_given() {
        use std::os::unix::fs::MetadataExt;
        if !available() {
            return;
        }
        let base = real(&std::env::temp_dir()).unwrap().join(format!("ekip-seal-alias-{}", std::process::id()));
        let (project, swarm) = (base.join("proj"), base.join("proj").join(".ekip"));
        std::fs::create_dir_all(&swarm).unwrap();
        // the same folder under the data volume's other name, where this machine has one
        let alias = Path::new("/System/Volumes/Data").join(swarm.strip_prefix("/").unwrap());
        let same = |a: &Path, b: &Path| std::fs::metadata(a).ok().zip(std::fs::metadata(b).ok()).is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino());
        if !same(&alias, &swarm) {
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        assert_eq!(real(&alias).unwrap(), swarm);
        let habitat = base.join("habitats").join("one");
        // a readable root that holds it is refused
        assert!(Sealed::shown("one", habitat.clone(), Policy { read: vec![project.clone()], never: vec![alias.clone()], ..Policy::default() }).is_err());
        // and inside the project it is denied by the name the sandbox matches
        let sealed = Sealed::shown("one", habitat, Policy { project: Some(project.clone()), never: vec![alias], ..Policy::default() }).unwrap();
        let text = sealed.profile_text(None).unwrap();
        assert!(text.lines().last().unwrap().contains(&format!("(subpath \"{}\")", swarm.display())), "{text}");
        assert!(!text.contains("/System/Volumes/Data"), "{text}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_habitat_shown_before_its_folder_is_there_is_named_and_refused_as_new_would() {
        if !available() {
            return;
        }
        // /tmp is a link into /private, and nothing under it is resolved while it is not there
        let base = Path::new("/tmp").join(format!("ekip-seal-shown-{}", std::process::id()));
        let kept = base.join("state");
        std::fs::create_dir_all(&kept).unwrap();
        let inside = kept.join("habitats").join("one");
        let shown = Sealed::shown("one", inside.clone(), Policy { never: vec![kept.clone()], ..Policy::default() });
        assert!(shown.is_err(), "a habitat inside what is kept was shown as allowed");
        assert!(!kept.join("habitats").exists(), "showing made nothing");
        let elsewhere = base.join("habitats").join("one");
        let shown = Sealed::shown("one", elsewhere.clone(), Policy::default()).unwrap();
        let made = Sealed::new("one", elsewhere, Policy::default()).unwrap();
        assert_eq!(shown.folder(), made.folder());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn shown(policy: Policy) -> Result<Sealed> {
        let base = real(&std::env::temp_dir()).unwrap().join("ekip-seal-never-made");
        Sealed::shown("one", base.join("habitats").join("one"), policy)
    }

    #[test]
    fn a_credential_by_its_usual_name_is_private_in_any_case_and_other_files_are_not() {
        for private_one in [
            "proj/.env", "proj/.env.local", "proj/.ENV", "proj/.env/anything", "proj/.envrc", "proj/.netrc", "proj/.npmrc", "proj/.pypirc", "proj/.git-credentials", "proj/.htpasswd",
            "proj/.dockercfg", "proj/.git/config", "proj/a/.git/HEAD", "proj/.ssh/known_hosts", "proj/.aws/credentials", "proj/.gnupg/x", "proj/.kube/config", "proj/.docker/config.json",
            "proj/id_rsa", "proj/id_dsa", "proj/id_ecdsa", "proj/ID_ED25519", "proj/a.pem", "proj/a.KEY", "proj/a.p8", "proj/a.p12", "proj/a.pfx", "proj/a.jks", "proj/a.keystore",
            "proj/x.tfstate", "proj/credentials.json", "proj/secrets.json", "proj/secrets.yml", "proj/secrets.yaml", "proj/terraform.tfvars",
        ] {
            assert!(private(Path::new(private_one)), "{private_one} was let through");
        }
        for open in [
            "proj/src/main.rs", "proj/environment", "proj/.gitignore", "proj/.environment", "proj/id_rsa.pub", "proj/monkey", "proj/key", "proj/pem", "proj/secrets.txt",
            "proj/credentials.json.md", "proj/a.tfvars", "proj/envrc", "proj/netrc", "proj/README.md",
        ] {
            assert!(!private(Path::new(open)), "{open} was held back");
        }
        assert!(!private(Path::new("")));
    }

    #[test]
    fn a_pattern_stands_for_each_letter_in_both_cases_and_leaves_the_rest_alone() {
        assert_eq!(either_case("/.env(/.*)?"), "/.[eE][nN][vV](/.*)?");
        assert_eq!(either_case("a1_"), "[aA]1_");
    }

    #[test]
    fn a_path_in_a_pattern_stands_for_itself() {
        assert_eq!(literal(Path::new("/a.b+c*d?(e)[f]{g}^h$i|j k")).unwrap(), r"/a\.b\+c\*d\?\(e\)\[f\]\{g\}\^h\$i\|j k");
        assert_eq!(literal(Path::new("/plain/path")).unwrap(), "/plain/path");
        assert!(literal(Path::new("/with\"quote")).is_err());
        assert!(literal(Path::new("relative")).is_err());
    }

    #[test]
    fn two_folders_overlap_when_one_is_inside_the_other_and_not_when_they_only_share_a_prefix() {
        assert!(overlaps(Path::new("/a/b"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(!overlaps(Path::new("/a/bc"), Path::new("/a/b")));
        assert!(!overlaps(Path::new("/a/b"), Path::new("/a/c")));
    }

    #[test]
    fn the_folders_that_hold_the_home_or_the_temporary_folder_are_wide_and_a_folder_in_them_is_not() {
        let temp = std::env::temp_dir();
        assert!(wide(&temp).is_some(), "the temporary folder");
        assert!(wide(temp.parent().unwrap()).is_some(), "what holds the temporary folder");
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_dir()) {
            assert!(wide(&home).is_some(), "the home folder");
            assert!(wide(home.parent().unwrap()).is_some(), "what holds the home folder");
        }
        for shared in ["/", "/usr", "/usr/local", "/bin", "/sbin", "/dev", "/Users", "/Applications", "/Library", "/System", "/opt", "/opt/homebrew", "/Volumes", "/home"] {
            assert!(wide(Path::new(shared)).is_some(), "{shared}");
        }
        let base = real(&temp).unwrap().join(format!("ekip-seal-wide-{}", std::process::id()));
        std::fs::create_dir_all(base.join("tool").join("bin")).unwrap();
        std::fs::create_dir_all(base.join("tool").join("binary")).unwrap();
        std::fs::write(base.join("tool").join("lib"), b"x").unwrap();
        // a folder named bin holds programs of every kind
        assert!(wide(&base.join("tool").join("bin")).unwrap().contains("name the one program"));
        assert!(wide(&base.join("tool")).is_none());
        assert!(wide(&base.join("tool").join("binary")).is_none());
        // a file is not a folder of programs, whatever its name
        std::fs::write(base.join("tool").join("sbin"), b"x").unwrap();
        std::fs::remove_dir_all(base.join("tool").join("binary")).unwrap();
        std::fs::write(base.join("tool").join("binary"), b"x").unwrap();
        assert!(wide(&base.join("tool").join("binary")).is_none());
        std::fs::remove_dir(base.join("tool").join("bin")).unwrap();
        std::fs::write(base.join("tool").join("bin"), b"x").unwrap();
        assert!(wide(&base.join("tool").join("bin")).is_none(), "a file named bin");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_wide_folder_is_refused_as_a_readable_root_and_as_the_project_with_its_reason() {
        let wide_one = shown(Policy { read: vec![PathBuf::from("/usr")], ..Policy::default() }).err().map(|e| e.to_string()).unwrap();
        assert!(wide_one.contains("not let read /usr") && wide_one.contains("shared by everything"), "{wide_one}");
        let project = shown(Policy { project: Some(PathBuf::from("/usr")), ..Policy::default() }).err().map(|e| e.to_string()).unwrap();
        assert!(project.contains("not let read /usr"), "{project}");
    }

    #[test]
    fn the_folder_an_agent_may_read_may_hold_what_is_never_reachable_but_not_be_inside_it_or_hold_a_habitat() {
        let base = real(&std::env::temp_dir()).unwrap().join(format!("ekip-seal-project-{}", std::process::id()));
        let (project, swarm, elsewhere) = (base.join("proj"), base.join("proj").join(".ekip"), base.join("elsewhere"));
        std::fs::create_dir_all(swarm.join("deeper")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let habitat = |at: &Path| at.join("habitats").join("one");
        let make = |folder: PathBuf, policy: Policy| Sealed::shown("one", folder, policy);
        // holds the swarm folder: allowed
        make(habitat(&elsewhere), Policy { project: Some(project.clone()), never: vec![swarm.clone()], ..Policy::default() }).unwrap();
        // inside it: refused
        let e = make(habitat(&elsewhere), Policy { project: Some(swarm.join("deeper")), never: vec![swarm.clone()], ..Policy::default() }).err().map(|e| e.to_string()).unwrap();
        assert!(e.contains("inside what no habitat may reach"), "{e}");
        // the habitat in it, or its temporary folder beside it: refused
        let e = make(habitat(&project), Policy { project: Some(project.clone()), ..Policy::default() }).err().map(|e| e.to_string()).unwrap();
        assert!(e.contains("is inside the folder its body may read"), "{e}");
        // an unrelated project and habitat: allowed
        make(habitat(&elsewhere), Policy { project: Some(project.clone()), ..Policy::default() }).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_profile_of_a_project_denies_what_is_private_there_and_the_swarm_folder_in_either_case() {
        let base = real(&std::env::temp_dir()).unwrap().join(format!("ekip-seal-profile-{}", std::process::id()));
        let (project, swarm) = (base.join("proj"), base.join("proj").join(".ekip"));
        std::fs::create_dir_all(&swarm).unwrap();
        let text = shown(Policy { project: Some(project.clone()), never: vec![swarm.clone()], ..Policy::default() }).unwrap().profile_text(None).unwrap();
        let at = project.display().to_string();
        assert!(text.contains(&format!("(allow file-read* (subpath \"{at}\"))")), "{text}");
        let denies = |what: &str| text.lines().filter(|l| l.starts_with("(deny file-read* file-write* (regex") && l.contains(what)).count();
        assert_eq!(text.lines().filter(|l| l.starts_with("(deny file-read* file-write* (regex")).count(), PRIVATE.len() + 1);
        assert_eq!(denies("[gG][iI][tT](/.*)?$"), 1);
        assert_eq!(denies(&format!("^{at}/\\.[eE][kK][iI][pP](/.*)?$")), 1, "{text}");
        // never read or written from inside the project, and the project is not written at all
        assert!(!text.contains(&format!("file-write* (subpath \"{at}\"")), "{text}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_program_inside_what_is_never_reachable_is_refused_and_any_other_is_let_run() {
        let base = real(&std::env::temp_dir()).unwrap().join(format!("ekip-seal-program-{}", std::process::id()));
        let kept = base.join("kept");
        std::fs::create_dir_all(&kept).unwrap();
        let sealed = shown(Policy { never: vec![kept.clone()], ..Policy::default() }).unwrap();
        assert!(sealed.profile_text(Some(&kept.join("tool"))).is_err());
        assert!(sealed.profile_text(Some(&base)).is_err());
        let text = sealed.profile_text(Some(&base.join("other").join("tool"))).unwrap();
        assert!(text.contains(&format!("(subpath \"{}\")", base.join("other").join("tool").display())));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_profile_names_the_ports_it_connects_to_and_binds_only_when_the_body_listens() {
        let quiet = shown(Policy { ports: vec![4000, 4001], ..Policy::default() }).unwrap().profile_text(None).unwrap();
        assert!(quiet.contains("(allow network-outbound (remote tcp \"localhost:4000\"))\n(allow network-outbound (remote tcp \"localhost:4001\"))\n"));
        assert!(!quiet.contains("network-bind") && !quiet.contains("network-inbound"));
        assert!(!quiet.contains("deny file-read* file-write* process-exec*"), "nothing is never reachable");
        let loud = shown(Policy { listen: true, ..Policy::default() }).unwrap().profile_text(None).unwrap();
        assert!(loud.contains("(allow network-bind (local ip \"localhost:*\"))") && loud.contains("(allow network-inbound (local ip \"localhost:*\"))"));
        assert!(!loud.contains("network-outbound"));
    }

    #[test]
    fn the_profile_lets_the_habitat_and_its_temporary_folder_be_written_but_not_taken_away() {
        let sealed = shown(Policy::default()).unwrap();
        let text = sealed.profile_text(None).unwrap();
        let (folder, tmp) = (sealed.folder().display().to_string(), sealed.tmp().unwrap().display().to_string());
        assert!(text.contains(&format!("(allow file-read* file-write* (subpath \"{folder}\") (subpath \"{tmp}\"))\n")), "{text}");
        assert!(text.contains("(allow process-exec* "), "{text}");
        assert!(text.contains(&format!("(deny file-write-unlink (literal \"{folder}\") (literal \"{tmp}\"))\n")), "{text}");
        // the folders above are looked at, as a name, and nothing more
        let parent = sealed.folder().parent().unwrap().display().to_string();
        assert!(text.contains(&format!("(literal \"{parent}\")")) && text.contains("(literal \"/tmp\")"), "{text}");
        assert!(!text.contains(&format!("(subpath \"{parent}\")")));
    }

    // Rule (comment in `profile_text`): a body does not take its habitat away and leave
    // something else at its name. Oracle: a real attempt under the operating system's sandbox.
    #[test]
    fn a_sealed_body_cannot_move_or_remove_its_habitat_or_its_temporary_folder() {
        if !available() {
            return;
        }
        let base = real(&std::env::temp_dir()).unwrap().join(format!("ekip-seal-unlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let habitat = base.join("habitats").join("one");
        let sealed = Sealed::new("one", habitat, Policy::default()).unwrap();
        let (folder, tmp) = (sealed.folder().to_path_buf(), sealed.tmp().unwrap().to_path_buf());
        let run = |argv: Vec<String>| {
            let mut command = sealed.command(&argv, &BTreeMap::new()).unwrap();
            command.output().unwrap()
        };
        // control: inside the folder a body may make and remove what it likes
        assert!(run(vec!["/bin/sh".into(), "-c".into(), "mkdir d && rmdir d".into()]).status.success(), "the control failed: the sandbox did not run the shell");
        for target in [&folder, &tmp] {
            for command in [format!("rmdir '{}'", target.display()), format!("mv '{}' '{}.moved'", target.display(), target.display())] {
                let out = run(vec!["/bin/sh".into(), "-c".into(), command.clone()]);
                assert!(!out.status.success(), "`{command}` succeeded in the sandbox");
                assert!(target.is_dir(), "`{command}` took the folder away");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // Rule (module doc): a body connects to loopback on the ports it is given "and nothing
    // else", also when it may listen. Oracle: the profile's network lines are exactly the ports.
    #[test]
    fn the_profile_names_no_network_but_the_given_ports_whatever_else_is_allowed() {
        if !available() {
            return;
        }
        let base = std::env::temp_dir().join(format!("ekip-seal-net-{}", std::process::id()));
        let sealed = Sealed::shown("one", base.join("habitats").join("one"), Policy { ports: vec![4242, 4343], listen: true, ..Policy::default() }).unwrap();
        let text = sealed.profile_text(None).unwrap();
        let outbound: Vec<&str> = text.lines().filter(|l| l.contains("network-outbound")).collect();
        assert_eq!(outbound, ["(allow network-outbound (remote tcp \"localhost:4242\"))", "(allow network-outbound (remote tcp \"localhost:4343\"))"]);
        assert!(!text.contains("(allow network*") && !text.contains("(allow default") && !text.contains("(remote ip"), "{text}");
        let none = Sealed::shown("one", base.join("habitats").join("one"), Policy::default()).unwrap().profile_text(None).unwrap();
        assert!(!none.contains("network-outbound") && !none.contains("network-bind"), "{none}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
