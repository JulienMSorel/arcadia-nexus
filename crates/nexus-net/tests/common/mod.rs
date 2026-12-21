//! Helpers shared by the end-to-end tests: the real coordinator on
//! 127.0.0.1 with a temporary data folder, a ping packet, and a UDP
//! receive with a time limit.

// Each test file uses a different part of this module.
#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use nexus_coord::store::Store;
use nexus_coord::{cli, server, tls};

/// One datagram from `socket` (in non-blocking mode), or `None` after
/// `wait`. Not `set_read_timeout`: on Windows a datagram that arrives just
/// as a receive times out is lost, about 1 in 1000 with a 20 ms timeout,
/// and the tests send many packets only once. The real tunnel's receive
/// has no timeout.
pub fn recv_within(
    socket: &UdpSocket,
    buf: &mut [u8],
    wait: Duration,
) -> Option<(usize, SocketAddr)> {
    let start = Instant::now();
    loop {
        // An error other than "nothing yet" is a port-unreachable from an
        // earlier send: nothing to read either.
        if let Ok(received) = socket.recv_from(buf) {
            return Some(received);
        }
        if start.elapsed() >= wait {
            return None;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

pub struct Coordinator {
    pub addr: SocketAddr,
    pub fingerprint: String,
    pub store: Arc<Store>,
    handle: axum_server::Handle<SocketAddr>,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// The coordinator (API and relay) on a random port of 127.0.0.1.
pub fn start_coordinator() -> Coordinator {
    let dir = tempfile::tempdir().unwrap();
    let material = tls::load_or_create(dir.path()).unwrap();
    let store = Arc::new(Store::open(&dir.path().join(cli::DB_FILE)).unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = axum_server::Handle::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    {
        let _guard = runtime.enter();
        let serving = server::serve(listener, store.clone(), &material, handle.clone()).unwrap();
        runtime.spawn(serving);
    }
    Coordinator {
        addr,
        fingerprint: material.fingerprint,
        store,
        handle,
        _runtime: runtime,
        _dir: dir,
    }
}

/// An ICMP echo request from `src` to `dst`.
pub fn ping(src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
    let mut p = vec![0u8; 28];
    p[0] = 0x45;
    p[2..4].copy_from_slice(&28u16.to_be_bytes());
    p[8] = 64;
    p[9] = 1;
    p[12..16].copy_from_slice(&src.octets());
    p[16..20].copy_from_slice(&dst.octets());
    p[20] = 8;
    p
}
