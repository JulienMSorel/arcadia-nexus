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
//! | GET    | `/v1/relay`    | bearer | - (HTTP/1.1 Upgrade)  | 101, then [`relay`] frames |
//! | GET    | `/v1/server`   | bearer, owner only | -     | [`server::ServerStatus`] |
//! | POST   | `/v1/invites`  | bearer, owner only | [`CreateInviteRequest`] | [`CreateInviteResponse`] |
//! | GET    | `/v1/invites`  | bearer, owner only | -     | [`InvitesResponse`]    |
//! | DELETE | `/v1/invites/{id}` | bearer, owner only | - | 204, no body          |
//! | DELETE | `/v1/devices/{id}` | bearer, owner only | - | 204, no body          |
//! | PUT    | `/v1/devices/{id}/access` | bearer, owner only | [`SetAccessRequest`] | 204, no body |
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

use crate::device::{Device, DeviceId, GuestAccess, Role};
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
    pub const RELAY: &str = "/v1/relay";
    pub const SERVER: &str = "/v1/server";
    /// `POST` creates an invite, `GET` lists them.
    pub const INVITES: &str = "/v1/invites";
    /// Route pattern of [`invite`] (axum syntax).
    pub const INVITE: &str = "/v1/invites/{id}";
    /// Route pattern of [`device`] (axum syntax).
    pub const DEVICE: &str = "/v1/devices/{id}";
    /// Route pattern of [`device_access`] (axum syntax).
    pub const DEVICE_ACCESS: &str = "/v1/devices/{id}/access";

    /// `DELETE` revokes invite `id`.
    pub fn invite(id: u64) -> String {
        format!("{INVITES}/{id}")
    }

    /// `DELETE` removes device `id`.
    pub fn device(id: crate::device::DeviceId) -> String {
        format!("/v1/devices/{id}")
    }

    /// `PUT` replaces the ports guest device `id` may reach.
    pub fn device_access(id: crate::device::DeviceId) -> String {
        format!("/v1/devices/{id}/access")
    }
}

/// An unused invite stops working this long after it was made (Greg,
/// 2026-12-07: 24 h, and it works once).
pub const INVITE_TTL_SECS: i64 = 24 * 60 * 60;
/// `GET /v1/invites` also lists invites used, expired or revoked this
/// recently.
pub const INVITE_HISTORY_SECS: i64 = 7 * 24 * 60 * 60;

/// `POST /v1/invites` (owner devices only): a one-time invite for an owner
/// device or a guest. A guest's `access` names owner devices and the
/// ports on each: `{"role": {"kind": "guest", "access": [{"device": 1,
/// "ports": [25565]}]}}`; an owner invite is `{"role": {"kind": "owner"}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateInviteRequest {
    pub role: Role,
}

/// `PUT /v1/devices/{id}/access` (owner devices only): the ports guest
/// device `id` may reach from now on, per owner device, replacing what it
/// had. JSON: `{"access": [{"device": 1, "ports": [25565]}]}` (the shape of
/// a guest [`Role`]'s `access`). Same rules as a guest invite: at least
/// one port overall, no port 0, at most 32 per device, only existing owner
/// devices (else `invalid_access`); an owner device as the target is
/// `not_a_guest`. Every device picks it up at its next sync: the peers
/// lists and the guest port filter follow from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAccessRequest {
    #[serde(with = "access_wire")]
    pub access: GuestAccess,
}

impl SetAccessRequest {
    pub fn new(access: GuestAccess) -> Self {
        Self { access }
    }
}

/// Wire shape of [`GuestAccess`] in [`SetAccessRequest`]: the list of
/// `{device, ports}` entries a guest [`Role`] uses; the same device twice
/// merges its ports.
mod access_wire {
    use std::collections::BTreeSet;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::device::{DeviceId, GuestAccess};

    #[derive(Serialize, Deserialize)]
    struct Entry {
        device: DeviceId,
        #[serde(default)]
        ports: BTreeSet<u16>,
    }

    pub fn serialize<S: Serializer>(access: &GuestAccess, s: S) -> Result<S::Ok, S::Error> {
        let entries: Vec<Entry> = access
            .iter()
            .map(|(device, ports)| Entry {
                device: *device,
                ports: ports.clone(),
            })
            .collect();
        entries.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<GuestAccess, D::Error> {
        let mut access = GuestAccess::new();
        for entry in Vec::<Entry>::deserialize(d)? {
            access.entry(entry.device).or_default().extend(entry.ports);
        }
        Ok(access)
    }
}

/// Answer to `POST /v1/invites`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateInviteResponse {
    /// The invite's id, for `DELETE /v1/invites/{id}`.
    pub id: u64,
    /// The text code the new device pastes ([`crate::invite`]); holds the
    /// one-time token, so it is shown once and never listed again.
    pub code: String,
    /// When it stops working if unused (Unix seconds).
    pub expires_at: i64,
}

impl fmt::Debug for CreateInviteResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateInviteResponse")
            .field("id", &self.id)
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Where an invite stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteState {
    /// Unused and still valid.
    Pending,
    /// A device registered with it.
    Used,
    /// Unused past `expires_at`.
    Expired,
    /// Revoked by an owner before anyone used it.
    Revoked,
    /// A state this build does not know (newer coordinator).
    #[serde(other)]
    Unknown,
}

impl InviteState {
    /// The state of an invite at `now`: used wins, then revoked, then
    /// expired (`now >= expires_at`).
    pub fn at(used: bool, revoked: bool, expires_at: i64, now: i64) -> Self {
        if used {
            InviteState::Used
        } else if revoked {
            InviteState::Revoked
        } else if now >= expires_at {
            InviteState::Expired
        } else {
            InviteState::Pending
        }
    }
}

