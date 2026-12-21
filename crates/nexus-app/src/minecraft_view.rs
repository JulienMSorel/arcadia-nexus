//! The Minecraft screens' logic, without egui or I/O (P2-06, mockups
//! `Invitado.dc.html` and `MinecraftDueno.dc.html`): which servers a guest
//! sees, which owner device hosts the server, the "guest view only"
//! decision, who has access, and every text (players, version, MOTD,
//! why a server is offline). `gui::guest` and `gui::minecraft` draw it;
//! `mc_worker` pings the servers on a background thread.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddrV4};

use nexus_core::device::{DeviceId, Role};
use nexus_core::proto::{PeersResponse, Reach};
use nexus_ports::{ModLoader, OfflineReason, PingReply, Players, ServerStatus};

use crate::i18n::Texts;
use crate::invites_view::{
    device_name, join_names, port_removal, GuestPort, PortRemoval, Snapshot,
};
use crate::status::StatusFile;
use crate::view::MINECRAFT_PORT;

/// A server to ask for its status: on which device and port, where the
/// window sends the ping, and the address people type into Minecraft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub device: DeviceId,
    pub device_name: String,
    pub virtual_ip: Ipv4Addr,
    pub port: u16,
    /// `127.0.0.1` for a server on this device, else the virtual IP.
    pub probe: Ipv4Addr,
}

impl Target {
    /// `100.64.0.1:25565`: what goes into Minecraft's "Server Address".
    pub fn address(&self) -> String {
        format!("{}:{}", self.virtual_ip, self.port)
    }

    /// Where the window pings it (the key of its result).
    pub fn probe_at(&self) -> SocketAddrV4 {
        SocketAddrV4::new(self.probe, self.port)
    }
}

/// What the window knows about one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// Not asked yet, or the first answer is on its way.
    Checking,
    Online(PingReply),
    Offline(OfflineReason),
}

impl Probe {
    pub fn online(&self) -> Option<&PingReply> {
        match self {
            Probe::Online(reply) => Some(reply),
            _ => None,
        }
    }
}

// ------------------------------------------------------------- the guest

/// Does the window show only the guest's simple view? Yes when this device
/// is a guest: the coordinator's live answer wins over `status.json`; an
/// unknown role keeps the normal window.
pub fn guest_view_only(status_role: Option<&Role>, live_role: Option<&Role>) -> bool {
    matches!(live_role.or(status_role), Some(Role::Guest { .. }))
}

/// Minecraft's port first, then the others in order.
fn port_order(a: u16, b: u16) -> std::cmp::Ordering {
    (a != MINECRAFT_PORT, a).cmp(&(b != MINECRAFT_PORT, b))
}

fn sort_targets(targets: &mut [Target]) {
    targets.sort_by(|a, b| {
        a.device_name
            .to_lowercase()
            .cmp(&b.device_name.to_lowercase())
            .then(a.device.cmp(&b.device))
            .then(port_order(a.port, b.port))
    });
}

/// The guest's servers from `status.json`: one per port it may reach on
/// each owner device it sees (every reachable port is asked; 25565 is the
/// usual one). Each peer's `reach` says the ports; a peer without it (a
/// file from before P3-06), or with `all` (not a guest's answer), falls
/// back to the ports this device's own role gives it there. A device the
/// guest does not see yet is left out (no address to show).
pub fn guest_targets_from_status(status: &StatusFile) -> Vec<Target> {
    let Some(Role::Guest { access }) = status.this_device.as_ref().and_then(|d| d.role.as_ref())
    else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for peer in &status.peers {
        let ports = match &peer.reach {
            Some(Reach::Ports { ports }) => Some(ports),
            Some(Reach::All) | None => access.get(&peer.device_id),
        };
        for port in ports.into_iter().flatten() {
            targets.push(Target {
                device: peer.device_id,
                device_name: peer.name.clone(),
                virtual_ip: peer.virtual_ip,
                port: *port,
                probe: peer.virtual_ip,
            });
        }
    }
    sort_targets(&mut targets);
    targets
}

/// The same from the coordinator's live answer (each peer's `reach`).
pub fn guest_targets_from_peers(peers: &PeersResponse) -> Vec<Target> {
    let mut targets = Vec::new();
    for peer in &peers.peers {
        let ports: BTreeSet<u16> = match &peer.reach {
            Reach::Ports { ports } => ports.clone(),
            // Not a guest's answer: only the usual port.
            Reach::All => BTreeSet::from([MINECRAFT_PORT]),
        };
        for port in ports {
            targets.push(Target {
                device: peer.device.device_id,
                device_name: peer.device.name.clone(),
                virtual_ip: peer.device.virtual_ip,
                port,
                probe: peer.device.virtual_ip,
            });
        }
    }
    sort_targets(&mut targets);
    targets
}

