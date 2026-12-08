//! The coordinator's two settings files in its data folder (never in the
//! repo):
//!
//! - `coordinator.toml`: where and how often DuckDNS is updated and the
//!   outside port check runs. Written with defaults by `serve` on first
//!   run; it upgrades itself (`defaults_version`, CLAUDE.md rule 5):
//!   missing keys get defaults, values of the wrong type are reset, keys
//!   this version does not know are kept.
//! - `duckdns.toml`: the DuckDNS domain(s) and **token** (a secret). Written
//!   only by `duckdns set`, removed by `duckdns clear`; on Windows `icacls`
//!   limits it to the current user, Administrators and SYSTEM before the
//!   token is written. The token is never printed in full or logged.
//!
//! Parsing is pure (text in, values out); [`load`]/[`save`] functions do
//! the file I/O.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use toml::{Table, Value};

use crate::{duckdns, portcheck};

/// Settings file name in the data folder.
pub const SETTINGS_FILE: &str = "coordinator.toml";
/// DuckDNS file name in the data folder (holds the token).
pub const DUCKDNS_FILE: &str = "duckdns.toml";
/// `defaults_version` of `coordinator.toml` this build writes. 2 added
/// `public_address` (P2-02).
pub const SETTINGS_VERSION: u32 = 2;
/// `defaults_version` of `duckdns.toml` this build writes.
pub const DUCKDNS_VERSION: u32 = 1;

/// `coordinator.toml`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub defaults_version: u32,
    /// DuckDNS update endpoint (tests point it at a fake on 127.0.0.1).
    pub duckdns_update_url: String,
    /// Minutes between two DuckDNS updates.
    pub duckdns_interval_mins: u32,
    /// Whether the outside TCP port check runs at all.
    pub port_check_enabled: bool,
    /// Port-check URL template (`{port}`, optional `{ip}`).
    pub port_check_url: String,
    /// Minutes between two port checks (at least 1; the service allows one
    /// request a minute).
    pub port_check_interval_mins: u32,
    /// TCP port checked from outside; 0 = the port `serve` listens on.
    pub tcp_port: u16,
    /// UDP WireGuard port shown in the status (the PC's agent port).
    pub udp_port: u16,
    /// `host:port` that invite codes carry, as devices outside reach the
    /// API. Empty = the DuckDNS name and the API port ([`invite_address`]).
    pub public_address: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            defaults_version: SETTINGS_VERSION,
            duckdns_update_url: duckdns::DEFAULT_UPDATE_URL.into(),
            duckdns_interval_mins: 5,
            port_check_enabled: true,
            port_check_url: portcheck::DEFAULT_URL.into(),
            port_check_interval_mins: 30,
            tcp_port: 0,
            udp_port: nexus_core::config::DEFAULT_WIREGUARD_PORT,
            public_address: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Where the address in invite codes comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressSource {
    /// `public_address` in `coordinator.toml` (`address set`).
    Configured,
    /// The DuckDNS name and the API port.
    DuckDns,
}

/// Why there is no address for invite codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    /// Neither `public_address` nor DuckDNS is set.
    NotSet,
    /// `public_address` is not a `host:port` address (the value).
    Invalid(String),
}

/// The `host:port` invite codes carry: `public_address` when set, else
/// the DuckDNS name (`example.duckdns.org`) with `api_port` (the API port
/// as seen from outside), else [`AddressError::NotSet`].
pub fn invite_address(
    public_address: &str,
    duckdns_name: Option<&str>,
    api_port: u16,
) -> Result<(String, AddressSource), AddressError> {
    let configured = public_address.trim();
    if !configured.is_empty() {
        return normalize_address(configured)
            .map(|a| (a, AddressSource::Configured))
            .ok_or_else(|| AddressError::Invalid(configured.to_string()));
    }
    match duckdns_name {
        Some(name) => normalize_address(&format!("{name}:{api_port}"))
            .map(|a| (a, AddressSource::DuckDns))
            .ok_or_else(|| AddressError::Invalid(name.to_string())),
        None => Err(AddressError::NotSet),
    }
}

/// A coordinator address as invite codes write it (`host:port`, names in
/// lowercase, IPv6 in brackets); `None` if it is not one.
pub fn normalize_address(text: &str) -> Option<String> {
    let (host, port) = nexus_core::invite::parse_address(text)?;
    Some(format!("{host}:{port}"))
}

