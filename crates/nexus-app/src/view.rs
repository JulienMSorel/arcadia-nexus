//! What the window and the tray show, computed from `status.json`: the
//! device list in groups, the status band, relative times, latency and
//! byte counts. Pure: status, texts and the current time in, plain data
//! and sentences out.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};

use nexus_core::device::{DeviceId, Role};
use nexus_core::proto::server::{DuckDnsResult, PortCheck, PortState};

use crate::i18n::Texts;
use crate::status::{PathKind, ServerState, StatusFile, CONNECTED_WITHIN_SECS};

/// Minecraft's port: a guest with only this port is "Minecraft only".
pub const MINECRAFT_PORT: u16 = 25565;

/// Command shown when the service is missing or stopped.
pub const INSTALL_COMMAND: &str = "ArcadiaNexus.exe service install";
pub const START_COMMAND: &str = "ArcadiaNexus.exe service start";

/// Colour of a status dot (the theme picks the actual colour).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
    Ok,
    Guest,
    Offline,
    Warn,
}

/// The list's groups, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// This device and the owner's other devices ("Tus equipos").
    Mine,
    /// Guests' devices, seen by an owner ("Personas invitadas").
    Guests,
    /// The owner devices a guest may reach ("Compartidos contigo").
    Shared,
}

impl Group {
    pub fn title_key(self) -> &'static str {
        match self {
            Group::Mine => "devices.group.mine",
            Group::Guests => "devices.group.guests",
            Group::Shared => "devices.group.shared",
        }
    }
}

/// Whether a device is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    ThisDevice,
    Online,
    /// Last handshake (Unix seconds), if any.
    Offline(Option<u64>),
}

/// One row of the device list, and what the detail panel shows for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub device_id: DeviceId,
    pub name: String,
    pub virtual_ip: Ipv4Addr,
    pub role: Option<Role>,
    pub presence: Presence,
    pub path: Option<PathKind>,
    pub latency_ms: Option<u32>,
    pub transferred: u64,
    pub endpoint: Option<SocketAddr>,
    pub last_handshake: Option<u64>,
}

impl DeviceRow {
    pub fn is_this(&self) -> bool {
        self.presence == Presence::ThisDevice
    }