/// One invite in `GET /v1/invites`. Never its token or code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteInfo {
    pub id: u64,
    /// Owner, or guest with its ports per owner device.
    pub role: Role,
    pub state: InviteState,
    /// Unix seconds.
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub used_at: Option<i64>,
    /// The device that registered with it (`None` once that device was
    /// removed).
    #[serde(default)]
    pub used_by: Option<DeviceId>,
    #[serde(default)]
    pub used_by_name: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
}

/// Answer to `GET /v1/invites`: every pending invite, plus those used,
/// expired or revoked in the last [`INVITE_HISTORY_SECS`], oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitesResponse {
    pub invites: Vec<InviteInfo>,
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
    /// A peer outside this device's networks that has a direct WireGuard
    /// session with it right now ([`server::pick_evidence`]): evidence
    /// that this device's UDP port answers from the internet. Left out
    /// when there is none; older agents never send it and older
    /// coordinators ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_outside: Option<server::DirectEvidence>,
}

impl EndpointRequest {
    pub fn new(endpoint: SocketAddr) -> Self {
        Self {
            endpoint: endpoint.to_string(),
            direct_outside: None,
        }
    }

    /// The request with the evidence of a direct session from outside.
    pub fn with_evidence(mut self, evidence: Option<server::DirectEvidence>) -> Self {
        self.direct_outside = evidence;
        self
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
    /// `/v1/relay` without `Connection: Upgrade` and
    /// `Upgrade: arcadia-relay/1` ([`relay::UPGRADE`]).
    UpgradeRequired,
    /// The caller may not use this call (a guest asking for an
    /// owner-only answer such as `/v1/server`).
    Forbidden,
    /// The invite was not used within [`INVITE_TTL_SECS`].
    InviteExpired,
    /// An owner revoked the invite.
    InviteRevoked,
    /// A guest invite that names an unknown device, a guest device, no
    /// ports, or too many ports.
    InvalidAccess,
    /// The coordinator does not know its public address, so it cannot
    /// make a code (`ArcadiaNexusCoord.exe address set <host:port>`).
    NoPublicAddress,
    /// Removing this device would leave no owner device.
    LastOwner,
    /// A device cannot remove itself.
    RemoveSelf,
    /// `PUT /v1/devices/{id}/access` names an owner device: only guest
    /// devices have per-port access.
    NotAGuest,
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
            | ErrorCode::InvalidEndpoint
            | ErrorCode::InvalidAccess => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::InviteUnknown
            | ErrorCode::InviteUsed
            | ErrorCode::InviteExpired
            | ErrorCode::InviteRevoked
            | ErrorCode::Forbidden => 403,
            ErrorCode::NotFound => 404,
            ErrorCode::PublicKeyTaken
            | ErrorCode::LastOwner
            | ErrorCode::RemoveSelf
            | ErrorCode::NotAGuest => 409,
            ErrorCode::UpgradeRequired => 426,
            ErrorCode::AddressSpaceFull | ErrorCode::NoPublicAddress => 503,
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
            ErrorCode::UpgradeRequired => "upgrade_required",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::InviteExpired => "invite_expired",
            ErrorCode::InviteRevoked => "invite_revoked",
            ErrorCode::InvalidAccess => "invalid_access",
            ErrorCode::NoPublicAddress => "no_public_address",
            ErrorCode::LastOwner => "last_owner",
            ErrorCode::RemoveSelf => "remove_self",
            ErrorCode::NotAGuest => "not_a_guest",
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

/// The coordinator host as the internet sees it: its DuckDNS name, its
/// public IP and whether its two forwarded ports answer from outside
/// (`GET /v1/server`, owner devices only; guests get `forbidden`). No I/O
/// here: the wire types and the rules both the coordinator and the agent
/// apply.
///
/// **TCP** (8443: API and relay) is checked from outside by a public
/// port-check service, which can open a TCP connection to it.
///
/// **UDP** (41641: WireGuard) cannot be checked that way: WireGuard
/// answers nobody whose key it does not know, so an open port looks just
/// like a closed one to any outside service. It counts as **open** only
/// with evidence from the owner's own devices: a device whose address is
/// outside the PC's networks ([`is_outside_ip`]: not a private, carrier
/// NAT `100.64.0.0/10`, loopback or link-local address) has a **direct**
/// WireGuard session with the PC (last handshake within
/// [`RECENT_HANDSHAKE_SECS`]); the PC's agent reports it with its endpoint
/// ([`pick_evidence`], [`super::EndpointRequest::direct_outside`]).
/// Without such evidence UDP is [`PortState::Unknown`], never
/// [`PortState::Closed`].
pub mod server {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use serde::{Deserialize, Serialize};

    use crate::device::DeviceId;

    /// A handshake at most this old means a live WireGuard session
    /// (WireGuard drops a session 180 s after its last handshake).
    pub const RECENT_HANDSHAKE_SECS: u64 = 180;

    /// Whether a port answers from the internet.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PortState {
        Open,
        /// Checked from outside and nothing answered (TCP only).
        Closed,
        /// Not checked yet, or no evidence either way.
        #[serde(other)]
        Unknown,
    }

    /// What DuckDNS said to the last update.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DuckDnsResult {
        /// `OK`: the name points at the public IP.
        Ok,
        /// `KO`: DuckDNS refused the update (wrong token or domain).
        Ko,
        /// DuckDNS could not be reached or answered something unexpected.
        Error,
        /// A result this build does not know (newer coordinator).
        #[serde(other)]
        Unknown,
    }

