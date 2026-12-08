//! Mapping of the status response JSON to [`ServerStatus`]. Pure.
//!
//! The JSON is read from `serde_json::Value` by hand so that unknown or
//! odd fields (proxies, mod loaders, plugins) never make a running server
//! look offline: only `version.name` and `version.protocol` are required.

use serde_json::Value;

use crate::codec::DecodeError;

/// At most this many player names are kept from `players.sample` (vanilla
/// sends up to 12).
pub const MAX_SAMPLE_NAMES: usize = 20;

/// Deepest chat component nesting followed when building the MOTD.
const MAX_COMPONENT_DEPTH: usize = 32;

/// What a server says about itself in its status response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub version: Version,
    /// `None` if the server left `players` out (some proxies do).
    pub players: Option<Players>,
    /// Message of the day as plain text: chat components flattened,
    /// `§x` formatting codes removed, lines trimmed; may contain `\n`.
    pub motd: String,
    /// The mod loader, only when the response says so.
    pub mod_loader: Option<ModLoader>,
    /// The server sent a favicon (not decoded).
    pub has_favicon: bool,
}

/// `version` of the status response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Version name as the server sends it, `§x` codes removed (for
    /// example "1.21.1", or "Velocity 3.3.0" behind a proxy).
    pub name: String,
    /// Protocol number (767 for 1.21 and 1.21.1).
    pub protocol: i32,
}

/// `players` of the status response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Players {
    pub online: u32,
    pub max: u32,
    /// Names from `players.sample` (often empty or a subset; servers may
    /// hide it or put decorative text there), `§x` codes removed.
    pub sample: Vec<String>,
}

/// Mod loader named by the status response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModLoader {
    NeoForge,
    Forge,
    /// The response says the server is modded (`isModded: true`) but not
    /// which loader. Recent NeoForge servers answer like this.
    Unknown,
}

/// Parses the JSON text of a status response.
pub fn parse_status(json: &str) -> Result<ServerStatus, DecodeError> {
    let value: Value = serde_json::from_str(json).map_err(|e| DecodeError::Json(e.to_string()))?;
    let root = value
        .as_object()
        .ok_or(DecodeError::MissingField("version"))?;

    let version = root
        .get("version")
        .and_then(parse_version)
        .ok_or(DecodeError::MissingField("version"))?;
    let players = root.get("players").and_then(parse_players);
    let motd = root
        .get("description")
        .map(|d| {
            let mut raw = String::new();
            flatten_component(d, 0, &mut raw);
            clean_text(&raw)
        })
        .unwrap_or_default();
    let has_favicon = root
        .get("favicon")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let mod_loader = detect_mod_loader(&value, &version.name);

    Ok(ServerStatus {
        version,
        players,
        motd,
        mod_loader,
        has_favicon,
    })
}

fn parse_version(v: &Value) -> Option<Version> {
    let name = v.get("name")?.as_str()?;
    let protocol = i32::try_from(v.get("protocol")?.as_i64()?).ok()?;
    Some(Version {
        name: strip_formatting(name).trim().to_string(),
        protocol,
    })
}

fn parse_players(v: &Value) -> Option<Players> {
    let online = saturating_u32(v.get("online")?)?;
    let max = saturating_u32(v.get("max")?)?;
    let sample = v
        .get("sample")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|p| p.get("name").and_then(Value::as_str))
                .map(|name| strip_formatting(name).trim().to_string())
                .filter(|name| !name.is_empty())
                .take(MAX_SAMPLE_NAMES)
                .collect()
        })
        .unwrap_or_default();
    Some(Players {
        online,
        max,
        sample,
    })
}

/// A JSON number as `u32`: negative becomes 0, too large becomes `u32::MAX`.
fn saturating_u32(v: &Value) -> Option<u32> {
    if let Some(n) = v.as_u64() {
        Some(u32::try_from(n).unwrap_or(u32::MAX))
    } else if v.as_i64().is_some() {
        Some(0)
    } else {
        None
    }
}

