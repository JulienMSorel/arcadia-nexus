//! Server address as a user types it ("100.64.0.1", "host:25566",
//! "[::1]:25565"). Pure. SRV records are not looked up.

use std::fmt;
use std::str::FromStr;

use crate::codec::MAX_HOST_LEN;

/// Default Minecraft Java Edition port.
pub const DEFAULT_PORT: u16 = 25565;

/// Host (name or IP, IPv6 without brackets) and port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
}

/// Why an address text was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    EmptyHost,
    /// Longer than the 255 bytes the handshake allows.
    HostTooLong,
    /// The host contains whitespace or control characters.
    InvalidHost,
    /// The text after the last `:` is not a port number 1..=65535.
    InvalidPort(String),
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyHost => write!(f, "empty host"),
            Self::HostTooLong => write!(f, "host longer than {MAX_HOST_LEN} bytes"),
            Self::InvalidHost => write!(f, "host contains spaces or control characters"),
            Self::InvalidPort(p) => write!(f, "invalid port {p:?}"),
        }
    }
}

impl std::error::Error for AddressError {}

impl ServerAddress {
    /// An address from parts (no checks beyond what the handshake needs).
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, AddressError> {
        let host = host.into();
        check_host(&host)?;
        Ok(Self { host, port })
    }

    /// Parses `host`, `host:port`, `[ipv6]`, `[ipv6]:port` or a bare IPv6
    /// address; the port defaults to [`DEFAULT_PORT`].
    pub fn parse(text: &str) -> Result<Self, AddressError> {
        let text = text.trim();
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            match rest.split_once(']') {
                Some((host, "")) => (host, None),
                Some((host, tail)) => match tail.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    None => return Err(AddressError::InvalidHost),
                },
                None => return Err(AddressError::InvalidHost),
            }
        } else if text.matches(':').count() > 1 {
            // Bare IPv6 address: no port.
            (text, None)
        } else if let Some((host, port)) = text.split_once(':') {
            (host, Some(port))
        } else {
            (text, None)
        };
        let port = match port {
            None => DEFAULT_PORT,
            Some(p) => match p.parse::<u16>() {
                Ok(n) if n != 0 => n,
                _ => return Err(AddressError::InvalidPort(p.to_string())),
            },
        };
        Self::new(host, port)
    }
}

fn check_host(host: &str) -> Result<(), AddressError> {
    if host.is_empty() {
        return Err(AddressError::EmptyHost);
    }
    if host.len() > MAX_HOST_LEN {
        return Err(AddressError::HostTooLong);
    }
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AddressError::InvalidHost);
    }
    Ok(())
}

impl FromStr for ServerAddress {
    type Err = AddressError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for ServerAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(host: &str, port: u16) -> ServerAddress {
        ServerAddress {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn parses_common_forms() {
        let ok = |t: &str| ServerAddress::parse(t).unwrap();
        assert_eq!(ok("100.64.0.1"), addr("100.64.0.1", 25565));
        assert_eq!(ok(" 100.64.0.1:25566 "), addr("100.64.0.1", 25566));
        assert_eq!(
            ok("example.duckdns.org"),
            addr("example.duckdns.org", 25565)
        );
        assert_eq!(ok("localhost:1"), addr("localhost", 1));
        assert_eq!(ok("[::1]:25565"), addr("::1", 25565));
        assert_eq!(ok("[fd00::1]"), addr("fd00::1", 25565));
        assert_eq!(ok("fd00::1"), addr("fd00::1", 25565));
    }

    #[test]
    fn refuses_bad_input() {
        let err = |t: &str| ServerAddress::parse(t).unwrap_err();
        assert_eq!(err(""), AddressError::EmptyHost);
        assert_eq!(err(":25565"), AddressError::EmptyHost);
        assert_eq!(err("[]:25565"), AddressError::EmptyHost);
        assert_eq!(err("host:"), AddressError::InvalidPort(String::new()));
        assert_eq!(err("host:0"), AddressError::InvalidPort("0".into()));
        assert_eq!(err("host:65536"), AddressError::InvalidPort("65536".into()));
        assert_eq!(err("host:abc"), AddressError::InvalidPort("abc".into()));
        assert_eq!(err("[::1"), AddressError::InvalidHost);
        assert_eq!(err("[::1]x"), AddressError::InvalidHost);
        assert_eq!(err("my host"), AddressError::InvalidHost);
        assert_eq!(err(&"a".repeat(256)), AddressError::HostTooLong);
        assert!(ServerAddress::parse(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn displays_round_trip() {
        for t in ["100.64.0.1:25565", "[::1]:25566", "example.duckdns.org:1"] {
            let a = ServerAddress::parse(t).unwrap();
            assert_eq!(a.to_string(), t);
            assert_eq!(t.parse::<ServerAddress>().unwrap(), a);
        }
    }
}
