//! `status.json`: what the running agent (the service, as SYSTEM) tells the
//! window (running as the user). The agent writes it in its data folder at
//! every sync and every engine status; the window only reads it. It holds
//! public data only (names, virtual IPs, endpoints, counters), never keys
//! or secrets, so it is readable by every local user while `device.toml`
//! stays locked.
//!
//! [`Tracker`] builds the file from the agent's notices; it is pure (time
//! comes in as Unix seconds) and unit tested.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use nexus_core::device::{DeviceId, Role};
use nexus_core::proto::server::{DuckDnsStatus, PortCheck, PortState, ServerStatus};
use nexus_core::proto::Reach;
use nexus_net::engine::PeerStatus;
use nexus_net::KnownPeer;
use serde::{Deserialize, Serialize};

use crate::files::state::FilesState;
use crate::store::PeerState;

/// File name in the data folder.
pub const STATUS_FILE: &str = "status.json";
/// Format of the file; a reader ignores fields it does not know.
pub const FORMAT: u32 = 1;
/// A handshake younger than this means the tunnel is up (WireGuard drops a
/// session 180 s after its last handshake).
pub const CONNECTED_WITHIN_SECS: u64 = 180;
/// The agent writes at least every 30 s; with no news for this long the
/// window says the service is stopped.
pub const STALE_AFTER_SECS: u64 = 120;
/// Roles (owner or guest with ports) are fetched again after this long.
pub const ROLES_MAX_AGE_SECS: u64 = 600;
/// Wait at least this long between two failed role fetches.
pub const ROLES_RETRY_SECS: u64 = 60;

/// How a peer is reached (`"direct"` or `"relay"` in the file).
pub use nexus_net::PathKind;

/// This device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThisDevice {
    pub device_id: DeviceId,
    pub name: String,
    pub virtual_ip: Ipv4Addr,
    /// `None` until the coordinator told it.
    #[serde(default)]
    pub role: Option<Role>,
}

/// The coordinator as the agent last saw it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoordinatorState {
    /// `host:port`.
    pub address: String,
    /// `None` before the first attempt.
    pub reachable: Option<bool>,
    /// Last successful sync (Unix seconds).
    pub last_ok: Option<u64>,
    /// Last attempt, successful or not (Unix seconds).
    pub last_attempt: Option<u64>,
}

/// The coordinator host's public name, public IP and outside port checks
/// (`GET /v1/server`, fetched by owner devices at every sync). `None` on
/// guests and with older coordinators; the window hides what is unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerState {
    /// `example.duckdns.org`, `None` when DuckDNS is not set up.
    pub duckdns_name: Option<String>,
    /// Ports known to be open (of `ports_total`).
    pub ports_open: Option<u32>,
    pub ports_total: Option<u32>,
    /// Oldest check among the ports with a known state (Unix seconds).
    pub checked: Option<u64>,
    /// The host's public IP, when known.
    pub public_ip: Option<IpAddr>,
    /// The last DuckDNS update (`ok`, `ko`, `error`) and when.
    pub duckdns: Option<DuckDnsStatus>,
    /// TCP (API and relay, 8443) from outside.
    pub tcp: Option<PortCheck>,
    /// UDP (WireGuard, 41641): open with evidence, else unknown.
    pub udp: Option<PortCheck>,
}

impl ServerState {
    /// The file's block from the coordinator's answer.
    pub fn from_status(s: &ServerStatus) -> Self {
        let known: Vec<&PortCheck> = s
            .ports()
            .into_iter()
            .filter(|p| p.state != PortState::Unknown)
            .collect();
        ServerState {
            duckdns_name: s.duckdns_name.clone(),
            ports_open: Some(s.ports_open()),
            ports_total: Some(s.ports().len() as u32),
            checked: known
                .iter()
                .filter_map(|p| p.checked)
                .min()
                .map(|t| t.max(0) as u64),
            public_ip: s.public_ip,
            duckdns: s.duckdns,
            tcp: Some(s.tcp.clone()),
            udp: Some(s.udp.clone()),
        }
    }
}

