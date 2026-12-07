//! The HTTPS API: routes, handlers and the TLS listener. The wire types
//! and the who-sees-whom rules are [`nexus_core::proto`] (its docs list the
//! paths) and [`nexus_core::permissions`]; request checks are in
//! [`crate::api`], storage in [`crate::store`], the relay in
//! [`crate::relay`]. This file only wires them.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRef, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use axum_server::Handle;
use hyper_util::rt::TokioIo;
use nexus_core::proto::{self, DeviceRecord, ErrorCode};

use crate::api;
use crate::outside::{self, DuckDnsRecord, TcpRecord, UdpRecord, KEY_DUCKDNS, KEY_TCP, KEY_UDP};
use crate::relay::{self, RelayHub, RelayLog};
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

/// What every handler can reach: the store, the relay connections and the
/// ports shown in `/v1/server`.
#[derive(Clone)]
struct AppState {
    store: Arc<Store>,
    relay: Arc<RelayHub>,
    ports: OutsidePorts,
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
    if me.role != nexus_core::device::Role::Owner {
        return Err(ApiError(ErrorCode::Forbidden));
    }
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
/// `/v1/server` shows `ports` until they are checked.
pub fn router(store: Arc<Store>, relay: Arc<RelayHub>, ports: OutsidePorts) -> Router {
    Router::new()
        .route(proto::path::INFO, get(info))
        .route(proto::path::REGISTER, post(register))
        .route(proto::path::PEERS, get(peers))
        .route(proto::path::ENDPOINT, put(set_endpoint))
        .route(proto::path::WHOAMI, get(whoami))
        .route(proto::path::RELAY, get(relay_upgrade))
        .route(proto::path::SERVER, get(server_status))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(AppState {
            store,
            relay,
            ports,
        })
}

/// [`serve_with_log`] without relay log lines.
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
    serve_with_options(listener, store, tls, handle, log, ports)
}

/// [`serve_with_log`] with the ports `/v1/server` shows before the first
/// check (from `coordinator.toml`).
pub fn serve_with_options(
    listener: std::net::TcpListener,
    store: Arc<Store>,
    tls: &TlsMaterial,
    handle: Handle<SocketAddr>,
    log: RelayLog,
    ports: OutsidePorts,
) -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>> + Send + 'static> {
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
    Ok(server.serve(router(store, hub, ports).into_make_service_with_connect_info::<SocketAddr>()))
}
