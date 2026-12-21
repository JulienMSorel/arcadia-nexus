//! Client for the coordinator's HTTPS API (`/v1/...`, see
//! docs/ONBOARDING.md, `nexus-coord`): HTTP/1.1 over rustls (*ring*), one
//! short connection per call, blocking, with timeouts.
//!
//! The coordinator's certificate is self-signed, so there is no CA check:
//! the client accepts exactly the certificate whose SHA-256 fingerprint the
//! invite gave, and nothing else.
//!
//! Requests and answers are the shared `nexus_core::proto` types. serde
//! ignores fields it does not know, so the coordinator may add fields
//! without breaking older agents.
//!
//! The device secret (bearer token) and the invite are sent only in
//! request bodies and headers, never logged, and redacted in `Debug`.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::identity::PublicKey;
use nexus_core::invite::InviteCode;
use nexus_core::proto::{self, ErrorCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde::{Deserialize, Serialize};

/// Time allowed to connect, and for each read or write.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest answer accepted from the coordinator.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// Server name sent when the coordinator address is not a valid DNS name.
/// The certificate is pinned, so the name is informative only.
const FALLBACK_SERVER_NAME: &str = "arcadia-nexus-coordinator";

// ---------------------------------------------------------------- wire types

/// A secret string (device bearer secret, invite token). `Debug` and
/// `Display` never show it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: impl Into<String>) -> Self {
        Secret(text.into())
    }

    /// The secret itself, for the place it is meant to go.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// What the agent keeps from `POST /v1/register`.
#[derive(Debug, Clone)]
pub struct Registration {
    pub device_id: DeviceId,
    pub virtual_ip: Ipv4Addr,
    pub secret: Secret,
}

impl From<proto::RegisterResponse> for Registration {
    fn from(r: proto::RegisterResponse) -> Self {
        Registration {
            device_id: r.device_id,
            virtual_ip: r.virtual_ip,
            secret: Secret(r.secret),
        }
    }
}

// -------------------------------------------------------------------- errors

/// Why a call to the coordinator failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordError {
    /// The coordinator address is not `host:port`.
    BadAddress(String),
    /// The fingerprint is not 32 hex bytes.
    BadFingerprint,
    /// The host name could not be resolved.
    Resolve { host: String, error: String },
    /// No TCP connection (coordinator off, port not forwarded, no network).
    Connect { address: String, error: String },
    /// The server's certificate is not the pinned one.
    WrongCertificate,
    /// Any other TLS failure.
    Tls(String),
    /// The connection broke or timed out during the call.
    Io(String),
    /// The coordinator refused the call: HTTP status and its error code
    /// (`invite_used`, `unauthorized`, ...).
    Refused { status: u16, code: ErrorCode },
    /// The answer was not what the API promises.
    BadResponse(String),
}

impl CoordError {
    /// The coordinator's error code, if it refused the call.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            CoordError::Refused { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for CoordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoordError::BadAddress(a) => write!(f, "not a host:port address: {a}"),
            CoordError::BadFingerprint => write!(f, "not a SHA-256 fingerprint"),
            CoordError::Resolve { host, error } => write!(f, "cannot resolve {host}: {error}"),
            CoordError::Connect { address, error } => {
                write!(f, "cannot connect to {address}: {error}")
            }
            CoordError::WrongCertificate => write!(
                f,
                "the coordinator's certificate does not match the pinned fingerprint"
            ),
            CoordError::Tls(e) => write!(f, "TLS error: {e}"),
            CoordError::Io(e) => write!(f, "connection error: {e}"),
            CoordError::Refused { status, code } => {
                write!(
                    f,
                    "the coordinator refused the call: {code} (HTTP {status})"
                )
            }
            CoordError::BadResponse(e) => write!(f, "unexpected answer: {e}"),
        }
    }
}

impl std::error::Error for CoordError {}

// ------------------------------------------------------------ pure helpers