    /// The last DuckDNS update.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DuckDnsStatus {
        pub result: DuckDnsResult,
        /// When (Unix seconds).
        pub checked: i64,
    }

    /// One forwarded port as seen from outside.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PortCheck {
        pub port: u16,
        pub state: PortState,
        /// When it was last checked or last seen open (Unix seconds);
        /// `None` when never.
        #[serde(default)]
        pub checked: Option<i64>,
        /// UDP: the name of the outside device whose direct session is
        /// the evidence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub via: Option<String>,
    }

    impl PortCheck {
        /// A port nobody checked yet.
        pub fn unknown(port: u16) -> Self {
            Self {
                port,
                state: PortState::Unknown,
                checked: None,
                via: None,
            }
        }
    }

    /// Answer to `GET /v1/server`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ServerStatus {
        /// Full DuckDNS name (`example.duckdns.org`), `None` when DuckDNS
        /// is not set up.
        #[serde(default)]
        pub duckdns_name: Option<String>,
        /// The coordinator host's public IP (from DuckDNS, else from the
        /// port check), `None` when not known yet.
        #[serde(default)]
        pub public_ip: Option<IpAddr>,
        /// The last DuckDNS update, `None` when DuckDNS is not set up or
        /// has not run yet.
        #[serde(default)]
        pub duckdns: Option<DuckDnsStatus>,
        /// TCP: API and relay (8443).
        pub tcp: PortCheck,
        /// UDP: WireGuard (41641).
        pub udp: PortCheck,
    }

    impl ServerStatus {
        /// Both ports, TCP first.
        pub fn ports(&self) -> [&PortCheck; 2] {
            [&self.tcp, &self.udp]
        }

        /// How many ports are known to be open.
        pub fn ports_open(&self) -> u32 {
            self.ports()
                .iter()
                .filter(|p| p.state == PortState::Open)
                .count() as u32
        }
    }

    /// Evidence that this device's UDP port answers from the internet: a
    /// peer at an outside address with a live direct session.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DirectEvidence {
        /// The peer.
        pub peer: DeviceId,
        /// The peer's address as WireGuard last heard it.
        pub address: SocketAddr,
        /// Seconds since the last handshake with it.
        pub handshake_age_secs: u64,
    }

    /// True for an address on the internet, outside the PC's own networks:
    /// not private (`10/8`, `172.16/12`, `192.168/16`), not carrier NAT
    /// (`100.64.0.0/10`, also the Nexus virtual network), not loopback,
    /// link-local, unspecified, broadcast, multicast, `0/8`, benchmarking
    /// (`198.18/15`) or reserved (`240/4`); for IPv6 not loopback,
    /// unspecified, multicast, unique local (`fc00::/7`) or link-local
    /// (`fe80::/10`), and IPv4-mapped addresses follow the IPv4 rule.
    /// The documentation ranges count as outside (tests use them).
    pub fn is_outside_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => is_outside_v4(v4),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => is_outside_v4(v4),
                None => is_outside_v6(v6),
            },
        }
    }

    fn is_outside_v4(ip: Ipv4Addr) -> bool {
        let [a, b, ..] = ip.octets();
        let carrier_nat = a == 100 && (64..128).contains(&b);
        let benchmarking = a == 198 && (b == 18 || b == 19);
        !(ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
            || carrier_nat
            || benchmarking
            || a == 0
            || a >= 240)
    }

    fn is_outside_v6(ip: Ipv6Addr) -> bool {
        let first = ip.segments()[0];
        let unique_local = first & 0xfe00 == 0xfc00;
        let link_local = first & 0xffc0 == 0xfe80;
        !(ip.is_loopback()
            || ip.is_unspecified()
            || ip.is_multicast()
            || unique_local
            || link_local)
    }

    /// One peer of the running tunnel, as [`pick_evidence`] needs it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Candidate {
        pub peer: DeviceId,
        /// Where WireGuard last heard the peer.
        pub endpoint: Option<SocketAddr>,
        /// True when the peer is reached directly (UDP), not through the
        /// relay.
        pub direct: bool,
        /// Seconds since the last handshake, `None` when never.
        pub handshake_age_secs: Option<u64>,
    }

    /// The evidence to report, if any: the peer with the freshest direct
    /// session (handshake within [`RECENT_HANDSHAKE_SECS`]) whose address
    /// [`is_outside_ip`]. Relayed peers and peers on the LAN, behind the
    /// same carrier NAT or on the virtual network never count.
    pub fn pick_evidence(
        candidates: impl IntoIterator<Item = Candidate>,
    ) -> Option<DirectEvidence> {
        candidates
            .into_iter()
            .filter(|c| c.direct)
            .filter_map(|c| {
                let address = c.endpoint.filter(|e| is_outside_ip(e.ip()))?;
                let age = c
                    .handshake_age_secs
                    .filter(|a| *a <= RECENT_HANDSHAKE_SECS)?;
                Some(DirectEvidence {
                    peer: c.peer,
                    address,
                    handshake_age_secs: age,
                })
            })
            .min_by_key(|e| (e.handshake_age_secs, e.peer))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        fn ip(text: &str) -> IpAddr {
            text.parse().unwrap()
        }

        #[test]
        fn outside_means_public_not_lan_not_carrier_nat() {
            for public in [
                "203.0.113.7",
                "198.51.100.9",
                "8.8.8.8",
                "100.63.255.255",
                "100.128.0.1",
                "172.32.0.1",
                "2001:db8::1",
                "2606:4700::1111",
                "::ffff:203.0.113.7",
            ] {
                assert!(is_outside_ip(ip(public)), "{public} is outside");
            }
            for inside in [
                "192.168.1.20",
                "10.0.0.5",
                "172.16.0.1",
                "172.31.255.254",
                "100.64.0.1",
                "100.127.255.254",
                "127.0.0.1",
                "169.254.10.10",
                "0.0.0.0",
                "0.1.2.3",
                "255.255.255.255",
                "224.0.0.1",
                "198.18.0.1",
                "240.0.0.1",
                "::1",
                "::",
                "fd00::1",
                "fe80::1",
                "ff02::1",
                "::ffff:192.168.1.20",
                "::ffff:100.64.0.2",
            ] {
                assert!(!is_outside_ip(ip(inside)), "{inside} is not outside");
            }
        }

        fn cand(peer: u64, endpoint: &str, direct: bool, age: Option<u64>) -> Candidate {
            Candidate {
                peer: DeviceId(peer),
                endpoint: Some(endpoint.parse().unwrap()),
                direct,
                handshake_age_secs: age,
            }
        }

        #[test]
        fn evidence_needs_a_live_direct_session_from_outside() {
            // The laptop on a phone hotspot, directly: evidence.
            let laptop = cand(2, "198.51.100.9:50000", true, Some(20));
            assert_eq!(
                pick_evidence([laptop]),
                Some(DirectEvidence {
                    peer: DeviceId(2),
                    address: "198.51.100.9:50000".parse().unwrap(),
                    handshake_age_secs: 20
                })
            );
            // Through the relay, on the LAN, behind carrier NAT, too old,
            // never, or no endpoint: no evidence.
            let none = [
                cand(2, "198.51.100.9:50000", false, Some(20)),
                cand(3, "192.168.1.30:41641", true, Some(5)),
                cand(4, "100.70.1.2:41641", true, Some(5)),
                cand(
                    5,
                    "203.0.113.8:41641",
                    true,
                    Some(RECENT_HANDSHAKE_SECS + 1),
                ),
                cand(6, "203.0.113.8:41641", true, None),
                Candidate {
                    peer: DeviceId(7),
                    endpoint: None,
                    direct: true,
                    handshake_age_secs: Some(1),
                },
            ];
            assert_eq!(pick_evidence(none), None);
            // The freshest one wins.
            let both = [
                cand(2, "198.51.100.9:50000", true, Some(90)),
                cand(3, "203.0.113.8:41641", true, Some(RECENT_HANDSHAKE_SECS)),
                cand(4, "203.0.113.9:41641", true, Some(10)),
            ];
            assert_eq!(pick_evidence(both).unwrap().peer, DeviceId(4));
        }

        #[test]
        fn status_shape() {
            let status = ServerStatus {
                duckdns_name: Some("example.duckdns.org".into()),
                public_ip: Some(ip("203.0.113.7")),
                duckdns: Some(DuckDnsStatus {
                    result: DuckDnsResult::Ok,
                    checked: 1_700_000_000,
                }),
                tcp: PortCheck {
                    port: 8443,
                    state: PortState::Open,
                    checked: Some(1_700_000_100),
                    via: None,
                },
                udp: PortCheck {
                    via: Some("Laptop".into()),
                    ..PortCheck {
                        port: 41641,
                        state: PortState::Open,
                        checked: Some(1_700_000_200),
                        via: None,
                    }
                },
            };
            let value = serde_json::to_value(&status).unwrap();
            assert_eq!(
                value,
                json!({
                    "duckdns_name": "example.duckdns.org",
                    "public_ip": "203.0.113.7",
                    "duckdns": {"result": "ok", "checked": 1_700_000_000},
                    "tcp": {"port": 8443, "state": "open", "checked": 1_700_000_100},
                    "udp": {"port": 41641, "state": "open", "checked": 1_700_000_200, "via": "Laptop"}
                })
            );
            assert_eq!(
                serde_json::from_value::<ServerStatus>(value).unwrap(),
                status
            );
            assert_eq!(status.ports_open(), 2);

            // Nothing known yet; newer values read as unknown.
            let bare: ServerStatus = serde_json::from_value(json!({
                "tcp": {"port": 8443, "state": "filtered"},
                "udp": {"port": 41641, "state": "unknown", "checked": null},
                "duckdns": {"result": "throttled", "checked": 5}
            }))
            .unwrap();
            assert_eq!(bare.duckdns_name, None);
            assert_eq!(bare.tcp, PortCheck::unknown(8443));
            assert_eq!(bare.duckdns.unwrap().result, DuckDnsResult::Unknown);
            assert_eq!(bare.ports_open(), 0);
        }
    }
}

