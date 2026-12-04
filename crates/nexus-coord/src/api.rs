//! Wire types of the coordinator API (`/v1/...`, JSON) and the small pure
//! rules behind it: roles, who sees whom, request validation.
//!
//! No I/O here. These types live in `nexus-coord` for now and move to
//! `nexus-core` once its identity/permissions work lands (wave 2).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// API version served under `/v1`.
pub const API_VERSION: u32 = 1;
/// Longest device name accepted, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// Most ports a guest invite may list.
pub const MAX_GUEST_PORTS: usize = 32;

/// What a device is allowed to do in the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// One of the owner's own devices: sees every device.
    Owner,
    /// An invited friend: sees only owner devices, reaches only its ports.
    Guest,
}

impl Role {
    /// Stable lowercase name, used on the wire and in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Guest => "guest",
        }
    }

    /// Inverse of [`Role::as_str`].
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "owner" => Some(Role::Owner),
            "guest" => Some(Role::Guest),
            _ => None,
        }
    }
}

/// A registered device as the API shows it (never includes its secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub device_id: i64,
    pub name: String,
    /// WireGuard public key, standard base64 of 32 bytes (X25519).
    pub public_key: String,
    pub virtual_ip: Ipv4Addr,
    pub role: Role,
    /// For guests: ports on owner devices they may reach. Empty for owners.
    pub ports: Vec<u16>,
    /// Last WireGuard UDP endpoint the device reported, if any.
    pub endpoint: Option<SocketAddr>,
    /// When `endpoint` was reported (Unix seconds).
    pub endpoint_updated: Option<i64>,
}

/// `POST /v1/register`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// One-time invite token created with `ArcadiaNexusCoord.exe invite`.
    pub invite: String,
    pub public_key: String,
    pub name: String,
}

/// Answer to `POST /v1/register`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub device_id: i64,
    pub virtual_ip: Ipv4Addr,
    pub role: Role,
    pub ports: Vec<u16>,
    /// Bearer secret for every other call. Shown once; the server keeps
    /// only its hash.
    pub secret: String,
}

/// Answer to `GET /v1/peers`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeersResponse {
    /// The calling device itself.
    pub me: Peer,
    /// The devices the caller may see (never includes itself).
    pub peers: Vec<Peer>,
}

/// `PUT /v1/endpoint`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointRequest {
    /// `ip:port` where the caller's WireGuard listens (UDP).
    pub endpoint: String,
}

/// Answer to `GET /v1/whoami`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhoAmIResponse {
    pub device_id: i64,
    /// The caller's address as the server sees it (TCP source address).
    pub address: SocketAddr,
}

/// Answer to `GET /v1/info` (no auth; used by port checks).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfoResponse {
    pub service: String,
    pub version: String,
    pub api: u32,
}

/// Body of every error answer: a stable machine code the app translates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}

/// Why a request was refused. Each maps to an HTTP status and a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    BadJson,
    InvalidInvite,
    InvalidPublicKey,
    InvalidName,
    InvalidEndpoint,
    Unauthorized,
    NotFound,
    InviteUnknown,
    InviteUsed,
    PublicKeyTaken,
    AddressSpaceFull,
    Internal,
}

impl ApiError {
    /// HTTP status code.
    pub fn status(self) -> u16 {
        match self {
            ApiError::BadJson
            | ApiError::InvalidInvite
            | ApiError::InvalidPublicKey
            | ApiError::InvalidName
            | ApiError::InvalidEndpoint => 400,
            ApiError::Unauthorized => 401,
            ApiError::NotFound => 404,
            ApiError::InviteUnknown | ApiError::InviteUsed => 403,
            ApiError::PublicKeyTaken => 409,
            ApiError::AddressSpaceFull => 503,
            ApiError::Internal => 500,
        }
    }

