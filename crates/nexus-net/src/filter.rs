//! The guest port filter (P2-01), without I/O: which decrypted packets
//! may reach the adapter and which adapter packets may be encrypted, per
//! peer. CLAUDE.md rule 3 (least access) enforced on every device, not
//! only by the coordinator's peers list.
//!
//! - **Owner device, packets from a guest peer** (inbound): only IPv4
//!   TCP/UDP to this device's virtual IP on a port the guest has on
//!   *this* device (`role.access[this device id]`), or replies to a flow
//!   this device opened towards the guest (TCP, UDP, ICMP echo). Anything
//!   else is dropped: other ports, ICMP the guest starts, fragments, IPv6,
//!   broadcast and multicast, other destinations, malformed packets.
//!   Packets to the guest (outbound) are not limited: owners may reach
//!   guests.
//! - **Guest device, packets to an owner peer** (outbound, defence in
//!   depth): only TCP/UDP to that peer's virtual IP on a port in its
//!   `reach`, or replies to a flow the owner opened. Packets from owners
//!   are not limited.
//! - **Owner to owner** and static test-config peers: no filter.
//! - A coordinator peer with no rule yet (cached from the last run, before
//!   the first sync) is treated like a guest without ports: inbound only
//!   replies to flows this device opened (fail closed).
//!
//! Rules come from the coordinator's peers list ([`Policy::from_peers`])
//! and are swapped at every sync, so a port taken away applies to the next
//! packet; flows a guest opened are never tracked, so they stop at once.
//! Flows this device opened are tracked by 5-tuple in a bounded
//! [`FlowTable`] with idle timeouts; the clock is passed in (`now`), so
//! tests control time. Packet contents are never logged or kept: only
//! addresses, ports and TCP flags are read.

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use nexus_core::device::{DeviceId, Role};
use nexus_core::proto;

/// IP protocol numbers.
pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_ACK: u8 = 0x10;

const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;

const IPV4_MIN_HEADER: usize = 20;
const TCP_MIN_HEADER: usize = 20;
const UDP_HEADER: usize = 8;
const ICMP_MIN_HEADER: usize = 8;

/// The transport part of a packet, as far as the filter cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Tcp {
        src_port: u16,
        dst_port: u16,
        /// The TCP flags byte (FIN, SYN, RST, PSH, ACK, ...).
        flags: u8,
    },
    Udp {
        src_port: u16,
        dst_port: u16,
    },
    Icmp {
        /// ICMP type (8 echo request, 0 echo reply, ...).
        kind: u8,
        code: u8,
        /// Bytes 4-5: the echo identifier for echo request and reply.
        ident: u16,
    },
    /// Any other IP protocol, by number.
    Other(u8),
}

/// The headers of an IPv4 packet that the filter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Headers {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub transport: Transport,
}

/// Why a packet could not be read. Every one of them means "drop" where
/// a rule applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Empty, or the version is not 4 (IPv6 included).
    NotIpv4,
    /// Shorter than its own headers say.
    Truncated,
    /// Header length, total length or the reserved flag are wrong.
    BadHeader,
    /// A fragment: the ports cannot be checked.
    Fragment,
    /// TCP data offset or UDP length are wrong.
    BadTransport,
}

/// Reads the IPv4 and TCP/UDP/ICMP headers, bounds-checked. IP options
/// are skipped; bytes after the IPv4 total length are ignored.
pub fn parse(packet: &[u8]) -> Result<Headers, ParseError> {
    if packet.is_empty() || packet[0] >> 4 != 4 {
        return Err(ParseError::NotIpv4);
    }
    if packet.len() < IPV4_MIN_HEADER {
        return Err(ParseError::Truncated);
    }
    let header_len = usize::from(packet[0] & 0x0f) * 4;
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if header_len < IPV4_MIN_HEADER || total_len < header_len {
        return Err(ParseError::BadHeader);
    }
    if total_len > packet.len() {
        return Err(ParseError::Truncated);
    }
    let flags = packet[6];
    if flags & 0x80 != 0 {
        return Err(ParseError::BadHeader);
    }
    let more_fragments = flags & 0x20 != 0;
    let offset = (u16::from(flags & 0x1f) << 8) | u16::from(packet[7]);
    if more_fragments || offset != 0 {
        return Err(ParseError::Fragment);
    }
    let src = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
    let protocol = packet[9];
    let body = &packet[header_len..total_len];
    let port = |at: usize| u16::from_be_bytes([body[at], body[at + 1]]);
    let transport = match protocol {
        PROTO_TCP => {
            if body.len() < TCP_MIN_HEADER {
                return Err(ParseError::Truncated);
            }
            let data_offset = usize::from(body[12] >> 4) * 4;
            if data_offset < TCP_MIN_HEADER || data_offset > body.len() {
                return Err(ParseError::BadTransport);
            }
            Transport::Tcp {
                src_port: port(0),
                dst_port: port(2),
                flags: body[13],
            }
        }
        PROTO_UDP => {
            if body.len() < UDP_HEADER {
                return Err(ParseError::Truncated);
            }
            let udp_len = usize::from(port(4));
            if udp_len < UDP_HEADER || udp_len > body.len() {
                return Err(ParseError::BadTransport);
            }
            Transport::Udp {
                src_port: port(0),
                dst_port: port(2),
            }
        }
        PROTO_ICMP => {
            if body.len() < ICMP_MIN_HEADER {
                return Err(ParseError::Truncated);
            }
            Transport::Icmp {
                kind: body[0],
                code: body[1],
                ident: port(4),
            }
        }
        other => Transport::Other(other),
    };
    Ok(Headers {
        src,
        dst,
        transport,
    })
}

