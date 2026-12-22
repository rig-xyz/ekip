//! Step 6e: official ACP Registry discovery/install, `ekip harnesses`, cleaner `ekip login`
//! (`--api-key`, `--from-env`), universal model-proxy routing in `ekip up`, and RFC 6749
//! refresh-token resolution in `model::resolve_secret`.

use kernel::meter::{Ledger, Prices, Provider};
use kernel::model::{Ask, Forward, Models, OAuthSecret, Route};
use kernel::registry;
use kernel::Kernel;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EKIP: &str = env!("CARGO_BIN_EXE_ekip");

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
    tools: PathBuf,
}

impl Bench {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let uniq = format!(
            "ekip-6e-{tag}-{}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let base = std::env::temp_dir().join(uniq);
        let dir = base.join("repo");
        let state = base.join("state");
        let tools = base.join("tools");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        Bench { base, dir, state, tools }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(EKIP);
        c.current_dir(&self.dir)
            .env("EKIP_STATE", &self.state)
            .env("EKIP_TOOLS", &self.tools)
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("EKIP_ACP_REGISTRY_URL")
            .env_remove("EKIP_LOGIN_URL")
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.command(args).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "args={args:?}\nstdout={out}\nstderr={err}");
        out
    }

    fn fed(&self, args: &[&str], input: &[u8]) -> (i32, String, String) {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn read_http(stream: &mut TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return (String::new(), String::new(), String::new());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + content_len {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let first = head.lines().next().unwrap_or("");
    let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
    let body = String::from_utf8_lossy(&buf[head_end..buf.len().min(head_end + content_len)]).into_owned();
    (path, head, body)
}

fn send_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn make_tar_gz(staging: &Path, filename: &str, contents: &[u8], out_tar: &Path) {
    std::fs::create_dir_all(staging).unwrap();
    let file = staging.join(filename);
    std::fs::write(&file, contents).unwrap();
    let status = Command::new("/usr/bin/tar")
        .args(["-czf"])
        .arg(out_tar)
        .arg("-C")
        .arg(staging)
        .arg(filename)
        .status()
        .unwrap();
    assert!(status.success(), "tar failed");
}

fn setup_fake_harnesses(b: &Bench, which: &[&str]) -> String {
    for adapter in ["claude-agent-acp", "codex-acp"] {
        let entry = b.tools.join("node_modules").join("@agentclientprotocol").join(adapter).join("dist");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("index.js"), "").unwrap();
    }
    let bin = b.base.join("prefix").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for program in which.iter().chain(&["node"]) {
        let path = bin.join(program);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    format!("{}:/usr/bin:/bin", bin.display())
}

#[test]
fn registry_search_install_body_and_harnesses() {
    let b = Bench::new("registry");
    let target = registry::platform_target().expect("supported test platform");
    let archive_path = b.base.join("demo-agent.tar.gz");
    make_tar_gz(&b.base.join("stage"), "demo-agent", b"#!/bin/sh\necho ok\n", &archive_path);
    let archive_bytes = Arc::new(std::fs::read(&archive_path).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let index_json = Arc::new(
        json!({
            "version": "1.0.0",
            "agents": [
                {
                    "id": "demo-agent",
                    "name": "Demo ACP Agent",
                    "version": "1.2.3",
                    "description": "A test ACP agent installed from a pinned binary archive",
                    "distribution": {
                        "binary": {
                            target: {
                                "archive": format!("http://127.0.0.1:{port}/demo-agent.tar.gz"),
                                "cmd": "./demo-agent",
                                "args": ["--acp"]
                            }
                        }
                    }
                },
                {
                    "id": "other-agent",
                    "name": "Other Agent",
                    "version": "0.4.0",
                    "description": "Another ACP registry entry",
                    "distribution": {
                        "npx": {
                            "package": "@example/other@0.4.0",
                            "args": ["acp"]
                        }
                    }
                }
            ]
        })
        .to_string(),
    );

    let archive_srv = archive_bytes.clone();
    let index_srv = index_json.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let (path, _, _) = read_http(&mut stream);
            match path.as_str() {
                "/registry.json" => send_http(&mut stream, "200 OK", "application/json", index_srv.as_bytes()),
                "/demo-agent.tar.gz" => send_http(&mut stream, "200 OK", "application/gzip", &archive_srv),
                _ => send_http(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
    });

    let registry_url = format!("http://127.0.0.1:{port}/registry.json");

    // Non-HTTPS, non-loopback registry URL is refused
    let out = b.command(&["harness", "search"]).env("EKIP_ACP_REGISTRY_URL", "http://example.com/registry.json").output().unwrap();
    assert_eq!(out.status.code(), Some(1));

    // Search with query returns only matching entry
    let out = b.command(&["harness", "search", "demo", "--json"]).env("EKIP_ACP_REGISTRY_URL", &registry_url).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "demo-agent");
    assert_eq!(rows[0]["version"], "1.2.3");

    // Search with no query lists all entries
    let out = b.command(&["harness", "search"]).env("EKIP_ACP_REGISTRY_URL", &registry_url).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("demo-agent") && text.contains("other-agent"), "{text}");

    // Install from registry
    let out = b.command(&["harness", "install", "demo-agent", "--json"]).env("EKIP_ACP_REGISTRY_URL", &registry_url).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let installed: registry::Installed = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(installed.id, "demo-agent");
    assert_eq!(installed.version, "1.2.3");
    assert_eq!(installed.distribution, "binary");
    assert!(installed.executable.is_file());

    // `ekip harness --json` (and `ekip harnesses --json` alias) lists the installed registry harness
    for verb in ["harness", "harnesses"] {
        let h_out = b.ok(&[verb, "--json"]);
        let h_doc: Value = serde_json::from_str(&h_out).unwrap();
        let reg = h_doc["registry"].as_array().unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0]["id"], "demo-agent");
        assert_eq!(reg[0]["body_command"], "ekip body demo-agent --harness demo-agent");
    }

    // Wire into a swarm body with the SAME unified `--harness <id>` flag
    b.ok(&["init", "--as", "ada"]);
    let (code, _out, err) = b.run(&["body", "demo", "--harness", "demo-agent"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("--model-host"), "should remind about outbound network in sealed mode: {err}");
    let spec: Value = serde_json::from_str(b.ok(&["body", "demo"]).trim()).unwrap();
    let acp = spec["acp"].as_array().unwrap();
    assert_eq!(acp[0].as_str().unwrap(), installed.executable.to_str().unwrap());
    assert_eq!(acp[1].as_str().unwrap(), "--acp");
}

