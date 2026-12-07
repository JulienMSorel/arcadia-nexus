//! What the admin commands print: the `devices` table, the summary of a
//! guest invite and the relay lines of `serve`. Pure: texts in, text out.

use std::net::Ipv4Addr;

use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::proto::DeviceRecord;

use std::time::Duration;

use nexus_core::proto::server::{DuckDnsResult, PortState, ServerStatus};

use crate::api;
use crate::i18n::Texts;
use crate::relay::{CloseReason, RelayEvent, IDLE_TIMEOUT};
use crate::updater::{CheckError, OutsideEvent};

fn find(devices: &[DeviceRecord], id: DeviceId) -> Option<&DeviceRecord> {
    devices.iter().find(|d| d.device_id == id)
}

/// `PC #1: 25565; Laptop #3: 8080` for a guest, "everything" for an owner.
pub fn access_text(t: &Texts, role: &Role, devices: &[DeviceRecord]) -> String {
    let access = match role {
        Role::Owner => return t.t("coord.devices.access_all"),
        Role::Guest { access } => access,
    };
    let entries: Vec<String> = access
        .iter()
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(id, ports)| {
            let name = find(devices, *id).map_or("?", |d| d.name.as_str());
            t.tf(
                "coord.devices.access_entry",
                &[
                    ("name", name),
                    ("id", &id.to_string()),
                    ("ports", &api::ports_to_text(ports)),
                ],
            )
        })
        .collect();
    if entries.is_empty() {
        t.t("coord.devices.access_none")
    } else {
        entries.join("; ")
    }
}

