//! A small test client for the file protocol (the real one is `nexus_files::FileClient`).
//! It binds its socket to a chosen 127.0.0.x address, so the server sees
//! that address as the caller's "virtual IP".

#![allow(dead_code)]

pub mod rig;

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

use nexus_core::files::{Reply, Request, Response, MAGIC, MAX_REQUEST_FRAME, MAX_RESPONSE_FRAME};
use nexus_files::wire::{read_frame, write_frame};
use socket2::{Domain, Protocol, Socket, Type};

/// A TCP connection to `server` from `local` (any free port).
pub fn connect_from(local: Ipv4Addr, server: SocketAddrV4) -> io::Result<TcpStream> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.bind(&SocketAddr::from((local, 0)).into())?;
    socket.connect_timeout(&SocketAddr::V4(server).into(), Duration::from_secs(5))?;
    let stream: TcpStream = socket.into();
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

/// Can this machine bind 127.0.0.2? (Windows and Linux can; macOS needs
/// an alias.)
pub fn loopback_aliases_work() -> bool {
    std::net::TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).is_ok()
}

pub struct Client {
    pub stream: TcpStream,
}

impl Client {
    /// Connects and greets; an error when the server refuses.
    pub fn open(local: Ipv4Addr, server: SocketAddrV4) -> io::Result<Self> {
        let mut stream = connect_from(local, server)?;
        stream.write_all(&MAGIC)?;
        let mut magic = [0u8; 4];
        stream.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(io::Error::other("wrong magic"));
        }
        Ok(Self { stream })
    }

    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        write_frame(&mut self.stream, request, MAX_REQUEST_FRAME)
    }

    pub fn answer(&mut self) -> io::Result<Response> {
        read_frame(&mut self.stream, MAX_RESPONSE_FRAME)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    pub fn call(&mut self, request: &Request) -> Response {
        self.send(request).expect("send");
        self.answer().expect("answer")
    }

    /// A call that must succeed.
    pub fn ok(&mut self, request: &Request) -> Reply {
        match self.call(request) {
            Response::Ok(reply) => reply,
            Response::Error(e) => panic!("{} failed: {:?}", request.op(), e),
        }
    }

    /// A ranged read: the answer and the bytes after it.
    pub fn read(
        &mut self,
        share: &str,
        path: &str,
        offset: u64,
        length: Option<u64>,
    ) -> Result<Vec<u8>, Response> {
        let answer = self.call(&Request::Read {
            share: share.into(),
            path: path.into(),
            offset,
            length,
        });
        let Response::Ok(Reply::Data { length, .. }) = answer else {
            return Err(answer);
        };
        let mut data = vec![0u8; length as usize];
        self.stream.read_exact(&mut data).expect("data");
        Ok(data)
    }

    /// Starts a write: header and the `ready` answer.
    pub fn begin_write(&mut self, request: Request) -> Response {
        self.call(&request)
    }

    /// A whole write: header, ready, bytes, written.
    #[allow(clippy::too_many_arguments)]
    pub fn write(
        &mut self,
        share: &str,
        path: &str,
        offset: u64,
        data: &[u8],
        finish: bool,
        overwrite: bool,
        sha256: Option<String>,
    ) -> Response {
        let ready = self.begin_write(Request::Write {
            share: share.into(),
            path: path.into(),
            offset,
            length: data.len() as u64,
            finish,
            overwrite,
            sha256,
        });
        if !matches!(ready, Response::Ok(Reply::Ready { .. })) {
            return ready;
        }
        self.stream.write_all(data).expect("upload bytes");
        self.answer().expect("written")
    }

    pub fn close(self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Is the connection closed by the peer (EOF or reset) without a frame?
pub fn is_closed(stream: &mut TcpStream) -> bool {
    let mut buf = [0u8; 1];
    matches!(stream.read(&mut buf), Ok(0) | Err(_))
}

/// Deterministic test bytes.
pub fn bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 24) as u8
        })
        .collect()
}
