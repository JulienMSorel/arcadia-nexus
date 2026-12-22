//! Which devices the explorer may connect to, from `status.json`: the
//! owner's own other devices, at their virtual IPs, and only while this
//! device's own virtual IP is known (every connection starts from it, so
//! nothing goes out when the tunnel is down).

use std::net::{Ipv4Addr, SocketAddrV4};

use nexus_core::device::{DeviceId, Role};
use nexus_core::files::DEFAULT_PORT;

use super::names;
use super::worker::Host;
use crate::i18n::Texts;
use crate::status::{PathKind, StatusFile};
use crate::view::{device_groups, relative_time, Dot, Presence};

/// One of the owner's other devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: DeviceId,
    pub name: String,
    pub addr: SocketAddrV4,
    pub online: bool,
    /// Direct or relay, while online.
    pub path: Option<PathKind>,
    /// Last handshake (Unix seconds).
    pub seen: Option<u64>,
}

/// Everything the explorer may talk to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    /// This device's virtual IP.
    pub me: Ipv4Addr,
    /// By name.
    pub peers: Vec<Peer>,
}

/// Inside 100.64.0.0/16, the private network.
fn is_virtual(ip: Ipv4Addr) -> bool {
    ip.octets()[..2] == [100, 64]
}

/// `None`: no connection may be made (this device's IP is not known, or it
/// is not one of the owner's). Devices of guests, and those whose role is
/// not known, are left out.
pub fn network(status: Option<&StatusFile>, is_owner: bool, now: u64) -> Option<Network> {
    let status = status.filter(|_| is_owner)?;
    let me = status.this_device.as_ref()?;
    if !is_virtual(me.virtual_ip) {
        return None;
    }
    let peers = device_groups(status, now)
        .into_iter()
        .flat_map(|g| g.rows)
        .filter(|r| !r.is_this() && r.role == Some(Role::Owner))
        .filter(|r| is_virtual(r.virtual_ip) && r.virtual_ip != me.virtual_ip)
        .map(|r| Peer {
            id: r.device_id,
            addr: SocketAddrV4::new(r.virtual_ip, DEFAULT_PORT),
            online: r.presence == Presence::Online,
            path: r.path,
            seen: r.last_handshake,
            name: r.name,
        })
        .collect();
    Some(Network {
        me: me.virtual_ip,
        peers,
    })
}

impl Network {
    pub fn peer(&self, id: DeviceId) -> Option<&Peer> {
        self.peers.iter().find(|p| p.id == id)
    }

    /// Where to connect for a device, and from where.
    pub fn host(&self, id: DeviceId) -> Option<Host> {
        self.peer(id).map(|p| Host {
            addr: p.addr,
            local: self.me,
        })
    }
}

/// The dot and the note next to a device: "directo", "por relay", "visto
/// hace 2 h".
pub fn peer_note(t: &Texts, peer: &Peer, now: u64) -> (Dot, String) {
    if !peer.online {
        let text = match peer.seen {
            Some(at) => t.tf(
                "files.explore.seen",
                &[("when", &relative_time(t, now.saturating_sub(at)))],
            ),
            None => t.t("files.explore.offline"),
        };
        return (Dot::Offline, text);
    }
    let key = match peer.path {
        Some(PathKind::Relay) => "files.explore.relay",
        Some(PathKind::Direct) => "files.explore.direct",
        None => "files.explore.online",
    };
    (Dot::Ok, t.t(key))
}

/// A device's name for the screen.
pub fn shown_name(network: Option<&Network>, id: DeviceId) -> String {
    network
        .and_then(|n| n.peer(id))
        .map(|p| names::short(&p.name, 40))
        .unwrap_or_else(|| "—".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    const NOW: u64 = 1_000_000;

    fn status(me: &str, peers: &[(u64, &str, &str, u64)]) -> StatusFile {
        let peers: Vec<String> = peers
            .iter()
            .map(|(id, ip, role, ago)| {
                format!(
                    r#"{{"device_id": {id}, "name": "d{id}", "virtual_ip": "{ip}", "role": {role},
                        "path": "relay", "last_handshake": {}}}"#,
                    NOW - ago
                )
            })
            .collect();
        StatusFile::parse(&format!(
            r#"{{"updated": {NOW}, "this_device": {{"device_id": 1, "name": "PC",
                "virtual_ip": "{me}", "role": {{"kind": "owner"}}}}, "peers": [{}]}}"#,
            peers.join(",")
        ))
        .unwrap()
    }

    const OWNER: &str = r#"{"kind": "owner"}"#;
    const GUEST: &str = r#"{"kind": "guest", "access": []}"#;

    #[test]
    fn only_the_owners_other_devices_at_their_virtual_ips() {
        let s = status(
            "100.64.0.1",
            &[
                (3, "100.64.0.3", OWNER, 4000),
                (2, "100.64.0.2", OWNER, 20),
                (4, "100.64.0.4", GUEST, 20),
                (5, "100.64.0.5", "null", 20),
                (6, "192.168.1.5", OWNER, 20),
                (7, "100.64.0.1", OWNER, 20),
            ],
        );
        let n = network(Some(&s), true, NOW).unwrap();
        assert_eq!(n.me, Ipv4Addr::new(100, 64, 0, 1));
        let ids: Vec<u64> = n.peers.iter().map(|p| p.id.0).collect();
        assert_eq!(ids, [2, 3]);
        assert_eq!(n.peers[0].addr.to_string(), "100.64.0.2:41642");
        assert!(n.peers[0].online && !n.peers[1].online);
        assert_eq!(
            n.host(DeviceId(2)),
            Some(Host {
                addr: "100.64.0.2:41642".parse().unwrap(),
                local: Ipv4Addr::new(100, 64, 0, 1),
            })
        );
        assert_eq!(n.host(DeviceId(4)), None);
    }

    #[test]
    fn no_own_address_or_no_owner_means_no_connection() {
        let s = status("100.64.0.1", &[(2, "100.64.0.2", OWNER, 20)]);
        assert_eq!(network(None, true, NOW), None);
        assert_eq!(network(Some(&s), false, NOW), None);
        let mut unknown = s.clone();
        unknown.this_device = None;
        assert_eq!(network(Some(&unknown), true, NOW), None);
        assert_eq!(network(Some(&status("10.0.0.1", &[])), true, NOW), None);
        // The service stopped: everything is offline.
        let n = network(Some(&s), true, NOW + 10_000).unwrap();
        assert!(!n.peers[0].online);
    }

    #[test]
    fn the_note_says_how_it_is_reached() {
        let t = Texts::new(Lang::Es);
        let mut p = Peer {
            id: DeviceId(2),
            name: "Laptop".into(),
            addr: "100.64.0.2:41642".parse().unwrap(),
            online: true,
            path: Some(PathKind::Direct),
            seen: Some(NOW - 7200),
        };
        assert_eq!(peer_note(&t, &p, NOW), (Dot::Ok, "directo".into()));
        p.path = Some(PathKind::Relay);
        assert_eq!(peer_note(&t, &p, NOW), (Dot::Ok, "por relay".into()));
        p.online = false;
        assert_eq!(
            peer_note(&t, &p, NOW),
            (Dot::Offline, "visto hace 2 h".into())
        );
        p.seen = None;
        assert_eq!(
            peer_note(&t, &p, NOW),
            (Dot::Offline, "sin conexión".into())
        );
    }
}
