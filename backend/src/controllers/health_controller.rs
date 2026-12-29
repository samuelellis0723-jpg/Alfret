use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use crate::app::AppState;

pub async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let status = state.vault.status();
    let providers = state
        .router
        .read()
        .map(|r| r.configured_providers())
        .unwrap_or_default();

    Json(json!({
        "status": "ok",
        "vault_exists": status.exists,
        "vault_note_count": status.note_count,
        "onboarding_pending": status.onboarding_pending,
        "providers": providers,
    }))
}

pub async fn auth_check() -> Json<Value> {
    Json(json!({ "ok": true }))
}