#[test]
fn registry_rejects_archive_path_traversal() {
    let b = Bench::new("registry-traversal");
    let target = registry::platform_target().expect("supported test platform");

    // Build a malicious tar containing a `../escape` entry using Python's tarfile module
    let evil_tar = b.base.join("evil.tar.gz");
    let status = Command::new("python3")
        .args([
            "-c",
            "import io, sys, tarfile\nwith tarfile.open(sys.argv[1], 'w:gz') as t:\n  info = tarfile.TarInfo('../escape')\n  data = b'pwn'\n  info.size = len(data)\n  t.addfile(info, io.BytesIO(data))\n",
        ])
        .arg(&evil_tar)
        .status()
        .unwrap();
    assert!(status.success());
    let tar_bytes = Arc::new(std::fs::read(&evil_tar).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = read_http(&mut stream);
            send_http(&mut stream, "200 OK", "application/gzip", &tar_bytes);
        }
    });

    let agent = registry::RegistryAgent {
        id: "evil-agent".into(),
        name: "Evil".into(),
        version: "1.0.0".into(),
        description: String::new(),
        repository: None,
        distribution: registry::Distribution {
            binary: Some(BTreeMap::from([(
                target.to_string(),
                registry::BinaryTarget {
                    archive: format!("http://127.0.0.1:{port}/evil.tar.gz"),
                    cmd: "escape".into(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
            )])),
            npx: None,
            uvx: None,
        },
    };
    let err = registry::install_agent(&b.tools, &agent).unwrap_err();
    assert!(err.to_string().contains("unsafe"), "{err}");
    assert!(!b.tools.join("registry").join("evil-agent").join("1.0.0").join("escape").exists());
}

#[cfg(unix)]
#[test]
fn registry_rejects_archive_symlink_escape() {
    let b = Bench::new("registry-symlink");
    let target = registry::platform_target().expect("supported test platform");

    // A tar entry with a clean relative name ("demo-bin") that is a symlink pointing outside
    // the extract directory passes `safe_rel` and must be rejected after canonicalization.
    let evil_tar = b.base.join("symlink.tar.gz");
    let status = Command::new("python3")
        .args([
            "-c",
            "import sys, tarfile\nwith tarfile.open(sys.argv[1], 'w:gz') as t:\n  info = tarfile.TarInfo('demo-bin')\n  info.type = tarfile.SYMTYPE\n  info.linkname = '/bin/sh'\n  t.addfile(info)\n",
        ])
        .arg(&evil_tar)
        .status()
        .unwrap();
    assert!(status.success());
    let tar_bytes = Arc::new(std::fs::read(&evil_tar).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = read_http(&mut stream);
            send_http(&mut stream, "200 OK", "application/gzip", &tar_bytes);
        }
    });

    let agent = registry::RegistryAgent {
        id: "symlink-agent".into(),
        name: "Symlink".into(),
        version: "1.0.0".into(),
        description: String::new(),
        repository: None,
        distribution: registry::Distribution {
            binary: Some(BTreeMap::from([(
                target.to_string(),
                registry::BinaryTarget {
                    archive: format!("http://127.0.0.1:{port}/symlink.tar.gz"),
                    cmd: "./demo-bin".into(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
            )])),
            npx: None,
            uvx: None,
        },
    };
    let err = registry::install_agent(&b.tools, &agent).unwrap_err();
    assert!(err.to_string().contains("escapes its install folder"), "{err}");
    assert!(!b.tools.join("registry").join("symlink-agent").join("installed.json").exists());
}

#[test]
fn oauth_secret_refreshes_persists_and_routes_through_model_proxy() {
    let b = Bench::new("oauth-refresh");
    std::env::set_var("EKIP_STATE", &b.state);
    let k = Kernel::init(&b.dir, "ada").unwrap();

    // 1. Plain string secret passes through unchanged
    k.store.swarm_secrets().save("plain", b"  sk-plain-api-key-123  \n").unwrap();
    assert_eq!(kernel::model::resolve_secret(&k.store, "plain", 1_000).unwrap(), "sk-plain-api-key-123");

    // 2. Expired OAuthSecret triggers RFC 6749 refresh, rotates tokens, and saves back to originating vault
    let token_hits = Arc::new(AtomicUsize::new(0));
    let seen_form = Arc::new(Mutex::new(String::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits_srv = token_hits.clone();
    let form_srv = seen_form.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let (path, _, body) = read_http(&mut stream);
            hits_srv.fetch_add(1, Ordering::SeqCst);
            if path == "/token" {
                *form_srv.lock().unwrap() = body;
                let resp = json!({
                    "access_token": "fresh-access-token-abcdef12345",
                    "refresh_token": "rotated-refresh-token-xyz98765",
                    "expires_in": 3600
                })
                .to_string();
                send_http(&mut stream, "200 OK", "application/json", resp.as_bytes());
            } else {
                send_http(&mut stream, "401 Unauthorized", "application/json", b"{\"error\":\"invalid_grant\"}");
            }
        }
    });

    let initial = OAuthSecret {
        access_token: "old-access-token-1234567890".into(),
        refresh_token: Some("old-refresh-token-9876543210".into()),
        expires_at: Some(100_000),
        token_endpoint: Some(format!("http://127.0.0.1:{port}/token")),
        client_id: Some("ekip-client".into()),
        resource: None,
        extra: BTreeMap::new(),
    };
    k.store.swarm_secrets().save("oauth-demo", &serde_json::to_vec(&initial).unwrap()).unwrap();

    // At now=50_000 (within 60s skew of 100_000) -> refreshes!
    let token = kernel::model::resolve_secret(&k.store, "oauth-demo", 50_000).unwrap();
    assert_eq!(token, "fresh-access-token-abcdef12345");
    assert_eq!(token_hits.load(Ordering::SeqCst), 1);
    let form = seen_form.lock().unwrap().clone();
    assert!(form.contains("grant_type=refresh_token"), "{form}");
    assert!(form.contains("refresh_token=old-refresh-token-9876543210"), "{form}");
    assert!(form.contains("client_id=ekip-client"), "{form}");

    // Persisted back to the swarm vault with updated fields
    let saved_bytes = k.store.swarm_secrets().load("oauth-demo").unwrap().unwrap();
    let saved: OAuthSecret = serde_json::from_slice(&saved_bytes).unwrap();
    assert_eq!(saved.access_token, "fresh-access-token-abcdef12345");
    assert_eq!(saved.refresh_token.as_deref(), Some("rotated-refresh-token-xyz98765"));
    assert_eq!(saved.expires_at, Some(50_000 + 3_600_000));

    // Calling again while still fresh does NOT hit the token endpoint
    let token2 = kernel::model::resolve_secret(&k.store, "oauth-demo", 60_000).unwrap();
    assert_eq!(token2, "fresh-access-token-abcdef12345");
    assert_eq!(token_hits.load(Ordering::SeqCst), 1);

    // Rejected refresh returns clean error without leaking secrets
    let bad = OAuthSecret {
        access_token: "secret-access-should-not-leak".into(),
        refresh_token: Some("secret-refresh-should-not-leak".into()),
        expires_at: Some(1_000),
        token_endpoint: Some(format!("http://127.0.0.1:{port}/reject")),
        client_id: None,
        resource: None,
        extra: BTreeMap::new(),
    };
    k.store.swarm_secrets().save("oauth-bad", &serde_json::to_vec(&bad).unwrap()).unwrap();
    let err = kernel::model::resolve_secret(&k.store, "oauth-bad", 2_000).unwrap_err().to_string();
    assert!(err.contains("401"), "{err}");
    assert!(!err.contains("secret-access-should-not-leak") && !err.contains("secret-refresh-should-not-leak"), "{err}");

    // 3. Forward model proxy forwards the resolved credential while client only sends stand_in
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let up_port = upstream.local_addr().unwrap().port();
    let seen_auth = Arc::new(Mutex::new(String::new()));
    let auth_srv = seen_auth.clone();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = upstream.accept() {
            let (_, head, _) = read_http(&mut s);
            *auth_srv.lock().unwrap() = head;
            let body = r#"{"id":"resp_1","usage":{"input_tokens":10,"output_tokens":5}}"#;
            send_http(&mut s, "200 OK", "application/json", body.as_bytes());
        }
    });

    let lease = Forward
        .lease(Ask {
            route: Route {
                provider: Provider::Openai,
                upstream: format!("http://127.0.0.1:{up_port}"),
                secret: "oauth-demo".into(),
                header: "authorization".into(),
                scheme: "Bearer ".into(),
            },
            credential: token.clone(),
            stand_in: "ekip-stand-in-00112233".into(),
            session: "sess-1".into(),
            ledger: Arc::new(Ledger::default()),
            prices: Prices::default(),
            journal: None,
        })
        .unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", lease.port())).unwrap();
    let req_body = r#"{"model":"gpt-6-luna","input":"hi"}"#;
    write!(
        client,
        "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer ekip-stand-in-00112233\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{req_body}",
        req_body.len()
    )
    .unwrap();
    let mut resp = String::new();
    let _ = client.read_to_string(&mut resp);
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    let _ = lease.finish(Duration::from_millis(200));

    let upstream_head = seen_auth.lock().unwrap().to_lowercase();
    assert!(upstream_head.contains("authorization: bearer fresh-access-token-abcdef12345"), "{upstream_head}");
    assert!(!upstream_head.contains("ekip-stand-in-00112233"), "{upstream_head}");
}

