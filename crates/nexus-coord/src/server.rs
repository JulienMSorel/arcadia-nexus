//! The HTTPS API: routes, handlers and the TLS listener. The wire types
//! and the who-sees-whom rules are [`nexus_core::proto`] (its docs list the
//! paths) and [`nexus_core::permissions`]; request checks are in
//! [`crate::api`], storage in [`crate::store`], the relay in
//! [`crate::relay`]. This file only wires them.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, FromRef, FromRequestParts, Path, Request, State,
};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use axum_server::Handle;
use hyper_util::rt::TokioIo;
use nexus_core::device::DeviceId;
use nexus_core::invite::InviteCode;
use nexus_core::proto::{self, DeviceRecord, ErrorCode};

use crate::api;
use crate::outside::{self, DuckDnsRecord, TcpRecord, UdpRecord, KEY_DUCKDNS, KEY_TCP, KEY_UDP};
use crate::relay::{self, RelayHub, RelayLog};
use crate::settings;
use crate::store::{Store, StoreError};
use crate::tls::{self, TlsMaterial};
use crate::token;

/// Largest request body accepted.
const BODY_LIMIT: usize = 16 * 1024;
/// Time a client gets for the TLS handshake and for its first request.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// The ports `GET /v1/server` shows before anything was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutsidePorts {
    /// TCP port checked from outside (API and relay).
    pub tcp: u16,
    /// UDP WireGuard port of the host's agent.
    pub udp: u16,
}

impl OutsidePorts {
    /// TCP = the port the listener is bound to, UDP = 41641.
    pub fn for_listener(listener: &std::net::TcpListener) -> Self {
        Self {
            tcp: listener.local_addr().map_or(8443, |a| a.port()),
            udp: nexus_core::config::DEFAULT_WIREGUARD_PORT,
        }
    }
}

/// Where `POST /v1/invites` takes the coordinator address that the codes
/// carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteAddress {
    /// `public_address` in `coordinator.toml`, else the DuckDNS name and
    /// the API port, read from this data folder at each call (so
    /// `address set` needs no restart). What `serve` uses.
    DataDir(PathBuf),
    /// Always this `host:port`.
    Fixed(String),
    /// Unknown: creating an invite answers `no_public_address`.
    Unknown,
}

impl InviteAddress {
    /// The listener's own address, unless it listens on every interface
    /// (then nobody knows which one devices reach).
    pub fn for_listener(listener: &std::net::TcpListener) -> Self {
        match listener.local_addr() {
            Ok(addr) if !addr.ip().is_unspecified() => InviteAddress::Fixed(addr.to_string()),
            _ => InviteAddress::Unknown,
        }
    }
}

/// What the invite API needs besides the store.
#[derive(Debug, Clone)]
pub struct InviteSettings {
    /// SHA-256 of the coordinator's certificate, `AB:CD:...`.
    pub fingerprint: String,
    pub address: InviteAddress,
}

/// What every handler can reach: the store, the relay connections, the
/// ports shown in `/v1/server` and what invite codes carry.
#[derive(Clone)]
struct AppState {
    store: Arc<Store>,
    relay: Arc<RelayHub>,
    ports: OutsidePorts,
    invites: Arc<InviteSettings>,
}

impl FromRef<AppState> for Arc<Store> {
    fn from_ref(state: &AppState) -> Self {
        state.store.clone()
    }
}

/// A refused request: its [`ErrorCode`], answered as
/// `{"error": "<code>"}` with the matching HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiError(pub ErrorCode);

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        ApiError(code)
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        ApiError(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(proto::ErrorResponse { error: self.0 })).into_response()
    }
}

/// Runs `f` on the blocking pool so SQLite never stalls the async workers.
async fn db<T, F>(store: &Arc<Store>, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
{
    let store = store.clone();
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|_| ApiError(ErrorCode::Internal))?
        .map_err(ApiError::from)
}

/// The calling device, from `Authorization: Bearer <secret>`.
struct Caller(DeviceRecord);

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let secret = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(token::parse_bearer)
            .ok_or(ApiError(ErrorCode::Unauthorized))?
            .to_string();
        db(&state.store, move |s| s.authenticate(&secret))
            .await?
            .map(Caller)
            .ok_or(ApiError(ErrorCode::Unauthorized))
    }
}