    /// Stable code sent in [`ErrorResponse::error`].
    pub fn code(self) -> &'static str {
        match self {
            ApiError::BadJson => "bad_json",
            ApiError::InvalidInvite => "invalid_invite",
            ApiError::InvalidPublicKey => "invalid_public_key",
            ApiError::InvalidName => "invalid_name",
            ApiError::InvalidEndpoint => "invalid_endpoint",
            ApiError::Unauthorized => "unauthorized",
            ApiError::NotFound => "not_found",
            ApiError::InviteUnknown => "invite_unknown",
            ApiError::InviteUsed => "invite_used",
            ApiError::PublicKeyTaken => "public_key_taken",
            ApiError::AddressSpaceFull => "address_space_full",
            ApiError::Internal => "internal",
        }
    }
}

/// True when a device with role `viewer` may see a device with role
/// `target`: owner devices see everyone, guests see only owner devices.
pub fn can_see(viewer: Role, target: Role) -> bool {
    match viewer {
        Role::Owner => true,
        Role::Guest => target == Role::Owner,
    }
}

/// The devices `viewer_id` (with `viewer_role`) may see, without itself.
pub fn visible_peers(viewer_id: i64, viewer_role: Role, all: &[Peer]) -> Vec<Peer> {
    all.iter()
        .filter(|p| p.device_id != viewer_id && can_see(viewer_role, p.role))
        .cloned()
        .collect()
}

/// Checks a WireGuard public key: standard base64 of exactly 32 bytes,
/// canonical encoding, not all zeros. Returns the trimmed key.
pub fn validate_public_key(key: &str) -> Result<String, ApiError> {
    let key = key.trim();
    let engine = base64::engine::general_purpose::STANDARD;
    let bytes = engine.decode(key).map_err(|_| ApiError::InvalidPublicKey)?;
    if bytes.len() != 32 || bytes.iter().all(|b| *b == 0) || engine.encode(&bytes) != key {
        return Err(ApiError::InvalidPublicKey);
    }
    Ok(key.to_string())
}

/// Checks a device name: 1 to [`MAX_NAME_CHARS`] characters after
/// trimming, no control characters. Returns the trimmed name.
pub fn validate_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(ApiError::InvalidName);
    }
    Ok(name.to_string())
}

/// Checks a reported WireGuard endpoint (`ip:port`): port not 0, address
/// not unspecified, multicast or broadcast.
pub fn validate_endpoint(endpoint: &str) -> Result<SocketAddr, ApiError> {
    let addr: SocketAddr = endpoint
        .trim()
        .parse()
        .map_err(|_| ApiError::InvalidEndpoint)?;
    let addr = canonical_addr(addr);
    let bad_ip = match addr.ip() {
        IpAddr::V4(ip) => ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unspecified() || ip.is_multicast(),
    };
    if addr.port() == 0 || bad_ip {
        return Err(ApiError::InvalidEndpoint);
    }
    Ok(addr)
}

/// Turns an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) into plain IPv4,
/// so dual-stack listeners report the address clients expect.
pub fn canonical_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), addr.port()),
            None => addr,
        },
        IpAddr::V4(_) => addr,
    }
}

