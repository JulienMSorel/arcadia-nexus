//! The WireGuard engine: one boringtun [`Tunn`] per peer plus the routing
//! table, with no sockets and no adapter. Callers feed it packets from the
//! adapter, datagrams from the UDP socket and timer ticks, and carry out
//! the returned [`Output`]. That keeps the whole data path unit-testable.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use boringtun::noise::errors::WireGuardError;
use boringtun::noise::handshake::parse_handshake_anon;
use boringtun::noise::{Packet, Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};

use crate::routing::{DatagramRoute, OutboundRoute, PeerTable};
use crate::test_config::TestConfig;

/// Scratch buffer size: the largest IP packet plus WireGuard overhead.
const BUF_LEN: usize = 65_536 + 64;

/// What the caller has to do after handing something to the [`Engine`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// UDP datagrams to send.
    pub to_network: Vec<(SocketAddr, Vec<u8>)>,
    /// Decrypted IP packets to write to the adapter.
    pub to_tunnel: Vec<Vec<u8>>,
    /// Things worth a log line.
    pub events: Vec<Event>,
}

/// Noteworthy changes, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    HandshakeComplete {
        peer: Ipv4Addr,
    },
    EndpointChanged {
        peer: Ipv4Addr,
        endpoint: SocketAddr,
    },
    /// No handshake for 90 s; with a keepalive we start over right away.
    ConnectionExpired {
        peer: Ipv4Addr,
        retrying: bool,
    },
    PeerError {
        peer: Ipv4Addr,
        error: String,
    },
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::HandshakeComplete { peer } => {
                write!(f, "handshake with {peer} complete: tunnel is up")
            }
            Event::EndpointChanged { peer, endpoint } => {
                write!(f, "{peer} is now reached at {endpoint}")
            }
            Event::ConnectionExpired {
                peer,
                retrying: true,
            } => write!(
                f,
                "no handshake with {peer} for 90 s, trying again \
                 (is the other side running? is UDP blocked by a firewall?)"
            ),
            Event::ConnectionExpired {
                peer,
                retrying: false,
            } => write!(
                f,
                "no handshake with {peer} for 90 s; waiting for traffic to it"
            ),
            Event::PeerError { peer, error } => write!(f, "{peer}: WireGuard error {error}"),
        }
    }
}

/// One step derived from a boringtun [`TunnResult`], owning its bytes.
#[derive(Debug)]
pub enum Step {
    /// Send this datagram to the peer.
    Send(Vec<u8>),
    /// Write this decrypted IPv4 packet (from this source) to the adapter.
    Deliver(Vec<u8>, Ipv4Addr),
    /// A decrypted IPv6 packet: not routed in phase 1.
    DropIpv6,
    /// Nothing more to do.
    Done,
    Error(WireGuardError),
}

impl PartialEq for Step {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Step::Send(a), Step::Send(b)) => a == b,
            (Step::Deliver(a, x), Step::Deliver(b, y)) => a == b && x == y,
            (Step::DropIpv6, Step::DropIpv6) | (Step::Done, Step::Done) => true,
            // WireGuardError has no PartialEq; its variants carry no data.
            (Step::Error(a), Step::Error(b)) => {
                std::mem::discriminant(a) == std::mem::discriminant(b)
            }
            _ => false,
        }
    }
}

/// Turns a borrowed [`TunnResult`] into an owned [`Step`].
pub fn step_of(result: TunnResult<'_>) -> Step {
    match result {
        TunnResult::Done => Step::Done,
        TunnResult::Err(e) => Step::Error(e),
        TunnResult::WriteToNetwork(b) => Step::Send(b.to_vec()),
        TunnResult::WriteToTunnelV4(b, src) => Step::Deliver(b.to_vec(), src),
        TunnResult::WriteToTunnelV6(..) => Step::DropIpv6,
    }
}

/// Errors that happen in normal operation and are not worth a log line:
/// replays and duplicates, data before a session exists, and handshakes
/// that were already answered.
pub fn is_quiet_error(e: &WireGuardError) -> bool {
    matches!(
        e,
        WireGuardError::DuplicateCounter
            | WireGuardError::InvalidCounter
            | WireGuardError::NoCurrentSession
            | WireGuardError::WrongTai64nTimestamp
            | WireGuardError::UnexpectedPacket
            | WireGuardError::WrongIndex
    )
}

/// Status of one peer, for the periodic status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub address: Ipv4Addr,
    pub endpoint: SocketAddr,
    pub last_handshake: Option<Duration>,
    pub tx_bytes: usize,
    pub rx_bytes: usize,
}

