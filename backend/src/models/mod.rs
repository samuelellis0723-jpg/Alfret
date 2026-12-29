use std::collections::BTreeMap;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::services::vault::VaultError;

pub fn default_conv_id() -> String {
    "default".to_string()
}

pub fn default_brain_conv_id() -> String {
    "brain".to_string()
}

#[derive(Deserialize)]
pub struct ChatStreamReq {
    #[serde(default = "default_conv_id")]
    pub conversation_id: String,
    pub message: String,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default = "default_conv_id")]
    pub conversation_id: String,
}

#[derive(Deserialize)]
pub struct ConfirmReq {
    pub approved: bool,
    #[serde(default)]
    pub action_id: Option<String>,
}

#[derive(Deserialize)]
pub struct NotePathQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub struct WriteNoteReq {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
}

#[derive(Deserialize)]
pub struct SourceQueryReq {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub allow_disabled: bool,
}

#[derive(Serialize)]
pub struct KeysSummaryResponse {
    pub keys: Vec<alfred_core::MaskedKey>,
    pub gmail_configured: bool,
    pub calendar_configured: bool,
    pub providers: Vec<String>,
}

#[derive(Deserialize)]
pub struct SaveKeysReq {
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    pub key: Option<String>,
    pub value: Option<String>,
}

#[derive(Deserialize)]
pub struct SpeakReq {
    pub text: String,
    pub voice: Option<String>,
}

pub fn vault_err_response(err: VaultError) -> Response {
    let status = match &err {
        VaultError::InvalidPath(_) | VaultError::Validation(_) | VaultError::Safety(_) => {
            StatusCode::BAD_REQUEST
        }
        VaultError::NotFound(_) => StatusCode::NOT_FOUND,
        VaultError::Io(_) | VaultError::Json(_) | VaultError::Http(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    api_error(status, &err.to_string())
}

pub fn api_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