    pub fn is_guest(&self) -> bool {
        matches!(self.role, Some(Role::Guest { .. }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceGroup {
    pub group: Group,
    pub rows: Vec<DeviceRow>,
}

/// Whether the agent is running, from the status file (if any) at `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    /// No status file: the service never ran (or another data folder).
    Missing,
    /// No news for a while: the service stopped.
    Stale,
    Running,
}

pub fn agent_state(status: Option<&StatusFile>, now: u64) -> AgentState {
    match status {
        None => AgentState::Missing,
        Some(s) if s.is_stale(now) => AgentState::Stale,
        Some(_) => AgentState::Running,
    }
}

fn online(last_handshake: Option<u64>, now: u64) -> bool {
    last_handshake.is_some_and(|t| now.saturating_sub(t) < CONNECTED_WITHIN_SECS)
}

/// The device list: this device first in "Tus equipos", then the others
/// sorted by name. An owner sees owner devices and guests apart; a guest
/// sees itself and the devices shared with it. A device whose role is not
/// known yet counts as an owner device.
pub fn device_groups(status: &StatusFile, now: u64) -> Vec<DeviceGroup> {
    let running = !status.is_stale(now);
    let me_guest = status
        .this_device
        .as_ref()
        .is_some_and(|d| matches!(d.role, Some(Role::Guest { .. })));

    let mut mine = Vec::new();
    let mut guests = Vec::new();
    let mut shared = Vec::new();

    if let Some(d) = &status.this_device {
        mine.push(DeviceRow {
            device_id: d.device_id,
            name: d.name.clone(),
            virtual_ip: d.virtual_ip,
            role: d.role.clone(),
            presence: Presence::ThisDevice,
            path: None,
            latency_ms: None,
            transferred: 0,
            endpoint: None,
            last_handshake: None,
        });
    }
    let mut peers: Vec<DeviceRow> = status
        .peers
        .iter()
        .map(|p| {
            let up = running && online(p.last_handshake, now);
            DeviceRow {
                device_id: p.device_id,
                name: p.name.clone(),
                virtual_ip: p.virtual_ip,
                role: p.role.clone(),
                presence: if up {
                    Presence::Online
                } else {
                    Presence::Offline(p.last_handshake)
                },
                path: if up { p.path } else { None },
                latency_ms: if up { p.latency_ms } else { None },
                transferred: p.tx_bytes.saturating_add(p.rx_bytes),
                endpoint: p.endpoint,
                last_handshake: p.last_handshake,
            }
        })
        .collect();
    peers.sort_by(by_name);
    for row in peers {
        if me_guest {
            shared.push(row);
        } else if row.is_guest() {
            guests.push(row);
        } else {
            mine.push(row);
        }
    }

    [
        (Group::Mine, mine),
        (Group::Guests, guests),
        (Group::Shared, shared),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .map(|(group, rows)| DeviceGroup { group, rows })
    .collect()
}

fn by_name(a: &DeviceRow, b: &DeviceRow) -> Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then(a.virtual_ip.cmp(&b.virtual_ip))
}

/// "hace 5 s", "hace 3 min", "hace 2 h", "ayer", "hace 3 días".
pub fn relative_time(t: &Texts, ago_secs: u64) -> String {
    let n = |v: u64| v.to_string();
    match ago_secs {
        0..=4 => t.t("devices.time.now"),
        5..=59 => t.tf("devices.time.seconds", &[("n", &n(ago_secs))]),
        60..=3599 => t.tf("devices.time.minutes", &[("n", &n(ago_secs / 60))]),
        3600..=86_399 => t.tf("devices.time.hours", &[("n", &n(ago_secs / 3600))]),
        86_400..=172_799 => t.t("devices.time.yesterday"),
        _ => t.tf("devices.time.days", &[("n", &n(ago_secs / 86_400))]),
    }
}

/// [`relative_time`] of a Unix time.
pub fn since(t: &Texts, at: u64, now: u64) -> String {
    relative_time(t, now.saturating_sub(at))
}

/// "14 ms".
pub fn latency_text(t: &Texts, ms: u32) -> String {
    t.tf("devices.latency", &[("n", &ms.to_string())])
}

/// "840 B", "12 KB", "3,4 MB", "1,2 GB" (binary units, one decimal under
/// 10, the language's decimal separator).
pub fn bytes_text(t: &Texts, bytes: u64) -> String {
    const UNITS: [&str; 4] = [
        "devices.bytes.b",
        "devices.bytes.kb",
        "devices.bytes.mb",
        "devices.bytes.gb",
    ];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let number = if unit == 0 {
        bytes.to_string()
    } else if value < 10.0 {
        let tenths = (value * 10.0).round() as u64;
        if tenths >= 100 {
            "10".to_string()
        } else {
            format!(
                "{}{}{}",
                tenths / 10,
                t.t("app.decimal_separator"),
                tenths % 10
            )
        }
    } else {
        format!("{}", value.round() as u64)
    };
    t.tf(UNITS[unit], &[("n", &number)])
}

/// What a guest may reach, as seen from device `on` (the ports on it, or
/// on every device when it has none there): "solo Minecraft", "puerto
/// 8080", "puertos 8080, 8081", "sin acceso".
pub fn guest_access_text(t: &Texts, role: &Role, on: Option<DeviceId>) -> String {
    let Role::Guest { access } = role else {
        return String::new();
    };
    let ports: BTreeSet<u16> = match on.and_then(|d| access.get(&d)) {
        Some(ports) => ports.clone(),
        None => access.values().flatten().copied().collect(),
    };
    let list = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match ports.len() {
        0 => t.t("devices.access.none"),
        1 if ports.contains(&MINECRAFT_PORT) => t.t("devices.access.minecraft_only"),
        1 => t.tf("devices.access.port", &[("ports", &list)]),
        _ => t.tf("devices.access.ports", &[("ports", &list)]),
    }
}

/// The second line of a row: "Este equipo · 100.64.0.1", "100.64.0.2 ·
/// directo", "100.64.0.9 · solo Minecraft", or the IP.
pub fn row_subtitle(t: &Texts, row: &DeviceRow, me: Option<DeviceId>) -> String {
    let ip = row.virtual_ip.to_string();
    let extra = if row.is_this() {
        return format!("{} · {ip}", t.t("devices.this_device"));
    } else if let Some(role @ Role::Guest { .. }) = &row.role {
        Some(guest_access_text(t, role, me))
    } else {
        match row.path {
            Some(PathKind::Direct) => Some(t.t("devices.path.direct")),
            Some(PathKind::Relay) => Some(t.t("devices.path.relay")),
            None => None,
        }
    };
    match extra {
        Some(e) if !e.is_empty() => format!("{ip} · {e}"),
        _ => ip,
    }
}

/// The right side of a row: a dot and "14 ms", "conectado", "hace 2 h",
/// "nunca", or for this device "En línea" / "Servidor".
pub fn row_state(t: &Texts, row: &DeviceRow, status: &StatusFile, now: u64) -> (Dot, String) {
    match row.presence {
        Presence::ThisDevice => {
            if status.is_stale(now) {
                (Dot::Offline, t.t("app.band.agent_stopped"))
            } else if status.server.is_some() {
                (Dot::Ok, t.t("devices.state.server"))
            } else {
                (Dot::Ok, t.t("devices.state.online"))
            }
        }
        Presence::Online => {
            let dot = if row.is_guest() { Dot::Guest } else { Dot::Ok };
            let text = row
                .latency_ms
                .map_or_else(|| t.t("devices.state.connected"), |ms| latency_text(t, ms));
            (dot, text)
        }
        Presence::Offline(last) => (
            Dot::Offline,
            last.map_or_else(|| t.t("devices.state.never"), |at| since(t, at, now)),
        ),
    }
}

/// The line under the name in the detail panel.
pub fn detail_subtitle(t: &Texts, row: &DeviceRow, now: u64) -> (Dot, String) {
    match row.presence {
        Presence::ThisDevice => (
            Dot::Ok,
            t.tf(
                "devices.detail.this",
                &[("ip", &row.virtual_ip.to_string())],
            ),
        ),
        Presence::Online => {
            let dot = if row.is_guest() { Dot::Guest } else { Dot::Ok };
            let key = match row.path {
                Some(PathKind::Direct) => "devices.detail.direct",
                Some(PathKind::Relay) => "devices.detail.relay",
                None => "devices.detail.online",
            };
            (dot, t.t(key))
        }
        Presence::Offline(Some(at)) => (
            Dot::Offline,
            t.tf("devices.detail.offline", &[("when", &since(t, at, now))]),
        ),
        Presence::Offline(None) => (Dot::Offline, t.t("devices.detail.never")),
    }
}

/// The detail panel's "Conexión" card: (label, value, value is the green
/// "direct" text).
pub fn connection_fields(t: &Texts, row: &DeviceRow) -> Vec<(String, String, bool)> {
    let (path, ok) = match row.path {
        Some(PathKind::Direct) => (t.t("devices.value.direct"), true),
        Some(PathKind::Relay) => (t.t("devices.value.relay"), false),
        None => (t.t("devices.value.no_path"), false),
    };
    let latency = row.latency_ms.map_or_else(
        || t.t("devices.value.not_measured"),
        |ms| latency_text(t, ms),
    );
    vec![
        (t.t("devices.field.path"), path, ok),
        (t.t("devices.field.latency"), latency, false),
        (
            t.t("devices.field.transferred"),
            bytes_text(t, row.transferred),
            false,
        ),
        (
            t.t("devices.field.encryption"),
            t.t("devices.value.encryption"),
            false,
        ),
    ]
}

/// The detail panel's "Equipo" card.
pub fn device_fields(
    t: &Texts,
    row: &DeviceRow,
    me: Option<DeviceId>,
    now: u64,
) -> Vec<(String, String)> {
    let role = match &row.role {
        Some(Role::Owner) => t.t("devices.value.owner"),
        Some(role @ Role::Guest { .. }) => t.tf(
            "devices.value.guest",
            &[("access", &guest_access_text(t, role, me))],
        ),
        None => t.t("devices.value.unknown"),
    };
    let mut fields = vec![
        (t.t("devices.field.virtual_ip"), row.virtual_ip.to_string()),
        (t.t("devices.field.role"), role),
    ];
    if !row.is_this() {
        fields.push((
            t.t("devices.field.address"),
            row.endpoint
                .map_or_else(|| t.t("devices.value.unknown"), |e| e.to_string()),
        ));
        fields.push((
            t.t("devices.field.last_handshake"),
            row.last_handshake
                .map_or_else(|| t.t("devices.state.never"), |at| since(t, at, now)),
        ));
    }
    fields
}

/// The status band at the bottom of the nav: a dot, a title and up to
/// three lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Band {
    pub dot: Dot,
    pub title: String,
    pub lines: Vec<String>,
}

pub fn band(t: &Texts, status: Option<&StatusFile>, now: u64) -> Band {
    let Some(s) = status else {
        return Band {
            dot: Dot::Offline,
            title: t.t("app.band.agent_stopped"),
            lines: vec![t.tf("app.band.install", &[("command", INSTALL_COMMAND)])],
        };
    };
    if s.is_stale(now) {
        return Band {
            dot: Dot::Offline,
            title: t.t("app.band.agent_stopped"),
            lines: vec![t.tf(
                "app.band.last_update",
                &[("when", &since(t, s.updated, now))],
            )],
        };
    }
    let c = &s.coordinator;
    let (dot, title, last) = match c.reachable {
        Some(true) => (
            Dot::Ok,
            "app.band.coordinator_ok",
            c.last_ok
                .map(|at| t.tf("app.band.last_sync", &[("when", &since(t, at, now))])),
        ),
        Some(false) => (
            Dot::Warn,
            "app.band.coordinator_down",
            c.last_attempt
                .map(|at| t.tf("app.band.last_try", &[("when", &since(t, at, now))])),
        ),
        None => (Dot::Offline, "app.band.waiting", None),
    };
    let mut lines = Vec::new();
    let mut title = t.t(title);
    let mut dot = dot;
    // The coordinator host (owner devices): DuckDNS name, public IP and
    // the outside port checks; unknown parts are left out.
    if let Some(server) = &s.server {
        if c.reachable == Some(true) {
            title = t.t("app.band.server_active");
        }
        lines.extend(server_lines(t, server, now));
        let tcp_closed = server
            .tcp
            .as_ref()
            .is_some_and(|p| p.state == PortState::Closed);
        if tcp_closed && dot == Dot::Ok {
            dot = Dot::Warn;
        }
    }
    lines.extend(last);
    Band { dot, title, lines }
}

/// The band's lines about the coordinator host: "example.duckdns.org ·
/// 203.0.113.7", a DuckDNS problem, and "2 puertos abiertos, comprobado
/// hace 5 min" (or one line per port whose state is known).
pub fn server_lines(t: &Texts, server: &ServerState, now: u64) -> Vec<String> {
    let mut lines = Vec::new();
    let name = server.duckdns_name.as_deref().filter(|n| !n.is_empty());
    match (name, server.public_ip) {
        (Some(name), Some(ip)) => lines.push(format!("{name} · {ip}")),
        (Some(name), None) => lines.push(name.to_string()),
        (None, Some(ip)) => lines.push(t.tf("app.band.public_ip", &[("ip", &ip.to_string())])),
        (None, None) => {}
    }
    match server.duckdns.map(|d| d.result) {
        Some(DuckDnsResult::Ko) => lines.push(t.t("app.band.duckdns_ko")),
        Some(DuckDnsResult::Error) => lines.push(t.t("app.band.duckdns_error")),
        _ => {}
    }

    let when = |at: Option<i64>| at.map(|at| since(t, at.max(0) as u64, now));
    let ports: Vec<&PortCheck> = [&server.tcp, &server.udp].into_iter().flatten().collect();
    if ports.is_empty() {
        // An older agent's file: only the counts.
        if let (Some(open), Some(total), Some(at)) =
            (server.ports_open, server.ports_total, server.checked)
        {
            let when = since(t, at, now);
            lines.push(if open == total {
                t.tf(
                    "app.band.ports_all",
                    &[("n", &open.to_string()), ("when", &when)],
                )
            } else {
                t.tf(
                    "app.band.ports_some",
                    &[
                        ("open", &open.to_string()),
                        ("total", &total.to_string()),
                        ("when", &when),
                    ],
                )
            });
        }
        return lines;
    }
    let all_open = ports.iter().all(|p| p.state == PortState::Open);
    if all_open {
        let oldest = ports.iter().filter_map(|p| p.checked).min();
        if let Some(when) = when(oldest) {
            lines.push(t.tf(
                "app.band.ports_all",
                &[("n", &ports.len().to_string()), ("when", &when)],
            ));
        }
        return lines;
    }
    for (proto, port) in [("TCP", &server.tcp), ("UDP", &server.udp)] {
        let Some(p) = port else { continue };
        let key = match p.state {
            PortState::Open => "app.band.port_open",
            PortState::Closed => "app.band.port_closed",
            PortState::Unknown => continue,
        };
        if let Some(when) = when(p.checked) {
            lines.push(t.tf(
                key,
                &[
                    ("proto", proto),
                    ("port", &p.port.to_string()),
                    ("when", &when),
                ],
            ));
        }
    }
    lines
}

/// The tray's status line.
pub fn tray_status(t: &Texts, status: Option<&StatusFile>, now: u64) -> String {
    match status {
        None => t.t("tray.status.stopped"),
        Some(s) if s.is_stale(now) => t.t("tray.status.stopped"),
        Some(s) => match s.coordinator.reachable {
            Some(true) => {
                let online_peers = s
                    .peers
                    .iter()
                    .filter(|p| online(p.last_handshake, now))
                    .count();
                t.tf(
                    "tray.status.ok",
                    &[
                        ("online", &(online_peers + 1).to_string()),
                        ("total", &(s.peers.len() + 1).to_string()),
                    ],
                )
            }
            Some(false) => t.t("tray.status.down"),
            None => t.t("tray.status.waiting"),
        },
    }
}

/// Joins a number to the word after it with a no-break space ("24 s",
/// "1,2 GB"), so wrapped text never leaves a unit alone on a line.
pub fn keep_units(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev = None;
    for ch in text.chars() {
        if ch == ' ' && prev.is_some_and(|p: char| p.is_ascii_digit()) {
            out.push('\u{a0}');
        } else {
            out.push(ch);
        }
        prev = Some(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use crate::status::{CoordinatorState, PeerEntry, ServerState, ThisDevice};

    fn en() -> Texts {
        Texts::new(Lang::En)
    }
    fn es() -> Texts {
        Texts::new(Lang::Es)
    }

    const NOW: u64 = 1_000_000;

    fn peer(id: u64, name: &str, role: Option<Role>, handshake_ago: Option<u64>) -> PeerEntry {
        PeerEntry {
            device_id: DeviceId(id),
            name: name.into(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            reach: None,
            endpoint: Some(format!("203.0.113.{id}:41641").parse().unwrap()),
            path: handshake_ago
                .filter(|a| *a < CONNECTED_WITHIN_SECS)
                .map(|_| PathKind::Direct),
            last_handshake: handshake_ago.map(|a| NOW - a),
            tx_bytes: 1000,
            rx_bytes: 24,
            latency_ms: None,
        }
    }

    fn minecraft_guest() -> Role {
        Role::guest([(DeviceId(1), [MINECRAFT_PORT])])
    }

    /// The mockup's network: this PC, a laptop online, a phone seen 2 h
    /// ago, and two guests with Minecraft only.
    fn mockup(me_role: Role) -> StatusFile {
        StatusFile {
            format: 1,
            updated: NOW - 3,
            started: NOW - 600,
            this_device: Some(ThisDevice {
                device_id: DeviceId(1),
                name: "ArcadiaPC".into(),
                virtual_ip: Ipv4Addr::new(100, 64, 0, 1),
                role: Some(me_role),
            }),
            coordinator: CoordinatorState {
                address: "example.duckdns.org:8443".into(),
                reachable: Some(true),
                last_ok: Some(NOW - 10),
                last_attempt: Some(NOW - 10),
            },
            server: None,
            peers: vec![
                peer(3, "Teléfono", Some(Role::Owner), Some(2 * 3600)),
                peer(10, "Sofi", Some(minecraft_guest()), Some(30 * 3600)),
                peer(2, "Arcadia_Laptop", Some(Role::Owner), Some(20)),
                peer(9, "Pablo", Some(minecraft_guest()), Some(40)),
            ],
            files: None,
        }
    }

    #[test]
    fn owner_sees_own_devices_then_guests_sorted_by_name() {
        let groups = device_groups(&mockup(Role::Owner), NOW);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].group, Group::Mine);
        let names: Vec<&str> = groups[0].rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["ArcadiaPC", "Arcadia_Laptop", "Teléfono"]);
        assert!(groups[0].rows[0].is_this());
        assert_eq!(groups[0].rows[1].presence, Presence::Online);
        assert_eq!(
            groups[0].rows[2].presence,
            Presence::Offline(Some(NOW - 7200))
        );
        assert_eq!(groups[1].group, Group::Guests);
        let names: Vec<&str> = groups[1].rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Pablo", "Sofi"]);
        assert_eq!(groups[0].rows[1].transferred, 1024);
    }

    #[test]
    fn guest_sees_itself_and_what_is_shared_with_it() {
        let mut status = mockup(Role::guest([(DeviceId(1), [MINECRAFT_PORT])]));
        status.peers = vec![peer(2, "ArcadiaPC", Some(Role::Owner), Some(5))];
        let groups = device_groups(&status, NOW);
        assert_eq!(groups[0].group, Group::Mine);
        assert_eq!(groups[0].rows.len(), 1);
        assert_eq!(groups[1].group, Group::Shared);
        assert_eq!(groups[1].rows[0].name, "ArcadiaPC");
    }

    #[test]
    fn unknown_roles_count_as_own_devices_and_stale_status_means_offline() {
        let mut status = mockup(Role::Owner);
        for p in &mut status.peers {
            p.role = None;
        }
        let groups = device_groups(&status, NOW);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].rows.len(), 5);

        status.updated = NOW - 1000;
        let groups = device_groups(&status, NOW);
        assert!(groups[0]
            .rows
            .iter()
            .all(|r| r.is_this() || matches!(r.presence, Presence::Offline(_))));
    }

