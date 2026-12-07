//! DuckDNS, pure part: checking the domain and token Greg types, the
//! update URL, and reading DuckDNS's answer. No I/O.
//!
//! The update is `GET <base>?domains=<d>&token=<t>&ip=&verbose=true`
//! (<https://www.duckdns.org/spec.jsp>). With `ip` empty DuckDNS uses the
//! address the request comes from, which is the PC's public IP. The
//! verbose answer is four lines: `OK`, the IPv4 address, the IPv6 address
//! (often empty) and `UPDATED` or `NOCHANGE`; a refused update is `KO`.
//!
//! The token is a secret: [`redact_token`] is the only way it is shown.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// DuckDNS's update endpoint.
pub const DEFAULT_UPDATE_URL: &str = "https://www.duckdns.org/update";
/// Suffix of every DuckDNS name.
pub const SUFFIX: &str = ".duckdns.org";

/// Checks and normalises a DuckDNS domain as typed: `example`,
/// `Example.duckdns.org` or `example.duckdns.org.` all give `example`. A
/// label of 1 to 63 letters, digits and `-`, not starting or ending with
/// `-`.
pub fn normalize_domain(text: &str) -> Option<String> {
    let lower = text.trim().trim_end_matches('.').to_ascii_lowercase();
    let label = lower.strip_suffix(SUFFIX).unwrap_or(&lower);
    let ok = (1..=63).contains(&label.len())
        && label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !label.starts_with('-')
        && !label.ends_with('-');
    ok.then(|| label.to_string())
}

