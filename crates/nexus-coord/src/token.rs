//! Invite tokens, device secrets and certificate fingerprints.
//!
//! Tokens and secrets are 32 random bytes in URL-safe base64 without
//! padding (43 characters). The database keeps only their SHA-256 hash, so
//! a copy of it cannot be used to register or to act as a device.

use base64::Engine as _;
use sha2::{Digest, Sha256};

/// Length of a token or secret in characters.
pub const TOKEN_CHARS: usize = 43;

/// A new random token (invite) or secret (device bearer).
pub fn generate() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// True when `token` has the shape [`generate`] produces.
pub fn is_well_formed(token: &str) -> bool {
    token.len() == TOKEN_CHARS
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// SHA-256 of `token` in lowercase hex: what the database stores.
pub fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()), "")
}

/// The token from an `Authorization: Bearer <token>` header value.
pub fn parse_bearer(header: &str) -> Option<&str> {
    let (scheme, token) = header.trim().split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && is_well_formed(token)).then_some(token)
}

/// SHA-256 fingerprint of a DER certificate, as clients pin it:
/// uppercase hex pairs joined by `:`.
pub fn fingerprint(cert_der: &[u8]) -> String {
    hex(&Sha256::digest(cert_der), ":").to_uppercase()
}

/// Normalises a fingerprint typed by a person (any case, with or without
/// `:` or spaces) to the [`fingerprint`] format. `None` if it is not 32
/// hex bytes.
pub fn normalize_fingerprint(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .collect();
    if digits.len() != 64 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let pairs: Vec<String> = digits
        .to_uppercase()
        .as_bytes()
        .chunks(2)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    Some(pairs.join(":"))
}

fn hex(bytes: &[u8], sep: &str) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(sep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_well_formed_and_unique() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert!(is_well_formed(&a), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn malformed_tokens_are_rejected() {
        assert!(!is_well_formed(""));
        assert!(!is_well_formed(&"a".repeat(42)));
        assert!(!is_well_formed(&format!("{}+", "a".repeat(42))));
        assert!(is_well_formed(&"a".repeat(43)));
    }

    #[test]
    fn hash_is_sha256_hex() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn bearer_header_parsing() {
        let t = "a".repeat(43);
        assert_eq!(parse_bearer(&format!("Bearer {t}")), Some(t.as_str()));
        assert_eq!(parse_bearer(&format!("bearer  {t} ")), Some(t.as_str()));
        assert_eq!(parse_bearer(&format!("Basic {t}")), None);
        assert_eq!(parse_bearer("Bearer short"), None);
        assert_eq!(parse_bearer(&t), None);
    }

    #[test]
    fn fingerprint_format() {
        let fp = fingerprint(b"abc");
        assert!(fp.starts_with("BA:78:16:BF:"));
        assert_eq!(fp.len(), 32 * 3 - 1);
        assert_eq!(normalize_fingerprint(&fp.to_lowercase()), Some(fp.clone()));
        assert_eq!(normalize_fingerprint(&fp.replace(':', "")), Some(fp));
        assert_eq!(normalize_fingerprint("AB:CD"), None);
    }
}