#[test]
fn login_flags_and_universal_metered_routing_in_up() {
    let b = Bench::new("login-up");
    let path = setup_fake_harnesses(&b, &["claude", "codex", "agy"]);

    // Mock Anthropic proof endpoint for `login claude --from-env`
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = read_http(&mut s);
            send_http(&mut s, "200 OK", "application/json", b"{\"id\":\"msg_1\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}");
        }
    });

    // 1. `ekip login claude --from-env`
    let out = b
        .command(&["login", "claude", "--from-env"])
        .env("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-env-secret-token")
        .env("EKIP_LOGIN_URL", format!("http://127.0.0.1:{port}"))
        .output()
        .unwrap();
    let combined = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{combined}");
    assert!(!combined.contains("sk-ant-oat01-env-secret-token"), "token leaked: {combined}");
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("claude")).unwrap(), "sk-ant-oat01-env-secret-token");

    // 2. `ekip login codex --api-key` (stdin) and `--from-env`
    let (code, out, err) = b.fed(&["login", "codex", "--api-key"], b"sk-openai-stdin-secret\n");
    assert_eq!(code, 0, "{out}{err}");
    assert!(!out.contains("sk-openai-stdin-secret") && !err.contains("sk-openai-stdin-secret"));
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("openai")).unwrap(), "sk-openai-stdin-secret");

    let out = b.command(&["login", "codex", "--from-env"]).env("OPENAI_API_KEY", "sk-openai-env-secret").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("openai")).unwrap(), "sk-openai-env-secret");

    // 3. `ekip login agy --api-key` and `--from-env`
    let (code, out, err) = b.fed(&["login", "agy", "--api-key"], b"AIza-gemini-stdin-secret\n");
    assert_eq!(code, 0, "{out}{err}");
    assert!(!out.contains("AIza-gemini-stdin-secret") && !err.contains("AIza-gemini-stdin-secret"));
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("gemini")).unwrap(), "AIza-gemini-stdin-secret");

    let out = b.command(&["login", "agy", "--from-env"]).env("GEMINI_API_KEY", "AIza-gemini-env-secret").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(b.state.join("secrets").join("gemini")).unwrap(), "AIza-gemini-env-secret");

    // 4. `ekip harnesses --json` reports all three ready and metered
    let h_out = b.command(&["harnesses", "--json"]).env("PATH", &path).output().unwrap();
    assert_eq!(h_out.status.code(), Some(0), "{}", String::from_utf8_lossy(&h_out.stderr));
    let h_doc: Value = serde_json::from_slice(&h_out.stdout).unwrap();
    for id in ["claude", "codex", "agy"] {
        let row = h_doc["builtin"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row["status"], "ready", "{row}");
        assert_eq!(row["metered"], true, "{row}");
    }

    // 5. `ekip up --make` routes ALL THREE harnesses through the model proxy with zero secrets in sandbox
    let up_out = b.command(&["up", "--sealed", "--make", "--as", "ada"]).env("PATH", &path).output().unwrap();
    let up_text = format!("{}{}", String::from_utf8_lossy(&up_out.stdout), String::from_utf8_lossy(&up_out.stderr));
    assert_eq!(up_out.status.code(), Some(0), "{up_text}");
    assert!(!up_text.contains("every body but claude"), "all API-key harnesses should now be metered: {up_text}");

    for name in ["claude", "codex", "agy", "orchestrator"] {
        let body: Value = serde_json::from_str(b.ok(&["body", name]).trim()).unwrap();
        assert!(body.get("metered").is_some(), "{name} should be metered: {body}");
        assert!(body.get("secret_env").is_none(), "{name} should have no secret_env: {body}");
        assert!(body.get("model_hosts").is_none(), "{name} should have no direct model_hosts tunnel: {body}");
    }
}
