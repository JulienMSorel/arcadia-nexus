//! The coordinator API (`/v1`, JSON over HTTPS): the requests, answers and
//! error codes shared by the coordinator (`nexus-coord`) and the agent.
//! No I/O here.
//!
//! | Method | Path           | Auth   | Body                  | Answer                 |
//! |--------|----------------|--------|-----------------------|------------------------|
//! | GET    | `/v1/info`     | none   | -                     | [`InfoResponse`]       |
//! | POST   | `/v1/register` | invite | [`RegisterRequest`]   | [`RegisterResponse`]   |
//! | GET    | `/v1/peers`    | bearer | -                     | [`PeersResponse`]      |
//! | PUT    | `/v1/endpoint` | bearer | [`EndpointRequest`]   | 204, no body           |
//! | GET    | `/v1/whoami`   | bearer | -                     | [`WhoAmIResponse`]     |
//!
//! Bearer = `Authorization: Bearer <secret>`, the secret from register.
//! Every error answer is an [`ErrorResponse`]: `{"error": "<code>"}`.
//!
//! Who sees whom follows [`crate::permissions`]: owner devices see every
//! device; a guest sees only the owner devices it has ports on. Each peer
//! says which ports the caller may reach on it ([`Reach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::device::{Device, DeviceId, Role};
use crate::identity::{PublicKey, KEY_LEN};
use crate::permissions;

/// API version served under `/v1`.
pub const API_VERSION: u32 = 1;
/// `service` in [`InfoResponse`]: tells a coordinator from anything else
/// listening on the port.
pub const SERVICE: &str = "arcadia-nexus-coordinator";

/// The API paths.
pub mod path {
    pub const INFO: &str = "/v1/info";
    pub const REGISTER: &str = "/v1/register";
    pub const PEERS: &str = "/v1/peers";
    pub const ENDPOINT: &str = "/v1/endpoint";
    pub const WHOAMI: &str = "/v1/whoami";
}

/// `POST /v1/register`: a new device redeems a one-time invite.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// One-time invite token from `ArcadiaNexusCoord.exe invite`.
    pub invite: String,
    /// WireGuard public key, base64. Text on the wire so the coordinator
    /// can answer `invalid_public_key` (not `bad_json`) for a bad key;
    /// read it with [`RegisterRequest::parse_public_key`].
    pub public_key: String,
    /// Name shown in the app.
    pub name: String,
}

impl RegisterRequest {
    /// The request a device sends for its own key.
    pub fn new(invite: impl Into<String>, public_key: PublicKey, name: impl Into<String>) -> Self {
        Self {
            invite: invite.into(),
            public_key: public_key.to_base64(),
            name: name.into(),
        }
    }

    /// The public key, checked with [`parse_public_key`].
    pub fn parse_public_key(&self) -> Result<PublicKey, ErrorCode> {
        parse_public_key(&self.public_key)
    }
}

impl fmt::Debug for RegisterRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterRequest")
            .field("invite", &"<redacted>")
            .field("public_key", &self.public_key)
            .field("name", &self.name)
            .finish()
    }
}

/// Reads a WireGuard public key sent by a device: standard base64 of
/// exactly 32 bytes, canonical encoding, not all zeros.
pub fn parse_public_key(text: &str) -> Result<PublicKey, ErrorCode> {
    let key = PublicKey::from_base64(text).map_err(|_| ErrorCode::InvalidPublicKey)?;
    if key.to_bytes() == [0; KEY_LEN] {
        return Err(ErrorCode::InvalidPublicKey);
    }
    Ok(key)
}

/// Answer to `POST /v1/register`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub device_id: DeviceId,
    pub virtual_ip: Ipv4Addr,
    /// Owner, or guest with its ports per owner device.
    pub role: Role,
    /// Bearer secret for every other call. Shown once; the coordinator
    /// keeps only its hash.
    pub secret: String,
}

impl fmt::Debug for RegisterResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterResponse")
            .field("device_id", &self.device_id)
            .field("virtual_ip", &self.virtual_ip)
            .field("role", &self.role)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// A registered device as the API shows it (never its secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: DeviceId,
    pub name: String,
    pub public_key: PublicKey,
    pub virtual_ip: Ipv4Addr,
    /// Owner, or guest with its ports per owner device. Only owners and
    /// the guest itself ever see a guest's role.
    pub role: Role,
    /// Last WireGuard UDP endpoint the device reported, if any.
    pub endpoint: Option<SocketAddr>,
    /// When `endpoint` was reported (Unix seconds).
    pub endpoint_updated: Option<i64>,
}