impl PeerStatus {
    /// One human-readable line, e.g. for the console every few seconds.
    pub fn line(&self) -> String {
        let state = match self.last_handshake {
            Some(d) => format!("connected, last handshake {} s ago", d.as_secs()),
            None => "waiting for handshake".to_string(),
        };
        format!(
            "peer {} at {}: {state}, sent {} B, received {} B",
            self.address, self.endpoint, self.tx_bytes, self.rx_bytes
        )
    }
}

/// Packet counters the engine dropped on purpose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropCounts {
    /// From the adapter, no peer has that destination (or not IPv4).
    pub no_route: u64,
    /// From the network, not for any of our peers.
    pub unknown_datagram: u64,
    /// Decrypted, but wrong source/destination address or IPv6.
    pub not_allowed: u64,
}

struct Peer {
    address: Ipv4Addr,
    endpoint: SocketAddr,
    keepalive: bool,
    tunn: Tunn,
    connected: bool,
    expired: bool,
}

/// All tunnels of one device.
pub struct Engine {
    private: StaticSecret,
    public: PublicKey,
    table: PeerTable,
    peers: Vec<Peer>,
    buf: Vec<u8>,
    drops: DropCounts,
}

impl Engine {
    pub fn new(config: &TestConfig) -> Self {
        let private = config.private_key.to_secret();
        let public = PublicKey::from(&private);
        let peers = config
            .peers
            .iter()
            .enumerate()
            .map(|(i, p)| Peer {
                address: p.address,
                endpoint: p.endpoint,
                keepalive: p.persistent_keepalive.is_some(),
                tunn: Tunn::new(
                    config.private_key.to_secret(),
                    PublicKey::from(p.public_key),
                    None,
                    p.persistent_keepalive,
                    i as u32,
                    None,
                ),
                connected: false,
                expired: false,
            })
            .collect();
        Engine {
            private,
            public,
            table: PeerTable::new(
                config.address,
                config.peers.iter().map(|p| (p.address, p.public_key)),
            ),
            peers,
            buf: vec![0u8; BUF_LEN],
            drops: DropCounts::default(),
        }
    }

    /// Starts handshakes with every peer that has a keepalive, so the
    /// tunnel comes up without waiting for traffic.
    pub fn start(&mut self) -> Output {
        let mut out = Output::default();
        for i in 0..self.peers.len() {
            if self.peers[i].keepalive {
                let step = step_of(
                    self.peers[i]
                        .tunn
                        .format_handshake_initiation(&mut self.buf, false),
                );
                self.apply(i, None, step, &mut out);
            }
        }
        out
    }

    /// A packet read from the adapter.
    pub fn handle_tunnel_packet(&mut self, packet: &[u8]) -> Output {
        let mut out = Output::default();
        let i = match self.table.route_outbound(packet) {
            OutboundRoute::Peer(i) => i,
            OutboundRoute::DropNotIpv4 | OutboundRoute::DropNoPeer(_) => {
                self.drops.no_route += 1;
                return out;
            }
        };
        let step = step_of(self.peers[i].tunn.encapsulate(packet, &mut self.buf));
        self.apply(i, None, step, &mut out);
        self.note_connection(i, &mut out);
        out
    }

    /// A datagram received on the UDP socket from `src`.
    pub fn handle_datagram(&mut self, src: SocketAddr, datagram: &[u8]) -> Output {
        let mut out = Output::default();
        let i = match self.table.route_datagram(datagram) {
            DatagramRoute::Peer(i) => Some(i),
            DatagramRoute::HandshakeInit => self.initiator_of(datagram),
            DatagramRoute::Drop => None,
        };
        let Some(i) = i else {
            self.drops.unknown_datagram += 1;
            return out;
        };

        let step = step_of(
            self.peers[i]
                .tunn
                .decapsulate(Some(src.ip()), datagram, &mut self.buf),
        );
        if authenticates_sender(datagram, &step) {
            self.set_endpoint(i, src, &mut out);
        }
        let more = matches!(step, Step::Send(_));
        self.apply(i, Some(src), step, &mut out);
        // boringtun: after WriteToNetwork, call again with an empty
        // datagram until Done, to flush packets queued during a handshake.
        if more {
            loop {
                let step = step_of(self.peers[i].tunn.decapsulate(None, &[], &mut self.buf));
                if !matches!(step, Step::Send(_)) {
                    break;
                }
                self.apply(i, Some(src), step, &mut out);
            }
        }
        self.note_connection(i, &mut out);
        out
    }

