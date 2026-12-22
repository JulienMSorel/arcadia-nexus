//! What the client and transfer tests share: the real server on 127.0.0.1
//! with two shares, a TCP proxy that can cut, hold or corrupt a stream at
//! an exact byte, and a scripted hostile server.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nexus_core::device::DeviceId;
use nexus_core::files::{Caller, Request, Response, Share, MAGIC, MAX_REQUEST_FRAME};
use nexus_files::wire::{read_frame, write_frame};
use nexus_files::{
    start, AllowedCallers, ClientOptions, FileServer, Limits, ServerOptions, SharedShares,
};

use super::connect_from;

pub const SERVER_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
pub const OWNER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

/// No test waits longer than this for anything.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// The real server with a read-write share `rw` and a read-only `ro`;
/// 127.0.0.2 may call it.
pub struct Rig {
    pub dir: tempfile::TempDir,
    pub rw: PathBuf,
    pub ro: PathBuf,
    /// The downloading device's folder.
    pub local: PathBuf,
    pub server: FileServer,
    pub callers: AllowedCallers,
}

impl Rig {
    pub fn new() -> Self {
        Self::with(Limits::default())
    }

    pub fn with(limits: Limits) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rw = dir.path().join("rw");
        let ro = dir.path().join("ro");
        let local = dir.path().join("local");
        for d in [&rw, &ro, &local] {
            fs::create_dir_all(d).unwrap();
        }
        let mut rw_share = Share::new("rw", "Read-write", rw.to_string_lossy());
        rw_share.read_only = false;
        let ro_share = Share::new("ro", "Read-only", ro.to_string_lossy());
        let callers = AllowedCallers::new(BTreeMap::from([(
            OWNER,
            Caller {
                device_id: DeviceId(2),
                name: "laptop".into(),
            },
        )]));
        let server = start(
            ServerOptions {
                bind: SocketAddrV4::new(SERVER_IP, 0),
                trash_dir: dir.path().join("agent").join("trash"),
                protected: vec![dir.path().join("agent")],
                limits,
            },
            callers.clone(),
            SharedShares::new(vec![rw_share, ro_share]),
            Arc::new(|_| {}),
        )
        .unwrap();
        Self {
            dir,
            rw,
            ro,
            local,
            server,
            callers,
        }
    }

    pub fn addr(&self) -> SocketAddrV4 {
        self.server.local_addr()
    }
}

/// The client connects from 127.0.0.2, as the owner's laptop.
pub fn client_options() -> ClientOptions {
    ClientOptions {
        local_ip: Some(OWNER),
        connect_timeout: Duration::from_secs(5),
        io_timeout: Duration::from_secs(20),
        long_timeout: PATIENCE,
    }
}

/// Polls until `done`; panics with `what` after [`PATIENCE`].
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "gave up waiting for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Every file name under `dir`, relative, `/` separated, sorted; folders
/// end in `/`.
pub fn tree(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for item in fs::read_dir(dir).unwrap() {
            let item = item.unwrap();
            let name = format!("{prefix}{}", item.file_name().to_string_lossy());
            if item.file_type().unwrap().is_dir() {
                out.push(format!("{name}/"));
                walk(&item.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

// ---------------------------------------------------------------- proxy

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Client to server.
    Up,
    /// Server to client.
    Down,
}

/// What happens once `at` bytes went through in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Drop the connection, both ways.
    Cut,
    /// Forward nothing more until [`Proxy::release`].
    Hold,
    /// Flip the next byte.
    Corrupt,
}

#[derive(Default)]
struct ProxyState {
    /// Bytes forwarded, over all connections.
    up: u64,
    down: u64,
    /// One-shot rules, in order.
    rules: Vec<(Dir, u64, Act)>,
    /// Connections accepted.
    connections: u32,
    held: bool,
    released: bool,
    /// Refuse new connections (the tunnel is down).
    down_now: bool,
    /// Shared, not cloned: `shutdown` on a clone can fail on Windows.
    streams: Vec<Arc<TcpStream>>,
}

/// A TCP proxy in front of the server that connects to it as 127.0.0.2.
pub struct Proxy {
    addr: SocketAddrV4,
    state: Arc<(Mutex<ProxyState>, Condvar)>,
}

impl Proxy {
    pub fn new(server: SocketAddrV4) -> Self {
        let listener = TcpListener::bind((SERVER_IP, 0)).unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let state = Arc::new((Mutex::new(ProxyState::default()), Condvar::new()));
        let shared = state.clone();
        // Ends with the test process.
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                {
                    let mut s = shared.0.lock().unwrap();
                    s.connections += 1;
                    if s.down_now {
                        continue;
                    }
                }
                let Ok(upstream) = connect_from(OWNER, server) else {
                    continue;
                };
                upstream.set_read_timeout(None).unwrap();
                let (client, upstream) = (Arc::new(client), Arc::new(upstream));
                {
                    let mut s = shared.0.lock().unwrap();
                    s.streams.push(client.clone());
                    s.streams.push(upstream.clone());
                }
                for (from, to, dir) in [
                    (&client, &upstream, Dir::Up),
                    (&upstream, &client, Dir::Down),
                ] {
                    let (from, to) = (from.clone(), to.clone());
                    let shared = shared.clone();
                    thread::spawn(move || pump(&from, &to, dir, &shared));
                }
            }
        });
        Self { addr, state }
    }

    pub fn addr(&self) -> SocketAddrV4 {
        self.addr
    }

    /// Once `at` bytes in all went through in `dir`: `act`, one time.
    pub fn at(&self, dir: Dir, at: u64, act: Act) {
        self.state.0.lock().unwrap().rules.push((dir, at, act));
    }

    /// Bytes forwarded so far, client to server and back.
    pub fn bytes(&self) -> (u64, u64) {
        let s = self.state.0.lock().unwrap();
        (s.up, s.down)
    }

    pub fn connections(&self) -> u32 {
        self.state.0.lock().unwrap().connections
    }

    /// Waits until a [`Act::Hold`] rule holds a stream.
    pub fn wait_held(&self) {
        let s = self.state.0.lock().unwrap();
        let (s, _) = self
            .state
            .1
            .wait_timeout_while(s, PATIENCE, |s| !s.held)
            .unwrap();
        assert!(s.held, "the proxy never held");
    }

    pub fn release(&self) {
        let mut s = self.state.0.lock().unwrap();
        s.released = true;
        self.state.1.notify_all();
    }

    /// Cuts every connection now.
    pub fn cut_all(&self) {
        for s in self.state.0.lock().unwrap().streams.drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
        self.release();
    }

    /// Refuses (or accepts again) new connections.
    pub fn set_down(&self, down: bool) {
        self.state.0.lock().unwrap().down_now = down;
    }
}

