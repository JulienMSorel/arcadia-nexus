//! The relay end to end: the real HTTPS server on 127.0.0.1, devices that
//! open `GET /v1/relay` with the HTTP/1.1 upgrade and exchange frames.
//! Covers delivery both ways, keepalives, permissions (guest only to the
//! owner device it has ports on), offline targets, a malformed frame and a
//! second connection replacing the first.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_coord::relay::{RelayEvent, RelayLog};
use nexus_coord::store::Store;
use nexus_coord::{cli, server, tls};
use nexus_core::device::{DeviceId, Role};
use nexus_core::identity::PrivateKey;
use nexus_core::proto::relay::{Frame, FrameReader, RefuseReason, UPGRADE};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

const WAIT: Duration = Duration::from_secs(5);

struct Coord {
    addr: SocketAddr,
    fingerprint: String,
    store: Arc<Store>,
    events: Arc<Mutex<Vec<RelayEvent>>>,
    handle: axum_server::Handle<SocketAddr>,
    _dir: tempfile::TempDir,
}

impl Drop for Coord {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

async fn start() -> Coord {
    let dir = tempfile::tempdir().unwrap();
    let material = tls::load_or_create(dir.path()).unwrap();
    let store = Arc::new(Store::open(&dir.path().join(cli::DB_FILE)).unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = axum_server::Handle::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let log: RelayLog = Arc::new(move |e| sink.lock().unwrap().push(e));
    let serving =
        server::serve_with_log(listener, store.clone(), &material, handle.clone(), log).unwrap();
    tokio::spawn(serving);
    Coord {
        addr,
        fingerprint: material.fingerprint,
        store,
        events,
        handle,
        _dir: dir,
    }
}

impl Coord {
    /// Registers a device with `role`; returns its id and secret.
    fn join(&self, role: &Role, name: &str) -> (DeviceId, String) {
        let invite = self.store.create_invite(role).unwrap();
        let key = PrivateKey::generate().public_key();
        let reg = self.store.register(&invite, &key, name).unwrap();
        (reg.device_id, reg.secret)
    }

    async fn tls(&self) -> TlsStream<TcpStream> {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let connector = TlsConnector::from(tls::pinned_client_config(&self.fingerprint).unwrap());
        let name = ServerName::try_from("arcadia-nexus-coordinator").unwrap();
        connector.connect(name, tcp).await.unwrap()
    }

    /// Sends the relay request; returns the status line's code and, after
    /// a 101, the upgraded stream.
    async fn open(&self, secret: Option<&str>, upgrade: bool) -> (u16, String, Option<Relay>) {
        let mut stream = self.tls().await;
        let mut req = String::from("GET /v1/relay HTTP/1.1\r\nHost: coordinator\r\n");
        if let Some(secret) = secret {
            req.push_str(&format!("Authorization: Bearer {secret}\r\n"));
        }
        if upgrade {
            req.push_str(&format!("Connection: Upgrade\r\nUpgrade: {UPGRADE}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        // Read the head one byte at a time so no frame byte is consumed.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0u8; 1];
            let n = tokio::time::timeout(WAIT, stream.read(&mut b))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(n, 1, "closed inside the head: {head:?}");
            head.push(b[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        if status == 101 {
            (
                status,
                head,
                Some(Relay {
                    stream,
                    reader: FrameReader::new(),
                }),
            )
        } else {
            // Error answers carry a JSON body after the head.
            let mut rest = vec![0u8; 256];
            let n = tokio::time::timeout(WAIT, stream.read(&mut rest))
                .await
                .unwrap()
                .unwrap_or(0);
            let body = String::from_utf8_lossy(&rest[..n]).to_string();
            (status, head + &body, None)
        }
    }

    async fn relay(&self, secret: &str) -> Relay {
        let (status, head, relay) = self.open(Some(secret), true).await;
        assert_eq!(status, 101, "{head}");
        assert!(head
            .to_ascii_lowercase()
            .contains("upgrade: arcadia-relay/1"));
        relay.unwrap()
    }

    fn events(&self) -> Vec<RelayEvent> {
        self.events.lock().unwrap().clone()
    }
}

struct Relay {
    stream: TlsStream<TcpStream>,
    reader: FrameReader,
}

impl Relay {
    async fn send(&mut self, frame: Frame) {
        self.send_raw(&frame.encode().unwrap()).await;
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).await.unwrap();
        self.stream.flush().await.unwrap();
    }

    /// The next frame, or `None` when the coordinator closed the
    /// connection.
    async fn next(&mut self) -> Option<Frame> {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(frame) = self.reader.next_frame().unwrap() {
                return Some(frame);
            }
            let read = tokio::time::timeout(WAIT, self.stream.read(&mut buf))
                .await
                .expect("no frame within 5 s");
            match read {
                Ok(0) | Err(_) => return None,
                Ok(n) => self.reader.push(&buf[..n]),
            }
        }
    }

    /// Nothing arrives within `wait`.
    async fn quiet(&mut self, wait: Duration) {
        let mut buf = [0u8; 64];
        match tokio::time::timeout(wait, self.stream.read(&mut buf)).await {
            Err(_) => {}
            Ok(read) => panic!("unexpected data: {read:?}"),
        }
    }
}

fn send(to: DeviceId, payload: &[u8]) -> Frame {
    Frame::Send {
        to,
        payload: payload.to_vec(),
    }
}

/// Waits until the hub sees exactly `ids` connected (connections
/// register on their own task after the 101).
async fn wait_connected(coord: &Coord, count: usize) {
    for _ in 0..100 {
        let connected = coord
            .events()
            .iter()
            .filter(|e| matches!(e, RelayEvent::Connected { .. }))
            .count();
        if connected >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("relay connections did not register: {:?}", coord.events());
}

#[tokio::test]
async fn relay_needs_a_device_secret_and_the_upgrade() {
    let coord = start().await;
    let (_, secret) = coord.join(&Role::Owner, "PC");
    let (status, answer, _) = coord.open(None, true).await;
    assert_eq!(status, 401, "{answer}");
    assert!(answer.contains("unauthorized"));
    let (status, _, _) = coord
        .open(Some("wrong-secret-wrong-secret-wrong-secret-xx"), true)
        .await;
    assert_eq!(status, 401);
    let (status, answer, _) = coord.open(Some(&secret), false).await;
    assert_eq!(status, 426, "{answer}");
    assert!(answer.contains("upgrade_required"));
}

#[tokio::test]
async fn owner_devices_relay_to_each_other_byte_for_byte() {
    let coord = start().await;
    let (pc, pc_secret) = coord.join(&Role::Owner, "PC");
    let (laptop, laptop_secret) = coord.join(&Role::Owner, "Laptop");
    let mut a = coord.relay(&pc_secret).await;
    let mut b = coord.relay(&laptop_secret).await;
    wait_connected(&coord, 2).await;

    // A WireGuard handshake initiation is 148 bytes; any bytes go through
    // unchanged (the coordinator never reads them).
    let datagram: Vec<u8> = (0..148u8).collect();
    a.send(send(laptop, &datagram)).await;
    assert_eq!(
        b.next().await,
        Some(Frame::Deliver {
            from: pc,
            payload: datagram.clone()
        })
    );
    let big = vec![0xab; nexus_core::proto::relay::MAX_PAYLOAD];
    b.send(send(pc, &big)).await;
    assert_eq!(
        a.next().await,
        Some(Frame::Deliver {
            from: laptop,
            payload: big
        })
    );

    // Keepalives are answered.
    a.send(Frame::KeepAlive).await;
    assert_eq!(a.next().await, Some(Frame::KeepAlive));

    // To itself: refused, never echoed.
    a.send(send(pc, b"me")).await;
    assert_eq!(
        a.next().await,
        Some(Frame::Refused {
            to: pc,
            reason: RefuseReason::NotAllowed
        })
    );
}

#[tokio::test]
async fn a_guest_relays_only_to_the_owner_device_it_has_ports_on() {
    let coord = start().await;
    let (pc, pc_secret) = coord.join(&Role::Owner, "PC");
    let (laptop, laptop_secret) = coord.join(&Role::Owner, "Laptop");
    let (friend, friend_secret) = coord.join(&Role::guest([(pc, [25565])]), "Friend");
    let (other, other_secret) = coord.join(&Role::guest([(pc, [25565])]), "Other");
    let mut pc_relay = coord.relay(&pc_secret).await;
    let mut laptop_relay = coord.relay(&laptop_secret).await;
    let mut friend_relay = coord.relay(&friend_secret).await;
    let mut other_relay = coord.relay(&other_secret).await;
    wait_connected(&coord, 4).await;

    friend_relay.send(send(pc, b"to the pc")).await;
    assert_eq!(
        pc_relay.next().await,
        Some(Frame::Deliver {
            from: friend,
            payload: b"to the pc".to_vec()
        })
    );
    pc_relay.send(send(friend, b"answer")).await;
    assert_eq!(
        friend_relay.next().await,
        Some(Frame::Deliver {
            from: pc,
            payload: b"answer".to_vec()
        })
    );

    // Not the laptop (no ports there), not the other guest, both ways.
    for to in [laptop, other] {
        friend_relay.send(send(to, b"sneaky")).await;
        assert_eq!(
            friend_relay.next().await,
            Some(Frame::Refused {
                to,
                reason: RefuseReason::NotAllowed
            })
        );
    }
    laptop_relay.send(send(friend, b"hello?")).await;
    assert_eq!(
        laptop_relay.next().await,
        Some(Frame::Refused {
            to: friend,
            reason: RefuseReason::NotAllowed
        })
    );
    laptop_relay.quiet(Duration::from_millis(300)).await;
    other_relay.quiet(Duration::from_millis(300)).await;
    friend_relay.quiet(Duration::from_millis(300)).await;

    // A second refusal for the same target within 5 s is not sent again.
    friend_relay.send(send(laptop, b"again")).await;
    friend_relay.quiet(Duration::from_millis(300)).await;

    let events = coord.events();
    assert!(events.contains(&RelayEvent::NotAllowed {
        device: friend,
        name: "Friend".into(),
        to: laptop
    }));
    let friend_refusals = events
        .iter()
        .filter(|e| matches!(e, RelayEvent::NotAllowed { device, to, .. } if *device == friend && *to == laptop))
        .count();
    assert_eq!(friend_refusals, 1, "logged once per target");
}

#[tokio::test]
async fn offline_targets_are_refused() {
    let coord = start().await;
    let (_, pc_secret) = coord.join(&Role::Owner, "PC");
    let (laptop, _) = coord.join(&Role::Owner, "Laptop");
    let mut a = coord.relay(&pc_secret).await;
    a.send(send(laptop, b"anyone?")).await;
    assert_eq!(
        a.next().await,
        Some(Frame::Refused {
            to: laptop,
            reason: RefuseReason::Offline
        })
    );
    // A device registered after the connection opened is found too.
    let (phone, phone_secret) = coord.join(&Role::Owner, "Phone");
    let mut p = coord.relay(&phone_secret).await;
    wait_connected(&coord, 2).await;
    tokio::time::sleep(nexus_coord::relay::POLICY_MISS_REFRESH).await;
    a.send(send(phone, b"new one")).await;
    assert!(matches!(p.next().await, Some(Frame::Deliver { .. })));
}

#[tokio::test]
async fn malformed_frames_close_the_connection() {
    let coord = start().await;
    let (_, secret) = coord.join(&Role::Owner, "PC");
    let mut a = coord.relay(&secret).await;
    // An oversize Send: refused from its header alone.
    a.send_raw(&[1, 0xff, 0xff]).await;
    assert_eq!(a.next().await, None);

    let mut a = coord.relay(&secret).await;
    // A frame only the coordinator may send.
    a.send(Frame::Deliver {
        from: DeviceId(2),
        payload: vec![1],
    })
    .await;
    assert_eq!(a.next().await, None);

    let mut a = coord.relay(&secret).await;
    a.send_raw(&[42, 0, 0]).await;
    assert_eq!(a.next().await, None);
}

#[tokio::test]
async fn a_new_connection_replaces_the_old_one() {
    let coord = start().await;
    let (pc, pc_secret) = coord.join(&Role::Owner, "PC");
    let (laptop, laptop_secret) = coord.join(&Role::Owner, "Laptop");
    let mut old = coord.relay(&laptop_secret).await;
    wait_connected(&coord, 1).await;
    let mut new = coord.relay(&laptop_secret).await;
    wait_connected(&coord, 2).await;
    assert_eq!(old.next().await, None, "the old connection is closed");

    let mut a = coord.relay(&pc_secret).await;
    a.send(send(laptop, b"which one?")).await;
    assert_eq!(
        new.next().await,
        Some(Frame::Deliver {
            from: pc,
            payload: b"which one?".to_vec()
        })
    );
    // The replaced connection's end does not unregister the new one.
    assert!(coord.events().iter().any(|e| matches!(
        e,
        RelayEvent::Disconnected { device, reason: nexus_coord::relay::CloseReason::Replaced, .. } if *device == laptop
    )));
}