/// The relay: WireGuard datagrams forwarded by the coordinator between two
/// devices that cannot reach each other directly. No I/O here: the frame
/// codec, the upgrade headers and who may relay to whom.
///
/// **Connection.** The device opens one long-lived TLS connection to the
/// coordinator's API port (8443, the same pinned certificate) and asks
/// for an HTTP/1.1 upgrade:
///
/// ```text
/// GET /v1/relay HTTP/1.1
/// Host: <coordinator>
/// Authorization: Bearer <secret>
/// Connection: Upgrade
/// Upgrade: arcadia-relay/1
/// ```
///
/// The coordinator answers `101 Switching Protocols` (same `Upgrade`
/// header); from then on both directions carry [`Frame`]s and nothing
/// else. Errors before the upgrade are the usual JSON answers
/// (`unauthorized` 401, `upgrade_required` 426). One relay connection per
/// device: a new one replaces (closes) the old one.
///
/// **Frames.** `kind: u8`, `length: u16` big-endian (bytes after the
/// header), then the body:
///
/// | kind | name        | direction | body |
/// |------|-------------|-----------|------|
/// | 1    | `Send`      | device -> coordinator | `to: u64 BE`, payload (1..=[`MAX_PAYLOAD`] bytes) |
/// | 2    | `Deliver`   | coordinator -> device | `from: u64 BE`, payload |
/// | 3    | `Refused`   | coordinator -> device | `to: u64 BE`, reason `u8` (1 not allowed, 2 offline) |
/// | 4    | `KeepAlive` | both | empty; the coordinator answers each one |
///
/// The payload is an already-encrypted WireGuard datagram: the
/// coordinator only forwards it (CLAUDE.md rule 2), and only between
/// devices [`may_relay`] allows. A full queue drops frames, like UDP.
/// Anything malformed (unknown kind, wrong length, oversize) closes the
/// connection; a new frame kind comes with a new `Upgrade` token.
pub mod relay {
    use crate::device::{Device, DeviceId};
    use crate::permissions;
    use std::fmt;

