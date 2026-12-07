//! The coordinator host as the internet sees it, pure part: what the
//! DuckDNS updater and the port check remember (stored as JSON records in
//! the database), when they run next, which UDP evidence counts, and the
//! [`ServerStatus`] owner devices get from `GET /v1/server`. No I/O; time
//! comes in as Unix seconds.
//!
//! See [`nexus_core::proto::server`] for why UDP is "open" only with
//! evidence (an outside device with a direct session) and "unknown"
//! otherwise, never "closed".

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use nexus_core::device::{DeviceId, Role};
use nexus_core::proto::server::{
    is_outside_ip, DirectEvidence, DuckDnsResult, DuckDnsStatus, PortCheck, PortState,
    ServerStatus, RECENT_HANDSHAKE_SECS,
};
use nexus_core::proto::DeviceRecord;
use serde::{Deserialize, Serialize};

/// Database keys of the records.
pub const KEY_DUCKDNS: &str = "duckdns";
pub const KEY_TCP: &str = "tcp_check";
pub const KEY_UDP: &str = "udp_evidence";

/// Longest wait between two DuckDNS attempts while it fails.
pub const DUCKDNS_MAX_DELAY: Duration = Duration::from_secs(60 * 60);
/// Longest wait between two port checks while the service fails.
pub const PORT_CHECK_MAX_DELAY: Duration = Duration::from_secs(6 * 60 * 60);
/// Never ask the port-check service more often (its limit is one request
/// a minute).
pub const MIN_CHECK_SPACING_SECS: i64 = 60;
/// UDP evidence older than this no longer counts: the port shows as
/// unknown again until a device connects directly from outside.
pub const UDP_EVIDENCE_MAX_AGE_SECS: i64 = 24 * 60 * 60;

/// The last DuckDNS update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuckDnsRecord {
    /// Full name (`example.duckdns.org`).
    pub name: String,
    pub result: DuckDnsResult,
    /// The public IP DuckDNS last reported (`ok`); kept through a failed
    /// update, `None` after a `ko`.
    #[serde(default)]
    pub ip: Option<IpAddr>,
    /// When (Unix seconds).
    pub checked: i64,
}

/// The last outside TCP check that got an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpRecord {
    pub port: u16,
    /// `open` or `closed`.
    pub state: PortState,
    /// The address the service tested, if it said.
    #[serde(default)]
    pub ip: Option<IpAddr>,
    pub checked: i64,
}

/// The last evidence that UDP answers from outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdpRecord {
    pub port: u16,
    /// The outside device with the direct session, and its name.
    pub device: DeviceId,
    pub name: String,
    /// When its handshake happened (Unix seconds).
    pub seen: i64,
}

/// When a periodic job (DuckDNS update, port check) runs next: at once
/// when new, then every `interval`; after failures the wait doubles from
/// the interval up to `max` (like the agent's retries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub interval: Duration,
    pub max: Duration,
    pub failures: u32,
    /// Next run (Unix seconds); `None` = now.
    pub next: Option<i64>,
}

impl Schedule {
    pub fn new(interval: Duration, max: Duration) -> Self {
        Self {
            interval,
            max,
            failures: 0,
            next: None,
        }
    }

    pub fn is_due(&self, now: i64) -> bool {
        self.next.map_or(true, |n| now >= n)
    }

    /// Wait after `failures` failed runs in a row.
    pub fn delay(&self, failures: u32) -> Duration {
        if failures <= 1 {
            return self.interval;
        }
        let factor = 1u32 << (failures - 1).min(16);
        self.interval
            .checked_mul(factor)
            .unwrap_or(self.max)
            .min(self.max.max(self.interval))
    }

    /// Records a run at `now`; returns the wait until the next one.
    pub fn done(&mut self, ok: bool, now: i64) -> Duration {
        self.failures = if ok {
            0
        } else {
            self.failures.saturating_add(1)
        };
        let wait = self.delay(self.failures);
        self.next = Some(now.saturating_add(wait.as_secs() as i64));
        wait
    }

    /// Runs again at `at` without counting a failure (for example to wait
    /// for the port-check spacing).
    pub fn postpone(&mut self, at: i64) {
        self.next = Some(at);
    }

