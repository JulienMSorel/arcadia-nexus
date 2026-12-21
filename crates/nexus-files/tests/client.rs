//! `FileClient` against the real server and against hostile ones.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use common::rig::{client_options, hostile, Act, Answer, Dir, Proxy, Rig, OWNER, SERVER_IP};
use common::{bytes, connect_from, loopback_aliases_work};
use nexus_core::files::{
    Entry, EntryKind, ErrorCode, Reply, Request, Response, ShareInfo, TrashItem, MAGIC,
    MAX_RESPONSE_FRAME,
};
use nexus_files::client::{WritePart, MAX_LISTING};
use nexus_files::fsops::sha256_of;
use nexus_files::wire::read_frame;
use nexus_files::{ClientError, ClientOptions, FileClient, NetworkError, ProtocolError};

fn client(addr: SocketAddrV4) -> FileClient {
    FileClient::new(addr, client_options())
}

fn code<T: std::fmt::Debug>(result: Result<T, ClientError>) -> ErrorCode {
    let error = result.unwrap_err();
    error
        .code()
        .unwrap_or_else(|| panic!("not a server error: {error}"))
}

fn protocol<T: std::fmt::Debug>(result: Result<T, ClientError>) -> ProtocolError {
    match result {
        Err(ClientError::Protocol(e)) => e,
        other => panic!("not a protocol error: {other:?}"),
    }
}

fn sha(data: &[u8]) -> String {
    sha256_of(data).unwrap().1
}

