//! Invite codes: the one text a new device pastes to join (Greg,
//! 2026-12-07: one code, no link). It carries everything the device needs
//! to reach the coordinator and redeem its one-time invite: the
//! coordinator's address, the SHA-256 fingerprint of its self-signed
//! certificate (pinned), and the invite token. The role is not in the
//! code: the coordinator knows it.
//!
//! **Text form**: `nexus1:` followed by the binary form in URL-safe base64
//! without padding (`A-Z a-z 0-9 - _`). For `example.duckdns.org:8443`
//! the code is 130 characters.
//!
//! **Binary form** (version 1, big endian):
//!
//! | Bytes | Field |
//! |-------|-------|
//! | 1 | version, `1` |
//! | 1 | host kind: `1` DNS name, `4` IPv4, `6` IPv6 |
//! | 1 + n, or 4, or 16 | the host: a length (1..=253) and the ASCII name, or the address |
//! | 2 | port (1..=65535) |
//! | 32 | certificate fingerprint (SHA-256) |
//! | 32 | invite token |
//! | 4 | CRC-32 (IEEE) of every byte before it |
//!
//! The checksum catches a mistyped or damaged paste: any change of one
//! character changes at most 6 neighbouring bits, a burst CRC-32 always
//! detects, and a truncated code is too short for the length its header
//! announces. [`InviteCode::parse`] tells these apart
//! ([`InviteCodeError`]) so the app can say what went wrong.
//!
//! Parsing is tolerant of how codes travel: whitespace and line breaks
//! anywhere (chat apps wrap long words), zero-width characters, quotes or
//! backticks around it, and the case of the `nexus1:` prefix. The base64
//! part itself is case-sensitive.
//!
//! No I/O here.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE_NO_PAD};
use base64::engine::DecodePaddingMode;
use base64::{alphabet, Engine as _};

/// The text before the base64 part, lowercase.
pub const PREFIX: &str = "nexus1:";
/// Version byte of the binary form this build writes and reads.
pub const VERSION: u8 = 1;
/// Bytes of the certificate fingerprint (SHA-256).
pub const FINGERPRINT_LEN: usize = 32;
/// Bytes of the invite token.
pub const TOKEN_LEN: usize = 32;
/// Longest DNS name in a code.
pub const MAX_HOST_NAME: usize = 253;

const KIND_NAME: u8 = 1;
const KIND_V4: u8 = 4;
const KIND_V6: u8 = 6;
const CRC_LEN: usize = 4;
/// Version, kind, port, fingerprint, token and checksum: everything but
/// the host.
const FIXED_LEN: usize = 1 + 1 + 2 + FINGERPRINT_LEN + TOKEN_LEN + CRC_LEN;
/// Shortest binary form: a one-letter DNS name.
const MIN_LEN: usize = FIXED_LEN + 1 + 1;
/// Longest binary form: a DNS name of [`MAX_HOST_NAME`] characters.
const MAX_LEN: usize = FIXED_LEN + 1 + MAX_HOST_NAME;

/// Decodes base64 whose last character carries stray low bits; used only
/// to tell a truncated code from a damaged one, never to accept a code.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Why a text is not a usable invite code. Every variant means "copy the
/// whole code again"; they differ so the app can say why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InviteCodeError {
    /// Nothing was pasted.
    Empty,
    /// It does not start with `nexus1:` (not an invite code at all).
    NotACode,
    /// A code from a newer (or unknown) version of Arcadia Nexus.
    UnsupportedVersion(u32),
    /// A character that cannot be part of a code.
    BadCharacter,
    /// Shorter than the code says it is: cut off while copying.
    TooShort,
    /// Longer than the code says it is: something was added to it.
    TooLong,
    /// The checksum does not match: a character was changed.
    Damaged,
    /// [`InviteCode::new`]: not a `host:port` coordinator address.
    BadAddress,
    /// [`InviteCode::new`]: not a SHA-256 fingerprint.
    BadFingerprint,
    /// [`InviteCode::new`]: not an invite token (43 base64url characters).
    BadToken,
}