    /// Runs the WireGuard timers (call every 100-250 ms): handshake retries,
    /// rekeys and keepalives.
    pub fn tick(&mut self) -> Output {
        let mut out = Output::default();
        for i in 0..self.peers.len() {
            let step = step_of(self.peers[i].tunn.update_timers(&mut self.buf));
            match step {
                Step::Error(WireGuardError::ConnectionExpired) => {
                    let peer = &mut self.peers[i];
                    if !peer.expired {
                        peer.expired = true;
                        out.events.push(Event::ConnectionExpired {
                            peer: peer.address,
                            retrying: peer.keepalive,
                        });
                    }
                    if peer.keepalive {
                        let step =
                            step_of(peer.tunn.format_handshake_initiation(&mut self.buf, false));
                        self.apply(i, None, step, &mut out);
                    }
                }
                step => {
                    self.peers[i].expired = false;
                    self.apply(i, None, step, &mut out);
                }
            }
            self.note_connection(i, &mut out);
        }
        out
    }

    pub fn own_public_key(&self) -> [u8; 32] {
        self.public.to_bytes()
    }

    pub fn status(&self) -> Vec<PeerStatus> {
        self.peers
            .iter()
            .map(|p| {
                let (last_handshake, tx_bytes, rx_bytes, _, _) = p.tunn.stats();
                PeerStatus {
                    address: p.address,
                    endpoint: p.endpoint,
                    last_handshake,
                    tx_bytes,
                    rx_bytes,
                }
            })
            .collect()
    }

    pub fn drops(&self) -> DropCounts {
        self.drops
    }

    /// Reads the sender's static key out of a handshake initiation.
    fn initiator_of(&self, datagram: &[u8]) -> Option<usize> {
        let Ok(Packet::HandshakeInit(init)) = Tunn::parse_incoming_packet(datagram) else {
            return None;
        };
        let half = parse_handshake_anon(&self.private, &self.public, &init).ok()?;
        self.table.peer_by_key(&half.peer_static_public)
    }

    fn apply(&mut self, i: usize, reply_to: Option<SocketAddr>, step: Step, out: &mut Output) {
        let peer = &self.peers[i];
        match step {
            Step::Done => {}
            Step::Send(bytes) => out
                .to_network
                .push((reply_to.unwrap_or(peer.endpoint), bytes)),
            Step::Deliver(bytes, _) => {
                if self.table.inbound_allowed(i, &bytes) {
                    out.to_tunnel.push(bytes);
                } else {
                    self.drops.not_allowed += 1;
                }
            }
            Step::DropIpv6 => self.drops.not_allowed += 1,
            Step::Error(e) => {
                if !is_quiet_error(&e) {
                    out.events.push(Event::PeerError {
                        peer: peer.address,
                        error: format!("{e:?}"),
                    });
                }
            }
        }
    }

    fn set_endpoint(&mut self, i: usize, src: SocketAddr, out: &mut Output) {
        let peer = &mut self.peers[i];
        if peer.endpoint != src {
            peer.endpoint = src;
            out.events.push(Event::EndpointChanged {
                peer: peer.address,
                endpoint: src,
            });
        }
    }

    fn note_connection(&mut self, i: usize, out: &mut Output) {
        let peer = &mut self.peers[i];
        let connected = peer.tunn.time_since_last_handshake().is_some();
        if connected && !peer.connected {
            out.events
                .push(Event::HandshakeComplete { peer: peer.address });
        }
        peer.connected = connected;
    }
}

