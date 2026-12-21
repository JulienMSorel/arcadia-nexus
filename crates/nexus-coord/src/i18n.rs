//! Console texts of the coordinator, from the shared `i18n/*.json` files
//! (keys `coord.*`), embedded at build time.

use std::collections::BTreeMap;

const EN: &str = include_str!("../../../i18n/en.json");
const ES: &str = include_str!("../../../i18n/es.json");

/// Every key the coordinator uses; a test checks they exist in both files.
pub const KEYS: &[&str] = &[
    "coord.banner",
    "coord.usage",
    "coord.data_dir",
    "coord.tls.created",
    "coord.tls.fingerprint",
    "coord.serve.listening",
    "coord.relay.connected",
    "coord.relay.disconnected",
    "coord.relay.not_allowed",
    "coord.relay.reason.closed",
    "coord.relay.reason.replaced",
    "coord.relay.reason.idle",
    "coord.relay.reason.removed",
    "coord.relay.reason.unexpected",
    "coord.relay.reason.malformed",
    "coord.relay.reason.io",
    "coord.invite.created_owner",
    "coord.invite.created_guest",
    "coord.invite.access_title",
    "coord.invite.access_entry",
    "coord.invite.unknown_device",
    "coord.invite.not_owner",
    "coord.devices.none",
    "coord.devices.col_id",
    "coord.devices.col_name",
    "coord.devices.col_ip",
    "coord.devices.col_role",
    "coord.devices.col_access",
    "coord.devices.owner",
    "coord.devices.guest",
    "coord.devices.access_all",
    "coord.devices.access_none",
    "coord.devices.access_entry",
    "coord.error",
    "coord.cli.unknown_command",
    "coord.cli.unknown_flag",
    "coord.cli.missing_value",
    "coord.cli.bad_lang",
    "coord.cli.bad_listen",
    "coord.cli.bad_port",
    "coord.cli.bad_role",
    "coord.cli.bad_ports",
    "coord.cli.missing_role",
    "coord.cli.bad_device",
    "coord.cli.guest_needs_device",
    "coord.cli.device_needs_ports",
    "coord.cli.ports_need_device",
    "coord.cli.owner_no_ports",
    "coord.serve.settings",
    "coord.outside.duckdns_ok",
    "coord.outside.duckdns_ok_no_ip",
    "coord.outside.duckdns_refused",
    "coord.outside.duckdns_failed",
    "coord.outside.duckdns_off",
    "coord.outside.port_open",
    "coord.outside.port_closed",
    "coord.outside.port_failed",
    "coord.outside.settings",
    "coord.check.disabled",
    "coord.check.too_soon",
    "coord.check.needs_ip",
    "coord.check.failed",
    "coord.check.checking",
    "coord.check.not_listening",
    "coord.status.duckdns_ok",
    "coord.status.duckdns_ko",
    "coord.status.duckdns_error",
    "coord.status.duckdns_waiting",
    "coord.status.duckdns_removed",
    "coord.status.duckdns_none",
    "coord.status.ip",
    "coord.status.ip_unknown",
    "coord.status.tcp_open",
    "coord.status.tcp_closed",
    "coord.status.tcp_other_ip",
    "coord.status.tcp_unknown",
    "coord.status.tcp_off",
    "coord.status.udp_open",
    "coord.status.udp_unknown",
    "coord.duckdns.saved",
    "coord.duckdns.file",
    "coord.duckdns.lock_warning",
    "coord.duckdns.picked_up",
    "coord.duckdns.cleared",
    "coord.duckdns.nothing",
    "coord.duckdns.none",
    "coord.duckdns.domains",
    "coord.duckdns.token",
    "coord.time.now",
    "coord.time.seconds",
    "coord.time.minutes",
    "coord.time.hours",
    "coord.time.days",
    "coord.cli.duckdns_action",
    "coord.cli.bad_domain",
    "coord.cli.bad_token",
    "coord.cli.missing_domain",
    "coord.cli.missing_token",
    "coord.cli.bad_action",
    "coord.cli.missing_invite_id",
    "coord.cli.missing_device_id",
    "coord.cli.bad_id",
    "coord.cli.missing_address",
    "coord.cli.bad_address",
    "coord.invite.expires",
    "coord.invite.details",
    "coord.invite.join_hint",
    "coord.invites.none",
    "coord.invites.col_state",
    "coord.invites.pending",
    "coord.invites.used",
    "coord.invites.removed_device",
    "coord.invites.expired",
    "coord.invites.revoked_state",
    "coord.invites.revoked",
    "coord.invites.not_found",
    "coord.invites.already_used",
    "coord.devices.removed",
    "coord.devices.removed_relay",
    "coord.devices.not_found",
    "coord.devices.last_owner",
    "coord.devices.access_changed",
    "coord.devices.access_next_sync",
    "coord.devices.not_a_guest",
    "coord.cli.missing_guest_id",
    "coord.cli.access_needs_device",
    "coord.address.not_set",
    "coord.address.invalid",
    "coord.address.current_set",
    "coord.address.current_duckdns",
    "coord.address.saved",
    "coord.address.cleared",
    "coord.time.in_now",
    "coord.time.in_minutes",
    "coord.time.in_hours",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    /// `en`, `es`, or a locale such as `es-MX` / `en_US.UTF-8`.
    pub fn parse(text: &str) -> Option<Lang> {
        let lower = text.trim().to_ascii_lowercase();
        let base = lower.split(['-', '_', '.']).next().unwrap_or("");
        match base {
            "en" => Some(Lang::En),
            "es" => Some(Lang::Es),
            _ => None,
        }
    }
}