/// The name in "Connected to <name>'s network". Nothing in the network
/// names a person, so this is the owner device the guest reaches when
/// there is exactly one; with none or several the text stays neutral.
pub fn network_name(targets: &[Target]) -> Option<String> {
    let devices: BTreeSet<DeviceId> = targets.iter().map(|t| t.device).collect();
    match devices.len() {
        1 => targets.first().map(|t| t.device_name.clone()),
        _ => None,
    }
}

/// Splits `template` into runs of plain text (`false`) and the values of
/// its `{name}` holes (`true`, drawn highlighted). Holes not in `args` stay
/// as written.
pub fn runs(template: &str, args: &[(&str, &str)]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut push = |text: &str, strong: bool| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((last, s)) if *s == strong && !strong => last.push_str(text),
            _ => out.push((text.to_string(), strong)),
        }
    };
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|c| open + c) else {
            break;
        };
        let name = &rest[open + 1..close];
        push(&rest[..open], false);
        match args.iter().find(|(n, _)| *n == name) {
            Some((_, value)) => push(value, true),
            None => push(&rest[open..=close], false),
        }
        rest = &rest[close + 1..];
    }
    push(rest, false);
    out
}

/// The header: "Conectado a la red de **ArcadiaPC** · acceso de persona
/// invitada", or the neutral line.
pub fn guest_network_runs(t: &Texts, owner: Option<&str>) -> Vec<(String, bool)> {
    match owner {
        Some(name) => runs(&t.t("minecraft.guest.network"), &[("owner", name)]),
        None => runs(&t.t("minecraft.guest.network_unknown"), &[]),
    }
}

/// The note: "Desde aquí solo llegas al puerto **25565** de **ArcadiaPC**.
/// Nada más de la red de **ArcadiaPC** es visible para ti, ...".
pub fn guest_reach_runs(t: &Texts, targets: &[Target], owner: Option<&str>) -> Vec<(String, bool)> {
    let mut out = match targets {
        [] => Vec::new(),
        [one] => runs(
            &t.t("minecraft.guest.reach"),
            &[
                ("port", &one.port.to_string()),
                ("device", &one.device_name),
            ],
        ),
        many => {
            let items: Vec<String> = many
                .iter()
                .map(|x| {
                    t.tf(
                        "minecraft.guest.reach_item",
                        &[("port", &x.port.to_string()), ("device", &x.device_name)],
                    )
                })
                .collect();
            runs(
                &t.t("minecraft.guest.reach_many"),
                &[("list", &join_names(t, &items))],
            )
        }
    };
    if !out.is_empty() {
        out.push((" ".to_string(), false));
    }
    let rest = match owner {
        Some(name) => runs(&t.t("minecraft.guest.reach_rest"), &[("owner", name)]),
        None => runs(&t.t("minecraft.guest.reach_rest_any"), &[]),
    };
    out.extend(rest);
    out
}

/// "Cómo entrar": the three steps, the names to find highlighted. Without
/// a known version the first step names only the edition.
pub fn how_to_steps(t: &Texts, version: Option<&str>) -> Vec<Vec<(String, bool)>> {
    let first = match version {
        Some(v) => runs(&t.t("minecraft.how.step1"), &[("version", v)]),
        None => runs(&t.t("minecraft.how.step1_any"), &[]),
    };
    vec![
        first,
        runs(
            &t.t("minecraft.how.step2"),
            &[("menu", &t.t("minecraft.how.menu"))],
        ),
        runs(
            &t.t("minecraft.how.step3"),
            &[("field", &t.t("minecraft.how.field"))],
        ),
    ]
}

// ------------------------------------------------------------- the owner

/// Where the owner's server may run, in the order they are preferred:
/// this device (pinged on `127.0.0.1`), then the other owner devices by
/// name (on their virtual IPs), all on 25565. Devices whose role is not
/// known yet are left out.
pub fn owner_candidates(status: &StatusFile) -> Vec<Target> {
    let mut list = Vec::new();
    if let Some(me) = &status.this_device {
        list.push(Target {
            device: me.device_id,
            device_name: me.name.clone(),
            virtual_ip: me.virtual_ip,
            port: MINECRAFT_PORT,
            probe: Ipv4Addr::LOCALHOST,
        });
    }
    let mut others: Vec<Target> = status
        .peers
        .iter()
        .filter(|p| p.role.as_ref().is_some_and(Role::is_owner))
        .map(|p| Target {
            device: p.device_id,
            device_name: p.name.clone(),
            virtual_ip: p.virtual_ip,
            port: MINECRAFT_PORT,
            probe: p.virtual_ip,
        })
        .collect();
    sort_targets(&mut others);
    list.extend(others);
    list
}