/// Appends the text of a chat component: a plain string, an object with
/// `text` and `extra`, or an array (first element is the parent, the rest
/// its children). Other keys (`translate`, `score`...) are ignored.
fn flatten_component(v: &Value, depth: usize, out: &mut String) {
    if depth > MAX_COMPONENT_DEPTH {
        return;
    }
    match v {
        Value::String(s) => out.push_str(s),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Array(items) => {
            for item in items {
                flatten_component(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text") {
                flatten_component(text, depth + 1, out);
            }
            if let Some(Value::Array(extra)) = map.get("extra") {
                for item in extra {
                    flatten_component(item, depth + 1, out);
                }
            }
        }
        Value::Null => {}
    }
}

/// Removes legacy formatting codes: `§` and the character after it.
pub fn strip_formatting(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// Plain MOTD text: formatting codes removed, `\r\n` as `\n`, each line
/// trimmed, empty lines at the start and end dropped.
fn clean_text(raw: &str) -> String {
    let stripped = strip_formatting(raw).replace("\r\n", "\n");
    let lines: Vec<&str> = stripped.split('\n').map(str::trim).collect();
    let first = lines.iter().position(|l| !l.is_empty());
    let last = lines.iter().rposition(|l| !l.is_empty());
    match (first, last) {
        (Some(a), Some(b)) => lines[a..=b].join("\n"),
        _ => String::new(),
    }
}

/// Mod loader, only from explicit markers:
/// - `forgeData.mods` (Forge 1.13+ and NeoForge on 1.20.1) listing a
///   `neoforge` or `forge` mod id; `forgeData` without such an entry (newer
///   Forge packs the list into `forgeData.d`) still means Forge;
/// - `modinfo.type == "FML"` (Forge 1.7 to 1.12);
/// - a version name that says "NeoForge" or "Forge";
/// - `isModded: true` (NeoForge 1.20.2+) as [`ModLoader::Unknown`].
fn detect_mod_loader(root: &Value, version_name: &str) -> Option<ModLoader> {
    if let Some(forge) = root.get("forgeData").filter(|v| v.is_object()) {
        let ids: Vec<&str> = forge
            .get("mods")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| {
                m.get("modId")
                    .or_else(|| m.get("modid"))
                    .and_then(Value::as_str)
            })
            .collect();
        if ids.iter().any(|id| id.eq_ignore_ascii_case("neoforge")) {
            return Some(ModLoader::NeoForge);
        }
        return Some(ModLoader::Forge);
    }
    if root
        .get("modinfo")
        .and_then(|m| m.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("FML"))
    {
        return Some(ModLoader::Forge);
    }
    let lower = version_name.to_ascii_lowercase();
    if lower.contains("neoforge") {
        return Some(ModLoader::NeoForge);
    }
    if lower.contains("forge") {
        return Some(ModLoader::Forge);
    }
    if root.get("isModded").and_then(Value::as_bool) == Some(true) {
        return Some(ModLoader::Unknown);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vanilla 1.21.1 with a component description, sample and favicon.
    const VANILLA: &str = r#"{
        "version": {"name": "1.21.1", "protocol": 767},
        "players": {
            "max": 20, "online": 2,
            "sample": [
                {"name": "Alex", "id": "00000000-0000-0000-0000-000000000001"},
                {"name": "Steve", "id": "00000000-0000-0000-0000-000000000002"}
            ]
        },
        "description": {"text": "A Minecraft Server"},
        "favicon": "data:image/png;base64,iVBORw0KGgo=",
        "enforcesSecureChat": true
    }"#;

    /// Older vanilla or Paper with a plain string description and § codes.
    const STRING_DESCRIPTION: &str = r#"{
        "description": "§6§lArcadia§r §7survival\n§aWelcome!",
        "players": {"max": 10, "online": 0},
        "version": {"name": "Paper 1.20.4", "protocol": 765}
    }"#;

    /// Component with `extra`, nested children, strings and an array.
    const COMPONENT_EXTRA: &str = r#"{
        "version": {"name": "§c1.21.4", "protocol": 769},
        "players": {"max": 50, "online": 51, "sample": []},
        "description": {
            "text": "",
            "extra": [
                {"text": "Arcadia ", "color": "gold", "bold": true},
                {"text": "Nexus", "color": "aqua", "extra": [" ", {"text": "§kxx§r"}]},
                "\n",
                ["  second ", {"text": "line  "}],
                {"translate": "ignored.key"}
            ]
        }
    }"#;

    /// NeoForge 1.21.1 (marks itself with `isModded` and forgeData).
    const NEOFORGE: &str = r#"{
        "version": {"name": "1.21.1", "protocol": 767},
        "description": {"text": "Greg's modpack"},
        "players": {"max": 8, "online": 1, "sample": [{"name": "Friend", "id": "00000000-0000-0000-0000-000000000003"}]},
        "favicon": "data:image/png;base64,AAAA",
        "enforcesSecureChat": false,
        "isModded": true,
        "forgeData": {
            "channels": [],
            "mods": [{"modId": "minecraft", "modmarker": "1.21.1"}, {"modId": "neoforge", "modmarker": "21.1.77"}],
            "truncated": false,
            "fmlNetworkVersion": 4
        }
    }"#;

    #[test]
    fn parses_vanilla() {
        let s = parse_status(VANILLA).unwrap();
        assert_eq!(
            s,
            ServerStatus {
                version: Version {
                    name: "1.21.1".into(),
                    protocol: 767
                },
                players: Some(Players {
                    online: 2,
                    max: 20,
                    sample: vec!["Alex".into(), "Steve".into()],
                }),
                motd: "A Minecraft Server".into(),
                mod_loader: None,
                has_favicon: true,
            }
        );
    }

    #[test]
    fn parses_string_description_and_strips_codes() {
        let s = parse_status(STRING_DESCRIPTION).unwrap();
        assert_eq!(s.motd, "Arcadia survival\nWelcome!");
        assert_eq!(s.version.name, "Paper 1.20.4");
        let p = s.players.unwrap();
        assert_eq!((p.online, p.max), (0, 10));
        assert!(p.sample.is_empty());
        assert!(!s.has_favicon);
        assert_eq!(s.mod_loader, None);
    }

    #[test]
    fn parses_component_with_extra() {
        let s = parse_status(COMPONENT_EXTRA).unwrap();
        assert_eq!(s.motd, "Arcadia Nexus xx\nsecond line");
        assert_eq!(s.version.name, "1.21.4");
        let p = s.players.unwrap();
        assert_eq!((p.online, p.max), (51, 50));
    }

    #[test]
    fn parses_neoforge() {
        let s = parse_status(NEOFORGE).unwrap();
        assert_eq!(s.mod_loader, Some(ModLoader::NeoForge));
        assert_eq!(s.version.name, "1.21.1");
        assert_eq!(s.players.unwrap().sample, vec!["Friend".to_string()]);
        assert!(s.has_favicon);
    }

    #[test]
    fn detects_mod_loaders_conservatively() {
        let loader = |extra: &str, version: &str| {
            let json = format!(r#"{{"version": {{"name": "{version}", "protocol": 767}}{extra}}}"#);
            parse_status(&json).unwrap().mod_loader
        };
        // NeoForge 1.20.2+ without forgeData.
        assert_eq!(
            loader(r#", "isModded": true"#, "1.21.1"),
            Some(ModLoader::Unknown)
        );
        assert_eq!(loader(r#", "isModded": false"#, "1.21.1"), None);
        // Forge 1.18+ packs the mod list into "d".
        assert_eq!(
            loader(
                r#", "forgeData": {"channels": [], "mods": [], "d": "x", "fmlNetworkVersion": 3}"#,
                "1.20.1"
            ),
            Some(ModLoader::Forge)
        );
        assert_eq!(
            loader(
                r#", "forgeData": {"mods": [{"modId": "forge", "modmarker": "47.2.0"}]}"#,
                "1.20.1"
            ),
            Some(ModLoader::Forge)
        );
        // Forge 1.7 to 1.12.
        assert_eq!(
            loader(r#", "modinfo": {"type": "FML", "modList": []}"#, "1.12.2"),
            Some(ModLoader::Forge)
        );
        // Name only.
        assert_eq!(loader("", "NeoForge 1.21.1"), Some(ModLoader::NeoForge));
        assert_eq!(loader("", "Forge 1.20.1"), Some(ModLoader::Forge));
        // Nothing explicit: no guess (Fabric, Paper, vanilla).
        assert_eq!(loader("", "1.21.1"), None);
        assert_eq!(loader(r#", "forgeData": null"#, "Paper 1.21.1"), None);
    }

    #[test]
    fn tolerates_missing_and_odd_fields() {
        // No players, no description, sample with junk entries.
        let s =
            parse_status(r#"{"version": {"name": "Velocity 3.3.0", "protocol": 767}}"#).unwrap();
        assert_eq!(s.players, None);
        assert_eq!(s.motd, "");
        let s = parse_status(
            r#"{"version": {"name": "x", "protocol": 5},
                "players": {"online": -3, "max": 99999999999,
                            "sample": [{"id": "no-name"}, {"name": "§a"}, {"name": "Ok"}, 7]},
                "favicon": ""}"#,
        )
        .unwrap();
        let p = s.players.unwrap();
        assert_eq!((p.online, p.max), (0, u32::MAX));
        assert_eq!(p.sample, vec!["Ok".to_string()]);
        assert!(!s.has_favicon);
        // Players present but without numbers: treated as missing.
        let s = parse_status(
            r#"{"version": {"name": "x", "protocol": 5}, "players": {"online": "2"}}"#,
        )
        .unwrap();
        assert_eq!(s.players, None);
    }

    #[test]
    fn caps_sample_names() {
        let sample: Vec<String> = (0..50)
            .map(|i| format!(r#"{{"name": "p{i}", "id": "x"}}"#))
            .collect();
        let json = format!(
            r#"{{"version": {{"name": "x", "protocol": 1}}, "players": {{"online": 50, "max": 50, "sample": [{}]}}}}"#,
            sample.join(",")
        );
        let s = parse_status(&json).unwrap();
        assert_eq!(s.players.unwrap().sample.len(), MAX_SAMPLE_NAMES);
    }

    #[test]
    fn deep_components_do_not_overflow() {
        let mut json = String::from(r#"{"text": "end"}"#);
        // 60 levels of object + array: under serde_json's own limit of 128.
        for _ in 0..60 {
            json = format!(r#"{{"text": "a", "extra": [{json}]}}"#);
        }
        let full =
            format!(r#"{{"version": {{"name": "x", "protocol": 1}}, "description": {json}}}"#);
        let s = parse_status(&full).unwrap();
        assert!(s.motd.starts_with('a'));
        assert!(s.motd.len() <= MAX_COMPONENT_DEPTH, "{}", s.motd.len());
        assert!(!s.motd.contains("end"));

        // Past 128 levels serde_json itself refuses the text.
        let mut json = String::from("\"x\"");
        for _ in 0..200 {
            json = format!("[{json}]");
        }
        let full =
            format!(r#"{{"version": {{"name": "x", "protocol": 1}}, "description": {json}}}"#);
        assert!(matches!(parse_status(&full), Err(DecodeError::Json(_))));
    }

    #[test]
    fn rejects_malformed_json() {
        assert!(matches!(parse_status(""), Err(DecodeError::Json(_))));
        assert!(matches!(
            parse_status("{\"version\":"),
            Err(DecodeError::Json(_))
        ));
        assert!(matches!(parse_status("<html>"), Err(DecodeError::Json(_))));
        assert_eq!(
            parse_status("[]"),
            Err(DecodeError::MissingField("version"))
        );
        assert_eq!(
            parse_status("{}"),
            Err(DecodeError::MissingField("version"))
        );
        assert_eq!(
            parse_status(r#"{"version": {"name": "1.21.1"}}"#),
            Err(DecodeError::MissingField("version"))
        );
        assert_eq!(
            parse_status(r#"{"version": {"name": 1, "protocol": 767}}"#),
            Err(DecodeError::MissingField("version"))
        );
        assert_eq!(
            parse_status(r#"{"version": {"name": "x", "protocol": 99999999999}}"#),
            Err(DecodeError::MissingField("version"))
        );
    }

    #[test]
    fn strip_formatting_edge_cases() {
        assert_eq!(strip_formatting("§"), "");
        assert_eq!(strip_formatting("a§"), "a");
        assert_eq!(strip_formatting("§§a"), "a");
        assert_eq!(strip_formatting("§x§f§f§0§0§0§0Red"), "Red");
        assert_eq!(strip_formatting("ñandú §lé"), "ñandú é");
    }
}
