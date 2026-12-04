//! WireGuard keys (Curve25519) as the 44-character base64 text that
//! WireGuard tools and our config files use.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use boringtun::x25519::{PublicKey, StaticSecret};

/// Length of a WireGuard key in bytes.
pub const KEY_LEN: usize = 32;

/// Why a key text could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// Not valid base64 (for example a placeholder that was not replaced).
    NotBase64,
    /// Valid base64, but not 32 bytes long.
    WrongLength(usize),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::NotBase64 => write!(
                f,
                "not a base64 key (replace the placeholder with a key from the keygen example)"
            ),
            KeyError::WrongLength(n) => {
                write!(f, "decodes to {n} bytes, a WireGuard key has {KEY_LEN}")
            }
        }
    }
}

impl std::error::Error for KeyError {}

/// A device's private key. `Debug` never prints the key itself.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivateKey([u8; KEY_LEN]);

impl PrivateKey {
    /// A fresh random private key from the operating system's RNG.
    pub fn generate() -> Self {
        Self(StaticSecret::random_from_rng(rand_core::OsRng).to_bytes())
    }

    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// The matching public key.
    pub fn public_key(&self) -> [u8; KEY_LEN] {
        PublicKey::from(&self.to_secret()).to_bytes()
    }

    /// The key as boringtun wants it.
    pub fn to_secret(&self) -> StaticSecret {
        StaticSecret::from(self.0)
    }

    /// Base64 text, for writing into a config file.
    pub fn to_base64(&self) -> String {
        encode_key(&self.0)
    }
}

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKey(<redacted>)")
    }
}

/// Reads a 32-byte key from base64 text (surrounding spaces are ignored).
pub fn decode_key(text: &str) -> Result<[u8; KEY_LEN], KeyError> {
    let bytes = STANDARD
        .decode(text.trim())
        .map_err(|_| KeyError::NotBase64)?;
    <[u8; KEY_LEN]>::try_from(bytes.as_slice()).map_err(|_| KeyError::WrongLength(bytes.len()))
}

/// Writes a 32-byte key as base64 text.
pub fn encode_key(key: &[u8; KEY_LEN]) -> String {
    STANDARD.encode(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_base64() {
        let key = [7u8; KEY_LEN];
        let text = encode_key(&key);
        assert_eq!(text.len(), 44);
        assert_eq!(decode_key(&text), Ok(key));
        assert_eq!(decode_key(&format!("  {text}\n")), Ok(key));
    }

    #[test]
    fn rejects_placeholders_and_wrong_lengths() {
        assert_eq!(
            decode_key("REPLACE_WITH_PRIVATE_KEY"),
            Err(KeyError::NotBase64)
        );
        assert_eq!(decode_key("AAAA"), Err(KeyError::WrongLength(3)));
    }

    #[test]
    fn public_key_matches_x25519() {
        // RFC 7748 section 6.1 test vector (Alice).
        let private = [
            0x77, 0x07, 0x6d, 0x0a, 0x73, 0x18, 0xa5, 0x7d, 0x3c, 0x16, 0xc1, 0x72, 0x51, 0xb2,
            0x66, 0x45, 0xdf, 0x4c, 0x2f, 0x87, 0xeb, 0xc0, 0x99, 0x2a, 0xb1, 0x77, 0xfb, 0xa5,
            0x1d, 0xb9, 0x2c, 0x2a,
        ];
        let public = [
            0x85, 0x20, 0xf0, 0x09, 0x89, 0x30, 0xa7, 0x54, 0x74, 0x8b, 0x7d, 0xdc, 0xb4, 0x3e,
            0xf7, 0x5a, 0x0d, 0xbf, 0x3a, 0x0d, 0x26, 0x38, 0x1a, 0xf4, 0xeb, 0xa4, 0xa9, 0x8e,
            0xaa, 0x9b, 0x4e, 0x6a,
        ];
        assert_eq!(PrivateKey::from_bytes(private).public_key(), public);
    }

    #[test]
    fn generated_keys_differ_and_debug_hides_them() {
        let a = PrivateKey::generate();
        let b = PrivateKey::generate();
        assert_ne!(a, b);
        assert_eq!(format!("{a:?}"), "PrivateKey(<redacted>)");
        assert_eq!(decode_key(&a.to_base64()), Ok(*a.as_bytes()));
    }
}
