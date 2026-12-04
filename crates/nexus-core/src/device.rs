//! Device records: what the coordinator stores about each device and what
//! every device learns about its peers. Public data only (CLAUDE.md rule 2).

use std::collections::BTreeSet;
use std::fmt;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::identity::PublicKey;

/// The coordinator's id for a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub u64);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What a device may do in the network.
///
/// The default is a guest with no ports: least access (CLAUDE.md rule 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Role {
    /// One of the network owner's own devices: sees every device and may
    /// reach every port.
    Owner,
    /// An invited friend's device: sees only owner devices and may reach
    /// them only on these ports (for example 25565 for Minecraft).
    Guest {
        #[serde(default)]
        ports: BTreeSet<u16>,
    },
}

impl Role {
    /// A guest allowed on the given ports.
    pub fn guest(ports: impl IntoIterator<Item = u16>) -> Self {
        Role::Guest {
            ports: ports.into_iter().collect(),
        }
    }

    /// True for owner devices.
    pub fn is_owner(&self) -> bool {
        matches!(self, Role::Owner)
    }
}

impl Default for Role {
    fn default() -> Self {
        Role::Guest {
            ports: BTreeSet::new(),
        }
    }
}

/// One device in the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    /// Name shown in the app, chosen by the user.
    pub name: String,
    /// WireGuard public key.
    pub public_key: PublicKey,
    /// Address in `100.64.0.0/16`, see [`crate::vip`].
    pub vip: Ipv4Addr,
    pub role: Role,
}

impl Device {
    /// True when the virtual IP is inside the Nexus range.
    pub fn has_valid_vip(&self) -> bool {
        crate::vip::is_device_ip(self.vip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(role: Role) -> Device {
        Device {
            id: DeviceId(7),
            name: "Laptop".into(),
            public_key: PublicKey::from_bytes([9; 32]),
            vip: Ipv4Addr::new(100, 64, 0, 7),
            role,
        }
    }

    #[test]
    fn default_role_is_a_guest_without_ports() {
        assert_eq!(Role::default(), Role::guest([]));
        assert!(!Role::default().is_owner());
    }

    #[test]
    fn device_round_trips_through_toml() {
        for role in [Role::Owner, Role::guest([25565])] {
            let d = device(role);
            let text = toml::to_string(&d).unwrap();
            assert_eq!(toml::from_str::<Device>(&text).unwrap(), d);
        }
    }

    #[test]
    fn guest_without_port_list_has_no_ports() {
        let role: Role = toml::from_str("kind = \"guest\"").unwrap();
        assert_eq!(role, Role::guest([]));
    }

    #[test]
    fn checks_the_virtual_ip() {
        let mut d = device(Role::Owner);
        assert!(d.has_valid_vip());
        d.vip = Ipv4Addr::new(192, 168, 1, 7);
        assert!(!d.has_valid_vip());
    }
}