async fn info() -> Json<proto::InfoResponse> {
    Json(proto::InfoResponse {
        service: proto::SERVICE.into(),
        version: nexus_core::version().into(),
        api: proto::API_VERSION,
    })
}

async fn register(
    State(store): State<Arc<Store>>,
    body: Result<Json<proto::RegisterRequest>, JsonRejection>,
) -> Result<Json<proto::RegisterResponse>, ApiError> {
    let Json(req) = body.map_err(|_| ApiError(ErrorCode::BadJson))?;
    let invite = req.invite.trim().to_string();
    if !token::is_well_formed(&invite) {
        return Err(ApiError(ErrorCode::InvalidInvite));
    }
    let public_key = req.parse_public_key()?;
    let name = api::validate_name(&req.name)?;
    let reg = db(&store, move |s| s.register(&invite, &public_key, &name)).await?;
    Ok(Json(proto::RegisterResponse {
        device_id: reg.device_id,
        virtual_ip: reg.virtual_ip,
        role: reg.role,
        secret: reg.secret,
    }))
}

async fn peers(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
) -> Result<Json<proto::PeersResponse>, ApiError> {
    let all = db(&store, |s| s.devices()).await?;
    Ok(Json(proto::PeersResponse::for_device(&me, &all)))
}

/// `PUT /v1/endpoint`. Evidence of a direct session from outside
/// (`direct_outside`) is kept when [`outside::accept_evidence`] allows it
/// (an owner device on the coordinator's host); otherwise it is ignored,
/// never an error.
async fn set_endpoint(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
    ConnectInfo(source): ConnectInfo<SocketAddr>,
    body: Result<Json<proto::EndpointRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(req) = body.map_err(|_| ApiError(ErrorCode::BadJson))?;
    let endpoint = api::validate_endpoint(&req.endpoint)?;
    let source = api::canonical_addr(source).ip();
    db(&store, move |s| {
        s.set_endpoint(me.device_id, endpoint)?;
        if let Some(evidence) = req.direct_outside {
            let duck = s.server_record::<DuckDnsRecord>(KEY_DUCKDNS)?;
            let tcp = s.server_record::<TcpRecord>(KEY_TCP)?;
            let public_ip = outside::public_ip(duck.as_ref(), tcp.as_ref());
            let devices = s.devices()?;
            let now = unix_now();
            if let Some(record) =
                outside::accept_evidence(&me, source, endpoint, public_ip, &evidence, &devices, now)
            {
                s.set_server_record(KEY_UDP, &record)?;
            }
        }
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/server`: DuckDNS name, public IP and the outside port checks.
/// Owner devices only: a guest gets `forbidden` (403).
async fn server_status(
    State(state): State<AppState>,
    Caller(me): Caller,
) -> Result<Json<proto::server::ServerStatus>, ApiError> {
    owner_only(&me)?;
    let ports = state.ports;
    let status = db(&state.store, move |s| {
        let duck = s.server_record::<DuckDnsRecord>(KEY_DUCKDNS)?;
        let tcp = s.server_record::<TcpRecord>(KEY_TCP)?;
        let udp = s.server_record::<UdpRecord>(KEY_UDP)?;
        Ok(outside::server_status(
            duck.as_ref(),
            tcp.as_ref(),
            udp.as_ref(),
            ports.tcp,
            ports.udp,
            unix_now(),
        ))
    })
    .await?;
    Ok(Json(status))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Owner devices only: a guest gets `forbidden` (403).
fn owner_only(me: &DeviceRecord) -> Result<(), ApiError> {
    if me.role.is_owner() {
        Ok(())
    } else {
        Err(ApiError(ErrorCode::Forbidden))
    }
}

/// The address invite codes carry right now, or `no_public_address`.
async fn invite_address(state: &AppState) -> Result<String, ApiError> {
    let missing = ApiError(ErrorCode::NoPublicAddress);
    match &state.invites.address {
        InviteAddress::Fixed(address) => settings::normalize_address(address).ok_or(missing),
        InviteAddress::Unknown => Err(missing),
        InviteAddress::DataDir(dir) => {
            let (dir, port) = (dir.clone(), state.ports.tcp);
            let found =
                tokio::task::spawn_blocking(move || settings::load_invite_address(&dir, port))
                    .await;
            match found {
                Ok(Ok(Ok((address, _)))) => Ok(address),
                _ => Err(missing),
            }
        }
    }
}

/// `POST /v1/invites` (owners): a one-time invite, valid 24 h, as a code.
async fn create_invite(
    State(state): State<AppState>,
    Caller(me): Caller,
    body: Result<Json<proto::CreateInviteRequest>, JsonRejection>,
) -> Result<Json<proto::CreateInviteResponse>, ApiError> {
    owner_only(&me)?;
    let Json(req) = body.map_err(|_| ApiError(ErrorCode::BadJson))?;
    api::check_invite_role(&req.role)?;
    // Before the invite exists: no code, no invite.
    let address = invite_address(&state).await?;
    let role = req.role;
    let now = unix_now();
    let created = db(&state.store, move |s| s.new_invite(&role, now)).await?;
    let code = InviteCode::new(&address, &state.invites.fingerprint, &created.token)
        .map_err(|_| ApiError(ErrorCode::Internal))?;
    Ok(Json(proto::CreateInviteResponse {
        id: created.id,
        code: code.encode(),
        expires_at: created.expires_at,
    }))
}

/// `GET /v1/invites` (owners): pending invites and recent history.
async fn list_invites(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
) -> Result<Json<proto::InvitesResponse>, ApiError> {
    owner_only(&me)?;
    let invites = db(&store, |s| s.invites(unix_now())).await?;
    Ok(Json(proto::InvitesResponse { invites }))
}

/// `DELETE /v1/invites/{id}` (owners): the code stops working.
async fn revoke_invite(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    owner_only(&me)?;
    let Path(id) = id.map_err(|_| ApiError(ErrorCode::NotFound))?;
    db(&store, move |s| s.revoke_invite(id, unix_now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/devices/{id}` (owners): the device's secret stops working,
/// its relay connection is closed and it leaves every peers list. Not
/// the caller itself, not the last owner device.
async fn remove_device(
    State(state): State<AppState>,
    Caller(me): Caller,
    id: Result<Path<u64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    owner_only(&me)?;
    let Path(id) = id.map_err(|_| ApiError(ErrorCode::NotFound))?;
    let id = DeviceId(id);
    let by = me.device_id;
    db(&state.store, move |s| s.remove_device(id, Some(by))).await?;
    state.relay.disconnect(id);
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /v1/devices/{id}/access` (owners): replaces the ports guest `id`
/// may reach, per owner device. Every device sees it at its next sync
/// (peers list and guest port filter); the relay follows within its
/// policy refresh (30 s).
async fn set_device_access(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
    id: Result<Path<u64>, PathRejection>,
    body: Result<Json<proto::SetAccessRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    owner_only(&me)?;
    let Path(id) = id.map_err(|_| ApiError(ErrorCode::NotFound))?;
    let Json(req) = body.map_err(|_| ApiError(ErrorCode::BadJson))?;
    api::check_guest_access(&req.access)?;
    let id = DeviceId(id);
    db(&store, move |s| s.set_guest_access(id, &req.access)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn whoami(
    Caller(me): Caller,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Json<proto::WhoAmIResponse> {
    Json(proto::WhoAmIResponse {
        device_id: me.device_id,
        address: api::canonical_addr(addr),
    })
}

/// True when the headers ask for the relay protocol.
fn wants_relay(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    proto::relay::is_upgrade_request(text(header::CONNECTION), text(header::UPGRADE))
}

/// `GET /v1/relay`: upgrades the connection to relay frames
/// ([`proto::relay`]) and serves it on its own task.
async fn relay_upgrade(
    State(state): State<AppState>,
    Caller(me): Caller,
    req: Request,
) -> Response {
    if !wants_relay(req.headers()) {
        return ApiError(ErrorCode::UpgradeRequired).into_response();
    }
    let on_upgrade = hyper::upgrade::on(req);
    let (hub, store) = (state.relay.clone(), state.store.clone());
    tokio::spawn(async move {
        if let Ok(upgraded) = on_upgrade.await {
            relay::run_connection(hub, store, me, TokioIo::new(upgraded)).await;
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, proto::relay::UPGRADE)
        .body(Body::empty())
        .unwrap_or_else(|_| ApiError(ErrorCode::Internal).into_response())
}

async fn not_found() -> ApiError {
    ApiError(ErrorCode::NotFound)
}

/// The API routes over `store`, with relay connections kept in `relay`;
/// `/v1/server` shows `ports` until they are checked; invite codes carry
/// what `invites` says.
pub fn router(
    store: Arc<Store>,
    relay: Arc<RelayHub>,
    ports: OutsidePorts,
    invites: InviteSettings,
) -> Router {
    Router::new()
        .route(proto::path::INFO, get(info))
        .route(proto::path::REGISTER, post(register))
        .route(proto::path::PEERS, get(peers))
        .route(proto::path::ENDPOINT, put(set_endpoint))
        .route(proto::path::WHOAMI, get(whoami))
        .route(proto::path::RELAY, get(relay_upgrade))
        .route(proto::path::SERVER, get(server_status))
        .route(proto::path::INVITES, get(list_invites).post(create_invite))
        .route(proto::path::INVITE, delete(revoke_invite))
        .route(proto::path::DEVICE, delete(remove_device))
        .route(proto::path::DEVICE_ACCESS, put(set_device_access))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(AppState {
            store,
            relay,
            ports,
            invites: Arc::new(invites),
        })
}

/// [`serve_with_log`] without relay log lines. Invite codes carry the
/// listener's address ([`InviteAddress::for_listener`]).
pub fn serve(
    listener: std::net::TcpListener,
    store: Arc<Store>,
    tls: &TlsMaterial,
    handle: Handle<SocketAddr>,
) -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>> + Send + 'static> {
    serve_with_log(listener, store, tls, handle, relay::quiet_log())
}

/// Prepares the API and the relay with TLS on an already bound `listener`
/// (must be called inside a Tokio runtime); relay connections and
/// refusals go to `log`. Setup errors come back at once; the returned
/// future serves until `handle` shuts it down.
pub fn serve_with_log(
    listener: std::net::TcpListener,
    store: Arc<Store>,
    tls: &TlsMaterial,
    handle: Handle<SocketAddr>,
    log: RelayLog,
) -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>> + Send + 'static> {
    let ports = OutsidePorts::for_listener(&listener);
    let address = InviteAddress::for_listener(&listener);
    serve_with_options(listener, store, tls, handle, log, ports, address)
}

/// [`serve_with_log`] with the ports `/v1/server` shows before the first
/// check (from `coordinator.toml`) and where invite codes take the
/// coordinator's address from.
pub fn serve_with_options(
    listener: std::net::TcpListener,
    store: Arc<Store>,
    tls: &TlsMaterial,
    handle: Handle<SocketAddr>,
    log: RelayLog,
    ports: OutsidePorts,
    address: InviteAddress,
) -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>> + Send + 'static> {
    let invites = InviteSettings {
        fingerprint: tls.fingerprint.clone(),
        address,
    };
    let config = RustlsConfig::from_config(tls::server_config(tls)?);
    let acceptor = RustlsAcceptor::new(config).handshake_timeout(CLIENT_TIMEOUT);
    let mut server = axum_server::from_tcp(listener)?
        .acceptor(acceptor)
        .handle(handle)
        .first_request_timeout(CLIENT_TIMEOUT);
    // HTTP/1.1 only, but with upgrades for the relay: axum-server's own
    // `http1_only()` would turn upgrades off.
    let builder = std::mem::take(server.http_builder());
    *server.http_builder() = builder.http1_only();
    server
        .http_builder()
        .http1()
        .header_read_timeout(CLIENT_TIMEOUT);
    let hub = Arc::new(RelayHub::new(log));
    Ok(server.serve(
        router(store, hub, ports, invites).into_make_service_with_connect_info::<SocketAddr>(),
    ))
}