/// The language to use: `--lang`, else `ARCADIA_NEXUS_LANG`, else the
/// system locale, else English.
pub fn pick(flag: Option<Lang>, env: Option<&str>, locale: Option<&str>) -> Lang {
    flag.or_else(|| env.and_then(Lang::parse))
        .or_else(|| locale.and_then(Lang::parse))
        .unwrap_or(Lang::En)
}

/// Loaded texts for one language, falling back to English per key.
pub struct Texts {
    texts: BTreeMap<String, String>,
    fallback: BTreeMap<String, String>,
}

fn load(json: &str) -> BTreeMap<String, String> {
    serde_json::from_str(json).unwrap_or_default()
}

impl Texts {
    pub fn new(lang: Lang) -> Texts {
        let texts = match lang {
            Lang::En => load(EN),
            Lang::Es => load(ES),
        };
        Texts {
            texts,
            fallback: load(EN),
        }
    }

    /// The text for `key`, or the key itself if it is missing everywhere.
    pub fn t(&self, key: &str) -> String {
        self.texts
            .get(key)
            .or_else(|| self.fallback.get(key))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    /// [`Texts::t`] with `{name}` placeholders replaced.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        args.iter().fold(self.t(key), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_exists_in_both_languages() {
        let (en, es) = (load(EN), load(ES));
        assert!(!en.is_empty() && !es.is_empty(), "i18n files must parse");
        for key in KEYS {
            assert!(en.contains_key(*key), "en.json misses {key}");
            assert!(es.contains_key(*key), "es.json misses {key}");
        }
        let coord = |m: &BTreeMap<String, String>| {
            m.keys()
                .filter(|k| k.starts_with("coord."))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            coord(&en),
            coord(&es),
            "coord.* keys differ between en and es"
        );
        for key in coord(&en) {
            assert!(KEYS.contains(&key.as_str()), "{key} is not used any more");
        }
    }

    #[test]
    fn placeholders_match_between_languages() {
        let (en, es) = (load(EN), load(ES));
        let holes = |s: &str| {
            let mut v: Vec<String> = s
                .split('{')
                .skip(1)
                .filter_map(|p| p.split_once('}').map(|(n, _)| n.to_string()))
                .collect();
            v.sort();
            v
        };
        for key in KEYS {
            assert_eq!(holes(&en[*key]), holes(&es[*key]), "placeholders of {key}");
        }
    }

    #[test]
    fn language_choice() {
        assert_eq!(Lang::parse("es-MX"), Some(Lang::Es));
        assert_eq!(Lang::parse("en_US.UTF-8"), Some(Lang::En));
        assert_eq!(Lang::parse("fr"), None);
        assert_eq!(pick(Some(Lang::En), Some("es"), Some("es-AR")), Lang::En);
        assert_eq!(pick(None, Some("es"), Some("en-US")), Lang::Es);
        assert_eq!(pick(None, None, Some("es-419")), Lang::Es);
        assert_eq!(pick(None, Some("xx"), Some("de-DE")), Lang::En);
    }

    #[test]
    fn formatting_and_fallback() {
        let t = Texts::new(Lang::Es);
        assert!(t
            .tf("coord.serve.listening", &[("addr", "0.0.0.0:8443")])
            .contains("0.0.0.0:8443"));
        assert_eq!(t.t("coord.no.such.key"), "coord.no.such.key");
    }
}
