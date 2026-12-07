//! The WireGuard engine: one boringtun [`Tunn`] per peer plus the routing
//! table, with no sockets and no adapter. Callers feed it packets from the
//! adapter, datagrams from the UDP socket and timer ticks, and carry out
//! the returned [`Output`]. That keeps the whole data path unit-testable.
//!
//! Peers can be added, removed and given a new endpoint while it runs
//! ([`Engine::apply_changes`], fed by [`crate::peer_sync::diff`]); peers
//! that do not change keep their sessions.
//!
//! Each peer with a coordinator device id may also be reached through the
//! coordinator's relay: its [`PathState`] decides whether datagrams go
//! straight over UDP ([`Output::to_network`]) or to the relay
//! ([`Output::to_relay`]). Datagrams that come back through the relay go
//! to [`Engine::handle_relayed`]. Answers always go back the way the
//! packet came.
//!
//! Every packet from the adapter and every decrypted packet (direct or
//! relayed) also passes the guest port filter ([`crate::filter`],
//! [`Engine::set_policy`]); its drops are counted per peer
//! ([`Engine::filter_drops`]).

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use boringtun::noise::errors::WireGuardError;
use boringtun::noise::handshake::parse_handshake_anon;
use boringtun::noise::{Packet, Tunn, TunnResult};
use boringtun::x25519;
use nexus_core::device::DeviceId;
use nexus_core::identity::{PrivateKey, PublicKey};

use crate::filter::{Filter, Policy};
use crate::path::{PathAction, PathKind, PathState, PathTiming};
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
    /// Datagrams to send through the coordinator's relay, by device id.
    pub to_relay: Vec<(DeviceId, Vec<u8>)>,
    /// Decrypted IP packets to write to the adapter.
    pub to_tunnel: Vec<Vec<u8>>,
    /// Things worth a log line.
    pub events: Vec<Event>,
}

impl Output {
    /// Appends everything in `other`.
    pub fn extend(&mut self, other: Output) {
        self.to_network.extend(other.to_network);
        self.to_relay.extend(other.to_relay);
        self.to_tunnel.extend(other.to_tunnel);
        self.events.extend(other.events);
    }
}

/// Where a datagram goes (or came from).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Over UDP, to or from this address.
    Udp(SocketAddr),
    /// Through the relay, to or from this device.
    Relay(DeviceId),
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
    /// The peer's datagrams now go this way.
    PathChanged {
        peer: Ipv4Addr,
        path: PathKind,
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
            Event::PathChanged {
                peer,
                path: PathKind::Relay,
            } => write!(f, "{peer} is not reachable directly: using the relay"),
            Event::PathChanged {
                peer,
                path: PathKind::Direct,
            } => write!(f, "{peer} is reached directly again"),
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
    /// The coordinator's id for the peer. With one, the peer may be
    /// reached through the relay when the direct path fails; without one
    /// (static test config) it is always direct.
    pub device_id: Option<DeviceId>,
}