/// Splits `host:port` (`example.duckdns.org:8443`, `203.0.113.5:8443`,
/// `[2001:db8::1]:8443`). `None` without a non-zero port or a host.
pub fn split_host_port(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    let (host, port) = text.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    let host = match host.strip_prefix('[') {
        Some(inner) => inner.strip_suffix(']')?,
        None if host.contains(':') => return None,
        None => host,
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == '/') {
        return None;
    }
    Some((host.to_string(), port))
}

/// Normalises a fingerprint as a person may type it (any case, with or
/// without `:`, spaces or `-`) to uppercase hex pairs joined by `:`, the
/// way the coordinator prints it. `None` if it is not 32 hex bytes.
pub fn normalize_fingerprint(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .collect();
    if digits.len() != 64 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let upper = digits.to_ascii_uppercase();
    let pairs: Vec<&str> = (0..32).map(|i| &upper[i * 2..i * 2 + 2]).collect();
    Some(pairs.join(":"))
}

/// SHA-256 of a DER certificate in the [`normalize_fingerprint`] format
/// (same as the coordinator's `fingerprint`).
pub fn fingerprint(cert_der: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, cert_der);
    digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// An HTTP/1.1 request with `Connection: close`.
pub fn build_request(
    method: &str,
    host_header: &str,
    path: &str,
    bearer: Option<&Secret>,
    json_body: Option<&[u8]>,
) -> Vec<u8> {
    let body = json_body.unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\
         Accept: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if json_body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    if let Some(secret) = bearer {
        head.push_str("Authorization: Bearer ");
        head.push_str(secret.expose());
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut request = head.into_bytes();
    request.extend_from_slice(body);
    request
}

/// A parsed HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Parses an HTTP/1.1 response from the bytes read so far. `Ok(None)`
/// means "need more bytes"; at `eof` an incomplete response is an error.
/// Handles `Content-Length`, `Transfer-Encoding: chunked` and bodies that
/// end with the connection.
pub fn parse_response(raw: &[u8], eof: bool) -> Result<Option<HttpResponse>, String> {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if eof {
            Err("connection closed before the response headers".into())
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&raw[..head_end]).map_err(|_| "headers are not text")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(format!("not an HTTP/1.x response: {status_line}"));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("no status code: {status_line}"))?;

    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| format!("bad Content-Length: {value}"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        }
    }

    let body = &raw[head_end + 4..];
    if chunked {
        return match decode_chunked(body)? {
            Some(body) => Ok(Some(HttpResponse { status, body })),
            None if eof => Err("connection closed inside a chunked body".into()),
            None => Ok(None),
        };
    }
    match content_length {
        Some(n) if body.len() >= n => Ok(Some(HttpResponse {
            status,
            body: body[..n].to_vec(),
        })),
        Some(_) if eof => Err("connection closed before the end of the body".into()),
        Some(_) => Ok(None),
        None if eof => Ok(Some(HttpResponse {
            status,
            body: body.to_vec(),
        })),
        None => Ok(None),
    }
}

/// Decodes a complete chunked body; `Ok(None)` when more bytes are needed.
fn decode_chunked(mut data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut body = Vec::new();
    loop {
        let Some(line_end) = data.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&data[..line_end]).map_err(|_| "bad chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("bad chunk size: {size_text}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(Some(body));
        }
        if data.len() < size + 2 {
            return Ok(None);
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// Reads the API's error code out of an error body (`{"error": "..."}`).
pub(crate) fn error_code(body: &[u8]) -> ErrorCode {
    serde_json::from_slice::<proto::ErrorResponse>(body)
        .map(|e| e.error)
        .unwrap_or(ErrorCode::Unknown)
}

// -------------------------------------------------------------------- client

/// A coordinator to talk to: its address and pinned certificate.
#[derive(Clone)]
pub struct CoordClient {
    host: String,
    port: u16,
    tls: Arc<ClientConfig>,
    timeout: Duration,
}

impl fmt::Debug for CoordClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoordClient")
            .field("host", &self.host)
            .field("port", &self.port)
            .finish()
    }
}