impl DeviceRecord {
    /// The record without an endpoint.
    pub fn from_device(device: Device) -> Self {
        Self {
            device_id: device.id,
            name: device.name,
            public_key: device.public_key,
            virtual_ip: device.vip,
            role: device.role,
            endpoint: None,
            endpoint_updated: None,
        }
    }

    /// The device, for the [`crate::permissions`] checks.
    pub fn device(&self) -> Device {
        Device {
            id: self.device_id,
            name: self.name.clone(),
            public_key: self.public_key,
            vip: self.virtual_ip,
            role: self.role.clone(),
        }
    }
}

/// Which ports the caller may reach on a peer.
///
/// JSON: `{"kind": "all"}` or `{"kind": "ports", "ports": [25565]}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Reach {
    /// Every port (the caller is an owner device).
    All,
    /// Only these ports (the caller is a guest).
    Ports { ports: BTreeSet<u16> },
}

impl Reach {
    /// What `from` may reach on `to`, following [`crate::permissions`].
    pub fn between(from: &Device, to: &Device) -> Self {
        if !permissions::may_see(from, to) {
            return Reach::Ports {
                ports: BTreeSet::new(),
            };
        }
        match &from.role {
            Role::Owner => Reach::All,
            Role::Guest { access } => Reach::Ports {
                ports: access.get(&to.id).cloned().unwrap_or_default(),
            },
        }
    }

    /// May the caller reach `port`?
    pub fn allows(&self, port: u16) -> bool {
        match self {
            Reach::All => true,
            Reach::Ports { ports } => ports.contains(&port),
        }
    }
}

/// One entry of [`PeersResponse::peers`]: the device plus what the caller
/// may reach on it. Flat in JSON: the [`DeviceRecord`] fields and `reach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    #[serde(flatten)]
    pub device: DeviceRecord,
    pub reach: Reach,
}

/// Answer to `GET /v1/peers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeersResponse {
    /// The calling device itself.
    pub me: DeviceRecord,
    /// The devices the caller may see (never itself), in the order given.
    pub peers: Vec<Peer>,
}

impl PeersResponse {
    /// The answer for `me`, out of every registered device: only the
    /// peers [`permissions::visible_peers`] allows, each with its
    /// [`Reach`].
    pub fn for_device(me: &DeviceRecord, all: &[DeviceRecord]) -> Self {
        let me_device = me.device();
        let devices: Vec<Device> = all.iter().map(DeviceRecord::device).collect();
        let records: BTreeMap<DeviceId, &DeviceRecord> =
            all.iter().map(|r| (r.device_id, r)).collect();
        let peers = permissions::visible_peers(&me_device, &devices)
            .filter_map(|d| {
                records.get(&d.id).map(|record| Peer {
                    device: (*record).clone(),
                    reach: Reach::between(&me_device, d),
                })
            })
            .collect();
        Self {
            me: me.clone(),
            peers,
        }
    }
}

/// `PUT /v1/endpoint`: where the caller's WireGuard listens (UDP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRequest {
    /// `ip:port`. Text on the wire so the coordinator can answer
    /// `invalid_endpoint` (not `bad_json`).
    pub endpoint: String,
}

impl EndpointRequest {
    pub fn new(endpoint: SocketAddr) -> Self {
        Self {
            endpoint: endpoint.to_string(),
        }
    }
}

/// Answer to `GET /v1/whoami`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmIResponse {
    pub device_id: DeviceId,
    /// The caller's address as the coordinator sees it (TCP source).
    pub address: SocketAddr,
}

/// Answer to `GET /v1/info` (no auth; used by port checks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoResponse {
    /// Always [`SERVICE`].
    pub service: String,
    /// Coordinator version.
    pub version: String,
    /// [`API_VERSION`].
    pub api: u32,
}

