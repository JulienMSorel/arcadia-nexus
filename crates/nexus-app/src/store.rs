//! The agent's data folder (default `%ProgramData%\Arcadia Nexus\Agent`):
//!
//! | File          | Holds                                                    |
//! |---------------|----------------------------------------------------------|
//! | `config.toml` | `nexus_core::config::Config` (coordinator, fingerprint, name, ports) |
//! | `device.toml` | device id, virtual IP, **private key** and **device secret** |
//! | `peers.json`  | last peers from the coordinator and last handshakes (public data) |
//! | `status.json` | what the running agent reports to the window ([`crate::status`]), readable by every local user |
//! | `agent.log`   | what the service prints (it has no console), at most about 1 MB plus `agent.log.old` |
//!
//! `device.toml` is secret: it is never printed or logged, and on Windows
//! its access is limited to this user, Administrators and SYSTEM. None of
//! these files is ever in the repo. Text conversions are pure functions;
//! the file access is thin.
//!
//! The window's own settings (theme, language) live per Windows user in
//! `%APPDATA%\Arcadia Nexus\config.toml` ([`Prefs`]): the service's folder
//! is not writable by a normal user. Same format and upgrade rules as the
//! agent's `config.toml`.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nexus_core::config::{self, Config, Loaded};
use nexus_core::device::DeviceId;
use nexus_core::identity::{PrivateKey, PublicKey};
use nexus_net::engine::PeerStatus;
use nexus_net::{Identity, KnownPeer, Secret};
use serde::{Deserialize, Serialize};

use crate::status::{StatusFile, STATUS_FILE};

pub const CONFIG_FILE: &str = "config.toml";
pub const DEVICE_FILE: &str = "device.toml";
pub const PEERS_FILE: &str = "peers.json";
pub const LOG_FILE: &str = "agent.log";
/// `agent.log` moves to `agent.log.old` past this size.
pub const LOG_MAX_BYTES: u64 = 1024 * 1024;
/// Folder under `%APPDATA%` for the window's settings.
pub const PREFS_SUBDIR: &str = "Arcadia Nexus";

/// Why a data file could not be used: an i18n key (`agent.store.*`) with
/// the path and a technical detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError {
    pub key: &'static str,
    pub path: PathBuf,
    pub detail: String,
}

impl StoreError {
    fn new(key: &'static str, path: &Path, detail: impl ToString) -> Self {
        StoreError {
            key,
            path: path.to_path_buf(),
            detail: detail.to_string(),
        }
    }
}

// ------------------------------------------------------------- device.toml

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    device_id: u64,
    virtual_ip: Ipv4Addr,
    private_key: String,
    secret: String,
}

const DEVICE_HEADER: &str = "# Arcadia Nexus: this device's identity in the network.\n\
# SECRET: holds the private key and the device secret. Never share,\n\
# copy to another device or commit this file.\n\n";

/// `device.toml` text for this device.
pub fn device_to_toml(id: &Identity) -> String {
    let file = DeviceFile {
        device_id: id.device_id.0,
        virtual_ip: id.virtual_ip,
        private_key: id.private_key.to_base64(),
        secret: id.secret.expose().to_string(),
    };
    let body = toml::to_string(&file).expect("plain fields serialize");
    format!("{DEVICE_HEADER}{body}")
}

/// Reads `device.toml` text. The error never contains the secrets.
pub fn device_from_toml(text: &str) -> Result<Identity, String> {
    let file: DeviceFile = toml::from_str(text).map_err(|e| e.message().to_string())?;
    let private_key =
        PrivateKey::from_base64(&file.private_key).map_err(|e| format!("private_key: {e}"))?;
    if file.secret.trim().is_empty() {
        return Err("secret is empty".into());
    }
    Ok(Identity {
        device_id: DeviceId(file.device_id),
        virtual_ip: file.virtual_ip,
        private_key,
        secret: Secret::new(file.secret.trim()),
    })
}

// -------------------------------------------------------------- peers.json

/// One peer in `peers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerState {
    #[serde(flatten)]
    pub peer: KnownPeer,
    /// Last WireGuard handshake (Unix seconds), if any.
    pub last_handshake: Option<u64>,
}