/// One peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerEntry {
    pub device_id: DeviceId,
    pub name: String,
    pub virtual_ip: Ipv4Addr,
    /// Owner or guest (with its ports); `None` until known.
    #[serde(default)]
    pub role: Option<Role>,
    /// What this device may reach on the peer, as the coordinator said at
    /// the last sync; `None` until known and in files written before P3-06.
    #[serde(default)]
    pub reach: Option<Reach>,
    #[serde(default)]
    pub endpoint: Option<SocketAddr>,
    /// `None` while not connected.
    #[serde(default)]
    pub path: Option<PathKind>,
    /// Last WireGuard handshake (Unix seconds).
    #[serde(default)]
    pub last_handshake: Option<u64>,
    /// Bytes since the agent started.
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub rx_bytes: u64,
    /// Round trip time; `None` until the agent measures it (not yet).
    #[serde(default)]
    pub latency_ms: Option<u32>,
}

/// The whole file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusFile {
    pub format: u32,
    /// When the agent wrote it (Unix seconds).
    pub updated: u64,
    /// When the agent started (Unix seconds).
    pub started: u64,
    pub this_device: Option<ThisDevice>,
    pub coordinator: CoordinatorState,
    pub server: Option<ServerState>,
    pub peers: Vec<PeerEntry>,
    /// The file service and the shares it serves, without their local
    /// folders (see [`FilesState`]); `None` in files written before P3-03.
    pub files: Option<FilesState>,
}

impl StatusFile {
    /// Reads the file text; fields it does not know are ignored, missing
    /// ones get defaults.
    pub fn parse(text: &str) -> Result<StatusFile, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("plain data serializes")
    }

    /// True when the agent has not written for [`STALE_AFTER_SECS`].
    pub fn is_stale(&self, now: u64) -> bool {
        now.saturating_sub(self.updated) > STALE_AFTER_SECS
    }
}

/// The path to show for a peer: the engine's (direct or relay) while the
/// tunnel is up, that is with a handshake younger than
/// [`CONNECTED_WITHIN_SECS`]; none otherwise.
pub fn live_path(handshake_ago: Option<Duration>, engine: PathKind) -> Option<PathKind> {
    match handshake_ago {
        Some(ago) if ago.as_secs() < CONNECTED_WITHIN_SECS => Some(engine),
        _ => None,
    }
}

/// Builds `status.json` from what the agent reports.
#[derive(Debug, Clone)]
pub struct Tracker {
    file: StatusFile,
    roles: HashMap<DeviceId, Role>,
    roles_fetched: Option<u64>,
    roles_tried: Option<u64>,
}

impl Tracker {
    /// The agent starting at `now` as `this` device, with the peers of the
    /// last run (roles, reach and handshake times kept, not connected yet).
    pub fn new(this: ThisDevice, coordinator: &str, cached: &[PeerState], now: u64) -> Tracker {
        let peers = cached
            .iter()
            .map(|p| PeerEntry {
                device_id: p.peer.device_id,
                name: p.peer.name.clone(),
                virtual_ip: p.peer.virtual_ip,
                role: p.peer.role.clone(),
                reach: p.peer.reach.clone(),
                endpoint: p.peer.endpoint,
                path: None,
                last_handshake: p.last_handshake,
                tx_bytes: 0,
                rx_bytes: 0,
                latency_ms: None,
            })
            .collect();
        Tracker {
            file: StatusFile {
                format: FORMAT,
                updated: now,
                started: now,
                this_device: Some(this),
                coordinator: CoordinatorState {
                    address: coordinator.to_string(),
                    ..CoordinatorState::default()
                },
                server: None,
                peers,
                files: None,
            },
            roles: HashMap::new(),
            roles_fetched: None,
            roles_tried: None,
        }
    }