impl CoordClient {
    /// A client for `coordinator` (`host:port`) that accepts only the
    /// certificate with this SHA-256 `fingerprint`.
    pub fn new(coordinator: &str, fingerprint: &str) -> Result<Self, CoordError> {
        let (host, port) = split_host_port(coordinator)
            .ok_or_else(|| CoordError::BadAddress(coordinator.to_string()))?;
        let expected = normalize_fingerprint(fingerprint).ok_or(CoordError::BadFingerprint)?;
        Ok(CoordClient {
            host,
            port,
            tls: pinned_client_config(expected)?,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// A client for the coordinator an invite code names, pinning the
    /// certificate the code carries.
    pub fn for_code(code: &InviteCode) -> Result<Self, CoordError> {
        Self::new(&code.coordinator(), &code.fingerprint_text())
    }

    /// Changes the connect/read/write timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `host:port` of the coordinator.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Redeems a one-time invite for this device's public key.
    pub fn register(
        &self,
        invite: &Secret,
        public_key: &PublicKey,
        name: &str,
    ) -> Result<Registration, CoordError> {
        let body = proto::RegisterRequest::new(invite.expose(), *public_key, name);
        self.call_json::<proto::RegisterResponse, _>(
            "POST",
            proto::path::REGISTER,
            None,
            Some(&body),
        )
        .map(Registration::from)
    }

    /// The devices this device may see.
    pub fn peers(&self, secret: &Secret) -> Result<proto::PeersResponse, CoordError> {
        self.call_json::<_, ()>("GET", proto::path::PEERS, Some(secret), None)
    }

    /// Reports where this device's WireGuard listens (`ip:port`), with
    /// the evidence of a direct session from outside, if any (see
    /// [`proto::server`]).
    pub fn set_endpoint(
        &self,
        secret: &Secret,
        endpoint: SocketAddr,
        evidence: Option<proto::server::DirectEvidence>,
    ) -> Result<(), CoordError> {
        let body = proto::EndpointRequest::new(endpoint).with_evidence(evidence);
        let json = serde_json::to_vec(&body).map_err(|e| CoordError::BadResponse(e.to_string()))?;
        self.call("PUT", proto::path::ENDPOINT, Some(secret), Some(&json))
            .map(|_| ())
    }

    /// The coordinator host's DuckDNS name, public IP and outside port
    /// checks (`GET /v1/server`). `Ok(None)` when the coordinator does not
    /// answer it: an older coordinator (`not_found`) or this device is a
    /// guest (`forbidden`).
    pub fn server(
        &self,
        secret: &Secret,
    ) -> Result<Option<proto::server::ServerStatus>, CoordError> {
        match self.call_json::<_, ()>("GET", proto::path::SERVER, Some(secret), None) {
            Ok(status) => Ok(Some(status)),
            Err(CoordError::Refused {
                code: ErrorCode::NotFound | ErrorCode::Forbidden,
                ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Creates a one-time invite, valid 24 h (`POST /v1/invites`, owner
    /// devices only: a guest gets `forbidden`). The answer's `code` is the
    /// only copy of the token: show it, never log it.
    pub fn create_invite(
        &self,
        secret: &Secret,
        role: &Role,
    ) -> Result<proto::CreateInviteResponse, CoordError> {
        let body = proto::CreateInviteRequest { role: role.clone() };
        self.call_json("POST", proto::path::INVITES, Some(secret), Some(&body))
    }

    /// Pending invites and those used, expired or revoked in the last week
    /// (`GET /v1/invites`, owner devices only).
    pub fn invites(&self, secret: &Secret) -> Result<proto::InvitesResponse, CoordError> {
        self.call_json::<_, ()>("GET", proto::path::INVITES, Some(secret), None)
    }

    /// Revokes unused invite `id`: its code stops working
    /// (`DELETE /v1/invites/{id}`, owner devices only). A used invite
    /// answers `invite_used`, an unknown one `not_found`.
    pub fn revoke_invite(&self, secret: &Secret, id: u64) -> Result<(), CoordError> {
        self.call("DELETE", &proto::path::invite(id), Some(secret), None)
            .map(|_| ())
    }

    /// Removes device `id` from the network: its secret stops working,
    /// its relay connection is closed and nobody sees it any more
    /// (`DELETE /v1/devices/{id}`, owner devices only). Refused with
    /// `remove_self` for the calling device and `last_owner` for the last
    /// owner device.
    pub fn remove_device(&self, secret: &Secret, id: DeviceId) -> Result<(), CoordError> {
        self.call("DELETE", &proto::path::device(id), Some(secret), None)
            .map(|_| ())
    }

    /// Replaces the ports guest device `id` may reach, per owner device
    /// (`PUT /v1/devices/{id}/access`, owner devices only: a guest gets
    /// `forbidden`). Every device picks it up at its next sync. Refused
    /// with `not_found` (no such device), `not_a_guest` (an owner device)
    /// or `invalid_access` (no port at all, port 0, more than 32 on one
    /// device, an unknown or guest device in `access`).
    pub fn set_guest_access(
        &self,
        secret: &Secret,
        id: DeviceId,
        access: &GuestAccess,
    ) -> Result<(), CoordError> {
        let body = proto::SetAccessRequest::new(access.clone());
        let json = serde_json::to_vec(&body).map_err(|e| CoordError::BadResponse(e.to_string()))?;
        self.call(
            "PUT",
            &proto::path::device_access(id),
            Some(secret),
            Some(&json),
        )
        .map(|_| ())
    }

    /// This device's address as the coordinator sees it.
    pub fn whoami(&self, secret: &Secret) -> Result<proto::WhoAmIResponse, CoordError> {
        self.call_json::<_, ()>("GET", proto::path::WHOAMI, Some(secret), None)
    }

    /// `GET /v1/info`: is a coordinator answering, and which one?
    pub fn info(&self) -> Result<proto::InfoResponse, CoordError> {
        self.call_json::<_, ()>("GET", proto::path::INFO, None, None)
    }

    fn call_json<T: serde::de::DeserializeOwned, B: Serialize>(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&Secret>,
        body: Option<&B>,
    ) -> Result<T, CoordError> {
        let json = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| CoordError::BadResponse(e.to_string()))?;
        let answer = self.call(method, path, bearer, json.as_deref())?;
        serde_json::from_slice(&answer).map_err(|e| CoordError::BadResponse(e.to_string()))
    }

    /// One request on a fresh TLS connection; the body of a 2xx answer.
    fn call(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&Secret>,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, CoordError> {
        let mut stream = self.connect_tls()?;
        let request = build_request(method, &self.address(), path, bearer, body);
        stream
            .write_all(&request)
            .and_then(|_| stream.flush())
            .map_err(io_error)?;

        let mut raw = Vec::new();
        let mut chunk = [0u8; 8192];
        let response = loop {
            let eof = match stream.read(&mut chunk) {
                Ok(0) => true,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.len() > MAX_RESPONSE {
                        return Err(CoordError::BadResponse("answer too large".into()));
                    }
                    false
                }
                // The server may close without a TLS close_notify.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => true,
                Err(e) => return Err(io_error(e)),
            };
            match parse_response(&raw, eof).map_err(CoordError::BadResponse)? {
                Some(response) => break response,
                None if eof => return Err(CoordError::BadResponse("empty answer".into())),
                None => {}
            }
        };
        if (200..300).contains(&response.status) {
            Ok(response.body)
        } else {
            Err(CoordError::Refused {
                status: response.status,
                code: error_code(&response.body),
            })
        }
    }

    /// A TLS connection to the coordinator that accepts only the pinned
    /// certificate (the handshake runs on the first read or write). The
    /// socket has the client's read and write timeouts.
    pub(crate) fn connect_tls(
        &self,
    ) -> Result<StreamOwned<ClientConnection, TcpStream>, CoordError> {
        let tcp = self.connect()?;
        let server_name = ServerName::try_from(self.host.clone())
            .unwrap_or_else(|_| ServerName::try_from(FALLBACK_SERVER_NAME).expect("valid name"));
        let conn = ClientConnection::new(self.tls.clone(), server_name)
            .map_err(|e| CoordError::Tls(e.to_string()))?;
        Ok(StreamOwned::new(conn, tcp))
    }

    fn connect(&self) -> Result<TcpStream, CoordError> {
        let address = self.address();
        let addrs: Vec<SocketAddr> = match self.host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, self.port)],
            Err(_) => (self.host.as_str(), self.port)
                .to_socket_addrs()
                .map_err(|e| CoordError::Resolve {
                    host: self.host.clone(),
                    error: e.to_string(),
                })?
                .collect(),
        };
        let mut last = String::from("no address");
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, self.timeout) {
                Ok(tcp) => {
                    let _ = tcp.set_read_timeout(Some(self.timeout));
                    let _ = tcp.set_write_timeout(Some(self.timeout));
                    let _ = tcp.set_nodelay(true);
                    return Ok(tcp);
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(CoordError::Connect {
            address,
            error: last,
        })
    }
}

/// Maps an I/O error from the TLS stream, telling a wrong certificate apart.
pub(crate) fn io_error(e: std::io::Error) -> CoordError {
    if let Some(tls) = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        return match tls {
            rustls::Error::InvalidCertificate(_) => CoordError::WrongCertificate,
            other => CoordError::Tls(other.to_string()),
        };
    }
    CoordError::Io(e.to_string())
}

/// The *ring* provider. rustls deprecates it only because it has no
/// post-quantum key exchange; the alternative (aws-lc-rs) carries
/// OpenSSL-licensed code that is outside the licences this repo accepts.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// TLS client config that accepts only the certificate with the
/// `expected` fingerprint (already normalised).
fn pinned_client_config(expected: String) -> Result<Arc<ClientConfig>, CoordError> {
    let provider = provider();
    let verifier = Arc::new(PinnedCert {
        expected,
        provider: provider.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| CoordError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Accepts exactly one certificate, by fingerprint, and still checks that
/// the server proves it holds the matching private key.
#[derive(Debug)]
struct PinnedCert {
    expected: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_host_and_port() {
        assert_eq!(
            split_host_port("example.duckdns.org:8443"),
            Some(("example.duckdns.org".into(), 8443))
        );
        assert_eq!(
            split_host_port(" 203.0.113.5:8443 "),
            Some(("203.0.113.5".into(), 8443))
        );
        assert_eq!(
            split_host_port("[2001:db8::1]:8443"),
            Some(("2001:db8::1".into(), 8443))
        );
        for bad in [
            "example.duckdns.org",
            "example.duckdns.org:0",
            ":8443",
            "2001:db8::1:8443",
            "host:port",
            "https://example.duckdns.org:8443",
            "a b:1",
            "[::1:8443",
        ] {
            assert_eq!(split_host_port(bad), None, "{bad}");
        }
    }

    #[test]
    fn fingerprints_are_normalised_like_the_coordinator_prints_them() {
        let lower = "ab".repeat(32);
        let expected = vec!["AB"; 32].join(":");
        assert_eq!(normalize_fingerprint(&lower), Some(expected.clone()));
        assert_eq!(normalize_fingerprint(&expected), Some(expected.clone()));
        assert_eq!(
            normalize_fingerprint(&expected.replace(':', " ").to_lowercase()),
            Some(expected)
        );
        assert_eq!(normalize_fingerprint("AB:CD"), None);
        assert_eq!(normalize_fingerprint(&"zz".repeat(32)), None);
    }

    #[test]
    fn fingerprint_is_sha256_in_hex_pairs() {
        // SHA-256 of the empty input.
        assert_eq!(
            fingerprint(b""),
            "E3:B0:C4:42:98:FC:1C:14:9A:FB:F4:C8:99:6F:B9:24:\
             27:AE:41:E4:64:9B:93:4C:A4:95:99:1B:78:52:B8:55"
        );
    }

    #[test]
    fn client_needs_an_address_and_a_fingerprint() {
        let fp = "ab".repeat(32);
        assert_eq!(
            CoordClient::new("example.duckdns.org", &fp).unwrap_err(),
            CoordError::BadAddress("example.duckdns.org".into())
        );
        assert_eq!(
            CoordClient::new("example.duckdns.org:8443", "nope").unwrap_err(),
            CoordError::BadFingerprint
        );
        let client = CoordClient::new("example.duckdns.org:8443", &fp).unwrap();
        assert_eq!(client.address(), "example.duckdns.org:8443");
        let v6 = CoordClient::new("[2001:db8::1]:8443", &fp).unwrap();
        assert_eq!(v6.address(), "[2001:db8::1]:8443");
    }

    #[test]
    fn requests_carry_the_bearer_and_the_body() {
        let secret = Secret::new("s3cret");
        let req = build_request(
            "PUT",
            "example.duckdns.org:8443",
            "/v1/endpoint",
            Some(&secret),
            Some(br#"{"endpoint":"203.0.113.5:41641"}"#),
        );
        let text = String::from_utf8(req).unwrap();
        assert!(text.starts_with("PUT /v1/endpoint HTTP/1.1\r\n"));
        assert!(text.contains("Host: example.duckdns.org:8443\r\n"));
        assert!(text.contains("Authorization: Bearer s3cret\r\n"));
        assert!(text.contains("Content-Length: 32\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"endpoint\":\"203.0.113.5:41641\"}"));

        let get = String::from_utf8(build_request("GET", "h:1", "/v1/info", None, None)).unwrap();
        assert!(get.contains("Content-Length: 0\r\n"));
        assert!(!get.contains("Authorization"));
        assert!(!get.contains("Content-Type"));
    }

    #[test]
    fn secrets_never_print() {
        let s = Secret::new("do-not-show");
        assert_eq!(format!("{s:?}"), "Secret(<redacted>)");
        let answer: proto::RegisterResponse = serde_json::from_str(
            r#"{"device_id":3,"virtual_ip":"100.64.0.3","role":{"kind":"owner"},
                "secret":"do-not-show","new_field":1}"#,
        )
        .unwrap();
        let reg = Registration::from(answer);
        assert!(!format!("{reg:?}").contains("do-not-show"));
        assert_eq!(reg.secret.expose(), "do-not-show");
        assert_eq!(reg.device_id, DeviceId(3));
    }

    #[test]
    fn parses_content_length_responses() {
        let raw =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(
            parse_response(raw, false),
            Ok(Some(HttpResponse {
                status: 200,
                body: b"{}".to_vec()
            }))
        );
        assert_eq!(parse_response(&raw[..raw.len() - 1], false), Ok(None));
        assert!(parse_response(&raw[..raw.len() - 1], true).is_err());
        assert_eq!(parse_response(b"HTTP/1.1 204 No", false), Ok(None));
        let empty = b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\n\r\n";
        assert_eq!(parse_response(empty, false).unwrap().unwrap().status, 204);
    }

    #[test]
    fn parses_chunked_and_close_delimited_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3;x=y\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(raw, false).unwrap().unwrap().body,
            b"{\"a\":1}".to_vec()
        );
        assert_eq!(parse_response(&raw[..raw.len() - 5], false), Ok(None));
        assert!(parse_response(&raw[..raw.len() - 5], true).is_err());

        let raw = b"HTTP/1.0 403 Forbidden\r\n\r\n{\"error\":\"invite_used\"}";
        assert_eq!(parse_response(raw, false), Ok(None));
        let r = parse_response(raw, true).unwrap().unwrap();
        assert_eq!(r.status, 403);
        assert_eq!(error_code(&r.body), ErrorCode::InviteUsed);
        assert_eq!(error_code(br#"{"error":"brand_new"}"#), ErrorCode::Unknown);
        assert_eq!(error_code(b"<html>"), ErrorCode::Unknown);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_response(b"SSH-2.0-OpenSSH\r\n\r\n", true).is_err());
        assert!(parse_response(b"HTTP/1.1 abc\r\n\r\n", true).is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n", true).is_err());
        assert!(parse_response(b"", true).is_err());
    }

    #[test]
    fn peers_tolerate_unknown_and_missing_fields() {
        let k = |n: u8| PublicKey::from_bytes([n; 32]).to_base64();
        let json = format!(
            r#"{{
            "me": {{"device_id": 1, "name": "PC", "public_key": "{}", "virtual_ip": "100.64.0.1",
                   "role": {{"kind": "owner"}}}},
            "peers": [
                {{"device_id": 2, "name": "Laptop", "public_key": "{}", "virtual_ip": "100.64.0.2",
                 "role": {{"kind": "owner"}}, "reach": {{"kind": "all"}},
                 "endpoint": "203.0.113.7:41641", "endpoint_updated": 5,
                 "something_new": {{"x": 1}}}},
                {{"device_id": 3, "name": "Phone", "public_key": "{}", "virtual_ip": "100.64.0.3",
                 "role": {{"kind": "owner"}}, "reach": {{"kind": "all"}}, "endpoint": null}}
            ],
            "extra": true
        }}"#,
            k(1),
            k(2),
            k(3)
        );
        let answer: proto::PeersResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(answer.peers.len(), 2);
        assert_eq!(
            answer.peers[0].device.endpoint,
            Some("203.0.113.7:41641".parse().unwrap())
        );
        assert_eq!(answer.peers[1].device.endpoint, None);
        let who: proto::WhoAmIResponse =
            serde_json::from_str(r#"{"device_id":2,"address":"203.0.113.7:50123","x":0}"#).unwrap();
        assert_eq!(who.address, "203.0.113.7:50123".parse().unwrap());
    }

    /// The invite and device management calls against the real
    /// coordinator on 127.0.0.1 (nexus-coord is a dev-dependency).
    mod live {
        use super::*;
        use nexus_coord::store::Store;
        use nexus_coord::{cli, server, tls};
        use nexus_core::identity::PrivateKey;
        use nexus_core::proto::InviteState;

        struct Coordinator {
            addr: SocketAddr,
            fingerprint: String,
            store: Arc<Store>,
            handle: axum_server::Handle<SocketAddr>,
            _runtime: tokio::runtime::Runtime,
            _dir: tempfile::TempDir,
        }

        impl Drop for Coordinator {
            fn drop(&mut self) {
                self.handle.shutdown();
            }
        }

        fn start() -> Coordinator {
            let dir = tempfile::tempdir().unwrap();
            let material = tls::load_or_create(dir.path()).unwrap();
            let store = Arc::new(Store::open(&dir.path().join(cli::DB_FILE)).unwrap());
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = axum_server::Handle::new();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            {
                let _guard = runtime.enter();
                let serving =
                    server::serve(listener, store.clone(), &material, handle.clone()).unwrap();
                runtime.spawn(serving);
            }
            Coordinator {
                addr,
                fingerprint: material.fingerprint,
                store,
                handle,
                _runtime: runtime,
                _dir: dir,
            }
        }

        fn join(client: &CoordClient, invite: &str, name: &str) -> Registration {
            let key = PrivateKey::generate().public_key();
            client.register(&Secret::new(invite), &key, name).unwrap()
        }

        fn refused(result: Result<impl fmt::Debug, CoordError>) -> ErrorCode {
            result.unwrap_err().code().unwrap()
        }

        #[test]
        fn owners_create_list_and_revoke_invites_and_remove_devices() {
            let coord = start();
            let client = CoordClient::new(&coord.addr.to_string(), &coord.fingerprint).unwrap();
            let pc = join(
                &client,
                &coord.store.create_invite(&Role::Owner).unwrap(),
                "PC",
            );

            // A guest invite; the friend's client comes from the code alone.
            let role = Role::guest([(pc.device_id, [25565])]);
            let created = client.create_invite(&pc.secret, &role).unwrap();
            assert!(!format!("{created:?}").contains(&created.code));
            let code = InviteCode::parse(&created.code).unwrap();
            let friend_client = CoordClient::for_code(&code).unwrap();
            assert_eq!(friend_client.address(), client.address());
            let friend = join(&friend_client, &code.token_text(), "Friend");

            // Listed as used by the friend; a second one pending, then
            // revoked.
            let second = client.create_invite(&pc.secret, &Role::Owner).unwrap();
            let list = client.invites(&pc.secret).unwrap().invites;
            let used = list.iter().find(|i| i.id == created.id).unwrap();
            assert_eq!(used.state, InviteState::Used);
            assert_eq!(used.used_by, Some(friend.device_id));
            assert_eq!(used.role, role);
            let pending = list.iter().find(|i| i.id == second.id).unwrap();
            assert_eq!(pending.state, InviteState::Pending);
            assert_eq!(pending.expires_at, second.expires_at);
            client.revoke_invite(&pc.secret, second.id).unwrap();
            let token = InviteCode::parse(&second.code).unwrap().token_text();
            let key = PrivateKey::generate().public_key();
            assert_eq!(
                refused(client.register(&Secret::new(token), &key, "Late")),
                ErrorCode::InviteRevoked
            );
            assert_eq!(
                refused(client.revoke_invite(&pc.secret, created.id)),
                ErrorCode::InviteUsed
            );
            assert_eq!(
                refused(client.revoke_invite(&pc.secret, 999)),
                ErrorCode::NotFound
            );

            // A guest may do none of it.
            assert_eq!(
                refused(client.create_invite(&friend.secret, &Role::Owner)),
                ErrorCode::Forbidden
            );
            assert_eq!(
                refused(client.invites(&friend.secret)),
                ErrorCode::Forbidden
            );
            assert_eq!(
                refused(client.remove_device(&friend.secret, pc.device_id)),
                ErrorCode::Forbidden
            );
            let more = GuestAccess::from([(pc.device_id, [25565, 25575].into())]);
            assert_eq!(
                refused(client.set_guest_access(&friend.secret, friend.device_id, &more)),
                ErrorCode::Forbidden
            );

            // Changing the friend's ports: its next peers answer shows
            // them; owner devices, unknown ids and no ports are refused.
            client
                .set_guest_access(&pc.secret, friend.device_id, &more)
                .unwrap();
            let answer = client.peers(&friend.secret).unwrap();
            assert_eq!(
                answer.peers[0].reach,
                proto::Reach::Ports {
                    ports: [25565, 25575].into()
                }
            );
            assert_eq!(
                refused(client.set_guest_access(&pc.secret, pc.device_id, &more)),
                ErrorCode::NotAGuest
            );
            assert_eq!(
                refused(client.set_guest_access(&pc.secret, DeviceId(99), &more)),
                ErrorCode::NotFound
            );
            assert_eq!(
                refused(client.set_guest_access(&pc.secret, friend.device_id, &GuestAccess::new())),
                ErrorCode::InvalidAccess
            );

            // Removing: not oneself; the friend goes and its secret dies.
            assert_eq!(
                refused(client.remove_device(&pc.secret, pc.device_id)),
                ErrorCode::RemoveSelf
            );
            client.remove_device(&pc.secret, friend.device_id).unwrap();
            assert!(client.peers(&pc.secret).unwrap().peers.is_empty());
            assert_eq!(
                refused(client.peers(&friend.secret)),
                ErrorCode::Unauthorized
            );
            assert_eq!(
                refused(client.remove_device(&pc.secret, friend.device_id)),
                ErrorCode::NotFound
            );
        }
    }

    #[test]
    fn refused_calls_keep_their_code() {
        let e = CoordError::Refused {
            status: 403,
            code: ErrorCode::InviteUsed,
        };
        assert_eq!(e.code(), Some(ErrorCode::InviteUsed));
        assert!(e.to_string().contains("invite_used"));
        assert_eq!(CoordError::WrongCertificate.code(), None);
    }
}
