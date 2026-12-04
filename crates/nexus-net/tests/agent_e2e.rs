//! End to end, without the virtual adapter: the real coordinator on
//! 127.0.0.1 with a temporary data folder, two devices that join with
//! owner invites, and their agents' sync loop. Each must end up with the
//! other as a peer (key, virtual IP, endpoint); then the two engines
//! handshake over real UDP sockets on localhost and carry a ping.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nexus_coord::store::Store;
use nexus_coord::{cli, server, tls};
use nexus_core::device::Role;
use nexus_core::identity::PrivateKey;
use nexus_core::proto::ErrorCode;
use nexus_net::agent::{self, AgentEvent};
use nexus_net::engine::{Engine, Output};
use nexus_net::{Agent, AgentSettings, CoordClient, CoordError, Identity, Secret};

struct Coordinator {
    addr: SocketAddr,
    fingerprint: String,
    store: Arc<Store>,
    handle: axum_server::Handle<SocketAddr>,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

fn start_coordinator() -> Coordinator {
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

/// A device: its UDP socket (the WireGuard port), key and agent.
struct Device {
    socket: Arc<UdpSocket>,
    agent: Agent,
    identity: Identity,
}

fn join(coord: &Coordinator, name: &str) -> Device {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let port = socket.local_addr().unwrap().port();
    let private_key = PrivateKey::generate();
    let invite = coord.store.create_invite(&Role::Owner).unwrap();
    let client = CoordClient::new(&coord.addr.to_string(), &coord.fingerprint).unwrap();
    let reg = agent::join(
        &client,
        &Secret::new(invite),
        &private_key.public_key(),
        name,
    )
    .unwrap();
    let identity = Identity {
        device_id: reg.device_id,
        virtual_ip: reg.virtual_ip,
        private_key,
        secret: reg.secret,
    };
    let settings = AgentSettings {
        coordinator: coord.addr.to_string(),
        fingerprint: coord.fingerprint.clone(),
        wireguard_port: port,
        // Everything is on 127.0.0.1, like the PC that hosts the coordinator.
        advertised_endpoint: Some(format!("127.0.0.1:{port}")),
        sync_interval: Duration::from_secs(15),
    };
    let agent = Agent::new(settings, identity.clone(), Vec::new()).unwrap();
    Device {
        socket,
        agent,
        identity,
    }
}

fn send(socket: &UdpSocket, out: Output) {
    for (dst, bytes) in out.to_network {
        socket.send_to(&bytes, dst).unwrap();
    }
}

/// Receives datagrams for `engine` until `stop`, sends its answers and
/// hands decrypted packets to `delivered`.
fn pump(
    socket: Arc<UdpSocket>,
    engine: Arc<Mutex<Engine>>,
    delivered: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    socket
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    thread::spawn(move || {
        let mut buf = vec![0u8; 65_536];
        while !stop.load(Ordering::Relaxed) {
            let out = match socket.recv_from(&mut buf) {
                Ok((n, src)) => engine.lock().unwrap().handle_datagram(src, &buf[..n]),
                Err(_) => engine.lock().unwrap().tick(),
            };
            for packet in &out.to_tunnel {
                let _ = delivered.send(packet.clone());
            }
            for (dst, bytes) in out.to_network {
                let _ = socket.send_to(&bytes, dst);
            }
        }
    })
}

/// An ICMP echo request from `src` to `dst`.
fn ping(src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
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

#[test]
fn two_agents_find_each_other_through_the_coordinator() {
    let coord = start_coordinator();

    // A wrong fingerprint is refused before anything is sent.
    let wrong = CoordClient::new(&coord.addr.to_string(), &"AB".repeat(32)).unwrap();
    assert_eq!(wrong.info().unwrap_err(), CoordError::WrongCertificate);
    let info = CoordClient::new(&coord.addr.to_string(), &coord.fingerprint)
        .unwrap()
        .info()
        .unwrap();
    assert_eq!(info.service, nexus_core::proto::SERVICE);

    let mut pc = join(&coord, "PC");
    let mut laptop = join(&coord, "Laptop");
    assert_eq!(pc.identity.virtual_ip, Ipv4Addr::new(100, 64, 0, 1));
    assert_eq!(laptop.identity.virtual_ip, Ipv4Addr::new(100, 64, 0, 2));
    let pc_endpoint = pc.socket.local_addr().unwrap();
    let laptop_endpoint = laptop.socket.local_addr().unwrap();

    // A spent invite is refused with its code.
    let client = CoordClient::new(&coord.addr.to_string(), &coord.fingerprint).unwrap();
    let invite = coord.store.create_invite(&Role::Owner).unwrap();
    let key = PrivateKey::generate().public_key();
    agent::join(&client, &Secret::new(invite.clone()), &key, "Spare").unwrap();
    let again = agent::join(&client, &Secret::new(invite), &key, "Spare");
    assert_eq!(again.unwrap_err().code(), Some(ErrorCode::InviteUsed));

    // whoami from localhost: why the PC needs advertised_endpoint.
    let seen = client.whoami(&pc.identity.secret).unwrap().address;
    assert_eq!(
        agent::endpoint_from_whoami(seen, 41641),
        Err(agent::NoEndpoint::Loopback(seen.ip()))
    );

    // First round: the PC sees the laptop (no endpoint yet) and reports
    // its own; the laptop then sees the PC with its endpoint.
    let (pc_out, pc_events, wait) = pc.agent.step();
    assert_eq!(wait, Duration::from_secs(15));
    assert!(
        pc_events.contains(&AgentEvent::PeerAdded {
            name: "Laptop".into(),
            address: laptop.identity.virtual_ip,
            endpoint: None,
        }),
        "{pc_events:?}"
    );
    assert!(pc_events.contains(&AgentEvent::EndpointReported(pc_endpoint)));
    assert!(
        pc_out.to_network.is_empty(),
        "no endpoint: no handshake yet"
    );

    let (laptop_out, laptop_events, _) = laptop.agent.step();
    assert!(
        laptop_events.contains(&AgentEvent::PeerAdded {
            name: "PC".into(),
            address: pc.identity.virtual_ip,
            endpoint: Some(pc_endpoint),
        }),
        "{laptop_events:?}"
    );
    assert_eq!(laptop_out.to_network.len(), 1, "handshake to the PC");
    assert_eq!(laptop_out.to_network[0].0, pc_endpoint);

    // Second round: the PC learns the laptop's endpoint.
    let (pc_out2, pc_events, _) = pc.agent.step();
    assert!(
        pc_events.contains(&AgentEvent::PeerEndpoint {
            name: "Laptop".into(),
            address: laptop.identity.virtual_ip,
            endpoint: laptop_endpoint,
        }),
        "{pc_events:?}"
    );
    assert!(!pc_events
        .iter()
        .any(|e| matches!(e, AgentEvent::EndpointReported(_))));

    // Each has the other with the right key, virtual IP and endpoint (and
    // the spare device, which never reported an endpoint).
    for (me, other, other_endpoint) in
        [(&pc, &laptop, laptop_endpoint), (&laptop, &pc, pc_endpoint)]
    {
        let peers = me.agent.engine().lock().unwrap().announced_peers();
        assert_eq!(peers.len(), 2, "{peers:?}");
        let other_key = other.identity.private_key.public_key();
        let peer = peers.iter().find(|p| p.public_key == other_key).unwrap();
        assert_eq!(peer.address, other.identity.virtual_ip);
        assert_eq!(peer.endpoint, Some(other_endpoint));
        let spare = peers.iter().find(|p| p.public_key == key).unwrap();
        assert_eq!(spare.endpoint, None);
        assert_eq!(me.agent.known_peers().len(), 2);
    }

    // The engines handshake over real UDP and carry a ping.
    let stop = Arc::new(AtomicBool::new(false));
    let (pc_tx, _pc_rx) = mpsc::channel();
    let (laptop_tx, laptop_rx) = mpsc::channel();
    let pumps = [
        pump(pc.socket.clone(), pc.agent.engine(), pc_tx, stop.clone()),
        pump(
            laptop.socket.clone(),
            laptop.agent.engine(),
            laptop_tx,
            stop.clone(),
        ),
    ];
    send(&laptop.socket, laptop_out);
    send(&pc.socket, pc_out2);

    let deadline = Instant::now() + Duration::from_secs(10);
    let connected = |d: &Device, to: Ipv4Addr| {
        d.agent
            .engine()
            .lock()
            .unwrap()
            .status()
            .iter()
            .any(|s| s.address == to && s.last_handshake.is_some())
    };
    let (pc_ip, laptop_ip) = (pc.identity.virtual_ip, laptop.identity.virtual_ip);
    while !(connected(&pc, laptop_ip) && connected(&laptop, pc_ip)) {
        assert!(Instant::now() < deadline, "no handshake within 10 s");
        thread::sleep(Duration::from_millis(20));
    }
    let request = ping(pc.identity.virtual_ip, laptop.identity.virtual_ip);
    let out = pc
        .agent
        .engine()
        .lock()
        .unwrap()
        .handle_tunnel_packet(&request);
    send(&pc.socket, out);
    let got = laptop_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(got, request);

    // A later sync changes nothing and keeps the session.
    let (out, events, _) = laptop.agent.step();
    assert!(out.to_network.is_empty());
    assert!(
        events
            .iter()
            .all(|e| matches!(e, AgentEvent::PeersSynced(_))),
        "{events:?}"
    );
    assert!(connected(&laptop, pc_ip));

    stop.store(true, Ordering::Relaxed);
    for p in pumps {
        p.join().unwrap();
    }
}
