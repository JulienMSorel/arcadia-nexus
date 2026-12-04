//! Virtual IPs: every device gets one address in `100.64.0.0/16`, part of
//! the shared address space (RFC 6598) that home networks do not use.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;

/// First address handed out. `100.64.0.1` is the coordinator's own device.
pub const FIRST: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
/// Last address handed out (`.255` of each `/24` is skipped).
pub const LAST: Ipv4Addr = Ipv4Addr::new(100, 64, 255, 254);

/// True when `ip` is a valid device address in the Nexus range.
pub fn is_device_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && o[1] == 64 && o[3] != 0 && o[3] != 255
}

/// The lowest free device address, or `None` when the range is full.
pub fn next_free(used: &BTreeSet<Ipv4Addr>) -> Option<Ipv4Addr> {
    let (first, last) = (u32::from(FIRST), u32::from(LAST));
    (first..=last)
        .map(Ipv4Addr::from)
        .find(|ip| is_device_ip(*ip) && !used.contains(ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_free_is_dot_one() {
        assert_eq!(next_free(&BTreeSet::new()), Some(FIRST));
    }

    #[test]
    fn skips_used_and_broadcast_like_addresses() {
        let used: BTreeSet<_> = (1..=254).map(|n| Ipv4Addr::new(100, 64, 0, n)).collect();
        assert_eq!(next_free(&used), Some(Ipv4Addr::new(100, 64, 1, 1)));
    }

    #[test]
    fn rejects_addresses_outside_the_range() {
        assert!(!is_device_ip(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_device_ip(Ipv4Addr::new(100, 64, 3, 0)));
        assert!(is_device_ip(Ipv4Addr::new(100, 64, 3, 7)));
    }
}