/// Why a request was refused: a stable code the app translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadJson,
    InvalidInvite,
    InvalidPublicKey,
    InvalidName,
    InvalidEndpoint,
    Unauthorized,
    InviteUnknown,
    InviteUsed,
    NotFound,
    PublicKeyTaken,
    AddressSpaceFull,
    Internal,
    /// A code this build does not know (sent by a newer coordinator).
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    /// HTTP status the coordinator answers with.
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::BadJson
            | ErrorCode::InvalidInvite
            | ErrorCode::InvalidPublicKey
            | ErrorCode::InvalidName
            | ErrorCode::InvalidEndpoint => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::InviteUnknown | ErrorCode::InviteUsed => 403,
            ErrorCode::NotFound => 404,
            ErrorCode::PublicKeyTaken => 409,
            ErrorCode::AddressSpaceFull => 503,
            ErrorCode::Internal | ErrorCode::Unknown => 500,
        }
    }

    /// The code as sent on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadJson => "bad_json",
            ErrorCode::InvalidInvite => "invalid_invite",
            ErrorCode::InvalidPublicKey => "invalid_public_key",
            ErrorCode::InvalidName => "invalid_name",
            ErrorCode::InvalidEndpoint => "invalid_endpoint",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::InviteUnknown => "invite_unknown",
            ErrorCode::InviteUsed => "invite_used",
            ErrorCode::NotFound => "not_found",
            ErrorCode::PublicKeyTaken => "public_key_taken",
            ErrorCode::AddressSpaceFull => "address_space_full",
            ErrorCode::Internal => "internal",
            ErrorCode::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Body of every error answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: ErrorCode,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
    const PC: DeviceId = DeviceId(1);
    const LAPTOP: DeviceId = DeviceId(2);

    fn key(n: u8) -> PublicKey {
        PublicKey::from_bytes([n; 32])
    }

    fn record(id: u64, name: &str, role: Role) -> DeviceRecord {
        DeviceRecord {
            device_id: DeviceId(id),
            name: name.into(),
            public_key: key(id as u8),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        }
    }

    fn network() -> Vec<DeviceRecord> {
        vec![
            record(1, "PC", Role::Owner),
            record(2, "Laptop", Role::Owner),
            record(3, "Friend", Role::guest([(PC, [25565])])),
            record(4, "Other friend", Role::guest([(PC, [25565])])),
            record(
                5,
                "Both",
                Role::guest([(PC, vec![25565]), (LAPTOP, vec![8080])]),
            ),
        ]
    }

    fn to_json<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap()
    }

    fn ids(answer: &PeersResponse) -> Vec<u64> {
        answer.peers.iter().map(|p| p.device.device_id.0).collect()
    }

    #[test]
    fn register_request_shape() {
        let req = RegisterRequest::new("tok", PublicKey::from_base64(KEY).unwrap(), "PC");
        assert_eq!(
            to_json(&req),
            json!({"invite": "tok", "public_key": KEY, "name": "PC"})
        );
        let back: RegisterRequest =
            serde_json::from_value(json!({"invite": "t", "public_key": "x", "name": "n"})).unwrap();
        assert_eq!(back.parse_public_key(), Err(ErrorCode::InvalidPublicKey));
        assert_eq!(req.parse_public_key().unwrap().to_base64(), KEY);
        assert!(!format!("{req:?}").contains("tok"));
    }

    #[test]
    fn public_keys_must_be_32_canonical_nonzero_bytes() {
        assert_eq!(
            parse_public_key(&format!(" {KEY} ")).unwrap().to_base64(),
            KEY
        );
        assert!(parse_public_key("not base64!").is_err());
        assert!(parse_public_key("AQID").is_err());
        assert!(parse_public_key(&PublicKey::from_bytes([0; 32]).to_base64()).is_err());
        // Same bytes without padding: not canonical.
        assert!(parse_public_key(KEY.trim_end_matches('=')).is_err());
    }

    #[test]
    fn register_response_shape() {
        let resp = RegisterResponse {
            device_id: DeviceId(3),
            virtual_ip: Ipv4Addr::new(100, 64, 0, 3),
            role: Role::guest([(PC, [25565])]),
            secret: "s3cret".into(),
        };
        let value = to_json(&resp);
        assert_eq!(
            value,
            json!({
                "device_id": 3,
                "virtual_ip": "100.64.0.3",
                "role": {"kind": "guest", "access": [{"device": 1, "ports": [25565]}]},
                "secret": "s3cret"
            })
        );
        assert_eq!(
            serde_json::from_value::<RegisterResponse>(value).unwrap(),
            resp
        );
        assert!(!format!("{resp:?}").contains("s3cret"));
        let owner = RegisterResponse {
            role: Role::Owner,
            ..resp
        };
        assert_eq!(to_json(&owner)["role"], json!({"kind": "owner"}));
    }

    #[test]
    fn peer_entries_are_flat_with_reach() {
        let mut pc = record(1, "PC", Role::Owner);
        pc.endpoint = Some("203.0.113.7:41641".parse().unwrap());
        pc.endpoint_updated = Some(1_700_000_000);
        let answer = PeersResponse {
            me: record(3, "Friend", Role::guest([(PC, [25565])])),
            peers: vec![Peer {
                device: pc,
                reach: Reach::Ports {
                    ports: BTreeSet::from([25565]),
                },
            }],
        };
        let value = to_json(&answer);
        assert_eq!(
            value["peers"][0],
            json!({
                "device_id": 1,
                "name": "PC",
                "public_key": key(1).to_base64(),
                "virtual_ip": "100.64.0.1",
                "role": {"kind": "owner"},
                "endpoint": "203.0.113.7:41641",
                "endpoint_updated": 1_700_000_000,
                "reach": {"kind": "ports", "ports": [25565]}
            })
        );
        assert_eq!(value["me"]["endpoint"], Value::Null);
        assert!(value["me"].get("reach").is_none());
        assert_eq!(
            serde_json::from_value::<PeersResponse>(value).unwrap(),
            answer
        );
        assert_eq!(to_json(&Reach::All), json!({"kind": "all"}));
    }

    #[test]
    fn owner_gets_every_other_device_with_every_port() {
        let net = network();
        let answer = PeersResponse::for_device(&net[0], &net);
        assert_eq!(answer.me, net[0]);
        assert_eq!(ids(&answer), [2, 3, 4, 5]);
        assert!(answer.peers.iter().all(|p| p.reach == Reach::All));
        // The owner sees each guest's access, to enforce it.
        assert_eq!(answer.peers[1].device.role, Role::guest([(PC, [25565])]));
    }

    #[test]
    fn guest_with_ports_on_the_pc_gets_only_the_pc() {
        let net = network();
        let answer = PeersResponse::for_device(&net[2], &net);
        assert_eq!(ids(&answer), [1]);
        let pc = &answer.peers[0];
        assert!(pc.reach.allows(25565));
        assert!(!pc.reach.allows(22));
        assert_eq!(
            to_json(&pc.reach),
            json!({"kind": "ports", "ports": [25565]})
        );
    }

    #[test]
    fn guest_with_ports_on_both_gets_both_with_their_own_ports() {
        let net = network();
        let answer = PeersResponse::for_device(&net[4], &net);
        assert_eq!(ids(&answer), [1, 2]);
        assert!(answer.peers[0].reach.allows(25565));
        assert!(!answer.peers[0].reach.allows(8080));
        assert!(answer.peers[1].reach.allows(8080));
        assert!(!answer.peers[1].reach.allows(25565));
    }

    #[test]
    fn reach_between_hidden_devices_is_empty() {
        let net = network();
        let (friend, other) = (net[2].device(), net[3].device());
        assert_eq!(
            Reach::between(&friend, &other),
            Reach::Ports {
                ports: BTreeSet::new()
            }
        );
    }

    #[test]
    fn device_record_round_trips_through_device() {
        let rec = record(5, "Both", Role::guest([(PC, [25565])]));
        assert_eq!(DeviceRecord::from_device(rec.device()), rec);
    }

    #[test]
    fn small_shapes() {
        let ep = EndpointRequest::new("203.0.113.7:41641".parse().unwrap());
        assert_eq!(to_json(&ep), json!({"endpoint": "203.0.113.7:41641"}));
        let who = WhoAmIResponse {
            device_id: DeviceId(2),
            address: "198.51.100.9:50000".parse().unwrap(),
        };
        assert_eq!(
            to_json(&who),
            json!({"device_id": 2, "address": "198.51.100.9:50000"})
        );
        let info = InfoResponse {
            service: SERVICE.into(),
            version: "0.1.0".into(),
            api: API_VERSION,
        };
        assert_eq!(
            to_json(&info),
            json!({"service": "arcadia-nexus-coordinator", "version": "0.1.0", "api": 1})
        );
    }

    #[test]
    fn error_codes() {
        let all = [
            ErrorCode::BadJson,
            ErrorCode::InvalidInvite,
            ErrorCode::InvalidPublicKey,
            ErrorCode::InvalidName,
            ErrorCode::InvalidEndpoint,
            ErrorCode::Unauthorized,
            ErrorCode::InviteUnknown,
            ErrorCode::InviteUsed,
            ErrorCode::NotFound,
            ErrorCode::PublicKeyTaken,
            ErrorCode::AddressSpaceFull,
            ErrorCode::Internal,
        ];
        for code in all {
            let body = ErrorResponse { error: code };
            assert_eq!(to_json(&body), json!({"error": code.as_str()}));
            let back: ErrorResponse = serde_json::from_value(to_json(&body)).unwrap();
            assert_eq!(back.error, code);
        }
        assert_eq!(ErrorCode::Unauthorized.status(), 401);
        assert_eq!(ErrorCode::InviteUsed.status(), 403);
        assert_eq!(ErrorCode::PublicKeyTaken.status(), 409);
        assert_eq!(ErrorCode::AddressSpaceFull.status(), 503);
        let newer: ErrorResponse =
            serde_json::from_value(json!({"error": "rate_limited"})).unwrap();
        assert_eq!(newer.error, ErrorCode::Unknown);
    }
}
