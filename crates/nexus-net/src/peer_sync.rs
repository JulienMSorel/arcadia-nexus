//! Keeping the engine's peers in step with the coordinator, without I/O:
//! [`diff`] compares the peers the engine has with the list the
//! coordinator just sent and returns the smallest set of changes, so peers
//! that did not change keep their WireGuard sessions.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};

use nexus_core::identity::PublicKey;

use crate::engine::PeerSpec;

/// One change to the engine's peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerChange {
    /// A peer the engine does not have yet (or one replaced because its
    /// virtual IP, keepalive or device id changed).
    Add(PeerSpec),
    /// A peer the coordinator no longer lists.
    Remove {
        public_key: PublicKey,
        address: Ipv4Addr,
    },
    /// The coordinator reports a new endpoint for a known peer.
    SetEndpoint {
        public_key: PublicKey,
        endpoint: SocketAddr,
    },
}

/// The changes that turn `current` (the engine's peers with the endpoints
/// last announced for them) into `desired` (the coordinator's list).
///
/// Peers are matched by public key, since a WireGuard session belongs to a
/// key. Removals come first, so a virtual IP freed by one peer can go to
/// another in the same round. A peer whose endpoint is now unknown keeps
/// the one it had. `desired` must not repeat keys or addresses (see
/// [`crate::agent::desired_peers`]).
pub fn diff(current: &[PeerSpec], desired: &[PeerSpec]) -> Vec<PeerChange> {
    let wanted: HashMap<PublicKey, &PeerSpec> = desired.iter().map(|p| (p.public_key, p)).collect();
    let have: HashMap<PublicKey, &PeerSpec> = current.iter().map(|p| (p.public_key, p)).collect();

    let mut removes = Vec::new();
    let mut replaced = HashSet::new();
    for peer in current {
        match wanted.get(&peer.public_key) {
            None => removes.push(PeerChange::Remove {
                public_key: peer.public_key,
                address: peer.address,
            }),
            Some(new)
                if new.address != peer.address
                    || new.persistent_keepalive != peer.persistent_keepalive
                    || new.device_id != peer.device_id =>
            {
                removes.push(PeerChange::Remove {
                    public_key: peer.public_key,
                    address: peer.address,
                });
                replaced.insert(peer.public_key);
            }
            Some(_) => {}
        }
    }

    let mut rest = Vec::new();
    for peer in desired {
        match have.get(&peer.public_key) {
            Some(_) if replaced.contains(&peer.public_key) => {
                rest.push(PeerChange::Add(peer.clone()));
            }
            Some(old) => {
                if let Some(endpoint) = peer.endpoint {
                    if old.endpoint != Some(endpoint) {
                        rest.push(PeerChange::SetEndpoint {
                            public_key: peer.public_key,
                            endpoint,
                        });
                    }
                }
            }
            None => rest.push(PeerChange::Add(peer.clone())),
        }
    }
    removes.extend(rest);
    removes
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::device::DeviceId;
    use nexus_core::identity::PrivateKey;

    fn key(n: u8) -> PublicKey {
        PrivateKey::from_bytes([n; 32]).public_key()
    }

    fn spec(n: u8, endpoint: Option<&str>) -> PeerSpec {
        PeerSpec {
            public_key: key(n),
            address: Ipv4Addr::new(100, 64, 0, n),
            endpoint: endpoint.map(|e| e.parse().unwrap()),
            persistent_keepalive: Some(25),
            device_id: Some(DeviceId(u64::from(n))),
        }
    }

    #[test]
    fn nothing_changes_for_the_same_list() {
        let peers = vec![spec(1, Some("203.0.113.1:41641")), spec(2, None)];
        assert_eq!(diff(&peers, &peers), []);
        assert_eq!(diff(&[], &[]), []);
    }

    #[test]
    fn adds_new_and_removes_missing_peers() {
        let current = vec![spec(1, None), spec(2, None)];
        let desired = vec![spec(2, None), spec(3, Some("203.0.113.3:41641"))];
        assert_eq!(
            diff(&current, &desired),
            vec![
                PeerChange::Remove {
                    public_key: key(1),
                    address: Ipv4Addr::new(100, 64, 0, 1)
                },
                PeerChange::Add(spec(3, Some("203.0.113.3:41641"))),
            ]
        );
        assert_eq!(
            diff(&[], &desired),
            vec![
                PeerChange::Add(spec(2, None)),
                PeerChange::Add(spec(3, Some("203.0.113.3:41641")))
            ]
        );
    }

    #[test]
    fn reports_new_endpoints_but_keeps_known_ones_when_unknown() {
        let current = vec![spec(1, Some("203.0.113.1:41641")), spec(2, None)];
        let desired = vec![
            spec(1, Some("198.51.100.1:5000")),
            spec(2, Some("198.51.100.2:41641")),
        ];
        assert_eq!(
            diff(&current, &desired),
            vec![
                PeerChange::SetEndpoint {
                    public_key: key(1),
                    endpoint: "198.51.100.1:5000".parse().unwrap()
                },
                PeerChange::SetEndpoint {
                    public_key: key(2),
                    endpoint: "198.51.100.2:41641".parse().unwrap()
                },
            ]
        );
        // The coordinator forgot the endpoint: keep ours, no change.
        let desired = vec![spec(1, None), spec(2, None)];
        assert_eq!(diff(&current, &desired), []);
    }

    #[test]
    fn a_new_virtual_ip_keepalive_or_device_id_replaces_the_peer() {
        let current = vec![spec(1, Some("203.0.113.1:41641"))];
        let mut moved = spec(1, Some("203.0.113.1:41641"));
        moved.address = Ipv4Addr::new(100, 64, 0, 9);
        assert_eq!(
            diff(&current, std::slice::from_ref(&moved)),
            vec![
                PeerChange::Remove {
                    public_key: key(1),
                    address: Ipv4Addr::new(100, 64, 0, 1)
                },
                PeerChange::Add(moved),
            ]
        );
        let mut quiet = spec(1, Some("203.0.113.1:41641"));
        quiet.persistent_keepalive = None;
        assert_eq!(diff(&current, std::slice::from_ref(&quiet)).len(), 2);
        let mut renumbered = spec(1, Some("203.0.113.1:41641"));
        renumbered.device_id = Some(DeviceId(9));
        assert_eq!(diff(&current, std::slice::from_ref(&renumbered)).len(), 2);
    }

    #[test]
    fn removals_come_before_additions() {
        // Device 1 left and a new device got its virtual IP.
        let current = vec![spec(1, None)];
        let mut newcomer = spec(7, None);
        newcomer.address = Ipv4Addr::new(100, 64, 0, 1);
        let changes = diff(&current, std::slice::from_ref(&newcomer));
        assert!(matches!(changes[0], PeerChange::Remove { .. }));
        assert_eq!(changes[1], PeerChange::Add(newcomer));
    }
}
