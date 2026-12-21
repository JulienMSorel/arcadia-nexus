//! The guest port filter end to end, without the virtual adapter: the
//! real coordinator on 127.0.0.1, two owner devices (PC and laptop) and a
//! guest with Minecraft (25565) on the PC, their agents' sync and the
//! engines over real UDP sockets on localhost.
//!
//! The guest reaches the PC on 25565 and nothing else, even when it skips
//! its own filter; it never reaches the laptop, even with a tunnel it
//! built itself; the PC may open flows to the guest and gets the answers;
//! once the PC's access for the guest is gone, 25565 is dropped too. A PC
//! restarted from its cached peers, with no coordinator to sync with,
//! applies the guest's rule from the cache at once (P3-05).

mod common;

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use common::{ping, start_coordinator, Coordinator};
use nexus_core::device::Role;
use nexus_core::identity::PrivateKey;
use nexus_net::agent;
use nexus_net::engine::{Engine, Output, PeerSpec};
use nexus_net::filter::{Policy, Ports};
use nexus_net::path::{PathKind, PathTiming};
use nexus_net::{Agent, AgentSettings, CoordClient, Identity, KnownPeer, Secret};

const SYN: u8 = 0x02;
const ACK: u8 = 0x10;

/// A TCP segment without payload (checksums are not checked by anyone
/// here).
fn tcp(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16, flags: u8) -> Vec<u8> {
    let mut p = vec![0u8; 40];
    p[0] = 0x45;
    p[2..4].copy_from_slice(&40u16.to_be_bytes());
    p[8] = 64;
    p[9] = 6;
    p[12..16].copy_from_slice(&src.octets());
    p[16..20].copy_from_slice(&dst.octets());
    p[20..22].copy_from_slice(&sport.to_be_bytes());
    p[22..24].copy_from_slice(&dport.to_be_bytes());
    p[32] = 5 << 4;
    p[33] = flags;
    p
}

/// An ICMP echo reply to [`common::ping`] (identifier 0).
fn echo_reply(src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
    let mut p = ping(src, dst);
    p[20] = 0;
    p
}

struct Device {
    socket: Arc<UdpSocket>,
    agent: Agent,
    identity: Identity,
    delivered: Arc<Mutex<Vec<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

impl Device {
    fn join(coord: &Coordinator, name: &str, role: &Role) -> Device {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let port = socket.local_addr().unwrap().port();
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
            wireguard_port: port,
            advertised_endpoint: Some(format!("127.0.0.1:{port}")),
            sync_interval: Duration::from_secs(15),
        };
        let agent = Agent::new(settings, identity.clone(), Vec::new()).unwrap();
        // A peer synced before it reported its endpoint starts on the
        // (absent) relay; probe the direct path often so it comes back
        // quickly.
        agent.engine().lock().unwrap().set_path_timing(PathTiming {
            probe_interval: Duration::from_millis(300),
            ..PathTiming::default()
        });
        let mut device = Device {
            socket,
            agent,
            identity,
            delivered: Arc::default(),
            stop: Arc::default(),
            pump: None,
        };
        device.pump = Some(device.start_pump());
        device
    }

    fn ip(&self) -> Ipv4Addr {
        self.identity.virtual_ip
    }

    fn engine(&self) -> Arc<Mutex<Engine>> {
        self.agent.engine()
    }

    fn endpoint(&self) -> SocketAddr {
        self.socket.local_addr().unwrap()
    }

