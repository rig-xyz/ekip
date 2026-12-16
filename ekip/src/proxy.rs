//! The egress proxy: the one way from a sealed habitat to a host that is not this machine.
//!
//! An HTTP CONNECT proxy on loopback, one listener for each session, so that the port alone
//! says whose connection it is: a sealed body can reach its own proxy and no other. Each
//! listener has a list of hosts, and opens a tunnel to those and to nothing else. It holds no
//! credential and reads no content: after `200` the bytes are the body's and the host's, and
//! they are TLS. This is what makes "no network unless granted" enforceable, and the place a
//! model proxy that holds the login would take.
//!
//! Plain threads and blocking sockets: a few bodies, a few connections each.

use crate::{Error, Result};
use std::io::{Read, Write};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One attempt of a body to reach a host.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Reached {
    pub host: String,
    pub port: u16,
    pub allowed: bool,
}

/// What the node asks for a session: a way out limited to these hosts.
pub trait Egress: Send {
    fn lease(&self, hosts: &[String]) -> Result<Box<dyn Lease>>;
}

/// A session's way out, for as long as this is kept.
pub trait Lease: Send {
    /// The loopback port the body is told, and the only one besides the kernel's it can reach.
    fn port(&self) -> u16;
    /// What the body tried to reach so far.
    fn seen(&self) -> Vec<Reached>;
}

/// How many attempts a lease remembers.
const SEEN_MAX: usize = 1000;
/// How long a client has to say where it wants to go, and the proxy to get there.
const PATIENCE: Duration = Duration::from_secs(15);
/// The largest request head read before giving up.
const HEAD_MAX: usize = 8192;
/// How many connections a session's proxy serves at once, whatever they are doing: waiting to
/// say where they go, connecting, or tunnelling. Each is two threads and two descriptors of
/// the node's, and a body decides how many it opens.
pub const TUNNELS_MAX: usize = 32;

/// A host and a port from text: `host`, `host:port`, an IPv6 address bare or in brackets,
/// with or without a port. Lower case, with no dot at the end. The port is `None` when the
/// text names none. The whole text is `None` when what follows the host is not a port: a
/// port is a number from 1 to 65535, after one colon, and nothing comes after it.
fn host_port(text: &str) -> Option<(String, Option<u16>)> {
    let name = |host: &str| host.trim_end_matches('.').to_ascii_lowercase();
    let port = |text: &str| text.parse::<u16>().ok().filter(|port| *port != 0);
    let text = text.trim();
    if let Some((host, after)) = text.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        return match after.strip_prefix(':') {
            Some(number) => port(number).map(|port| (name(host), Some(port))),
            None => after.is_empty().then(|| (name(host), None)),
        };
    }
    // an IPv6 address written without brackets has colons of its own, and no port
    if text.parse::<Ipv6Addr>().is_ok() {
        return Some((name(text), None));
    }
    match text.rsplit_once(':') {
        Some((host, number)) => port(number).map(|port| (name(host), Some(port))),
        None => Some((name(text), None)),
    }
}

/// A host as a list names it: with no port, port 443. `None` for text that names no host.
fn entry(text: &str) -> Option<(String, u16)> {
    host_port(text).map(|(host, port)| (host, port.unwrap_or(443)))
}

/// Is a host of a list written so that it names something: a name or an address, and a port
/// if any? For whoever writes an entry, before a session finds out.
pub fn well_formed(text: &str) -> bool {
    let Some((host, _)) = host_port(text) else { return false };
    let named = !host.is_empty() && host.len() <= 253 && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == ':');
    // what is left after a port is taken off holds a colon only when it is an address
    named && (!host.contains(':') || host.parse::<Ipv6Addr>().is_ok()) && !host.starts_with(['.', '-'])
}

