//! Who may see and reach whom. Pure functions over [`Device`] records, used
//! by the coordinator (which peers to hand out) and by each device's
//! services (which connections to accept).
//!
//! - An owner device sees every device and may reach every port.
//! - A guest sees only the owner devices it has ports on (never other
//!   guests, never owner devices it has no ports on) and reaches each one
//!   only on that device's ports.
//! - Anything not allowed above is denied (CLAUDE.md rule 3).

use std::collections::BTreeSet;

use crate::device::{Device, Role};

/// The ports guest `from` has on `to`, when `to` is an owner device.
fn guest_ports<'a>(from: &'a Device, to: &Device) -> Option<&'a BTreeSet<u16>> {
    match &from.role {
        Role::Guest { access } if to.role.is_owner() => access.get(&to.id),
        _ => None,
    }
}

/// May `from` see `to` in its peer list? A device never lists itself.
pub fn may_see(from: &Device, to: &Device) -> bool {
    if from.id == to.id {
        return false;
    }
    match from.role {
        Role::Owner => true,
        Role::Guest { .. } => guest_ports(from, to).is_some_and(|ports| !ports.is_empty()),
    }
}

/// May `from` open a connection to `to` on `port` (TCP or UDP)?
pub fn may_reach(from: &Device, to: &Device, port: u16) -> bool {
    if !may_see(from, to) {
        return false;
    }
    match from.role {
        Role::Owner => true,
        Role::Guest { .. } => guest_ports(from, to).is_some_and(|ports| ports.contains(&port)),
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

    const PC: DeviceId = DeviceId(1);
    const LAPTOP: DeviceId = DeviceId(2);

    fn network() -> Vec<Device> {
        vec![
            device(1, Role::Owner), // PC
            device(2, Role::Owner), // laptop
            // Friend with Minecraft on the PC only.
            device(3, Role::guest([(PC, [25565])])),
            // Friend with nothing shared.
            device(4, Role::default()),
            // Friend with an empty entry for the laptop.
            device(5, Role::guest([(LAPTOP, [])])),
        ]
    }

    #[test]
    fn owner_sees_every_other_device() {
        let net = network();
        let ids: Vec<_> = visible_peers(&net[0], &net).map(|d| d.id.0).collect();
        assert_eq!(ids, [2, 3, 4, 5]);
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
    fn guest_sees_only_owner_devices_it_has_ports_on() {
        let net = network();
        let ids: Vec<_> = visible_peers(&net[2], &net).map(|d| d.id.0).collect();
        assert_eq!(ids, [1]);
        assert!(!may_see(&net[2], &net[1]), "laptop must stay hidden");
    }

    #[test]
    fn guest_reaches_only_the_ports_of_that_owner_device() {
        let net = network();
        let (pc, laptop, guest) = (&net[0], &net[1], &net[2]);
        assert!(may_reach(guest, pc, 25565));
        assert!(!may_reach(guest, laptop, 25565));
        assert!(!may_reach(guest, pc, 25566));
        assert!(!may_reach(guest, pc, 22));
        assert!(!may_reach(guest, pc, 445));
    }

    #[test]
    fn guest_ports_differ_per_owner_device() {
        let net = network();
        let guest = device(6, Role::guest([(PC, vec![25565]), (LAPTOP, vec![8080])]));
        assert!(may_reach(&guest, &net[0], 25565));
        assert!(!may_reach(&guest, &net[0], 8080));
        assert!(may_reach(&guest, &net[1], 8080));
        assert!(!may_reach(&guest, &net[1], 25565));
        assert_eq!(visible_peers(&guest, &net).count(), 2);
    }

    #[test]
    fn guest_never_sees_or_reaches_another_guest() {
        let net = network();
        assert!(!may_see(&net[2], &net[3]));
        assert!(!may_see(&net[3], &net[2]));
        // Even an access entry naming a guest device gives nothing.
        let sneaky = device(7, Role::guest([(DeviceId(3), [25565])]));
        assert!(!may_see(&sneaky, &net[2]));
        assert!(!may_reach(&sneaky, &net[2], 25565));
    }

    #[test]
    fn guest_without_ports_sees_and_reaches_nothing() {
        let net = network();
        for guest in [&net[3], &net[4]] {
            assert_eq!(visible_peers(guest, &net).count(), 0);
            for port in [1, 22, 25565, 65535] {
                assert!(!may_reach(guest, &net[0], port));
                assert!(!may_reach(guest, &net[1], port));
            }
        }
    }

    #[test]
    fn default_role_has_least_access() {
        let net = network();
        let newcomer = device(9, Role::default());
        assert!(!may_reach(&newcomer, &net[0], 25565));
        assert!(!may_see(&newcomer, &net[0]));
        assert!(!may_see(&newcomer, &net[2]));
    }

    #[test]
    fn a_device_does_not_list_itself() {
        let net = network();
        assert!(!may_see(&net[0], &net[0]));
        assert!(!may_reach(&net[0], &net[0], 25565));
    }
}
