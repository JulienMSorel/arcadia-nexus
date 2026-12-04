//! Packet routing decisions, without I/O: which peer gets a packet read
//! from the adapter, which peer a UDP datagram belongs to, and whether a
//! decrypted packet may be written to the adapter.

use std::collections::HashMap;
use std::net::Ipv4Addr;

use boringtun::noise::{Packet, Tunn};

use nexus_core::identity::KEY_LEN;

const IPV4_MIN_HEADER: usize = 20;

/// IPv4 source and destination of a raw IP packet, or `None` when it is
/// not a (long enough) IPv4 packet.
pub fn ipv4_addresses(packet: &[u8]) -> Option<(Ipv4Addr, Ipv4Addr)> {
    if packet.len() < IPV4_MIN_HEADER || packet[0] >> 4 != 4 {
        return None;
    }
    let src = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
    Some((src, dst))
}

/// Where a packet read from the adapter goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundRoute {
    /// Encrypt it for the peer at this index.
    Peer(usize),
    /// Not IPv4 (Windows also sends IPv6 router solicitations and such).
    DropNotIpv4,
    /// No peer has this address (broadcast, multicast, unknown device).
    DropNoPeer(Ipv4Addr),
}

/// What a UDP datagram is, as far as picking its peer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramRoute {
    /// A handshake initiation: the peer is only known after reading the
    /// sender's static key out of it ([`PeerTable::peer_by_key`]).
    HandshakeInit,
    /// Handshake response, cookie reply or data: addressed to the session
    /// index we gave out, whose upper 24 bits are the peer index.
    Peer(usize),
    /// Not a WireGuard message, or an index that is not ours.
    Drop,
}

/// The peers of one device, by virtual IP and by public key. Each peer has
/// an index (the upper 24 bits of its WireGuard session indices); indices
/// of removed peers are not reused by the engine, so a late datagram of a
/// removed peer never reaches a new one.
#[derive(Debug, Clone)]
pub struct PeerTable {
    own_address: Ipv4Addr,
    entries: HashMap<usize, (Ipv4Addr, [u8; KEY_LEN])>,
    by_address: HashMap<Ipv4Addr, usize>,
    by_key: HashMap<[u8; KEY_LEN], usize>,
}

impl PeerTable {
    /// `peers` in config order: (virtual IP, public key). The position is
    /// the peer index.
    pub fn new(
        own_address: Ipv4Addr,
        peers: impl IntoIterator<Item = (Ipv4Addr, [u8; KEY_LEN])>,
    ) -> Self {
        let mut table = PeerTable {
            own_address,
            entries: HashMap::new(),
            by_address: HashMap::new(),
            by_key: HashMap::new(),
        };
        for (i, (address, key)) in peers.into_iter().enumerate() {
            table.insert(i, address, key);
        }
        table
    }

    /// Adds a peer at `index`. The caller removes any peer that used the
    /// same index, address or key first.
    pub fn insert(&mut self, index: usize, address: Ipv4Addr, key: [u8; KEY_LEN]) {
        self.entries.insert(index, (address, key));
        self.by_address.insert(address, index);
        self.by_key.insert(key, index);
    }

    /// Forgets the peer at `index`; true if there was one.
    pub fn remove(&mut self, index: usize) -> bool {
        let Some((address, key)) = self.entries.remove(&index) else {
            return false;
        };
        if self.by_address.get(&address) == Some(&index) {
            self.by_address.remove(&address);
        }
        if self.by_key.get(&key) == Some(&index) {
            self.by_key.remove(&key);
        }
        true
    }