/// Is this an address out in the world: not this machine, not a private network, not a
/// link-local or special one?
fn public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(a) => {
            let o = a.octets();
            // shared address space (100.64.0.0/10) and the block that names "this network"
            let shared = o[0] == 100 && (o[1] & 0xc0) == 64;
            // set aside for measuring networks (198.18.0.0/15), and never given out (240.0.0.0/4)
            let aside = (o[0] == 198 && (o[1] & 0xfe) == 18) || o[0] >= 240;
            !(a.is_loopback() || a.is_private() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.is_documentation() || shared || aside || o[0] == 0)
        }
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(mapped) => public(IpAddr::V4(mapped)),
            None => {
                let s = a.segments();
                let carried = IpAddr::V4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
                // an IPv4 address carried through a translator (64:ff9b::/96) is as public as
                // that address: on a network that has only IPv6, every IPv4 host is reached
                // this way, and so would this machine's own addresses be
                if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                    return public(carried);
                }
                // the old way to write an IPv4 address (::/96, which holds :: and ::1), a
                // translator's local prefix (64:ff9b:1::/48), unique local (fc00::/7),
                // link-local (fe80::/10), the old site-local (fec0::/10), documentation
                // (2001:db8::/32)
                let special = s[..6] == [0; 6] || s[..3] == [0x64, 0xff9b, 1] || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 || (s[0] == 0x2001 && s[1] == 0xdb8);
                !(a.is_multicast() || special)
            }
        },
    }
}

/// May a tunnel to a listed host go to this address? An address out in the world: yes. This
/// machine, a private network or a link-local address: only when the entry itself names it,
/// as an address or as `localhost`. A name on the list that resolves to such an address
/// does not open it: whoever answers for the name would be choosing what the body reaches
/// on the owner's machine and network, the kernel's own port among it.
fn opens(host: &str, addr: IpAddr) -> bool {
    public(addr) || host.parse::<IpAddr>().is_ok() || (host == "localhost" && addr.is_loopback())
}

/// The proxy built here: tunnels, by host name, and nothing else.
#[derive(Clone, Copy, Debug, Default)]
pub struct Connect;

struct Shared {
    allowed: Vec<(String, u16)>,
    stop: AtomicBool,
    seen: Mutex<Vec<Reached>>,
    /// The connections being served, each with its streams once it is a tunnel. A connection
    /// is in here from the moment it is accepted to the moment its thread ends.
    open: Mutex<HashMap<u64, Vec<TcpStream>>>,
    next: AtomicU64,
}

/// A connection's place among those a session may have at once. Given back when dropped.
struct Slot {
    shared: Arc<Shared>,
    id: u64,
}

