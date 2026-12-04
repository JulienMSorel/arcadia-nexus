//! Device records: what the coordinator stores about each device and what
//! every device learns about its peers. Public data only (CLAUDE.md rule 2).

use std::collections::{BTreeMap, BTreeSet};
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

/// Ports a guest may reach, per owner device.
pub type GuestAccess = BTreeMap<DeviceId, BTreeSet<u16>>;

/// What a device may do in the network.
///
/// The default is a guest with no access: least access (CLAUDE.md rule 3).
///
/// In TOML or JSON a guest's access is a list of `{ device, ports }`
/// entries, so device ids stay numbers:
///
/// ```toml
/// kind = "guest"
/// [[access]]
/// device = 1
/// ports = [25565]
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Role {
    /// One of the network owner's own devices: sees every device and may
    /// reach every port.
    Owner,
    /// An invited friend's device: sees only the owner devices listed in
    /// `access` and reaches each one only on its ports (for example the PC
    /// on 25565 for Minecraft).
    Guest {
        #[serde(default, with = "access_list")]
        access: GuestAccess,
    },
}

impl Role {
    /// A guest allowed on the given ports of the given owner devices.
    /// Entries for the same device are merged.
    pub fn guest<P>(access: impl IntoIterator<Item = (DeviceId, P)>) -> Self
    where
        P: IntoIterator<Item = u16>,
    {
        let mut map = GuestAccess::new();
        for (device, ports) in access {
            map.entry(device).or_default().extend(ports);
        }
        Role::Guest { access: map }
    }

    /// True for owner devices.
    pub fn is_owner(&self) -> bool {
        matches!(self, Role::Owner)
    }
}

impl Default for Role {
    fn default() -> Self {
        Role::Guest {
            access: GuestAccess::new(),
        }
    }
}

/// Serde shape of [`GuestAccess`]: a list of `{ device, ports }` entries
/// (TOML keys must be strings; a list keeps ids as numbers in every format).
mod access_list {
    use super::{BTreeSet, DeviceId, GuestAccess};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Entry {
        device: DeviceId,
        #[serde(default)]
        ports: BTreeSet<u16>,
    }

    pub fn serialize<S: Serializer>(access: &GuestAccess, s: S) -> Result<S::Ok, S::Error> {
        let entries: Vec<Entry> = access
            .iter()
            .map(|(device, ports)| Entry {
                device: *device,
                ports: ports.clone(),
            })
            .collect();
        entries.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<GuestAccess, D::Error> {
        let mut access = GuestAccess::new();
        for entry in Vec::<Entry>::deserialize(d)? {
            access.entry(entry.device).or_default().extend(entry.ports);
        }
        Ok(access)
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

    fn no_access() -> Role {
        Role::guest(Vec::<(DeviceId, Vec<u16>)>::new())
    }

    fn minecraft_guest() -> Role {
        Role::guest([(DeviceId(1), vec![25565]), (DeviceId(2), vec![80, 443])])
    }

    #[test]
    fn default_role_is_a_guest_without_access() {
        assert_eq!(Role::default(), no_access());
        assert!(!Role::default().is_owner());
    }

    #[test]
    fn guest_constructor_merges_entries_per_device() {
        let role = Role::guest([(DeviceId(1), vec![25565]), (DeviceId(1), vec![25575])]);
        let Role::Guest { access } = role else {
            panic!("not a guest")
        };
        assert_eq!(access.len(), 1);
        assert_eq!(access[&DeviceId(1)], BTreeSet::from([25565, 25575]));
    }

    #[test]
    fn device_round_trips_through_toml() {
        for role in [Role::Owner, no_access(), minecraft_guest()] {
            let d = device(role);
            let text = toml::to_string(&d).unwrap();
            assert_eq!(toml::from_str::<Device>(&text).unwrap(), d);
        }
    }

    #[test]
    fn guest_role_reads_as_a_list_of_devices_and_ports() {
        let text = "kind = \"guest\"\n\
                    [[access]]\n\
                    device = 1\n\
                    ports = [25565]\n\
                    [[access]]\n\
                    device = 2\n\
                    ports = [443, 80]\n";
        let role: Role = toml::from_str(text).unwrap();
        assert_eq!(role, minecraft_guest());
        let written = toml::to_string(&role).unwrap();
        assert!(written.contains("device = 1"), "{written}");
        assert_eq!(toml::from_str::<Role>(&written).unwrap(), role);
    }

    #[test]
    fn role_round_trips_through_json() {
        for role in [Role::Owner, no_access(), minecraft_guest()] {
            let text = serde_json::to_string(&role).unwrap();
            assert_eq!(serde_json::from_str::<Role>(&text).unwrap(), role);
        }
        assert_eq!(
            serde_json::to_string(&Role::guest([(DeviceId(1), [25565])])).unwrap(),
            r#"{"kind":"guest","access":[{"device":1,"ports":[25565]}]}"#
        );
    }

    #[test]
    fn guest_without_access_list_has_no_access() {
        let role: Role = toml::from_str("kind = \"guest\"").unwrap();
        assert_eq!(role, no_access());
    }

    #[test]
    fn checks_the_virtual_ip() {
        let mut d = device(Role::Owner);
        assert!(d.has_valid_vip());
        d.vip = Ipv4Addr::new(192, 168, 1, 7);
        assert!(!d.has_valid_vip());
    }
}
