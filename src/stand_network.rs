//! The stand's slow, unreliable network (`[stand.network]`).
//!
//! A proxy on the loopback the window's connections go through
//! (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`): `CONNECT host:port` opens a
//! tunnel, held back and cut as [`StandNetwork::plan`] decides for that
//! connection. A busy picture server behaves this way: it answers late, drops
//! connections and breaks a transfer half-way — the window must still end with
//! every picture in place and none in the wrong place.
//!
//! The decisions (which host is slow, which connection fails, how) are the
//! scenario's and are tested there; this module only moves bytes. Every
//! connection is one line of the log: its number, host, wait and fate.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::scenario::{NetworkFate, StandNetwork, NETWORK_CUT_BYTES};

/// The longest request head the proxy reads.
const MAX_HEAD: usize = 16 * 1024;

/// Starts the proxy on a free loopback port; returns the port. It serves
/// until the robot's process ends (the stand lives as long).
pub fn start(net: StandNetwork, log: PathBuf) -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("stand network: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("stand network: {e}"))?
        .port();
    let log = Arc::new(Mutex::new(log));
    let counter = Arc::new(AtomicU64::new(0));
    std::thread::Builder::new()
        .name("stand-network".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let (net, log, counter) = (net.clone(), log.clone(), counter.clone());
                let _ = std::thread::Builder::new()
                    .name("stand-network-conn".into())
                    .spawn(move || serve(conn, &net, &log, &counter));
            }
        })
        .map_err(|e| format!("stand network: {e}"))?;
    Ok(port)
}

fn write_log(log: &Mutex<PathBuf>, line: &str) {
    if let Ok(path) = log.lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&*path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Reads the request head (up to the empty line).
fn read_head(c: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD || c.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

fn serve(mut c: TcpStream, net: &StandNetwork, log: &Mutex<PathBuf>, counter: &AtomicU64) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
    let Some(head) = read_head(&mut c) else {
        return;
    };
    let first = head.lines().next().unwrap_or_default().to_string();
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if !method.eq_ignore_ascii_case("CONNECT") {
        // Plain HTTP through a proxy (an absolute URL) is not served: the
        // stand's network is for tunnels, and saying so beats a silent hang.
        let _ = c.write_all(b"HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\n\r\n");
        write_log(log, &format!("-- {first}: not a CONNECT, refused (501)"));
        return;
    }
    let host = target.rsplit_once(':').map_or(target, |(h, _)| h);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let n = counter.fetch_add(1, Ordering::SeqCst);
    let (wait, fate) = net.plan(host, n);
    write_log(
        log,
        &format!("#{n} {target}: wait {:.1} s, {fate:?}", wait.as_secs_f64()),
    );
    std::thread::sleep(wait);
    if fate == NetworkFate::Drop {
        let _ = c.shutdown(Shutdown::Both);
        return;
    }
    let Some(addr) = target.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let Ok(up) = TcpStream::connect_timeout(&addr, Duration::from_secs(20)) else {
        let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    if c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .is_err()
    {
        return;
    }
    let _ = c.set_read_timeout(None);
    let (Ok(mut c_in), Ok(mut up_out)) = (c.try_clone(), up.try_clone()) else {
        return;
    };
    // The window → the server, in a thread of its own.
    let to_server = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c_in, &mut up_out);
        let _ = up_out.shutdown(Shutdown::Write);
    });
    // The server → the window, cut when the plan says so.
    let limit = (fate == NetworkFate::Cut).then_some(NETWORK_CUT_BYTES);
    let mut up_in = up;
    let mut buf = [0u8; 16 * 1024];
    let mut sent = 0usize;
    loop {
        let room = limit.map_or(buf.len(), |l| (l - sent).min(buf.len()));
        if room == 0 {
            write_log(log, &format!("#{n} {target}: cut after {sent} bytes"));
            break;
        }
        match up_in.read(&mut buf[..room]) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                if c.write_all(&buf[..k]).is_err() {
                    break;
                }
                sent += k;
            }
        }
    }
    let _ = c.shutdown(Shutdown::Both);
    let _ = up_in.shutdown(Shutdown::Both);
    let _ = to_server.join();
}
