//! The HTTPS API: routes, handlers and the TLS listener. Rules live in
//! [`crate::api`], storage in [`crate::store`]; this file only wires them.
//!
//! | Method | Path           | Auth   | Body                                  |
//! |--------|----------------|--------|---------------------------------------|
//! | GET    | `/v1/info`     | none   | -                                     |
//! | POST   | `/v1/register` | invite | `{invite, public_key, name}`          |
//! | GET    | `/v1/peers`    | bearer | -                                     |
//! | PUT    | `/v1/endpoint` | bearer | `{endpoint: "ip:port"}`               |
//! | GET    | `/v1/whoami`   | bearer | -                                     |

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

use crate::api::{self, ApiError, Peer};
use crate::store::Store;
use crate::tls::{self, TlsMaterial};
use crate::token;

/// Largest request body accepted.
const BODY_LIMIT: usize = 16 * 1024;
/// Time a client gets for the TLS handshake and for its first request.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

type AppState = Arc<Store>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = api::ErrorResponse {
            error: self.code().to_string(),
        };
        (status, Json(body)).into_response()
    }
}

/// Runs `f` on the blocking pool so SQLite never stalls the async workers.
async fn db<T, F>(store: &AppState, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, ApiError> + Send + 'static,
{
    let store = store.clone();
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|_| ApiError::Internal)?
}

/// The calling device, from `Authorization: Bearer <secret>`.
struct Caller(Peer);

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let secret = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(token::parse_bearer)
            .ok_or(ApiError::Unauthorized)?
            .to_string();
        db(state, move |s| {
            s.authenticate(&secret).map_err(ApiError::from)
        })
        .await?
        .map(Caller)
        .ok_or(ApiError::Unauthorized)
    }
}

async fn info() -> Json<api::InfoResponse> {
    Json(api::InfoResponse {
        service: "arcadia-nexus-coordinator".into(),
        version: nexus_core::version().into(),
        api: api::API_VERSION,
    })
}

async fn register(
    State(store): State<AppState>,
    body: Result<Json<api::RegisterRequest>, JsonRejection>,
) -> Result<Json<api::RegisterResponse>, ApiError> {
    let Json(req) = body.map_err(|_| ApiError::BadJson)?;
    let invite = req.invite.trim().to_string();
    if !token::is_well_formed(&invite) {
        return Err(ApiError::InvalidInvite);
    }
    let public_key = api::validate_public_key(&req.public_key)?;
    let name = api::validate_name(&req.name)?;
    let reg = db(&store, move |s| {
        s.register(&invite, &public_key, &name)
            .map_err(ApiError::from)
    })
    .await?;
    Ok(Json(api::RegisterResponse {
        device_id: reg.device_id,
        virtual_ip: reg.virtual_ip,
        role: reg.role,
        ports: reg.ports,
        secret: reg.secret,
    }))
}

async fn peers(
    State(store): State<AppState>,
    Caller(me): Caller,
) -> Result<Json<api::PeersResponse>, ApiError> {
    let all = db(&store, |s| s.devices().map_err(ApiError::from)).await?;
    let peers = api::visible_peers(me.device_id, me.role, &all);
    Ok(Json(api::PeersResponse { me, peers }))
}

async fn set_endpoint(
    State(store): State<AppState>,
    Caller(me): Caller,
    body: Result<Json<api::EndpointRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(req) = body.map_err(|_| ApiError::BadJson)?;
    let endpoint = api::validate_endpoint(&req.endpoint)?;
    db(&store, move |s| {
        s.set_endpoint(me.device_id, endpoint)
            .map_err(ApiError::from)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn whoami(
    Caller(me): Caller,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Json<api::WhoAmIResponse> {
    Json(api::WhoAmIResponse {
        device_id: me.device_id,
        address: api::canonical_addr(addr),
    })
}

async fn not_found() -> ApiError {
    ApiError::NotFound
}

/// The API routes over `store`.
pub fn router(store: Arc<Store>) -> Router {
    Router::new()
        .route("/v1/info", get(info))
        .route("/v1/register", post(register))
        .route("/v1/peers", get(peers))
        .route("/v1/endpoint", put(set_endpoint))
        .route("/v1/whoami", get(whoami))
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
