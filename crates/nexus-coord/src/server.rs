//! The HTTPS API: routes, handlers and the TLS listener. The wire types
//! and the who-sees-whom rules are [`nexus_core::proto`] (its docs list the
//! paths) and [`nexus_core::permissions`]; request checks are in
//! [`crate::api`], storage in [`crate::store`]. This file only wires them.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use axum_server::Handle;
use nexus_core::proto::{self, DeviceRecord, ErrorCode};

use crate::api;
use crate::store::{Store, StoreError};
use crate::tls::{self, TlsMaterial};
use crate::token;

/// Largest request body accepted.
const BODY_LIMIT: usize = 16 * 1024;
/// Time a client gets for the TLS handshake and for its first request.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

type AppState = Arc<Store>;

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
async fn db<T, F>(store: &AppState, f: F) -> Result<T, ApiError>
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
        db(state, move |s| s.authenticate(&secret))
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
    State(store): State<AppState>,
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
    State(store): State<AppState>,
    Caller(me): Caller,
) -> Result<Json<proto::PeersResponse>, ApiError> {
    let all = db(&store, |s| s.devices()).await?;
    Ok(Json(proto::PeersResponse::for_device(&me, &all)))
}

async fn set_endpoint(
    State(store): State<AppState>,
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

async fn not_found() -> ApiError {
    ApiError(ErrorCode::NotFound)
}

/// The API routes over `store`.
pub fn router(store: Arc<Store>) -> Router {
    Router::new()
        .route(proto::path::INFO, get(info))
        .route(proto::path::REGISTER, post(register))
        .route(proto::path::PEERS, get(peers))
        .route(proto::path::ENDPOINT, put(set_endpoint))
        .route(proto::path::WHOAMI, get(whoami))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(store)
}

/// Prepares the API with TLS on an already bound `listener` (must be
/// called inside a Tokio runtime). Setup errors come back at once; the
/// returned future serves until `handle` shuts it down.
pub fn serve(
    listener: std::net::TcpListener,
    store: Arc<Store>,
    tls: &TlsMaterial,
    handle: Handle<SocketAddr>,
) -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>> + Send + 'static> {
    let config = RustlsConfig::from_config(tls::server_config(tls)?);
    let acceptor = RustlsAcceptor::new(config).handshake_timeout(CLIENT_TIMEOUT);
    let mut server = axum_server::from_tcp(listener)?
        .acceptor(acceptor)
        .handle(handle)
        .http1_only()
        .first_request_timeout(CLIENT_TIMEOUT);
    server
        .http_builder()
        .http1()
        .header_read_timeout(CLIENT_TIMEOUT);
    Ok(server.serve(router(store).into_make_service_with_connect_info::<SocketAddr>()))
}
