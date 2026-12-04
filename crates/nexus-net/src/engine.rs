//! The WireGuard engine: one boringtun [`Tunn`] per peer plus the routing
//! table, with no sockets and no adapter. Callers feed it packets from the
//! adapter, datagrams from the UDP socket and timer ticks, and carry out
//! the returned [`Output`]. That keeps the whole data path unit-testable.
//!
//! Peers can be added, removed and given a new endpoint while it runs
//! ([`Engine::apply_changes`], fed by [`crate::peer_sync::diff`]); peers
//! that do not change keep their sessions.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use boringtun::noise::errors::WireGuardError;
use boringtun::noise::handshake::parse_handshake_anon;
use boringtun::noise::{Packet, Tunn, TunnResult};
use boringtun::x25519;
use nexus_core::identity::{PrivateKey, PublicKey};

use crate::peer_sync::PeerChange;
use crate::routing::{DatagramRoute, OutboundRoute, PeerTable};
use crate::test_config::{PeerConfig, TestConfig};

/// Scratch buffer size: the largest IP packet plus WireGuard overhead.
const BUF_LEN: usize = 65_536 + 64;
/// Peer indices are the upper 24 bits of a session index.
const MAX_PEER_INDEX: usize = (1 << 24) - 1;
/// A session older than this is no longer usable (WireGuard's
/// REJECT_AFTER_TIME); until then the peer counts as connected.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(180);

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

impl Output {
    /// Appends everything in `other`.
    pub fn extend(&mut self, other: Output) {
        self.to_network.extend(other.to_network);
        self.to_tunnel.extend(other.to_tunnel);
        self.events.extend(other.events);
    }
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

/// A peer as the config or the coordinator describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSpec {
    pub public_key: PublicKey,
    /// The peer's virtual IP; the only source address accepted from it.
    pub address: Ipv4Addr,
    /// Where to send to it, if known. Without one the engine waits until
    /// the peer reaches us first.
    pub endpoint: Option<SocketAddr>,
    /// Seconds between keepalives, `None` when off.
    pub persistent_keepalive: Option<u16>,
}

impl From<&PeerConfig> for PeerSpec {
    fn from(p: &PeerConfig) -> Self {
        PeerSpec {
            public_key: p.public_key,
            address: p.address,
            endpoint: Some(p.endpoint),
            persistent_keepalive: p.persistent_keepalive,
        }
    }
}

/// True when a new endpoint from the coordinator should replace the one in
/// use. A peer with a live session keeps the address its packets actually
/// come from (that path works, and behind NAT it is often a different port
/// than the one the peer reported); otherwise the coordinator's newer
/// address wins.
pub fn should_switch_endpoint(current: Option<SocketAddr>, session_live: bool) -> bool {
    current.is_none() || !session_live
}

/// Status of one peer, for the periodic status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub public_key: PublicKey,
    pub address: Ipv4Addr,
    pub endpoint: Option<SocketAddr>,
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
        let endpoint = self
            .endpoint
            .map_or("an unknown address".to_string(), |e| e.to_string());
        format!(
            "peer {} at {endpoint}: {state}, sent {} B, received {} B",
            self.address, self.tx_bytes, self.rx_bytes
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
    /// For a peer whose endpoint is not known yet.
    pub no_endpoint: u64,
}

struct Peer {
    public_key: PublicKey,
    address: Ipv4Addr,
    /// Where datagrams go now: announced, or learned from the peer's own
    /// authenticated packets (roaming).
    endpoint: Option<SocketAddr>,
    /// What the config or the coordinator last said, for diffs.
    announced: Option<SocketAddr>,
    keepalive: Option<u16>,
    tunn: Tunn,
    connected: bool,
    expired: bool,
}

impl Peer {
    fn session_live(&self) -> bool {
        self.tunn
            .time_since_last_handshake()
            .is_some_and(|d| d < SESSION_LIFETIME)
    }
}

/// All tunnels of one device.
pub struct Engine {
    private: x25519::StaticSecret,
    public: x25519::PublicKey,
    address: Ipv4Addr,
    table: PeerTable,
    peers: BTreeMap<usize, Peer>,
    next_index: usize,
    buf: Vec<u8>,
    drops: DropCounts,
}

impl Engine {
    /// An engine with the peers of a static test config.
    pub fn new(config: &TestConfig) -> Self {
        let mut engine = Engine::empty(&config.private_key, config.address);
        for peer in &config.peers {
            engine.insert_peer(PeerSpec::from(peer));
        }
        engine
    }