    #[test]
    fn rows_read_like_the_mockup() {
        let status = mockup(Role::Owner);
        let groups = device_groups(&status, NOW);
        let me = Some(DeviceId(1));
        let t = es();
        let rows = &groups[0].rows;
        assert_eq!(row_subtitle(&t, &rows[0], me), "Este equipo · 100.64.0.1");
        assert_eq!(row_subtitle(&t, &rows[1], me), "100.64.0.2 · directo");
        assert_eq!(row_subtitle(&t, &rows[2], me), "100.64.0.3");
        assert_eq!(
            row_subtitle(&t, &groups[1].rows[0], me),
            "100.64.0.9 · solo Minecraft"
        );
        assert_eq!(
            row_state(&t, &rows[0], &status, NOW),
            (Dot::Ok, "En línea".into())
        );
        assert_eq!(
            row_state(&t, &rows[1], &status, NOW),
            (Dot::Ok, "conectado".into())
        );
        assert_eq!(
            row_state(&t, &rows[2], &status, NOW),
            (Dot::Offline, "hace 2 h".into())
        );
        assert_eq!(
            row_state(&t, &groups[1].rows[0], &status, NOW),
            (Dot::Guest, "conectado".into())
        );
        assert_eq!(
            row_state(&t, &groups[1].rows[1], &status, NOW),
            (Dot::Offline, "ayer".into())
        );
        let mut laptop = rows[1].clone();
        laptop.latency_ms = Some(14);
        assert_eq!(row_state(&en(), &laptop, &status, NOW).1, "14 ms");
        let mut with_server = status.clone();
        with_server.server = Some(ServerState::default());
        assert_eq!(row_state(&t, &rows[0], &with_server, NOW).1, "Servidor");
    }

