//! Who may see and reach whom. Pure functions over [`Device`] records, used
//! by the coordinator (which peers to hand out) and by each device's
//! services (which connections to accept).
//!
//! - An owner device sees every device and may reach every port.
//! - A guest sees only owner devices (never other guests) and may reach
//!   them only on the ports in its list.
//! - Anything not allowed above is denied (CLAUDE.md rule 3).

use crate::device::{Device, Role};

/// May `from` see `to` in its peer list? A device never lists itself.
pub fn may_see(from: &Device, to: &Device) -> bool {
    if from.id == to.id {
        return false;
    }
    match from.role {
        Role::Owner => true,
        Role::Guest { .. } => to.role.is_owner(),
    }
}

/// May `from` open a connection to `to` on `port` (TCP or UDP)?
pub fn may_reach(from: &Device, to: &Device, port: u16) -> bool {
    if !may_see(from, to) {
        return false;
    }
    match &from.role {
        Role::Owner => true,
        Role::Guest { ports } => ports.contains(&port),
    }
}

/// The peers `me` may see, in the order given.
pub fn visible_peers<'a>(me: &'a Device, all: &'a [Device]) -> impl Iterator<Item = &'a Device> {
    all.iter().filter(move |other| may_see(me, other))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceId;
    use crate::identity::PublicKey;
    use std::net::Ipv4Addr;

    fn device(id: u64, role: Role) -> Device {
        Device {
            id: DeviceId(id),
            name: format!("device {id}"),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            vip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
        }
    }

    fn network() -> Vec<Device> {
        vec![
            device(1, Role::Owner),          // PC
            device(2, Role::Owner),          // laptop
            device(3, Role::guest([25565])), // friend with Minecraft
            device(4, Role::guest([])),      // friend with nothing shared
        ]
    }

    #[test]
    fn owner_sees_every_other_device() {
        let net = network();
        let ids: Vec<_> = visible_peers(&net[0], &net).map(|d| d.id.0).collect();
        assert_eq!(ids, [2, 3, 4]);
    }

    #[test]
    fn owner_reaches_every_port_on_every_device() {
        let net = network();
        for port in [1, 22, 445, 25565, 65535] {
            assert!(may_reach(&net[0], &net[1], port));
            assert!(may_reach(&net[0], &net[2], port));
            assert!(may_reach(&net[1], &net[3], port));
        }
    }

    #[test]
    fn guest_sees_only_owner_devices() {
        let net = network();
        let ids: Vec<_> = visible_peers(&net[2], &net).map(|d| d.id.0).collect();
        assert_eq!(ids, [1, 2]);
        assert!(!may_see(&net[2], &net[3]));
        assert!(!may_see(&net[3], &net[2]));
    }

    #[test]
    fn guest_reaches_owners_only_on_its_ports() {
        let net = network();
        let guest = &net[2];
        assert!(may_reach(guest, &net[0], 25565));
        assert!(may_reach(guest, &net[1], 25565));
        assert!(!may_reach(guest, &net[0], 25566));
        assert!(!may_reach(guest, &net[0], 22));
        assert!(!may_reach(guest, &net[0], 445));
    }

    #[test]
    fn guest_never_reaches_another_guest_even_on_its_ports() {
        let net = network();
        assert!(!may_reach(&net[2], &net[3], 25565));
        let other = device(5, Role::guest([25565]));
        assert!(!may_reach(&net[2], &other, 25565));
    }

    #[test]
    fn guest_without_ports_reaches_nothing() {
        let net = network();
        for port in [1, 22, 25565, 65535] {
            assert!(!may_reach(&net[3], &net[0], port));
        }
        // ...but still sees the owner devices.
        assert_eq!(visible_peers(&net[3], &net).count(), 2);
    }

    #[test]
    fn default_role_has_least_access() {
        let net = network();
        let newcomer = device(9, Role::default());
        assert!(!may_reach(&newcomer, &net[0], 25565));
        assert!(!may_see(&newcomer, &net[2]));
    }

    #[test]
    fn a_device_does_not_list_itself() {
        let net = network();
        assert!(!may_see(&net[0], &net[0]));
        assert!(!may_reach(&net[0], &net[0], 25565));
    }
}
