//! What the admin commands print: the `devices` table, the summary of a
//! guest invite and the relay lines of `serve`. Pure: texts in, text out.

use std::net::Ipv4Addr;

use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::proto::DeviceRecord;

use crate::api;
use crate::i18n::Texts;
use crate::relay::{CloseReason, RelayEvent, IDLE_TIMEOUT};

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
}