    #[test]
    fn relative_times() {
        let (t, e) = (es(), en());
        assert_eq!(relative_time(&t, 2), "ahora mismo");
        assert_eq!(relative_time(&t, 5), "hace 5 s");
        assert_eq!(relative_time(&t, 300), "hace 5 min");
        assert_eq!(relative_time(&t, 2 * 3600 + 59), "hace 2 h");
        assert_eq!(relative_time(&t, 86_400), "ayer");
        assert_eq!(relative_time(&t, 3 * 86_400), "hace 3 días");
        assert_eq!(relative_time(&e, 7200), "2 h ago");
        assert_eq!(relative_time(&e, 100_000), "yesterday");
        assert_eq!(since(&e, NOW + 5, NOW), "just now", "clock skew");
    }

    #[test]
    fn bytes_and_latency() {
        let (t, e) = (es(), en());
        assert_eq!(bytes_text(&t, 0), "0 B");
        assert_eq!(bytes_text(&t, 1023), "1023 B");
        assert_eq!(bytes_text(&t, 1536), "1,5 KB");
        assert_eq!(bytes_text(&e, 1536), "1.5 KB");
        assert_eq!(bytes_text(&t, 1_288_490_189), "1,2 GB");
        assert_eq!(bytes_text(&t, 50 * 1024 * 1024), "50 MB");
        assert_eq!(bytes_text(&t, 10_485_000), "10 MB");
        assert_eq!(bytes_text(&t, 5000 * 1024 * 1024 * 1024), "5000 GB");
        assert_eq!(latency_text(&t, 14), "14 ms");
    }