/// `peers.json`: the cache the next `run` starts from, and what `status`
/// shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeersFile {
    /// Last successful sync with the coordinator (Unix seconds).
    pub last_sync: Option<u64>,
    #[serde(default)]
    pub peers: Vec<PeerState>,
}

impl PeersFile {
    /// A successful sync at `now`: the new list, keeping known handshakes.
    pub fn synced(&mut self, peers: Vec<KnownPeer>, now: u64) {
        let handshakes: HashMap<PublicKey, u64> = self
            .peers
            .iter()
            .filter_map(|p| p.last_handshake.map(|t| (p.peer.public_key, t)))
            .collect();
        self.peers = peers
            .into_iter()
            .map(|peer| PeerState {
                last_handshake: handshakes.get(&peer.public_key).copied(),
                peer,
            })
            .collect();
        self.last_sync = Some(now);
    }

    /// The engine's status at `now`: records handshake times.
    pub fn handshakes(&mut self, status: &[PeerStatus], now: u64) {
        for s in status {
            let Some(ago) = s.last_handshake else {
                continue;
            };
            if let Some(p) = self
                .peers
                .iter_mut()
                .find(|p| p.peer.public_key == s.public_key)
            {
                p.last_handshake = Some(now.saturating_sub(ago.as_secs()));
            }
        }
    }