    /// The `Upgrade` token of this protocol version.
    pub const UPGRADE: &str = "arcadia-relay/1";
    /// Largest payload in one frame: a WireGuard datagram for a 1500-byte
    /// adapter MTU (1532 bytes) fits with room to spare.
    pub const MAX_PAYLOAD: usize = 2048;
    /// `kind` + `length`.
    pub const HEADER_LEN: usize = 3;
    const ID_LEN: usize = 8;
    /// Largest body: device id + payload.
    pub const MAX_BODY: usize = ID_LEN + MAX_PAYLOAD;
    /// Largest frame on the wire.
    pub const MAX_FRAME: usize = HEADER_LEN + MAX_BODY;

    const KIND_SEND: u8 = 1;
    const KIND_DELIVER: u8 = 2;
    const KIND_REFUSED: u8 = 3;
    const KIND_KEEPALIVE: u8 = 4;

    /// Why the coordinator did not forward a frame.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RefuseReason {
        /// [`may_relay`] does not allow this pair of devices.
        NotAllowed,
        /// The target has no relay connection right now.
        Offline,
    }

    impl RefuseReason {
        fn byte(self) -> u8 {
            match self {
                RefuseReason::NotAllowed => 1,
                RefuseReason::Offline => 2,
            }
        }

        fn from_byte(b: u8) -> Option<Self> {
            match b {
                1 => Some(RefuseReason::NotAllowed),
                2 => Some(RefuseReason::Offline),
                _ => None,
            }
        }
    }

    /// One relay frame.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Frame {
        /// Device -> coordinator: forward `payload` to device `to`.
        Send { to: DeviceId, payload: Vec<u8> },
        /// Coordinator -> device: `payload` sent by device `from`.
        Deliver { from: DeviceId, payload: Vec<u8> },
        /// Coordinator -> device: a `Send` to `to` was dropped.
        Refused { to: DeviceId, reason: RefuseReason },
        /// Either way: keeps the connection (and NAT mappings) alive.
        KeepAlive,
    }

    /// A frame that cannot be encoded or decoded. Decoding errors close the
    /// connection.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FrameError {
        /// A kind this version does not know.
        UnknownKind(u8),
        /// The length is larger than [`MAX_BODY`] (or a payload larger
        /// than [`MAX_PAYLOAD`] was to be encoded).
        TooLarge(usize),
        /// The length does not fit the kind (for example a `KeepAlive`
        /// with a body, or a `Send` without a payload).
        BadLength { kind: u8, length: usize },
        /// A `Refused` frame with an unknown reason.
        BadReason(u8),
    }

    impl fmt::Display for FrameError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                FrameError::UnknownKind(k) => write!(f, "unknown relay frame kind {k}"),
                FrameError::TooLarge(n) => write!(f, "relay frame too large ({n} bytes)"),
                FrameError::BadLength { kind, length } => {
                    write!(f, "relay frame kind {kind} with a {length}-byte body")
                }
                FrameError::BadReason(r) => write!(f, "unknown relay refusal reason {r}"),
            }
        }
    }

    impl std::error::Error for FrameError {}

    fn put_id(out: &mut Vec<u8>, id: DeviceId) {
        out.extend_from_slice(&id.0.to_be_bytes());
    }

    fn read_id(body: &[u8]) -> DeviceId {
        let mut bytes = [0u8; ID_LEN];
        bytes.copy_from_slice(&body[..ID_LEN]);
        DeviceId(u64::from_be_bytes(bytes))
    }

    impl Frame {
        fn kind(&self) -> u8 {
            match self {
                Frame::Send { .. } => KIND_SEND,
                Frame::Deliver { .. } => KIND_DELIVER,
                Frame::Refused { .. } => KIND_REFUSED,
                Frame::KeepAlive => KIND_KEEPALIVE,
            }
        }

        /// Appends the frame's bytes to `out`. A payload that is empty or
        /// larger than [`MAX_PAYLOAD`] is refused and nothing is written.
        pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), FrameError> {
            let body_len = match self {
                Frame::Send { payload, .. } | Frame::Deliver { payload, .. } => {
                    if payload.len() > MAX_PAYLOAD {
                        return Err(FrameError::TooLarge(ID_LEN + payload.len()));
                    }
                    if payload.is_empty() {
                        return Err(FrameError::BadLength {
                            kind: self.kind(),
                            length: ID_LEN,
                        });
                    }
                    ID_LEN + payload.len()
                }
                Frame::Refused { .. } => ID_LEN + 1,
                Frame::KeepAlive => 0,
            };
            out.push(self.kind());
            // Fits: body_len <= MAX_BODY < u16::MAX.
            out.extend_from_slice(&(body_len as u16).to_be_bytes());
            match self {
                Frame::Send { to: id, payload } | Frame::Deliver { from: id, payload } => {
                    put_id(out, *id);
                    out.extend_from_slice(payload);
                }
                Frame::Refused { to, reason } => {
                    put_id(out, *to);
                    out.push(reason.byte());
                }
                Frame::KeepAlive => {}
            }
            Ok(())
        }

        /// The frame's bytes.
        pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
            let mut out = Vec::new();
            self.encode_into(&mut out)?;
            Ok(out)
        }
    }

    /// Checks a header: is `length` right for `kind`? Done before the body
    /// arrives, so an oversize or unknown frame is refused at once.
    fn check_header(kind: u8, length: usize) -> Result<(), FrameError> {
        let ok = match kind {
            KIND_SEND | KIND_DELIVER => {
                if length > MAX_BODY {
                    return Err(FrameError::TooLarge(length));
                }
                length > ID_LEN
            }
            KIND_REFUSED => length == ID_LEN + 1,
            KIND_KEEPALIVE => length == 0,
            other => return Err(FrameError::UnknownKind(other)),
        };
        if ok {
            Ok(())
        } else {
            Err(FrameError::BadLength { kind, length })
        }
    }

    /// Decodes the first frame in `buf`: `Ok(None)` when more bytes are
    /// needed, else the frame and how many bytes it used.
    pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, FrameError> {
        if buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let kind = buf[0];
        let length = usize::from(u16::from_be_bytes([buf[1], buf[2]]));
        check_header(kind, length)?;
        let total = HEADER_LEN + length;
        if buf.len() < total {
            return Ok(None);
        }
        let body = &buf[HEADER_LEN..total];
        let frame = match kind {
            KIND_SEND => Frame::Send {
                to: read_id(body),
                payload: body[ID_LEN..].to_vec(),
            },
            KIND_DELIVER => Frame::Deliver {
                from: read_id(body),
                payload: body[ID_LEN..].to_vec(),
            },
            KIND_REFUSED => Frame::Refused {
                to: read_id(body),
                reason: RefuseReason::from_byte(body[ID_LEN])
                    .ok_or(FrameError::BadReason(body[ID_LEN]))?,
            },
            _ => Frame::KeepAlive,
        };
        Ok(Some((frame, total)))
    }

    /// Collects bytes from a stream and cuts them into frames. Holds at
    /// most one partial frame (header checked first), so a peer cannot
    /// make it buffer more than [`MAX_FRAME`] bytes plus one read.
    #[derive(Debug, Default)]
    pub struct FrameReader {
        buf: Vec<u8>,
    }

    impl FrameReader {
        pub fn new() -> Self {
            Self::default()
        }

        /// Adds bytes read from the connection.
        pub fn push(&mut self, bytes: &[u8]) {
            self.buf.extend_from_slice(bytes);
        }

        /// The next complete frame, if there is one. After an error the
        /// connection must be closed.
        pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
            match decode(&self.buf)? {
                Some((frame, used)) => {
                    self.buf.drain(..used);
                    Ok(Some(frame))
                }
                None => Ok(None),
            }
        }

        /// Bytes waiting for the rest of their frame.
        pub fn pending(&self) -> usize {
            self.buf.len()
        }
    }

    /// May `from` send WireGuard datagrams to `to` through the relay? Only
    /// when each may see the other ([`permissions::may_see`]), that is
    /// when they could have a tunnel at all: owner devices with each
    /// other, a guest with the owner devices it has ports on. Never a
    /// guest with another guest, never a device with itself.
    pub fn may_relay(from: &Device, to: &Device) -> bool {
        permissions::may_see(from, to) && permissions::may_see(to, from)
    }

    /// True when the request headers ask for this relay protocol:
    /// `Connection` lists `upgrade` and `Upgrade` is [`UPGRADE`] (case
    /// does not matter).
    pub fn is_upgrade_request(connection: Option<&str>, upgrade: Option<&str>) -> bool {
        let connection_ok = connection.is_some_and(|c| {
            c.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        });
        let upgrade_ok = upgrade.is_some_and(|u| u.trim().eq_ignore_ascii_case(UPGRADE));
        connection_ok && upgrade_ok
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::device::Role;
        use crate::identity::PublicKey;
        use std::net::Ipv4Addr;

        fn send(to: u64, len: usize) -> Frame {
            Frame::Send {
                to: DeviceId(to),
                payload: (0..len).map(|i| i as u8).collect(),
            }
        }

        #[test]
        fn every_frame_round_trips() {
            let frames = [
                send(2, 1),
                send(u64::MAX, MAX_PAYLOAD),
                Frame::Deliver {
                    from: DeviceId(7),
                    payload: vec![4; 148],
                },
                Frame::Refused {
                    to: DeviceId(3),
                    reason: RefuseReason::NotAllowed,
                },
                Frame::Refused {
                    to: DeviceId(3),
                    reason: RefuseReason::Offline,
                },
                Frame::KeepAlive,
            ];
            for frame in frames {
                let bytes = frame.encode().unwrap();
                assert!(bytes.len() <= MAX_FRAME);
                assert_eq!(decode(&bytes), Ok(Some((frame.clone(), bytes.len()))));
            }
        }

        #[test]
        fn wire_layout_is_kind_length_id_payload() {
            assert_eq!(
                send(0x0102, 2).encode().unwrap(),
                [1, 0, 10, 0, 0, 0, 0, 0, 0, 1, 2, 0, 1]
            );
            assert_eq!(Frame::KeepAlive.encode().unwrap(), [4, 0, 0]);
            assert_eq!(
                Frame::Refused {
                    to: DeviceId(9),
                    reason: RefuseReason::Offline
                }
                .encode()
                .unwrap(),
                [3, 0, 9, 0, 0, 0, 0, 0, 0, 0, 9, 2]
            );
        }

        #[test]
        fn partial_frames_wait_for_more_bytes() {
            let bytes = send(2, 100).encode().unwrap();
            for cut in [0, 1, 2, 3, 10, bytes.len() - 1] {
                assert_eq!(decode(&bytes[..cut]), Ok(None), "cut at {cut}");
            }
            // Two frames back to back, fed one byte at a time.
            let mut stream = bytes.clone();
            Frame::KeepAlive.encode_into(&mut stream).unwrap();
            let mut reader = FrameReader::new();
            let mut got = Vec::new();
            for b in &stream {
                reader.push(std::slice::from_ref(b));
                while let Some(frame) = reader.next_frame().unwrap() {
                    got.push(frame);
                }
            }
            assert_eq!(got, [send(2, 100), Frame::KeepAlive]);
            assert_eq!(reader.pending(), 0);
        }

        #[test]
        fn oversize_frames_are_refused_from_the_header_alone() {
            let too_big = (MAX_BODY + 1) as u16;
            let header = [1, (too_big >> 8) as u8, too_big as u8];
            assert_eq!(decode(&header), Err(FrameError::TooLarge(MAX_BODY + 1)));
            assert_eq!(decode(&[2, 0xff, 0xff]), Err(FrameError::TooLarge(0xffff)));
            assert_eq!(
                send(1, MAX_PAYLOAD + 1).encode(),
                Err(FrameError::TooLarge(MAX_BODY + 1))
            );
            let mut reader = FrameReader::new();
            reader.push(&header);
            assert!(reader.next_frame().is_err());
        }

        #[test]
        fn malformed_frames_are_errors() {
            assert_eq!(decode(&[0, 0, 0]), Err(FrameError::UnknownKind(0)));
            assert_eq!(decode(&[99, 0, 0]), Err(FrameError::UnknownKind(99)));
            // Send without a payload, or shorter than a device id.
            assert_eq!(
                decode(&[1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 1]),
                Err(FrameError::BadLength { kind: 1, length: 8 })
            );
            assert_eq!(
                decode(&[2, 0, 3, 1, 2, 3]),
                Err(FrameError::BadLength { kind: 2, length: 3 })
            );
            // KeepAlive with a body, Refused of the wrong size or reason.
            assert_eq!(
                decode(&[4, 0, 1, 0]),
                Err(FrameError::BadLength { kind: 4, length: 1 })
            );
            assert_eq!(
                decode(&[3, 0, 8, 0, 0, 0, 0, 0, 0, 0, 1]),
                Err(FrameError::BadLength { kind: 3, length: 8 })
            );
            assert_eq!(
                decode(&[3, 0, 9, 0, 0, 0, 0, 0, 0, 0, 1, 7]),
                Err(FrameError::BadReason(7))
            );
            assert!(send(1, 0).encode().is_err());
            assert!(FrameError::UnknownKind(9).to_string().contains('9'));
        }

        fn device(id: u64, role: Role) -> Device {
            Device {
                id: DeviceId(id),
                name: format!("device {id}"),
                public_key: PublicKey::from_bytes([id as u8; 32]),
                vip: Ipv4Addr::new(100, 64, 0, id as u8),
                role,
            }
        }

        #[test]
        fn relaying_follows_who_may_see_whom_both_ways() {
            let pc = device(1, Role::Owner);
            let laptop = device(2, Role::Owner);
            let friend = device(3, Role::guest([(DeviceId(1), [25565])]));
            let other_friend = device(4, Role::guest([(DeviceId(1), [25565])]));
            let empty = device(5, Role::guest([(DeviceId(2), [])]));

            assert!(may_relay(&pc, &laptop) && may_relay(&laptop, &pc));
            // A guest only with the owner devices it has ports on.
            assert!(may_relay(&friend, &pc) && may_relay(&pc, &friend));
            assert!(!may_relay(&friend, &laptop));
            // The laptop sees the friend, but the friend may not see it.
            assert!(!may_relay(&laptop, &friend));
            // Never guest to guest, never to itself, never without ports.
            assert!(!may_relay(&friend, &other_friend));
            assert!(!may_relay(&pc, &pc));
            assert!(!may_relay(&empty, &laptop) && !may_relay(&laptop, &empty));
        }

        #[test]
        fn upgrade_headers() {
            assert!(is_upgrade_request(Some("Upgrade"), Some(UPGRADE)));
            assert!(is_upgrade_request(
                Some("keep-alive, upgrade"),
                Some(" ARCADIA-RELAY/1 ")
            ));
            assert!(!is_upgrade_request(Some("close"), Some(UPGRADE)));
            assert!(!is_upgrade_request(Some("upgrade"), Some("websocket")));
            assert!(!is_upgrade_request(
                Some("upgrade"),
                Some("arcadia-relay/2")
            ));
            assert!(!is_upgrade_request(None, Some(UPGRADE)));
            assert!(!is_upgrade_request(Some("upgrade"), None));
        }
    }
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
        // With evidence of a direct session from outside; older agents
        // send no such field and still parse.
        let evidence = server::DirectEvidence {
            peer: DeviceId(2),
            address: "198.51.100.9:50000".parse().unwrap(),
            handshake_age_secs: 12,
        };
        let with = ep.clone().with_evidence(Some(evidence));
        assert_eq!(
            to_json(&with),
            json!({"endpoint": "203.0.113.7:41641", "direct_outside":
                {"peer": 2, "address": "198.51.100.9:50000", "handshake_age_secs": 12}})
        );
        assert_eq!(
            serde_json::from_value::<EndpointRequest>(to_json(&with)).unwrap(),
            with
        );
        assert_eq!(
            serde_json::from_value::<EndpointRequest>(json!({"endpoint": "203.0.113.7:41641"}))
                .unwrap(),
            ep
        );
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
    fn invite_management_shapes() {
        let guest = CreateInviteRequest {
            role: Role::guest([(PC, [25565])]),
        };
        assert_eq!(
            to_json(&guest),
            json!({"role": {"kind": "guest", "access": [{"device": 1, "ports": [25565]}]}})
        );
        let owner: CreateInviteRequest =
            serde_json::from_value(json!({"role": {"kind": "owner"}})).unwrap();
        assert_eq!(owner.role, Role::Owner);

        let created = CreateInviteResponse {
            id: 7,
            code: "nexus1:secret-part".into(),
            expires_at: 1_700_086_400,
        };
        assert_eq!(
            to_json(&created),
            json!({"id": 7, "code": "nexus1:secret-part", "expires_at": 1_700_086_400})
        );
        assert!(!format!("{created:?}").contains("secret-part"));

        let used = InviteInfo {
            id: 7,
            role: Role::guest([(PC, [25565])]),
            state: InviteState::Used,
            created_at: 1_700_000_000,
            expires_at: 1_700_086_400,
            used_at: Some(1_700_000_100),
            used_by: Some(DeviceId(3)),
            used_by_name: Some("Friend".into()),
            revoked_at: None,
        };
        let list = InvitesResponse {
            invites: vec![used.clone()],
        };
        let value = to_json(&list);
        assert_eq!(value["invites"][0]["state"], "used");
        assert_eq!(value["invites"][0]["used_by"], 3);
        assert_eq!(
            serde_json::from_value::<InvitesResponse>(value).unwrap(),
            list
        );
        // Older or newer coordinators: missing fields and unknown states.
        let bare: InviteInfo = serde_json::from_value(json!({
            "id": 1, "role": {"kind": "owner"}, "state": "paused",
            "created_at": 1, "expires_at": 2
        }))
        .unwrap();
        assert_eq!(bare.state, InviteState::Unknown);
        assert_eq!(bare.used_by, None);

        assert_eq!(path::invite(7), "/v1/invites/7");
        assert_eq!(path::device(DeviceId(3)), "/v1/devices/3");
        assert_eq!(path::device_access(DeviceId(3)), "/v1/devices/3/access");
    }

    #[test]
    fn access_change_shape() {
        let req = SetAccessRequest::new(GuestAccess::from([
            (PC, [25565, 25575].into()),
            (DeviceId(2), [8080].into()),
        ]));
        let value = to_json(&req);
        assert_eq!(
            value,
            json!({"access": [
                {"device": 1, "ports": [25565, 25575]},
                {"device": 2, "ports": [8080]}
            ]})
        );
        assert_eq!(
            serde_json::from_value::<SetAccessRequest>(value).unwrap(),
            req
        );
        // The same device twice merges; missing ports read as none.
        let merged: SetAccessRequest = serde_json::from_value(json!({"access": [
            {"device": 1, "ports": [25565]},
            {"device": 1, "ports": [25566]},
            {"device": 2}
        ]}))
        .unwrap();
        assert_eq!(merged.access[&PC], [25565, 25566].into());
        assert!(merged.access[&DeviceId(2)].is_empty());
        assert!(serde_json::from_value::<SetAccessRequest>(json!({})).is_err());
    }

    #[test]
    fn invite_states() {
        let at = |used, revoked, now| InviteState::at(used, revoked, 100, now);
        assert_eq!(at(false, false, 99), InviteState::Pending);
        assert_eq!(at(false, false, 100), InviteState::Expired);
        assert_eq!(at(false, true, 50), InviteState::Revoked);
        assert_eq!(at(false, true, 500), InviteState::Revoked);
        assert_eq!(at(true, false, 500), InviteState::Used);
        assert_eq!(INVITE_TTL_SECS, 86_400);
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
            ErrorCode::UpgradeRequired,
            ErrorCode::Forbidden,
            ErrorCode::InviteExpired,
            ErrorCode::InviteRevoked,
            ErrorCode::InvalidAccess,
            ErrorCode::NoPublicAddress,
            ErrorCode::LastOwner,
            ErrorCode::RemoveSelf,
            ErrorCode::NotAGuest,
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
        assert_eq!(ErrorCode::UpgradeRequired.status(), 426);
        assert_eq!(ErrorCode::Forbidden.status(), 403);
        assert_eq!(ErrorCode::InviteExpired.as_str(), "invite_expired");
        assert_eq!(ErrorCode::InviteRevoked.as_str(), "invite_revoked");
        assert_eq!(ErrorCode::InviteExpired.status(), 403);
        assert_eq!(ErrorCode::InvalidAccess.status(), 400);
        assert_eq!(ErrorCode::LastOwner.status(), 409);
        assert_eq!(ErrorCode::RemoveSelf.status(), 409);
        assert_eq!(ErrorCode::NotAGuest.status(), 409);
        assert_eq!(ErrorCode::NotAGuest.as_str(), "not_a_guest");
        assert_eq!(ErrorCode::NoPublicAddress.status(), 503);
        let newer: ErrorResponse =
            serde_json::from_value(json!({"error": "rate_limited"})).unwrap();
        assert_eq!(newer.error, ErrorCode::Unknown);
    }
}
