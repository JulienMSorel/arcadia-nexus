//! Packet routing decisions, without I/O: which peer gets a packet read
//! from the adapter, which peer a UDP datagram belongs to, and whether a
//! decrypted packet may be written to the adapter.

use std::collections::HashMap;
use std::net::Ipv4Addr;

use boringtun::noise::{Packet, Tunn};

use crate::keys::KEY_LEN;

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

/// The peers of one device, by virtual IP and by public key.
#[derive(Debug, Clone)]
pub struct PeerTable {
    own_address: Ipv4Addr,
    addresses: Vec<Ipv4Addr>,
    by_address: HashMap<Ipv4Addr, usize>,
    by_key: HashMap<[u8; KEY_LEN], usize>,
}

impl PeerTable {
    /// `peers` in config order: (virtual IP, public key). The position is
    /// the peer index used everywhere else.
    pub fn new(
        own_address: Ipv4Addr,
        peers: impl IntoIterator<Item = (Ipv4Addr, [u8; KEY_LEN])>,
    ) -> Self {
        let mut table = PeerTable {
            own_address,
            addresses: Vec::new(),
            by_address: HashMap::new(),
            by_key: HashMap::new(),
        };
        for (i, (address, key)) in peers.into_iter().enumerate() {
            table.addresses.push(address);
            table.by_address.insert(address, i);
            table.by_key.insert(key, i);
        }
        table
    }

    pub fn len(&self) -> usize {
        self.addresses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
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
        if peer < self.len() {
            DatagramRoute::Peer(peer)
        } else {
            DatagramRoute::Drop
        }
    }

    /// True when a packet decrypted from `peer` may go to the adapter: it
    /// must come from that peer's virtual IP and be addressed to us, so a
    /// peer cannot pretend to be another device.
    pub fn inbound_allowed(&self, peer: usize, packet: &[u8]) -> bool {
        match (ipv4_addresses(packet), self.addresses.get(peer)) {
            (Some((src, dst)), Some(&peer_address)) => {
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