fn pump(mut from: &TcpStream, mut to: &TcpStream, dir: Dir, shared: &(Mutex<ProxyState>, Condvar)) {
    let mut buf = vec![0u8; 16 * 1024];
    let cut = |a: &TcpStream, b: &TcpStream| {
        let _ = a.shutdown(Shutdown::Both);
        let _ = b.shutdown(Shutdown::Both);
    };
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => {
                cut(from, to);
                return;
            }
            Ok(n) => n,
        };
        let mut chunk = &mut buf[..n];
        while !chunk.is_empty() {
            // The part before the next rule, then the rule.
            let mut s = shared.0.lock().unwrap();
            let gone = if dir == Dir::Up { s.up } else { s.down };
            let next = s
                .rules
                .iter()
                .position(|(d, at, _)| *d == dir && *at <= gone + chunk.len() as u64);
            let (len, act) = match next {
                Some(i) => {
                    let (_, at, act) = s.rules.remove(i);
                    (at.saturating_sub(gone) as usize, Some(act))
                }
                None => (chunk.len(), None),
            };
            if dir == Dir::Up {
                s.up += len as u64;
            } else {
                s.down += len as u64;
            }
            drop(s);
            let (head, rest) = chunk.split_at_mut(len);
            if to.write_all(head).is_err() {
                cut(from, to);
                return;
            }
            chunk = rest;
            match act {
                Some(Act::Cut) => {
                    cut(from, to);
                    return;
                }
                Some(Act::Corrupt) => match chunk.first_mut() {
                    Some(b) => *b ^= 0xff,
                    // The rule fell between two reads: use the next one.
                    None => shared.0.lock().unwrap().rules.push((dir, 0, Act::Corrupt)),
                },
                Some(Act::Hold) => {
                    let mut s = shared.0.lock().unwrap();
                    s.held = true;
                    shared.1.notify_all();
                    let _ = shared
                        .1
                        .wait_timeout_while(s, PATIENCE, |s| !s.released)
                        .unwrap();
                }
                None => {}
            }
        }
    }
}

// ---------------------------------------------------------------- hostile

/// How a scripted server answers one request.
pub enum Answer {
    /// A proper frame.
    Frame(Response),
    /// These bytes as they are.
    Raw(Vec<u8>),
    /// Close the connection.
    Close,
}

/// A server that greets properly and then says whatever `script` wants.
/// It has no thread to stop: it ends with the test process.
pub fn hostile(script: impl Fn(&Request) -> Vec<Answer> + Send + Sync + 'static) -> SocketAddrV4 {
    let listener = TcpListener::bind((SERVER_IP, 0)).unwrap();
    let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let script = Arc::new(script);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let script = script.clone();
            thread::spawn(move || {
                let mut magic = [0u8; 4];
                if stream.read_exact(&mut magic).is_err() || stream.write_all(&MAGIC).is_err() {
                    return;
                }
                while let Ok(request) = read_frame::<Request>(&mut stream, MAX_REQUEST_FRAME) {
                    for answer in script(&request) {
                        let ok = match answer {
                            Answer::Frame(r) => write_frame(&mut stream, &r, usize::MAX).is_ok(),
                            Answer::Raw(bytes) => stream.write_all(&bytes).is_ok(),
                            Answer::Close => false,
                        };
                        if !ok {
                            let _ = stream.shutdown(Shutdown::Both);
                            return;
                        }
                    }
                }
            });
        }
    });
    addr
}
