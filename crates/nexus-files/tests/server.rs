//! The file server on 127.0.0.1 with test clients bound to 127.0.0.x:
//! 127.0.0.2 plays the owner laptop, 127.0.0.3 a guest, 127.0.0.4 an
//! unknown address. The allowed callers come from
//! `nexus_core::files::allowed_callers`, as the agent will compute them.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{bytes, is_closed, loopback_aliases_work, Client};
use nexus_core::device::{Device, DeviceId, Role};
use nexus_core::files::{allowed_callers, ErrorCode, Reply, Request, Response, Share};
use nexus_core::identity::KeyPair;
use nexus_core::proto::{DeviceRecord, Peer, Reach};
use nexus_files::fsops::sha256_of;
use nexus_files::{
    start, AllowedCallers, FileServer, Limits, RefuseReason, ServerEvent, ServerOptions,
    SharedShares,
};

const SERVER_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
const OWNER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const GUEST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
const UNKNOWN: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 4);

fn record(id: u64, ip: Ipv4Addr, name: &str, role: Role) -> DeviceRecord {
    DeviceRecord::from_device(Device {
        id: DeviceId(id),
        name: name.into(),
        public_key: KeyPair::generate().public_key(),
        vip: ip,
        role,
    })
}

/// The callers the agent would allow on the PC (127.0.0.1): the laptop
/// (owner) yes, the guest no.
fn callers() -> AllowedCallers {
    let me = record(1, SERVER_IP, "pc", Role::Owner);
    let peers = vec![
        Peer {
            device: record(2, OWNER, "laptop", Role::Owner),
            reach: Reach::All,
        },
        Peer {
            device: record(
                3,
                GUEST,
                "friend",
                Role::Guest {
                    access: Default::default(),
                },
            ),
            reach: Reach::All,
        },
    ];
    let allowed = allowed_callers(&me, &peers);
    assert_eq!(allowed.len(), 1);
    AllowedCallers::new(allowed)
}

struct Setup {
    _dir: tempfile::TempDir,
    rw: PathBuf,
    ro: PathBuf,
    outside: PathBuf,
    server: FileServer,
    events: Arc<Mutex<Vec<ServerEvent>>>,
    callers: AllowedCallers,
    shares: SharedShares,
}

impl Setup {
    fn addr(&self) -> SocketAddrV4 {
        self.server.local_addr()
    }

    fn owner(&self) -> Client {
        Client::open(OWNER, self.addr()).expect("owner connects")
    }

    fn events(&self) -> Vec<ServerEvent> {
        self.events.lock().unwrap().clone()
    }
}