impl From<&PeerConfig> for PeerSpec {
    fn from(p: &PeerConfig) -> Self {
        PeerSpec {
            public_key: p.public_key,
            address: p.address,
            endpoint: Some(p.endpoint),
            persistent_keepalive: p.persistent_keepalive,
            device_id: None,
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
    /// Direct or through the relay.
    pub path: PathKind,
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
        let path = match self.path {
            PathKind::Direct => "direct",
            PathKind::Relay => "relay",
        };
        format!(
            "peer {} at {endpoint} ({path}): {state}, sent {} B, received {} B",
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
    /// Stopped by the guest port filter (both directions, all peers;
    /// per peer in [`Engine::filter_drops`]).
    pub filtered: u64,
}

/// Packets the guest port filter ([`crate::filter`]) dropped for one peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterDrops {
    pub public_key: PublicKey,
    pub address: Ipv4Addr,
    /// Decrypted from the peer, not written to the adapter.
    pub inbound: u64,
    /// From the adapter, not sent to the peer.
    pub outbound: u64,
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
    device_id: Option<DeviceId>,
    path: PathState,
    tunn: Tunn,
    connected: bool,
    expired: bool,
    /// Packets the guest port filter dropped: (inbound, outbound).
    filtered: (u64, u64),
}

impl Peer {
    fn session_live(&self) -> bool {
        self.tunn
            .time_since_last_handshake()
            .is_some_and(|d| d < SESSION_LIFETIME)
    }

    /// Where datagrams for this peer go now, if anywhere.
    fn route(&self) -> Option<Via> {
        match (self.path.kind(), self.device_id) {
            (PathKind::Relay, Some(id)) => Some(Via::Relay(id)),
            _ => self.endpoint.map(Via::Udp),
        }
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
    timing: PathTiming,
    /// The guest port filter; open (no filter) until a policy is set.
    filter: Filter,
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
            timing: PathTiming::default(),
            filter: Filter::new(address, Policy::open()),
        }
    }

    /// Changes the path timing (tests use short times).
    pub fn set_path_timing(&mut self, timing: PathTiming) {
        self.timing = timing;
    }

    /// New guest port filter rules ([`crate::filter`]); they apply from
    /// the next packet. A new engine has [`Policy::open`] (static test
    /// config: every peer counts as an owner).
    pub fn set_policy(&mut self, policy: Policy) {
        self.filter.set_policy(policy);
    }

    /// The guest port filter rules in force.
    pub fn policy(&self) -> &Policy {
        self.filter.policy()
    }

    /// Packets the guest port filter dropped, per peer, in the order the
    /// peers were added.
    pub fn filter_drops(&self) -> Vec<FilterDrops> {
        self.peers
            .values()
            .map(|p| FilterDrops {
                public_key: p.public_key,
                address: p.address,
                inbound: p.filtered.0,
                outbound: p.filtered.1,
            })
            .collect()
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
    /// a handshake if it has a keepalive and a path (an endpoint, or the
    /// relay when it has no endpoint).
    pub fn add_peer(&mut self, spec: PeerSpec) -> Output {
        let mut out = Output::default();
        let i = self.insert_peer(spec);
        if let Some(peer) = self.peers.get(&i) {
            if peer.path.kind() == PathKind::Relay {
                out.events.push(Event::PathChanged {
                    peer: peer.address,
                    path: PathKind::Relay,
                });
            }
        }
        self.initiate(i, &mut out);
        out
    }

    /// Removes the peer with this key and its sessions; true if it existed.
    pub fn remove_peer(&mut self, key: &PublicKey) -> bool {
        match self.index_of(key) {
            Some(i) => {
                if let Some(peer) = self.peers.remove(&i) {
                    self.filter.forget_peer(peer.address);
                }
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
            peer.path.endpoint_changed(Instant::now());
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
                device_id: p.device_id,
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
        if !self.filter.outbound(peer.address, packet, Instant::now()) {
            peer.filtered.1 += 1;
            self.drops.filtered += 1;
            return out;
        }
        let step = step_of(peer.tunn.encapsulate(packet, &mut self.buf));
        self.apply(i, None, step, &mut out);
        self.note_connection(i, &mut out);
        out
    }

    /// A datagram received on the UDP socket from `src`.
    pub fn handle_datagram(&mut self, src: SocketAddr, datagram: &[u8]) -> Output {
        let i = self.peer_of_datagram(datagram);
        self.receive(i, Via::Udp(src), datagram)
    }

    /// A datagram that device `from` sent through the relay. Only accepted
    /// when it belongs to the peer with that device id.
    pub fn handle_relayed(&mut self, from: DeviceId, datagram: &[u8]) -> Output {
        let i = self
            .peer_of_datagram(datagram)
            .filter(|i| self.peers.get(i).is_some_and(|p| p.device_id == Some(from)));
        self.receive(i, Via::Relay(from), datagram)
    }

    /// The peer a received datagram belongs to.
    fn peer_of_datagram(&self, datagram: &[u8]) -> Option<usize> {
        let i = match self.table.route_datagram(datagram) {
            DatagramRoute::Peer(i) => Some(i),
            DatagramRoute::HandshakeInit => self.initiator_of(datagram),
            DatagramRoute::Drop => None,
        };
        i.filter(|i| self.peers.contains_key(i))
    }

    /// Decrypts a datagram of peer `i` that came `via` UDP or the relay,
    /// learns from it (endpoint, path) and answers the same way.
    fn receive(&mut self, i: Option<usize>, via: Via, datagram: &[u8]) -> Output {
        let mut out = Output::default();
        let Some(i) = i else {
            self.drops.unknown_datagram += 1;
            return out;
        };
        let now = Instant::now();
        let src_ip = match via {
            Via::Udp(src) => Some(src.ip()),
            Via::Relay(_) => None,
        };
        let peer = self.peers.get_mut(&i).expect("checked by the caller");
        let step = step_of(peer.tunn.decapsulate(src_ip, datagram, &mut self.buf));
        let authenticated = authenticates_sender(datagram, &step);
        let path_changed = match via {
            Via::Udp(_) if proves_direct_path(datagram, &step) => peer.path.direct_proof(now),
            Via::Relay(_) if authenticated => peer.path.relayed(now, &self.timing),
            _ => false,
        };
        if path_changed {
            out.events.push(Event::PathChanged {
                peer: peer.address,
                path: peer.path.kind(),
            });
        }
        if let (Via::Udp(src), true) = (via, authenticated) {
            self.set_endpoint(i, src, &mut out);
        }
        let more = matches!(step, Step::Send(_));
        self.apply(i, Some(via), step, &mut out);
        // boringtun: after WriteToNetwork, call again with an empty
        // datagram until Done, to flush packets queued during a handshake.
        if more {
            loop {
                let peer = self.peers.get_mut(&i).expect("checked above");
                let step = step_of(peer.tunn.decapsulate(None, &[], &mut self.buf));
                if !matches!(step, Step::Send(_)) {
                    break;
                }
                self.apply(i, Some(via), step, &mut out);
            }
        }
        self.note_connection(i, &mut out);
        out
    }

    /// Moves peers between the direct path and the relay ([`PathState`])
    /// as of `now`: a peer that just moved to the relay starts a handshake
    /// through it; a peer on the relay gets a direct handshake (probe)
    /// now and then. Called by [`Engine::tick`].
    pub fn check_paths(&mut self, now: Instant) -> Output {
        let mut out = Output::default();
        let timing = self.timing;
        let indices: Vec<usize> = self.peers.keys().copied().collect();
        for i in indices {
            let peer = self.peers.get_mut(&i).expect("listed peer exists");
            let has_endpoint = peer.endpoint.is_some();
            let via = match peer.path.poll(now, has_endpoint, &timing) {
                PathAction::Nothing => continue,
                PathAction::SwitchedToRelay => {
                    out.events.push(Event::PathChanged {
                        peer: peer.address,
                        path: PathKind::Relay,
                    });
                    if peer.keepalive.is_none() {
                        continue;
                    }
                    None
                }
                PathAction::Probe => match peer.endpoint {
                    Some(endpoint) => Some(Via::Udp(endpoint)),
                    None => continue,
                },
            };
            // A fresh initiation, even if one is in flight on the old path.
            let step = step_of(peer.tunn.format_handshake_initiation(&mut self.buf, true));
            self.apply(i, via, step, &mut out);
        }
        out
    }

    /// Runs the WireGuard timers (call every 100-250 ms): handshake retries,
    /// rekeys and keepalives, and the path checks.
    pub fn tick(&mut self) -> Output {
        let mut out = self.check_paths(Instant::now());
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
                    path: p.path.kind(),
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
            self.filter.forget_peer(spec.address);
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
        let path = PathState::new(
            Instant::now(),
            spec.device_id.is_some(),
            spec.endpoint.is_some(),
            &self.timing,
        );
        self.peers.insert(
            i,
            Peer {
                public_key: spec.public_key,
                address: spec.address,
                endpoint: spec.endpoint,
                announced: spec.endpoint,
                keepalive: spec.persistent_keepalive,
                device_id: spec.device_id,
                path,
                tunn,
                connected: false,
                expired: false,
                filtered: (0, 0),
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

    /// Sends a handshake initiation to a peer with a keepalive and a path
    /// (boringtun skips it while one is already in flight).
    fn initiate(&mut self, i: usize, out: &mut Output) {
        let Some(peer) = self.peers.get_mut(&i) else {
            return;
        };
        if peer.keepalive.is_none() || peer.route().is_none() {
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

    /// Carries out one step for peer `i`; datagrams go `via` the given way
    /// (an answer goes back the way its packet came), else the peer's
    /// current route.
    fn apply(&mut self, i: usize, via: Option<Via>, step: Step, out: &mut Output) {
        let Some(peer) = self.peers.get(&i) else {
            return;
        };
        match step {
            Step::Done => {}
            Step::Send(bytes) => match via.or_else(|| peer.route()) {
                Some(Via::Udp(dst)) => out.to_network.push((dst, bytes)),
                Some(Via::Relay(id)) => out.to_relay.push((id, bytes)),
                None => self.drops.no_endpoint += 1,
            },
            Step::Deliver(bytes, _) => {
                let address = peer.address;
                if !self.table.inbound_allowed(i, &bytes) {
                    self.drops.not_allowed += 1;
                } else if self.filter.inbound(address, &bytes, Instant::now()) {
                    out.to_tunnel.push(bytes);
                } else {
                    self.drops.filtered += 1;
                    if let Some(peer) = self.peers.get_mut(&i) {
                        peer.filtered.0 += 1;
                    }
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

/// True when `datagram`, received straight over UDP, proves the direct
/// path works both ways: an authenticated handshake response (the answer
/// to our own initiation) or data (the peer sends to us directly, so it
/// hears us too). A handshake initiation alone proves only one way.
fn proves_direct_path(datagram: &[u8], step: &Step) -> bool {
    !matches!(step, Step::Error(_))
        && matches!(
            Tunn::parse_incoming_packet(datagram),
            Ok(Packet::PacketData(_)) | Ok(Packet::HandshakeResponse(_))
        )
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
            device_id: None,
        });
        assert_eq!(out.to_network.len(), 1, "keepalive peer: handshake at once");
        assert_eq!(out.to_network[0].0, laptop_endpoint());
        let out2 = laptop.add_peer(PeerSpec {
            public_key: pc_key.public_key(),
            address: PC,
            endpoint: Some(pc_endpoint()),
            persistent_keepalive: None,
            device_id: None,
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
            device_id: None,
        });
        assert_eq!(out, Output::default());
        assert_eq!(pc.handle_tunnel_packet(&ping(PC, LAPTOP, 1)).to_network, []);
        assert_eq!(pc.drops().no_endpoint, 1);

        let out = laptop.add_peer(PeerSpec {
            public_key: pc_key.public_key(),
            address: PC,
            endpoint: Some(pc_endpoint()),
            persistent_keepalive: Some(25),
            device_id: None,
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
            device_id: None,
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
            device_id: None,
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
            device_id: None,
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
            path: PathKind::Direct,
        };
        assert_eq!(
            s.line(),
            "peer 100.64.0.2 at 192.168.1.20:41641 (direct): connected, last handshake 12 s ago, \
             sent 840 B, received 420 B"
        );
        let s = PeerStatus {
            last_handshake: None,
            endpoint: None,
            path: PathKind::Relay,
            ..s
        };
        assert!(s.line().contains("waiting for handshake"));
        assert!(s.line().contains("unknown address (relay)"));
        assert_eq!(
            Event::PathChanged {
                peer: LAPTOP,
                path: PathKind::Relay
            }
            .to_string(),
            "100.64.0.2 is not reachable directly: using the relay"
        );
    }

    // ------------------------------------------------------------ relay path

    const PC_ID: DeviceId = DeviceId(1);
    const LAPTOP_ID: DeviceId = DeviceId(2);

    /// Two coordinator peers (device ids, keepalive) whose endpoints are
    /// the usual ones; `udp_works` says whether UDP between them arrives.
    fn relay_pair() -> (Engine, Engine) {
        let pc_key = PrivateKey::generate();
        let laptop_key = PrivateKey::generate();
        let mut pc = Engine::empty(&pc_key, PC);
        let mut laptop = Engine::empty(&laptop_key, LAPTOP);
        pc.add_peer(PeerSpec {
            public_key: laptop_key.public_key(),
            address: LAPTOP,
            endpoint: Some(laptop_endpoint()),
            persistent_keepalive: Some(25),
            device_id: Some(LAPTOP_ID),
        });
        laptop.add_peer(PeerSpec {
            public_key: pc_key.public_key(),
            address: PC,
            endpoint: Some(pc_endpoint()),
            persistent_keepalive: Some(25),
            device_id: Some(PC_ID),
        });
        (pc, laptop)
    }

    /// Who sent a datagram in flight, and how.
    #[derive(Clone, Copy, PartialEq)]
    enum Side {
        Pc,
        Laptop,
    }

    /// Delivers datagrams both ways (UDP only when `udp_works`) until both
    /// sides are quiet; returns what each wrote to its adapter and every
    /// event.
    fn deliver_all(
        pc: &mut Engine,
        laptop: &mut Engine,
        from: Side,
        first: Output,
        udp_works: bool,
    ) -> (Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<Event>) {
        type Queue = VecDeque<(Side, Via, Vec<u8>)>;
        fn push(queue: &mut Queue, from: Side, out: Output) {
            for (dst, b) in out.to_network {
                queue.push_back((from, Via::Udp(dst), b));
            }
            for (id, b) in out.to_relay {
                queue.push_back((from, Via::Relay(id), b));
            }
        }
        let (mut pc_tun, mut laptop_tun) = (Vec::new(), Vec::new());
        let mut events = first.events.clone();
        let mut queue = Queue::new();
        push(&mut queue, from, first);
        let mut rounds = 0;
        while let Some((from, via, bytes)) = queue.pop_front() {
            rounds += 1;
            assert!(rounds < 200, "packets keep bouncing");
            let (to, engine, tun) = if from == Side::Pc {
                (Side::Laptop, &mut *laptop, &mut laptop_tun)
            } else {
                (Side::Pc, &mut *pc, &mut pc_tun)
            };
            let out = match via {
                Via::Udp(_) if !udp_works => continue,
                Via::Udp(dst) => {
                    let (src, expected) = if from == Side::Pc {
                        (pc_endpoint(), laptop_endpoint())
                    } else {
                        (laptop_endpoint(), pc_endpoint())
                    };
                    assert_eq!(dst, expected);
                    engine.handle_datagram(src, &bytes)
                }
                Via::Relay(id) => {
                    assert_eq!(id, if from == Side::Pc { LAPTOP_ID } else { PC_ID });
                    let sender = if from == Side::Pc { PC_ID } else { LAPTOP_ID };
                    engine.handle_relayed(sender, &bytes)
                }
            };
            tun.extend(out.to_tunnel.iter().cloned());
            events.extend(out.events.iter().cloned());
            push(&mut queue, to, out);
        }
        (pc_tun, laptop_tun, events)
    }

    fn path_of(engine: &Engine) -> PathKind {
        engine.status()[0].path
    }

    #[test]
    fn unreachable_peers_move_to_the_relay_and_talk_through_it() {
        let (mut pc, mut laptop) = relay_pair();
        let t0 = Instant::now();
        assert_eq!(path_of(&pc), PathKind::Direct);
        // Direct attempts go nowhere for 12 s.
        assert_eq!(
            pc.check_paths(t0 + Duration::from_secs(5)),
            Output::default()
        );

        let out = pc.check_paths(t0 + Duration::from_secs(13));
        assert_eq!(
            out.events,
            [Event::PathChanged {
                peer: LAPTOP,
                path: PathKind::Relay
            }]
        );
        assert!(out.to_network.is_empty());
        assert_eq!(out.to_relay.len(), 1, "handshake through the relay");
        assert_eq!(out.to_relay[0].0, LAPTOP_ID);
        assert_eq!(path_of(&pc), PathKind::Relay);

        // The laptop answers through the relay and follows the PC there.
        let (_, _, events) = deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        assert!(events.contains(&Event::PathChanged {
            peer: PC,
            path: PathKind::Relay
        }));
        assert!(events.contains(&Event::HandshakeComplete { peer: LAPTOP }));
        assert_eq!(path_of(&laptop), PathKind::Relay);

        // A ping each way, through the relay only.
        let request = ping(PC, LAPTOP, 1);
        let out = pc.handle_tunnel_packet(&request);
        assert!(out.to_network.is_empty() && out.to_relay.len() == 1);
        let (_, laptop_tun, _) = deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        assert_eq!(laptop_tun, [request]);
        let reply = ping(LAPTOP, PC, 2);
        let out = laptop.handle_tunnel_packet(&reply);
        let (pc_tun, _, _) = deliver_all(&mut pc, &mut laptop, Side::Laptop, out, false);
        assert_eq!(pc_tun, [reply]);
        // Relayed packets never change the UDP endpoint.
        assert_eq!(pc.status()[0].endpoint, Some(laptop_endpoint()));
    }

    #[test]
    fn the_direct_path_is_probed_and_wins_back() {
        let (mut pc, mut laptop) = relay_pair();
        let t0 = Instant::now();
        let out = pc.check_paths(t0 + Duration::from_secs(13));
        deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        assert_eq!(path_of(&laptop), PathKind::Relay);

        // 60 s later the PC tries a direct handshake, and now UDP works.
        let later = t0 + Duration::from_secs(13 + 60);
        let out = pc.check_paths(later);
        assert!(out.to_relay.is_empty());
        assert_eq!(out.to_network.len(), 1);
        assert!(is_handshake_init(&out.to_network[0].1));
        let (_, _, events) = deliver_all(&mut pc, &mut laptop, Side::Pc, out, true);
        assert!(events.contains(&Event::PathChanged {
            peer: LAPTOP,
            path: PathKind::Direct
        }));
        assert!(events.contains(&Event::PathChanged {
            peer: PC,
            path: PathKind::Direct
        }));
        assert_eq!(path_of(&pc), PathKind::Direct);
        assert_eq!(path_of(&laptop), PathKind::Direct);
        let out = pc.handle_tunnel_packet(&ping(PC, LAPTOP, 3));
        assert_eq!(out.to_network.len(), 1);
        assert!(out.to_relay.is_empty());
    }

    #[test]
    fn a_failed_probe_keeps_the_relay() {
        let (mut pc, mut laptop) = relay_pair();
        let t0 = Instant::now();
        let out = pc.check_paths(t0 + Duration::from_secs(13));
        deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        let out = pc.check_paths(t0 + Duration::from_secs(73));
        deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        assert_eq!(path_of(&pc), PathKind::Relay);
        // Data still flows through the relay.
        let request = ping(PC, LAPTOP, 4);
        let out = pc.handle_tunnel_packet(&request);
        let (_, laptop_tun, _) = deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
        assert_eq!(laptop_tun, [request]);
    }

    #[test]
    fn a_peer_without_endpoint_starts_on_the_relay() {
        let laptop_key = PrivateKey::generate();
        let mut pc = Engine::empty(&PrivateKey::generate(), PC);
        let out = pc.add_peer(PeerSpec {
            public_key: laptop_key.public_key(),
            address: LAPTOP,
            endpoint: None,
            persistent_keepalive: Some(25),
            device_id: Some(LAPTOP_ID),
        });
        assert_eq!(
            out.events,
            [Event::PathChanged {
                peer: LAPTOP,
                path: PathKind::Relay
            }]
        );
        assert_eq!(out.to_relay.len(), 1);
        assert!(is_handshake_init(&out.to_relay[0].1));
        assert_eq!(pc.status()[0].path, PathKind::Relay);
    }

    #[test]
    fn relayed_datagrams_must_come_from_the_peers_device() {
        let (mut pc, mut laptop) = relay_pair();
        let t0 = Instant::now();
        let out = laptop.check_paths(t0 + Duration::from_secs(13));
        let init = out.to_relay[0].1.clone();
        // Claimed by another device: dropped.
        assert_eq!(pc.handle_relayed(DeviceId(7), &init), Output::default());
        assert_eq!(pc.drops().unknown_datagram, 1);
        // From the right device: answered through the relay.
        let answer = pc.handle_relayed(LAPTOP_ID, &init);
        assert_eq!(answer.to_relay.len(), 1);
        assert_eq!(answer.to_relay[0].0, LAPTOP_ID);
        assert!(answer.to_network.is_empty());
    }

    #[test]
    fn static_peers_never_use_the_relay() {
        let (mut pc, _) = pair(Some(25));
        pc.start();
        let out = pc.check_paths(Instant::now() + Duration::from_secs(3600));
        assert_eq!(out, Output::default());
        assert_eq!(path_of(&pc), PathKind::Direct);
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

    // ------------------------------------------------------ guest port filter

    /// The rules when the laptop is a guest with `ports` on the PC: the
    /// PC's and the guest's own.
    fn guest_policies(ports: &[u16]) -> (Policy, Policy) {
        use nexus_core::device::Role;
        use nexus_core::proto;
        let guest_role = Role::guest([(PC_ID, ports.to_vec())]);
        let record = |device_id, virtual_ip, role| proto::DeviceRecord {
            device_id,
            name: String::new(),
            public_key: PublicKey::from_bytes([7; 32]),
            virtual_ip,
            role,
            endpoint: None,
            endpoint_updated: None,
        };
        let pc = Policy::from_peers(
            PC_ID,
            &Role::Owner,
            &[proto::Peer {
                device: record(LAPTOP_ID, LAPTOP, guest_role.clone()),
                reach: proto::Reach::All,
            }],
        );
        let guest = Policy::from_peers(
            LAPTOP_ID,
            &guest_role,
            &[proto::Peer {
                device: record(PC_ID, PC, Role::Owner),
                reach: proto::Reach::Ports {
                    ports: ports.iter().copied().collect(),
                },
            }],
        );
        (pc, guest)
    }

    /// A coordinator pair with a session, direct or through the relay.
    fn connected_pair(relay: bool) -> (Engine, Engine) {
        let (mut pc, mut laptop) = relay_pair();
        if relay {
            let out = pc.check_paths(Instant::now() + Duration::from_secs(13));
            deliver_all(&mut pc, &mut laptop, Side::Pc, out, false);
            assert_eq!(path_of(&laptop), PathKind::Relay);
        } else {
            // The first initiation went nowhere; a ping sent after it is
            // queued, so make a fresh one over UDP.
            let peer = pc.peers.values_mut().next().unwrap();
            let step = step_of(peer.tunn.format_handshake_initiation(&mut pc.buf, true));
            let Step::Send(init) = step else {
                panic!("no handshake initiation");
            };
            let out = Output {
                to_network: vec![(laptop_endpoint(), init)],
                ..Output::default()
            };
            deliver_all(&mut pc, &mut laptop, Side::Pc, out, true);
            assert_eq!(path_of(&laptop), PathKind::Direct);
        }
        assert!(pc.status()[0].last_handshake.is_some());
        (pc, laptop)
    }

    /// Hands `packet` to the adapter side of `from` and carries it over;
    /// returns what the PC and the laptop wrote to their adapters.
    fn carry(
        pc: &mut Engine,
        laptop: &mut Engine,
        from: Side,
        packet: &[u8],
        relay: bool,
    ) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let out = match from {
            Side::Pc => pc.handle_tunnel_packet(packet),
            Side::Laptop => laptop.handle_tunnel_packet(packet),
        };
        let (pc_tun, laptop_tun, _) = deliver_all(pc, laptop, from, out, !relay);
        (pc_tun, laptop_tun)
    }

    #[test]
    fn the_port_filter_guards_direct_and_relayed_packets() {
        use crate::filter::tests::{icmp, syn, syn_ack};
        for relay in [false, true] {
            // The laptop plays a guest with Minecraft on the PC that skips
            // its own filter, so the PC has to stop it.
            let (mut pc, mut guest) = connected_pair(relay);
            pc.set_policy(guest_policies(&[25565]).0);

            let minecraft = syn(LAPTOP, 40000, PC, 25565);
            let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &minecraft, relay);
            assert_eq!(pc_tun, vec![minecraft.clone()], "relay: {relay}");
            for port in [445, 3389] {
                let p = syn(LAPTOP, 40000, PC, port);
                let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &p, relay);
                assert!(pc_tun.is_empty(), "port {port}, relay: {relay}");
            }
            let guest_ping = ping(LAPTOP, PC, 9);
            let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &guest_ping, relay);
            assert!(pc_tun.is_empty());
            assert_eq!(pc.filter_drops()[0].inbound, 3);
            assert_eq!(pc.filter_drops()[0].address, LAPTOP);
            assert_eq!(pc.drops().filtered, 3);

            // The PC calls the guest and pings it; the answers come back.
            let call = syn(PC, 50000, LAPTOP, 8080);
            let (_, guest_tun) = carry(&mut pc, &mut guest, Side::Pc, &call, relay);
            assert_eq!(guest_tun, vec![call]);
            let answer = syn_ack(LAPTOP, 8080, PC, 50000);
            let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &answer, relay);
            assert_eq!(pc_tun, vec![answer]);
            let (_, guest_tun) = carry(&mut pc, &mut guest, Side::Pc, &ping(PC, LAPTOP, 1), relay);
            assert_eq!(guest_tun.len(), 1);
            let echo_reply = icmp(LAPTOP, PC, 0, 1);
            let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &echo_reply, relay);
            assert_eq!(pc_tun, vec![echo_reply]);

            // Access taken away: Minecraft is dropped too.
            pc.set_policy(guest_policies(&[]).0);
            let (pc_tun, _) = carry(&mut pc, &mut guest, Side::Laptop, &minecraft, relay);
            assert!(pc_tun.is_empty());
            assert_eq!(pc.filter_drops()[0].inbound, 4);

            // The guest's own filter stops 445 before encrypting it.
            guest.set_policy(guest_policies(&[25565]).1);
            let out = guest.handle_tunnel_packet(&syn(LAPTOP, 40000, PC, 445));
            assert_eq!(out, Output::default());
            assert_eq!(guest.filter_drops()[0].outbound, 1);
            assert_eq!(guest.filter_drops()[0].inbound, 0);
            let out = guest.handle_tunnel_packet(&minecraft);
            assert!(!out.to_network.is_empty() || !out.to_relay.is_empty());
        }
    }

    #[test]
    fn owners_and_static_peers_are_not_filtered() {
        // Static config: open.
        let (mut pc, mut laptop) = pair(None);
        connect(&mut pc, &mut laptop);
        assert_eq!(pc.policy(), &Policy::open());
        // A closed policy (before the first sync) lets only answers in.
        let (mut pc, mut laptop) = connected_pair(false);
        pc.set_policy(Policy::closed());
        let (pc_tun, _) = carry(
            &mut pc,
            &mut laptop,
            Side::Laptop,
            &ping(LAPTOP, PC, 3),
            false,
        );
        assert!(pc_tun.is_empty());
        assert_eq!(pc.drops().filtered, 1);
        // Removing the peer forgets its counters and flows.
        assert!(pc.remove_peer(&laptop.own_public_key()));
        assert!(pc.filter_drops().is_empty());
    }
}