impl Shared {
    fn open(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Vec<TcpStream>>> {
        self.open.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A place for one more connection, if the session is still open and has room.
    fn slot(self: &Arc<Self>) -> Option<Slot> {
        let mut open = self.open();
        if self.stop.load(Ordering::SeqCst) || open.len() >= TUNNELS_MAX {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        open.insert(id, Vec::new());
        Some(Slot { shared: self.clone(), id })
    }
}

impl Slot {
    /// The connection became a tunnel: its streams are kept, so that the session's end can
    /// end it. `false` when the session ended meanwhile: then there is no tunnel.
    fn tunnel(&self, streams: Vec<TcpStream>) -> bool {
        let mut open = self.shared.open();
        // looked at under the same lock the session's end takes: a tunnel is either in the
        // table when the end comes, or does not start
        if self.shared.stop.load(Ordering::SeqCst) {
            return false;
        }
        open.insert(self.id, streams);
        true
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.shared.open().remove(&self.id);
    }
}

pub struct Tunnel {
    port: u16,
    shared: Arc<Shared>,
    /// Held and never served: the same port on the IPv6 loopback. The sandbox's rule for a
    /// port says `localhost`, which is both, so nothing else may be listening there.
    _other: Option<TcpListener>,
}

/// A listener on the IPv4 loopback at a port the system picks, and the same port held on the
/// IPv6 loopback where there is one. A sandbox profile can name a local port only as
/// `localhost:<port>`, which matches both addresses: so both are the node's.
pub fn loopback() -> std::io::Result<(TcpListener, Option<TcpListener>)> {
    let mut last = None;
    for _ in 0..16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(other) => return Ok((listener, Some(other))),
            // someone has that port there: another one
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => last = Some(e),
            // no IPv6 loopback on this machine: nothing to hold
            Err(_) => return Ok((listener, None)),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free port on both loopback addresses")))
}

impl Egress for Connect {
    fn lease(&self, hosts: &[String]) -> Result<Box<dyn Lease>> {
        let (listener, other) = loopback()?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared { allowed: hosts.iter().filter_map(|h| entry(h)).collect(), stop: AtomicBool::new(false), seen: Mutex::new(Vec::new()), open: Mutex::new(HashMap::new()), next: AtomicU64::new(0) });
        let inside = shared.clone();
        std::thread::Builder::new()
            .name("egress".into())
            .spawn(move || {
                for client in listener.incoming() {
                    if inside.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(client) = client else { continue };
                    // a thread only for a connection that has a place: a body decides how
                    // many connections it opens, and must not decide how many threads the
                    // node starts
                    let Some((client, slot)) = admit(&inside, client) else { continue };
                    // if no thread can be had, the connection and its place end here
                    let spawned = std::thread::Builder::new().name("tunnel".into()).spawn(move || serve(client, &slot));
                    drop(spawned);
                }
            })
            .map_err(|e| Error::Bad(format!("the egress proxy: {e}")))?;
        Ok(Box::new(Tunnel { port, shared, _other: other }))
    }
}

impl Lease for Tunnel {
    fn port(&self) -> u16 {
        self.port
    }
    fn seen(&self) -> Vec<Reached> {
        self.shared.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for Tunnel {
    /// The session is over: no new tunnel, and the open ones end.
    fn drop(&mut self) {
        {
            let mut open = self.shared.open();
            self.shared.stop.store(true, Ordering::SeqCst);
            for stream in open.values_mut().flat_map(|streams| streams.drain(..)) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        // the listener is waiting in `accept`: one connection lets it see the flag
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(200));
    }
}

fn answer(client: &mut TcpStream, status: &str) {
    let _ = client.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = client.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
}

/// A connection just accepted, on the thread that accepted it: its place among those the
/// session may have at once, or, when all are taken, an answer at once and no thread. Nothing
/// here waits for the client: the answer is smaller than a socket's buffer and is written
/// without blocking, so a client that reads nothing holds nothing up.
fn admit(shared: &Arc<Shared>, mut client: TcpStream) -> Option<(TcpStream, Slot)> {
    match shared.slot() {
        Some(slot) => Some((client, slot)),
        None => {
            let _ = client.set_nonblocking(true);
            let _ = client.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            None
        }
    }
}

fn serve(mut client: TcpStream, slot: &Slot) {
    let shared = &slot.shared;
    let _ = client.set_read_timeout(Some(PATIENCE));
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    // one byte at a time: nothing past the blank line is the proxy's to read
    while !head.ends_with(b"\r\n\r\n") {
        match client.read(&mut byte) {
            Ok(1) if head.len() < HEAD_MAX => head.push(byte[0]),
            _ => return,
        }
    }
    let line = String::from_utf8_lossy(&head);
    let mut words = line.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    if method != "CONNECT" {
        // a request that is not a tunnel would have to be read, and this proxy reads nothing
        return answer(&mut client, "405 Method Not Allowed");
    }
    let Some((host, Some(port))) = host_port(target) else { return answer(&mut client, "400 Bad Request") };
    let listed = shared.allowed.iter().any(|(h, p)| *h == host && *p == port);
    // a listed name is connected to only at an address it may open (see `opens`)
    let found: Vec<std::net::SocketAddr> = if listed { (host.as_str(), port).to_socket_addrs().map(|all| all.collect()).unwrap_or_default() } else { Vec::new() };
    let to: Vec<&std::net::SocketAddr> = found.iter().filter(|addr| opens(&host, addr.ip())).collect();
    let allowed = listed && (found.is_empty() || !to.is_empty());
    {
        let mut seen = shared.seen.lock().unwrap_or_else(|p| p.into_inner());
        if seen.len() < SEEN_MAX {
            seen.push(Reached { host: host.clone(), port, allowed });
        }
    }
    if !allowed || shared.stop.load(Ordering::SeqCst) {
        return answer(&mut client, "403 Forbidden");
    }
    let Some(upstream) = to.into_iter().find_map(|addr| TcpStream::connect_timeout(addr, PATIENCE).ok()) else { return answer(&mut client, "502 Bad Gateway") };
    let (Ok(mut from_client), Ok(mut to_upstream), Ok(kept_client), Ok(kept_upstream)) = (client.try_clone(), upstream.try_clone(), client.try_clone(), upstream.try_clone()) else { return };
    // connecting can take a while, and the session may have ended meanwhile
    if !slot.tunnel(vec![kept_client, kept_upstream]) {
        return answer(&mut client, "403 Forbidden");
    }
    if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").is_err() {
        return;
    }
    let _ = client.set_read_timeout(None);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_upstream);
        let _ = to_upstream.shutdown(Shutdown::Write);
    });
    let (mut from_upstream, mut to_client) = (upstream, client);
    let _ = std::io::copy(&mut from_upstream, &mut to_client);
    // one side is done: the other is ended too, so that neither thread waits on a peer that
    // never closes its half
    let _ = to_client.shutdown(Shutdown::Both);
    let _ = from_upstream.shutdown(Shutdown::Both);
    let _ = up.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(port: u16, target: &str) -> (TcpStream, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        (stream, String::from_utf8_lossy(&head).lines().next().unwrap_or("").to_string())
    }