    /// UDP in and the timers, like `windows_tunnel` without the adapter:
    /// decrypted packets go to `delivered`.
    fn start_pump(&self) -> JoinHandle<()> {
        let (socket, engine, delivered, stop) = (
            self.socket.clone(),
            self.engine(),
            self.delivered.clone(),
            self.stop.clone(),
        );
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        thread::spawn(move || {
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
                delivered.lock().unwrap().extend(out.to_tunnel);
                for (dst, bytes) in out.to_network {
                    let _ = socket.send_to(&bytes, dst);
                }
            }
        })
    }

    /// Sends over UDP. There is no relay here: a peer without a known
    /// endpoint yet (before the first sync) starts on the relay, and
    /// those datagrams are lost until the direct path is found.
    fn transmit(&self, out: Output) {
        for (dst, bytes) in out.to_network {
            self.socket.send_to(&bytes, dst).unwrap();
        }
    }

    /// One agent sync; what the engine produced is sent.
    fn sync(&mut self) {
        let (out, _, _) = self.agent.step();
        self.transmit(out);
    }

    /// A packet read from this device's "adapter"; returns what the
    /// engine wanted sent (already sent).
    fn send(&self, packet: &[u8]) -> usize {
        let out = self.engine().lock().unwrap().handle_tunnel_packet(packet);
        let n = out.to_network.len();
        self.transmit(out);
        n
    }

    fn got(&self, packet: &[u8]) -> bool {
        self.delivered.lock().unwrap().iter().any(|p| p == packet)
    }

    /// A session with `peer` over the direct path (there is no relay).
    fn has_session_with(&self, peer: Ipv4Addr) -> bool {
        let engine = self.engine();
        let status = engine.lock().unwrap().status();
        status
            .iter()
            .any(|s| s.address == peer && s.last_handshake.is_some() && s.path == PathKind::Direct)
    }

    /// Packets the filter dropped from (inbound) `peer`.
    fn filtered_from(&self, peer: Ipv4Addr) -> u64 {
        let engine = self.engine();
        let drops = engine.lock().unwrap().filter_drops();
        drops
            .iter()
            .find(|d| d.address == peer)
            .map_or(0, |d| d.inbound)
    }

    fn filtered_to(&self, peer: Ipv4Addr) -> u64 {
        let engine = self.engine();
        let drops = engine.lock().unwrap().filter_drops();
        drops
            .iter()
            .find(|d| d.address == peer)
            .map_or(0, |d| d.outbound)
    }

    fn set_policy(&self, policy: Policy) {
        self.engine().lock().unwrap().set_policy(policy);
    }

    /// The agent restarts like `run` after a reboot: a new engine that
    /// starts from `cached` (`peers.json`), with a coordinator nobody
    /// answers, so no sync can happen. Same key, same UDP socket.
    fn restart_offline(&mut self, cached: Vec<KnownPeer>) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.pump.take() {
            pump.join().unwrap();
        }
        self.stop = Arc::default();
        let settings = AgentSettings {
            coordinator: "127.0.0.1:9".into(),
            fingerprint: "ab".repeat(32),
            wireguard_port: self.endpoint().port(),
            advertised_endpoint: None,
            sync_interval: Duration::from_secs(15),
        };
        self.agent = Agent::new(settings, self.identity.clone(), cached).unwrap();
        self.delivered.lock().unwrap().clear();
        self.pump = Some(self.start_pump());
        let out = self.engine().lock().unwrap().start();
        self.transmit(out);
    }

    /// Sends `packet` every second until `done`.
    fn send_until(&self, what: &str, packet: &[u8], mut done: impl FnMut() -> bool) {
        let mut last_send: Option<Instant> = None;
        wait_until(what, || {
            if last_send.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                self.send(packet);
                last_send = Some(Instant::now());
            }
            done()
        });
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_restarted_pc_filters_its_cached_guest_before_any_sync() {
    let coord = start_coordinator();
    let mut pc = Device::join(&coord, "PC", &Role::Owner);
    let guest_role = Role::guest([(pc.identity.device_id, [25565])]);
    let mut guest = Device::join(&coord, "Friend", &guest_role);
    let (pc_ip, guest_ip) = (pc.ip(), guest.ip());
    pc.sync();
    guest.sync();
    pc.sync();

    // The PC restarts from its peers.json, and the coordinator is gone.
    let json = serde_json::to_string(pc.agent.known_peers()).unwrap();
    assert!(
        json.contains("\"role\"") && json.contains("\"reach\""),
        "{json}"
    );
    let cached: Vec<KnownPeer> = serde_json::from_str(&json).unwrap();
    pc.restart_offline(cached);
    let rule = pc.engine().lock().unwrap().policy().rule(guest_ip).clone();
    assert_eq!(rule.inbound, Ports::Only([25565].into()));

    // The tunnel comes back from the cache alone. A guest that skips its
    // own filter reaches 25565 and nothing else.
    wait_until("the restarted PC has a session with the guest", || {
        pc.has_session_with(guest_ip)
    });
    guest.set_policy(Policy::open());
    let minecraft = tcp(guest_ip, 41000, pc_ip, 25565, SYN);
    guest.send_until(
        "the restarted PC gets the Minecraft SYN",
        &minecraft,
        || pc.got(&minecraft),
    );
    let rdp = tcp(guest_ip, 41001, pc_ip, 3389, SYN);
    guest.send_until("the restarted PC drops RDP", &rdp, || {
        pc.filtered_from(guest_ip) > 0
    });
    assert!(!pc.got(&rdp));
    // The PC itself may still reach the guest.
    let call = tcp(pc_ip, 51000, guest_ip, 8080, SYN);
    pc.send_until("the guest gets the PC's SYN", &call, || guest.got(&call));
}