fn setup_with(limits: Limits) -> Option<Setup> {
    if !loopback_aliases_work() {
        eprintln!("SKIPPED: this machine cannot bind 127.0.0.2");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let rw = dir.path().join("shared-rw");
    let ro = dir.path().join("shared-ro");
    let outside = dir.path().join("outside");
    for d in [&rw, &ro, &outside] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(ro.join("readme.txt"), b"read only").unwrap();
    fs::create_dir(ro.join("folder")).unwrap();
    fs::write(outside.join("secret.txt"), b"secret").unwrap();
    let mut rw_share = Share::new("rw", "Read-write", rw.to_string_lossy());
    rw_share.read_only = false;
    let ro_share = Share::new("ro", "Read-only", ro.to_string_lossy());
    let shares = SharedShares::new(vec![rw_share, ro_share]);
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let callers = callers();
    let server = start(
        ServerOptions {
            bind: SocketAddrV4::new(SERVER_IP, 0),
            trash_dir: dir.path().join("agent").join("trash"),
            protected: vec![dir.path().join("agent")],
            limits,
        },
        callers.clone(),
        shares.clone(),
        Arc::new(move |e| sink.lock().unwrap().push(e)),
    )
    .unwrap();
    Some(Setup {
        _dir: dir,
        rw,
        ro,
        outside,
        server,
        events,
        callers,
        shares,
    })
}

fn setup() -> Option<Setup> {
    setup_with(Limits::default())
}

fn code(response: Response) -> ErrorCode {
    match response {
        Response::Error(e) => e.code,
        Response::Ok(reply) => panic!("expected an error, got {reply:?}"),
    }
}

fn trash_list(share: &str) -> Request {
    Request::TrashList {
        share: share.into(),
        start: 0,
        limit: None,
    }
}

fn sha(data: &[u8]) -> String {
    sha256_of(data).unwrap().1
}

fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn owner_is_served_guest_unknown_and_self_are_refused() {
    let Some(s) = setup() else { return };
    let mut owner = s.owner();
    let Reply::Shares { protocol, shares } = owner.ok(&Request::Shares) else {
        panic!()
    };
    assert_eq!(protocol, 1);
    let ids: Vec<_> = shares
        .iter()
        .map(|s| (s.id.as_str(), s.read_only))
        .collect();
    assert_eq!(ids, [("rw", false), ("ro", true)]);

    for ip in [GUEST, UNKNOWN] {
        let mut stream = common::connect_from(ip, s.addr()).unwrap();
        let _ = stream.write_all(&nexus_core::files::MAGIC);
        assert!(is_closed(&mut stream), "{ip} must be refused");
    }
    // Even if the agent put this device's own address in the set.
    let mut set = std::collections::BTreeMap::new();
    for ip in [OWNER, SERVER_IP] {
        set.insert(
            ip,
            nexus_core::files::Caller {
                device_id: DeviceId(9),
                name: "x".into(),
            },
        );
    }
    s.callers.set(set);
    let mut stream = common::connect_from(SERVER_IP, s.addr()).unwrap();
    assert!(is_closed(&mut stream), "own address must be refused");

    wait_for("refusal events", || {
        let refused: Vec<_> = s
            .events()
            .into_iter()
            .filter_map(|e| match e {
                ServerEvent::Refused { caller, reason } => Some((caller, reason)),
                _ => None,
            })
            .collect();
        refused.len() == 3
    });
    let events = s.events();
    assert!(events.contains(&ServerEvent::Refused {
        caller: GUEST.into(),
        reason: RefuseReason::NotAllowed
    }));
    assert!(events.contains(&ServerEvent::Refused {
        caller: SERVER_IP.into(),
        reason: RefuseReason::OwnAddress
    }));
    // Events never carry local paths.
    for e in &events {
        let line = e.to_string();
        assert!(!line.contains(&*s.rw.to_string_lossy()), "{line}");
    }

    // The owner is removed from the peers list: its open connection stops
    // at the next request.
    s.callers.set(Default::default());
    owner.send(&Request::Shares).unwrap();
    assert!(is_closed(&mut owner.stream));
}

#[test]
fn read_only_share_refuses_every_write() {
    let Some(s) = setup() else { return };
    let mut c = s.owner();
    let share = || "ro".to_string();
    let writes = [
        Request::Write {
            share: share(),
            path: "new.txt".into(),
            offset: 0,
            length: 3,
            finish: true,
            overwrite: true,
            sha256: None,
        },
        Request::UploadStatus {
            share: share(),
            path: "new.txt".into(),
        },
        Request::UploadCancel {
            share: share(),
            path: "new.txt".into(),
        },
        Request::Mkdir {
            share: share(),
            path: "dir".into(),
        },
        Request::Rename {
            share: share(),
            path: "readme.txt".into(),
            name: "x.txt".into(),
        },
        Request::Move {
            share: share(),
            from: "readme.txt".into(),
            to: "folder/readme.txt".into(),
        },
        Request::Delete {
            share: share(),
            path: "readme.txt".into(),
        },
        Request::TrashRestore {
            share: share(),
            id: "1-0-0".into(),
            to: None,
        },
        Request::TrashPurge {
            share: share(),
            id: None,
        },
    ];
    for w in writes {
        assert!(w.is_write());
        assert_eq!(code(c.call(&w)), ErrorCode::ReadOnly, "{}", w.op());
    }
    // Nothing changed, and the connection still works for reads.
    assert_eq!(fs::read(s.ro.join("readme.txt")).unwrap(), b"read only");
    assert!(!s.ro.join("dir").exists());
    assert_eq!(c.read("ro", "readme.txt", 0, None).unwrap(), b"read only");
    let Reply::Trash { items, .. } = c.ok(&trash_list("ro")) else {
        panic!()
    };
    assert!(items.is_empty());
}

#[test]
fn ranged_download_and_resumed_upload_keep_the_sha256() {
    let Some(s) = setup() else { return };
    let data = bytes(1_500_000, 7);
    fs::write(s.rw.join("big.bin"), &data).unwrap();
    let expected = sha(&data);
    let mut c = s.owner();

    // Download in three ranges, the last one open-ended.
    let mut got = c.read("rw", "big.bin", 0, Some(500_000)).unwrap();
    got.extend(c.read("rw", "big.bin", 500_000, Some(600_000)).unwrap());
    got.extend(c.read("rw", "big.bin", 1_100_000, None).unwrap());
    assert_eq!(sha(&got), expected);
    let Reply::Hash { size, sha256 } = c.ok(&Request::Hash {
        share: "rw".into(),
        path: "big.bin".into(),
    }) else {
        panic!()
    };
    assert_eq!((size, sha256.as_str()), (1_500_000, expected.as_str()));
    assert_eq!(
        code(c.read("rw", "big.bin", 1_500_001, None).unwrap_err()),
        ErrorCode::TooLarge
    );

    // Upload: the connection drops after 400 000 of 1 500 000 bytes.
    let mut first = s.owner();
    let ready = first.begin_write(Request::Write {
        share: "rw".into(),
        path: "copy.bin".into(),
        offset: 0,
        length: data.len() as u64,
        finish: true,
        overwrite: false,
        sha256: Some(expected.clone()),
    });
    assert_eq!(ready, Response::Ok(Reply::Ready { offset: 0 }));
    first.stream.write_all(&data[..400_000]).unwrap();
    first.stream.flush().unwrap();

    // While it runs, the same upload from another connection is busy.
    let busy = c.begin_write(Request::Write {
        share: "rw".into(),
        path: "COPY.bin".into(),
        offset: 0,
        length: 1,
        finish: false,
        overwrite: false,
        sha256: None,
    });
    assert_eq!(code(busy), ErrorCode::Busy);
    first.close();

    let status = |c: &mut Client| match c.ok(&Request::UploadStatus {
        share: "rw".into(),
        path: "copy.bin".into(),
    }) {
        Reply::UploadStatus { partial } => partial,
        other => panic!("{other:?}"),
    };
    wait_for("the partial upload", || status(&mut c) == 400_000);
    assert!(
        !s.rw.join("copy.bin").exists(),
        "not in place before the end"
    );
    // The partial file is not listed.
    let Reply::Entries { entries, .. } = c.ok(&Request::List {
        share: "rw".into(),
        path: "".into(),
        start: 0,
        limit: None,
    }) else {
        panic!()
    };
    assert_eq!(
        entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["big.bin"]
    );

    // A wrong offset is refused; the right one resumes.
    let wrong = c.write("rw", "copy.bin", 10, &data[10..20], false, false, None);
    assert_eq!(code(wrong), ErrorCode::OffsetMismatch);
    let done = c.write(
        "rw",
        "copy.bin",
        400_000,
        &data[400_000..],
        true,
        false,
        Some(expected.clone()),
    );
    assert_eq!(
        done,
        Response::Ok(Reply::Written {
            size: 1_500_000,
            finished: true,
            sha256: Some(expected.clone())
        })
    );
    assert_eq!(sha(&fs::read(s.rw.join("copy.bin")).unwrap()), expected);
    assert_eq!(sha(&c.read("rw", "copy.bin", 0, None).unwrap()), expected);

    // Uploading over it needs overwrite; a wrong SHA-256 is refused.
    let again = c.write("rw", "copy.bin", 0, b"abc", true, false, None);
    assert_eq!(code(again), ErrorCode::AlreadyExists);
    let bad = c.write(
        "rw",
        "copy.bin",
        0,
        b"abc",
        true,
        true,
        Some("0".repeat(64)),
    );
    assert_eq!(code(bad), ErrorCode::HashMismatch);
    assert_eq!(sha(&fs::read(s.rw.join("copy.bin")).unwrap()), expected);
    let replaced = c.write("rw", "copy.bin", 0, b"abc", true, true, Some(sha(b"abc")));
    assert!(matches!(
        replaced,
        Response::Ok(Reply::Written { finished: true, .. })
    ));
    assert_eq!(fs::read(s.rw.join("copy.bin")).unwrap(), b"abc");
}

#[test]
fn mkdir_rename_move_delete_and_restore() {
    let Some(s) = setup() else { return };
    let mut c = s.owner();
    let req_mkdir = |p: &str| Request::Mkdir {
        share: "rw".into(),
        path: p.into(),
    };
    assert_eq!(c.ok(&req_mkdir("docs")), Reply::Done);
    assert_eq!(c.ok(&req_mkdir("docs/2024")), Reply::Done);
    assert_eq!(code(c.call(&req_mkdir("docs"))), ErrorCode::AlreadyExists);
    let w = c.write("rw", "docs/2024/a.txt", 0, b"alpha", true, false, None);
    assert!(matches!(w, Response::Ok(Reply::Written { .. })));

    c.ok(&Request::Rename {
        share: "rw".into(),
        path: "docs/2024/a.txt".into(),
        name: "b.txt".into(),
    });
    c.ok(&Request::Move {
        share: "rw".into(),
        from: "docs/2024/b.txt".into(),
        to: "docs/b.txt".into(),
    });
    assert_eq!(fs::read(s.rw.join("docs").join("b.txt")).unwrap(), b"alpha");
    let into_itself = c.call(&Request::Move {
        share: "rw".into(),
        from: "docs".into(),
        to: "docs/2024/docs".into(),
    });
    assert_eq!(code(into_itself), ErrorCode::InvalidPath);

    // Delete the folder: it goes to the trash outside the shared folder.
    let Reply::Deleted { trash_id } = c.ok(&Request::Delete {
        share: "rw".into(),
        path: "docs".into(),
    }) else {
        panic!()
    };
    assert!(!s.rw.join("docs").exists());
    assert_eq!(
        fs::read_dir(&s.rw).unwrap().count(),
        0,
        "nothing left in the share"
    );
    let Reply::Trash { items, .. } = c.ok(&trash_list("rw")) else {
        panic!()
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, trash_id);
    assert_eq!(items[0].path, "docs");
    assert_eq!(items[0].size, 5);
    assert_eq!(items[0].deleted_by.as_ref().unwrap().name, "laptop");
    assert_eq!(items[0].deleted_by.as_ref().unwrap().device_id, DeviceId(2));
    assert!(items[0].expires_at > items[0].deleted_at);

    // Restore it; a second delete-and-restore onto a taken name needs `to`.
    let restored = c.ok(&Request::TrashRestore {
        share: "rw".into(),
        id: trash_id,
        to: None,
    });
    assert_eq!(
        restored,
        Reply::Restored {
            path: "docs".into()
        }
    );
    assert_eq!(fs::read(s.rw.join("docs").join("b.txt")).unwrap(), b"alpha");

    let Reply::Deleted { trash_id } = c.ok(&Request::Delete {
        share: "rw".into(),
        path: "docs/b.txt".into(),
    }) else {
        panic!()
    };
    c.write("rw", "docs/b.txt", 0, b"beta", true, false, None);
    let taken = c.call(&Request::TrashRestore {
        share: "rw".into(),
        id: trash_id.clone(),
        to: None,
    });
    assert_eq!(code(taken), ErrorCode::AlreadyExists);
    let escape = c.call(&Request::TrashRestore {
        share: "rw".into(),
        id: trash_id.clone(),
        to: Some("../outside/b.txt".into()),
    });
    assert_eq!(code(escape), ErrorCode::InvalidPath);
    let restored = c.ok(&Request::TrashRestore {
        share: "rw".into(),
        id: trash_id,
        to: Some("docs/b (restored).txt".into()),
    });
    assert_eq!(
        restored,
        Reply::Restored {
            path: "docs/b (restored).txt".into()
        }
    );
    assert_eq!(
        fs::read(s.rw.join("docs").join("b (restored).txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(fs::read(s.rw.join("docs").join("b.txt")).unwrap(), b"beta");

    // Purge.
    c.ok(&Request::Delete {
        share: "rw".into(),
        path: "docs/b.txt".into(),
    });
    assert_eq!(
        c.ok(&Request::TrashPurge {
            share: "rw".into(),
            id: None
        }),
        Reply::Purged { count: 1 }
    );
    let Reply::Trash { items, .. } = c.ok(&trash_list("rw")) else {
        panic!()
    };
    assert!(items.is_empty());
}

#[test]
fn bad_requests_get_clear_errors() {
    let Some(s) = setup() else { return };
    let mut c = s.owner();
    for path in [
        "../x",
        "C:\\Windows",
        "\\\\server\\share",
        "a.txt:stream",
        "CON",
        "dir.",
    ] {
        let r = c.call(&Request::Stat {
            share: "rw".into(),
            path: path.into(),
        });
        assert_eq!(code(r), ErrorCode::InvalidPath, "{path}");
    }
    let r = c.call(&Request::Stat {
        share: "nope".into(),
        path: "".into(),
    });
    assert_eq!(code(r), ErrorCode::UnknownShare);
    // Not JSON: an error, and the connection keeps working.
    let frame = nexus_core::files::encode_frame(b"{not json", 100).unwrap();
    c.stream.write_all(&frame).unwrap();
    assert_eq!(code(c.answer().unwrap()), ErrorCode::BadRequest);
    assert!(matches!(c.ok(&Request::Shares), Reply::Shares { .. }));
    // A frame over the limit closes the connection.
    c.stream.write_all(&[0, 1, 0, 0]).unwrap();
    assert_eq!(code(c.answer().unwrap()), ErrorCode::BadRequest);
    assert!(is_closed(&mut c.stream));

    // A share removed while connected is gone at once.
    let mut c = s.owner();
    s.shares.set(vec![]);
    let r = c.call(&Request::List {
        share: "rw".into(),
        path: "".into(),
        start: 0,
        limit: None,
    });
    assert_eq!(code(r), ErrorCode::UnknownShare);

    // Wrong greeting: closed.
    let mut stream = common::connect_from(OWNER, s.addr()).unwrap();
    stream.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    assert!(is_closed(&mut stream));
}

#[test]
fn connection_and_rate_limits() {
    let Some(s) = setup_with(Limits {
        max_connections_per_caller: 1,
        request_burst: 5.0,
        requests_per_sec: 0.0,
        ..Limits::default()
    }) else {
        return;
    };
    let mut first = s.owner();
    let mut second = s.owner();
    assert_eq!(code(second.call(&Request::Shares)), ErrorCode::Busy);
    assert!(is_closed(&mut second.stream));
    for _ in 0..5 {
        first.ok(&Request::Shares);
    }
    assert_eq!(code(first.call(&Request::Shares)), ErrorCode::RateLimited);
    first.close();
    // Once the slot is free, a new connection is admitted, but the request
    // budget is not refilled by reconnecting.
    wait_for("the slot to free up", || {
        Client::open(OWNER, s.addr())
            .map(|mut c| {
                matches!(c.call(&Request::Shares), Response::Error(e) if e.code == ErrorCode::RateLimited)
            })
            .unwrap_or(false)
    });
}

#[test]
fn idle_connections_are_closed() {
    let Some(s) = setup_with(Limits {
        idle_timeout: Duration::from_millis(300),
        ..Limits::default()
    }) else {
        return;
    };
    let mut c = s.owner();
    c.ok(&Request::Shares);
    std::thread::sleep(Duration::from_millis(800));
    assert!(is_closed(&mut c.stream));
}

fn make_junction(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

#[test]
fn junction_out_of_the_share_is_refused_over_the_wire() {
    let Some(s) = setup() else { return };
    if !make_junction(&s.outside, &s.rw.join("escape")) {
        eprintln!("SKIPPED: the OS refused to create a junction");
        return;
    }
    let mut c = s.owner();
    let refused = c.read("rw", "escape/secret.txt", 0, None).unwrap_err();
    assert_eq!(code(refused), ErrorCode::LinkRefused);
    let up = c.write("rw", "escape/planted.txt", 0, b"x", true, false, None);
    assert_eq!(code(up), ErrorCode::LinkRefused);
    assert!(!s.outside.join("planted.txt").exists());
    let Reply::Entries { entries, .. } = c.ok(&Request::List {
        share: "rw".into(),
        path: "".into(),
        start: 0,
        limit: None,
    }) else {
        panic!()
    };
    assert!(entries.is_empty(), "the junction is not listed");
}

#[test]
fn binds_only_to_a_virtual_ip() {
    let dir = tempfile::tempdir().unwrap();
    // Every address, a home LAN address.
    for ip in [Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(192, 168, 1, 10)] {
        let result = start(
            ServerOptions {
                bind: SocketAddrV4::new(ip, 0),
                trash_dir: dir.path().join("trash"),
                protected: vec![],
                limits: Limits::default(),
            },
            AllowedCallers::default(),
            SharedShares::default(),
            Arc::new(|_| {}),
        );
        let kind = result.err().expect("refused").kind();
        assert_eq!(kind, std::io::ErrorKind::InvalidInput);
    }
}

/// Runs a long download, does `end` in the middle and expects the rest
/// never to arrive.
fn download_is_cut_by(end: impl FnOnce(&mut Option<Setup>)) {
    let Some(s) = setup() else { return };
    let size = 64 * 1024 * 1024u64;
    let file = fs::File::create(s.rw.join("huge.bin")).unwrap();
    file.set_len(size).unwrap();
    drop(file);
    let mut c = s.owner();
    let answer = c.call(&Request::Read {
        share: "rw".into(),
        path: "huge.bin".into(),
        offset: 0,
        length: None,
    });
    assert!(matches!(answer, Response::Ok(Reply::Data { length, .. }) if length == size));
    let mut some = [0u8; 1000];
    c.stream.read_exact(&mut some).unwrap();
    let mut s = Some(s);
    end(&mut s);
    let mut rest = Vec::new();
    let _ = c.stream.read_to_end(&mut rest);
    assert!((rest.len() as u64) < size - 1000, "the transfer went on");
}

#[test]
fn removing_the_share_or_caller_or_stopping_cuts_a_running_transfer() {
    download_is_cut_by(|s| s.as_ref().unwrap().shares.set(vec![]));
    download_is_cut_by(|s| s.as_ref().unwrap().callers.set(Default::default()));
    download_is_cut_by(|s| drop(s.take()));
}