/// Ports as stored in the database: `"25565,25566"`.
pub fn ports_to_text(ports: &[u16]) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Parses a comma-separated port list (`"25565, 25566"`). Ports must be
/// 1..=65535; duplicates are removed and the list is sorted. An empty
/// string gives an empty list.
pub fn parse_ports(text: &str) -> Option<Vec<u16>> {
    let mut ports = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let port: u16 = part.parse().ok()?;
        if port == 0 {
            return None;
        }
        ports.push(port);
    }
    ports.sort_unstable();
    ports.dedup();
    if ports.len() > MAX_GUEST_PORTS {
        return None;
    }
    Some(ports)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";

    fn peer(id: i64, role: Role) -> Peer {
        Peer {
            device_id: id,
            name: format!("dev{id}"),
            public_key: KEY.into(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            ports: vec![],
            endpoint: None,
            endpoint_updated: None,
        }
    }

    #[test]
    fn owners_see_everyone_guests_see_only_owners() {
        assert!(can_see(Role::Owner, Role::Owner));
        assert!(can_see(Role::Owner, Role::Guest));
        assert!(can_see(Role::Guest, Role::Owner));
        assert!(!can_see(Role::Guest, Role::Guest));
    }

    #[test]
    fn visible_peers_excludes_self_and_hidden_roles() {
        let all = vec![
            peer(1, Role::Owner),
            peer(2, Role::Owner),
            peer(3, Role::Guest),
            peer(4, Role::Guest),
        ];
        let ids = |v: Vec<Peer>| v.iter().map(|p| p.device_id).collect::<Vec<_>>();
        assert_eq!(ids(visible_peers(1, Role::Owner, &all)), vec![2, 3, 4]);
        assert_eq!(ids(visible_peers(3, Role::Guest, &all)), vec![1, 2]);
    }

    #[test]
    fn public_key_must_be_32_canonical_bytes() {
        assert_eq!(validate_public_key(&format!(" {KEY} ")).unwrap(), KEY);
        assert!(validate_public_key("not base64!").is_err());
        assert!(validate_public_key("AQID").is_err());
        let zeros = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        assert!(validate_public_key(&zeros).is_err());
        // Same bytes without padding: not canonical.
        assert!(validate_public_key(KEY.trim_end_matches('=')).is_err());
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(
            validate_name("  Laptop de Greg ").unwrap(),
            "Laptop de Greg"
        );
        assert!(validate_name("   ").is_err());
        assert!(validate_name("bad\nname").is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(validate_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(validate_name(&"ñ".repeat(MAX_NAME_CHARS)).is_ok());
    }

    #[test]
    fn endpoints_need_a_real_address_and_port() {
        assert_eq!(
            validate_endpoint("203.0.113.7:41641").unwrap(),
            "203.0.113.7:41641".parse().unwrap()
        );
        assert!(validate_endpoint("[2001:db8::1]:41641").is_ok());
        assert_eq!(
            validate_endpoint("[::ffff:192.168.1.20]:41641").unwrap(),
            "192.168.1.20:41641".parse().unwrap()
        );
        assert!(validate_endpoint("203.0.113.7:0").is_err());
        assert!(validate_endpoint("0.0.0.0:41641").is_err());
        assert!(validate_endpoint("255.255.255.255:41641").is_err());
        assert!(validate_endpoint("224.0.0.1:41641").is_err());
        assert!(validate_endpoint("[::]:41641").is_err());
        assert!(validate_endpoint("example.duckdns.org:41641").is_err());
    }

    #[test]
    fn ports_parse_sort_and_dedup() {
        assert_eq!(parse_ports("25565").unwrap(), vec![25565]);
        assert_eq!(
            parse_ports("25566, 25565,25565").unwrap(),
            vec![25565, 25566]
        );
        assert_eq!(parse_ports("").unwrap(), Vec::<u16>::new());
        assert!(parse_ports("0").is_none());
        assert!(parse_ports("70000").is_none());
        assert!(parse_ports("abc").is_none());
        let many = (1..=40)
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_ports(&many).is_none());
        assert_eq!(ports_to_text(&[25565, 25566]), "25565,25566");
        assert_eq!(parse_ports(&ports_to_text(&[1, 2])).unwrap(), vec![1, 2]);
    }

    #[test]
    fn roles_round_trip() {
        for r in [Role::Owner, Role::Guest] {
            assert_eq!(Role::parse(r.as_str()), Some(r));
        }
        assert_eq!(Role::parse("admin"), None);
        assert_eq!(serde_json::to_string(&Role::Guest).unwrap(), "\"guest\"");
    }

    #[test]
    fn error_statuses() {
        assert_eq!(ApiError::Unauthorized.status(), 401);
        assert_eq!(ApiError::InviteUsed.status(), 403);
        assert_eq!(ApiError::InviteUsed.code(), "invite_used");
        assert_eq!(ApiError::PublicKeyTaken.status(), 409);
    }
}
