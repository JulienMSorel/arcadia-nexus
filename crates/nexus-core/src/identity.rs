//! Device identity: a WireGuard-compatible X25519 key pair.
//!
//! Keys are written the way WireGuard writes them (`wg genkey`,
//! `wg pubkey`): 32 bytes in standard base64 with padding, 44 characters.
//! The private key never leaves the device and is never printed by `Debug`.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use x25519_dalek::StaticSecret;

/// Length of every key in bytes.
pub const KEY_LEN: usize = 32;

/// Why a base64 key could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// The text is not valid standard base64.
    NotBase64,
    /// The text decodes, but not to exactly 32 bytes.
    WrongLength(usize),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::NotBase64 => write!(f, "key is not valid base64"),
            KeyError::WrongLength(n) => write!(f, "key has {n} bytes, expected {KEY_LEN}"),
        }
    }
}

impl std::error::Error for KeyError {}

fn decode_key(text: &str) -> Result<[u8; KEY_LEN], KeyError> {
    let bytes = STANDARD
        .decode(text.trim())
        .map_err(|_| KeyError::NotBase64)?;
    <[u8; KEY_LEN]>::try_from(bytes.as_slice()).map_err(|_| KeyError::WrongLength(bytes.len()))
}

/// A device's public key. Safe to share, store and print.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PublicKey([u8; KEY_LEN]);

impl PublicKey {
    /// Wraps raw key bytes.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw key bytes, as WireGuard uses them.
    pub fn to_bytes(&self) -> [u8; KEY_LEN] {
        self.0
    }

    /// Reads a key in WireGuard's base64 format.
    pub fn from_base64(text: &str) -> Result<Self, KeyError> {
        decode_key(text).map(Self)
    }

    /// Writes the key in WireGuard's base64 format.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64())
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.to_base64())
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::from_base64(&text).map_err(serde::de::Error::custom)
    }
}

/// A device's private key. Not `Serialize` and redacted in `Debug` so it
/// cannot end up in a log, a config dump or the coordinator by accident;
/// write it with [`PrivateKey::to_base64`] only where it is meant to go.
/// The bytes are wiped from memory when it is dropped.
#[derive(Clone)]
pub struct PrivateKey(StaticSecret);

impl PrivateKey {
    /// A new random key from the operating system's generator, clamped the
    /// way `wg genkey` clamps it.
    pub fn generate() -> Self {
        let mut bytes = StaticSecret::random().to_bytes();
        clamp(&mut bytes);
        Self(StaticSecret::from(bytes))
    }

    /// Wraps raw key bytes (kept as given; X25519 clamps them when used).
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(StaticSecret::from(bytes))
    }

    /// Reads a key in WireGuard's base64 format.
    pub fn from_base64(text: &str) -> Result<Self, KeyError> {
        decode_key(text).map(Self::from_bytes)
    }

    /// Writes the key in WireGuard's base64 format.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0.as_bytes())
    }

    /// The raw key bytes, for the WireGuard implementation.
    pub fn to_bytes(&self) -> [u8; KEY_LEN] {
        self.0.to_bytes()
    }

    /// The matching public key (what `wg pubkey` prints).
    pub fn public_key(&self) -> PublicKey {
        PublicKey(x25519_dalek::PublicKey::from(&self.0).to_bytes())
    }
}

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKey(<redacted>)")
    }
}

/// Curve25519 clamping, as in `wg genkey`.
fn clamp(bytes: &mut [u8; KEY_LEN]) {
    bytes[0] &= 248;
    bytes[31] &= 127;
    bytes[31] |= 64;
}

/// A device's key pair. Created on the device; only the public half is
/// ever sent anywhere.
#[derive(Clone)]
pub struct KeyPair {
    private: PrivateKey,
    public: PublicKey,
}

impl KeyPair {
    /// A new random key pair.
    pub fn generate() -> Self {
        Self::from_private(PrivateKey::generate())
    }

    /// The key pair for an existing private key.
    pub fn from_private(private: PrivateKey) -> Self {
        let public = private.public_key();
        Self { private, public }
    }

    /// The private half.
    pub fn private_key(&self) -> &PrivateKey {
        &self.private
    }

    /// The public half.
    pub fn public_key(&self) -> PublicKey {
        self.public
    }
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("public", &self.public)
            .field("private", &self.private)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 7748 section 6.1 test vector (Alice).
    const RFC_PRIVATE: &str = "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo=";
    const RFC_PUBLIC: &str = "hSDwCYkwp1R0i33ctD73Wg2/Og0mOBr066SpjqqbTmo=";

    #[test]
    fn private_key_round_trips_through_base64() {
        let key = PrivateKey::generate();
        let text = key.to_base64();
        assert_eq!(text.len(), 44);
        let back = PrivateKey::from_base64(&text).unwrap();
        assert_eq!(back.to_base64(), text);
        assert_eq!(back.public_key(), key.public_key());
    }

    #[test]
    fn public_key_round_trips_through_base64() {
        let public = KeyPair::generate().public_key();
        let text = public.to_base64();
        assert_eq!(text.len(), 44);
        assert_eq!(PublicKey::from_base64(&text).unwrap(), public);
        assert_eq!(public.to_string(), text);
    }

    #[test]
    fn public_key_matches_the_rfc_7748_vector() {
        let private = PrivateKey::from_base64(RFC_PRIVATE).unwrap();
        assert_eq!(private.to_base64(), RFC_PRIVATE);
        assert_eq!(private.public_key().to_base64(), RFC_PUBLIC);
    }

    #[test]
    fn generated_keys_are_clamped_and_different() {
        let a = PrivateKey::generate().to_bytes();
        let b = PrivateKey::generate().to_bytes();
        assert_ne!(a, b);
        assert_eq!(a[0] & 7, 0);
        assert_eq!(a[31] & 0xC0, 0x40);
    }

    #[test]
    fn rejects_bad_keys() {
        assert_eq!(
            PublicKey::from_base64("not base64!"),
            Err(KeyError::NotBase64)
        );
        assert_eq!(
            PublicKey::from_base64("AAAA"),
            Err(KeyError::WrongLength(3))
        );
        assert!(PrivateKey::from_base64("").is_err());
    }

    #[test]
    fn debug_never_prints_the_private_key() {
        let pair = KeyPair::generate();
        let secret = pair.private_key().to_base64();
        let printed = format!("{pair:?} {:?} {:#?}", pair.private_key(), pair);
        assert!(!printed.contains(&secret));
        assert!(printed.contains("<redacted>"));
        assert!(printed.contains(&pair.public_key().to_base64()));
    }

    #[test]
    fn public_key_serializes_as_base64_text() {
        #[derive(Serialize, Deserialize)]
        struct Wrapper {
            key: PublicKey,
        }
        let key = PublicKey::from_base64(RFC_PUBLIC).unwrap();
        let text = toml::to_string(&Wrapper { key }).unwrap();
        assert_eq!(text.trim(), format!("key = \"{RFC_PUBLIC}\""));
        let back: Wrapper = toml::from_str(&text).unwrap();
        assert_eq!(back.key, key);
    }
}
