//! Texts of the app, from the shared `i18n/*.json` files, embedded at build
//! time like the coordinator's: console (`agent.*`, `service.*`) and window
//! (`app.*`, `nav.*`, `settings.*`, `theme.*`, `devices.*`, `invites.*`,
//! `minecraft.*`, `tray.*`).

use std::collections::BTreeMap;

const EN: &str = include_str!("../../../i18n/en.json");
const ES: &str = include_str!("../../../i18n/es.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    /// The config value (`language = "en"`).
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Es => "es",
        }
    }

    /// `en`, `es`, or a locale such as `es-MX` / `en_US.UTF-8`.
    pub fn parse(text: &str) -> Option<Lang> {
        let lower = text.trim().to_ascii_lowercase();
        match lower.split(['-', '_', '.']).next().unwrap_or("") {
            "en" => Some(Lang::En),
            "es" => Some(Lang::Es),
            _ => None,
        }
    }
}

/// The language to use: `--lang`, else `ARCADIA_NEXUS_LANG`, else the
/// system locale, else English.
#[cfg(test)]
pub fn pick(flag: Option<Lang>, env: Option<&str>, locale: Option<&str>) -> Lang {
    pick_with_config(flag, env, "", locale)
}

/// Like [`pick`], with the `language` of `config.toml` (empty = follow the
/// system) between the environment variable and the system locale.
pub fn pick_with_config(
    flag: Option<Lang>,
    env: Option<&str>,
    config: &str,
    locale: Option<&str>,
) -> Lang {
    flag.or_else(|| env.and_then(Lang::parse))
        .or_else(|| Lang::parse(config))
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

    /// [`Texts::t`] with `{name}` placeholders replaced. In one pass, so
    /// a value that looks like a placeholder (a file may be called
    /// `{device}`) stays as it is.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let text = self.t(key);
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find('{') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let known = args.iter().find_map(|(name, value)| {
                let after = rest[1..].strip_prefix(name)?.strip_prefix('}')?;
                Some((value, after))
            });
            match known {
                Some((value, after)) => {
                    out.push_str(value);
                    rest = after;
                }
                None => {
                    out.push('{');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Key prefixes this app owns in the shared i18n files.
    const PREFIXES: [&str; 13] = [
        "agent.",
        "app.",
        "nav.",
        "settings.",
        "theme.",
        "devices.",
        "tray.",
        "service.",
        "join.",
        "uninstall.",
        "invites.",
        "minecraft.",
        "files.",
    ];

    fn app_keys(m: &BTreeMap<String, String>) -> Vec<String> {
        m.keys()
            .filter(|k| PREFIXES.iter().any(|p| k.starts_with(p)))
            .cloned()
            .collect()
    }

    /// Every key of this app the code uses, collected from the sources, so
    /// a typo in a key is caught here and not by Greg.
    pub(crate) fn used_keys() -> Vec<String> {
        let sources = [
            include_str!("main.rs"),
            include_str!("cli.rs"),
            include_str!("console.rs"),
            include_str!("store.rs"),
            include_str!("theme.rs"),
            include_str!("view.rs"),
            include_str!("service.rs"),
            include_str!("gui/mod.rs"),
            include_str!("gui/screens.rs"),
            include_str!("gui/invites.rs"),
            include_str!("invites_view.rs"),
            include_str!("invite_worker.rs"),
            include_str!("tray.rs"),
            include_str!("install/mod.rs"),
            include_str!("install/exec.rs"),
            include_str!("gui/join.rs"),
            include_str!("gui/uninstall.rs"),
            include_str!("gui/minecraft.rs"),
            include_str!("gui/guest.rs"),
            include_str!("minecraft_view.rs"),
            include_str!("gui/files.rs"),
            include_str!("files/helper.rs"),
            include_str!("files/list.rs"),
            include_str!("files/policy.rs"),
            include_str!("files/service.rs"),
            include_str!("files/view.rs"),
            include_str!("gui/explorer/mod.rs"),
            include_str!("gui/explorer/list.rs"),
            include_str!("gui/explorer/trash.rs"),
            include_str!("gui/explorer/dialogs.rs"),
            include_str!("gui/explorer/transfers.rs"),
            include_str!("gui/explorer/quit.rs"),
            include_str!("files/explorer/devices.rs"),
            include_str!("files/explorer/dates.rs"),
            include_str!("files/explorer/listing.rs"),
            include_str!("files/explorer/names.rs"),
            include_str!("files/explorer/queue.rs"),
            include_str!("files/explorer/state.rs"),
            include_str!("files/explorer/texts.rs"),
        ];
        let mut keys = Vec::new();
        for source in sources {
            for part in source.split('"').skip(1).step_by(2) {
                let is_key = PREFIXES
                    .iter()
                    .any(|p| part.starts_with(p) && part.len() > p.len())
                    && part
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_');
                // File names such as "agent.log" look like keys.
                let is_file = [".log", ".json", ".toml"].iter().any(|e| part.ends_with(e));
                if is_key && !is_file && !part.ends_with('.') {
                    keys.push(part.to_string());
                }
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    #[test]
    fn every_key_exists_in_both_languages() {
        let (en, es) = (load(EN), load(ES));
        assert!(!en.is_empty() && !es.is_empty(), "i18n files must parse");
        assert_eq!(
            app_keys(&en),
            app_keys(&es),
            "keys differ between en and es"
        );
        let used = used_keys();
        assert!(used.len() > 150, "found only {} keys", used.len());
        for key in used {
            assert!(en.contains_key(&key), "en.json misses {key}");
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
        for key in app_keys(&en) {
            assert_eq!(holes(&en[&key]), holes(&es[&key]), "placeholders of {key}");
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
        // The config's language sits between the variable and the locale.
        assert_eq!(pick_with_config(None, None, "es", Some("en-US")), Lang::Es);
        assert_eq!(pick_with_config(None, Some("en"), "es", None), Lang::En);
        assert_eq!(pick_with_config(Some(Lang::En), None, "es", None), Lang::En);
        assert_eq!(pick_with_config(None, None, "", Some("es-CL")), Lang::Es);
        assert_eq!(Lang::Es.code(), "es");
        assert_eq!(Lang::parse(Lang::En.code()), Some(Lang::En));
    }

    #[test]
    fn formatting_and_fallback() {
        let t = Texts::new(Lang::Es);
        assert_eq!(
            t.tf("agent.run.handshake", &[("ip", "100.64.0.1")]),
            "El túnel con 100.64.0.1 está activo."
        );
        assert_eq!(t.t("agent.no.such.key"), "agent.no.such.key");
        // A value never fills a hole of another one.
        assert_eq!(
            t.tf(
                "files.exists.title.remote",
                &[("name", "{place}{"), ("place", "{name}")]
            ),
            "«{place}{» ya existe en {name}"
        );
    }
}
