//! `screen.toml`: whether this device may be controlled. It lives in the
//! agent data folder, next to `shares.toml`, and like that file only an
//! administrator may write it: the service runs as SYSTEM and whoever
//! writes it can hand over the whole device.

use std::collections::BTreeMap;

use serde::Serialize;
use toml::{Table, Value};

use super::wire::Options;
use crate::config::ConfigError;

/// The `defaults_version` this build writes to `screen.toml`.
///
/// Version history:
/// - 0: files without `defaults_version`.
/// - 1: `enabled`, `clipboard`, `sound` (P4-02).
pub const SCREEN_DEFAULTS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScreenConfig {
    pub defaults_version: u32,
    /// May the owner's other devices see and control this one? Off until
    /// it is turned on at this device.
    pub enabled: bool,
    /// Text clipboard allowed in a session.
    pub clipboard: bool,
    /// This device's sound allowed in a session.
    pub sound: bool,
    /// Keys this version does not know.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            defaults_version: SCREEN_DEFAULTS_VERSION,
            enabled: false,
            clipboard: true,
            sound: true,
            extra: BTreeMap::new(),
        }
    }
}

impl ScreenConfig {
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        toml::to_string(self).map_err(|e| ConfigError::Write(e.to_string()))
    }

    pub fn options(&self) -> Options {
        Options {
            clipboard: self.clipboard,
            sound: self.sound,
        }
    }
}

/// `screen.toml` read from text, with what happened while upgrading it.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenLoaded {
    pub config: ScreenConfig,
    pub from_version: u32,
    /// Keys whose value was not true or false.
    pub reset: Vec<String>,
}

impl ScreenLoaded {
    /// Should the file be rewritten?
    pub fn needs_save(&self) -> bool {
        self.from_version < SCREEN_DEFAULTS_VERSION || !self.reset.is_empty()
    }
}

/// Reads `screen.toml` of any version and upgrades it (CLAUDE.md rule 5).
/// On an error, or without a file, the caller uses the default: off.
pub fn parse_screen(text: &str) -> Result<ScreenLoaded, ConfigError> {
    let table: Table = text
        .parse()
        .map_err(|e: toml::de::Error| ConfigError::Syntax(e.message().to_string()))?;
    Ok(upgrade_screen(table))
}

/// One step per version: `STEPS[n]` turns version `n` into `n + 1`.
const STEPS: [fn(&mut Table); SCREEN_DEFAULTS_VERSION as usize] = [step_0_to_1];

/// Version 1 only introduced `defaults_version`.
fn step_0_to_1(_: &mut Table) {}

/// Upgrades a parsed `screen.toml`. Never fails.
pub fn upgrade_screen(mut table: Table) -> ScreenLoaded {
    let from_version = match table.remove("defaults_version") {
        Some(Value::Integer(n)) => u32::try_from(n).unwrap_or(0),
        _ => 0,
    };
    for step in STEPS.iter().skip(from_version as usize) {
        step(&mut table);
    }
    let mut reset = Vec::new();
    // A missing key gets its default. A value that is not a boolean means
    // "off": somebody tried to say something, so allow nothing.
    let mut take = |key: &str, default: bool| match table.remove(key) {
        None => default,
        Some(Value::Boolean(v)) => v,
        Some(_) => {
            reset.push(key.to_string());
            false
        }
    };
    let defaults = ScreenConfig::default();
    let enabled = take("enabled", defaults.enabled);
    let clipboard = take("clipboard", defaults.clipboard);
    let sound = take("sound", defaults.sound);
    ScreenLoaded {
        config: ScreenConfig {
            defaults_version: from_version.max(SCREEN_DEFAULTS_VERSION),
            enabled,
            clipboard,
            sound,
            extra: table.into_iter().collect(),
        },
        from_version,
        reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_and_round_trip() {
        let mut c = ScreenConfig::default();
        assert!(!c.enabled);
        c.enabled = true;
        c.sound = false;
        let loaded = parse_screen(&c.to_toml().unwrap()).unwrap();
        assert_eq!(loaded.config, c);
        assert!(!loaded.needs_save());
        assert_eq!(
            c.options(),
            Options {
                clipboard: true,
                sound: false
            }
        );
    }

    #[test]
    fn upgrades_from_version_0() {
        let empty = parse_screen("").unwrap();
        assert_eq!(empty.config, ScreenConfig::default());
        assert!(empty.needs_save());

        let old = parse_screen("enabled = true\nfuture = \"kept\"").unwrap();
        assert!(old.config.enabled && old.config.clipboard);
        assert_eq!(old.config.extra["future"], Value::String("kept".into()));
        let again = parse_screen(&old.config.to_toml().unwrap()).unwrap();
        assert_eq!(again.config, old.config);
        assert!(!again.needs_save());
    }

    #[test]
    fn wrong_values_mean_off() {
        let odd = parse_screen("defaults_version = 1\nenabled = \"yes\"\nclipboard = 1").unwrap();
        assert!(!odd.config.enabled && !odd.config.clipboard && odd.config.sound);
        assert_eq!(odd.reset, ["enabled", "clipboard"]);
        assert!(odd.needs_save());
        assert!(parse_screen("not [ toml").is_err());
    }

    #[test]
    fn a_newer_file_keeps_its_version() {
        let newer = parse_screen("defaults_version = 9\nenabled = true").unwrap();
        assert_eq!(newer.config.defaults_version, 9);
        assert!(newer.config.enabled);
        assert!(!newer.needs_save());
    }
}