/// Parses `--domain a,b`: every domain normalised, repeats removed, at
/// least one.
pub fn parse_domains(text: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let d = normalize_domain(part)?;
        if !out.contains(&d) {
            out.push(d);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The full name of a domain label: `example.duckdns.org`.
pub fn full_name(domain: &str) -> String {
    format!("{domain}{SUFFIX}")
}

/// A DuckDNS token: a UUID (`8-4-4-4-12` hex digits). Returned trimmed and
/// lowercase.
pub fn normalize_token(text: &str) -> Option<String> {
    let t = text.trim().to_ascii_lowercase();
    let groups: Vec<&str> = t.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    let ok = groups.len() == lens.len()
        && groups
            .iter()
            .zip(lens)
            .all(|(g, n)| g.len() == n && g.chars().all(|c| c.is_ascii_hexdigit()));
    ok.then_some(t)
}

/// The token as it may be shown: only its last four characters
/// (`********-****-****-****-********abcd`).
pub fn redact_token(token: &str) -> String {
    let tail: String = token
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("********-****-****-****-********{tail}")
}

/// The update URL. `domains` and `token` must come from
/// [`normalize_domain`] and [`normalize_token`] (nothing to escape then).
pub fn update_url(base: &str, domains: &[String], token: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!(
        "{base}{sep}domains={}&token={token}&ip=&verbose=true",
        domains.join(",")
    )
}

/// What DuckDNS answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// `OK`: the name now points at `ipv4` (and `ipv6` if any); `changed`
    /// when DuckDNS said `UPDATED`.
    Ok {
        ipv4: Option<Ipv4Addr>,
        ipv6: Option<Ipv6Addr>,
        changed: bool,
    },
    /// `KO`: wrong token or a domain that is not this account's.
    Ko,
}

impl Answer {
    /// The public IP the answer reports (IPv4 first).
    pub fn public_ip(&self) -> Option<IpAddr> {
        match self {
            Answer::Ok { ipv4, ipv6, .. } => ipv4.map(IpAddr::V4).or_else(|| ipv6.map(IpAddr::V6)),
            Answer::Ko => None,
        }
    }
}

/// Reads DuckDNS's answer body. Anything other than `OK...` or `KO` is an
/// error (with a short, token-free description).
pub fn parse_answer(body: &str) -> Result<Answer, String> {
    let mut lines = body.trim_start().lines().map(str::trim);
    match lines.next() {
        Some("OK") => {
            let ipv4 = lines.next().and_then(|l| l.parse().ok());
            let ipv6 = lines.next().and_then(|l| l.parse().ok());
            let changed = lines.next() == Some("UPDATED");
            Ok(Answer::Ok {
                ipv4,
                ipv6,
                changed,
            })
        }
        Some("KO") => Ok(Answer::Ko),
        Some(other) => {
            let shown: String = other.chars().take(40).collect();
            Err(format!("unexpected answer \"{shown}\""))
        }
        None => Err("empty answer".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "00000000-0000-0000-0000-000000000000";

    #[test]
    fn domains_are_labels() {
        assert_eq!(normalize_domain("example").as_deref(), Some("example"));
        assert_eq!(
            normalize_domain(" Example.DuckDNS.org. ").as_deref(),
            Some("example")
        );
        assert_eq!(normalize_domain("my-pc-2").as_deref(), Some("my-pc-2"));
        for bad in [
            "",
            "-x",
            "x-",
            "a.b",
            "a b",
            "ñandú",
            "example.com",
            &"x".repeat(64),
        ] {
            assert_eq!(normalize_domain(bad), None, "{bad}");
        }
        assert_eq!(
            parse_domains("example, other.duckdns.org,example").unwrap(),
            ["example", "other"]
        );
        assert_eq!(parse_domains(" , "), None);
        assert_eq!(parse_domains("ok,bad.name"), None);
        assert_eq!(full_name("example"), "example.duckdns.org");
    }

    #[test]
    fn tokens_are_uuids_and_shown_redacted() {
        assert_eq!(
            normalize_token(&format!(" {TOKEN} ")).as_deref(),
            Some(TOKEN)
        );
        assert_eq!(
            normalize_token("ABCDEF00-0000-0000-0000-00000000ABCD").as_deref(),
            Some("abcdef00-0000-0000-0000-00000000abcd")
        );
        for bad in [
            "",
            "token",
            "00000000000000000000000000000000",
            "0000000-00000-0000-0000-000000000000",
            "g0000000-0000-0000-0000-000000000000",
        ] {
            assert_eq!(normalize_token(bad), None, "{bad}");
        }
        let shown = redact_token("abcdef00-0000-0000-0000-00000000abcd");
        assert_eq!(shown, "********-****-****-****-********abcd");
        assert!(!shown.contains("abcdef00"));
    }

    #[test]
    fn update_url_has_domains_token_and_empty_ip() {
        let url = update_url(
            DEFAULT_UPDATE_URL,
            &["example".into(), "other".into()],
            TOKEN,
        );
        assert_eq!(
            url,
            format!("https://www.duckdns.org/update?domains=example,other&token={TOKEN}&ip=&verbose=true")
        );
        assert!(
            update_url("http://127.0.0.1:9/update?x=1", &["a".into()], TOKEN)
                .starts_with("http://127.0.0.1:9/update?x=1&domains=a&")
        );
    }

    #[test]
    fn answers() {
        assert_eq!(
            parse_answer("OK\n203.0.113.7\n\nUPDATED").unwrap(),
            Answer::Ok {
                ipv4: Some("203.0.113.7".parse().unwrap()),
                ipv6: None,
                changed: true
            }
        );
        let same = parse_answer("OK\r\n203.0.113.7\r\n2001:db8::7\r\nNOCHANGE\r\n").unwrap();
        assert_eq!(
            same,
            Answer::Ok {
                ipv4: Some("203.0.113.7".parse().unwrap()),
                ipv6: Some("2001:db8::7".parse().unwrap()),
                changed: false
            }
        );
        assert_eq!(same.public_ip(), Some("203.0.113.7".parse().unwrap()));
        // Not verbose: just OK.
        let bare = parse_answer("OK").unwrap();
        assert_eq!(bare.public_ip(), None);
        assert_eq!(parse_answer("KO").unwrap(), Answer::Ko);
        assert_eq!(Answer::Ko.public_ip(), None);
        assert!(parse_answer("").is_err());
        assert!(parse_answer("<html>blocked</html>")
            .unwrap_err()
            .contains("unexpected"));
    }
}