impl Settings {
    /// The TCP port to check: `tcp_port`, else the one `serve` listens on.
    pub fn tcp_port_for(&self, listen_port: u16) -> u16 {
        if self.tcp_port == 0 {
            listen_port
        } else {
            self.tcp_port
        }
    }
}

/// `coordinator.toml` read from text, with what the upgrade did.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedSettings {
    pub settings: Settings,
    /// True when the file should be written back (missing, older, or with
    /// values that were reset).
    pub needs_save: bool,
    /// Keys whose value had the wrong type and were reset.
    pub reset: Vec<String>,
}

/// Why a settings file could not be read or written.
#[derive(Debug)]
pub enum SettingsError {
    /// Not TOML at all.
    Syntax { file: PathBuf, error: String },
    Io {
        file: PathBuf,
        error: std::io::Error,
    },
    /// `duckdns.toml` without a valid domain or token.
    BadDuckDns { file: PathBuf },
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsError::Syntax { file, error } => {
                write!(f, "{} is not valid TOML: {error}", file.display())
            }
            SettingsError::Io { file, error } => write!(f, "{}: {error}", file.display()),
            SettingsError::BadDuckDns { file } => write!(
                f,
                "{} has no valid domain or token; run `duckdns set` again",
                file.display()
            ),
        }
    }
}

impl std::error::Error for SettingsError {}

/// Takes `key` from `table` as `T`; a value of the wrong type is reset
/// (listed in `reset`).
fn take<T: DeserializeOwned>(table: &mut Table, key: &str, reset: &mut Vec<String>) -> Option<T> {
    let value = table.remove(key)?;
    match value.try_into::<T>() {
        Ok(v) => Some(v),
        Err(_) => {
            reset.push(key.to_string());
            None
        }
    }
}

/// Reads `coordinator.toml` text of any version (`None` = no file).
pub fn parse_settings(text: Option<&str>) -> Result<LoadedSettings, String> {
    let Some(text) = text else {
        return Ok(LoadedSettings {
            settings: Settings::default(),
            needs_save: true,
            reset: Vec::new(),
        });
    };
    let mut t: Table = text
        .parse()
        .map_err(|e: toml::de::Error| e.message().to_string())?;
    let from: u32 = match t.remove("defaults_version") {
        Some(Value::Integer(n)) => u32::try_from(n).unwrap_or(0),
        _ => 0,
    };
    let d = Settings::default();
    let mut reset = Vec::new();
    let r = &mut reset;
    let mut settings = Settings {
        defaults_version: from.max(SETTINGS_VERSION),
        duckdns_update_url: take(&mut t, "duckdns_update_url", r).unwrap_or(d.duckdns_update_url),
        duckdns_interval_mins: take(&mut t, "duckdns_interval_mins", r)
            .unwrap_or(d.duckdns_interval_mins),
        port_check_enabled: take(&mut t, "port_check_enabled", r).unwrap_or(d.port_check_enabled),
        port_check_url: take(&mut t, "port_check_url", r).unwrap_or(d.port_check_url),
        port_check_interval_mins: take(&mut t, "port_check_interval_mins", r)
            .unwrap_or(d.port_check_interval_mins),
        tcp_port: take(&mut t, "tcp_port", r).unwrap_or(d.tcp_port),
        udp_port: take(&mut t, "udp_port", r).unwrap_or(d.udp_port),
        public_address: take(&mut t, "public_address", r).unwrap_or(d.public_address),
        extra: BTreeMap::new(),
    };
    settings.extra = t.into_iter().collect();
    // Never faster than the services allow.
    if settings.duckdns_interval_mins == 0 {
        settings.duckdns_interval_mins = 1;
        reset.push("duckdns_interval_mins".into());
    }
    if settings.port_check_interval_mins == 0 {
        settings.port_check_interval_mins = 1;
        reset.push("port_check_interval_mins".into());
    }
    Ok(LoadedSettings {
        needs_save: from < SETTINGS_VERSION || !reset.is_empty(),
        settings,
        reset,
    })
}

/// `coordinator.toml` as text.
pub fn settings_to_toml(settings: &Settings) -> String {
    toml::to_string(settings).expect("plain settings serialize")
}