    /// The peer that has virtual IP `address`.
    pub fn peer_by_address(&self, address: Ipv4Addr) -> Option<usize> {
        self.by_address.get(&address).copied()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The peer for a packet read from the adapter.
    pub fn route_outbound(&self, packet: &[u8]) -> OutboundRoute {
        match ipv4_addresses(packet) {
            None => OutboundRoute::DropNotIpv4,
            Some((_, dst)) => match self.by_address.get(&dst) {
                Some(&i) => OutboundRoute::Peer(i),
                None => OutboundRoute::DropNoPeer(dst),
            },
        }
    }

    /// The peer that owns a static public key.
    pub fn peer_by_key(&self, key: &[u8; KEY_LEN]) -> Option<usize> {
        self.by_key.get(key).copied()
    }

    /// The peer a received UDP datagram belongs to.
    pub fn route_datagram(&self, datagram: &[u8]) -> DatagramRoute {
        let receiver_idx = match Tunn::parse_incoming_packet(datagram) {
            Err(_) => return DatagramRoute::Drop,
            Ok(Packet::HandshakeInit(_)) => return DatagramRoute::HandshakeInit,
            Ok(Packet::HandshakeResponse(p)) => p.receiver_idx,
            Ok(Packet::PacketCookieReply(p)) => p.receiver_idx,
            Ok(Packet::PacketData(p)) => p.receiver_idx,
        };
        let peer = (receiver_idx >> 8) as usize;
        if self.entries.contains_key(&peer) {
            DatagramRoute::Peer(peer)
        } else {
            DatagramRoute::Drop
        }
    }

    /// True when a packet decrypted from `peer` may go to the adapter: it
    /// must come from that peer's virtual IP and be addressed to us, so a
    /// peer cannot pretend to be another device.
    pub fn inbound_allowed(&self, peer: usize, packet: &[u8]) -> bool {
        match (ipv4_addresses(packet), self.entries.get(&peer)) {
            (Some((src, dst)), Some(&(peer_address, _))) => {
                src == peer_address && dst == self.own_address
            }
            _ => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal IPv4 header (no options) with the given addresses.
    pub(crate) fn ipv4_header(src: Ipv4Addr, dst: Ipv4Addr, total_len: u16) -> Vec<u8> {
        let mut p = vec![0u8; IPV4_MIN_HEADER];
        p[0] = 0x45;
        p[2..4].copy_from_slice(&total_len.to_be_bytes());
        p[8] = 64;
        p[9] = 1; // ICMP
        p[12..16].copy_from_slice(&src.octets());
        p[16..20].copy_from_slice(&dst.octets());
        p
    }

    const ME: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
    const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const PHONE: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 3);

    fn table() -> PeerTable {
        PeerTable::new(ME, [(LAPTOP, [2; KEY_LEN]), (PHONE, [3; KEY_LEN])])
    }

    #[test]
    fn reads_ipv4_addresses_only() {
        let p = ipv4_header(ME, LAPTOP, 20);
        assert_eq!(ipv4_addresses(&p), Some((ME, LAPTOP)));
        assert_eq!(ipv4_addresses(&p[..19]), None);
        let mut v6 = vec![0u8; 40];
        v6[0] = 0x60;
        assert_eq!(ipv4_addresses(&v6), None);
        assert_eq!(ipv4_addresses(&[]), None);
    }

    #[test]
    fn picks_the_peer_for_a_destination() {
        let t = table();
        assert_eq!(t.len(), 2);
        assert_eq!(
            t.route_outbound(&ipv4_header(ME, LAPTOP, 20)),
            OutboundRoute::Peer(0)
        );
        assert_eq!(
            t.route_outbound(&ipv4_header(ME, PHONE, 20)),
            OutboundRoute::Peer(1)
        );
    }

    #[test]
    fn drops_unknown_broadcast_and_non_ipv4_destinations() {
        let t = table();
        for dst in [
            Ipv4Addr::new(100, 64, 0, 9),
            Ipv4Addr::new(100, 64, 255, 255),
            Ipv4Addr::new(224, 0, 0, 22),
            ME,
        ] {
            assert_eq!(
                t.route_outbound(&ipv4_header(ME, dst, 20)),
                OutboundRoute::DropNoPeer(dst)
            );
        }
        let mut v6 = vec![0u8; 40];
        v6[0] = 0x60;
        assert_eq!(t.route_outbound(&v6), OutboundRoute::DropNotIpv4);
    }

    #[test]
    fn finds_peers_by_key() {
        let t = table();
        assert_eq!(t.peer_by_key(&[3; KEY_LEN]), Some(1));
        assert_eq!(t.peer_by_key(&[9; KEY_LEN]), None);
    }

    #[test]
    fn routes_datagrams_by_receiver_index() {
        let t = table();
        // A data message (type 4) addressed to session index 0x0000_0105:
        // peer 1, session 5.
        let mut data = vec![0u8; 32];
        data[0] = 4;
        data[4..8].copy_from_slice(&0x0105u32.to_le_bytes());
        assert_eq!(t.route_datagram(&data), DatagramRoute::Peer(1));
        // Same with a peer index we never handed out.
        data[4..8].copy_from_slice(&0x0905u32.to_le_bytes());
        assert_eq!(t.route_datagram(&data), DatagramRoute::Drop);

        let mut init = vec![0u8; 148];
        init[0] = 1;
        assert_eq!(t.route_datagram(&init), DatagramRoute::HandshakeInit);

        assert_eq!(t.route_datagram(b"hello"), DatagramRoute::Drop);
        assert_eq!(t.route_datagram(&[]), DatagramRoute::Drop);
    }

    #[test]
    fn peers_can_be_added_and_removed() {
        let mut t = table();
        assert!(t.remove(0));
        assert!(!t.remove(0));
        assert_eq!(t.len(), 1);
        assert_eq!(
            t.route_outbound(&ipv4_header(ME, LAPTOP, 20)),
            OutboundRoute::DropNoPeer(LAPTOP)
        );
        assert_eq!(t.peer_by_key(&[2; KEY_LEN]), None);
        assert!(!t.inbound_allowed(0, &ipv4_header(LAPTOP, ME, 20)));
        let mut data = vec![0u8; 32];
        data[0] = 4;
        data[4..8].copy_from_slice(&0x0001u32.to_le_bytes());
        assert_eq!(t.route_datagram(&data), DatagramRoute::Drop);

        // The laptop comes back under a new index.
        t.insert(7, LAPTOP, [2; KEY_LEN]);
        assert_eq!(t.peer_by_address(LAPTOP), Some(7));
        assert_eq!(t.peer_by_key(&[2; KEY_LEN]), Some(7));
        data[4..8].copy_from_slice(&0x0701u32.to_le_bytes());
        assert_eq!(t.route_datagram(&data), DatagramRoute::Peer(7));
        assert!(t.inbound_allowed(7, &ipv4_header(LAPTOP, ME, 20)));
        // The phone is untouched.
        assert_eq!(t.peer_by_address(PHONE), Some(1));
    }

    #[test]
    fn only_lets_a_peer_send_from_its_own_address_to_us() {
        let t = table();
        assert!(t.inbound_allowed(0, &ipv4_header(LAPTOP, ME, 20)));
        // The laptop pretending to be the phone.
        assert!(!t.inbound_allowed(0, &ipv4_header(PHONE, ME, 20)));
        // Addressed to someone else.
        assert!(!t.inbound_allowed(0, &ipv4_header(LAPTOP, PHONE, 20)));
        // Unknown peer index.
        assert!(!t.inbound_allowed(5, &ipv4_header(LAPTOP, ME, 20)));
    }
}
