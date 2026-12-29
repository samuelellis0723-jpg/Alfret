use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::app::AppState;
use crate::services::noca::{SkydiveBlocked, SkydiveError, SkydiveStatus};

#[derive(Debug, Default, Deserialize)]
struct SkydiveStepReq {
    #[serde(default)]
    prompt: Option<String>,
}

/// Returns the current live screen mode status.
pub async fn skydive_status(State(state): State<Arc<AppState>>) -> Json<SkydiveStatus> {
    Json(state.skydive.status())
}

/// Starts live screen mode after probing the initial X11 pointer anchor off the Tokio runtime.
pub async fn skydive_start(State(state): State<Arc<AppState>>) -> Json<SkydiveStatus> {
    let computer = state.noca.computer.clone();
    let anchor = tokio::task::spawn_blocking(move || computer.pointer_position().ok())
        .await
        .ok()
        .flatten();
    Json(state.skydive.start_with_anchor(anchor))
}

/// Cleanly stops live screen mode.
pub async fn skydive_stop(State(state): State<Arc<AppState>>) -> Json<SkydiveStatus> {
    Json(state.skydive.stop())
}

/// Executes one guarded capture + redacted summary step. Never leaks image bytes on block/error.
pub async fn skydive_step(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: SkydiveStepReq = if body.is_empty() {
        SkydiveStepReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!("JSON inválido: {err}"),
                        "blocked": false,
                    })),
                )
                    .into_response();
            }
        }
    };

    match state.skydive.step(req.prompt.as_deref()).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(SkydiveError::Blocked(reason)) => {
            let mut payload = json!({
                "error": reason.to_string(),
                "blocked": true,
                "blocked_reason": reason.code(),
            });
            if let SkydiveBlocked::MouseMoved { distance_px } = reason {
                payload["distance_px"] = json!(distance_px);
            }
            (StatusCode::LOCKED, Json(payload)).into_response()
        }
        Err(SkydiveError::NotActive) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": SkydiveError::NotActive.to_string(),
                "blocked": false,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": err.to_string(),
                "blocked": false,
            })),
        )
            .into_response(),
    }
}
