//! Static tunnel test config (TOML), used until the coordinator hands out
//! peers (P1-04). Local to `nexus-net` for now; it will be unified with the
//! `nexus-core` config in wave 2.
//!
//! ```toml
//! private_key = "<base64, from the keygen example>"
//! address = "100.64.0.1"
//! listen_port = 41641            # optional, default 41641
//!
//! [[peer]]
//! public_key = "<base64 public key of the other device>"
//! address = "100.64.0.2"
//! endpoint = "192.168.1.20:41641"
//! persistent_keepalive = 25      # optional, seconds, 0 = off
//! ```

use std::collections::HashSet;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;

use nexus_core::identity::{KeyError, PrivateKey, PublicKey};

/// Default WireGuard UDP port on every device (docs/ONBOARDING.md, section 3).
pub const DEFAULT_LISTEN_PORT: u16 = nexus_core::config::DEFAULT_WIREGUARD_PORT;

/// A validated test config.
#[derive(Debug, Clone)]
pub struct TestConfig {
    pub private_key: PrivateKey,
    /// This device's virtual IP in `100.64.0.0/16`.
    pub address: Ipv4Addr,
    pub listen_port: u16,
    pub peers: Vec<PeerConfig>,
}

/// Compares the private key by its bytes (`PrivateKey` has no `==`, so it
/// is not compared by accident elsewhere).
impl PartialEq for TestConfig {
    fn eq(&self, other: &Self) -> bool {
        self.private_key.to_bytes() == other.private_key.to_bytes()
            && self.address == other.address
            && self.listen_port == other.listen_port
            && self.peers == other.peers
    }
}

impl Eq for TestConfig {}

/// One peer of a [`TestConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerConfig {
    pub public_key: PublicKey,
    /// The peer's virtual IP; the only source address accepted from it.
    pub address: Ipv4Addr,
    /// Where the peer's UDP socket is reachable (LAN ip:port for now).
    pub endpoint: SocketAddr,
    /// Seconds between keepalives, `None` when off.
    pub persistent_keepalive: Option<u16>,
}

/// Why a test config was rejected. Peers are numbered from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Toml(String),
    Key { field: String, error: KeyError },
    Address { field: String, value: String },
    AddressOutsideRange { field: String, address: Ipv4Addr },
    Endpoint { peer: usize, value: String },
    ListenPortZero,
    NoPeers,
    PeerUsesOwnAddress { peer: usize },
    PeerUsesOwnKey { peer: usize },
    DuplicateAddress { peer: usize, address: Ipv4Addr },
    DuplicateKey { peer: usize },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Toml(e) => write!(f, "not a valid test config: {e}"),
            ConfigError::Key { field, error } => write!(
                f,
                "{field}: {error} (replace the placeholder with a key from the keygen example)"
            ),
            ConfigError::Address { field, value } => {
                write!(f, "{field}: \"{value}\" is not an IPv4 address")
            }
            ConfigError::AddressOutsideRange { field, address } => write!(
                f,
                "{field}: {address} is not a device address in 100.64.0.0/16 \
                 (use 100.64.x.1 to 100.64.x.254)"
            ),
            ConfigError::Endpoint { peer, value } => write!(
                f,
                "peer {peer} endpoint: \"{value}\" is not an ip:port with a non-zero port \
                 (for example 192.168.1.20:41641)"
            ),
            ConfigError::ListenPortZero => write!(f, "listen_port must not be 0"),
            ConfigError::NoPeers => write!(f, "add at least one [[peer]]"),
            ConfigError::PeerUsesOwnAddress { peer } => {
                write!(f, "peer {peer} has this device's own address")
            }
            ConfigError::PeerUsesOwnKey { peer } => write!(
                f,
                "peer {peer} public_key is this device's own public key \
                 (use the other device's public key)"
            ),
            ConfigError::DuplicateAddress { peer, address } => {
                write!(f, "peer {peer} repeats address {address}")
            }
            ConfigError::DuplicateKey { peer } => {
                write!(f, "peer {peer} repeats the public key of an earlier peer")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    private_key: String,
    address: String,
    listen_port: Option<u16>,
    #[serde(default)]
    peer: Vec<RawPeer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPeer {
    public_key: String,
    address: String,
    endpoint: String,
    persistent_keepalive: Option<u16>,
}

impl TestConfig {
    /// Parses and validates the TOML text of a test config.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        let raw: RawConfig =
            toml::from_str(text).map_err(|e| ConfigError::Toml(e.message().to_string()))?;

        let private_key =
            PrivateKey::from_base64(&raw.private_key).map_err(|error| ConfigError::Key {
                field: "private_key".to_string(),
                error,
            })?;
        let own_public = private_key.public_key();
        let address = parse_device_ip("address", &raw.address)?;
        let listen_port = raw.listen_port.unwrap_or(DEFAULT_LISTEN_PORT);
        if listen_port == 0 {
            return Err(ConfigError::ListenPortZero);
        }
        if raw.peer.is_empty() {
            return Err(ConfigError::NoPeers);
        }

        let mut seen_addresses = HashSet::new();
        let mut seen_keys = HashSet::new();
        let mut peers = Vec::with_capacity(raw.peer.len());
        for (i, p) in raw.peer.iter().enumerate() {
            let n = i + 1;
            let public_key = parse_key(&format!("peer {n} public_key"), &p.public_key)?;
            let peer_address = parse_device_ip(&format!("peer {n} address"), &p.address)?;
            let endpoint = parse_endpoint(n, &p.endpoint)?;
            if public_key == own_public {
                return Err(ConfigError::PeerUsesOwnKey { peer: n });
            }
            if peer_address == address {
                return Err(ConfigError::PeerUsesOwnAddress { peer: n });
            }
            if !seen_addresses.insert(peer_address) {
                return Err(ConfigError::DuplicateAddress {
                    peer: n,
                    address: peer_address,
                });
            }
            if !seen_keys.insert(public_key) {
                return Err(ConfigError::DuplicateKey { peer: n });
            }
            peers.push(PeerConfig {
                public_key,
                address: peer_address,
                endpoint,
                persistent_keepalive: p.persistent_keepalive.filter(|s| *s > 0),
            });
        }

        Ok(TestConfig {
            private_key,
            address,
            listen_port,
            peers,
        })
    }
}