/// The `devices` table: id, name, virtual IP, role, access; columns padded
/// to line up. A hint when there are no devices yet.
pub fn devices_table(t: &Texts, devices: &[DeviceRecord]) -> String {
    if devices.is_empty() {
        return t.t("coord.devices.none");
    }
    let mut rows = vec![[
        t.t("coord.devices.col_id"),
        t.t("coord.devices.col_name"),
        t.t("coord.devices.col_ip"),
        t.t("coord.devices.col_role"),
        t.t("coord.devices.col_access"),
    ]];
    for d in devices {
        let role = match d.role {
            Role::Owner => t.t("coord.devices.owner"),
            Role::Guest { .. } => t.t("coord.devices.guest"),
        };
        rows.push([
            d.device_id.to_string(),
            d.name.clone(),
            d.virtual_ip.to_string(),
            role,
            access_text(t, &d.role, devices),
        ]);
    }
    let width = |col: usize| {
        rows.iter()
            .map(|r| r[col].chars().count())
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..4).map(width).collect();
    rows.iter()
        .map(|r| {
            let mut line = String::new();
            for (col, cell) in r.iter().enumerate() {
                line.push_str(cell);
                if col < 4 {
                    let pad = widths[col] - cell.chars().count() + 2;
                    line.push_str(&" ".repeat(pad));
                }
            }
            line.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lines a guest invite prints before its token: which owner devices
/// the guest will see, and its ports on each.
pub fn guest_invite_lines(
    t: &Texts,
    access: &GuestAccess,
    devices: &[DeviceRecord],
) -> Vec<String> {
    let mut lines = vec![t.t("coord.invite.access_title")];
    for (id, ports) in access.iter().filter(|(_, p)| !p.is_empty()) {
        let device = find(devices, *id);
        let name = device.map_or("?", |d| d.name.as_str());
        let ip = device.map_or(Ipv4Addr::UNSPECIFIED, |d| d.virtual_ip);
        lines.push(t.tf(
            "coord.invite.access_entry",
            &[
                ("name", name),
                ("id", &id.to_string()),
                ("ip", &ip.to_string()),
                ("ports", &api::ports_to_text(ports)),
            ],
        ));
    }
    lines
}

/// Why a relay connection ended, in words.
fn close_reason(t: &Texts, reason: &CloseReason) -> String {
    match reason {
        CloseReason::Closed => t.t("coord.relay.reason.closed"),
        CloseReason::Replaced => t.t("coord.relay.reason.replaced"),
        CloseReason::Idle => t.tf(
            "coord.relay.reason.idle",
            &[("secs", &IDLE_TIMEOUT.as_secs().to_string())],
        ),
        CloseReason::Removed => t.t("coord.relay.reason.removed"),
        CloseReason::Unexpected => t.t("coord.relay.reason.unexpected"),
        CloseReason::Malformed(e) => t.tf(
            "coord.relay.reason.malformed",
            &[("detail", &e.to_string())],
        ),
        CloseReason::Io(e) => t.tf("coord.relay.reason.io", &[("detail", e)]),
    }
}

/// The line `serve` prints for a relay event (device ids and names only,
/// never addresses).
pub fn relay_line(t: &Texts, event: &RelayEvent) -> String {
    match event {
        RelayEvent::Connected { device, name } => t.tf(
            "coord.relay.connected",
            &[("name", name), ("id", &device.to_string())],
        ),
        RelayEvent::Disconnected {
            device,
            name,
            reason,
        } => t.tf(
            "coord.relay.disconnected",
            &[
                ("name", name),
                ("id", &device.to_string()),
                ("detail", &close_reason(t, reason)),
            ],
        ),
        RelayEvent::NotAllowed { device, name, to } => t.tf(
            "coord.relay.not_allowed",
            &[
                ("name", name),
                ("id", &device.to_string()),
                ("to", &to.to_string()),
            ],
        ),
    }
}

/// "just now", "5 min ago", "2 h ago", "3 days ago".
pub fn ago(t: &Texts, at: i64, now: i64) -> String {
    let secs = now.saturating_sub(at).max(0) as u64;
    let n = |v: u64| v.to_string();
    match secs {
        0..=4 => t.t("coord.time.now"),
        5..=59 => t.tf("coord.time.seconds", &[("n", &n(secs))]),
        60..=3599 => t.tf("coord.time.minutes", &[("n", &n(secs / 60))]),
        3600..=86_399 => t.tf("coord.time.hours", &[("n", &n(secs / 3600))]),
        _ => t.tf("coord.time.days", &[("n", &n(secs / 86_400))]),
    }
}

fn mins(d: Duration) -> String {
    d.as_secs().div_ceil(60).max(1).to_string()
}

/// Why a port check gave no verdict, in words.
pub fn check_error_text(t: &Texts, error: &CheckError, now: i64) -> String {
    match error {
        CheckError::Disabled => t.t("coord.check.disabled"),
        CheckError::TooSoon(at) => t.tf(
            "coord.check.too_soon",
            &[("n", &at.saturating_sub(now).max(1).to_string())],
        ),
        CheckError::NeedsIp => t.t("coord.check.needs_ip"),
        CheckError::Service(detail) => t.tf("coord.check.failed", &[("detail", detail)]),
    }
}

/// The line `serve` prints for a DuckDNS or port-check event. Never the
/// token: errors name the host only.
pub fn outside_line(t: &Texts, event: &OutsideEvent, now: i64) -> String {
    match event {
        OutsideEvent::DuckDnsOk { name, ip: Some(ip) } => t.tf(
            "coord.outside.duckdns_ok",
            &[("name", name), ("ip", &ip.to_string())],
        ),
        OutsideEvent::DuckDnsOk { name, ip: None } => {
            t.tf("coord.outside.duckdns_ok_no_ip", &[("name", name)])
        }
        OutsideEvent::DuckDnsRefused { name, retry_in } => t.tf(
            "coord.outside.duckdns_refused",
            &[("name", name), ("min", &mins(*retry_in))],
        ),
        OutsideEvent::DuckDnsFailed {
            name,
            error,
            retry_in,
        } => t.tf(
            "coord.outside.duckdns_failed",
            &[("name", name), ("detail", error), ("min", &mins(*retry_in))],
        ),
        OutsideEvent::DuckDnsOff => t.t("coord.outside.duckdns_off"),
        OutsideEvent::PortChecked { port, state } => {
            let key = match state {
                PortState::Open => "coord.outside.port_open",
                _ => "coord.outside.port_closed",
            };
            t.tf(key, &[("port", &port.to_string())])
        }
        OutsideEvent::PortCheckFailed {
            port,
            error,
            retry_in,
        } => t.tf(
            "coord.outside.port_failed",
            &[
                ("port", &port.to_string()),
                ("detail", &check_error_text(t, error, now)),
                ("min", &mins(*retry_in)),
            ],
        ),
        OutsideEvent::SettingsProblem(detail) => {
            t.tf("coord.outside.settings", &[("detail", detail)])
        }
    }
}

/// The DuckDNS line of `status`: the name and how its last update went,
/// or how to set it up.
pub fn duckdns_line(t: &Texts, configured: Option<&str>, s: &ServerStatus, now: i64) -> String {
    let name = s.duckdns_name.as_deref().or(configured);
    let Some(name) = name else {
        return t.t("coord.status.duckdns_none");
    };
    match (&s.duckdns, configured) {
        (_, None) => t.tf("coord.status.duckdns_removed", &[("name", name)]),
        (None, Some(_)) => t.tf("coord.status.duckdns_waiting", &[("name", name)]),
        (Some(d), Some(_)) => {
            let key = match d.result {
                DuckDnsResult::Ok => "coord.status.duckdns_ok",
                DuckDnsResult::Ko => "coord.status.duckdns_ko",
                _ => "coord.status.duckdns_error",
            };
            t.tf(key, &[("name", name), ("when", &ago(t, d.checked, now))])
        }
    }
}

/// What `status` prints: DuckDNS, public IP, TCP and UDP.
pub fn status_lines(
    t: &Texts,
    configured: Option<&str>,
    port_check_enabled: bool,
    s: &ServerStatus,
    now: i64,
) -> Vec<String> {
    let mut lines = vec![duckdns_line(t, configured, s, now)];
    lines.push(match s.public_ip {
        Some(ip) => t.tf("coord.status.ip", &[("ip", &ip.to_string())]),
        None => t.t("coord.status.ip_unknown"),
    });
    let tcp_port = s.tcp.port.to_string();
    let when = |at: Option<i64>| at.map_or_else(String::new, |at| ago(t, at, now));
    let tcp_key = match (s.tcp.state, s.tcp.checked) {
        (PortState::Open, _) => "coord.status.tcp_open",
        (PortState::Closed, _) => "coord.status.tcp_closed",
        (_, Some(_)) => "coord.status.tcp_other_ip",
        (_, None) if !port_check_enabled => "coord.status.tcp_off",
        (_, None) => "coord.status.tcp_unknown",
    };
    lines.push(t.tf(
        tcp_key,
        &[("port", &tcp_port), ("when", &when(s.tcp.checked))],
    ));
    let udp_port = s.udp.port.to_string();
    lines.push(match (s.udp.state, &s.udp.via) {
        (PortState::Open, Some(device)) => t.tf(
            "coord.status.udp_open",
            &[
                ("port", &udp_port),
                ("device", device),
                ("when", &when(s.udp.checked)),
            ],
        ),
        _ => t.tf("coord.status.udp_unknown", &[("port", &udp_port)]),
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::identity::PublicKey;
    use nexus_core::proto::relay::FrameError;

    fn record(id: u64, name: &str, role: Role) -> DeviceRecord {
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

    fn network() -> Vec<DeviceRecord> {
        vec![
            record(1, "PC", Role::Owner),
            record(2, "Laptop", Role::Owner),
            record(
                3,
                "Friend",
                Role::guest([(DeviceId(1), vec![25565, 25566]), (DeviceId(2), vec![8080])]),
            ),
            record(4, "Nobody", Role::default()),
        ]
    }

    #[test]
    fn access_names_each_owner_device_and_its_ports() {
        let t = Texts::new(Lang::En);
        let net = network();
        assert_eq!(
            access_text(&t, &net[2].role, &net),
            "PC #1: 25565,25566; Laptop #2: 8080"
        );
        assert_eq!(
            access_text(&t, &Role::Owner, &net),
            t.t("coord.devices.access_all")
        );
        assert_eq!(
            access_text(&t, &net[3].role, &net),
            t.t("coord.devices.access_none")
        );
        let gone = Role::guest([(DeviceId(9), [80])]);
        assert_eq!(access_text(&t, &gone, &net), "? #9: 80");
    }

    #[test]
    fn devices_table_lines_up_in_both_languages() {
        for lang in [Lang::En, Lang::Es] {
            let t = Texts::new(lang);
            let table = devices_table(&t, &network());
            let lines: Vec<&str> = table.lines().collect();
            assert_eq!(lines.len(), 5, "{table}");
            assert!(lines[0].starts_with(&t.t("coord.devices.col_id")));
            assert!(lines[1].starts_with("1 "), "{table}");
            assert!(lines[1].contains("100.64.0.1"));
            assert!(lines[3].contains("PC #1: 25565,25566"), "{table}");
            // The IP column starts at the same place on every line.
            let col = lines[1].find("100.64.0.1").unwrap();
            assert_eq!(lines[2].find("100.64.0.2"), Some(col));
            assert_eq!(lines[3].find("100.64.0.3"), Some(col));
        }
        let t = Texts::new(Lang::Es);
        assert_eq!(devices_table(&t, &[]), t.t("coord.devices.none"));
    }

    #[test]
    fn guest_invite_summary() {
        let t = Texts::new(Lang::En);
        let net = network();
        let Role::Guest { access } = &net[2].role else {
            panic!()
        };
        let lines = guest_invite_lines(&t, access, &net);
        assert_eq!(lines.len(), 3);
        assert!(lines[1].contains("PC #1"));
        assert!(lines[1].contains("100.64.0.1"));
        assert!(lines[1].contains("25565,25566"));
        assert!(lines[2].contains("Laptop #2"));
    }

    #[test]
    fn relay_lines_name_the_device_in_both_languages() {
        let connected = RelayEvent::Connected {
            device: DeviceId(2),
            name: "Laptop".into(),
        };
        let gone = RelayEvent::Disconnected {
            device: DeviceId(2),
            name: "Laptop".into(),
            reason: CloseReason::Replaced,
        };
        let refused = RelayEvent::NotAllowed {
            device: DeviceId(3),
            name: "Friend".into(),
            to: DeviceId(2),
        };
        let en = Texts::new(Lang::En);
        assert_eq!(
            relay_line(&en, &connected),
            "Relay: Laptop (device #2) connected."
        );
        assert!(relay_line(&en, &gone).contains("replaced"));
        assert!(relay_line(&en, &refused).contains("#2"));
        let es = Texts::new(Lang::Es);
        for event in [connected, gone, refused] {
            let line = relay_line(&es, &event);
            assert!(line.starts_with("Relay: ") && !line.contains('{'), "{line}");
        }
        for reason in [
            CloseReason::Closed,
            CloseReason::Replaced,
            CloseReason::Idle,
            CloseReason::Removed,
            CloseReason::Unexpected,
            CloseReason::Malformed(FrameError::UnknownKind(7)),
            CloseReason::Io("reset".into()),
        ] {
            for t in [&en, &es] {
                let text = close_reason(t, &reason);
                assert!(!text.contains('{') && !text.starts_with("coord."), "{text}");
            }
        }
        assert!(close_reason(&es, &CloseReason::Idle).contains("90"));
    }

    const NOW: i64 = 1_700_000_000;

    fn full_status() -> ServerStatus {
        use nexus_core::proto::server::{DuckDnsStatus, PortCheck};
        ServerStatus {
            duckdns_name: Some("example.duckdns.org".into()),
            public_ip: Some("203.0.113.7".parse().unwrap()),
            duckdns: Some(DuckDnsStatus {
                result: DuckDnsResult::Ok,
                checked: NOW - 120,
            }),
            tcp: PortCheck {
                port: 8443,
                state: PortState::Open,
                checked: Some(NOW - 300),
                via: None,
            },
            udp: PortCheck {
                port: 41641,
                state: PortState::Open,
                checked: Some(NOW - 60),
                via: Some("Laptop".into()),
            },
        }
    }

    #[test]
    fn status_shows_name_ip_and_both_ports() {
        let en = Texts::new(Lang::En);
        let s = full_status();
        let lines = status_lines(&en, Some("example.duckdns.org"), true, &s, NOW);
        assert_eq!(lines.len(), 4);
        assert!(
            lines[0].contains("example.duckdns.org") && lines[0].contains("2 min ago"),
            "{lines:?}"
        );
        assert!(lines[1].contains("203.0.113.7"));
        assert!(
            lines[2].contains("8443")
                && lines[2].contains("open")
                && lines[2].contains("5 min ago"),
            "{lines:?}"
        );
        assert!(
            lines[3].contains("41641") && lines[3].contains("Laptop"),
            "{lines:?}"
        );

        // Nothing known: set-up hint, unknown IP, not checked, not verified.
        let mut bare = s.clone();
        bare.duckdns_name = None;
        bare.duckdns = None;
        bare.public_ip = None;
        bare.tcp = nexus_core::proto::server::PortCheck::unknown(8443);
        bare.udp = nexus_core::proto::server::PortCheck::unknown(41641);
        for lang in [Lang::En, Lang::Es] {
            let t = Texts::new(lang);
            let lines = status_lines(&t, None, true, &bare, NOW);
            assert_eq!(lines[0], t.t("coord.status.duckdns_none"));
            assert_eq!(lines[1], t.t("coord.status.ip_unknown"));
            assert!(lines.iter().all(|l| !l.contains('{')), "{lines:?}");
            let off = status_lines(&t, Some("example.duckdns.org"), false, &bare, NOW);
            assert!(off[0].contains("example.duckdns.org"));
            assert_eq!(
                off[2],
                t.tf("coord.status.tcp_off", &[("port", "8443"), ("when", "")])
            );
        }
        let mut closed = s.clone();
        closed.tcp.state = PortState::Closed;
        assert!(status_lines(&en, Some("x"), true, &closed, NOW)[2].contains("closed"));
    }

    #[test]
    fn outside_lines_in_both_languages() {
        let events = [
            OutsideEvent::DuckDnsOk {
                name: "example.duckdns.org".into(),
                ip: Some("203.0.113.7".parse().unwrap()),
            },
            OutsideEvent::DuckDnsOk {
                name: "example.duckdns.org".into(),
                ip: None,
            },
            OutsideEvent::DuckDnsRefused {
                name: "example.duckdns.org".into(),
                retry_in: Duration::from_secs(600),
            },
            OutsideEvent::DuckDnsFailed {
                name: "example.duckdns.org".into(),
                error: "cannot connect to www.duckdns.org: refused".into(),
                retry_in: Duration::from_secs(300),
            },
            OutsideEvent::DuckDnsOff,
            OutsideEvent::PortChecked {
                port: 8443,
                state: PortState::Open,
            },
            OutsideEvent::PortChecked {
                port: 8443,
                state: PortState::Closed,
            },
            OutsideEvent::PortCheckFailed {
                port: 8443,
                error: CheckError::NeedsIp,
                retry_in: Duration::from_secs(1800),
            },
            OutsideEvent::SettingsProblem("bad file".into()),
        ];
        for lang in [Lang::En, Lang::Es] {
            let t = Texts::new(lang);
            for e in &events {
                let line = outside_line(&t, e, NOW);
                assert!(!line.contains('{') && !line.starts_with("coord."), "{line}");
            }
        }
        let en = Texts::new(Lang::En);
        assert!(outside_line(&en, &events[0], NOW).contains("203.0.113.7"));
        assert!(outside_line(&en, &events[2], NOW).contains("10 min"));
        assert!(check_error_text(&en, &CheckError::TooSoon(NOW + 42), NOW).contains("42"));
        assert_eq!(ago(&en, NOW - 300, NOW), "5 min ago");
        assert_eq!(ago(&Texts::new(Lang::Es), NOW - 7200, NOW), "hace 2 h");
    }
}