    /// An engine for this device's key and virtual IP, without peers yet.
    pub fn empty(private_key: &PrivateKey, address: Ipv4Addr) -> Self {
        let private = x25519::StaticSecret::from(private_key.to_bytes());
        let public = x25519::PublicKey::from(&private);
        Engine {
            private,
            public,
            address,
            table: PeerTable::new(address, []),
            peers: BTreeMap::new(),
            next_index: 0,
            buf: vec![0u8; BUF_LEN],
            drops: DropCounts::default(),
        }
    }

    /// This device's virtual IP.
    pub fn address(&self) -> Ipv4Addr {
        self.address
    }

    /// Starts handshakes with every peer that has a keepalive and an
    /// endpoint, so the tunnel comes up without waiting for traffic.
    pub fn start(&mut self) -> Output {
        let mut out = Output::default();
        let indices: Vec<usize> = self.peers.keys().copied().collect();
        for i in indices {
            self.initiate(i, &mut out);
        }
        out
    }

    /// Adds a peer (replacing one with the same key or address) and starts
    /// a handshake if it has a keepalive and an endpoint.
    pub fn add_peer(&mut self, spec: PeerSpec) -> Output {
        let mut out = Output::default();
        let i = self.insert_peer(spec);
        self.initiate(i, &mut out);
        out
    }

    /// Removes the peer with this key and its sessions; true if it existed.
    pub fn remove_peer(&mut self, key: &PublicKey) -> bool {
        match self.index_of(key) {
            Some(i) => {
                self.peers.remove(&i);
                self.table.remove(i);
                true
            }
            None => false,
        }
    }

    /// The coordinator says the peer with this key is now at `endpoint`.
    /// The session is kept; the endpoint in use changes only when
    /// [`should_switch_endpoint`] says so, and then a handshake is started
    /// if the peer has a keepalive.
    pub fn set_announced_endpoint(&mut self, key: &PublicKey, endpoint: SocketAddr) -> Output {
        let mut out = Output::default();
        let Some(i) = self.index_of(key) else {
            return out;
        };
        let peer = self.peers.get_mut(&i).expect("indexed peer exists");
        peer.announced = Some(endpoint);
        if peer.endpoint != Some(endpoint)
            && should_switch_endpoint(peer.endpoint, peer.session_live())
        {
            peer.endpoint = Some(endpoint);
            self.initiate(i, &mut out);
        }
        out
    }

    /// Carries out the changes from [`crate::peer_sync::diff`], in order.
    pub fn apply_changes(&mut self, changes: &[PeerChange]) -> Output {
        let mut out = Output::default();
        for change in changes {
            match change {
                PeerChange::Remove { public_key, .. } => {
                    self.remove_peer(public_key);
                }
                PeerChange::Add(spec) => out.extend(self.add_peer(spec.clone())),
                PeerChange::SetEndpoint {
                    public_key,
                    endpoint,
                } => out.extend(self.set_announced_endpoint(public_key, *endpoint)),
            }
        }
        out
    }