    /// The peers to start from.
    pub fn known(&self) -> Vec<KnownPeer> {
        self.peers.iter().map(|p| p.peer.clone()).collect()
    }
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

// --------------------------------------------------------------- the folder

/// `icacls` arguments that leave `path` readable only by `user`,
/// Administrators and SYSTEM (no inherited access for other users).
pub fn icacls_args(path: &Path, user: &str) -> Vec<String> {
    vec![
        path.display().to_string(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        format!("{user}:F"),
        "*S-1-5-32-544:F".into(),
        "*S-1-5-18:F".into(),
    ]
}

/// `icacls` arguments that let every local user (BUILTIN\Users) read
/// `path`, on top of what it inherits.
pub fn users_read_icacls_args(path: &Path) -> Vec<String> {
    vec![
        path.display().to_string(),
        "/grant".into(),
        "*S-1-5-32-545:(R)".into(),
    ]
}

/// Where the window keeps its settings: `%APPDATA%\Arcadia Nexus\config.toml`,
/// else `window-settings\config.toml` next to the executable.
pub fn prefs_path(app_data: Option<&Path>, exe_dir: Option<&Path>) -> PathBuf {
    match (app_data, exe_dir) {
        (Some(dir), _) => dir.join(PREFS_SUBDIR).join(CONFIG_FILE),
        (None, Some(dir)) => dir.join("window-settings").join(CONFIG_FILE),
        (None, None) => PathBuf::from("window-settings").join(CONFIG_FILE),
    }
}

/// The window's settings file (theme, language).
#[derive(Debug, Clone)]
pub struct Prefs {
    pub path: PathBuf,
}

impl Prefs {
    /// The settings, upgraded; defaults when the file is missing or not
    /// TOML (a broken settings file must not stop the window). Upgrades are
    /// written back; a failed write is ignored here.
    pub fn load(&self) -> Config {
        let Ok(Some(text)) = read_optional(&self.path) else {
            return Config::default();
        };
        match config::parse(&text) {
            Ok(loaded) => {
                if loaded.needs_save() {
                    let _ = self.save(&loaded.config);
                }
                loaded.config
            }
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self, config: &Config) -> Result<(), StoreError> {
        let text = config
            .to_toml()
            .map_err(|e| StoreError::new("agent.store.write", &self.path, e))?;
        write_file(&self.path, text.as_bytes())
    }
}

/// The data folder.
#[derive(Debug, Clone)]
pub struct DataDir {
    pub path: PathBuf,
}

impl DataDir {
    pub fn new(path: PathBuf) -> Self {
        DataDir { path }
    }

    pub fn config_path(&self) -> PathBuf {
        self.path.join(CONFIG_FILE)
    }

    pub fn device_path(&self) -> PathBuf {
        self.path.join(DEVICE_FILE)
    }

    pub fn peers_path(&self) -> PathBuf {
        self.path.join(PEERS_FILE)
    }

    pub fn status_path(&self) -> PathBuf {
        self.path.join(STATUS_FILE)
    }

    pub fn log_path(&self) -> PathBuf {
        self.path.join(LOG_FILE)
    }

    /// Writes `status.json` in place (so the access granted once stays).
    /// With `grant_users`, also lets every local user read it; the second
    /// value is a warning when that failed.
    pub fn save_status(
        &self,
        status: &StatusFile,
        grant_users: bool,
    ) -> Result<Option<String>, StoreError> {
        let path = self.status_path();
        let fail = |e: std::io::Error| StoreError::new("agent.store.write", &path, e);
        std::fs::create_dir_all(&self.path).map_err(fail)?;
        std::fs::write(&path, status.to_json()).map_err(fail)?;
        Ok(if grant_users {
            allow_users_to_read(&path).err()
        } else {
            None
        })
    }

    /// `status.json`: `Ok(None)` when there is none, `Err` when it cannot
    /// be read or parsed (for example half written: try again later).
    pub fn load_status(&self) -> Result<Option<StatusFile>, String> {
        match read_optional(&self.status_path()) {
            Ok(None) => Ok(None),
            Ok(Some(text)) => StatusFile::parse(&text).map(Some),
            Err(e) => Err(e.detail),
        }
    }

    /// Adds a line to `agent.log`, moving a full log to `agent.log.old`.
    pub fn append_log(&self, line: &str) {
        use std::io::Write as _;
        let path = self.log_path();
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
            let _ = std::fs::rename(&path, path.with_extension("log.old"));
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(file, "{} {line}", unix_now());
        }
    }

    /// The config, upgraded (and saved again when that changed it). `None`
    /// when there is no config yet.
    pub fn load_config(&self) -> Result<Option<Config>, StoreError> {
        let path = self.config_path();
        let Some(text) = read_optional(&path)? else {
            return Ok(None);
        };
        let loaded: Loaded =
            config::parse(&text).map_err(|e| StoreError::new("agent.store.bad_file", &path, e))?;
        if loaded.needs_save() {
            self.save_config(&loaded.config)?;
        }
        Ok(Some(loaded.config))
    }

    pub fn save_config(&self, config: &Config) -> Result<(), StoreError> {
        let path = self.config_path();
        let text = config
            .to_toml()
            .map_err(|e| StoreError::new("agent.store.write", &path, e))?;
        write_file(&path, text.as_bytes())
    }

    /// This device's identity, `None` before `join`.
    pub fn load_device(&self) -> Result<Option<Identity>, StoreError> {
        let path = self.device_path();
        match read_optional(&path)? {
            None => Ok(None),
            Some(text) => device_from_toml(&text)
                .map(Some)
                .map_err(|e| StoreError::new("agent.store.bad_file", &path, e)),
        }
    }

    /// Writes `device.toml` and limits who may read it. The second value is
    /// a warning when limiting access failed (the file is written anyway).
    pub fn save_device(&self, id: &Identity) -> Result<Option<String>, StoreError> {
        let path = self.device_path();
        write_file(&path, device_to_toml(id).as_bytes())?;
        Ok(restrict_access(&path).err())
    }

    /// `peers.json`; empty when missing or unreadable (it is only a cache).
    pub fn load_peers(&self) -> PeersFile {
        std::fs::read_to_string(self.peers_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_peers(&self, peers: &PeersFile) -> Result<(), StoreError> {
        let path = self.peers_path();
        let json = serde_json::to_vec_pretty(peers)
            .map_err(|e| StoreError::new("agent.store.write", &path, e))?;
        write_file(&path, &json)
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, StoreError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StoreError::new("agent.store.read", path, e)),
    }
}

/// Writes through a temporary file and a rename, so a crash never leaves
/// half a file.
fn write_file(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let fail = |e: std::io::Error| StoreError::new("agent.store.write", path, e);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(fail)
}

/// Leaves `path` readable only by this user, Administrators and SYSTEM.
#[cfg(windows)]
pub(crate) fn restrict_access(path: &Path) -> Result<(), String> {
    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(domain), Ok(name)) if !domain.is_empty() => format!("{domain}\\{name}"),
        (_, Ok(name)) => name,
        _ => return Err("USERNAME is not set".into()),
    };
    let out = std::process::Command::new("icacls")
        .args(icacls_args(path, &user))
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

/// Lets every local user read `path` (`icacls /grant`).
#[cfg(windows)]
fn allow_users_to_read(path: &Path) -> Result<(), String> {
    let out = std::process::Command::new("icacls")
        .args(users_read_icacls_args(path))
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

#[cfg(not(windows))]
fn allow_users_to_read(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub(crate) fn restrict_access(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            device_id: DeviceId(7),
            virtual_ip: Ipv4Addr::new(100, 64, 0, 7),
            private_key: PrivateKey::from_bytes([9; 32]),
            secret: Secret::new("s".repeat(43)),
        }
    }

    fn peer(n: u8) -> KnownPeer {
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

    #[test]
    fn device_file_round_trips_and_warns_in_a_comment() {
        let id = identity();
        let text = device_to_toml(&id);
        assert!(text.starts_with("# Arcadia Nexus"));
        assert!(text.contains("Never share"));
        let back = device_from_toml(&text).unwrap();
        assert_eq!(back.device_id, id.device_id);
        assert_eq!(back.virtual_ip, id.virtual_ip);
        assert_eq!(back.private_key.to_base64(), id.private_key.to_base64());
        assert_eq!(back.secret, id.secret);
    }

    #[test]
    fn damaged_device_file_errors_do_not_leak_secrets() {
        let text = device_to_toml(&identity());
        let key = identity().private_key.to_base64();
        let broken = text.replace(&key, &format!("{key}x"));
        let e = device_from_toml(&broken).unwrap_err();
        assert!(e.contains("private_key"));
        assert!(!e.contains(&key));
        assert!(device_from_toml("device_id = \"x\"").is_err());
        let empty_secret = text.replace(&"s".repeat(43), "  ");
        assert_eq!(
            device_from_toml(&empty_secret).unwrap_err(),
            "secret is empty"
        );
    }

    #[test]
    fn peers_file_keeps_handshakes_across_syncs() {
        let mut file = PeersFile::default();
        file.synced(vec![peer(2), peer(3)], 1000);
        assert_eq!(file.last_sync, Some(1000));
        let status = vec![PeerStatus {
            public_key: peer(2).public_key,
            address: peer(2).virtual_ip,
            endpoint: peer(2).endpoint,
            last_handshake: Some(Duration::from_secs(10)),
            tx_bytes: 0,
            rx_bytes: 0,
            path: nexus_net::PathKind::Direct,
        }];
        file.handshakes(&status, 1100);
        assert_eq!(file.peers[0].last_handshake, Some(1090));
        assert_eq!(file.peers[1].last_handshake, None);

        file.synced(vec![peer(2), peer(4)], 1200);
        assert_eq!(file.peers[0].last_handshake, Some(1090));
        assert_eq!(file.peers[1].peer, peer(4));
        assert_eq!(file.known(), vec![peer(2), peer(4)]);

        let json = serde_json::to_string(&file).unwrap();
        assert_eq!(serde_json::from_str::<PeersFile>(&json).unwrap(), file);
    }

    #[test]
    fn data_folder_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::new(dir.path().join("Agent"));
        assert_eq!(data.load_config(), Ok(None));
        assert!(data.load_device().unwrap().is_none());
        assert_eq!(data.load_peers(), PeersFile::default());

        let config = Config {
            coordinator: "example.duckdns.org:8443".into(),
            ..Config::default()
        };
        data.save_config(&config).unwrap();
        assert_eq!(data.load_config(), Ok(Some(config)));

        let warning = data.save_device(&identity()).unwrap();
        assert_eq!(warning, None, "access limited");
        let back = data.load_device().unwrap().unwrap();
        assert_eq!(back.device_id, DeviceId(7));
        // The device file is still readable by this user after limiting it.
        assert!(std::fs::read_to_string(data.device_path()).is_ok());

        let mut peers = PeersFile::default();
        peers.synced(vec![peer(2)], 5);
        data.save_peers(&peers).unwrap();
        assert_eq!(data.load_peers(), peers);
        std::fs::write(data.peers_path(), "not json").unwrap();
        assert_eq!(data.load_peers(), PeersFile::default());
    }

    #[test]
    fn old_config_files_are_upgraded_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::new(dir.path().to_path_buf());
        std::fs::write(
            data.config_path(),
            "defaults_version = 1\ncoordinator = \"example.duckdns.org:8443\"\n",
        )
        .unwrap();
        let config = data.load_config().unwrap().unwrap();
        assert_eq!(config.defaults_version, config::CURRENT_DEFAULTS_VERSION);
        assert_eq!(config.coordinator, "example.duckdns.org:8443");
        let saved = std::fs::read_to_string(data.config_path()).unwrap();
        assert!(saved.contains("sync_interval_secs"));
        std::fs::write(data.config_path(), "coordinator = \"unterminated").unwrap();
        assert_eq!(data.load_config().unwrap_err().key, "agent.store.bad_file");
    }

    #[test]
    fn status_file_is_written_in_place_and_readable() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::new(dir.path().join("Agent"));
        assert_eq!(data.load_status(), Ok(None));
        let status = StatusFile {
            format: 1,
            updated: 42,
            ..StatusFile::default()
        };
        let warning = data.save_status(&status, true).unwrap();
        assert_eq!(warning, None, "users may read it");
        assert_eq!(data.load_status(), Ok(Some(status.clone())));
        // A second write keeps working (in place, no rename).
        let newer = StatusFile {
            updated: 43,
            ..status
        };
        assert_eq!(data.save_status(&newer, false), Ok(None));
        assert_eq!(data.load_status().unwrap().unwrap().updated, 43);
        std::fs::write(data.status_path(), "{\"updated\": ").unwrap();
        assert!(data.load_status().is_err(), "half-written file");
    }

