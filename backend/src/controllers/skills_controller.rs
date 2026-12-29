use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::app::AppState;
use crate::models::{api_error, vault_err_response, SourceQueryReq};
use crate::services::vault::{
    PluginCreate, PluginPatch, SkillPatch, SkillUpsert, SourceCreate, SourcePatch,
};

pub async fn list_skills(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_skills() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn upsert_skill(
    State(state): State<Arc<AppState>>,
    Json(input): Json<SkillUpsert>,
) -> Response {
    match state.hub.upsert_skill(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn update_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(patch_req): Json<SkillPatch>,
) -> Response {
    match state.hub.update_skill(&name, patch_req) {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => api_error(StatusCode::NOT_FOUND, "skill not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn delete_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Response {
    match state.hub.delete_skill(&name) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "skill not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn list_plugins(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_plugins() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn create_plugin(
    State(state): State<Arc<AppState>>,
    Json(input): Json<PluginCreate>,
) -> Response {
    match state.hub.create_plugin(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn update_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(patch_req): Json<PluginPatch>,
) -> Response {
    match state.hub.update_plugin(&id, patch_req) {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => api_error(StatusCode::NOT_FOUND, "plugin not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn delete_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.hub.delete_plugin(&id) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "plugin not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn list_sources(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_sources() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn create_source(
    State(state): State<Arc<AppState>>,
    Json(input): Json<SourceCreate>,
) -> Response {
    match state.hub.create_source(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn update_source(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(patch_req): Json<SourcePatch>,
) -> Response {
    match state.hub.update_source(&id, patch_req) {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => api_error(StatusCode::NOT_FOUND, "source not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn delete_source(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.hub.delete_source(&id) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "source not found"),
        Err(err) => vault_err_response(err),
    }
}

pub async fn query_source(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SourceQueryReq>,
) -> Response {
    match state
        .hub
        .query_source(&id, &req.query, req.allow_disabled)
        .await
    {
        Ok(res) => Json(res).into_response(),
        Err(err) => vault_err_response(err),
    }
}