#[test]
fn a_guest_reaches_only_its_port_on_the_pc() {
    let coord = start_coordinator();
    let mut pc = Device::join(&coord, "PC", &Role::Owner);
    let mut laptop = Device::join(&coord, "Laptop", &Role::Owner);
    let guest_role = Role::guest([(pc.identity.device_id, [25565])]);
    let mut guest = Device::join(&coord, "Friend", &guest_role);
    let (pc_ip, laptop_ip, guest_ip) = (pc.ip(), laptop.ip(), guest.ip());

    // Everyone learns everyone they may see (and their endpoints).
    pc.sync();
    laptop.sync();
    guest.sync();
    pc.sync();
    laptop.sync();
    let names: Vec<&str> = guest
        .agent
        .known_peers()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["PC"], "the guest only sees the PC");
    wait_until("guest and PC have a session", || {
        guest.has_session_with(pc_ip) && pc.has_session_with(guest_ip)
    });

    // 25565 on the PC: delivered.
    let minecraft = tcp(guest_ip, 40000, pc_ip, 25565, SYN);
    assert_eq!(guest.send(&minecraft), 1);
    wait_until("the PC gets the Minecraft SYN", || pc.got(&minecraft));

    // 445 and 3389: the guest's own filter stops them before encrypting.
    let smb = tcp(guest_ip, 40001, pc_ip, 445, SYN);
    let rdp = tcp(guest_ip, 40002, pc_ip, 3389, SYN);
    assert_eq!(guest.send(&smb), 0);
    assert_eq!(guest.send(&rdp), 0);
    assert_eq!(guest.filtered_to(pc_ip), 2);

    // A guest that skips its own filter: the PC drops them, and the
    // guest's own pings.
    guest.set_policy(Policy::open());
    assert_eq!(guest.send(&smb), 1);
    assert_eq!(guest.send(&rdp), 1);
    assert_eq!(guest.send(&ping(guest_ip, pc_ip)), 1);
    wait_until("the PC drops 445, 3389 and the ping", || {
        pc.filtered_from(guest_ip) == 3
    });
    assert!(!pc.got(&smb) && !pc.got(&rdp) && !pc.got(&ping(guest_ip, pc_ip)));
    // Minecraft still goes through.
    let minecraft2 = tcp(guest_ip, 40003, pc_ip, 25565, SYN);
    guest.send(&minecraft2);
    wait_until("the PC gets the second Minecraft SYN", || {
        pc.got(&minecraft2)
    });

    // The laptop: the guest has no route to it...
    let to_laptop = tcp(guest_ip, 40004, laptop_ip, 25565, SYN);
    let no_route = guest.engine().lock().unwrap().drops().no_route;
    assert_eq!(guest.send(&to_laptop), 0);
    assert_eq!(
        guest.engine().lock().unwrap().drops().no_route,
        no_route + 1
    );
    // ...and a tunnel it builds itself (the laptop knows its key) carries
    // nothing past the laptop's filter: the guest has no ports there.
    let laptop_key = laptop.identity.private_key.public_key();
    let out = guest.engine().lock().unwrap().add_peer(PeerSpec {
        public_key: laptop_key,
        address: laptop_ip,
        endpoint: Some(laptop.endpoint()),
        persistent_keepalive: Some(25),
        device_id: None,
    });
    guest.transmit(out);
    wait_until("the guest's own tunnel to the laptop is up", || {
        guest.has_session_with(laptop_ip)
    });
    let laptop_rdp = tcp(guest_ip, 40005, laptop_ip, 3389, SYN);
    assert_eq!(guest.send(&to_laptop), 1);
    assert_eq!(guest.send(&laptop_rdp), 1);
    wait_until("the laptop drops both", || {
        laptop.filtered_from(guest_ip) == 2
    });
    assert!(!laptop.got(&to_laptop) && !laptop.got(&laptop_rdp));
    assert!(laptop.delivered.lock().unwrap().is_empty());

    // The PC opens a flow to the guest (with its real filter again) and
    // pings it; the answers come back.
    guest.agent.apply_peers(
        &CoordClient::new(&coord.addr.to_string(), &coord.fingerprint)
            .unwrap()
            .peers(&guest.identity.secret)
            .unwrap(),
    );
    assert_eq!(
        guest.engine().lock().unwrap().policy().rule(pc_ip).outbound,
        nexus_net::filter::Ports::Only([25565].into())
    );
    let call = tcp(pc_ip, 50000, guest_ip, 8080, SYN);
    assert_eq!(pc.send(&call), 1);
    wait_until("the guest gets the PC's SYN", || guest.got(&call));
    let answer = tcp(guest_ip, 8080, pc_ip, 50000, SYN | ACK);
    assert_eq!(guest.send(&answer), 1, "a reply leaves the guest");
    wait_until("the PC gets the answer", || pc.got(&answer));
    let pc_ping = ping(pc_ip, guest_ip);
    pc.send(&pc_ping);
    wait_until("the guest gets the PC's ping", || guest.got(&pc_ping));
    let reply = echo_reply(guest_ip, pc_ip);
    assert_eq!(guest.send(&reply), 1);
    wait_until("the PC gets the echo reply", || pc.got(&reply));

    // The PC's access for the guest is taken away: 25565 is dropped too,
    // also inside the connection that was already open.
    let client = CoordClient::new(&coord.addr.to_string(), &coord.fingerprint).unwrap();
    let mut answer = client.peers(&pc.identity.secret).unwrap();
    let entry = answer
        .peers
        .iter_mut()
        .find(|p| p.device.device_id == guest.identity.device_id)
        .unwrap();
    assert_eq!(
        entry.device.role, guest_role,
        "the PC sees the guest's role"
    );
    entry.device.role = Role::guest([(pc.identity.device_id, Vec::<u16>::new())]);
    pc.agent.apply_peers(&answer);
    let before = pc.filtered_from(guest_ip);
    let minecraft3 = tcp(guest_ip, 40006, pc_ip, 25565, SYN);
    let in_flow = tcp(guest_ip, 40000, pc_ip, 25565, ACK);
    assert_eq!(
        guest.send(&minecraft3),
        1,
        "the guest's own rules are stale"
    );
    assert_eq!(guest.send(&in_flow), 1);
    wait_until("the PC drops 25565", || {
        pc.filtered_from(guest_ip) == before + 2
    });
    assert!(!pc.got(&minecraft3) && !pc.got(&in_flow));
    // The PC itself may still reach the guest.
    let call2 = tcp(pc_ip, 50001, guest_ip, 8080, SYN);
    pc.send(&call2);
    wait_until("the guest still gets the PC", || guest.got(&call2));

    // Owner to owner is untouched.
    wait_until("PC and laptop have a session", || {
        pc.has_session_with(laptop_ip) && laptop.has_session_with(pc_ip)
    });
    // Sent again every second: a rare handshake renewal between the two
    // owners can swallow one packet, which is not what this checks.
    let rdp_to_laptop = tcp(pc_ip, 50002, laptop_ip, 3389, SYN);
    let mut last_send: Option<Instant> = None;
    wait_until("the laptop gets the PC's RDP SYN", || {
        let due = match last_send {
            None => true,
            Some(t) => t.elapsed() >= Duration::from_secs(1),
        };
        if due {
            pc.send(&rdp_to_laptop);
            last_send = Some(Instant::now());
        }
        laptop.got(&rdp_to_laptop)
    });
    assert_eq!(laptop.filtered_from(pc_ip), 0);
    assert_eq!(laptop.engine().lock().unwrap().drops().filtered, 2);
}