    #[test]
    fn guest_access() {
        let t = es();
        let mc = minecraft_guest();
        assert_eq!(
            guest_access_text(&t, &mc, Some(DeviceId(1))),
            "solo Minecraft"
        );
        let two = Role::guest([(DeviceId(1), vec![8080, 8081]), (DeviceId(2), vec![22])]);
        assert_eq!(
            guest_access_text(&t, &two, Some(DeviceId(1))),
            "puertos 8080, 8081"
        );
        assert_eq!(guest_access_text(&t, &two, Some(DeviceId(2))), "puerto 22");
        assert_eq!(guest_access_text(&en(), &two, None), "ports 22, 8080, 8081");
        assert_eq!(guest_access_text(&t, &Role::default(), None), "sin acceso");
        assert_eq!(guest_access_text(&t, &Role::Owner, None), "");
    }

    #[test]
    fn detail_panel() {
        let status = mockup(Role::Owner);
        let groups = device_groups(&status, NOW);
        let t = es();
        let laptop = &groups[0].rows[1];
        assert_eq!(
            detail_subtitle(&t, laptop, NOW),
            (Dot::Ok, "Conectado por ruta directa".into())
        );
        assert_eq!(
            detail_subtitle(&t, &groups[0].rows[2], NOW).1,
            "Sin conexión · visto por última vez hace 2 h"
        );
        assert_eq!(
            detail_subtitle(&t, &groups[0].rows[0], NOW).1,
            "Este equipo · 100.64.0.1"
        );
        let conn = connection_fields(&t, laptop);
        assert_eq!(conn[0], ("Ruta".into(), "Directa (UDP)".into(), true));
        assert_eq!(conn[1].1, "Sin medir todavía");
        assert_eq!(conn[2].1, "1,0 KB");
        assert_eq!(conn[3].1, "WireGuard");
        let dev = device_fields(&t, &groups[1].rows[0], Some(DeviceId(1)), NOW);
        assert_eq!(dev[0], ("IP virtual".into(), "100.64.0.9".into()));
        assert_eq!(dev[1].1, "Persona invitada · solo Minecraft");
        assert_eq!(dev[2].1, "203.0.113.9:41641");
        assert_eq!(dev[3].1, "hace 40 s");
        assert_eq!(device_fields(&t, &groups[0].rows[0], None, NOW).len(), 2);
    }

