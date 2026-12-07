//! The relay end to end, without the virtual adapter: the real
//! coordinator on 127.0.0.1, two owner devices whose direct UDP path is
//! impossible (each advertises an endpoint that swallows every datagram),
//! their agents' sync and the same transport the Windows tunnel uses.
//! Both must move each other to the relay, handshake through it and carry
//! a ping both ways. A guest with ports on the PC only may relay to the
//! PC, never to the laptop.

mod common;

use std::collections::HashMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use common::{ping, start_coordinator, Coordinator};
use nexus_core::device::{DeviceId, Role};
use nexus_core::identity::PrivateKey;
use nexus_core::proto::relay::RefuseReason;
use nexus_net::agent::{self, AgentEvent};
use nexus_net::engine::Output;
use nexus_net::path::{PathKind, PathTiming};
use nexus_net::{
    Agent, AgentSettings, CoordClient, Identity, RelayEvent, RelayInbound, Secret, Transport,
};

/// Short times so the test does not wait 12 s for the switch.
fn fast() -> PathTiming {
    PathTiming {
        direct_timeout: Duration::from_millis(800),
        direct_silence: Duration::from_secs(3),
        probe_interval: Duration::from_secs(60),
    }
}

struct Device {
    socket: Arc<UdpSocket>,
    agent: Agent,
    identity: Identity,
    /// Where it claims to be reachable: a socket nobody reads.
    black_hole: UdpSocket,
}

fn join(coord: &Coordinator, name: &str, role: &Role) -> Device {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let black_hole = UdpSocket::bind("127.0.0.1:0").unwrap();
    let advertised = black_hole.local_addr().unwrap();
    let private_key = PrivateKey::generate();
    let invite = coord.store.create_invite(role).unwrap();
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
        wireguard_port: socket.local_addr().unwrap().port(),
        advertised_endpoint: Some(advertised.to_string()),
        sync_interval: Duration::from_secs(15),
    };
    let agent = Agent::new(settings, identity.clone(), Vec::new()).unwrap();
    agent.engine().lock().unwrap().set_path_timing(fast());
    Device {
        socket,
        agent,
        identity,
        black_hole,
    }
}

/// What a running device saw.
#[derive(Default)]
struct Seen {
    /// Decrypted packets written to the "adapter".
    delivered: Vec<Vec<u8>>,
    /// Senders of datagrams that came through the relay.
    relayed_from: Vec<DeviceId>,
    relay_events: Vec<RelayEvent>,
}

/// The data path of one device: UDP and relay in, engine, transport out,
/// like `windows_tunnel` without the adapter.
struct Running {
    transport: Transport,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Running {
    fn start(device: &Device) -> Running {
        let (relay, relay_rx) = device.agent.relay_client();
        let transport = Transport::new(device.socket.clone(), Some(relay));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let engine = device.agent.engine();
        let mut threads = Vec::new();

        // UDP in, plus the timers (path checks included).
        {
            let (engine, transport, seen, stop) = (
                engine.clone(),
                transport.clone(),
                seen.clone(),
                stop.clone(),
            );
            let socket = device.socket.clone();
            socket
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            threads.push(thread::spawn(move || {
                let mut buf = vec![0u8; 65_536];
                let mut last_tick = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    let mut out = match socket.recv_from(&mut buf) {
                        Ok((n, src)) => engine.lock().unwrap().handle_datagram(src, &buf[..n]),
                        Err(_) => Output::default(),
                    };
                    if last_tick.elapsed() >= Duration::from_millis(100) {
                        last_tick = Instant::now();
                        out.extend(engine.lock().unwrap().tick());
                    }
                    carry(&transport, &seen, out);
                }
            }));
        }

        // Relay in.
        {
            let (engine, transport, seen, stop) =
                (engine, transport.clone(), seen.clone(), stop.clone());
            threads.push(thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match relay_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(RelayInbound::Deliver { from, payload }) => {
                            seen.lock().unwrap().relayed_from.push(from);
                            let out = engine.lock().unwrap().handle_relayed(from, &payload);
                            carry(&transport, &seen, out);
                        }
                        Ok(RelayInbound::Event(event)) => {
                            seen.lock().unwrap().relay_events.push(event)
                        }
                        Err(_) => {}
                    }
                }
            }));
        }
        Running {
            transport,
            seen,
            stop,
            threads,
        }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(relay) = self.transport.relay() {
            relay.stop();
        }
        for t in self.threads {
            t.join().unwrap();
        }
    }
}

fn carry(transport: &Transport, seen: &Mutex<Seen>, mut out: Output) {
    transport.send(&mut out);
    seen.lock().unwrap().delivered.extend(out.to_tunnel);
}

/// The path and handshake state `me` has for the peer at `peer`.
fn peer_state(me: &Device, peer: Ipv4Addr) -> Option<(PathKind, bool)> {
    let engine = me.agent.engine();
    let status = engine.lock().unwrap().status();
    status
        .iter()
        .find(|s| s.address == peer)
        .map(|s| (s.path, s.last_handshake.is_some()))
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Collects relay events of a bare relay client until `want` matches.
fn wait_event(rx: &Receiver<RelayInbound>, want: impl Fn(&RelayInbound) -> bool) -> RelayInbound {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let item = rx.recv_timeout(left).expect("relay event in time");
        if want(&item) {
            return item;
        }
    }
}