    /// Settings changed: run at once, failures forgotten.
    pub fn reset(&mut self, interval: Duration) {
        *self = Schedule::new(interval, self.max);
    }
}

/// When the port check may run again after one at `last` (the service's
/// one-a-minute limit), or `None` if it may run now.
pub fn check_allowed_at(last: Option<i64>, now: i64) -> Option<i64> {
    let at = last?.saturating_add(MIN_CHECK_SPACING_SECS);
    (now < at).then_some(at)
}

/// The public IP: the last one DuckDNS reported, else the one the port
/// check tested.
pub fn public_ip(duckdns: Option<&DuckDnsRecord>, tcp: Option<&TcpRecord>) -> Option<IpAddr> {
    duckdns
        .and_then(|d| d.ip)
        .or_else(|| tcp.and_then(|t| t.ip))
}

/// Whether the evidence reported by `caller` counts, and the record to
/// keep. It counts when:
/// - the caller is an owner device and is the coordinator's host: it talks
///   to the coordinator from loopback, or the endpoint it reported is at
///   the public IP;
/// - the peer is another registered device, at an outside address
///   ([`is_outside_ip`]) that is not the public IP itself (a device at
///   home through hairpin NAT is not outside);
/// - the handshake is at most [`RECENT_HANDSHAKE_SECS`] old.
pub fn accept_evidence(
    caller: &DeviceRecord,
    source: IpAddr,
    endpoint: SocketAddr,
    public_ip: Option<IpAddr>,
    evidence: &DirectEvidence,
    devices: &[DeviceRecord],
    now: i64,
) -> Option<UdpRecord> {
    let host = source.is_loopback() || public_ip == Some(endpoint.ip());
    let peer_ip = evidence.address.ip();
    let peer = devices
        .iter()
        .find(|d| d.device_id == evidence.peer && d.device_id != caller.device_id)?;
    let ok = caller.role == Role::Owner
        && host
        && is_outside_ip(peer_ip)
        && public_ip != Some(peer_ip)
        && evidence.handshake_age_secs <= RECENT_HANDSHAKE_SECS;
    ok.then(|| UdpRecord {
        port: endpoint.port(),
        device: peer.device_id,
        name: peer.name.clone(),
        seen: now.saturating_sub(evidence.handshake_age_secs as i64),
    })
}