    #[test]
    fn status_band() {
        let t = es();
        let missing = band(&t, None, NOW);
        assert_eq!(missing.dot, Dot::Offline);
        assert_eq!(missing.title, "Servicio de red detenido");
        assert!(missing.lines[0].contains(INSTALL_COMMAND));

        let mut s = mockup(Role::Owner);
        let ok = band(&t, Some(&s), NOW);
        assert_eq!(ok.dot, Dot::Ok);
        assert_eq!(ok.title, "Coordinador conectado");
        assert_eq!(ok.lines, ["Última sincronización hace 10 s"]);

        s.coordinator.reachable = Some(false);
        s.coordinator.last_attempt = Some(NOW - 30);
        let down = band(&t, Some(&s), NOW);
        assert_eq!(down.dot, Dot::Warn);
        assert_eq!(down.lines, ["Último intento hace 30 s"]);

        s.coordinator.reachable = Some(true);
        s.server = Some(ServerState {
            duckdns_name: Some("example.duckdns.org".into()),
            ports_open: Some(2),
            ports_total: Some(2),
            checked: Some(NOW - 300),
            ..ServerState::default()
        });
        let server = band(&t, Some(&s), NOW);
        assert_eq!(server.title, "Servidor activo");
        assert_eq!(
            server.lines,
            [
                "example.duckdns.org",
                "2 puertos abiertos, comprobado hace 5 min",
                "Última sincronización hace 10 s"
            ]
        );
        s.server.as_mut().unwrap().ports_open = Some(1);
        assert_eq!(
            band(&en(), Some(&s), NOW).lines[1],
            "1 of 2 ports open, checked 5 min ago"
        );

        s.updated = NOW - 600;
        let stale = band(&t, Some(&s), NOW);
        assert_eq!(stale.title, "Servicio de red detenido");
        assert_eq!(stale.lines, ["Última actualización hace 10 min"]);
    }