/// Which destination ports one direction allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ports {
    /// No filter in this direction.
    Any,
    /// Only TCP/UDP to these ports (plus replies to tracked flows); empty
    /// means replies only.
    Only(BTreeSet<u16>),
}

impl Ports {
    pub fn none() -> Self {
        Ports::Only(BTreeSet::new())
    }

    /// True for [`Ports::Only`] containing `port`, and for [`Ports::Any`].
    pub fn allows(&self, port: u16) -> bool {
        match self {
            Ports::Any => true,
            Ports::Only(ports) => ports.contains(&port),
        }
    }
}

/// The filter for one peer, in both directions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRule {
    /// Packets decrypted from the peer, before the adapter.
    pub inbound: Ports,
    /// Packets from the adapter to the peer, before encryption.
    pub outbound: Ports,
}

impl PeerRule {
    /// No filter (owner to owner, static test config).
    pub fn open() -> Self {
        PeerRule {
            inbound: Ports::Any,
            outbound: Ports::Any,
        }
    }

    /// A peer whose rights are not known: it may only answer.
    pub fn closed() -> Self {
        PeerRule {
            inbound: Ports::none(),
            outbound: Ports::Any,
        }
    }

    /// The rule for `peer` on this device (`me`, with role `my_role`):
    ///
    /// - inbound: an owner peer is not limited; a guest peer only on its
    ///   ports on this device (`role.access[me]`);
    /// - outbound: `reach` from the peers list; a guest device that is
    ///   told `all` falls back to its own `access` for that peer.
    pub fn for_peer(me: DeviceId, my_role: &Role, peer: &proto::Peer) -> Self {
        let inbound = match &peer.device.role {
            Role::Owner => Ports::Any,
            Role::Guest { access } => Ports::Only(access.get(&me).cloned().unwrap_or_default()),
        };
        let outbound = match (&peer.reach, my_role) {
            (proto::Reach::Ports { ports }, _) => Ports::Only(ports.clone()),
            (proto::Reach::All, Role::Owner) => Ports::Any,
            (proto::Reach::All, Role::Guest { access }) => Ports::Only(
                access
                    .get(&peer.device.device_id)
                    .cloned()
                    .unwrap_or_default(),
            ),
        };
        PeerRule { inbound, outbound }
    }

    pub fn is_open(&self) -> bool {
        self.inbound == Ports::Any && self.outbound == Ports::Any
    }
}

/// The rules of every peer, by virtual IP, plus the rule for peers that
/// have none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    rules: HashMap<Ipv4Addr, PeerRule>,
    default: PeerRule,
}

impl Policy {
    /// No filter for any peer: the static test config, whose peers are
    /// treated as owners.
    pub fn open() -> Self {
        Policy {
            rules: HashMap::new(),
            default: PeerRule::open(),
        }
    }

    /// Every peer may only answer: coordinator peers before the first
    /// sync (fail closed).
    pub fn closed() -> Self {
        Policy {
            rules: HashMap::new(),
            default: PeerRule::closed(),
        }
    }

    /// The rules for this device (`me`, `my_role`) from the coordinator's
    /// peers list. The first entry for a virtual IP wins (as in
    /// [`crate::agent::desired_peers`]); peers not in the list are closed.
    pub fn from_peers(me: DeviceId, my_role: &Role, peers: &[proto::Peer]) -> Self {
        let mut rules = HashMap::new();
        for peer in peers {
            rules
                .entry(peer.device.virtual_ip)
                .or_insert_with(|| PeerRule::for_peer(me, my_role, peer));
        }
        Policy {
            rules,
            default: PeerRule::closed(),
        }
    }

    /// The rule for the peer with virtual IP `peer`.
    pub fn rule(&self, peer: Ipv4Addr) -> &PeerRule {
        self.rules.get(&peer).unwrap_or(&self.default)
    }
}

/// Which way a packet goes, seen from this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Decrypted from a peer, towards the adapter.
    Inbound,
    /// From the adapter, towards a peer.
    Outbound,
}

/// Idle timeouts of tracked flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowTimeouts {
    /// TCP after the SYN, before the answer.
    pub tcp_opening: Duration,
    /// TCP after the answer (a bit over Windows' 2 h keepalive).
    pub tcp_established: Duration,
    /// TCP after a FIN or RST.
    pub tcp_closing: Duration,
    pub udp: Duration,
    /// ICMP echo (ping).
    pub icmp: Duration,
}

impl Default for FlowTimeouts {
    fn default() -> Self {
        FlowTimeouts {
            tcp_opening: Duration::from_secs(60),
            tcp_established: Duration::from_secs(2 * 3600 + 300),
            tcp_closing: Duration::from_secs(30),
            udp: Duration::from_secs(180),
            icmp: Duration::from_secs(30),
        }
    }
}

/// Most flows tracked at once (all peers together).
pub const MAX_FLOWS: usize = 4096;

/// A flow by its 5-tuple, seen from this device (local = this device).
/// ICMP echo uses the identifier as the local port and 0 as the remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FlowKey {
    protocol: u8,
    local: Ipv4Addr,
    local_port: u16,
    remote: Ipv4Addr,
    remote_port: u16,
}

