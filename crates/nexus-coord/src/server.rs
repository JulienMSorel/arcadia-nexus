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
use crate::relay::{self, RelayHub, RelayLog};
use crate::store::{Store, StoreError};
use crate::tls::{self, TlsMaterial};
use crate::token;

/// Largest request body accepted.
const BODY_LIMIT: usize = 16 * 1024;
/// Time a client gets for the TLS handshake and for its first request.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// What every handler can reach: the store and the relay connections.
#[derive(Clone)]
struct AppState {
    store: Arc<Store>,
    relay: Arc<RelayHub>,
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

async fn set_endpoint(
    State(store): State<Arc<Store>>,
    Caller(me): Caller,
    body: Result<Json<proto::EndpointRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(req) = body.map_err(|_| ApiError(ErrorCode::BadJson))?;
    let endpoint = api::validate_endpoint(&req.endpoint)?;
    db(&store, move |s| s.set_endpoint(me.device_id, endpoint)).await?;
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

/// The API routes over `store`, with relay connections kept in `relay`.
pub fn router(store: Arc<Store>, relay: Arc<RelayHub>) -> Router {
    Router::new()
        .route(proto::path::INFO, get(info))
        .route(proto::path::REGISTER, post(register))
        .route(proto::path::PEERS, get(peers))
        .route(proto::path::ENDPOINT, put(set_endpoint))
        .route(proto::path::WHOAMI, get(whoami))
        .route(proto::path::RELAY, get(relay_upgrade))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(AppState { store, relay })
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
    Ok(server.serve(router(store, hub).into_make_service_with_connect_info::<SocketAddr>()))
}
