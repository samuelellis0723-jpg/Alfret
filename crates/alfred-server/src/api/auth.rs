use std::net::SocketAddr;
use std::sync::Arc;

use alfred_core::{SecretError, SecretStore};
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::api::routes::AppState;

/// Key name in [`SecretStore`] for the Tailscale/remote access token.
pub const ALFRED_ACCESS_TOKEN_KEY: &str = "ALFRED_ACCESS_TOKEN";

/// HTTP header carrying the access token for remote or proxied requests.
pub const ALFRED_TOKEN_HEADER: &str = "X-Alfred-Token";

const PROXY_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "tailscale-user-login",
];

/// Ensures `ALFRED_ACCESS_TOKEN` exists in `secrets`, generating and persisting a
/// 32-byte random hex token with `0600` permissions if missing or empty.
pub fn ensure_access_token(secrets: &mut SecretStore) -> Result<String, SecretError> {
    if let Some(existing) = secrets.get(ALFRED_ACCESS_TOKEN_KEY) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    secrets.save_key(ALFRED_ACCESS_TOKEN_KEY, &token)?;
    Ok(token)
}

/// Tailscale and loopback authentication guard.
///
/// Pure loopback requests (loopback peer IP and no proxy/Tailscale headers) are allowed
/// without a token. Any remote request or any request carrying proxy/Tailscale headers
/// must present a matching `X-Alfred-Token` header verified in constant time.
pub struct TailscaleAuth;

impl TailscaleAuth {
    pub fn is_pure_loopback(peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
        let has_proxy_headers = PROXY_HEADERS.iter().any(|name| headers.contains_key(*name));
        if has_proxy_headers {
            return false;
        }
        // In production `into_make_service_with_connect_info::<SocketAddr>` always provides
        // `ConnectInfo`. In `tower::oneshot` tests without `ConnectInfo`, missing peer info is
        // treated as loopback only when no proxy/Tailscale headers are present.
        peer.map(|addr| addr.ip().is_loopback()).unwrap_or(true)
    }

    pub fn verify_token(headers: &HeaderMap, expected_token: &str) -> bool {
        let Some(raw) = headers.get(ALFRED_TOKEN_HEADER) else {
            return false;
        };
        let Ok(provided) = raw.to_str() else {
            return false;
        };
        let provided = provided.trim();
        if provided.is_empty() || expected_token.is_empty() {
            return false;
        }
        bool::from(provided.as_bytes().ct_eq(expected_token.as_bytes()))
    }
}

/// Axum middleware protecting `/v1/alfred/*` routes with [`TailscaleAuth`].
pub async fn tailscale_auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);

    if TailscaleAuth::is_pure_loopback(peer, req.headers()) {
        return next.run(req).await;
    }

    if TailscaleAuth::verify_token(req.headers(), &state.access_token) {
        return next.run(req).await;
    }

    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "forbidden",
            "requires_token": true
        })),
    )
        .into_response()
}