impl FlowKey {
    /// The key of a TCP, UDP or ICMP echo packet going `dir`.
    fn of(dir: Direction, h: &Headers) -> Option<FlowKey> {
        let (protocol, src_port, dst_port) = match h.transport {
            Transport::Tcp {
                src_port, dst_port, ..
            } => (PROTO_TCP, src_port, dst_port),
            Transport::Udp { src_port, dst_port } => (PROTO_UDP, src_port, dst_port),
            Transport::Icmp {
                kind: ICMP_ECHO_REQUEST | ICMP_ECHO_REPLY,
                ident,
                ..
            } => {
                let (local, remote) = match dir {
                    Direction::Outbound => (h.src, h.dst),
                    Direction::Inbound => (h.dst, h.src),
                };
                return Some(FlowKey {
                    protocol: PROTO_ICMP,
                    local,
                    local_port: ident,
                    remote,
                    remote_port: 0,
                });
            }
            _ => return None,
        };
        Some(match dir {
            Direction::Outbound => FlowKey {
                protocol,
                local: h.src,
                local_port: src_port,
                remote: h.dst,
                remote_port: dst_port,
            },
            Direction::Inbound => FlowKey {
                protocol,
                local: h.dst,
                local_port: dst_port,
                remote: h.src,
                remote_port: src_port,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowState {
    /// TCP SYN sent, no answer yet.
    Opening,
    /// Answered (TCP), or any UDP/ICMP flow.
    Open,
    /// TCP FIN or RST seen.
    Closing,
}

#[derive(Debug, Clone, Copy)]
struct Flow {
    /// The direction of the packet that opened it; replies go the other
    /// way.
    opened: Direction,
    state: FlowState,
    last_seen: Instant,
}

/// Flows opened from the unfiltered side of a peer, so the filtered side
/// may answer. Bounded: when full, expired flows go first, then the one
/// idle the longest.
#[derive(Debug, Clone)]
pub struct FlowTable {
    flows: HashMap<FlowKey, Flow>,
    capacity: usize,
    timeouts: FlowTimeouts,
}

impl Default for FlowTable {
    fn default() -> Self {
        FlowTable::new(MAX_FLOWS, FlowTimeouts::default())
    }
}

impl FlowTable {
    pub fn new(capacity: usize, timeouts: FlowTimeouts) -> Self {
        FlowTable {
            flows: HashMap::new(),
            capacity: capacity.max(1),
            timeouts,
        }
    }

    pub fn len(&self) -> usize {
        self.flows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.flows.is_empty()
    }

    fn timeout(&self, key: &FlowKey, flow: &Flow) -> Duration {
        let t = &self.timeouts;
        match (key.protocol, flow.state) {
            (PROTO_TCP, FlowState::Opening) => t.tcp_opening,
            (PROTO_TCP, FlowState::Open) => t.tcp_established,
            (PROTO_TCP, FlowState::Closing) => t.tcp_closing,
            (PROTO_UDP, _) => t.udp,
            _ => t.icmp,
        }
    }

    fn expired(&self, key: &FlowKey, flow: &Flow, now: Instant) -> bool {
        now.saturating_duration_since(flow.last_seen) > self.timeout(key, flow)
    }

    /// A packet going `dir` on the unfiltered side of a peer whose other
    /// direction allows `answer_ports`: opens or refreshes a flow. A TCP
    /// flow opens only with a SYN; a packet from a port the other side may
    /// reach anyway (a reply to the peer's own allowed traffic) opens
    /// nothing, so taking that port away stops it.
    pub fn note_opener(
        &mut self,
        dir: Direction,
        h: &Headers,
        answer_ports: &BTreeSet<u16>,
        now: Instant,
    ) {
        let Some(key) = FlowKey::of(dir, h) else {
            return;
        };
        let (opens, state) = match h.transport {
            Transport::Tcp {
                src_port, flags, ..
            } => {
                if flags & (TCP_FIN | TCP_RST) != 0 {
                    if let Some(flow) = self.flows.get_mut(&key) {
                        flow.state = FlowState::Closing;
                        flow.last_seen = now;
                    }
                    return;
                }
                let syn_only = flags & TCP_SYN != 0 && flags & TCP_ACK == 0;
                (
                    syn_only && !answer_ports.contains(&src_port),
                    FlowState::Opening,
                )
            }
            Transport::Udp { src_port, .. } => (!answer_ports.contains(&src_port), FlowState::Open),
            Transport::Icmp { kind, .. } => (kind == ICMP_ECHO_REQUEST, FlowState::Open),
            Transport::Other(_) => return,
        };
        if opens {
            self.insert(key, dir, state, now);
        } else if let Some(flow) = self.flows.get_mut(&key) {
            if flow.opened == dir {
                flow.last_seen = now;
            }
        }
    }

    /// True when a packet going `dir` answers a live flow opened the other
    /// way (TCP, UDP, or an ICMP echo reply); refreshes the flow.
    pub fn is_reply(&mut self, dir: Direction, h: &Headers, now: Instant) -> bool {
        if let Transport::Icmp { kind, .. } = h.transport {
            if kind != ICMP_ECHO_REPLY {
                return false;
            }
        }
        let Some(key) = FlowKey::of(dir, h) else {
            return false;
        };
        let Some(flow) = self.flows.get(&key).copied() else {
            return false;
        };
        if flow.opened == dir {
            return false;
        }
        if self.expired(&key, &flow, now) {
            self.flows.remove(&key);
            return false;
        }
        let flow = self.flows.get_mut(&key).expect("checked above");
        if let Transport::Tcp { flags, .. } = h.transport {
            if flags & (TCP_FIN | TCP_RST) != 0 {
                flow.state = FlowState::Closing;
            } else if flow.state == FlowState::Opening && flags & TCP_ACK != 0 {
                flow.state = FlowState::Open;
            }
        }
        flow.last_seen = now;
        true
    }

    /// Forgets every flow with `peer`.
    pub fn forget(&mut self, peer: Ipv4Addr) {
        self.flows.retain(|k, _| k.remote != peer);
    }

    fn insert(&mut self, key: FlowKey, opened: Direction, state: FlowState, now: Instant) {
        if !self.flows.contains_key(&key) && self.flows.len() >= self.capacity {
            let expired: Vec<FlowKey> = self
                .flows
                .iter()
                .filter(|(k, f)| self.expired(k, f, now))
                .map(|(k, _)| *k)
                .collect();
            for k in expired {
                self.flows.remove(&k);
            }
            if self.flows.len() >= self.capacity {
                if let Some(oldest) = self
                    .flows
                    .iter()
                    .min_by_key(|(_, f)| f.last_seen)
                    .map(|(k, _)| *k)
                {
                    self.flows.remove(&oldest);
                }
            }
        }
        self.flows.insert(
            key,
            Flow {
                opened,
                state,
                last_seen: now,
            },
        );
    }
}

/// The policy and the flow table of one device.
#[derive(Debug, Clone)]
pub struct Filter {
    own: Ipv4Addr,
    policy: Policy,
    flows: FlowTable,
}

impl Filter {
    /// A filter for the device with virtual IP `own`.
    pub fn new(own: Ipv4Addr, policy: Policy) -> Self {
        Filter {
            own,
            policy,
            flows: FlowTable::default(),
        }
    }

    /// Same, with a flow table of this size and these timeouts (tests).
    pub fn with_flows(own: Ipv4Addr, policy: Policy, flows: FlowTable) -> Self {
        Filter { own, policy, flows }
    }

    /// New rules; they apply from the next packet. Tracked flows stay.
    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn flows(&self) -> &FlowTable {
        &self.flows
    }

    /// Forgets the flows of a removed peer.
    pub fn forget_peer(&mut self, peer: Ipv4Addr) {
        self.flows.forget(peer);
    }

    /// May this packet, decrypted from the peer with virtual IP `peer`, go
    /// to the adapter?
    pub fn inbound(&mut self, peer: Ipv4Addr, packet: &[u8], now: Instant) -> bool {
        self.check(Direction::Inbound, peer, packet, now)
    }

    /// May this packet from the adapter be encrypted for the peer with
    /// virtual IP `peer`?
    pub fn outbound(&mut self, peer: Ipv4Addr, packet: &[u8], now: Instant) -> bool {
        self.check(Direction::Outbound, peer, packet, now)
    }

    fn check(&mut self, dir: Direction, peer: Ipv4Addr, packet: &[u8], now: Instant) -> bool {
        let rule = self.policy.rule(peer);
        let (this_way, other_way) = match dir {
            Direction::Inbound => (&rule.inbound, &rule.outbound),
            Direction::Outbound => (&rule.outbound, &rule.inbound),
        };
        match this_way {
            Ports::Any => {
                if let Ports::Only(answer_ports) = other_way {
                    if let Ok(h) = parse(packet) {
                        self.flows.note_opener(dir, &h, answer_ports, now);
                    }
                }
                true
            }
            Ports::Only(ports) => {
                let Ok(h) = parse(packet) else {
                    return false;
                };
                let (local, remote) = match dir {
                    Direction::Inbound => (h.dst, h.src),
                    Direction::Outbound => (h.src, h.dst),
                };
                if local != self.own || remote != peer {
                    return false;
                }
                let port_allowed = match h.transport {
                    Transport::Tcp { dst_port, .. } | Transport::Udp { dst_port, .. } => {
                        ports.contains(&dst_port)
                    }
                    _ => false,
                };
                port_allowed || self.flows.is_reply(dir, &h, now)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nexus_core::identity::PublicKey;

    pub(crate) const PC: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
    pub(crate) const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    pub(crate) const GUEST: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 3);
    const PC_ID: DeviceId = DeviceId(1);
    const LAPTOP_ID: DeviceId = DeviceId(2);
    const GUEST_ID: DeviceId = DeviceId(3);

    fn ip_header(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, body_len: usize) -> Vec<u8> {
        let total = 20 + body_len;
        let mut p = vec![0u8; total];
        p[0] = 0x45;
        p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        p[8] = 64;
        p[9] = protocol;
        p[12..16].copy_from_slice(&src.octets());
        p[16..20].copy_from_slice(&dst.octets());
        p
    }

    /// A TCP segment (20-byte header, no payload) with these flags.
    pub(crate) fn tcp(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16, flags: u8) -> Vec<u8> {
        let mut p = ip_header(src, dst, PROTO_TCP, 20);
        p[20..22].copy_from_slice(&sport.to_be_bytes());
        p[22..24].copy_from_slice(&dport.to_be_bytes());
        p[32] = 5 << 4;
        p[33] = flags;
        p
    }

    pub(crate) fn syn(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16) -> Vec<u8> {
        tcp(src, sport, dst, dport, TCP_SYN)
    }

    pub(crate) fn syn_ack(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16) -> Vec<u8> {
        tcp(src, sport, dst, dport, TCP_SYN | TCP_ACK)
    }

    pub(crate) fn ack(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16) -> Vec<u8> {
        tcp(src, sport, dst, dport, TCP_ACK)
    }

    pub(crate) fn udp(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16) -> Vec<u8> {
        let mut p = ip_header(src, dst, PROTO_UDP, 12);
        p[20..22].copy_from_slice(&sport.to_be_bytes());
        p[22..24].copy_from_slice(&dport.to_be_bytes());
        p[24..26].copy_from_slice(&12u16.to_be_bytes());
        p
    }

    pub(crate) fn icmp(src: Ipv4Addr, dst: Ipv4Addr, kind: u8, ident: u16) -> Vec<u8> {
        let mut p = ip_header(src, dst, PROTO_ICMP, 16);
        p[20] = kind;
        p[24..26].copy_from_slice(&ident.to_be_bytes());
        p
    }

    fn peer(id: DeviceId, ip: Ipv4Addr, role: Role, reach: proto::Reach) -> proto::Peer {
        proto::Peer {
            device: proto::DeviceRecord {
                device_id: id,
                name: format!("device {id}"),
                public_key: PublicKey::from_bytes([id.0 as u8; 32]),
                virtual_ip: ip,
                role,
                endpoint: None,
                endpoint_updated: None,
            },
            reach,
        }
    }

    fn ports(p: &[u16]) -> proto::Reach {
        proto::Reach::Ports {
            ports: p.iter().copied().collect(),
        }
    }

    fn minecraft_guest() -> Role {
        Role::guest([(PC_ID, [25565])])
    }

    /// The PC's view: the laptop (owner) and the guest with 25565 here.
    fn pc_policy(guest_role: Role) -> Policy {
        Policy::from_peers(
            PC_ID,
            &Role::Owner,
            &[
                peer(LAPTOP_ID, LAPTOP, Role::Owner, proto::Reach::All),
                peer(GUEST_ID, GUEST, guest_role, proto::Reach::All),
            ],
        )
    }

    /// The guest's view: only the PC, with 25565.
    fn guest_policy() -> Policy {
        Policy::from_peers(
            GUEST_ID,
            &minecraft_guest(),
            &[peer(PC_ID, PC, Role::Owner, ports(&[25565]))],
        )
    }

    fn t0() -> Instant {
        Instant::now()
    }

    // ---- parser ----

    #[test]
    fn parses_tcp_udp_and_icmp() {
        let h = parse(&syn(GUEST, 50000, PC, 25565)).unwrap();
        assert_eq!(h.src, GUEST);
        assert_eq!(h.dst, PC);
        assert_eq!(
            h.transport,
            Transport::Tcp {
                src_port: 50000,
                dst_port: 25565,
                flags: TCP_SYN
            }
        );
        assert_eq!(
            parse(&udp(GUEST, 1, PC, 2)).unwrap().transport,
            Transport::Udp {
                src_port: 1,
                dst_port: 2
            }
        );
        assert_eq!(
            parse(&icmp(PC, GUEST, 8, 7)).unwrap().transport,
            Transport::Icmp {
                kind: 8,
                code: 0,
                ident: 7
            }
        );
        let gre = ip_header(GUEST, PC, 47, 4);
        assert_eq!(parse(&gre).unwrap().transport, Transport::Other(47));
    }

    #[test]
    fn skips_ip_options_and_ignores_trailing_bytes() {
        // 24-byte header (one 4-byte option: NOPs), then TCP.
        let plain = syn(GUEST, 40000, PC, 25565);
        let mut p = plain[..20].to_vec();
        p[0] = 0x46;
        p.extend_from_slice(&[1, 1, 1, 1]);
        p.extend_from_slice(&plain[20..]);
        let total = p.len() as u16;
        p[2..4].copy_from_slice(&total.to_be_bytes());
        assert_eq!(parse(&p), parse(&plain));
        // Padding after the total length is not read.
        let mut padded = plain.clone();
        padded.extend_from_slice(&[0xff; 10]);
        assert_eq!(parse(&padded), parse(&plain));
        // TCP options are fine too (data offset 6).
        let mut opts = ip_header(GUEST, PC, PROTO_TCP, 24);
        opts[22..24].copy_from_slice(&25565u16.to_be_bytes());
        opts[32] = 6 << 4;
        assert!(matches!(
            parse(&opts).unwrap().transport,
            Transport::Tcp {
                dst_port: 25565,
                ..
            }
        ));
    }

    #[test]
    fn rejects_malformed_and_truncated_packets() {
        assert_eq!(parse(&[]), Err(ParseError::NotIpv4));
        let mut v6 = vec![0u8; 60];
        v6[0] = 0x60;
        assert_eq!(parse(&v6), Err(ParseError::NotIpv4));
        let good = syn(GUEST, 40000, PC, 25565);
        assert_eq!(parse(&good[..19]), Err(ParseError::Truncated));
        // Total length says more than there is.
        assert_eq!(parse(&good[..39]), Err(ParseError::Truncated));
        // Header length under 20, or past the total length.
        let mut bad = good.clone();
        bad[0] = 0x44;
        assert_eq!(parse(&bad), Err(ParseError::BadHeader));
        let mut bad = good.clone();
        bad[0] = 0x4f;
        bad[2..4].copy_from_slice(&40u16.to_be_bytes());
        assert_eq!(parse(&bad), Err(ParseError::BadHeader));
        // Reserved flag.
        let mut bad = good.clone();
        bad[6] = 0x80;
        assert_eq!(parse(&bad), Err(ParseError::BadHeader));
        // TCP header cut short (total length 30: 10 bytes of TCP).
        let mut short = good[..30].to_vec();
        short[2..4].copy_from_slice(&30u16.to_be_bytes());
        assert_eq!(parse(&short), Err(ParseError::Truncated));
        // TCP data offset under 5 or past the segment.
        let mut bad = good.clone();
        bad[32] = 4 << 4;
        assert_eq!(parse(&bad), Err(ParseError::BadTransport));
        let mut bad = good.clone();
        bad[32] = 15 << 4;
        assert_eq!(parse(&bad), Err(ParseError::BadTransport));
        // UDP length too small or too large.
        let mut bad = udp(GUEST, 1, PC, 25565);
        bad[24..26].copy_from_slice(&7u16.to_be_bytes());
        assert_eq!(parse(&bad), Err(ParseError::BadTransport));
        bad[24..26].copy_from_slice(&13u16.to_be_bytes());
        assert_eq!(parse(&bad), Err(ParseError::BadTransport));
        // UDP and ICMP cut short.
        let mut short = ip_header(GUEST, PC, PROTO_UDP, 4);
        short[20..24].copy_from_slice(&[0, 1, 0x63, 0xdd]);
        assert_eq!(parse(&short), Err(ParseError::Truncated));
        assert_eq!(
            parse(&ip_header(GUEST, PC, PROTO_ICMP, 4)),
            Err(ParseError::Truncated)
        );
    }

    #[test]
    fn rejects_fragments() {
        let good = udp(GUEST, 1, PC, 25565);
        // First fragment (more fragments set): ports present, still dropped.
        let mut first = good.clone();
        first[6] = 0x20;
        assert_eq!(parse(&first), Err(ParseError::Fragment));
        // A later fragment (offset 185 * 8).
        let mut later = good.clone();
        later[7] = 185;
        assert_eq!(parse(&later), Err(ParseError::Fragment));
        let mut later = good.clone();
        later[6] = 0x01;
        assert_eq!(parse(&later), Err(ParseError::Fragment));
        // Don't-fragment is fine.
        let mut df = good.clone();
        df[6] = 0x40;
        assert!(parse(&df).is_ok());
    }

    #[test]
    fn never_panics_on_short_or_random_input() {
        let good = syn(GUEST, 40000, PC, 25565);
        for n in 0..good.len() {
            let _ = parse(&good[..n]);
        }
        let mut seed = 0x1234_5678u32;
        for _ in 0..2000 {
            let len = (seed % 80) as usize;
            let mut p = Vec::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                p.push((seed >> 16) as u8);
            }
            if let Some(b) = p.first_mut() {
                *b = 0x40 | (*b & 0x0f);
            }
            let _ = parse(&p);
        }
    }

    // ---- policy ----

    #[test]
    fn rules_come_from_the_peers_list() {
        let pc = pc_policy(minecraft_guest());
        assert!(pc.rule(LAPTOP).is_open(), "owner to owner: no filter");
        assert_eq!(
            pc.rule(GUEST),
            &PeerRule {
                inbound: Ports::Only([25565].into()),
                outbound: Ports::Any
            }
        );
        let guest = guest_policy();
        assert_eq!(
            guest.rule(PC),
            &PeerRule {
                inbound: Ports::Any,
                outbound: Ports::Only([25565].into())
            }
        );
        // Unknown peers are closed; the static config is open.
        assert_eq!(pc.rule(Ipv4Addr::new(100, 64, 0, 9)), &PeerRule::closed());
        assert_eq!(Policy::closed().rule(LAPTOP), &PeerRule::closed());
        assert!(Policy::open().rule(LAPTOP).is_open());
    }

    #[test]
    fn guest_access_is_per_device() {
        // Ports on the laptop do not open the PC.
        let laptop_only = Role::guest([(LAPTOP_ID, [25565])]);
        let pc = pc_policy(laptop_only.clone());
        assert_eq!(pc.rule(GUEST).inbound, Ports::none());
        let laptop = Policy::from_peers(
            LAPTOP_ID,
            &Role::Owner,
            &[peer(GUEST_ID, GUEST, laptop_only, proto::Reach::All)],
        );
        assert_eq!(laptop.rule(GUEST).inbound, Ports::Only([25565].into()));
        // A guest told "all" falls back to its own access for that peer.
        let odd = Policy::from_peers(
            GUEST_ID,
            &minecraft_guest(),
            &[peer(PC_ID, PC, Role::Owner, proto::Reach::All)],
        );
        assert_eq!(odd.rule(PC).outbound, Ports::Only([25565].into()));
    }

    #[test]
    fn first_entry_for_an_address_wins() {
        let p = Policy::from_peers(
            PC_ID,
            &Role::Owner,
            &[
                peer(GUEST_ID, GUEST, minecraft_guest(), proto::Reach::All),
                peer(LAPTOP_ID, GUEST, Role::Owner, proto::Reach::All),
            ],
        );
        assert!(!p.rule(GUEST).is_open());
    }

    #[test]
    fn owner_lets_a_guest_in_only_on_its_ports() {
        let mut f = Filter::new(PC, pc_policy(minecraft_guest()));
        let now = t0();
        assert!(f.inbound(GUEST, &syn(GUEST, 40000, PC, 25565), now));
        assert!(f.inbound(GUEST, &udp(GUEST, 40000, PC, 25565), now));
        assert!(f.inbound(GUEST, &ack(GUEST, 40000, PC, 25565), now));
        for port in [445, 3389, 22, 25566] {
            assert!(
                !f.inbound(GUEST, &syn(GUEST, 40000, PC, port), now),
                "{port}"
            );
            assert!(
                !f.inbound(GUEST, &udp(GUEST, 40000, PC, port), now),
                "{port}"
            );
        }
        // ICMP the guest starts, other protocols, fragments, IPv6, other
        // destinations, broadcast and multicast.
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REQUEST, 1), now));
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 1), now));
        assert!(!f.inbound(GUEST, &ip_header(GUEST, PC, 47, 8), now));
        let mut frag = syn(GUEST, 40000, PC, 25565);
        frag[6] = 0x20;
        assert!(!f.inbound(GUEST, &frag, now));
        let mut v6 = vec![0u8; 60];
        v6[0] = 0x60;
        assert!(!f.inbound(GUEST, &v6, now));
        for dst in [
            LAPTOP,
            Ipv4Addr::new(100, 64, 255, 255),
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(224, 0, 0, 251),
        ] {
            assert!(!f.inbound(GUEST, &syn(GUEST, 40000, dst, 25565), now));
        }
        // A packet claiming another source.
        assert!(!f.inbound(GUEST, &syn(LAPTOP, 40000, PC, 25565), now));
        // Malformed.
        assert!(!f.inbound(GUEST, &[0x45, 0, 0], now));
        // Owners are not filtered, the PC may send anything to the guest.
        assert!(f.inbound(LAPTOP, &syn(LAPTOP, 1, PC, 445), now));
        assert!(f.inbound(LAPTOP, &v6, now));
        assert!(f.outbound(GUEST, &syn(PC, 1, GUEST, 445), now));
        assert!(f.outbound(GUEST, &icmp(PC, GUEST, ICMP_ECHO_REQUEST, 9), now));
    }