    /// A host that says one line and repeats what it is told.
    fn echo() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 || stream.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    #[test]
    fn a_host_on_the_list_gets_a_tunnel_and_any_other_is_refused() {
        let (host, other) = (echo(), echo());
        let lease = Connect.lease(&[format!("localhost:{host}")]).unwrap();
        let (mut stream, status) = connect(lease.port(), &format!("localhost:{host}"));
        assert!(status.contains("200"), "{status}");
        stream.write_all(b"through").unwrap();
        let mut back = [0u8; 7];
        stream.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"through");
        // the same host on another port, another name for the same machine, a host outside
        for target in [format!("localhost:{other}"), format!("127.0.0.1:{host}"), "example.com:443".to_string()] {
            assert!(connect(lease.port(), &target).1.contains("403"), "{target}");
        }
        let seen = lease.seen();
        assert_eq!(seen.iter().map(|r| r.allowed).collect::<Vec<_>>(), [true, false, false, false]);
        assert_eq!(seen[3], Reached { host: "example.com".into(), port: 443, allowed: false });
    }

    #[test]
    fn a_request_that_is_not_a_tunnel_is_not_read() {
        let lease = Connect.lease(&["example.com".to_string()]).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", lease.port())).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n").unwrap();
        let mut said = String::new();
        let _ = stream.read_to_string(&mut said);
        assert!(said.starts_with("HTTP/1.1 405"), "{said}");
        assert!(lease.seen().is_empty());
    }

    #[test]
    fn a_lease_that_is_dropped_closes_its_port_and_its_tunnels() {
        let host = echo();
        let lease = Connect.lease(&[format!("localhost:{host}")]).unwrap();
        let port = lease.port();
        let (mut stream, status) = connect(port, &format!("localhost:{host}"));
        assert!(status.contains("200"));
        drop(lease);
        let mut buf = [0u8; 1];
        assert_eq!(stream.read(&mut buf).unwrap_or(0), 0, "the tunnel ended with the lease");
        std::thread::sleep(Duration::from_millis(100));
        let again = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500));
        assert!(again.is_err() || connect_fails(again.unwrap()), "nothing listens on the port any more");
    }

    fn connect_fails(mut stream: TcpStream) -> bool {
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let _ = stream.write_all(b"CONNECT example.com:443 HTTP/1.1\r\n\r\n");
        let mut buf = [0u8; 1];
        stream.read(&mut buf).unwrap_or(0) == 0
    }

    #[test]
    fn f3_an_entry_names_an_ipv6_address_with_or_without_brackets() {
        assert_eq!(entry("[::1]:8443").unwrap(), ("::1".to_string(), 8443));
        assert_eq!(entry("[::1]").unwrap(), ("::1".to_string(), 443));
        assert_eq!(entry("::1").unwrap(), ("::1".to_string(), 443));
        assert_eq!(entry("2001:db8::7").unwrap(), ("2001:db8::7".to_string(), 443));
        assert_eq!(entry("Example.com.").unwrap(), ("example.com".to_string(), 443));
        // and a body reaches a host named that way
        let listener = TcpListener::bind("[::1]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let _ = stream.unwrap().write_all(b"six");
            }
        });
        let lease = Connect.lease(&[format!("[::1]:{port}")]).unwrap();
        assert!(connect(lease.port(), &format!("[::1]:{port}")).1.contains("200"));
    }

    #[test]
    fn f3_a_session_has_no_more_tunnels_at_once_than_it_may() {
        let host = echo();
        let lease = Connect.lease(&[format!("localhost:{host}")]).unwrap();
        let held: Vec<(TcpStream, String)> = (0..40).map(|_| connect(lease.port(), &format!("localhost:{host}"))).collect();
        let opened = held.iter().filter(|(_, status)| status.contains("200")).count();
        assert!((8..40).contains(&opened), "{opened} tunnels were open at once");
        assert!(held.iter().any(|(_, status)| status.contains("503")));
        // when some end, there is room again
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        assert!(connect(lease.port(), &format!("localhost:{host}")).1.contains("200"));
    }

    #[test]
    fn f3_a_name_opens_only_an_address_out_in_the_world_unless_the_entry_names_the_address() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        for private in ["127.0.0.1", "127.8.8.8", "10.0.0.5", "172.16.3.1", "192.168.1.10", "169.254.169.254", "0.0.0.0", "100.64.0.1", "::1", "::", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "224.0.0.1"] {
            assert!(!public(ip(private)), "{private}");
            // a name on the list that resolves there does not open it
            assert!(!opens("models.example.com", ip(private)), "{private}");
        }
        for world in ["1.1.1.1", "160.79.104.10", "2606:4700::1111", "::ffff:1.1.1.1"] {
            assert!(public(ip(world)) && opens("models.example.com", ip(world)), "{world}");
        }
        // the entry itself names it: as an address, or as localhost for this machine
        assert!(opens("127.0.0.1", ip("127.0.0.1")) && opens("10.0.0.5", ip("10.0.0.5")) && opens("::1", ip("::1")));
        assert!(opens("localhost", ip("127.0.0.1")) && opens("localhost", ip("::1")) && !opens("localhost", ip("10.0.0.5")));
    }

    #[test]
    fn f3_a_tunnel_does_not_start_once_the_session_has_ended() {
        let host = echo();
        let lease = Connect.lease(&[format!("localhost:{host}")]).unwrap();
        let port = lease.port();
        // a connection is accepted and has not yet said where it goes
        let mut early = TcpStream::connect(("127.0.0.1", port)).unwrap();
        early.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        drop(lease);
        // now it asks: the session is over, and no tunnel opens
        let _ = early.write_all(format!("CONNECT localhost:{host} HTTP/1.1\r\n\r\n").as_bytes());
        let mut said = String::new();
        let _ = early.read_to_string(&mut said);
        assert!(!said.contains(" 200 "), "a tunnel opened after the session ended: {said}");
    }

    #[test]
    fn f3_a_connection_that_was_still_connecting_when_the_session_ended_is_no_tunnel() {
        // the moment the review named: a place was taken, the host is being reached, and the
        // session ends before the tunnel is entered in the table
        let shared = Arc::new(Shared { allowed: Vec::new(), stop: AtomicBool::new(false), seen: Mutex::new(Vec::new()), open: Mutex::new(HashMap::new()), next: AtomicU64::new(0) });
        let slot = shared.slot().unwrap();
        shared.stop.store(true, Ordering::SeqCst);
        assert!(!slot.tunnel(Vec::new()), "a tunnel was entered after the session's end");
        assert!(shared.slot().is_none(), "and no new connection gets a place");
        drop(slot);
        assert!(shared.open().is_empty());
    }

    #[test]
    fn r2_f4_a_connection_past_the_last_place_is_answered_where_it_was_accepted() {
        let shared = Arc::new(Shared { allowed: Vec::new(), stop: AtomicBool::new(false), seen: Mutex::new(Vec::new()), open: Mutex::new(HashMap::new()), next: AtomicU64::new(0) });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pair = || (TcpStream::connect(("127.0.0.1", port)).unwrap(), listener.accept().unwrap().0);
        // as many as a session may have, each with its place
        let held: Vec<(TcpStream, (TcpStream, Slot))> = (0..TUNNELS_MAX).map(|_| pair()).map(|(client, server)| (client, admit(&shared, server).expect("a place"))).collect();
        assert_eq!(shared.open().len(), TUNNELS_MAX);
        // one more has none, and its answer is written by the time `admit` is back: on the
        // thread that accepted it, with no other
        let (mut client, server) = pair();
        assert!(admit(&shared, server).is_none());
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut said = String::new();
        let _ = client.read_to_string(&mut said);
        assert!(said.starts_with("HTTP/1.1 503 "), "{said:?}");
        // clients that never read hold nothing up, and take no place
        let before = std::time::Instant::now();
        let silent: Vec<TcpStream> = (0..100).map(|_| pair()).map(|(client, server)| (client, admit(&shared, server).is_none())).map(|(client, refused)| if refused { client } else { panic!("a place past the last") }).collect();
        assert!(before.elapsed() < Duration::from_secs(2), "refusing took {:?}", before.elapsed());
        assert_eq!(shared.open().len(), TUNNELS_MAX);
        drop(silent);
        // a place given back is a place again
        drop(held);
        assert!(shared.open().is_empty());
        let (_client, server) = pair();
        assert!(admit(&shared, server).is_some());
    }

    #[test]
    fn r2_f7_an_entry_with_something_after_its_address_or_with_port_zero_is_not_one() {
        for bad in ["[::1]garbage", "[::1]:", "[::1]:x", "example.com:0", "[::1]:0", "example.com:", "localhost:99999"] {
            assert!(!well_formed(bad), "{bad}");
        }
        for good in ["[::1]", "[::1]:8443", "example.com:1", "example.com"] {
            assert!(well_formed(good), "{good}");
        }
    }

    #[test]
    fn r2_f7_addresses_set_aside_for_special_uses_are_not_out_in_the_world() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        // an IPv4 address carried in an IPv6 one (NAT64, and the old "compatible" form), old
        // site-local, documentation, benchmarking, and the reserved block
        for special in ["64:ff9b::7f00:1", "64:ff9b::a00:1", "::7f00:1", "::a00:1", "64:ff9b:1::1", "fec0::1", "2001:db8::1", "198.18.0.1", "198.19.255.254", "240.0.0.1", "255.255.255.254"] {
            assert!(!public(ip(special)), "{special}");
        }
        // an address out in the world reached through a translator is still out in the world
        for world in ["1.1.1.1", "198.17.0.1", "198.20.0.1", "2606:4700::1111", "2001:4860:4860::8888", "64:ff9b::101:101"] {
            assert!(public(ip(world)), "{world}");
        }
    }

    #[test]
    fn f12_the_same_port_on_the_other_loopback_address_is_held() {
        let lease = Connect.lease(&["example.com".to_string()]).unwrap();
        // where this machine has an IPv6 loopback, nobody else gets the lease's port there
        if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
            assert!(TcpListener::bind((Ipv6Addr::LOCALHOST, lease.port())).is_err());
        }
    }

    #[test]
    fn f12_a_host_of_a_list_is_a_name_or_an_address_with_a_port_or_none() {
        for good in ["api.anthropic.com", "chatgpt.com:443", "localhost:8080", "127.0.0.1:11434", "[::1]:8443", "::1", "Example.com."] {
            assert!(well_formed(good), "{good}");
        }
        for bad in ["", "https://api.anthropic.com", "api.anthropic.com/v1", "*.example.com", "a b", "host:port:1", "-x.com", "user@host"] {
            assert!(!well_formed(bad), "{bad}");
        }
    }

    #[test]
    fn a_list_entry_without_a_port_means_443() {
        assert_eq!(entry("API.Anthropic.com").unwrap(), ("api.anthropic.com".to_string(), 443));
        assert_eq!(entry("localhost:8080").unwrap(), ("localhost".to_string(), 8080));
    }
}