fn read_all(c: &mut FileClient, path: &str, offset: u64, length: Option<u64>) -> Vec<u8> {
    let mut stream = c.read("rw", path, offset, length).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 5000];
    loop {
        let n = stream.next(&mut buf).unwrap();
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn upload(c: &mut FileClient, path: &str, data: &[u8]) {
    let part = WritePart {
        length: data.len() as u64,
        finish: true,
        sha256: Some(sha(data)),
        ..WritePart::default()
    };
    let mut sent = 0;
    let written = c
        .write("rw", path, &part, &mut &data[..], &mut |n| sent += n)
        .unwrap();
    assert!(written.finished);
    assert_eq!(sent, data.len() as u64);
}

#[test]
fn every_request_against_the_real_server() {
    if !loopback_aliases_work() {
        return;
    }
    let rig = Rig::new();
    let mut c = client(rig.addr());
    let shares = c.shares().unwrap();
    assert_eq!(shares.len(), 2);

    let data = bytes(300_000, 7);
    c.mkdir("rw", "a").unwrap();
    upload(&mut c, "a/x.bin", &data);
    assert_eq!(fs::read(rig.rw.join("a/x.bin")).unwrap(), data);
    let entry = c.stat("rw", "a/x.bin").unwrap();
    assert_eq!((entry.name.as_str(), entry.size), ("x.bin", 300_000));
    assert_eq!(c.hash("rw", "a/x.bin").unwrap().sha256, sha(&data));
    assert_eq!(read_all(&mut c, "a/x.bin", 0, None), data);
    assert_eq!(
        read_all(&mut c, "a/x.bin", 1000, Some(50)),
        data[1000..1050]
    );

    // An unfinished upload, seen and dropped.
    let part = WritePart {
        length: 10,
        ..WritePart::default()
    };
    c.write("rw", "a/y", &part, &mut &data[..10], &mut |_| {})
        .unwrap();
    assert_eq!(c.upload_status("rw", "a/y").unwrap(), 10);
    c.upload_cancel("rw", "a/y").unwrap();
    assert_eq!(c.upload_status("rw", "a/y").unwrap(), 0);

    c.rename("rw", "a/x.bin", "z.bin").unwrap();
    c.move_to("rw", "a/z.bin", "z.bin").unwrap();
    let names: Vec<String> = c
        .list_all("rw", "")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a", "z.bin"]);
    let id = c.delete("rw", "z.bin").unwrap();
    assert_eq!(c.trash_list_all("rw").unwrap()[0].id, id);
    assert_eq!(c.trash_restore("rw", &id, Some("b.bin")).unwrap(), "b.bin");
    c.delete("rw", "b.bin").unwrap();
    assert_eq!(c.trash_purge("rw", None).unwrap(), 1);

    // Errors keep the connection and carry the code.
    assert_eq!(code(c.stat("rw", "nope")), ErrorCode::NotFound);
    assert_eq!(code(c.mkdir("ro", "x")), ErrorCode::ReadOnly);
    assert_eq!(code(c.list("nope", "", 0, None)), ErrorCode::UnknownShare);
    assert_eq!(c.shares().unwrap().len(), 2);
}

#[test]
fn a_long_folder_is_listed_page_by_page() {
    if !loopback_aliases_work() {
        return;
    }
    let rig = Rig::new();
    for i in 0..1005 {
        fs::write(rig.rw.join(format!("f{i:04}")), b"").unwrap();
    }
    let mut c = client(rig.addr());
    let page = c.list("rw", "", 1000, Some(3)).unwrap();
    assert_eq!((page.total, page.entries.len()), (1005, 3));
    assert_eq!(page.entries[0].name, "f1000");
    let all = c.list_all("rw", "").unwrap();
    assert_eq!(all.len(), 1005);
    assert_eq!(all[1004].name, "f1004");
}

#[test]
fn connects_again_after_the_server_closed_an_idle_connection() {
    if !loopback_aliases_work() {
        return;
    }
    let rig = Rig::new();
    let proxy = Proxy::new(rig.addr());
    let mut c = client(proxy.addr());
    c.shares().unwrap();
    c.shares().unwrap();
    assert_eq!(proxy.connections(), 1);
    proxy.cut_all();
    // The end of the old connection may take a moment to arrive.
    common::rig::wait_until("a new connection", || {
        let _ = c.shares();
        proxy.connections() == 2
    });
    c.shares().unwrap();
    // A stream dropped early costs the connection, nothing more.
    fs::write(rig.rw.join("big"), bytes(500_000, 1)).unwrap();
    drop(c.read("rw", "big", 0, None).unwrap());
    c.shares().unwrap();
    assert_eq!(proxy.connections(), 3);
}

#[test]
fn network_errors_are_told_apart() {
    if !loopback_aliases_work() {
        return;
    }
    // Nothing listens.
    let free = TcpListener::bind((SERVER_IP, 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let mut c = client(SocketAddrV4::new(SERVER_IP, port));
    assert_eq!(c.shares(), Err(NetworkError::Connect.into()));

    // A device the server does not know: closed before the greeting.
    let rig = Rig::new();
    let mut stranger = FileClient::new(
        rig.addr(),
        ClientOptions {
            local_ip: Some(Ipv4Addr::new(127, 0, 0, 4)),
            ..client_options()
        },
    );
    assert_eq!(stranger.shares(), Err(NetworkError::NotAccepted.into()));

    // An answer that never comes.
    let silent = hostile(|_| vec![]);
    let mut c = FileClient::new(
        silent,
        ClientOptions {
            io_timeout: Duration::from_millis(100),
            ..client_options()
        },
    );
    assert_eq!(c.shares(), Err(NetworkError::TimedOut.into()));

    // Cut in the middle of the bytes.
    fs::write(rig.rw.join("big"), bytes(200_000, 1)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, 100_000, Act::Cut);
    let mut c = client(proxy.addr());
    let mut stream = c.read("rw", "big", 0, None).unwrap();
    let mut buf = vec![0u8; 4096];
    let error = loop {
        match stream.next(&mut buf) {
            Ok(0) => panic!("ended early without an error"),
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    assert_eq!(error, NetworkError::Closed.into());
}

#[test]
fn cancel_wakes_a_call_that_waits() {
    if !loopback_aliases_work() {
        return;
    }
    // Waiting for a long answer (a hash), then for bytes, then sending
    // to a server that no longer reads.
    let (asked, was_asked) = std::sync::mpsc::channel();
    let addr = hostile(move |request| {
        let _ = asked.send(());
        match request {
            Request::Write { offset, .. } => {
                let ready = Reply::Ready { offset: *offset };
                vec![Answer::Frame(Response::Ok(ready)), Answer::Raw(vec![])]
            }
            Request::Read { .. } => vec![Answer::Frame(Response::Ok(Reply::Data {
                offset: 0,
                length: 100,
                size: 100,
                modified: None,
            }))],
            _ => vec![],
        }
    });
    type Job = fn(&mut FileClient) -> Option<ClientError>;
    let jobs: [Job; 2] = [
        |c| c.hash("rw", "x").err(),
        |c| match c.read("rw", "x", 0, None) {
            Ok(mut stream) => stream.next(&mut [0u8; 10]).err(),
            Err(e) => Some(e),
        },
    ];
    for job in jobs {
        let mut c = client(addr);
        let token = c.cancel_token();
        let thread = thread::spawn(move || job(&mut c));
        was_asked.recv_timeout(common::rig::PATIENCE).unwrap();
        let start = Instant::now();
        token.cancel();
        assert_eq!(thread.join().unwrap(), Some(ClientError::Cancelled));
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn cancel_wakes_an_upload_the_server_does_not_read() {
    if !loopback_aliases_work() {
        return;
    }
    // Greets, says ready and then reads nothing: the send buffers fill.
    let listener = TcpListener::bind((SERVER_IP, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut magic = [0u8; 4];
        s.read_exact(&mut magic).unwrap();
        s.write_all(&MAGIC).unwrap();
        read_frame::<Request>(&mut s, 10_000).unwrap();
        let ready = Response::Ok(Reply::Ready { offset: 0 });
        nexus_files::wire::write_frame(&mut s, &ready, 10_000).unwrap();
        let _ = wait.recv();
    });
    let mut c = client(SocketAddrV4::new(SERVER_IP, port));
    let token = c.cancel_token();
    let sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = sent.clone();
    let upload = thread::spawn(move || {
        let part = WritePart {
            length: u64::MAX / 4,
            ..WritePart::default()
        };
        let mut source = std::io::repeat(7);
        c.write("rw", "x", &part, &mut source, &mut |n| {
            count.fetch_add(n, std::sync::atomic::Ordering::SeqCst);
        })
    });
    // Blocked: nothing more goes out for a while.
    let mut last = (0, Instant::now());
    common::rig::wait_until("a full send buffer", || {
        let now = sent.load(std::sync::atomic::Ordering::SeqCst);
        if now != last.0 {
            last = (now, Instant::now());
        }
        now > 0 && last.1.elapsed() > Duration::from_millis(300)
    });
    let start = Instant::now();
    token.cancel();
    assert_eq!(upload.join().unwrap(), Err(ClientError::Cancelled));
    assert!(start.elapsed() < Duration::from_secs(10));
    drop(done);
    server.join().unwrap();
}

#[test]
fn rate_limited_requests_are_sent_again() {
    if !loopback_aliases_work() {
        return;
    }
    let rig = Rig::with(nexus_files::Limits {
        request_burst: 1.0,
        requests_per_sec: 10.0,
        ..nexus_files::Limits::default()
    });
    let mut c = client(rig.addr());
    for _ in 0..4 {
        c.shares().unwrap();
    }
}

// ---------------------------------------------------------------- hostile

fn entries(names: &[&str], total: u32) -> Response {
    Response::Ok(Reply::Entries {
        path: String::new(),
        total,
        start: 0,
        entries: names
            .iter()
            .map(|n| Entry {
                name: n.to_string(),
                kind: EntryKind::File,
                size: 1,
                modified: None,
                hidden: false,
            })
            .collect(),
    })
}

#[test]
fn hostile_names_are_refused() {
    if !loopback_aliases_work() {
        return;
    }
    for name in [
        "..",
        "..\\x",
        "../x",
        "C:x",
        "C:\\x",
        "a/b",
        "a\\b",
        "/x",
        "\\\\host\\x",
        "x:stream",
        "NUL",
        "x.",
        "x ",
        "",
        "x\u{0}",
        ".x.nexus-part",
    ] {
        let addr = hostile(move |request| {
            vec![Answer::Frame(match request {
                Request::List { .. } => entries(&["fine", name], 2),
                Request::Shares => Response::Ok(Reply::Shares {
                    protocol: 1,
                    shares: vec![ShareInfo {
                        id: "../x".into(),
                        name: "x".into(),
                        read_only: false,
                    }],
                }),
                Request::TrashList { .. } => Response::Ok(Reply::Trash {
                    total: 1,
                    start: 0,
                    items: vec![TrashItem {
                        id: "1".into(),
                        path: "../up".into(),
                        kind: EntryKind::File,
                        size: 0,
                        deleted_at: 0,
                        expires_at: 0,
                        deleted_by: None,
                    }],
                }),
                _ => Response::Ok(Reply::Restored {
                    path: "C:/x".into(),
                }),
            })]
        });
        let mut c = client(addr);
        assert_eq!(
            protocol(c.list_all("rw", "")),
            ProtocolError::BadName,
            "{name:?}"
        );
        assert_eq!(protocol(c.shares()), ProtocolError::BadName);
        assert_eq!(protocol(c.trash_list_all("rw")), ProtocolError::BadName);
        assert_eq!(
            protocol(c.trash_restore("rw", "1", None)),
            ProtocolError::BadName
        );
    }
}

#[test]
fn hostile_frames_and_lengths_are_refused() {
    if !loopback_aliases_work() {
        return;
    }
    let too_long = (MAX_RESPONSE_FRAME as u32 + 1).to_be_bytes();
    for raw in [
        too_long.to_vec(),
        vec![0xff; 4],
        vec![0, 0, 0, 0],
        b"\x00\x00\x00\x02[]".to_vec(),
    ] {
        let addr = hostile(move |_| vec![Answer::Raw(raw.clone())]);
        assert_eq!(protocol(client(addr).shares()), ProtocolError::BadFrame);
    }

    // (offset, length, size) that do not fit a read of everything from 10.
    for (offset, length, size) in [(0, 90, 100), (10, 91, 100), (10, 89, 100), (10, 0, 5)] {
        let addr = hostile(move |_| {
            vec![Answer::Frame(Response::Ok(Reply::Data {
                offset,
                length,
                size,
                modified: None,
            }))]
        });
        let mut c = client(addr);
        let result = c.read("rw", "x", 10, None).map(|s| s.info());
        assert_eq!(protocol(result), ProtocolError::Unexpected);
    }

    // More bytes than announced: the next answer is out of step, never
    // taken for data.
    let addr = hostile(|request| match request {
        Request::Read { .. } => vec![
            Answer::Frame(Response::Ok(Reply::Data {
                offset: 0,
                length: 4,
                size: 4,
                modified: None,
            })),
            Answer::Raw(vec![0xee; 64]),
        ],
        _ => vec![Answer::Raw(vec![0xee; 64])],
    });
    let mut c = client(addr);
    let mut buf = [0u8; 64];
    let mut stream = c.read("rw", "x", 0, None).unwrap();
    let mut got = 0;
    while let Ok(n @ 1..) = stream.next(&mut buf) {
        got += n;
    }
    assert_eq!(got, 4);
    drop(stream);
    assert_eq!(protocol(c.hash("rw", "x")), ProtocolError::BadFrame);

    // The wrong kind of answer, and an impossible hash.
    let addr = hostile(|_| {
        vec![Answer::Frame(Response::Ok(Reply::Hash {
            size: 1,
            sha256: "zz".into(),
        }))]
    });
    let mut c = client(addr);
    assert_eq!(protocol(c.hash("rw", "x")), ProtocolError::Unexpected);
    assert_eq!(protocol(c.stat("rw", "x")), ProtocolError::Unexpected);
}

#[test]
fn endless_listings_are_refused() {
    if !loopback_aliases_work() {
        return;
    }
    // Claims too many.
    let addr = hostile(|_| vec![Answer::Frame(entries(&["a"], MAX_LISTING as u32 + 1))]);
    assert_eq!(
        protocol(client(addr).list_all("rw", "")),
        ProtocolError::TooManyEntries
    );
    // Says there is always more, but sends nothing: ends.
    let addr = hostile(|request| {
        let start = match request {
            Request::List { start, .. } => *start,
            _ => 0,
        };
        let mut page = entries(if start < 3 { &["a"] } else { &[] }, 1000);
        if let Response::Ok(Reply::Entries { start: s, .. }) = &mut page {
            *s = start;
        }
        vec![Answer::Frame(page)]
    });
    assert_eq!(client(addr).list_all("rw", "").unwrap().len(), 3);
}

#[test]
fn another_service_is_not_spoken_to() {
    let listener = TcpListener::bind((SERVER_IP, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").unwrap();
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
    });
    let mut c = FileClient::new(
        SocketAddrV4::new(SERVER_IP, port),
        ClientOptions {
            local_ip: None,
            ..client_options()
        },
    );
    assert_eq!(protocol(c.shares()), ProtocolError::Greeting);
    server.join().unwrap();
}

/// The server answers an unreadable frame and closes; the answer must
/// arrive even though the client was still sending.
#[test]
fn the_servers_last_answer_arrives_while_the_client_still_sends() {
    if !loopback_aliases_work() {
        return;
    }
    let rig = Rig::new();
    for _ in 0..20 {
        let mut s = connect_from(OWNER, rig.addr()).unwrap();
        s.write_all(&MAGIC).unwrap();
        let mut magic = [0u8; 4];
        s.read_exact(&mut magic).unwrap();
        // A frame far over the limit, and part of its bytes.
        s.write_all(&(1_000_000u32).to_be_bytes()).unwrap();
        for _ in 0..8 {
            if s.write_all(&[b'x'; 64 * 1024]).is_err() {
                break;
            }
        }
        let answer: Response = read_frame(&mut s, MAX_RESPONSE_FRAME).expect("the answer");
        assert!(matches!(answer, Response::Error(e) if e.code == ErrorCode::BadRequest));
    }
}
