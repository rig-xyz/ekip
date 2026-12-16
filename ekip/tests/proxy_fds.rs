//! The outside review of step 2b, item F3: a tunnel that has ended holds nothing of the
//! node's. Alone in its file, so that nothing else in the process opens a descriptor while it
//! counts them.
#![cfg(unix)]

use kernel::proxy::{Connect, Egress};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

fn descriptors() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn f3_a_tunnel_that_ended_holds_no_descriptor_of_the_nodes() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let host = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 16];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    let lease = Connect.lease(&[format!("localhost:{host}")]).unwrap();
    let before = descriptors();
    for _ in 0..60 {
        let mut stream = TcpStream::connect(("127.0.0.1", lease.port())).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(format!("CONNECT localhost:{host} HTTP/1.1\r\n\r\n").as_bytes()).unwrap();
        let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&head).contains(" 200 "));
        stream.write_all(b"ping").unwrap();
        let mut back = [0u8; 4];
        stream.read_exact(&mut back).unwrap();
        // the body closes its end: the tunnel is over
    }
    // the threads of the last tunnels need a moment to end
    let mut after = descriptors();
    for _ in 0..50 {
        if after <= before + 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        after = descriptors();
    }
    assert!(after <= before + 4, "sixty tunnels that ended left {} descriptors open while the session lives", after - before);
    drop(lease);
}
