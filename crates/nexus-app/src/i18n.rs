//! Console texts of the app, from the shared `i18n/*.json` files (keys
//! `agent.*`), embedded at build time like the coordinator's.

use std::collections::BTreeMap;

const EN: &str = include_str!("../../../i18n/en.json");
const ES: &str = include_str!("../../../i18n/es.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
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
pub(crate) mod tests {
    use super::*;

    fn agent_keys(m: &BTreeMap<String, String>) -> Vec<String> {
        m.keys()
            .filter(|k| k.starts_with("agent."))
            .cloned()
            .collect()
    }

    /// Every `agent.*` key the code uses, collected from the sources, so a
    /// typo in a key is caught here and not by Greg.
    pub(crate) fn used_keys() -> Vec<String> {
        let sources = [
            include_str!("main.rs"),
            include_str!("cli.rs"),
            include_str!("console.rs"),
            include_str!("store.rs"),
        ];
        let mut keys = Vec::new();
        for source in sources {
            for part in source.split('"').skip(1).step_by(2) {
                let is_key = part.starts_with("agent.")
                    && part.len() > 6
                    && part
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_');
                if is_key && !part.ends_with('.') {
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
            agent_keys(&en),
            agent_keys(&es),
            "agent.* keys differ between en and es"
        );
        let used = used_keys();
        assert!(used.len() > 50, "found only {} keys", used.len());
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
        for key in agent_keys(&en) {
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
    }

    #[test]
    fn formatting_and_fallback() {
        let t = Texts::new(Lang::Es);
        assert_eq!(
            t.tf("agent.run.handshake", &[("ip", "100.64.0.1")]),
            "El túnel con 100.64.0.1 está activo."
        );
        assert_eq!(t.t("agent.no.such.key"), "agent.no.such.key");
    }
}