/// True when processing `datagram` proved it came from the peer, so its
/// source address can become the peer's endpoint (roaming). Data and
/// handshake responses are authenticated when they do not fail; a
/// handshake initiation only when we answer it with a handshake response
/// (not with a cookie under load).
fn authenticates_sender(datagram: &[u8], step: &Step) -> bool {
    match (Tunn::parse_incoming_packet(datagram), step) {
        (_, Step::Error(_)) => false,
        (Ok(Packet::PacketData(_)), _) | (Ok(Packet::HandshakeResponse(_)), _) => true,
        (Ok(Packet::HandshakeInit(_)), Step::Send(reply)) => matches!(
            Tunn::parse_incoming_packet(reply),
            Ok(Packet::HandshakeResponse(_))
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::PrivateKey;
    use crate::routing::tests::ipv4_header;
    use crate::test_config::PeerConfig;
    use std::collections::VecDeque;

    const PC: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
    const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);

    fn pc_endpoint() -> SocketAddr {
        "192.168.1.10:41641".parse().unwrap()
    }

    fn laptop_endpoint() -> SocketAddr {
        "192.168.1.20:41641".parse().unwrap()
    }

    fn pair(keepalive: Option<u16>) -> (Engine, Engine) {
        let pc_key = PrivateKey::generate();
        let laptop_key = PrivateKey::generate();
        let pc = TestConfig {
            private_key: pc_key.clone(),
            address: PC,
            listen_port: 41641,
            peers: vec![PeerConfig {
                public_key: laptop_key.public_key(),
                address: LAPTOP,
                endpoint: laptop_endpoint(),
                persistent_keepalive: keepalive,
            }],
        };
        let laptop = TestConfig {
            private_key: laptop_key,
            address: LAPTOP,
            listen_port: 41641,
            peers: vec![PeerConfig {
                public_key: pc_key.public_key(),
                address: PC,
                endpoint: pc_endpoint(),
                persistent_keepalive: keepalive,
            }],
        };
        (Engine::new(&pc), Engine::new(&laptop))
    }

    /// An ICMP echo request like `ping` sends (20 + 8 + 56 = 84 bytes).
    fn ping(src: Ipv4Addr, dst: Ipv4Addr, seq: u8) -> Vec<u8> {
        let mut p = ipv4_header(src, dst, 84);
        p.extend_from_slice(&[8, 0, 0, 0, 0, 1, 0, seq]);
        p.extend((0..56u8).map(|b| b.wrapping_add(seq)));
        p
    }

    /// Delivers datagrams in order, back and forth, until both sides are
    /// quiet. `first` was produced by the side at `first_from`. Returns
    /// what the PC and the laptop wrote to their adapters.
    fn shuttle(
        pc: &mut Engine,
        laptop: &mut Engine,
        first_from: SocketAddr,
        first: Output,
    ) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let (mut pc_tun, mut laptop_tun) = (Vec::new(), Vec::new());
        let mut in_flight: VecDeque<(SocketAddr, SocketAddr, Vec<u8>)> = first
            .to_network
            .into_iter()
            .map(|(dst, b)| (first_from, dst, b))
            .collect();
        let mut rounds = 0;
        while let Some((src, dst, bytes)) = in_flight.pop_front() {
            rounds += 1;
            assert!(rounds < 100, "packets keep bouncing");
            let (engine, tun) = if dst == laptop_endpoint() {
                (&mut *laptop, &mut laptop_tun)
            } else {
                assert_eq!(dst, pc_endpoint());
                (&mut *pc, &mut pc_tun)
            };
            let out = engine.handle_datagram(src, &bytes);
            tun.extend(out.to_tunnel);
            in_flight.extend(out.to_network.into_iter().map(|(d, b)| (dst, d, b)));
        }
        (pc_tun, laptop_tun)
    }

    /// The bare boringtun state machine: handshake, then one ping-sized
    /// packet each way between two in-memory `Tunn`s.
    #[test]
    fn two_tunns_handshake_and_carry_a_ping() {
        let a_key = StaticSecret::random_from_rng(rand_core::OsRng);
        let b_key = StaticSecret::random_from_rng(rand_core::OsRng);
        let mut a = Tunn::new(a_key.clone(), PublicKey::from(&b_key), None, None, 1, None);
        let mut b = Tunn::new(b_key, PublicKey::from(&a_key), None, None, 2, None);
        let (mut buf_a, mut buf_b) = (vec![0u8; 2048], vec![0u8; 2048]);

        let Step::Send(init) = step_of(a.format_handshake_initiation(&mut buf_a, false)) else {
            panic!("no handshake initiation");
        };
        let Step::Send(resp) = step_of(b.decapsulate(None, &init, &mut buf_b)) else {
            panic!("no handshake response");
        };
        let Step::Send(keepalive) = step_of(a.decapsulate(None, &resp, &mut buf_a)) else {
            panic!("no keepalive after the response");
        };
        assert_eq!(
            step_of(b.decapsulate(None, &keepalive, &mut buf_b)),
            Step::Done
        );
        assert!(a.time_since_last_handshake().is_some());
        assert!(b.time_since_last_handshake().is_some());

        let request = ping(PC, LAPTOP, 1);
        let Step::Send(wire) = step_of(a.encapsulate(&request, &mut buf_a)) else {
            panic!("ping not encrypted");
        };
        assert_eq!(wire.len(), request.len() + 32);
        assert_ne!(&wire[16..16 + request.len()], &request[..]);
        assert_eq!(
            step_of(b.decapsulate(None, &wire, &mut buf_b)),
            Step::Deliver(request.clone(), PC)
        );

        let reply = ping(LAPTOP, PC, 2);
        let Step::Send(wire) = step_of(b.encapsulate(&reply, &mut buf_b)) else {
            panic!("reply not encrypted");
        };
        assert_eq!(
            step_of(a.decapsulate(None, &wire, &mut buf_a)),
            Step::Deliver(reply, LAPTOP)
        );

        // A replayed packet is rejected.
        assert!(matches!(
            step_of(a.decapsulate(None, &wire, &mut buf_a)),
            Step::Error(WireGuardError::DuplicateCounter)
        ));
    }

    #[test]
    fn step_of_covers_every_tunn_result() {
        let mut bytes = [1u8, 2, 3];
        assert_eq!(step_of(TunnResult::Done), Step::Done);
        assert_eq!(
            step_of(TunnResult::WriteToNetwork(&mut bytes)),
            Step::Send(vec![1, 2, 3])
        );
        assert_eq!(
            step_of(TunnResult::WriteToTunnelV4(&mut bytes, PC)),
            Step::Deliver(vec![1, 2, 3], PC)
        );
        assert_eq!(
            step_of(TunnResult::WriteToTunnelV6(
                &mut bytes,
                std::net::Ipv6Addr::LOCALHOST
            )),
            Step::DropIpv6
        );
        assert!(matches!(
            step_of(TunnResult::Err(WireGuardError::InvalidMac)),
            Step::Error(WireGuardError::InvalidMac)
        ));
        assert!(is_quiet_error(&WireGuardError::DuplicateCounter));
        assert!(!is_quiet_error(&WireGuardError::InvalidMac));
    }

    #[test]
    fn first_ping_triggers_handshake_then_arrives_and_is_answered() {
        let (mut pc, mut laptop) = pair(None);
        let request = ping(PC, LAPTOP, 1);

        let out = pc.handle_tunnel_packet(&request);
        assert!(out.to_tunnel.is_empty());
        assert_eq!(out.to_network.len(), 1, "one handshake initiation");
        assert_eq!(out.to_network[0].0, laptop_endpoint());

        let (pc_tun, laptop_tun) = shuttle(&mut pc, &mut laptop, pc_endpoint(), out);
        assert!(pc_tun.is_empty());
        assert_eq!(
            laptop_tun,
            vec![request],
            "queued ping delivered after handshake"
        );

        let reply = ping(LAPTOP, PC, 2);
        let out = laptop.handle_tunnel_packet(&reply);
        assert_eq!(out.to_network.len(), 1);
        assert_eq!(out.to_network[0].0, pc_endpoint());
        let out2 = pc.handle_datagram(laptop_endpoint(), &out.to_network[0].1);
        assert_eq!(out2.to_tunnel, vec![reply]);

        assert!(pc.status()[0].last_handshake.is_some());
        assert!(pc.status()[0].tx_bytes >= 84);
        assert!(laptop.status()[0].rx_bytes >= 84);
    }

    #[test]
    fn reports_handshake_once() {
        let (mut pc, mut laptop) = pair(Some(25));
        let out = pc.start();
        assert_eq!(out.to_network.len(), 1);
        let init = out.to_network[0].1.clone();
        let reply = laptop.handle_datagram(pc_endpoint(), &init);
        assert_eq!(reply.to_network.len(), 1, "handshake response");
        let done = pc.handle_datagram(laptop_endpoint(), &reply.to_network[0].1);
        assert_eq!(done.events, vec![Event::HandshakeComplete { peer: LAPTOP }]);
        assert_eq!(done.to_network.len(), 1, "keepalive confirming the session");
        // The responder uses the session once the first data (keepalive)
        // message arrives.
        let confirmed = laptop.handle_datagram(pc_endpoint(), &done.to_network[0].1);
        assert_eq!(
            confirmed.events,
            vec![Event::HandshakeComplete { peer: PC }]
        );
        assert!(pc.tick().events.is_empty());
        assert!(laptop.tick().events.is_empty());
    }

    #[test]
    fn start_only_handshakes_with_keepalive_peers_and_tick_does_not_spam() {
        let (mut pc, _) = pair(None);
        assert_eq!(pc.start(), Output::default());
        assert_eq!(pc.tick(), Output::default());

        let (mut pc, _) = pair(Some(25));
        let out = pc.start();
        assert_eq!(out.to_network.len(), 1);
        assert!(matches!(
            Tunn::parse_incoming_packet(&out.to_network[0].1),
            Ok(Packet::HandshakeInit(_))
        ));
        // A handshake is in flight: no second initiation right away.
        assert!(pc.tick().to_network.is_empty());
        assert!(pc.start().to_network.is_empty());
    }

    #[test]
    fn drops_packets_without_a_peer() {
        let (mut pc, _) = pair(None);
        let out = pc.handle_tunnel_packet(&ping(PC, Ipv4Addr::new(100, 64, 0, 9), 1));
        assert_eq!(out, Output::default());
        let out = pc.handle_tunnel_packet(&ping(PC, Ipv4Addr::new(224, 0, 0, 22), 1));
        assert_eq!(out, Output::default());
        let out = pc.handle_datagram(laptop_endpoint(), b"not wireguard");
        assert_eq!(out, Output::default());
        assert_eq!(pc.drops().no_route, 2);
        assert_eq!(pc.drops().unknown_datagram, 1);
    }

    #[test]
    fn ignores_handshakes_from_strangers() {
        let (mut pc, _) = pair(None);
        let (mut stranger, _) = pair(None);
        let out = stranger.handle_tunnel_packet(&ping(PC, LAPTOP, 1));
        let init = &out.to_network[0].1;
        assert_eq!(
            pc.handle_datagram(laptop_endpoint(), init),
            Output::default()
        );
        assert_eq!(pc.drops().unknown_datagram, 1);
    }

    #[test]
    fn drops_spoofed_sources_after_decryption() {
        let (mut pc, mut laptop) = pair(None);
        // Laptop sends a packet claiming to come from another device.
        let spoofed = ping(Ipv4Addr::new(100, 64, 0, 7), PC, 1);
        let out = laptop.handle_tunnel_packet(&spoofed);
        let (pc_tun, laptop_tun) = shuttle(&mut pc, &mut laptop, laptop_endpoint(), out);
        assert!(pc_tun.is_empty());
        assert!(laptop_tun.is_empty());
        assert_eq!(pc.drops().not_allowed, 1);

        // A packet with the laptop's real address still goes through.
        let honest = ping(LAPTOP, PC, 2);
        let out = laptop.handle_tunnel_packet(&honest);
        let (pc_tun, _) = shuttle(&mut pc, &mut laptop, laptop_endpoint(), out);
        assert_eq!(pc_tun, vec![honest]);
    }

    #[test]
    fn follows_a_peer_that_moved() {
        let (mut pc, mut laptop) = pair(None);
        let out = laptop.handle_tunnel_packet(&ping(LAPTOP, PC, 1));
        let moved: SocketAddr = "192.168.1.77:50000".parse().unwrap();
        let reply = pc.handle_datagram(moved, &out.to_network[0].1);
        assert!(reply.events.contains(&Event::EndpointChanged {
            peer: LAPTOP,
            endpoint: moved
        }));
        assert_eq!(
            reply.to_network[0].0, moved,
            "answer goes where it came from"
        );
        assert_eq!(pc.status()[0].endpoint, moved);
    }

    #[test]
    fn status_line_is_readable() {
        let s = PeerStatus {
            address: LAPTOP,
            endpoint: laptop_endpoint(),
            last_handshake: Some(Duration::from_secs(12)),
            tx_bytes: 840,
            rx_bytes: 420,
        };
        assert_eq!(
            s.line(),
            "peer 100.64.0.2 at 192.168.1.20:41641: connected, last handshake 12 s ago, \
             sent 840 B, received 420 B"
        );
        let s = PeerStatus {
            last_handshake: None,
            ..s
        };
        assert!(s.line().contains("waiting for handshake"));
    }

    #[test]
    fn events_read_well_in_the_log() {
        assert_eq!(
            Event::HandshakeComplete { peer: LAPTOP }.to_string(),
            "handshake with 100.64.0.2 complete: tunnel is up"
        );
        assert!(Event::ConnectionExpired {
            peer: LAPTOP,
            retrying: true
        }
        .to_string()
        .contains("firewall"));
        assert_eq!(
            Event::EndpointChanged {
                peer: LAPTOP,
                endpoint: laptop_endpoint()
            }
            .to_string(),
            "100.64.0.2 is now reached at 192.168.1.20:41641"
        );
    }
}