impl fmt::Display for InviteCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InviteCodeError::Empty => f.write_str("no invite code"),
            InviteCodeError::NotACode => f.write_str("not an invite code (nexus1:...)"),
            InviteCodeError::UnsupportedVersion(v) => {
                write!(f, "invite code version {v} is not supported")
            }
            InviteCodeError::BadCharacter => f.write_str("the invite code has a wrong character"),
            InviteCodeError::TooShort => f.write_str("the invite code is cut off"),
            InviteCodeError::TooLong => f.write_str("the invite code has extra characters"),
            InviteCodeError::Damaged => f.write_str("the invite code is damaged (checksum)"),
            InviteCodeError::BadAddress => f.write_str("not a host:port coordinator address"),
            InviteCodeError::BadFingerprint => f.write_str("not a SHA-256 fingerprint"),
            InviteCodeError::BadToken => f.write_str("not an invite token"),
        }
    }
}

impl std::error::Error for InviteCodeError {}

/// The coordinator host in a code.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    /// A DNS name, lowercase (`example.duckdns.org`).
    Name(String),
    Ip(IpAddr),
}

impl Host {
    /// Reads a host: an IP address (IPv6 with or without brackets) or a
    /// DNS name (labels of letters, digits and `-`, at most 253
    /// characters). Names are lowercased.
    pub fn parse(text: &str) -> Option<Host> {
        let inner = text
            .strip_prefix('[')
            .and_then(|t| t.strip_suffix(']'))
            .unwrap_or(text);
        if let Ok(ip) = inner.parse::<IpAddr>() {
            return Some(Host::Ip(ip));
        }
        // Brackets are only for IPv6 addresses.
        if inner.len() != text.len() || !is_dns_name(text) {
            return None;
        }
        Some(Host::Name(text.to_ascii_lowercase()))
    }
}

impl fmt::Display for Host {
    /// The host as it goes before `:port` (IPv6 in brackets).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Host::Name(name) => f.write_str(name),
            Host::Ip(IpAddr::V4(ip)) => write!(f, "{ip}"),
            Host::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]"),
        }
    }
}

fn is_dns_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_HOST_NAME
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Splits a coordinator address `host:port` (`example.duckdns.org:8443`,
/// `203.0.113.5:8443`, `[2001:db8::1]:8443`). `None` without a valid host
/// or a non-zero port.
pub fn parse_address(text: &str) -> Option<(Host, u16)> {
    let (host, port) = text.trim().rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    // A bare IPv6 address must be in brackets: `2001:db8::1:8443` is
    // ambiguous.
    if host.contains(':') && !host.starts_with('[') {
        return None;
    }
    Some((Host::parse(host)?, port))
}

/// Reads a SHA-256 fingerprint as people and the coordinator write it:
/// 64 hex digits, any case, with or without `:`, spaces or `-`.
pub fn parse_fingerprint(text: &str) -> Option<[u8; FINGERPRINT_LEN]> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| !matches!(b, b':' | b' ' | b'-'))
        .collect();
    if digits.len() != FINGERPRINT_LEN * 2 {
        return None;
    }
    let mut out = [0u8; FINGERPRINT_LEN];
    for (i, pair) in digits.chunks(2).enumerate() {
        let hex = std::str::from_utf8(pair).ok()?;
        out[i] = u8::from_str_radix(hex, 16).ok()?;
    }
    Some(out)
}

/// The fingerprint as the coordinator prints it: uppercase hex pairs
/// joined by `:`.
pub fn fingerprint_text(fingerprint: &[u8; FINGERPRINT_LEN]) -> String {
    fingerprint
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Reads an invite token as the coordinator makes it: 32 bytes in
/// URL-safe base64 without padding (43 characters).
pub fn parse_token(text: &str) -> Option<[u8; TOKEN_LEN]> {
    let bytes = URL_SAFE_NO_PAD.decode(text.trim()).ok()?;
    bytes.try_into().ok()
}

/// The token in its text form (what `POST /v1/register` takes).
pub fn token_text(token: &[u8; TOKEN_LEN]) -> String {
    URL_SAFE_NO_PAD.encode(token)
}

/// CRC-32 (IEEE 802.3, reflected, as in zip and PNG).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Everything a new device needs to join: where the coordinator is, which
/// certificate it must present, and the one-time token. `Debug` hides the
/// token; there is no `Display` (use [`InviteCode::encode`] where the code
/// is meant to go).
#[derive(Clone, PartialEq, Eq)]
pub struct InviteCode {
    pub host: Host,
    pub port: u16,
    /// SHA-256 of the coordinator's certificate.
    pub fingerprint: [u8; FINGERPRINT_LEN],
    /// The one-time invite token.
    pub token: [u8; TOKEN_LEN],
}

impl fmt::Debug for InviteCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InviteCode")
            .field("coordinator", &self.coordinator())
            .field("fingerprint", &fingerprint_text(&self.fingerprint))
            .field("token", &"<redacted>")
            .finish()
    }
}