    #[test]
    fn owner_flows_to_a_guest_let_the_replies_in() {
        let mut f = Filter::new(PC, pc_policy(minecraft_guest()));
        let now = t0();
        // TCP: the PC calls the guest, the guest answers.
        assert!(!f.inbound(GUEST, &syn_ack(GUEST, 8080, PC, 50000), now));
        assert!(f.outbound(GUEST, &syn(PC, 50000, GUEST, 8080), now));
        assert!(f.inbound(GUEST, &syn_ack(GUEST, 8080, PC, 50000), now));
        assert!(f.inbound(GUEST, &ack(GUEST, 8080, PC, 50000), now));
        // Only the exact 5-tuple: another port of the PC stays closed.
        assert!(!f.inbound(GUEST, &ack(GUEST, 8080, PC, 50001), now));
        assert!(!f.inbound(GUEST, &ack(GUEST, 8081, PC, 50000), now));
        // UDP.
        assert!(f.outbound(GUEST, &udp(PC, 50002, GUEST, 19132), now));
        assert!(f.inbound(GUEST, &udp(GUEST, 19132, PC, 50002), now));
        // Ping: our echo request lets the echo reply in, nothing else.
        assert!(f.outbound(GUEST, &icmp(PC, GUEST, ICMP_ECHO_REQUEST, 77), now));
        assert!(f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 77), now));
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 78), now));
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REQUEST, 77), now));
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, 3, 77), now));
    }

    #[test]
    fn replies_to_a_guests_allowed_flow_open_nothing() {
        let mut f = Filter::new(PC, pc_policy(minecraft_guest()));
        let now = t0();
        // The guest's Minecraft connection; the PC answers from 25565.
        assert!(f.inbound(GUEST, &syn(GUEST, 40000, PC, 25565), now));
        assert!(f.outbound(GUEST, &syn_ack(PC, 25565, GUEST, 40000), now));
        assert!(f.outbound(GUEST, &udp(PC, 25565, GUEST, 40000), now));
        assert!(f.flows().is_empty(), "nothing tracked");
        // Access removed: the guest's flow stops at the next packet.
        f.set_policy(pc_policy(Role::guest([(PC_ID, Vec::<u16>::new())])));
        assert!(!f.inbound(GUEST, &ack(GUEST, 40000, PC, 25565), now));
        assert!(!f.inbound(GUEST, &udp(GUEST, 40000, PC, 25565), now));
        assert!(!f.inbound(GUEST, &syn(GUEST, 40001, PC, 25565), now));
    }

    #[test]
    fn rules_update_live() {
        let mut f = Filter::new(PC, pc_policy(Role::guest([(PC_ID, [80])])));
        let now = t0();
        assert!(!f.inbound(GUEST, &syn(GUEST, 1, PC, 25565), now));
        f.set_policy(pc_policy(minecraft_guest()));
        assert!(f.inbound(GUEST, &syn(GUEST, 1, PC, 25565), now));
        assert!(!f.inbound(GUEST, &syn(GUEST, 1, PC, 80), now));
        // A flow the PC opened survives a policy change.
        assert!(f.outbound(GUEST, &syn(PC, 50000, GUEST, 22), now));
        f.set_policy(pc_policy(Role::guest([(PC_ID, [80])])));
        assert!(f.inbound(GUEST, &syn_ack(GUEST, 22, PC, 50000), now));
        // The guest becomes unknown (gone from the list): closed.
        f.set_policy(Policy::from_peers(PC_ID, &Role::Owner, &[]));
        assert!(!f.inbound(GUEST, &syn(GUEST, 1, PC, 80), now));
    }

    #[test]
    fn guest_sends_only_to_its_ports_and_answers_owners() {
        let mut f = Filter::new(GUEST, guest_policy());
        let now = t0();
        assert!(f.outbound(PC, &syn(GUEST, 40000, PC, 25565), now));
        assert!(f.outbound(PC, &udp(GUEST, 40000, PC, 25565), now));
        for port in [445, 3389] {
            assert!(!f.outbound(PC, &syn(GUEST, 40000, PC, port), now));
        }
        assert!(!f.outbound(PC, &icmp(GUEST, PC, ICMP_ECHO_REQUEST, 1), now));
        // Anything from the PC comes in; the guest may answer it.
        assert!(f.inbound(PC, &syn(PC, 50000, GUEST, 8080), now));
        assert!(f.outbound(PC, &syn_ack(GUEST, 8080, PC, 50000), now));
        assert!(f.inbound(PC, &icmp(PC, GUEST, ICMP_ECHO_REQUEST, 5), now));
        assert!(f.outbound(PC, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 5), now));
        assert!(!f.outbound(PC, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 6), now));
        // The PC's answers from 25565 open nothing on the guest.
        assert!(f.inbound(PC, &udp(PC, 25565, GUEST, 40000), now));
        assert!(f.inbound(PC, &syn_ack(PC, 25565, GUEST, 40000), now));
        assert_eq!(f.flows().len(), 2);
    }

    #[test]
    fn closed_peers_may_only_answer() {
        let mut f = Filter::new(PC, Policy::closed());
        let now = t0();
        assert!(!f.inbound(LAPTOP, &syn(LAPTOP, 1, PC, 25565), now));
        assert!(f.outbound(LAPTOP, &icmp(PC, LAPTOP, ICMP_ECHO_REQUEST, 3), now));
        assert!(f.inbound(LAPTOP, &icmp(LAPTOP, PC, ICMP_ECHO_REPLY, 3), now));
    }

    // ---- flow tracker ----

    fn quick() -> FlowTimeouts {
        FlowTimeouts {
            tcp_opening: Duration::from_secs(5),
            tcp_established: Duration::from_secs(100),
            tcp_closing: Duration::from_secs(2),
            udp: Duration::from_secs(10),
            icmp: Duration::from_secs(3),
        }
    }

    fn quick_filter(capacity: usize) -> Filter {
        Filter::with_flows(
            PC,
            pc_policy(minecraft_guest()),
            FlowTable::new(capacity, quick()),
        )
    }

    #[test]
    fn flows_time_out() {
        let mut f = quick_filter(16);
        let t = t0();
        let s = Duration::from_secs;
        // An unanswered SYN lasts tcp_opening.
        f.outbound(GUEST, &syn(PC, 1000, GUEST, 22), t);
        assert!(!f.inbound(GUEST, &syn_ack(GUEST, 22, PC, 1000), t + s(6)));
        // Answered: established, refreshed by traffic.
        f.outbound(GUEST, &syn(PC, 1001, GUEST, 22), t);
        assert!(f.inbound(GUEST, &syn_ack(GUEST, 22, PC, 1001), t + s(4)));
        assert!(f.inbound(GUEST, &ack(GUEST, 22, PC, 1001), t + s(90)));
        assert!(f.inbound(GUEST, &ack(GUEST, 22, PC, 1001), t + s(180)));
        // FIN: closing, short timeout.
        f.outbound(
            GUEST,
            &tcp(PC, 1001, GUEST, 22, TCP_FIN | TCP_ACK),
            t + s(180),
        );
        assert!(f.inbound(GUEST, &ack(GUEST, 22, PC, 1001), t + s(181)));
        assert!(!f.inbound(GUEST, &ack(GUEST, 22, PC, 1001), t + s(184)));
        // UDP idles out, refreshed by our own packets.
        f.outbound(GUEST, &udp(PC, 2000, GUEST, 53), t);
        f.outbound(GUEST, &udp(PC, 2000, GUEST, 53), t + s(8));
        assert!(f.inbound(GUEST, &udp(GUEST, 53, PC, 2000), t + s(17)));
        assert!(!f.inbound(GUEST, &udp(GUEST, 53, PC, 2000), t + s(28)));
        // Ping.
        f.outbound(GUEST, &icmp(PC, GUEST, ICMP_ECHO_REQUEST, 4), t);
        assert!(!f.inbound(GUEST, &icmp(GUEST, PC, ICMP_ECHO_REPLY, 4), t + s(4)));
    }

    #[test]
    fn a_reply_needs_a_flow_opened_the_other_way() {
        let mut table = FlowTable::new(8, quick());
        let now = t0();
        let out = parse(&udp(PC, 1, GUEST, 2)).unwrap();
        table.note_opener(Direction::Outbound, &out, &BTreeSet::new(), now);
        // The same packet going out again is not a "reply".
        assert!(!table.is_reply(Direction::Outbound, &out, now));
        let back = parse(&udp(GUEST, 2, PC, 1)).unwrap();
        assert!(table.is_reply(Direction::Inbound, &back, now));
    }

    #[test]
    fn the_flow_table_is_bounded() {
        let mut f = quick_filter(4);
        let t = t0();
        let s = Duration::from_secs;
        for (i, port) in (3000..3006u16).enumerate() {
            f.outbound(GUEST, &udp(PC, port, GUEST, 53), t + s(i as u64));
            assert!(f.flows().len() <= 4);
        }
        // The oldest two were pushed out, the newest four answer.
        assert!(!f.inbound(GUEST, &udp(GUEST, 53, PC, 3000), t + s(6)));
        assert!(!f.inbound(GUEST, &udp(GUEST, 53, PC, 3001), t + s(6)));
        for port in 3002..3006u16 {
            assert!(
                f.inbound(GUEST, &udp(GUEST, 53, PC, port), t + s(6)),
                "{port}"
            );
        }
        // Expired flows go before live ones.
        let mut f = quick_filter(2);
        f.outbound(GUEST, &icmp(PC, GUEST, ICMP_ECHO_REQUEST, 1), t);
        f.outbound(GUEST, &udp(PC, 4000, GUEST, 53), t + s(1));
        f.outbound(GUEST, &udp(PC, 4001, GUEST, 53), t + s(5));
        assert!(f.inbound(GUEST, &udp(GUEST, 53, PC, 4000), t + s(5)));
        assert!(f.inbound(GUEST, &udp(GUEST, 53, PC, 4001), t + s(5)));
    }

    #[test]
    fn forgetting_a_peer_drops_its_flows() {
        let mut f = Filter::new(PC, pc_policy(minecraft_guest()));
        let now = t0();
        f.outbound(GUEST, &udp(PC, 1, GUEST, 2), now);
        f.forget_peer(GUEST);
        assert!(f.flows().is_empty());
        assert!(!f.inbound(GUEST, &udp(GUEST, 2, PC, 1), now));
    }
}