fn parse_key(field: &str, text: &str) -> Result<PublicKey, ConfigError> {
    PublicKey::from_base64(text).map_err(|error| ConfigError::Key {
        field: field.to_string(),
        error,
    })
}

fn parse_device_ip(field: &str, text: &str) -> Result<Ipv4Addr, ConfigError> {
    let address: Ipv4Addr = text.trim().parse().map_err(|_| ConfigError::Address {
        field: field.to_string(),
        value: text.to_string(),
    })?;
    if !nexus_core::vip::is_device_ip(address) {
        return Err(ConfigError::AddressOutsideRange {
            field: field.to_string(),
            address,
        });
    }
    Ok(address)
}

fn parse_endpoint(peer: usize, text: &str) -> Result<SocketAddr, ConfigError> {
    let bad = || ConfigError::Endpoint {
        peer,
        value: text.to_string(),
    };
    let endpoint: SocketAddr = text.trim().parse().map_err(|_| bad())?;
    if endpoint.port() == 0 || endpoint.ip().is_unspecified() {
        return Err(bad());
    }
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::identity::KEY_LEN;

    struct Keys {
        own: PrivateKey,
        peer: PrivateKey,
    }

    fn keys() -> Keys {
        Keys {
            own: PrivateKey::from_bytes([1; KEY_LEN]),
            peer: PrivateKey::from_bytes([2; KEY_LEN]),
        }
    }

    fn config_text(k: &Keys, extra_peer: &str) -> String {
        format!(
            r#"
private_key = "{}"
address = "100.64.0.1"

[[peer]]
public_key = "{}"
address = "100.64.0.2"
endpoint = "192.168.1.20:41641"
persistent_keepalive = 25
{extra_peer}
"#,
            k.own.to_base64(),
            k.peer.public_key().to_base64()
        )
    }

    #[test]
    fn parses_a_valid_config_with_defaults() {
        let k = keys();
        let cfg = TestConfig::from_toml_str(&config_text(&k, "")).unwrap();
        assert_eq!(cfg.private_key.to_bytes(), k.own.to_bytes());
        assert_eq!(cfg.address, Ipv4Addr::new(100, 64, 0, 1));
        assert_eq!(cfg.listen_port, DEFAULT_LISTEN_PORT);
        assert_eq!(
            cfg.peers,
            vec![PeerConfig {
                public_key: k.peer.public_key(),
                address: Ipv4Addr::new(100, 64, 0, 2),
                endpoint: "192.168.1.20:41641".parse().unwrap(),
                persistent_keepalive: Some(25),
            }]
        );
    }

    #[test]
    fn keepalive_zero_or_missing_means_off() {
        let k = keys();
        let text = config_text(&k, "").replace("persistent_keepalive = 25", "");
        let cfg = TestConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.peers[0].persistent_keepalive, None);
        let text = config_text(&k, "").replace("= 25", "= 0");
        let cfg = TestConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.peers[0].persistent_keepalive, None);
    }

    #[test]
    fn rejects_placeholder_keys() {
        let k = keys();
        let text = config_text(&k, "").replace(&k.own.to_base64(), "REPLACE_ME");
        let err = TestConfig::from_toml_str(&text).unwrap_err();
        assert_eq!(
            err,
            ConfigError::Key {
                field: "private_key".into(),
                error: KeyError::NotBase64
            }
        );
        assert!(err.to_string().contains("keygen"));
    }

    #[test]
    fn rejects_addresses_outside_the_nexus_range() {
        let k = keys();
        let text = config_text(&k, "").replace("\"100.64.0.1\"", "\"192.168.1.5\"");
        assert!(matches!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::AddressOutsideRange { .. })
        ));
        let text = config_text(&k, "").replace("\"100.64.0.2\"", "\"100.64.0.x\"");
        assert!(matches!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::Address { .. })
        ));
    }

    #[test]
    fn rejects_bad_endpoints_and_ports() {
        let k = keys();
        for bad in [
            "192.168.1.20",
            "192.168.1.20:0",
            "0.0.0.0:41641",
            "pc:41641",
        ] {
            let text = config_text(&k, "").replace("192.168.1.20:41641", bad);
            assert_eq!(
                TestConfig::from_toml_str(&text),
                Err(ConfigError::Endpoint {
                    peer: 1,
                    value: bad.into()
                }),
                "{bad}"
            );
        }
        let text = format!("listen_port = 0\n{}", config_text(&k, ""));
        assert_eq!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::ListenPortZero)
        );
    }

    #[test]
    fn rejects_configs_without_peers_or_with_unknown_fields() {
        let k = keys();
        let text = format!(
            "private_key = \"{}\"\naddress = \"100.64.0.1\"\n",
            k.own.to_base64()
        );
        assert_eq!(TestConfig::from_toml_str(&text), Err(ConfigError::NoPeers));
        let text = format!("mtu = 1420\n{}", config_text(&k, ""));
        assert!(matches!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::Toml(_))
        ));
    }

    #[test]
    fn rejects_self_and_duplicate_peers() {
        let k = keys();
        let own_pub = k.own.public_key().to_base64();
        let peer_pub = k.peer.public_key().to_base64();

        let text = config_text(&k, "").replace(&peer_pub, &own_pub);
        assert_eq!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::PeerUsesOwnKey { peer: 1 })
        );

        let text = config_text(&k, "").replace("\"100.64.0.2\"", "\"100.64.0.1\"");
        assert_eq!(
            TestConfig::from_toml_str(&text),
            Err(ConfigError::PeerUsesOwnAddress { peer: 1 })
        );

        let third = PrivateKey::from_bytes([3; KEY_LEN])
            .public_key()
            .to_base64();
        let dup_address = format!(
            "[[peer]]\npublic_key = \"{third}\"\naddress = \"100.64.0.2\"\nendpoint = \"192.168.1.30:41641\"\n"
        );
        assert_eq!(
            TestConfig::from_toml_str(&config_text(&k, &dup_address)),
            Err(ConfigError::DuplicateAddress {
                peer: 2,
                address: Ipv4Addr::new(100, 64, 0, 2)
            })
        );

        let dup_key = format!(
            "[[peer]]\npublic_key = \"{peer_pub}\"\naddress = \"100.64.0.3\"\nendpoint = \"192.168.1.30:41641\"\n"
        );
        assert_eq!(
            TestConfig::from_toml_str(&config_text(&k, &dup_key)),
            Err(ConfigError::DuplicateKey { peer: 2 })
        );
    }

    /// The example configs in the repo only need real keys to be valid.
    #[test]
    fn example_configs_are_valid_once_keys_are_filled_in() {
        let pc = PrivateKey::from_bytes([11; KEY_LEN]);
        let laptop = PrivateKey::from_bytes([12; KEY_LEN]);
        let fill = |text: &str, own: &PrivateKey, other: &PrivateKey| {
            text.replace("PASTE_THIS_DEVICE_PRIVATE_KEY_HERE", &own.to_base64())
                .replace(
                    "PASTE_OTHER_DEVICE_PUBLIC_KEY_HERE",
                    &other.public_key().to_base64(),
                )
        };

        let pc_text = include_str!("../examples/configs/pc.toml");
        let laptop_text = include_str!("../examples/configs/laptop.toml");
        assert!(matches!(
            TestConfig::from_toml_str(pc_text),
            Err(ConfigError::Key { .. })
        ));

        let pc_cfg = TestConfig::from_toml_str(&fill(pc_text, &pc, &laptop)).unwrap();
        let laptop_cfg = TestConfig::from_toml_str(&fill(laptop_text, &laptop, &pc)).unwrap();
        assert_eq!(pc_cfg.address, laptop_cfg.peers[0].address);
        assert_eq!(laptop_cfg.address, pc_cfg.peers[0].address);
        assert_eq!(pc_cfg.peers[0].public_key, laptop.public_key());
        assert_eq!(laptop_cfg.peers[0].public_key, pc.public_key());
    }
}