impl InviteCode {
    /// A code from the coordinator's text forms: its address (`host:port`),
    /// its fingerprint (`AB:CD:...`) and the token it generated.
    pub fn new(coordinator: &str, fingerprint: &str, token: &str) -> Result<Self, InviteCodeError> {
        let (host, port) = parse_address(coordinator).ok_or(InviteCodeError::BadAddress)?;
        Ok(InviteCode {
            host,
            port,
            fingerprint: parse_fingerprint(fingerprint).ok_or(InviteCodeError::BadFingerprint)?,
            token: parse_token(token).ok_or(InviteCodeError::BadToken)?,
        })
    }

    /// The coordinator's `host:port` (IPv6 in brackets).
    pub fn coordinator(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// The fingerprint as the coordinator prints it (`AB:CD:...`).
    pub fn fingerprint_text(&self) -> String {
        fingerprint_text(&self.fingerprint)
    }

    /// The token as `POST /v1/register` takes it.
    pub fn token_text(&self) -> String {
        token_text(&self.token)
    }

    /// The binary form (see the module docs).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_LEN);
        out.push(VERSION);
        match &self.host {
            Host::Name(name) => {
                // Names longer than 253 cannot be built through
                // `Host::parse`; cut rather than write a wrong length.
                let name = &name.as_bytes()[..name.len().min(MAX_HOST_NAME)];
                out.push(KIND_NAME);
                out.push(name.len() as u8);
                out.extend_from_slice(name);
            }
            Host::Ip(IpAddr::V4(ip)) => {
                out.push(KIND_V4);
                out.extend_from_slice(&ip.octets());
            }
            Host::Ip(IpAddr::V6(ip)) => {
                out.push(KIND_V6);
                out.extend_from_slice(&ip.octets());
            }
        }
        out.extend_from_slice(&self.port.to_be_bytes());
        out.extend_from_slice(&self.fingerprint);
        out.extend_from_slice(&self.token);
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    /// The text code: `nexus1:` and the binary form in base64url.
    pub fn encode(&self) -> String {
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(self.to_bytes()))
    }

    /// Reads a pasted code (see the module docs for what is tolerated).
    pub fn parse(text: &str) -> Result<Self, InviteCodeError> {
        let clean = clean(text);
        if clean.is_empty() {
            return Err(InviteCodeError::Empty);
        }
        let (head, body) = clean.split_once(':').ok_or(InviteCodeError::NotACode)?;
        let version = head
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("nexus"))
            .map(|_| &head[5..])
            .ok_or(InviteCodeError::NotACode)?;
        let digits = version.bytes().all(|b| b.is_ascii_digit()) && !version.starts_with('0');
        match version.parse::<u32>() {
            Ok(1) if version == "1" => {}
            Ok(v) if digits => return Err(InviteCodeError::UnsupportedVersion(v)),
            _ => return Err(InviteCodeError::NotACode),
        }
        if body.is_empty() {
            return Err(InviteCodeError::TooShort);
        }
        if !body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(InviteCodeError::BadCharacter);
        }
        let bytes = match URL_SAFE_NO_PAD.decode(body) {
            Ok(bytes) => bytes,
            Err(_) => return Err(classify_broken_base64(body)),
        };
        Self::from_bytes(&bytes)
    }

    /// Reads the binary form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, InviteCodeError> {
        if bytes.len() < MIN_LEN {
            return Err(InviteCodeError::TooShort);
        }
        if bytes.len() > MAX_LEN {
            return Err(InviteCodeError::TooLong);
        }
        let (data, crc) = bytes.split_at(bytes.len() - CRC_LEN);
        let crc = u32::from_be_bytes(crc.try_into().expect("4 bytes"));
        if crc32(data) != crc {
            return Err(match expected_len(bytes) {
                Some(n) if bytes.len() < n => InviteCodeError::TooShort,
                Some(n) if bytes.len() > n => InviteCodeError::TooLong,
                _ => InviteCodeError::Damaged,
            });
        }
        if data[0] != VERSION {
            return Err(InviteCodeError::UnsupportedVersion(u32::from(data[0])));
        }
        if expected_len(bytes) != Some(bytes.len()) {
            return Err(InviteCodeError::Damaged);
        }
        let (host, rest) = match data[1] {
            KIND_NAME => {
                let len = usize::from(data[2]);
                let name =
                    std::str::from_utf8(&data[3..3 + len]).map_err(|_| InviteCodeError::Damaged)?;
                if !is_dns_name(name) {
                    return Err(InviteCodeError::Damaged);
                }
                (Host::Name(name.to_ascii_lowercase()), &data[3 + len..])
            }
            KIND_V4 => {
                let octets: [u8; 4] = data[2..6].try_into().expect("4 bytes");
                (Host::Ip(IpAddr::V4(Ipv4Addr::from(octets))), &data[6..])
            }
            _ => {
                let octets: [u8; 16] = data[2..18].try_into().expect("16 bytes");
                (Host::Ip(IpAddr::V6(Ipv6Addr::from(octets))), &data[18..])
            }
        };
        let port = u16::from_be_bytes([rest[0], rest[1]]);
        if port == 0 {
            return Err(InviteCodeError::Damaged);
        }
        let fingerprint = rest[2..2 + FINGERPRINT_LEN].try_into().expect("32 bytes");
        let token = rest[2 + FINGERPRINT_LEN..].try_into().expect("32 bytes");
        Ok(InviteCode {
            host,
            port,
            fingerprint,
            token,
        })
    }
}

