use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::app::AppState;
use crate::models::{default_brain_conv_id, vault_err_response, NotePathQuery, WriteNoteReq};
use crate::services::brain::PendingAction;
use crate::services::vault::WriteOutcome;

pub async fn brain_overview(State(state): State<Arc<AppState>>) -> Response {
    let status = state.vault.status();
    match state.vault.list_tree() {
        Ok(folders) => Json(json!({
            "status": status,
            "folders": folders,
        }))
        .into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn read_brain_note(
    State(state): State<Arc<AppState>>,
    Query(q): Query<NotePathQuery>,
) -> Response {
    match state.vault.read_note(&q.path) {
        Ok(note) => Json(note).into_response(),
        Err(err) => vault_err_response(err),
    }
}

pub async fn write_brain_note(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WriteNoteReq>,
) -> Response {
    match state.guard.write_note(&req.path, &req.content, false) {
        Ok(WriteOutcome::Written { path }) => (
            StatusCode::OK,
            Json(json!({
                "status": "written",
                "path": path,
            })),
        )
            .into_response(),
        Ok(WriteOutcome::RequiresApproval { path, reason }) => {
            let conv_id = req
                .conversation_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(default_brain_conv_id);
            let action = state.confirm.propose(
                &conv_id,
                PendingAction::new(
                    "write_vault_note",
                    format!("Escribir nota protegida `{path}`"),
                    json!({ "path": path, "content": req.content }),
                ),
            );
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "status": "requires_approval",
                    "action_id": action.id,
                    "conversation_id": conv_id,
                    "path": path,
                    "reason": reason,
                })),
            )
                .into_response()
        }
        Err(err) => vault_err_response(err),
    }
}