/// `duckdns.toml`: domains and token. `Debug` hides the token.
#[derive(Clone, PartialEq, Eq)]
pub struct DuckDns {
    /// Domain labels (`example` for `example.duckdns.org`), at least one.
    pub domains: Vec<String>,
    /// The account token (a UUID). Secret.
    pub token: String,
}

impl fmt::Debug for DuckDns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DuckDns")
            .field("domains", &self.domains)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl DuckDns {
    /// The name shown in the status: the first domain in full.
    pub fn name(&self) -> String {
        duckdns::full_name(&self.domains[0])
    }
}

/// Reads `duckdns.toml` text; `None` when the domain or token is missing or
/// invalid.
pub fn parse_duckdns(text: &str) -> Result<Option<DuckDns>, String> {
    let mut t: Table = text
        .parse()
        .map_err(|e: toml::de::Error| e.message().to_string())?;
    let mut ignored = Vec::new();
    let domains: Vec<String> = match t.remove("domains") {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| v.as_str().and_then(duckdns::normalize_domain))
            .collect(),
        Some(Value::String(s)) => duckdns::parse_domains(&s).unwrap_or_default(),
        _ => Vec::new(),
    };
    let token: Option<String> = take(&mut t, "token", &mut ignored);
    let token = token.as_deref().and_then(duckdns::normalize_token);
    Ok(match token {
        Some(token) if !domains.is_empty() => Some(DuckDns { domains, token }),
        _ => None,
    })
}

/// `duckdns.toml` as text.
pub fn duckdns_to_toml(d: &DuckDns) -> String {
    #[derive(Serialize)]
    struct File<'a> {
        defaults_version: u32,
        domains: &'a [String],
        token: &'a str,
    }
    toml::to_string(&File {
        defaults_version: DUCKDNS_VERSION,
        domains: &d.domains,
        token: &d.token,
    })
    .expect("plain settings serialize")
}

// ----------------------------------------------------------------- the files

fn read_optional(path: &Path) -> Result<Option<String>, SettingsError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SettingsError::Io {
            file: path.to_path_buf(),
            error,
        }),
    }
}

/// Loads `coordinator.toml` from `dir` (defaults when missing).
pub fn load_settings(dir: &Path) -> Result<LoadedSettings, SettingsError> {
    let file = dir.join(SETTINGS_FILE);
    let text = read_optional(&file)?;
    parse_settings(text.as_deref()).map_err(|error| SettingsError::Syntax { file, error })
}

/// Loads `coordinator.toml` and writes it back when it was missing or
/// upgraded.
pub fn load_and_upgrade_settings(dir: &Path) -> Result<LoadedSettings, SettingsError> {
    let loaded = load_settings(dir)?;
    if loaded.needs_save {
        let file = dir.join(SETTINGS_FILE);
        write_atomic(&file, settings_to_toml(&loaded.settings).as_bytes(), false)
            .map_err(|error| SettingsError::Io { file, error })?;
    }
    Ok(loaded)
}

/// Writes `coordinator.toml` (for `address set`/`clear`).
pub fn save_settings(dir: &Path, settings: &Settings) -> Result<(), SettingsError> {
    let file = dir.join(SETTINGS_FILE);
    write_atomic(&file, settings_to_toml(settings).as_bytes(), false)
        .map(|_| ())
        .map_err(|error| SettingsError::Io { file, error })
}

/// The address invite codes carry for the coordinator in `dir`, from
/// `coordinator.toml` and `duckdns.toml` as they are now; `api_port` is
/// the port `serve` listens on (`tcp_port` overrides it).
pub fn load_invite_address(
    dir: &Path,
    api_port: u16,
) -> Result<Result<(String, AddressSource), AddressError>, SettingsError> {
    let settings = load_settings(dir)?.settings;
    let duckdns = load_duckdns(dir)?.map(|d| d.name());
    Ok(invite_address(
        &settings.public_address,
        duckdns.as_deref(),
        settings.tcp_port_for(api_port),
    ))
}

/// Loads `duckdns.toml` from `dir`: `Ok(None)` when there is no file.
pub fn load_duckdns(dir: &Path) -> Result<Option<DuckDns>, SettingsError> {
    let file = dir.join(DUCKDNS_FILE);
    let Some(text) = read_optional(&file)? else {
        return Ok(None);
    };
    match parse_duckdns(&text) {
        Ok(Some(d)) => Ok(Some(d)),
        Ok(None) => Err(SettingsError::BadDuckDns { file }),
        Err(error) => Err(SettingsError::Syntax { file, error }),
    }
}