/// The owner's server as the screen shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerState {
    /// No device answered, and some have not been asked yet.
    Searching,
    /// The first candidate that answers (index into the candidates).
    Online(usize),
    /// Every candidate was asked and none answered.
    Offline,
}

/// Which device hosts the server: the first candidate that answers.
pub fn owner_state(probes: &[Probe]) -> OwnerState {
    if let Some(i) = probes.iter().position(|p| p.online().is_some()) {
        OwnerState::Online(i)
    } else if probes.is_empty() || probes.contains(&Probe::Checking) {
        OwnerState::Searching
    } else {
        OwnerState::Offline
    }
}

/// A row of "Quién tiene acceso".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRow {
    pub id: DeviceId,
    pub name: String,
    /// "puerto 25565 en ArcadiaPC · jugando".
    pub detail: String,
    /// What "Quitar acceso" asks: only this port on the host goes, or the
    /// whole device when it is the guest's last port.
    pub removal: PortRemoval,
}

/// Guest devices with their roles, from the coordinator's last answer
/// (P2-04's invite worker).
pub fn guests_from_snapshot(snap: &Snapshot) -> Vec<(DeviceId, String, Role)> {
    snap.peers
        .peers
        .iter()
        .filter(|p| !p.device.role.is_owner())
        .map(|p| {
            (
                p.device.device_id,
                p.device.name.clone(),
                p.device.role.clone(),
            )
        })
        .collect()
}

/// The same from `status.json`, until the coordinator answered.
pub fn guests_from_status(status: &StatusFile) -> Vec<(DeviceId, String, Role)> {
    status
        .peers
        .iter()
        .filter_map(|p| match &p.role {
            Some(role @ Role::Guest { .. }) => Some((p.device_id, p.name.clone(), role.clone())),
            _ => None,
        })
        .collect()
}

/// Device names from `status.json` (this device and its peers), for the
/// texts until the coordinator answered.
pub fn names_from_status(status: &StatusFile) -> BTreeMap<DeviceId, String> {
    status
        .this_device
        .iter()
        .map(|d| (d.device_id, d.name.clone()))
        .chain(status.peers.iter().map(|p| (p.device_id, p.name.clone())))
        .collect()
}

/// Is `name` one of the players the server lists? Device names and
/// Minecraft names are separate things, so this only marks a guest as
/// "playing" when its device carries the same name (case and spaces
/// ignored).
fn plays(name: &str, sample: &[String]) -> bool {
    let name = name.trim().to_lowercase();
    !name.is_empty() && sample.iter().any(|s| s.trim().to_lowercase() == name)
}