    /// The peers as last announced (by the config or the coordinator), in
    /// the order they were added: the "current" side of a diff.
    pub fn announced_peers(&self) -> Vec<PeerSpec> {
        self.peers
            .values()
            .map(|p| PeerSpec {
                public_key: p.public_key,
                address: p.address,
                endpoint: p.announced,
                persistent_keepalive: p.keepalive,
            })
            .collect()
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
        let peer = self.peers.get_mut(&i).expect("routed peer exists");
        let step = step_of(peer.tunn.encapsulate(packet, &mut self.buf));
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
        let Some(i) = i.filter(|i| self.peers.contains_key(i)) else {
            self.drops.unknown_datagram += 1;
            return out;
        };

        let peer = self.peers.get_mut(&i).expect("checked above");
        let step = step_of(
            peer.tunn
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
                let peer = self.peers.get_mut(&i).expect("checked above");
                let step = step_of(peer.tunn.decapsulate(None, &[], &mut self.buf));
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
        let indices: Vec<usize> = self.peers.keys().copied().collect();
        for i in indices {
            let peer = self.peers.get_mut(&i).expect("listed peer exists");
            let step = step_of(peer.tunn.update_timers(&mut self.buf));
            match step {
                Step::Error(WireGuardError::ConnectionExpired) => {
                    if !peer.expired {
                        peer.expired = true;
                        out.events.push(Event::ConnectionExpired {
                            peer: peer.address,
                            retrying: peer.keepalive.is_some(),
                        });
                    }
                    self.initiate(i, &mut out);
                }
                step => {
                    peer.expired = false;
                    self.apply(i, None, step, &mut out);
                }
            }
            self.note_connection(i, &mut out);
        }
        out
    }

    pub fn own_public_key(&self) -> PublicKey {
        PublicKey::from_bytes(self.public.to_bytes())
    }

    pub fn status(&self) -> Vec<PeerStatus> {
        self.peers
            .values()
            .map(|p| {
                let (last_handshake, tx_bytes, rx_bytes, _, _) = p.tunn.stats();
                PeerStatus {
                    public_key: p.public_key,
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

    fn index_of(&self, key: &PublicKey) -> Option<usize> {
        self.table.peer_by_key(&key.to_bytes())
    }

    /// Adds the peer under a fresh index, after removing any peer with the
    /// same key or address.
    fn insert_peer(&mut self, spec: PeerSpec) -> usize {
        self.remove_peer(&spec.public_key);
        if let Some(old) = self.table.peer_by_address(spec.address) {
            self.peers.remove(&old);
            self.table.remove(old);
        }
        let i = self.take_index();
        let tunn = Tunn::new(
            self.private.clone(),
            x25519::PublicKey::from(spec.public_key.to_bytes()),
            None,
            spec.persistent_keepalive,
            i as u32,
            None,
        );
        self.table
            .insert(i, spec.address, spec.public_key.to_bytes());
        self.peers.insert(
            i,
            Peer {
                public_key: spec.public_key,
                address: spec.address,
                endpoint: spec.endpoint,
                announced: spec.endpoint,
                keepalive: spec.persistent_keepalive,
                tunn,
                connected: false,
                expired: false,
            },
        );
        i
    }

    /// The next unused peer index. Indices are not reused while there are
    /// fresh ones, so late datagrams of a removed peer go nowhere.
    fn take_index(&mut self) -> usize {
        loop {
            let i = self.next_index;
            self.next_index = if i >= MAX_PEER_INDEX { 0 } else { i + 1 };
            if !self.peers.contains_key(&i) {
                return i;
            }
        }
    }

    /// Sends a handshake initiation to a peer with a keepalive and an
    /// endpoint (boringtun skips it while one is already in flight).
    fn initiate(&mut self, i: usize, out: &mut Output) {
        let Some(peer) = self.peers.get_mut(&i) else {
            return;
        };
        if peer.keepalive.is_none() || peer.endpoint.is_none() {
            return;
        }
        let step = step_of(peer.tunn.format_handshake_initiation(&mut self.buf, false));
        self.apply(i, None, step, out);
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
        let Some(peer) = self.peers.get(&i) else {
            return;
        };
        match step {
            Step::Done => {}
            Step::Send(bytes) => match reply_to.or(peer.endpoint) {
                Some(dst) => out.to_network.push((dst, bytes)),
                None => self.drops.no_endpoint += 1,
            },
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
        let Some(peer) = self.peers.get_mut(&i) else {
            return;
        };
        if peer.endpoint != Some(src) {
            peer.endpoint = Some(src);
            out.events.push(Event::EndpointChanged {
                peer: peer.address,
                endpoint: src,
            });
        }
    }

    fn note_connection(&mut self, i: usize, out: &mut Output) {
        let Some(peer) = self.peers.get_mut(&i) else {
            return;
        };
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
    use crate::peer_sync::diff;
    use crate::routing::tests::ipv4_header;
    use crate::test_config::PeerConfig;
    use std::collections::VecDeque;

    const PC: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
    const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const PHONE: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 3);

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

    /// Handshake and a ping both ways, so both sides have a session.
    fn connect(pc: &mut Engine, laptop: &mut Engine) {
        let request = ping(PC, LAPTOP, 1);
        let out = pc.handle_tunnel_packet(&request);
        let (_, laptop_tun) = shuttle(pc, laptop, pc_endpoint(), out);
        assert_eq!(laptop_tun, vec![request]);
        let reply = ping(LAPTOP, PC, 2);
        let out = laptop.handle_tunnel_packet(&reply);
        let (pc_tun, _) = shuttle(pc, laptop, laptop_endpoint(), out);
        assert_eq!(pc_tun, vec![reply]);
    }

    fn is_data(datagram: &[u8]) -> bool {
        matches!(
            Tunn::parse_incoming_packet(datagram),
            Ok(Packet::PacketData(_))
        )
    }

    fn is_handshake_init(datagram: &[u8]) -> bool {
        matches!(
            Tunn::parse_incoming_packet(datagram),
            Ok(Packet::HandshakeInit(_))
        )
    }

    /// The bare boringtun state machine: handshake, then one ping-sized
    /// packet each way between two in-memory `Tunn`s.
    #[test]
    fn two_tunns_handshake_and_carry_a_ping() {
        let a_key = x25519::StaticSecret::from(PrivateKey::generate().to_bytes());
        let b_key = x25519::StaticSecret::from(PrivateKey::generate().to_bytes());
        let mut a = Tunn::new(
            a_key.clone(),
            x25519::PublicKey::from(&b_key),
            None,
            None,
            1,
            None,
        );
        let mut b = Tunn::new(b_key, x25519::PublicKey::from(&a_key), None, None, 2, None);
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
        assert!(is_handshake_init(&out.to_network[0].1));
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
        assert_eq!(pc.status()[0].endpoint, Some(moved));
        // The announced endpoint (for diffs) is still the configured one.
        assert_eq!(pc.announced_peers()[0].endpoint, Some(laptop_endpoint()));
    }

    #[test]
    fn peers_added_at_runtime_connect() {
        let pc_key = PrivateKey::generate();
        let laptop_key = PrivateKey::generate();
        let mut pc = Engine::empty(&pc_key, PC);
        let mut laptop = Engine::empty(&laptop_key, LAPTOP);
        assert!(pc.status().is_empty());
        assert_eq!(pc.own_public_key(), pc_key.public_key());

        let out = pc.add_peer(PeerSpec {
            public_key: laptop_key.public_key(),
            address: LAPTOP,
            endpoint: Some(laptop_endpoint()),
            persistent_keepalive: Some(25),
        });
        assert_eq!(out.to_network.len(), 1, "keepalive peer: handshake at once");
        assert_eq!(out.to_network[0].0, laptop_endpoint());
        let out2 = laptop.add_peer(PeerSpec {
            public_key: pc_key.public_key(),
            address: PC,
            endpoint: Some(pc_endpoint()),
            persistent_keepalive: None,
        });
        assert!(out2.to_network.is_empty(), "no keepalive: wait for traffic");

        shuttle(&mut pc, &mut laptop, pc_endpoint(), out);
        assert!(pc.status()[0].last_handshake.is_some());
        connect(&mut pc, &mut laptop);
    }

    #[test]
    fn peer_without_endpoint_waits_until_it_calls_us() {
        let pc_key = PrivateKey::generate();
        let laptop_key = PrivateKey::generate();
        let mut pc = Engine::empty(&pc_key, PC);
        let mut laptop = Engine::empty(&laptop_key, LAPTOP);
        // The PC does not know where the laptop is (it is behind NAT).
        let out = pc.add_peer(PeerSpec {
            public_key: laptop_key.public_key(),
            address: LAPTOP,
            endpoint: None,
            persistent_keepalive: Some(25),
        });
        assert_eq!(out, Output::default());
        assert_eq!(pc.handle_tunnel_packet(&ping(PC, LAPTOP, 1)).to_network, []);
        assert_eq!(pc.drops().no_endpoint, 1);

        let out = laptop.add_peer(PeerSpec {
            public_key: pc_key.public_key(),
            address: PC,
            endpoint: Some(pc_endpoint()),
            persistent_keepalive: Some(25),
        });
        shuttle(&mut pc, &mut laptop, laptop_endpoint(), out);
        assert_eq!(pc.status()[0].endpoint, Some(laptop_endpoint()));
        assert!(pc.status()[0].last_handshake.is_some());
        assert_eq!(pc.announced_peers()[0].endpoint, None);
    }

    #[test]
    fn removing_a_peer_keeps_the_others_sessions() {
        let (mut pc, mut laptop) = pair(None);
        connect(&mut pc, &mut laptop);
        let phone_key = PrivateKey::generate();
        pc.add_peer(PeerSpec {
            public_key: phone_key.public_key(),
            address: PHONE,
            endpoint: Some("192.168.1.30:41641".parse().unwrap()),
            persistent_keepalive: None,
        });
        assert_eq!(pc.status().len(), 2);

        assert!(pc.remove_peer(&phone_key.public_key()));
        assert!(!pc.remove_peer(&phone_key.public_key()));
        assert_eq!(pc.status().len(), 1);
        assert_eq!(
            pc.handle_tunnel_packet(&ping(PC, PHONE, 1)),
            Output::default()
        );

        // The laptop's session survived: data goes out directly, no new
        // handshake.
        let out = pc.handle_tunnel_packet(&ping(PC, LAPTOP, 3));
        assert_eq!(out.to_network.len(), 1);
        assert!(is_data(&out.to_network[0].1));
        let (_, laptop_tun) = shuttle(&mut pc, &mut laptop, pc_endpoint(), out);
        assert_eq!(laptop_tun.len(), 1);

        // Removing the laptop stops its datagrams too.
        let laptop_key = pc.announced_peers()[0].public_key;
        let wire = laptop.handle_tunnel_packet(&ping(LAPTOP, PC, 4));
        assert!(pc.remove_peer(&laptop_key));
        let out = pc.handle_datagram(laptop_endpoint(), &wire.to_network[0].1);
        assert_eq!(out, Output::default());
        assert_eq!(pc.drops().unknown_datagram, 1);
    }

    #[test]
    fn announced_endpoint_does_not_break_a_live_session() {
        let (mut pc, mut laptop) = pair(Some(25));
        connect(&mut pc, &mut laptop);
        let laptop_key = pc.announced_peers()[0].public_key;
        let reported: SocketAddr = "203.0.113.9:41641".parse().unwrap();

        let out = pc.set_announced_endpoint(&laptop_key, reported);
        assert_eq!(out, Output::default());
        assert_eq!(pc.announced_peers()[0].endpoint, Some(reported));
        assert_eq!(
            pc.status()[0].endpoint,
            Some(laptop_endpoint()),
            "the working path stays"
        );

        // Without a session the coordinator's address is used at once.
        let (mut pc, _) = pair(Some(25));
        pc.start();
        let out = pc.set_announced_endpoint(&laptop_key_of(&pc), reported);
        assert_eq!(pc.status()[0].endpoint, Some(reported));
        // A handshake is already in flight from start(): no duplicate.
        assert!(out.to_network.is_empty());

        let (mut pc, _) = pair(Some(25));
        let out = pc.set_announced_endpoint(&laptop_key_of(&pc), reported);
        assert_eq!(out.to_network.len(), 1);
        assert_eq!(out.to_network[0].0, reported);
        assert!(is_handshake_init(&out.to_network[0].1));
    }

    fn laptop_key_of(pc: &Engine) -> PublicKey {
        pc.announced_peers()[0].public_key
    }

    #[test]
    fn endpoint_switch_rule() {
        let ep: SocketAddr = "203.0.113.9:41641".parse().unwrap();
        assert!(should_switch_endpoint(None, false));
        assert!(should_switch_endpoint(None, true));
        assert!(should_switch_endpoint(Some(ep), false));
        assert!(!should_switch_endpoint(Some(ep), true));
    }

    #[test]
    fn applying_a_diff_keeps_unchanged_peers_connected() {
        let (mut pc, mut laptop) = pair(None);
        connect(&mut pc, &mut laptop);
        let laptop_spec = pc.announced_peers()[0].clone();
        let phone = PeerSpec {
            public_key: PrivateKey::generate().public_key(),
            address: PHONE,
            endpoint: Some("192.168.1.30:41641".parse().unwrap()),
            persistent_keepalive: None,
        };

        // The coordinator now lists the laptop (unchanged) and a phone.
        let desired = vec![laptop_spec.clone(), phone.clone()];
        let changes = diff(&pc.announced_peers(), &desired);
        assert_eq!(changes, vec![PeerChange::Add(phone.clone())]);
        pc.apply_changes(&changes);
        assert_eq!(pc.announced_peers(), desired);

        let out = pc.handle_tunnel_packet(&ping(PC, LAPTOP, 5));
        assert!(is_data(&out.to_network[0].1), "laptop session kept");

        // Then the phone leaves and the laptop is gone too.
        let changes = diff(&pc.announced_peers(), &[]);
        assert_eq!(changes.len(), 2);
        pc.apply_changes(&changes);
        assert!(pc.status().is_empty());
    }

    #[test]
    fn same_address_with_a_new_key_replaces_the_peer() {
        let (mut pc, _) = pair(None);
        let new_key = PrivateKey::generate().public_key();
        pc.add_peer(PeerSpec {
            public_key: new_key,
            address: LAPTOP,
            endpoint: Some(laptop_endpoint()),
            persistent_keepalive: None,
        });
        let peers = pc.announced_peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].public_key, new_key);
    }

    #[test]
    fn status_line_is_readable() {
        let s = PeerStatus {
            public_key: PrivateKey::from_bytes([1; 32]).public_key(),
            address: LAPTOP,
            endpoint: Some(laptop_endpoint()),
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
            endpoint: None,
            ..s
        };
        assert!(s.line().contains("waiting for handshake"));
        assert!(s.line().contains("unknown address"));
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
