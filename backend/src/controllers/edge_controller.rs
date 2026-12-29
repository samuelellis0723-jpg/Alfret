use std::sync::Arc;
use std::time::Duration;

use alfred_core::{EdgeCommand, EdgeMessage, EdgeReply};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::models::api_error;
use crate::services::brain::confirm::PendingAction;
use crate::services::edge::{
    format_edge_command_description, is_safe_action, is_sensitive_action, now_unix_ms, EdgeError,
    EdgeHub, EdgeStatus, DEFAULT_EDGE_DEVICE, DEFAULT_EDGE_RPC_TIMEOUT, SAFE_EDGE_ACTIONS,
    SENSITIVE_EDGE_ACTIONS,
};

const MAX_RPC_TIMEOUT_MS: u64 = 30_000;
const MIN_RPC_TIMEOUT_MS: u64 = 100;

#[derive(Debug, Default, Deserialize)]
pub struct EdgeWsQuery {
    #[serde(default)]
    device: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EdgeRpcReq {
    action: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

struct EdgeConnGuard {
    hub: Arc<EdgeHub>,
    conn_id: u64,
}

impl Drop for EdgeConnGuard {
    fn drop(&mut self) {
        self.hub.unregister_connection(self.conn_id);
    }
}

/// Upgrades a Tailscale-authenticated request to the `alfred-edge` WebSocket tunnel.
pub async fn edge_ws(
    ws: WebSocketUpgrade,
    Query(query): Query<EdgeWsQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let device = query
        .device
        .unwrap_or_else(|| DEFAULT_EDGE_DEVICE.to_string());
    ws.on_upgrade(move |socket| handle_edge_socket(socket, state, device))
}

async fn handle_edge_socket(socket: WebSocket, state: Arc<AppState>, device: String) {
    let registered = state.edge.register_connection(&device);
    let conn_id = registered.id;
    let mut outbound_rx = registered.rx;
    let _guard = EdgeConnGuard {
        hub: Arc::clone(&state.edge),
        conn_id,
    };

    let (mut ws_tx, mut ws_rx) = socket.split();

    // Send selective sync payload immediately upon connection (no lock held across await).
    let sync_msg = {
        let sync_payload = state
            .secrets
            .read()
            .ok()
            .map(|secrets| EdgeHub::build_sync_payload(&secrets, &state.vault));
        sync_payload.and_then(|payload| {
            serde_json::to_value(payload).ok().map(|v| EdgeMessage {
                id: Uuid::new_v4().to_string(),
                kind: "sync_payload".to_string(),
                payload: v,
                timestamp_ms: now_unix_ms(),
            })
        })
    };

    if let Some(msg) = sync_msg {
        if let Ok(text) = serde_json::to_string(&msg) {
            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            maybe_out = outbound_rx.recv() => {
                let Some(out_msg) = maybe_out else {
                    break;
                };
                if let Ok(text) = serde_json::to_string(&out_msg) {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
            }
            maybe_in = ws_rx.next() => {
                let Some(Ok(frame)) = maybe_in else {
                    break;
                };
                match frame {
                    Message::Text(text) => {
                        let Ok(incoming) = serde_json::from_str::<EdgeMessage>(&text) else {
                            tracing::warn!("ignoring invalid JSON frame on /edge/ws");
                            continue;
                        };
                        if let Some(reply_msg) = process_incoming_message(&state, conn_id, incoming) {
                            if let Ok(reply_text) = serde_json::to_string(&reply_msg) {
                                if ws_tx.send(Message::Text(reply_text.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) | Message::Binary(_) => {}
                }
            }
        }
    }
}

fn process_incoming_message(
    state: &Arc<AppState>,
    conn_id: u64,
    msg: EdgeMessage,
) -> Option<EdgeMessage> {
    match msg.kind.as_str() {
        "heartbeat" => {
            state.edge.record_heartbeat(conn_id);
            Some(EdgeMessage {
                id: msg.id,
                kind: "heartbeat_ack".to_string(),
                payload: json!({ "ok": true }),
                timestamp_ms: now_unix_ms(),
            })
        }
        "telemetry" => {
            state.edge.update_telemetry(conn_id, msg.payload);
            None
        }
        "rpc_reply" => {
            match serde_json::from_value::<EdgeReply>(msg.payload) {
                Ok(reply) => {
                    state.edge.resolve_rpc_reply(&msg.id, reply);
                }
                Err(err) => {
                    tracing::warn!("invalid rpc_reply payload for `{}`: {err}", msg.id);
                }
            }
            None
        }
        "offline_capture" => {
            let title = msg
                .payload
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Captura móvil");
            let body = msg
                .payload
                .get("body")
                .or_else(|| msg.payload.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let capture_id = msg
                .payload
                .get("capture_id")
                .and_then(Value::as_str)
                .unwrap_or(msg.id.as_str());
            let extra_secrets = state
                .secrets
                .read()
                .map(|s| s.all_secret_values())
                .unwrap_or_default();

            let ack_payload = match state.edge.ingest_offline_capture_with_secrets(
                &state.guard,
                title,
                body,
                capture_id,
                &extra_secrets,
            ) {
                Ok(path) => json!({
                    "ok": true,
                    "path": path,
                    "capture_id": capture_id,
                }),
                Err(err) => json!({
                    "ok": false,
                    "capture_id": capture_id,
                    "error": err.to_string(),
                }),
            };

            Some(EdgeMessage {
                id: msg.id,
                kind: "capture_ack".to_string(),
                payload: ack_payload,
                timestamp_ms: now_unix_ms(),
            })
        }
        other => {
            tracing::debug!("ignoring unknown edge message kind `{other}`");
            None
        }
    }
}

/// Returns the live status and latest telemetry of the paired Moto G31 device.
pub async fn edge_status(State(state): State<Arc<AppState>>) -> Json<EdgeStatus> {
    Json(state.edge.status())
}

/// Returns the offline QR pairing payload and `/data/adb/alfred/keys.env` snippet.
pub async fn edge_pairing(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ws_url = build_ws_url(&headers);
    match state.edge.build_pairing_info(&ws_url, &state.access_token) {
        Ok(info) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(info),
        )
            .into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// Dispatches a safe RPC command to the connected edge device.
///
/// Sensitive touch/text actions (`tap`, `swipe`, `text_input`) are ALWAYS rejected
/// with `400 Bad Request` and queued in `ConfirmationGate` — even if a client sends
/// `"confirmed": true` in the request body.
pub async fn edge_rpc(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EdgeRpcReq>,
) -> Response {
    let action_norm = req.action.trim().to_ascii_lowercase();
    if is_sensitive_action(&action_norm) {
        let conv_id = req
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("edge")
            .to_string();
        let extra_secrets = state
            .secrets
            .read()
            .map(|s| s.all_secret_values())
            .unwrap_or_default();
        let description = format_edge_command_description(&action_norm, &req.args, &extra_secrets);
        let pending = state.confirm.propose(
            &conv_id,
            PendingAction::new(
                "edge_command",
                description,
                json!({
                    "action": action_norm,
                    "args": req.args,
                }),
            ),
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "La acción sensible `{action_norm}` requiere confirmación explícita mediante ConfirmationGate."
                ),
                "requires_confirmation": true,
                "action_id": pending.id,
                "conversation_id": conv_id,
            })),
        )
            .into_response();
    }

    if !is_safe_action(&action_norm) {
        return api_error(
            StatusCode::BAD_REQUEST,
            &format!(
                "Acción `{action_norm}` no permitida. Seguras: {}. Sensibles (con confirmación): {}.",
                SAFE_EDGE_ACTIONS.join(", "),
                SENSITIVE_EDGE_ACTIONS.join(", ")
            ),
        );
    }

    let timeout = req
        .timeout_ms
        .map(|ms| Duration::from_millis(ms.clamp(MIN_RPC_TIMEOUT_MS, MAX_RPC_TIMEOUT_MS)))
        .unwrap_or(DEFAULT_EDGE_RPC_TIMEOUT);

    let cmd = EdgeCommand {
        action: action_norm,
        args: req.args,
    };

    match state.edge.send_rpc(cmd, timeout).await {
        Ok(reply) => (StatusCode::OK, Json(reply)).into_response(),
        Err(EdgeError::Disconnected) => {
            api_error(StatusCode::SERVICE_UNAVAILABLE, &EdgeError::Disconnected.to_string())
        }
        Err(err @ EdgeError::Timeout(_)) => {
            api_error(StatusCode::GATEWAY_TIMEOUT, &err.to_string())
        }
        Err(err) => api_error(StatusCode::BAD_GATEWAY, &err.to_string()),
    }
}

fn build_ws_url(headers: &HeaderMap) -> String {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| !h.is_empty() && is_valid_host(h))
        .unwrap_or("127.0.0.1:8787");

    let forwarded_proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().to_ascii_lowercase());

    let is_tls = matches!(forwarded_proto.as_deref(), Some("https") | Some("wss"))
        || (forwarded_proto.is_none() && headers.contains_key("tailscale-user-login"));

    let scheme = if is_tls { "wss" } else { "ws" };
    format!("{scheme}://{host}/v1/alfred/edge/ws")
}

fn is_valid_host(host: &str) -> bool {
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}