/// The length a binary form with this header must have; `None` when the
/// version or host kind is unknown.
fn expected_len(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&VERSION) {
        return None;
    }
    let host = match *bytes.get(1)? {
        KIND_NAME => 1 + usize::from(*bytes.get(2)?),
        KIND_V4 => 4,
        KIND_V6 => 16,
        _ => return None,
    };
    Some(FIXED_LEN + host)
}

/// Why base64 that the strict decoder refused is broken: cut off (shorter
/// than its header says), or damaged. The lenient decode is only used to
/// read the header.
fn classify_broken_base64(body: &str) -> InviteCodeError {
    // One character too many for whole bytes: the last one is a fragment.
    let usable = if body.len() % 4 == 1 {
        &body[..body.len() - 1]
    } else {
        body
    };
    match LENIENT.decode(usable) {
        // Every whole code is longer: this one was cut off.
        Ok(bytes) if bytes.len() < MIN_LEN => InviteCodeError::TooShort,
        Ok(bytes) => match expected_len(&bytes) {
            Some(n) if bytes.len() < n => InviteCodeError::TooShort,
            Some(n) if bytes.len() > n => InviteCodeError::TooLong,
            _ => InviteCodeError::Damaged,
        },
        Err(_) => InviteCodeError::Damaged,
    }
}

/// Characters that copy-paste adds without anyone seeing them.
fn is_invisible(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}'
        )
}