    /// A successful sync at `now` with the coordinator's current peers.
    /// Counters and handshakes of peers that stay are kept; role and reach
    /// are the coordinator's of this sync, so a port given or taken away
    /// shows at once.
    pub fn synced(&mut self, peers: &[KnownPeer], now: u64) {
        let old: HashMap<Ipv4Addr, PeerEntry> = self
            .file
            .peers
            .drain(..)
            .map(|p| (p.virtual_ip, p))
            .collect();
        self.file.peers = peers
            .iter()
            .map(|k| {
                let kept = old
                    .get(&k.virtual_ip)
                    .filter(|o| o.device_id == k.device_id);
                PeerEntry {
                    device_id: k.device_id,
                    name: k.name.clone(),
                    virtual_ip: k.virtual_ip,
                    role: k
                        .role
                        .clone()
                        .or_else(|| self.roles.get(&k.device_id).cloned()),
                    reach: k.reach.clone(),
                    endpoint: kept.and_then(|o| o.endpoint).or(k.endpoint),
                    path: kept.and_then(|o| o.path).or(k.path),
                    last_handshake: kept.and_then(|o| o.last_handshake),
                    tx_bytes: kept.map_or(0, |o| o.tx_bytes),
                    rx_bytes: kept.map_or(0, |o| o.rx_bytes),
                    latency_ms: kept.and_then(|o| o.latency_ms),
                }
            })
            .collect();
        let c = &mut self.file.coordinator;
        c.reachable = Some(true);
        c.last_ok = Some(now);
        c.last_attempt = Some(now);
    }

    /// The coordinator host's status from `GET /v1/server`.
    pub fn server(&mut self, status: &ServerStatus) {
        self.file.server = Some(ServerState::from_status(status));
    }

    /// A failed sync at `now`: the tunnels keep running.
    pub fn sync_failed(&mut self, now: u64) {
        let c = &mut self.file.coordinator;
        c.reachable = Some(false);
        c.last_attempt = Some(now);
    }

    /// The engine's periodic status at `now`.
    pub fn engine_status(&mut self, status: &[PeerStatus], now: u64) {
        for s in status {
            let Some(p) = self
                .file
                .peers
                .iter_mut()
                .find(|p| p.virtual_ip == s.address)
            else {
                continue;
            };
            if let Some(ago) = s.last_handshake {
                p.last_handshake = Some(now.saturating_sub(ago.as_secs()));
            }
            if s.endpoint.is_some() {
                p.endpoint = s.endpoint;
            }
            p.path = live_path(s.last_handshake, s.path);
            p.tx_bytes = s.tx_bytes as u64;
            p.rx_bytes = s.rx_bytes as u64;
        }
    }

    /// Whether to ask the coordinator for roles now: some peer (or this
    /// device) has none, or they are older than [`ROLES_MAX_AGE_SECS`];
    /// never sooner than [`ROLES_RETRY_SECS`] after the last try.
    pub fn needs_roles(&self, now: u64) -> bool {
        if self
            .roles_tried
            .is_some_and(|t| now.saturating_sub(t) < ROLES_RETRY_SECS)
        {
            return false;
        }
        let missing = self.file.peers.iter().any(|p| p.role.is_none())
            || self
                .file
                .this_device
                .as_ref()
                .is_some_and(|d| d.role.is_none());
        let old = self
            .roles_fetched
            .is_none_or(|t| now.saturating_sub(t) >= ROLES_MAX_AGE_SECS);
        missing || old
    }

    /// A role fetch was tried at `now` (whatever came of it).
    pub fn roles_tried(&mut self, now: u64) {
        self.roles_tried = Some(now);
    }

    /// Roles from the coordinator's `/v1/peers` answer.
    pub fn set_roles(&mut self, me: Role, peers: HashMap<DeviceId, Role>, now: u64) {
        if let Some(d) = self.file.this_device.as_mut() {
            d.role = Some(me);
        }
        for p in &mut self.file.peers {
            p.role = peers.get(&p.device_id).cloned();
        }
        self.roles = peers;
        self.roles_fetched = Some(now);
    }