/// The guests that may reach the host's port on the `host` device, by
/// name. `names` are the devices' names, for what a guest keeps.
pub fn access_rows(
    t: &Texts,
    guests: &[(DeviceId, String, Role)],
    names: &BTreeMap<DeviceId, String>,
    host: &Target,
    sample: &[String],
) -> Vec<AccessRow> {
    let mut rows: Vec<AccessRow> = guests
        .iter()
        .filter_map(|(id, name, role)| {
            let Role::Guest { access } = role else {
                return None;
            };
            let at = GuestPort {
                guest: *id,
                device: host.device,
                port: host.port,
            };
            // None: this guest does not have the port.
            let removal = port_removal(t, name, access, at, &|d| device_name(t, names, d))?;
            let mut detail = t.tf(
                "minecraft.access.port_on",
                &[
                    ("port", &host.port.to_string()),
                    ("device", &host.device_name),
                ],
            );
            if plays(name, sample) {
                detail = format!("{detail} · {}", t.t("minecraft.access.playing"));
            }
            Some(AccessRow {
                id: *id,
                name: name.clone(),
                detail,
                removal,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    rows
}

// ------------------------------------------------------------------ texts

/// "1.21.1 NeoForge": the version the server sends plus its mod loader
/// when the name does not say it already; "1.21.1 (con mods)" when the
/// server is modded without saying how.
pub fn version_text(t: &Texts, status: &ServerStatus) -> String {
    let name = status.version.name.trim();
    let name = if name.is_empty() {
        t.t("minecraft.version.unknown")
    } else {
        name.to_string()
    };
    let lower = name.to_lowercase();
    match status.mod_loader {
        Some(ModLoader::NeoForge) if !lower.contains("neoforge") => format!("{name} NeoForge"),
        Some(ModLoader::Forge) if !lower.contains("forge") => format!("{name} Forge"),
        Some(ModLoader::Unknown) => t.tf("minecraft.version.modded", &[("version", &name)]),
        _ => name,
    }
}

/// The guest card's status line: "En línea · 3 de 10 jugadores".
pub fn online_line(t: &Texts, players: Option<&Players>) -> String {
    match players {
        Some(p) => t.tf(
            "minecraft.online.players",
            &[
                ("online", &p.online.to_string()),
                ("max", &p.max.to_string()),
            ],
        ),
        None => t.t("minecraft.online"),
    }
}

/// The owner card's second line: "1.21.1 NeoForge · puerto 25565 ·
/// responde en 2 ms".
pub fn owner_detail(t: &Texts, reply: &PingReply, port: u16) -> String {
    t.tf(
        "minecraft.owner.detail",
        &[
            ("version", &version_text(t, &reply.status)),
            ("port", &port.to_string()),
            ("ms", &reply.latency_ms.to_string()),
        ],
    )
}

/// The MOTD in quotes, or nothing when the server has none.
pub fn motd_text(motd: &str) -> Option<String> {
    let lines: Vec<&str> = motd
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    (!lines.is_empty()).then(|| format!("\u{201c}{}\u{201d}", lines.join("\n")))
}

/// "Jugando ahora": the names the server lists (and "+2 más" for those it
/// leaves out), or a sentence when there is nothing to list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    pub chips: Vec<String>,
    pub note: Option<String>,
}

pub fn playing(t: &Texts, players: Option<&Players>) -> Playing {
    let Some(p) = players else {
        return Playing {
            chips: Vec::new(),
            note: Some(t.t("minecraft.players.unknown")),
        };
    };
    let mut chips: Vec<String> = Vec::new();
    for name in &p.sample {
        let name = name.trim();
        if !name.is_empty() && !chips.iter().any(|c| c == name) {
            chips.push(name.to_string());
        }
    }
    if p.online == 0 {
        return Playing {
            chips: Vec::new(),
            note: Some(t.t("minecraft.players.nobody")),
        };
    }
    if chips.is_empty() {
        return Playing {
            chips,
            note: Some(t.tf("minecraft.players.hidden", &[("n", &p.online.to_string())])),
        };
    }
    let listed = chips.len() as u32;
    if p.online > listed {
        chips.push(t.tf(
            "minecraft.players.more",
            &[("n", &(p.online - listed).to_string())],
        ));
    }
    Playing { chips, note: None }
}

/// Why a server counts as offline, as a sentence.
pub fn offline_text(t: &Texts, reason: OfflineReason) -> String {
    t.t(match reason {
        OfflineReason::Refused => "minecraft.offline.refused",
        OfflineReason::Timeout => "minecraft.offline.timeout",
        OfflineReason::Network => "minecraft.offline.network",
        OfflineReason::Unresolved => "minecraft.offline.unresolved",
        OfflineReason::Malformed => "minecraft.offline.malformed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use crate::status::{PeerEntry, ThisDevice};
    use nexus_core::identity::PublicKey;
    use nexus_core::proto::{DeviceRecord, Peer};
    use nexus_ports::Version;

    fn en() -> Texts {
        Texts::new(Lang::En)
    }
    fn es() -> Texts {
        Texts::new(Lang::Es)
    }

    const PC: DeviceId = DeviceId(1);
    const LAPTOP: DeviceId = DeviceId(2);

    fn ip(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(100, 64, 0, n)
    }

    fn entry(id: u64, name: &str, role: Option<Role>) -> PeerEntry {
        PeerEntry {
            device_id: DeviceId(id),
            name: name.into(),
            virtual_ip: ip(id as u8),
            role,
            reach: None,
            endpoint: None,
            path: None,
            last_handshake: None,
            tx_bytes: 0,
            rx_bytes: 0,
            latency_ms: None,
        }
    }

    fn status(me: (u64, &str, Option<Role>), peers: Vec<PeerEntry>) -> StatusFile {
        StatusFile {
            format: 1,
            this_device: Some(ThisDevice {
                device_id: DeviceId(me.0),
                name: me.1.into(),
                virtual_ip: ip(me.0 as u8),
                role: me.2,
            }),
            peers,
            ..StatusFile::default()
        }
    }

    /// Pablo's device: a guest with Minecraft on the PC.
    fn guest_status() -> StatusFile {
        status(
            (9, "Pablo", Some(Role::guest([(PC, [MINECRAFT_PORT])]))),
            vec![entry(1, "ArcadiaPC", Some(Role::Owner))],
        )
    }

    /// The owner's PC: the laptop, the phone, and the guests Pablo and
    /// Sofi with Minecraft on the PC (Sofi also 8080 on the laptop).
    fn owner_status() -> StatusFile {
        status(
            (1, "ArcadiaPC", Some(Role::Owner)),
            vec![
                entry(3, "Teléfono", Some(Role::Owner)),
                entry(
                    10,
                    "Sofi",
                    Some(Role::guest([
                        (PC, vec![MINECRAFT_PORT]),
                        (LAPTOP, vec![8080]),
                    ])),
                ),
                entry(2, "Arcadia_Laptop", Some(Role::Owner)),
                entry(9, "Pablo", Some(Role::guest([(PC, [MINECRAFT_PORT])]))),
                entry(11, "Tomi", Some(Role::guest([(LAPTOP, [MINECRAFT_PORT])]))),
                entry(12, "Nuevo", None),
            ],
        )
    }

    fn reply(name: &str, loader: Option<ModLoader>, players: Option<Players>) -> PingReply {
        PingReply {
            status: ServerStatus {
                version: Version {
                    name: name.into(),
                    protocol: 767,
                },
                players,
                motd: "Bienvenides a la Arcadia".into(),
                mod_loader: loader,
                has_favicon: false,
            },
            latency_ms: 2,
        }
    }

    fn players(online: u32, max: u32, sample: &[&str]) -> Players {
        Players {
            online,
            max,
            sample: sample.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn only_a_guest_device_gets_the_simple_view() {
        let guest = Role::guest([(PC, [MINECRAFT_PORT])]);
        assert!(guest_view_only(Some(&guest), None));
        assert!(!guest_view_only(Some(&Role::Owner), None));
        assert!(!guest_view_only(None, None), "unknown keeps the window");
        // The coordinator's live answer wins over the file.
        assert!(!guest_view_only(Some(&guest), Some(&Role::Owner)));
        assert!(guest_view_only(Some(&Role::Owner), Some(&guest)));
        assert!(guest_view_only(None, Some(&guest)));
    }

    #[test]
    fn a_guest_sees_one_card_per_reachable_port() {
        let targets = guest_targets_from_status(&guest_status());
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].address(), "100.64.0.1:25565");
        assert_eq!(targets[0].probe_at().to_string(), "100.64.0.1:25565");
        assert_eq!(targets[0].device_name, "ArcadiaPC");
        assert_eq!(network_name(&targets).as_deref(), Some("ArcadiaPC"));

        // Two devices by name ("Arcadia_Laptop" sorts before "ArcadiaPC"),
        // several ports: Minecraft first on each device; a device the
        // guest does not see yet is left out.
        let s = status(
            (
                9,
                "Pablo",
                Some(Role::guest([
                    (PC, vec![25575, MINECRAFT_PORT]),
                    (LAPTOP, vec![8080]),
                    (DeviceId(7), vec![MINECRAFT_PORT]),
                ])),
            ),
            vec![
                entry(2, "Arcadia_Laptop", Some(Role::Owner)),
                entry(1, "ArcadiaPC", Some(Role::Owner)),
            ],
        );
        let addresses: Vec<String> = guest_targets_from_status(&s)
            .iter()
            .map(Target::address)
            .collect();
        assert_eq!(
            addresses,
            ["100.64.0.2:8080", "100.64.0.1:25565", "100.64.0.1:25575"]
        );
        assert_eq!(network_name(&guest_targets_from_status(&s)), None);

        // An owner's file, or no role yet: nothing.
        assert!(guest_targets_from_status(&owner_status()).is_empty());
        let mut unknown = guest_status();
        unknown.this_device.as_mut().unwrap().role = None;
        assert!(guest_targets_from_status(&unknown).is_empty());
        assert_eq!(network_name(&[]), None);
    }

    #[test]
    fn a_peers_reach_wins_over_this_devices_older_role() {
        let addresses = |s: &StatusFile| -> Vec<String> {
            guest_targets_from_status(s)
                .iter()
                .map(Target::address)
                .collect()
        };
        let ports = |list: &[u16]| {
            Some(Reach::Ports {
                ports: list.iter().copied().collect(),
            })
        };
        // The role still says 25565 on the PC only; the last sync says
        // 25575 there and 8080 on the laptop.
        let mut s = guest_status();
        s.peers[0].reach = ports(&[25575]);
        s.peers.push(entry(2, "Arcadia_Laptop", Some(Role::Owner)));
        s.peers[1].reach = ports(&[8080]);
        assert_eq!(addresses(&s), ["100.64.0.2:8080", "100.64.0.1:25575"]);

        // Per peer: one without reach (an old file) falls back to the role,
        // and so does "all", which no guest is told.
        s.peers[0].reach = None;
        assert_eq!(addresses(&s), ["100.64.0.2:8080", "100.64.0.1:25565"]);
        s.peers[0].reach = Some(Reach::All);
        assert_eq!(addresses(&s), ["100.64.0.2:8080", "100.64.0.1:25565"]);

        // Nothing reachable: no card, whatever the role said.
        s.peers[0].reach = ports(&[]);
        s.peers[1].reach = ports(&[]);
        assert!(addresses(&s).is_empty());
    }

    #[test]
    fn the_live_peer_list_gives_the_same_cards() {
        let record = |id: u64, name: &str, role: Role| DeviceRecord {
            device_id: DeviceId(id),
            name: name.into(),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            virtual_ip: ip(id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        };
        let peers = PeersResponse {
            me: record(9, "Pablo", Role::guest([(PC, [MINECRAFT_PORT, 25575])])),
            peers: vec![Peer {
                device: record(1, "ArcadiaPC", Role::Owner),
                reach: Reach::Ports {
                    ports: BTreeSet::from([25575, MINECRAFT_PORT]),
                },
            }],
        };
        let targets = guest_targets_from_peers(&peers);
        let addresses: Vec<String> = targets.iter().map(Target::address).collect();
        assert_eq!(addresses, ["100.64.0.1:25565", "100.64.0.1:25575"]);
        assert_eq!(targets[0].probe, ip(1));
    }

    #[test]
    fn the_owner_asks_this_device_first_then_the_other_owner_devices() {
        let c = owner_candidates(&owner_status());
        let names: Vec<&str> = c.iter().map(|t| t.device_name.as_str()).collect();
        assert_eq!(names, ["ArcadiaPC", "Arcadia_Laptop", "Teléfono"]);
        assert_eq!(c[0].probe_at().to_string(), "127.0.0.1:25565");
        assert_eq!(c[0].address(), "100.64.0.1:25565");
        assert_eq!(c[1].probe_at().to_string(), "100.64.0.2:25565");
        assert!(c.iter().all(|t| t.port == MINECRAFT_PORT));
        assert!(owner_candidates(&StatusFile::default()).is_empty());
    }

    #[test]
    fn the_host_is_the_first_device_that_answers() {
        let on = Probe::Online(reply("1.21.1", None, None));
        let off = Probe::Offline(OfflineReason::Refused);
        assert_eq!(owner_state(&[]), OwnerState::Searching);
        assert_eq!(
            owner_state(&[Probe::Checking, off.clone()]),
            OwnerState::Searching
        );
        assert_eq!(
            owner_state(&[off.clone(), on.clone(), on.clone()]),
            OwnerState::Online(1)
        );
        // An answer wins even while others are still being asked.
        assert_eq!(
            owner_state(&[Probe::Checking, on.clone()]),
            OwnerState::Online(1)
        );
        assert_eq!(
            owner_state(&[off.clone(), Probe::Offline(OfflineReason::Timeout)]),
            OwnerState::Offline
        );
    }

    #[test]
    fn who_has_access_lists_guests_with_that_port_on_that_device() {
        let s = owner_status();
        let host = owner_candidates(&s)[0].clone();
        let t = es();
        let rows = access_rows(
            &t,
            &guests_from_status(&s),
            &names_from_status(&s),
            &host,
            &["sofi".into()],
        );
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Pablo", "Sofi"], "Tomi has Minecraft on the laptop");
        assert_eq!(rows[0].detail, "puerto 25565 en ArcadiaPC");
        assert_eq!(rows[1].detail, "puerto 25565 en ArcadiaPC · jugando");
        assert_eq!(rows[0].id, DeviceId(9));
        assert_eq!(
            access_rows(
                &en(),
                &guests_from_status(&s),
                &names_from_status(&s),
                &host,
                &[]
            )[1]
            .detail,
            "port 25565 on ArcadiaPC"
        );

        // "Quitar acceso": Pablo has nothing else, so his device would go;
        // Sofi keeps her port on the laptop.
        assert!(rows[0].removal.last);
        assert_eq!(rows[0].removal.title, "¿Quitar a Pablo de tu red?");
        assert!(!rows[1].removal.last);
        assert_eq!(
            rows[1].removal.at,
            GuestPort {
                guest: DeviceId(10),
                device: PC,
                port: MINECRAFT_PORT
            }
        );
        assert_eq!(
            rows[1].removal.title,
            "¿Quitar el acceso de Sofi al puerto 25565 en ArcadiaPC?"
        );
        assert!(
            rows[1]
                .removal
                .body
                .contains("puerto 8080 en Arcadia_Laptop"),
            "{}",
            rows[1].removal.body
        );

        // The laptop hosting: only Tomi.
        let laptop = owner_candidates(&s)[1].clone();
        let rows = access_rows(
            &t,
            &guests_from_status(&s),
            &names_from_status(&s),
            &laptop,
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Tomi");
        assert_eq!(rows[0].detail, "puerto 25565 en Arcadia_Laptop");
    }

    #[test]
    fn who_has_access_reads_the_coordinators_answer_too() {
        let record = |id: u64, name: &str, role: Role| DeviceRecord {
            device_id: DeviceId(id),
            name: name.into(),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            virtual_ip: ip(id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        };
        let peer = |id, name, role| Peer {
            device: record(id, name, role),
            reach: Reach::All,
        };
        let snap = Snapshot {
            peers: PeersResponse {
                me: record(1, "ArcadiaPC", Role::Owner),
                peers: vec![
                    peer(2, "Arcadia_Laptop", Role::Owner),
                    peer(9, "Pablo", Role::guest([(PC, [MINECRAFT_PORT])])),
                ],
            },
            invites: vec![],
        };
        let guests = guests_from_snapshot(&snap);
        assert_eq!(guests.len(), 1);
        let host = owner_candidates(&owner_status())[0].clone();
        let rows = access_rows(&es(), &guests, &snap.names(), &host, &[]);
        assert_eq!(rows[0].name, "Pablo");
    }

    #[test]
    fn versions_name_their_mod_loader_once() {
        let t = es();
        let v = |name: &str, loader| version_text(&t, &reply(name, loader, None).status);
        assert_eq!(v("1.21.1", Some(ModLoader::NeoForge)), "1.21.1 NeoForge");
        assert_eq!(
            v("NeoForge 1.21.1", Some(ModLoader::NeoForge)),
            "NeoForge 1.21.1"
        );
        assert_eq!(v("1.20.1", Some(ModLoader::Forge)), "1.20.1 Forge");
        assert_eq!(v("Forge 1.20.1", Some(ModLoader::Forge)), "Forge 1.20.1");
        assert_eq!(v("1.21.1", Some(ModLoader::Unknown)), "1.21.1 (con mods)");
        assert_eq!(
            version_text(
                &en(),
                &reply("1.21.1", Some(ModLoader::Unknown), None).status
            ),
            "1.21.1 (modded)"
        );
        assert_eq!(v("1.21.1", None), "1.21.1");
        assert_eq!(v("  ", None), "versión desconocida");
    }

    #[test]
    fn players_and_details_read_like_the_mockups() {
        let t = es();
        let p = players(3, 10, &["Greg_Arcano", "Sofi_mc", "Tomi2009"]);
        assert_eq!(online_line(&t, Some(&p)), "En línea · 3 de 10 jugadores");
        assert_eq!(online_line(&en(), Some(&p)), "Online · 3 of 10 players");
        assert_eq!(online_line(&t, None), "En línea");
        let r = reply("1.21.1", Some(ModLoader::NeoForge), Some(p));
        assert_eq!(
            owner_detail(&t, &r, 25565),
            "1.21.1 NeoForge · puerto 25565 · responde en 2 ms"
        );
        assert_eq!(
            owner_detail(&en(), &r, 25565),
            "1.21.1 NeoForge · port 25565 · answers in 2 ms"
        );
    }

    #[test]
    fn playing_now_lists_names_and_says_when_it_cannot() {
        let t = es();
        let p = playing(&t, Some(&players(3, 10, &["Greg", "Pablo", "Sofi"])));
        assert_eq!(p.chips, ["Greg", "Pablo", "Sofi"]);
        assert_eq!(p.note, None);
        // The server lists only some: the rest as "+N más".
        let p = playing(&t, Some(&players(5, 10, &["Greg", " Greg ", "", "Sofi"])));
        assert_eq!(p.chips, ["Greg", "Sofi", "+3 más"]);
        assert_eq!(
            playing(&en(), Some(&players(5, 10, &["Greg"]))).chips[1],
            "+4 more"
        );
        let p = playing(&t, Some(&players(0, 10, &[])));
        assert!(p.chips.is_empty());
        assert_eq!(p.note.as_deref(), Some("Nadie está jugando ahora."));
        let p = playing(&t, Some(&players(2, 10, &[])));
        assert_eq!(
            p.note.as_deref(),
            Some("2 jugando ahora; el servidor no comparte los nombres.")
        );
        let p = playing(&en(), None);
        assert!(p.chips.is_empty());
        assert!(p.note.is_some());
    }

    #[test]
    fn the_motd_is_quoted_and_trimmed() {
        assert_eq!(
            motd_text("  Bienvenides a la Arcadia ⚒ ").as_deref(),
            Some("\u{201c}Bienvenides a la Arcadia ⚒\u{201d}")
        );
        assert_eq!(
            motd_text("Line one\n  \n line two ").as_deref(),
            Some("\u{201c}Line one\nline two\u{201d}")
        );
        assert_eq!(motd_text(""), None);
        assert_eq!(motd_text(" \n "), None);
    }

    #[test]
    fn every_offline_reason_has_a_sentence_in_both_languages() {
        let reasons = [
            OfflineReason::Refused,
            OfflineReason::Timeout,
            OfflineReason::Network,
            OfflineReason::Unresolved,
            OfflineReason::Malformed,
        ];
        let mut seen = BTreeSet::new();
        for r in reasons {
            let (e, s) = (offline_text(&en(), r), offline_text(&es(), r));
            assert!(!e.starts_with("minecraft."), "{e}");
            assert!(!s.starts_with("minecraft."), "{s}");
            assert_ne!(e, s);
            assert!(seen.insert(e), "each reason says something different");
        }
    }

    #[test]
    fn runs_highlight_the_values() {
        assert_eq!(
            runs(
                "Conectado a la red de {owner} · acceso",
                &[("owner", "Greg")]
            ),
            vec![
                ("Conectado a la red de ".to_string(), false),
                ("Greg".to_string(), true),
                (" · acceso".to_string(), false),
            ]
        );
        assert_eq!(
            runs("{a}{b} {c}", &[("a", "1"), ("b", "2")]),
            vec![
                ("1".to_string(), true),
                ("2".to_string(), true),
                (" {c}".to_string(), false),
            ]
        );
        assert_eq!(runs("no holes", &[]), vec![("no holes".to_string(), false)]);
        assert_eq!(
            runs("open { only", &[]),
            vec![("open { only".to_string(), false)]
        );
        assert!(runs("", &[]).is_empty());
    }

    fn plain(r: &[(String, bool)]) -> String {
        r.iter().map(|(s, _)| s.as_str()).collect()
    }

    #[test]
    fn the_guest_texts_name_the_owner_device_or_stay_neutral() {
        let t = es();
        let header = guest_network_runs(&t, Some("ArcadiaPC"));
        assert_eq!(
            plain(&header),
            "Conectado a la red de ArcadiaPC · acceso de persona invitada"
        );
        assert!(header.contains(&("ArcadiaPC".to_string(), true)));
        assert!(!plain(&guest_network_runs(&t, None)).contains('{'));

        let targets = guest_targets_from_status(&guest_status());
        let note = guest_reach_runs(&t, &targets, Some("ArcadiaPC"));
        assert_eq!(
            plain(&note),
            "Desde aquí solo llegas al puerto 25565 de ArcadiaPC. Nada más de la red de \
             ArcadiaPC es visible para ti, y tu PC no queda expuesta."
        );
        assert!(note.contains(&("25565".to_string(), true)));
        let two = vec![
            targets[0].clone(),
            Target {
                port: 25575,
                ..targets[0].clone()
            },
        ];
        assert_eq!(
            plain(&guest_reach_runs(&en(), &two, None)),
            "From here you can only reach port 25565 on ArcadiaPC and port 25575 on \
             ArcadiaPC. Nothing else on that network is visible to you, and your PC \
             stays private."
        );

        let steps = how_to_steps(&t, Some("1.21.1 NeoForge"));
        assert_eq!(
            plain(&steps[0]),
            "Abre Minecraft en la versión 1.21.1 NeoForge."
        );
        assert_eq!(plain(&steps[1]), "Ve a Multijugador › Agregar servidor.");
        assert_eq!(
            plain(&steps[2]),
            "Pega la dirección en Dirección del servidor y listo."
        );
        assert_eq!(
            plain(&how_to_steps(&en(), None)[0]),
            "Open Minecraft Java Edition."
        );
    }
}