/// The pasted text without whitespace, line breaks and invisible
/// characters anywhere, and without quotes, backticks or angle brackets
/// around it.
fn clean(text: &str) -> String {
    let joined: String = text.chars().filter(|c| !is_invisible(*c)).collect();
    joined
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '<' | '>' | '\u{201C}' | '\u{201D}'))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:\
                      AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";

    fn token() -> String {
        token_text(&std::array::from_fn(|i| (i * 7 + 3) as u8))
    }

    fn code(address: &str) -> InviteCode {
        InviteCode::new(address, FP, &token()).unwrap()
    }

    #[test]
    fn round_trips_names_ipv4_and_ipv6() {
        for address in [
            "example.duckdns.org:8443",
            "203.0.113.5:8443",
            "[2001:db8::1]:443",
            "a:1",
            "localhost:65535",
        ] {
            let c = code(address);
            let text = c.encode();
            assert!(text.starts_with("nexus1:"), "{text}");
            assert_eq!(InviteCode::parse(&text), Ok(c.clone()), "{address}");
            assert_eq!(c.coordinator(), address);
            assert_eq!(c.fingerprint_text(), FP);
            assert_eq!(c.token_text(), token());
        }
        // Names are stored lowercase.
        assert_eq!(
            code("Example.DuckDNS.org:8443").coordinator(),
            "example.duckdns.org:8443"
        );
        // The longest name fits.
        let long = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61)
        );
        assert_eq!(long.len(), MAX_HOST_NAME);
        let c = code(&format!("{long}:8443"));
        assert_eq!(InviteCode::parse(&c.encode()), Ok(c));
    }

    #[test]
    fn layout_is_versioned_and_compact() {
        let c = code("example.duckdns.org:8443");
        let bytes = c.to_bytes();
        assert_eq!(bytes[0], VERSION);
        assert_eq!(bytes[1], KIND_NAME);
        assert_eq!(usize::from(bytes[2]), "example.duckdns.org".len());
        assert_eq!(bytes.len(), FIXED_LEN + 1 + 19);
        assert_eq!(c.encode().len(), 130);
        assert_eq!(code("203.0.113.5:8443").to_bytes()[1], KIND_V4);
        // CRC-32 check value.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn paste_junk_around_and_inside_is_tolerated() {
        let c = code("example.duckdns.org:8443");
        let text = c.encode();
        let (a, b) = text.split_at(50);
        let (b, d) = b.split_at(40);
        for pasted in [
            format!("  {text}\r\n"),
            format!("{a}\n{b}\r\n{d}"),
            format!("{a} {b}\t{d}"),
            format!("\"{text}\""),
            format!("`{text}`"),
            format!("<{text}>"),
            format!("\u{FEFF}{a}\u{200B}{b}\u{00A0}{d}"),
            text.replacen("nexus1", "NEXUS1", 1),
            text.replacen("nexus1", "Nexus1", 1),
        ] {
            assert_eq!(InviteCode::parse(&pasted), Ok(c.clone()), "{pasted:?}");
        }
    }

    #[test]
    fn every_single_character_change_is_caught() {
        let text = code("example.duckdns.org:8443").encode();
        let alphabet: Vec<char> =
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_:.+/=!"
                .chars()
                .collect();
        let chars: Vec<char> = text.chars().collect();
        let mut tried = 0;
        for i in 0..chars.len() {
            for &c in &alphabet {
                // Changing the case of the prefix is not a change.
                if c == chars[i] || (i < 6 && c.eq_ignore_ascii_case(&chars[i])) {
                    continue;
                }
                let mut changed = chars.clone();
                changed[i] = c;
                let changed: String = changed.into_iter().collect();
                assert!(InviteCode::parse(&changed).is_err(), "{i}: {changed}");
                tried += 1;
            }
            // A character left out or doubled.
            let mut fewer = chars.clone();
            fewer.remove(i);
            assert!(InviteCode::parse(&fewer.iter().collect::<String>()).is_err());
            let mut more = chars.clone();
            more.insert(i, chars[i]);
            assert!(InviteCode::parse(&more.iter().collect::<String>()).is_err());
            // Two neighbours swapped.
            if i + 1 < chars.len() && chars[i] != chars[i + 1] {
                let mut swapped = chars.clone();
                swapped.swap(i, i + 1);
                assert!(InviteCode::parse(&swapped.iter().collect::<String>()).is_err());
            }
        }
        assert!(tried > 8000);
    }

    #[test]
    fn changes_in_the_base64_part_are_reported_as_damage() {
        let text = code("example.duckdns.org:8443").encode();
        let mut chars: Vec<char> = text.chars().collect();
        let i = 60;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        let changed: String = chars.into_iter().collect();
        assert_eq!(InviteCode::parse(&changed), Err(InviteCodeError::Damaged));
    }

    #[test]
    fn wrong_prefix_or_version() {
        let text = code("example.duckdns.org:8443").encode();
        let body = &text[PREFIX.len()..];
        assert_eq!(
            InviteCode::parse(&format!("nexus2:{body}")),
            Err(InviteCodeError::UnsupportedVersion(2))
        );
        assert_eq!(
            InviteCode::parse(&format!("nexus10:{body}")),
            Err(InviteCodeError::UnsupportedVersion(10))
        );
        for bad in [
            format!("nexus:{body}"),
            format!("nexusx:{body}"),
            format!("nexos1:{body}"),
            format!("nex:{body}"),
            body.to_string(),
            "https://example.duckdns.org:8443".to_string(),
        ] {
            assert_eq!(
                InviteCode::parse(&bad),
                Err(InviteCodeError::NotACode),
                "{bad}"
            );
        }
        // A binary form of another version, with a right checksum.
        let mut bytes = code("example.duckdns.org:8443").to_bytes();
        bytes[0] = 2;
        let n = bytes.len() - CRC_LEN;
        let crc = crc32(&bytes[..n]);
        bytes[n..].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            InviteCode::parse(&format!("nexus1:{}", URL_SAFE_NO_PAD.encode(&bytes))),
            Err(InviteCodeError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn too_short_and_too_long() {
        let text = code("example.duckdns.org:8443").encode();
        assert_eq!(InviteCode::parse(""), Err(InviteCodeError::Empty));
        assert_eq!(InviteCode::parse(" \r\n "), Err(InviteCodeError::Empty));
        assert_eq!(InviteCode::parse("nexus1:"), Err(InviteCodeError::TooShort));
        // Cut off anywhere after the header: reported as cut off.
        for cut in PREFIX.len() + 1..text.len() {
            assert_eq!(
                InviteCode::parse(&text[..cut]),
                Err(InviteCodeError::TooShort),
                "cut at {cut}"
            );
        }
        // Extra characters at the end.
        for extra in ["A", "AA", "AAA", "AAAA", "AAAAAAAA"] {
            assert_eq!(
                InviteCode::parse(&format!("{text}{extra}")),
                Err(InviteCodeError::TooLong),
                "{extra}"
            );
        }
        // Two codes pasted together.
        assert_eq!(
            InviteCode::parse(&format!("{text}{}", &text[PREFIX.len()..])),
            Err(InviteCodeError::TooLong)
        );
        // Far too long for any code.
        assert_eq!(
            InviteCode::parse(&format!("nexus1:{}", "A".repeat(1000))),
            Err(InviteCodeError::TooLong)
        );
    }

    #[test]
    fn unicode_junk_is_refused_without_panicking() {
        let text = code("example.duckdns.org:8443").encode();
        let (a, b) = text.split_at(40);
        for junk in [
            format!("{a}é{b}"),
            format!("{a}😀{b}"),
            format!("{a}\u{0301}{b}"),
            format!("{a}ｘ{b}"),
            format!("{a}+{b}"),
            format!("{a}={b}"),
            format!("{text}="),
        ] {
            assert_eq!(
                InviteCode::parse(&junk),
                Err(InviteCodeError::BadCharacter),
                "{junk}"
            );
        }
        for junk in [
            "nexus1：AAAA".to_string(),
            "ñexus1:AAAA".to_string(),
            "😀".to_string(),
            "nex😀us1:AAAA".to_string(),
            "\u{0000}".to_string(),
        ] {
            assert!(InviteCode::parse(&junk).is_err(), "{junk:?}");
        }
    }

    #[test]
    fn building_a_code_checks_its_parts() {
        let t = token();
        assert_eq!(
            InviteCode::new("example.duckdns.org", FP, &t),
            Err(InviteCodeError::BadAddress)
        );
        for bad in [
            "example.duckdns.org:0",
            "2001:db8::1:8443",
            "-bad-.org:8443",
            "a..b:8443",
            "under_score.org:8443",
            "[example.org]:8443",
            "https://example.org:8443",
            ":8443",
        ] {
            assert_eq!(
                InviteCode::new(bad, FP, &t),
                Err(InviteCodeError::BadAddress),
                "{bad}"
            );
        }
        assert_eq!(
            InviteCode::new("example.duckdns.org:8443", "AB:CD", &t),
            Err(InviteCodeError::BadFingerprint)
        );
        assert_eq!(
            InviteCode::new("example.duckdns.org:8443", FP, "short"),
            Err(InviteCodeError::BadToken)
        );
        // Fingerprints as people type them.
        let lower = FP.replace(':', "").to_lowercase();
        assert_eq!(
            InviteCode::new("example.duckdns.org:8443", &lower, &t)
                .unwrap()
                .fingerprint_text(),
            FP
        );
    }

    #[test]
    fn debug_hides_the_token() {
        let c = code("example.duckdns.org:8443");
        let shown = format!("{c:?}");
        assert!(shown.contains("example.duckdns.org:8443"));
        assert!(!shown.contains(&token()));
        assert!(!shown.contains(&c.encode()[PREFIX.len()..]));
    }
}