/// The answer to `GET /v1/server` from the stored records at `now`.
/// `tcp_port`/`udp_port` are shown when nothing was checked yet.
pub fn server_status(
    duckdns: Option<&DuckDnsRecord>,
    tcp: Option<&TcpRecord>,
    udp: Option<&UdpRecord>,
    tcp_port: u16,
    udp_port: u16,
    now: i64,
) -> ServerStatus {
    let ip = public_ip(duckdns, tcp);
    let tcp = match tcp {
        // The service tested another address than the public one (VPN,
        // second line): its verdict says nothing about this one.
        Some(t) if t.ip.is_some() && ip.is_some() && t.ip != ip => PortCheck {
            port: t.port,
            state: PortState::Unknown,
            checked: Some(t.checked),
            via: None,
        },
        Some(t) => PortCheck {
            port: t.port,
            state: t.state,
            checked: Some(t.checked),
            via: None,
        },
        None => PortCheck::unknown(tcp_port),
    };
    let udp = match udp {
        Some(u) if now.saturating_sub(u.seen) <= UDP_EVIDENCE_MAX_AGE_SECS => PortCheck {
            port: u.port,
            state: PortState::Open,
            checked: Some(u.seen),
            via: Some(u.name.clone()),
        },
        _ => PortCheck::unknown(udp_port),
    };
    ServerStatus {
        duckdns_name: duckdns.map(|d| d.name.clone()),
        public_ip: ip,
        duckdns: duckdns.map(|d| DuckDnsStatus {
            result: d.result,
            checked: d.checked,
        }),
        tcp,
        udp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::identity::PublicKey;
    use std::net::Ipv4Addr;

    const NOW: i64 = 1_700_000_000;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn device(id: u64, name: &str, role: Role) -> DeviceRecord {
        DeviceRecord {
            device_id: DeviceId(id),
            name: name.into(),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        }
    }

    #[test]
    fn schedule_runs_at_once_then_every_interval_and_backs_off() {
        let five = Duration::from_secs(300);
        let mut s = Schedule::new(five, DUCKDNS_MAX_DELAY);
        assert!(s.is_due(NOW));
        assert_eq!(s.done(true, NOW), five);
        assert!(!s.is_due(NOW + 299));
        assert!(s.is_due(NOW + 300));
        // Failures: 5, 10, 20, 40 min, then at most an hour.
        let waits: Vec<u64> = (0..6)
            .map(|i| s.done(false, NOW + i).as_secs() / 60)
            .collect();
        assert_eq!(waits, [5, 10, 20, 40, 60, 60]);
        assert_eq!(s.failures, 6);
        // One success brings the normal interval back.
        assert_eq!(s.done(true, NOW), five);
        s.done(false, NOW);
        s.reset(Duration::from_secs(60));
        assert!(s.is_due(NOW) && s.failures == 0);
        assert_eq!(s.interval, Duration::from_secs(60));

        let mut p = Schedule::new(Duration::from_secs(1800), PORT_CHECK_MAX_DELAY);
        let waits: Vec<u64> = (0..7).map(|_| p.done(false, NOW).as_secs() / 60).collect();
        assert_eq!(waits, [30, 60, 120, 240, 360, 360, 360]);
        p.postpone(NOW + 7);
        assert!(!p.is_due(NOW + 6) && p.is_due(NOW + 7));
    }

    #[test]
    fn port_checks_are_a_minute_apart() {
        assert_eq!(check_allowed_at(None, NOW), None);
        assert_eq!(check_allowed_at(Some(NOW - 10), NOW), Some(NOW + 50));
        assert_eq!(check_allowed_at(Some(NOW - 60), NOW), None);
    }

    fn duck(result: DuckDnsResult, addr: Option<&str>) -> DuckDnsRecord {
        DuckDnsRecord {
            name: "example.duckdns.org".into(),
            result,
            ip: addr.map(ip),
            checked: NOW - 60,
        }
    }

    fn tcp(state: PortState, addr: Option<&str>) -> TcpRecord {
        TcpRecord {
            port: 8443,
            state,
            ip: addr.map(ip),
            checked: NOW - 300,
        }
    }

    #[test]
    fn nothing_known_yet() {
        let s = server_status(None, None, None, 8443, 41641, NOW);
        assert_eq!(s.duckdns_name, None);
        assert_eq!(s.public_ip, None);
        assert_eq!(s.duckdns, None);
        assert_eq!(s.tcp, PortCheck::unknown(8443));
        assert_eq!(s.udp, PortCheck::unknown(41641));
    }

    #[test]
    fn full_status_like_the_mockup() {
        let d = duck(DuckDnsResult::Ok, Some("203.0.113.7"));
        let t = tcp(PortState::Open, Some("203.0.113.7"));
        let u = UdpRecord {
            port: 41641,
            device: DeviceId(2),
            name: "Laptop".into(),
            seen: NOW - 120,
        };
        let s = server_status(Some(&d), Some(&t), Some(&u), 8443, 41641, NOW);
        assert_eq!(s.duckdns_name.as_deref(), Some("example.duckdns.org"));
        assert_eq!(s.public_ip, Some(ip("203.0.113.7")));
        assert_eq!(s.duckdns.unwrap().result, DuckDnsResult::Ok);
        assert_eq!(s.tcp.state, PortState::Open);
        assert_eq!(s.tcp.checked, Some(NOW - 300));
        assert_eq!(s.udp.state, PortState::Open);
        assert_eq!(s.udp.via.as_deref(), Some("Laptop"));
        assert_eq!(s.ports_open(), 2);

        // Old evidence no longer counts: unknown, never closed.
        let old = UdpRecord {
            seen: NOW - UDP_EVIDENCE_MAX_AGE_SECS - 1,
            ..u
        };
        let s = server_status(Some(&d), Some(&t), Some(&old), 8443, 41641, NOW);
        assert_eq!(s.udp, PortCheck::unknown(41641));
    }

    #[test]
    fn public_ip_and_mismatched_checks() {
        // DuckDNS refused: the IP comes from the port check.
        let ko = duck(DuckDnsResult::Ko, None);
        let t = tcp(PortState::Closed, Some("203.0.113.7"));
        let s = server_status(Some(&ko), Some(&t), None, 8443, 41641, NOW);
        assert_eq!(s.public_ip, Some(ip("203.0.113.7")));
        assert_eq!(s.tcp.state, PortState::Closed);
        assert_eq!(s.duckdns.unwrap().result, DuckDnsResult::Ko);
        // The service tested another address: unknown.
        let d = duck(DuckDnsResult::Ok, Some("203.0.113.7"));
        let other = tcp(PortState::Open, Some("198.51.100.1"));
        let s = server_status(Some(&d), Some(&other), None, 8443, 41641, NOW);
        assert_eq!(s.tcp.state, PortState::Unknown);
        assert_eq!(s.tcp.checked, Some(NOW - 300));
        // A service that does not say which address: trusted.
        let silent = tcp(PortState::Open, None);
        let s = server_status(Some(&d), Some(&silent), None, 8443, 41641, NOW);
        assert_eq!(s.tcp.state, PortState::Open);
    }

    #[test]
    fn evidence_counts_only_from_the_host_about_an_outside_peer() {
        let pc = device(1, "PC", Role::Owner);
        let laptop = device(2, "Laptop", Role::Owner);
        let friend = device(3, "Friend", Role::guest([(DeviceId(1), [25565])]));
        let devices = vec![pc.clone(), laptop.clone(), friend.clone()];
        let public = Some(ip("203.0.113.7"));
        let pc_endpoint: SocketAddr = "203.0.113.7:41641".parse().unwrap();
        let ev = |peer: u64, addr: &str, age: u64| DirectEvidence {
            peer: DeviceId(peer),
            address: addr.parse().unwrap(),
            handshake_age_secs: age,
        };
        let loopback = ip("127.0.0.1");
        let hotspot = ev(2, "198.51.100.9:50000", 30);

        // The PC (talking from loopback) with the laptop on a hotspot.
        let rec =
            accept_evidence(&pc, loopback, pc_endpoint, public, &hotspot, &devices, NOW).unwrap();
        assert_eq!(
            rec,
            UdpRecord {
                port: 41641,
                device: DeviceId(2),
                name: "Laptop".into(),
                seen: NOW - 30
            }
        );
        // Also before DuckDNS knows the public IP, and from the public IP.
        assert!(
            accept_evidence(&pc, loopback, pc_endpoint, None, &hotspot, &devices, NOW).is_some()
        );
        assert!(accept_evidence(
            &pc,
            ip("203.0.113.7"),
            pc_endpoint,
            public,
            &hotspot,
            &devices,
            NOW
        )
        .is_some());
        // A guest peer counts too: it is still an outside device.
        assert!(accept_evidence(
            &pc,
            loopback,
            pc_endpoint,
            public,
            &ev(3, "198.51.100.20:1", 5),
            &devices,
            NOW
        )
        .is_some());

        let refused = [
            // Not the host: the laptop away from home reporting its peers.
            (
                laptop.clone(),
                ip("198.51.100.9"),
                "198.51.100.9:41641".parse().unwrap(),
                ev(1, "203.0.113.7:41641", 5),
            ),
            // A guest is never the host.
            (friend.clone(), loopback, pc_endpoint, hotspot),
            // Peer on the LAN, behind carrier NAT, at the PC's own public IP.
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(2, "192.168.1.30:41641", 5),
            ),
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(2, "100.70.1.2:41641", 5),
            ),
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(2, "203.0.113.7:50000", 5),
            ),
            // Too old, unknown peer, itself.
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(2, "198.51.100.9:50000", RECENT_HANDSHAKE_SECS + 1),
            ),
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(9, "198.51.100.9:50000", 5),
            ),
            (
                pc.clone(),
                loopback,
                pc_endpoint,
                ev(1, "198.51.100.9:50000", 5),
            ),
        ];
        for (caller, source, endpoint, evidence) in refused {
            assert_eq!(
                accept_evidence(&caller, source, endpoint, public, &evidence, &devices, NOW),
                None,
                "{} {evidence:?}",
                caller.name
            );
        }
    }

    #[test]
    fn records_round_trip() {
        let d = duck(DuckDnsResult::Ok, Some("203.0.113.7"));
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<DuckDnsRecord>(&json).unwrap(), d);
        let t = tcp(PortState::Open, None);
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(serde_json::from_str::<TcpRecord>(&json).unwrap(), t);
    }
}