    #[test]
    fn status_access_adds_read_for_users_only() {
        let args = users_read_icacls_args(Path::new("C:\\data\\status.json"));
        assert_eq!(
            args.join(" "),
            "C:\\data\\status.json /grant *S-1-5-32-545:(R)"
        );
        assert!(!args.iter().any(|a| a.contains("inheritance")));
    }

    #[test]
    fn log_appends_and_rolls_over() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::new(dir.path().to_path_buf());
        data.append_log("first");
        data.append_log("second");
        let text = std::fs::read_to_string(data.log_path()).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.lines().nth(1).unwrap().ends_with(" second"));
        std::fs::write(data.log_path(), vec![b'x'; LOG_MAX_BYTES as usize + 1]).unwrap();
        data.append_log("fresh");
        assert!(data.log_path().with_extension("log.old").exists());
        let text = std::fs::read_to_string(data.log_path()).unwrap();
        assert!(text.ends_with(" fresh\n") || text.ends_with(" fresh\r\n"));
    }

    #[test]
    fn window_settings_live_per_user_and_upgrade() {
        assert_eq!(
            prefs_path(Some(Path::new("C:\\Users\\a\\AppData\\Roaming")), None),
            Path::new("C:\\Users\\a\\AppData\\Roaming")
                .join("Arcadia Nexus")
                .join("config.toml")
        );
        assert_eq!(
            prefs_path(None, Some(Path::new("D:\\apps"))),
            Path::new("D:\\apps")
                .join("window-settings")
                .join("config.toml")
        );
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs {
            path: dir.path().join("Arcadia Nexus").join("config.toml"),
        };
        assert_eq!(prefs.load(), Config::default(), "missing file");
        let mut c = prefs.load();
        c.theme = "grafito".into();
        c.language = "es".into();
        prefs.save(&c).unwrap();
        assert_eq!(prefs.load(), c);
        // A version 2 file gets the window keys and is saved upgraded.
        std::fs::write(&prefs.path, "defaults_version = 2\n").unwrap();
        assert_eq!(prefs.load().theme, "oro_arcano");
        let saved = std::fs::read_to_string(&prefs.path).unwrap();
        assert!(saved.contains("theme = \"oro_arcano\""), "{saved}");
        std::fs::write(&prefs.path, "theme = \"unterminated").unwrap();
        assert_eq!(prefs.load(), Config::default(), "broken file");
    }

    #[test]
    fn icacls_limits_access_to_user_admins_and_system() {
        let args = icacls_args(Path::new("C:\\data\\device.toml"), "PC\\greg");
        assert_eq!(
            args.join(" "),
            "C:\\data\\device.toml /inheritance:r /grant:r PC\\greg:F *S-1-5-32-544:F *S-1-5-18:F"
        );
    }
}