    fn port(port: u16, state: PortState, ago: Option<u64>, via: Option<&str>) -> PortCheck {
        PortCheck {
            port,
            state,
            checked: ago.map(|a| (NOW - a) as i64),
            via: via.map(String::from),
        }
    }

    /// The block the agent writes from `/v1/server`.
    fn server(tcp: PortCheck, udp: PortCheck) -> ServerState {
        use nexus_core::proto::server::{DuckDnsStatus, ServerStatus};
        ServerState::from_status(&ServerStatus {
            duckdns_name: Some("example.duckdns.org".into()),
            public_ip: Some("203.0.113.7".parse().unwrap()),
            duckdns: Some(DuckDnsStatus {
                result: DuckDnsResult::Ok,
                checked: (NOW - 60) as i64,
            }),
            tcp,
            udp,
        })
    }

    #[test]
    fn status_band_from_the_server_status() {
        let t = es();
        let mut s = mockup(Role::Owner);

        // Like the mockup: name (and public IP), both ports open.
        s.server = Some(server(
            port(8443, PortState::Open, Some(300), None),
            port(41641, PortState::Open, Some(120), Some("Arcadia_Laptop")),
        ));
        let b = band(&t, Some(&s), NOW);
        assert_eq!(b.dot, Dot::Ok);
        assert_eq!(b.title, "Servidor activo");
        assert_eq!(
            b.lines,
            [
                "example.duckdns.org · 203.0.113.7",
                "2 puertos abiertos, comprobado hace 5 min",
                "Última sincronización hace 10 s"
            ]
        );

        // UDP not verified yet: hidden; TCP shown on its own.
        s.server = Some(server(
            port(8443, PortState::Open, Some(300), None),
            PortCheck::unknown(41641),
        ));
        assert_eq!(
            band(&t, Some(&s), NOW).lines[1],
            "TCP 8443 abierto, comprobado hace 5 min"
        );
        assert_eq!(
            band(&en(), Some(&s), NOW).lines[1],
            "TCP 8443 open, checked 5 min ago"
        );

        // TCP closed: a warning dot and the closed port named.
        s.server = Some(server(
            port(8443, PortState::Closed, Some(60), None),
            port(41641, PortState::Open, Some(120), Some("Arcadia_Laptop")),
        ));
        let b = band(&t, Some(&s), NOW);
        assert_eq!(b.dot, Dot::Warn);
        assert_eq!(b.lines[1], "TCP 8443 cerrado, comprobado hace 1 min");
        assert_eq!(b.lines[2], "UDP 41641 abierto, comprobado hace 2 min");

        // Nothing known: only the name; no DuckDNS: the public IP.
        let mut bare = server(PortCheck::unknown(8443), PortCheck::unknown(41641));
        bare.public_ip = None;
        s.server = Some(bare.clone());
        assert_eq!(
            band(&t, Some(&s), NOW).lines,
            ["example.duckdns.org", "Última sincronización hace 10 s"]
        );
        bare.duckdns_name = None;
        bare.duckdns = None;
        bare.public_ip = Some("203.0.113.7".parse().unwrap());
        s.server = Some(bare.clone());
        assert_eq!(band(&t, Some(&s), NOW).lines[0], "IP pública 203.0.113.7");
        bare.public_ip = None;
        s.server = Some(bare);
        let b = band(&t, Some(&s), NOW);
        assert_eq!(b.title, "Servidor activo");
        assert_eq!(b.lines, ["Última sincronización hace 10 s"]);

        // DuckDNS refused the update: said in the band.
        let mut ko = server(PortCheck::unknown(8443), PortCheck::unknown(41641));
        ko.duckdns.as_mut().unwrap().result = DuckDnsResult::Ko;
        s.server = Some(ko);
        let lines = band(&en(), Some(&s), NOW).lines;
        assert_eq!(lines[1], en().t("app.band.duckdns_ko"));
    }

    #[test]
    fn tray_line_and_agent_state() {
        let t = en();
        let s = mockup(Role::Owner);
        assert_eq!(
            tray_status(&t, Some(&s), NOW),
            "Coordinator reachable · 3 of 5 devices online"
        );
        assert_eq!(tray_status(&t, None, NOW), "Network service stopped");
        assert_eq!(agent_state(None, NOW), AgentState::Missing);
        assert_eq!(agent_state(Some(&s), NOW), AgentState::Running);
        assert_eq!(agent_state(Some(&s), NOW + 1000), AgentState::Stale);
    }

    #[test]
    fn units_stay_with_their_numbers() {
        assert_eq!(
            keep_units("Última sincronización hace 24 s"),
            "Última sincronización hace 24\u{a0}s"
        );
        assert_eq!(
            keep_units("3 de 5 · 1,2 GB"),
            "3\u{a0}de 5\u{a0}· 1,2\u{a0}GB"
        );
        assert_eq!(keep_units("no numbers here"), "no numbers here");
    }
}
