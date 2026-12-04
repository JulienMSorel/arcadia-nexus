//! The device's config file (TOML). Text in, text out: reading and writing
//! the file is the caller's job.
//!
//! Config files upgrade themselves (CLAUDE.md rule 5): [`parse`] accepts a
//! file of any `defaults_version`, fills new fields from [`Config::default`],
//! keeps keys it does not know (a newer app may have written them) and
//! replaces values of the wrong type with the default instead of failing.
//! Only text that is not TOML at all is an error.
//!
//! Version history:
//! - 0: files without `defaults_version`.
//! - 1: `defaults_version`, `device_name`, `coordinator`,
//!   `coordinator_fingerprint`, `wireguard_port`.
//! - 2: `advertised_endpoint`, `sync_interval_secs` (agent loop, P1-04).
//! - 3: `theme` and `language` (app window, P1-07).
//!
//! When a version changes the meaning of a key (rename, new unit, new
//! default that should replace the old one), add a step to `STEPS` and bump
//! [`CURRENT_DEFAULTS_VERSION`]; new keys alone need no step.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::DeserializeOwned;
use serde::Serialize;
use toml::{Table, Value};

/// The `defaults_version` this build writes.
pub const CURRENT_DEFAULTS_VERSION: u32 = 3;

/// Default UDP port for WireGuard (and the relay on the PC).
pub const DEFAULT_WIREGUARD_PORT: u16 = 41641;

/// Default seconds between two syncs with the coordinator.
pub const DEFAULT_SYNC_INTERVAL_SECS: u32 = 15;

/// Default window theme (Oro arcano).
pub const DEFAULT_THEME: &str = "oro_arcano";

/// Window themes the app knows. A value outside this list stays in the
/// file (a newer app may know it) and is shown as the default theme.
pub const THEMES: [&str; 3] = ["oro_arcano", "grafito", "claro"];

/// Languages the app knows; an empty `language` means "follow the system".
pub const LANGUAGES: [&str; 2] = ["en", "es"];

/// The device's settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    /// Which defaults this file was last upgraded to.
    pub defaults_version: u32,
    /// Name shown to other devices; empty means "use the computer name".
    pub device_name: String,
    /// Coordinator address as `host:port` (for example
    /// `example.duckdns.org:8443`); empty until the device joins a network.
    pub coordinator: String,
    /// Fingerprint of the coordinator's self-signed TLS certificate, from
    /// the invite; empty until the device joins a network.
    pub coordinator_fingerprint: String,
    /// Local UDP port for WireGuard.
    pub wireguard_port: u16,
    /// WireGuard endpoint other devices should use to reach this one, as
    /// `host:port` (for example `example.duckdns.org:41641`). Empty means
    /// "the public IP the coordinator sees, with `wireguard_port`". Set it
    /// on the device that hosts the coordinator, which the coordinator sees
    /// as `127.0.0.1`.
    pub advertised_endpoint: String,
    /// Seconds between two syncs with the coordinator (peers and own
    /// endpoint).
    pub sync_interval_secs: u32,
    /// Window theme: one of [`THEMES`] (`oro_arcano`, `grafito`, `claro`).
    pub theme: String,
    /// Language of the window and the texts: `en`, `es`, or empty to
    /// follow the system (`--lang` and `ARCADIA_NEXUS_LANG` still win).
    pub language: String,
    /// Keys this version does not know, kept as they were so saving the
    /// file never loses them.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            defaults_version: CURRENT_DEFAULTS_VERSION,
            device_name: String::new(),
            coordinator: String::new(),
            coordinator_fingerprint: String::new(),
            wireguard_port: DEFAULT_WIREGUARD_PORT,
            advertised_endpoint: String::new(),
            sync_interval_secs: DEFAULT_SYNC_INTERVAL_SECS,
            theme: DEFAULT_THEME.to_string(),
            language: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    /// The config as TOML text, ready to be written to the file.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        toml::to_string(self).map_err(|e| ConfigError::Write(e.to_string()))
    }
}

/// A config read from text, with what happened while upgrading it.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub config: Config,
    /// The file's `defaults_version` before the upgrade (0 when missing).
    pub from_version: u32,
    /// Keys whose value had the wrong type and were reset to the default.
    pub reset: Vec<String>,
}