    /// This device's role, once the coordinator told it.
    pub fn own_role(&self) -> Option<&Role> {
        self.file.this_device.as_ref()?.role.as_ref()
    }

    /// What the file service last said ([`FilesState::default`] before).
    pub fn files(&self) -> &FilesState {
        static NOTHING: std::sync::LazyLock<FilesState> =
            std::sync::LazyLock::new(FilesState::default);
        self.file.files.as_ref().unwrap_or(&NOTHING)
    }

    pub fn set_files(&mut self, files: FilesState) {
        self.file.files = Some(files);
    }

    /// The file to write at `now`.
    pub fn snapshot(&mut self, now: u64) -> &StatusFile {
        self.file.updated = now;
        &self.file
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::identity::PrivateKey;

    fn known(n: u8) -> KnownPeer {
        KnownPeer {
            device_id: DeviceId(u64::from(n)),
            name: format!("Device {n}"),
            public_key: PrivateKey::from_bytes([n; 32]).public_key(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, n),
            endpoint: Some(format!("203.0.113.{n}:41641").parse().unwrap()),
            path: None,
            role: None,
            reach: None,
        }
    }

    fn this() -> ThisDevice {
        ThisDevice {
            device_id: DeviceId(1),
            name: "PC".into(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, 1),
            role: None,
        }
    }

    fn engine(n: u8, ago: Option<u64>, tx: usize, rx: usize) -> PeerStatus {
        PeerStatus {
            public_key: known(n).public_key,
            address: known(n).virtual_ip,
            endpoint: known(n).endpoint,
            last_handshake: ago.map(Duration::from_secs),
            tx_bytes: tx,
            rx_bytes: rx,
            path: PathKind::Direct,
        }
    }

    #[test]
    fn starts_from_the_cache_and_follows_syncs() {
        let cached = vec![PeerState {
            peer: known(2),
            last_handshake: Some(500),
        }];
        let mut t = Tracker::new(this(), "example.duckdns.org:8443", &cached, 1000);
        let f = t.snapshot(1000).clone();
        assert_eq!(f.format, FORMAT);
        assert_eq!(f.started, 1000);
        assert_eq!(f.coordinator.address, "example.duckdns.org:8443");
        assert_eq!(f.coordinator.reachable, None);
        assert_eq!(f.peers.len(), 1);
        assert_eq!(f.peers[0].last_handshake, Some(500));
        assert_eq!(f.peers[0].path, None);

        t.engine_status(&[engine(2, Some(5), 840, 420)], 1010);
        let p = &t.snapshot(1010).peers[0];
        assert_eq!(p.last_handshake, Some(1005));
        assert_eq!(p.path, Some(PathKind::Direct));
        assert_eq!((p.tx_bytes, p.rx_bytes), (840, 420));

        // Peer 2 stays with its counters, peer 3 is new.
        t.synced(&[known(2), known(3)], 1020);
        let f = t.snapshot(1020).clone();
        assert_eq!(f.coordinator.reachable, Some(true));
        assert_eq!(f.coordinator.last_ok, Some(1020));
        assert_eq!(f.peers.len(), 2);
        assert_eq!(f.peers[0].tx_bytes, 840);
        assert_eq!(f.peers[0].path, Some(PathKind::Direct));
        assert_eq!(f.peers[1].last_handshake, None);
        assert_eq!(f.peers[1].tx_bytes, 0);

        t.sync_failed(1035);
        let f = t.snapshot(1040).clone();
        assert_eq!(f.coordinator.reachable, Some(false));
        assert_eq!(f.coordinator.last_ok, Some(1020));
        assert_eq!(f.coordinator.last_attempt, Some(1035));
        assert_eq!(f.updated, 1040);
    }

    #[test]
    fn the_engine_path_shows_while_the_tunnel_is_up() {
        let recent = Some(Duration::from_secs(10));
        assert_eq!(live_path(recent, PathKind::Direct), Some(PathKind::Direct));
        assert_eq!(live_path(recent, PathKind::Relay), Some(PathKind::Relay));
        let old = Some(Duration::from_secs(180));
        assert_eq!(live_path(old, PathKind::Relay), None);
        assert_eq!(live_path(None, PathKind::Direct), None);
    }

    #[test]
    fn relay_path_reaches_the_file() {
        let mut t = Tracker::new(this(), "h:8443", &[], 0);
        t.synced(&[known(2)], 10);
        let mut s = engine(2, Some(3), 1, 1);
        s.path = PathKind::Relay;
        t.engine_status(&[s], 20);
        let json = t.snapshot(20).to_json();
        assert!(json.contains("\"path\": \"relay\""), "{json}");
        assert_eq!(
            StatusFile::parse(&json).unwrap().peers[0].path,
            Some(PathKind::Relay)
        );
    }

    #[test]
    fn roles_are_fetched_when_missing_or_old_but_not_too_often() {
        let mut t = Tracker::new(this(), "h:8443", &[], 0);
        t.synced(&[known(2), known(9)], 10);
        assert!(t.needs_roles(10));
        t.roles_tried(10);
        assert!(!t.needs_roles(30), "retry waits");
        let guest = Role::guest([(DeviceId(1), [25565])]);
        t.set_roles(
            Role::Owner,
            HashMap::from([(DeviceId(2), Role::Owner), (DeviceId(9), guest.clone())]),
            100,
        );
        let f = t.snapshot(100).clone();
        assert_eq!(f.this_device.unwrap().role, Some(Role::Owner));
        assert_eq!(f.peers[1].role, Some(guest.clone()));
        assert!(!t.needs_roles(200));
        assert!(t.needs_roles(100 + ROLES_MAX_AGE_SECS));
        // A new peer has no role yet; known ones keep theirs across syncs.
        t.synced(&[known(2), known(9), known(4)], 210);
        assert!(t.needs_roles(210));
        assert_eq!(t.snapshot(210).peers[1].role, Some(guest));
    }

    #[test]
    fn role_and_reach_follow_every_sync() {
        let ports = |list: &[u16]| Reach::Ports {
            ports: list.iter().copied().collect(),
        };
        // A guest device's cache: known before the first sync.
        let mut pc = known(2);
        pc.role = Some(Role::Owner);
        pc.reach = Some(ports(&[25565, 8080]));
        let cached = vec![PeerState {
            peer: pc.clone(),
            last_handshake: None,
        }];
        let mut t = Tracker::new(this(), "h:8443", &cached, 0);
        let p = t.snapshot(0).peers[0].clone();
        assert_eq!(p.role, Some(Role::Owner));
        assert_eq!(p.reach, Some(ports(&[25565, 8080])));

        // One port taken away: the next sync shows it.
        pc.reach = Some(ports(&[25565]));
        t.synced(&[pc], 15);
        let json = t.snapshot(15).to_json();
        let f = StatusFile::parse(&json).unwrap();
        assert_eq!(f.peers[0].reach, Some(ports(&[25565])));

        // On an owner device a guest's new ports win over the older fetch.
        let mut t = Tracker::new(this(), "h:8443", &[], 0);
        let mut guest = known(9);
        guest.role = Some(Role::guest([(DeviceId(1), [25565, 8080])]));
        guest.reach = Some(Reach::All);
        t.synced(&[guest.clone()], 10);
        t.set_roles(
            Role::Owner,
            HashMap::from([(DeviceId(9), guest.role.clone().unwrap())]),
            10,
        );
        guest.role = Some(Role::guest([(DeviceId(1), [25565])]));
        t.synced(&[guest.clone()], 25);
        let p = &t.snapshot(25).peers[0];
        assert_eq!(p.role, guest.role);
        assert_eq!(p.reach, Some(Reach::All));
    }

    #[test]
    fn file_round_trips_and_reads_older_or_newer_shapes() {
        let mut t = Tracker::new(this(), "example.duckdns.org:8443", &[], 7);
        t.synced(&[known(2)], 8);
        let file = t.snapshot(9).clone();
        let json = file.to_json();
        assert!(json.contains("\"virtual_ip\": \"100.64.0.2\""), "{json}");
        assert!(!json.contains("private"), "no keys in the status file");
        assert_eq!(StatusFile::parse(&json).unwrap(), file);

        // Missing fields get defaults, unknown ones are ignored.
        let minimal = r#"{"updated": 5, "future": true,
            "peers": [{"device_id": 3, "name": "Phone", "virtual_ip": "100.64.0.3"}]}"#;
        let f = StatusFile::parse(minimal).unwrap();
        assert_eq!(f.updated, 5);
        assert_eq!(f.peers[0].tx_bytes, 0);
        assert_eq!(f.peers[0].role, None);
        assert_eq!(f.peers[0].reach, None, "a file from before P3-06");
        assert!(f.server.is_none());
        let with_server = r#"{"server": {"duckdns_name": "example.duckdns.org",
            "ports_open": 2, "ports_total": 2, "checked": 4}}"#;
        let f = StatusFile::parse(with_server).unwrap();
        assert_eq!(f.server.unwrap().ports_open, Some(2));
        assert!(StatusFile::parse("not json").is_err());
    }

    fn server_status(udp_open: bool) -> ServerStatus {
        use nexus_core::proto::server::DuckDnsResult;
        ServerStatus {
            duckdns_name: Some("example.duckdns.org".into()),
            public_ip: Some("203.0.113.7".parse().unwrap()),
            duckdns: Some(DuckDnsStatus {
                result: DuckDnsResult::Ok,
                checked: 900,
            }),
            tcp: PortCheck {
                port: 8443,
                state: PortState::Open,
                checked: Some(700),
                via: None,
            },
            udp: if udp_open {
                PortCheck {
                    port: 41641,
                    state: PortState::Open,
                    checked: Some(950),
                    via: Some("Laptop".into()),
                }
            } else {
                PortCheck::unknown(41641)
            },
        }
    }

    #[test]
    fn server_block_comes_from_the_coordinator() {
        let mut t = Tracker::new(this(), "h:8443", &[], 0);
        assert_eq!(t.snapshot(1).server, None);
        t.server(&server_status(true));
        let f = t.snapshot(1000).clone();
        let s = f.server.clone().unwrap();
        assert_eq!(s.duckdns_name.as_deref(), Some("example.duckdns.org"));
        assert_eq!((s.ports_open, s.ports_total), (Some(2), Some(2)));
        assert_eq!(s.checked, Some(700), "the oldest known check");
        assert_eq!(s.public_ip, Some("203.0.113.7".parse().unwrap()));
        assert_eq!(s.udp.as_ref().unwrap().via.as_deref(), Some("Laptop"));

        // Round trip, and an unknown UDP counts neither as open nor in
        // `checked`.
        let json = f.to_json();
        assert!(json.contains("\"ports_open\": 2"), "{json}");
        assert_eq!(StatusFile::parse(&json).unwrap(), f);
        t.server(&server_status(false));
        let s = t.snapshot(1001).server.clone().unwrap();
        assert_eq!((s.ports_open, s.ports_total), (Some(1), Some(2)));
        assert_eq!(s.checked, Some(700));
        assert_eq!(s.udp.unwrap().state, PortState::Unknown);
    }

    #[test]
    fn staleness() {
        let f = StatusFile {
            updated: 1000,
            ..StatusFile::default()
        };
        assert!(!f.is_stale(1000 + STALE_AFTER_SECS));
        assert!(f.is_stale(1001 + STALE_AFTER_SECS));
        assert!(!f.is_stale(10), "clock behind is not stale");
    }
}