#[test]
fn devices_without_a_direct_path_talk_through_the_relay() {
    let coord = start_coordinator();
    let mut pc = join(&coord, "PC", &Role::Owner);
    let mut laptop = join(&coord, "Laptop", &Role::Owner);
    let (pc_ip, laptop_ip) = (pc.identity.virtual_ip, laptop.identity.virtual_ip);

    let pc_run = Running::start(&pc);
    let laptop_run = Running::start(&laptop);
    // Two rounds of sync: each learns the other's (useless) endpoint.
    pc_run.transport.send(&mut pc.agent.step().0);
    laptop_run.transport.send(&mut laptop.agent.step().0);
    pc_run.transport.send(&mut pc.agent.step().0);
    let endpoints: HashMap<_, _> = laptop
        .agent
        .known_peers()
        .iter()
        .map(|p| (p.name.clone(), p.endpoint))
        .collect();
    assert_eq!(
        endpoints["PC"],
        Some(pc.black_hole.local_addr().unwrap()),
        "the laptop only knows the PC's useless endpoint"
    );

    wait_until("both on the relay with a handshake", || {
        peer_state(&pc, laptop_ip) == Some((PathKind::Relay, true))
            && peer_state(&laptop, pc_ip) == Some((PathKind::Relay, true))
    });
    assert!(pc_run.transport.relay().unwrap().is_connected());
    assert!(laptop_run.transport.relay().unwrap().is_connected());
    // The direct path was tried first: handshakes went to the dead ends.
    for device in [&pc, &laptop] {
        device.black_hole.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 256];
        assert!(
            device.black_hole.recv_from(&mut buf).is_ok(),
            "a direct handshake was sent first"
        );
    }

    // A ping each way, through the relay.
    let request = ping(pc_ip, laptop_ip);
    let mut out = pc
        .agent
        .engine()
        .lock()
        .unwrap()
        .handle_tunnel_packet(&request);
    assert!(out.to_network.is_empty());
    assert_eq!(out.to_relay.len(), 1);
    pc_run.transport.send(&mut out);
    wait_until("the ping reaches the laptop", || {
        laptop_run.seen.lock().unwrap().delivered.contains(&request)
    });
    let reply = ping(laptop_ip, pc_ip);
    let mut out = laptop
        .agent
        .engine()
        .lock()
        .unwrap()
        .handle_tunnel_packet(&reply);
    laptop_run.transport.send(&mut out);
    wait_until("the reply reaches the PC", || {
        pc_run.seen.lock().unwrap().delivered.contains(&reply)
    });
    assert!(pc_run
        .seen
        .lock()
        .unwrap()
        .relayed_from
        .contains(&laptop.identity.device_id));
    assert!(pc_run
        .seen
        .lock()
        .unwrap()
        .relay_events
        .contains(&RelayEvent::Connected));

    // The next sync records the path for `status`.
    let (_, events, _) = laptop.agent.step();
    let synced = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::PeersSynced(peers) => Some(peers.clone()),
            _ => None,
        })
        .expect("a sync");
    let pc_entry = synced.iter().find(|p| p.name == "PC").unwrap();
    assert_eq!(pc_entry.path, Some(PathKind::Relay));

    // A guest with ports on the PC only: may relay to the PC, never to
    // the laptop (it has no ports there).
    let mut guest = join(
        &coord,
        "Friend",
        &Role::guest([(pc.identity.device_id, [25565])]),
    );
    let (_, guest_events, _) = guest.agent.step();
    // A guest never gets the server status (the coordinator answers 403).
    assert!(
        !guest_events
            .iter()
            .any(|e| matches!(e, AgentEvent::Server(_))),
        "{guest_events:?}"
    );
    let names: Vec<&str> = guest
        .agent
        .known_peers()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["PC"]);
    let (guest_relay, guest_rx) = guest.agent.relay_client();
    guest_relay.send(laptop.identity.device_id, b"not for you".to_vec());
    let refused = wait_event(&guest_rx, |i| {
        matches!(i, RelayInbound::Event(RelayEvent::Refused { .. }))
    });
    assert_eq!(
        refused,
        RelayInbound::Event(RelayEvent::Refused {
            to: laptop.identity.device_id,
            reason: RefuseReason::NotAllowed
        })
    );
    guest_relay.send(pc.identity.device_id, b"hello pc".to_vec());
    wait_until("the PC gets the guest's datagram", || {
        pc_run
            .seen
            .lock()
            .unwrap()
            .relayed_from
            .contains(&guest.identity.device_id)
    });
    assert!(!laptop_run
        .seen
        .lock()
        .unwrap()
        .relayed_from
        .contains(&guest.identity.device_id));
    guest_relay.stop();

    pc_run.stop();
    laptop_run.stop();
}

#[test]
fn a_replaced_relay_connection_reconnects_with_backoff() {
    // The relay connection is replaced by a second client of the same
    // device (as after a restart): the old one reports the loss and
    // reconnects with backoff instead of giving up.
    let coord = start_coordinator();
    let pc = join(&coord, "PC", &Role::Owner);
    let (first, first_rx) = pc.agent.relay_client();
    first.start();
    wait_event(&first_rx, |i| {
        *i == RelayInbound::Event(RelayEvent::Connected)
    });
    let (second, second_rx) = pc.agent.relay_client();
    second.start();
    wait_event(&second_rx, |i| {
        *i == RelayInbound::Event(RelayEvent::Connected)
    });
    let lost = wait_event(&first_rx, |i| {
        matches!(i, RelayInbound::Event(RelayEvent::Disconnected { .. }))
    });
    let RelayInbound::Event(RelayEvent::Disconnected { retry_in, .. }) = lost else {
        unreachable!()
    };
    assert_eq!(retry_in, Duration::from_secs(1));
    // And it comes back.
    wait_event(&first_rx, |i| {
        *i == RelayInbound::Event(RelayEvent::Connected)
    });
    first.stop();
    second.stop();
}