impl Loaded {
    /// True when the file on disk should be rewritten with
    /// [`Config::to_toml`] (it was upgraded or had invalid values).
    pub fn needs_save(&self) -> bool {
        self.from_version < CURRENT_DEFAULTS_VERSION || !self.reset.is_empty()
    }
}

/// Why config text could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The text is not valid TOML.
    Syntax(String),
    /// The config could not be turned into TOML.
    Write(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Syntax(e) => write!(f, "config is not valid TOML: {e}"),
            ConfigError::Write(e) => write!(f, "config could not be written: {e}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Reads config text of any version and upgrades it to the current one.
pub fn parse(text: &str) -> Result<Loaded, ConfigError> {
    let table: Table = text
        .parse()
        .map_err(|e: toml::de::Error| ConfigError::Syntax(e.message().to_string()))?;
    Ok(upgrade(table))
}

/// One step per version: `STEPS[n]` turns version `n` into `n + 1`.
const STEPS: [fn(&mut Table); CURRENT_DEFAULTS_VERSION as usize] =
    [step_0_to_1, step_1_to_2, step_2_to_3];

/// Version 1 only introduced `defaults_version`; every field is filled
/// from the defaults.
fn step_0_to_1(_: &mut Table) {}

/// Version 2 only added `advertised_endpoint` and `sync_interval_secs`;
/// both are filled from the defaults.
fn step_1_to_2(_: &mut Table) {}

/// Version 3 only added `theme` and `language`; both are filled from the
/// defaults (Oro arcano, follow the system).
fn step_2_to_3(_: &mut Table) {}

/// Upgrades a parsed config file of any version to the current version.
/// Never fails: missing keys get their default, wrong types are reset (and
/// listed in [`Loaded::reset`]), unknown keys go to [`Config::extra`].
/// A file from a newer version keeps its higher `defaults_version`.
pub fn upgrade(mut table: Table) -> Loaded {
    let from_version = match table.remove("defaults_version") {
        Some(Value::Integer(n)) => u32::try_from(n).unwrap_or(0),
        _ => 0,
    };
    for step in STEPS.iter().skip(from_version as usize) {
        step(&mut table);
    }

    let defaults = Config::default();
    let mut reset = Vec::new();
    let t = &mut table;
    let r = &mut reset;
    let device_name = take(t, "device_name", r).unwrap_or(defaults.device_name);
    let coordinator = take(t, "coordinator", r).unwrap_or(defaults.coordinator);
    let coordinator_fingerprint =
        take(t, "coordinator_fingerprint", r).unwrap_or(defaults.coordinator_fingerprint);
    let wireguard_port = take(t, "wireguard_port", r).unwrap_or(defaults.wireguard_port);
    let advertised_endpoint =
        take(t, "advertised_endpoint", r).unwrap_or(defaults.advertised_endpoint);
    let sync_interval_secs =
        take(t, "sync_interval_secs", r).unwrap_or(defaults.sync_interval_secs);
    let theme = take(t, "theme", r).unwrap_or(defaults.theme);
    let language = take(t, "language", r).unwrap_or(defaults.language);

    let config = Config {
        defaults_version: from_version.max(CURRENT_DEFAULTS_VERSION),
        device_name,
        coordinator,
        coordinator_fingerprint,
        wireguard_port,
        advertised_endpoint,
        sync_interval_secs,
        theme,
        language,
        extra: table.into_iter().collect(),
    };
    Loaded {
        config,
        from_version,
        reset,
    }
}

/// Removes `key` and reads it as `T`; `None` when missing or of the wrong
/// type (then the key is added to `reset`).
fn take<T: DeserializeOwned>(table: &mut Table, key: &str, reset: &mut Vec<String>) -> Option<T> {
    let value = table.remove(key)?;
    match value.try_into() {
        Ok(v) => Some(v),
        Err(_) => {
            reset.push(key.to_string());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_round_trips() {
        let config = Config::default();
        let loaded = parse(&config.to_toml().unwrap()).unwrap();
        assert_eq!(loaded.config, config);
        assert!(!loaded.needs_save());
    }

    #[test]
    fn empty_file_gets_every_default() {
        let loaded = parse("").unwrap();
        assert_eq!(loaded.from_version, 0);
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.needs_save());
    }

    #[test]
    fn upgrades_version_0_and_keeps_its_values() {
        let v0 = "device_name = \"PC\"\ncoordinator = \"example.duckdns.org:8443\"\n";
        let loaded = parse(v0).unwrap();
        assert_eq!(loaded.from_version, 0);
        assert!(loaded.needs_save());
        let c = &loaded.config;
        assert_eq!(c.defaults_version, CURRENT_DEFAULTS_VERSION);
        assert_eq!(c.device_name, "PC");
        assert_eq!(c.coordinator, "example.duckdns.org:8443");
        assert_eq!(c.coordinator_fingerprint, "");
        assert_eq!(c.wireguard_port, DEFAULT_WIREGUARD_PORT);
        assert!(c.extra.is_empty());
        // The saved file reads back unchanged and no longer needs saving.
        let again = parse(&c.to_toml().unwrap()).unwrap();
        assert_eq!(&again.config, c);
        assert!(!again.needs_save());
    }

    #[test]
    fn upgrades_version_1_with_missing_fields() {
        let v1 = "defaults_version = 1\nwireguard_port = 51820\n";
        let loaded = parse(v1).unwrap();
        assert_eq!(loaded.from_version, 1);
        assert!(loaded.needs_save());
        assert_eq!(loaded.config.wireguard_port, 51820);
        assert_eq!(loaded.config.device_name, "");
        assert_eq!(loaded.config.defaults_version, CURRENT_DEFAULTS_VERSION);
    }

    #[test]
    fn upgrades_version_1_to_2_with_agent_defaults() {
        let v1 = "defaults_version = 1\n\
                  device_name = \"PC\"\n\
                  coordinator = \"example.duckdns.org:8443\"\n\
                  coordinator_fingerprint = \"AB:CD\"\n\
                  wireguard_port = 41641\n";
        let loaded = parse(v1).unwrap();
        assert_eq!(loaded.from_version, 1);
        assert!(loaded.needs_save());
        assert!(loaded.reset.is_empty());
        let c = &loaded.config;
        assert_eq!(c.defaults_version, CURRENT_DEFAULTS_VERSION);
        assert_eq!(c.device_name, "PC");
        assert_eq!(c.coordinator, "example.duckdns.org:8443");
        assert_eq!(c.coordinator_fingerprint, "AB:CD");
        assert_eq!(c.wireguard_port, 41641);
        assert_eq!(c.advertised_endpoint, "");
        assert_eq!(c.sync_interval_secs, DEFAULT_SYNC_INTERVAL_SECS);
        assert!(c.extra.is_empty());
        let saved = c.to_toml().unwrap();
        assert!(saved.contains("advertised_endpoint = \"\""), "{saved}");
        assert!(saved.contains("sync_interval_secs = 15"), "{saved}");
        let again = parse(&saved).unwrap();
        assert_eq!(&again.config, c);
        assert!(!again.needs_save());
    }

    #[test]
    fn version_2_keeps_agent_settings_and_resets_bad_ones() {
        let v2 = "defaults_version = 2\n\
                  advertised_endpoint = \"example.duckdns.org:41641\"\n\
                  sync_interval_secs = 30\n";
        let loaded = parse(v2).unwrap();
        assert!(loaded.reset.is_empty());
        assert_eq!(
            loaded.config.advertised_endpoint,
            "example.duckdns.org:41641"
        );
        assert_eq!(loaded.config.sync_interval_secs, 30);

        let bad = parse("defaults_version = 3\nsync_interval_secs = -5\n").unwrap();
        assert_eq!(bad.config.sync_interval_secs, DEFAULT_SYNC_INTERVAL_SECS);
        assert_eq!(bad.reset, ["sync_interval_secs"]);
        assert!(bad.needs_save());
    }

    #[test]
    fn upgrades_version_2_to_3_with_window_defaults() {
        let v2 = "defaults_version = 2\n\
                  device_name = \"PC\"\n\
                  coordinator = \"example.duckdns.org:8443\"\n\
                  advertised_endpoint = \"example.duckdns.org:41641\"\n\
                  sync_interval_secs = 30\n";
        let loaded = parse(v2).unwrap();
        assert_eq!(loaded.from_version, 2);
        assert!(loaded.needs_save());
        assert!(loaded.reset.is_empty());
        let c = &loaded.config;
        assert_eq!(c.defaults_version, 3);
        assert_eq!(c.device_name, "PC");
        assert_eq!(c.advertised_endpoint, "example.duckdns.org:41641");
        assert_eq!(c.sync_interval_secs, 30);
        assert_eq!(c.theme, DEFAULT_THEME);
        assert_eq!(c.theme, "oro_arcano");
        assert_eq!(c.language, "");
        let saved = c.to_toml().unwrap();
        assert!(saved.contains("theme = \"oro_arcano\""), "{saved}");
        assert!(saved.contains("language = \"\""), "{saved}");
        let again = parse(&saved).unwrap();
        assert_eq!(&again.config, c);
        assert!(!again.needs_save());
    }

    #[test]
    fn version_3_keeps_theme_and_language_and_resets_bad_types() {
        let v3 = "defaults_version = 3\ntheme = \"claro\"\nlanguage = \"es\"\n";
        let loaded = parse(v3).unwrap();
        assert!(!loaded.needs_save());
        assert_eq!(loaded.config.theme, "claro");
        assert_eq!(loaded.config.language, "es");
        assert!(THEMES.contains(&loaded.config.theme.as_str()));
        assert!(LANGUAGES.contains(&loaded.config.language.as_str()));

        // A theme a newer app added is kept as text; the app shows its default.
        let newer = parse("defaults_version = 3\ntheme = \"aurora\"\n").unwrap();
        assert_eq!(newer.config.theme, "aurora");
        assert!(!newer.needs_save());

        let bad = parse("defaults_version = 3\ntheme = 7\nlanguage = [\"es\"]\n").unwrap();
        assert_eq!(bad.config.theme, DEFAULT_THEME);
        assert_eq!(bad.config.language, "");
        assert_eq!(bad.reset, ["theme", "language"]);
        assert!(bad.needs_save());
    }

    #[test]
    fn keeps_unknown_fields_when_saving() {
        let text = "defaults_version = 2\n\
                    device_name = \"Laptop\"\n\
                    future_flag = true\n\
                    [future_section]\n\
                    level = 3\n";
        let loaded = parse(text).unwrap();
        let c = &loaded.config;
        assert_eq!(c.device_name, "Laptop");
        assert_eq!(c.extra.get("future_flag"), Some(&Value::Boolean(true)));
        assert!(c.extra.contains_key("future_section"));
        let saved = c.to_toml().unwrap();
        let back = parse(&saved).unwrap().config;
        assert_eq!(&back, c);
        assert_eq!(back.extra["future_section"]["level"], Value::Integer(3));
    }

    #[test]
    fn newer_version_is_not_downgraded() {
        let loaded = parse("defaults_version = 99\nnew_key = \"x\"\n").unwrap();
        assert_eq!(loaded.from_version, 99);
        assert_eq!(loaded.config.defaults_version, 99);
        assert!(!loaded.needs_save());
        assert!(loaded.config.extra.contains_key("new_key"));
    }

    #[test]
    fn wrong_types_are_reset_to_defaults_instead_of_failing() {
        let text = "defaults_version = 2\n\
                    wireguard_port = \"not a port\"\n\
                    device_name = 42\n\
                    coordinator = \"example.duckdns.org:8443\"\n";
        let loaded = parse(text).unwrap();
        assert_eq!(loaded.config.wireguard_port, DEFAULT_WIREGUARD_PORT);
        assert_eq!(loaded.config.device_name, "");
        assert_eq!(loaded.config.coordinator, "example.duckdns.org:8443");
        assert_eq!(loaded.reset, ["device_name", "wireguard_port"]);
        assert!(loaded.needs_save());
    }

    #[test]
    fn out_of_range_port_is_reset() {
        let loaded = parse("wireguard_port = 70000\n").unwrap();
        assert_eq!(loaded.config.wireguard_port, DEFAULT_WIREGUARD_PORT);
        assert_eq!(loaded.reset, ["wireguard_port"]);
    }

    #[test]
    fn bad_defaults_version_counts_as_version_0() {
        for text in ["defaults_version = -3\n", "defaults_version = \"one\"\n"] {
            let loaded = parse(text).unwrap();
            assert_eq!(loaded.from_version, 0);
            assert_eq!(loaded.config.defaults_version, CURRENT_DEFAULTS_VERSION);
        }
    }

    #[test]
    fn text_that_is_not_toml_is_an_error() {
        assert!(matches!(
            parse("device_name = \"unterminated"),
            Err(ConfigError::Syntax(_))
        ));
    }
}
