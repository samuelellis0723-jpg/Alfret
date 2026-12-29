use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream;
use serde_json::json;

use crate::app::AppState;
use crate::models::{api_error, ChatStreamReq, ConfirmReq, HistoryQuery};
use crate::services::brain::{GateDecision, SseEvent};

pub async fn chat_stream(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChatStreamReq>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = state
        .orchestrator
        .stream_chat(req.conversation_id, req.message);

    let sse_stream = stream::unfold(rx, |mut rx| async move {
        let ev = rx.recv().await?;
        let event_name = match &ev {
            SseEvent::Meta { .. } => "meta",
            SseEvent::Delta { .. } => "delta",
            SseEvent::Tool { .. } => "tool",
            SseEvent::Confirm { .. } => "confirm",
            SseEvent::Done { .. } => "done",
            SseEvent::Error { .. } => "error",
        };
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
        Some((Ok(Event::default().event(event_name).data(data)), rx))
    });

    Sse::new(sse_stream).keep_alive(KeepAlive::default())
}

pub async fn chat_history(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HistoryQuery>,
) -> Response {
    match state.orchestrator.chat_history(&q.conversation_id) {
        Ok(messages) => Json(json!({
            "conversation_id": q.conversation_id,
            "messages": messages,
        }))
        .into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

pub async fn confirm_action(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
    Json(req): Json<ConfirmReq>,
) -> Response {
    let Some(action_id) = req
        .action_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return api_error(StatusCode::BAD_REQUEST, "action_id is required");
    };
    let decision = state
        .confirm
        .resolve_by_id(&conversation_id, action_id, req.approved);
    match decision {
        GateDecision::Approved(action) => match state.orchestrator.execute_pending_action(&action).await {
            Ok(message) => {
                let _ = state
                    .orchestrator
                    .record_message(&conversation_id, "assistant", &message);
                Json(json!({ "status": "approved", "message": message })).into_response()
            }
            Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
        },
        GateDecision::Cancelled => Json(json!({ "status": "cancelled" })).into_response(),
        GateDecision::Expired => Json(json!({ "status": "expired" })).into_response(),
        GateDecision::Ambiguous => Json(json!({ "status": "ambiguous" })).into_response(),
        GateDecision::NoPending => api_error(
            StatusCode::NOT_FOUND,
            "no pending confirmation for conversation",
        ),
    }
}
