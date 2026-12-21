//! Coordinator-side request checks. The wire types, roles and who-sees-whom
//! rules live in `nexus-core` ([`nexus_core::proto`],
//! [`nexus_core::device`], [`nexus_core::permissions`]); this module keeps
//! only what is specific to the coordinator: device names, reported
//! endpoints and the port lists of the command line and the database.
//!
//! No I/O here.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};

use nexus_core::device::{GuestAccess, Role};
use nexus_core::proto::ErrorCode;

/// Longest device name accepted, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// Most ports a guest invite may list per owner device.
pub const MAX_GUEST_PORTS: usize = 32;

/// Checks a device name: 1 to [`MAX_NAME_CHARS`] characters after
/// trimming, no control characters. Returns the trimmed name.
pub fn validate_name(name: &str) -> Result<String, ErrorCode> {
    let name = name.trim();
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(ErrorCode::InvalidName);
    }
    Ok(name.to_string())
}

/// Checks a reported WireGuard endpoint (`ip:port`): port not 0, address
/// not unspecified, multicast or broadcast.
pub fn validate_endpoint(endpoint: &str) -> Result<SocketAddr, ErrorCode> {
    let addr: SocketAddr = endpoint
        .trim()
        .parse()
        .map_err(|_| ErrorCode::InvalidEndpoint)?;
    let addr = canonical_addr(addr);
    let bad_ip = match addr.ip() {
        IpAddr::V4(ip) => ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unspecified() || ip.is_multicast(),
    };
    if addr.port() == 0 || bad_ip {
        return Err(ErrorCode::InvalidEndpoint);
    }
    Ok(addr)
}

/// Turns an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) into plain IPv4,
/// so dual-stack listeners report the address clients expect.
pub fn canonical_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), addr.port()),
            None => addr,
        },
        IpAddr::V4(_) => addr,
    }
}

/// Checks the role of an invite asked for over the API: a guest needs at
/// least one port, no port 0, and at most [`MAX_GUEST_PORTS`] per owner
/// device. Whether the devices exist and are owner devices is checked
/// by the store.
pub fn check_invite_role(role: &Role) -> Result<(), ErrorCode> {
    match role {
        Role::Owner => Ok(()),
        Role::Guest { access } => check_guest_access(access),
    }
}

/// Checks a guest's ports per owner device (a guest invite, or
/// `PUT /v1/devices/{id}/access`): at least one port overall, no port 0,
/// at most [`MAX_GUEST_PORTS`] per owner device. Whether the devices exist
/// and are owner devices is checked by the store.
pub fn check_guest_access(access: &GuestAccess) -> Result<(), ErrorCode> {
    let ports_ok = access
        .values()
        .all(|p| p.len() <= MAX_GUEST_PORTS && !p.contains(&0));
    if ports_ok && access.values().any(|p| !p.is_empty()) {
        Ok(())
    } else {
        Err(ErrorCode::InvalidAccess)
    }
}

/// Ports as stored in the database and printed: `"25565,25566"`.
pub fn ports_to_text<'a>(ports: impl IntoIterator<Item = &'a u16>) -> String {
    ports
        .into_iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Parses a comma-separated port list (`"25565, 25566"`). Ports must be
/// 1..=65535 and at most [`MAX_GUEST_PORTS`]; duplicates are removed. An
/// empty string gives an empty set.
pub fn parse_ports(text: &str) -> Option<BTreeSet<u16>> {
    let mut ports = BTreeSet::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let port: u16 = part.parse().ok()?;
        if port == 0 {
            return None;
        }
        ports.insert(port);
    }
    (ports.len() <= MAX_GUEST_PORTS).then_some(ports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(
            validate_name("  Laptop de Greg ").unwrap(),
            "Laptop de Greg"
        );
        assert!(validate_name("   ").is_err());
        assert!(validate_name("bad\nname").is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(validate_name(&"ñ".repeat(MAX_NAME_CHARS)).is_ok());
    }

    #[test]
    fn endpoints_need_a_real_address_and_port() {
        assert_eq!(
            validate_endpoint("203.0.113.7:41641").unwrap(),
            "203.0.113.7:41641".parse().unwrap()
        );
        assert!(validate_endpoint("[2001:db8::1]:41641").is_ok());
        assert_eq!(
            validate_endpoint("[::ffff:192.168.1.20]:41641").unwrap(),
            "192.168.1.20:41641".parse().unwrap()
        );
        assert!(validate_endpoint("203.0.113.7:0").is_err());
        assert!(validate_endpoint("0.0.0.0:41641").is_err());
        assert!(validate_endpoint("255.255.255.255:41641").is_err());
        assert!(validate_endpoint("224.0.0.1:41641").is_err());
        assert!(validate_endpoint("[::]:41641").is_err());
        assert!(validate_endpoint("example.duckdns.org:41641").is_err());
    }

    #[test]
    fn invite_roles_need_sane_ports() {
        use nexus_core::device::DeviceId;
        let pc = DeviceId(1);
        assert_eq!(check_invite_role(&Role::Owner), Ok(()));
        assert_eq!(check_invite_role(&Role::guest([(pc, [25565])])), Ok(()));
        for bad in [
            Role::default(),
            Role::guest([(pc, Vec::<u16>::new())]),
            Role::guest([(pc, [0])]),
            Role::guest([(pc, (1..=33).collect::<Vec<u16>>())]),
        ] {
            assert_eq!(
                check_invite_role(&bad),
                Err(ErrorCode::InvalidAccess),
                "{bad:?}"
            );
            if let Role::Guest { access } = &bad {
                assert_eq!(check_guest_access(access), Err(ErrorCode::InvalidAccess));
            }
        }
        // An empty entry next to one with ports is fine.
        let mixed = GuestAccess::from([(pc, BTreeSet::new()), (DeviceId(2), [25565].into())]);
        assert_eq!(check_guest_access(&mixed), Ok(()));
    }

    #[test]
    fn ports_parse_sort_and_dedup() {
        let set = |v: &[u16]| v.iter().copied().collect::<BTreeSet<u16>>();
        assert_eq!(parse_ports("25565").unwrap(), set(&[25565]));
        assert_eq!(
            parse_ports("25566, 25565,25565").unwrap(),
            set(&[25565, 25566])
        );
        assert_eq!(parse_ports("").unwrap(), set(&[]));
        assert!(parse_ports("0").is_none());
        assert!(parse_ports("70000").is_none());
        assert!(parse_ports("abc").is_none());
        let many = (1..=40)
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_ports(&many).is_none());
        assert_eq!(ports_to_text(&set(&[25566, 25565])), "25565,25566");
        assert_eq!(parse_ports(&ports_to_text(&[1, 2])).unwrap(), set(&[1, 2]));
    }
}