/// Writes `duckdns.toml`, locked down before the token goes in. Returns a
/// warning when the lock-down failed (the file is still written).
pub fn save_duckdns(dir: &Path, d: &DuckDns) -> Result<Option<String>, SettingsError> {
    let file = dir.join(DUCKDNS_FILE);
    write_atomic(&file, duckdns_to_toml(d).as_bytes(), true)
        .map_err(|error| SettingsError::Io { file, error })
}

/// Removes `duckdns.toml`; true when there was one.
pub fn clear_duckdns(dir: &Path) -> Result<bool, SettingsError> {
    let file = dir.join(DUCKDNS_FILE);
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(SettingsError::Io { file, error }),
    }
}

/// Writes through a temporary file and a rename. With `private`, the
/// temporary file is created empty, locked down (Windows: `icacls`), and
/// only then filled, so the secret is never readable by others; a failed
/// lock-down comes back as a warning.
fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<Option<String>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, b"")?;
    let warning = if private {
        restrict_access(&tmp).err()
    } else {
        None
    };
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(warning)
}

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

#[cfg(windows)]
fn restrict_access(path: &Path) -> Result<(), String> {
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

#[cfg(not(windows))]
fn restrict_access(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "00000000-0000-0000-0000-000000000000";

    #[test]
    fn missing_settings_get_defaults_and_are_written() {
        let l = parse_settings(None).unwrap();
        assert!(l.needs_save);
        assert_eq!(l.settings, Settings::default());
        assert_eq!(l.settings.port_check_url, "https://ifconfig.co/port/{port}");
        assert!(l.settings.port_check_enabled);
        assert_eq!(l.settings.duckdns_interval_mins, 5);
        assert_eq!(l.settings.port_check_interval_mins, 30);
        assert_eq!(l.settings.udp_port, 41641);
        assert_eq!(l.settings.tcp_port_for(8443), 8443);
        let text = settings_to_toml(&l.settings);
        let back = parse_settings(Some(&text)).unwrap();
        assert!(!back.needs_save);
        assert_eq!(back.settings, l.settings);
    }

    #[test]
    fn settings_upgrade_keep_unknown_keys_and_reset_wrong_types() {
        let text = r#"
            port_check_enabled = "no"
            port_check_interval_mins = 0
            tcp_port = 9443
            future_key = 7
        "#;
        let l = parse_settings(Some(text)).unwrap();
        assert!(l.needs_save);
        assert_eq!(l.reset, ["port_check_enabled", "port_check_interval_mins"]);
        assert!(l.settings.port_check_enabled, "reset to the default");
        assert_eq!(l.settings.port_check_interval_mins, 1);
        assert_eq!(l.settings.tcp_port_for(8443), 9443);
        assert_eq!(l.settings.extra["future_key"], Value::Integer(7));
        assert!(settings_to_toml(&l.settings).contains("future_key = 7"));
        assert!(parse_settings(Some("not = = toml")).is_err());
    }

    #[test]
    fn duckdns_file_round_trips_and_hides_the_token() {
        let d = DuckDns {
            domains: vec!["example".into()],
            token: TOKEN.into(),
        };
        assert_eq!(d.name(), "example.duckdns.org");
        let text = duckdns_to_toml(&d);
        assert!(text.contains("defaults_version = 1"));
        assert_eq!(parse_duckdns(&text).unwrap(), Some(d.clone()));
        assert!(!format!("{d:?}").contains(TOKEN));
        // Domains as one string, or bad values: read or refused.
        let one = parse_duckdns(&format!(
            "domains = \"Example.duckdns.org\"\ntoken = \"{TOKEN}\""
        ))
        .unwrap();
        assert_eq!(one.unwrap().domains, ["example"]);
        assert_eq!(parse_duckdns("domains = [\"example\"]").unwrap(), None);
        assert_eq!(
            parse_duckdns(&format!("token = \"{TOKEN}\"")).unwrap(),
            None
        );
        assert_eq!(
            parse_duckdns("domains = [\"example\"]\ntoken = \"nope\"").unwrap(),
            None
        );
    }

    #[test]
    fn files_in_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_duckdns(dir.path()).unwrap(), None);
        let first = load_and_upgrade_settings(dir.path()).unwrap();
        assert!(first.needs_save);
        assert!(dir.path().join(SETTINGS_FILE).exists());
        assert!(!load_and_upgrade_settings(dir.path()).unwrap().needs_save);

        let d = DuckDns {
            domains: vec!["example".into()],
            token: TOKEN.into(),
        };
        save_duckdns(dir.path(), &d).unwrap();
        assert!(!dir.path().join("duckdns.tmp").exists());
        assert_eq!(load_duckdns(dir.path()).unwrap(), Some(d));
        assert!(clear_duckdns(dir.path()).unwrap());
        assert!(!clear_duckdns(dir.path()).unwrap());
        std::fs::write(dir.path().join(DUCKDNS_FILE), "token = 1").unwrap();
        assert!(matches!(
            load_duckdns(dir.path()),
            Err(SettingsError::BadDuckDns { .. })
        ));
    }

    #[test]
    fn version_1_settings_gain_an_empty_public_address() {
        let v1 = "defaults_version = 1\ntcp_port = 9443\n";
        let l = parse_settings(Some(v1)).unwrap();
        assert!(l.needs_save, "written back with the new key");
        assert_eq!(l.settings.defaults_version, 2);
        assert_eq!(l.settings.public_address, "");
        assert_eq!(l.settings.tcp_port, 9443);
        let text = settings_to_toml(&l.settings);
        assert!(text.contains("public_address = \"\""), "{text}");
        let set = parse_settings(Some(&text.replace(
            "public_address = \"\"",
            "public_address = \"example.duckdns.org:443\"",
        )))
        .unwrap();
        assert!(!set.needs_save);
        assert_eq!(set.settings.public_address, "example.duckdns.org:443");
    }

    #[test]
    fn invite_address_prefers_the_configured_one_then_duckdns() {
        assert_eq!(
            invite_address(" Example.DuckDNS.org:443 ", Some("other.duckdns.org"), 8443),
            Ok(("example.duckdns.org:443".into(), AddressSource::Configured))
        );
        assert_eq!(
            invite_address("", Some("example.duckdns.org"), 8443),
            Ok(("example.duckdns.org:8443".into(), AddressSource::DuckDns))
        );
        assert_eq!(
            invite_address("203.0.113.5:8443", None, 8443),
            Ok(("203.0.113.5:8443".into(), AddressSource::Configured))
        );
        assert_eq!(
            invite_address("[2001:DB8::1]:8443", None, 8443).unwrap().0,
            "[2001:db8::1]:8443"
        );
        assert_eq!(invite_address("", None, 8443), Err(AddressError::NotSet));
        assert_eq!(
            invite_address("example.duckdns.org", None, 8443),
            Err(AddressError::Invalid("example.duckdns.org".into()))
        );
        assert_eq!(normalize_address("https://example.org:8443"), None);
    }

    #[test]
    fn invite_address_from_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_invite_address(dir.path(), 8443).unwrap(),
            Err(AddressError::NotSet)
        );
        let d = DuckDns {
            domains: vec!["example".into()],
            token: TOKEN.into(),
        };
        save_duckdns(dir.path(), &d).unwrap();
        assert_eq!(
            load_invite_address(dir.path(), 9000).unwrap().unwrap().0,
            "example.duckdns.org:9000"
        );
        let s = Settings {
            tcp_port: 443,
            ..Settings::default()
        };
        save_settings(dir.path(), &s).unwrap();
        assert_eq!(
            load_invite_address(dir.path(), 9000).unwrap().unwrap().0,
            "example.duckdns.org:443"
        );
        let s = Settings {
            public_address: "203.0.113.5:8443".into(),
            ..s
        };
        save_settings(dir.path(), &s).unwrap();
        assert_eq!(
            load_invite_address(dir.path(), 9000).unwrap(),
            Ok(("203.0.113.5:8443".into(), AddressSource::Configured))
        );
    }

    #[test]
    fn icacls_limits_access_to_user_admins_and_system() {
        let args = icacls_args(Path::new("C:\\data\\duckdns.tmp"), "PC\\greg");
        assert_eq!(
            args.join(" "),
            "C:\\data\\duckdns.tmp /inheritance:r /grant:r PC\\greg:F *S-1-5-32-544:F *S-1-5-18:F"
        );
    }
}
