use std::sync::Arc;

use alfred_core::{LlmRouter, SecretStore};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::app::AppState;
use crate::middlewares::ALFRED_ACCESS_TOKEN_KEY;
use crate::models::{api_error, KeysSummaryResponse, SaveKeysReq};

pub const KNOWN_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "OPENROUTER_MODEL",
    "GROQ_API_KEY",
    "GROQ_MODEL",
    "GEMINI_API_KEY",
    "GEMINI_MODEL",
    "OPENAI_API_KEY",
    "OPENAI_MODEL",
    "OLLAMA_BASE_URL",
    "OLLAMA_MODEL",
    "OLLAMA_API_KEY",
    "GMAIL_ADDRESS",
    "GMAIL_APP_PASSWORD",
    "CALENDAR_ICS_URL",
];

fn build_keys_summary(secrets: &SecretStore, router: &LlmRouter) -> KeysSummaryResponse {
    let gmail_configured = secrets
        .get("GMAIL_ADDRESS")
        .is_some_and(|v| !v.trim().is_empty())
        && secrets
            .get("GMAIL_APP_PASSWORD")
            .is_some_and(|v| !v.trim().is_empty());
    let calendar_configured = secrets
        .get("CALENDAR_ICS_URL")
        .is_some_and(|v| !v.trim().is_empty());

    KeysSummaryResponse {
        keys: secrets.masked_summary(KNOWN_KEYS),
        gmail_configured,
        calendar_configured,
        providers: router.configured_providers(),
    }
}

pub async fn get_keys(State(state): State<Arc<AppState>>) -> Response {
    let Ok(secrets) = state.secrets.read() else {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "secrets lock poisoned");
    };
    let Ok(router) = state.router.read() else {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "router lock poisoned");
    };
    Json(build_keys_summary(&secrets, &router)).into_response()
}

pub async fn save_keys(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<SaveKeysReq>,
) -> Response {
    if let (Some(k), Some(v)) = (req.key.take(), req.value.take()) {
        req.keys.insert(k, v);
    }

    let mut validated = Vec::new();
    for (k, v) in req.keys {
        if k == ALFRED_ACCESS_TOKEN_KEY {
            continue;
        }
        if k.is_empty() || k.contains('=') || k.contains('\n') || k.contains('\r') {
            return api_error(StatusCode::BAD_REQUEST, &format!("invalid key `{k}`"));
        }
        let trimmed = v.trim().to_string();
        if trimmed.contains('\n') || trimmed.contains('\r') {
            return api_error(
                StatusCode::BAD_REQUEST,
                "secret value must not contain newlines",
            );
        }
        validated.push((k, trimmed));
    }

    let mut secrets = match state.secrets.write() {
        Ok(guard) => guard,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "secrets lock poisoned"),
    };

    let mut mutated = false;
    for (k, v) in validated {
        let res = if v.is_empty() {
            secrets.delete_key(&k)
        } else {
            secrets.save_key(&k, &v)
        };
        if let Err(err) = res {
            if mutated {
                if let Ok(mut router_guard) = state.router.write() {
                    *router_guard = LlmRouter::from_secrets(&secrets);
                }
            }
            return api_error(StatusCode::BAD_REQUEST, &err.to_string());
        }
        mutated = true;
    }

    let new_router = LlmRouter::from_secrets(&secrets);
    let mut router_guard = match state.router.write() {
        Ok(guard) => guard,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "router lock poisoned"),
    };
    *router_guard = new_router;

    Json(build_keys_summary(&secrets, &router_guard)).into_response()
}
