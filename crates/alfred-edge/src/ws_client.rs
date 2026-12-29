use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alfred_core::{EdgeCommand, EdgeMessage, EdgeReply, EdgeSyncPayload, SecretStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::hardware::HardwareController;

pub const DEFAULT_ENV_FILE: &str = "/data/adb/alfred/keys.env";
pub const DEFAULT_DEVICE: &str = "moto-g31";
const ALFRED_TOKEN_HEADER: &str = "X-Alfred-Token";
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const TELEMETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Runtime configuration loaded from `/data/adb/alfred/keys.env` (or `ALFRED_EDGE_ENV_FILE`).
#[derive(Debug, Clone)]
pub struct EdgeConfig {
    pub ws_url: String,
    pub access_token: String,
    pub device: String,
    pub heartbeat_interval: Duration,
    pub telemetry_interval: Duration,
    pub min_backoff: Duration,
    pub max_backoff: Duration,
}

impl EdgeConfig {
    /// Loads configuration from `env_path`, falling back to process environment variables.
    /// Accepts `ALFRED_SERVER_WS_URL` (or `ALFRED_WS_URL` emitted by `edge_pairing`),
    /// `ALFRED_ACCESS_TOKEN` (or `ALFRED_TOKEN`), and `ALFRED_DEVICE`.
    pub fn load(env_path: &Path) -> Result<Self, String> {
        let store = SecretStore::load(env_path)
            .map_err(|err| format!("no se pudo leer {}: {err}", env_path.display()))?;

        let ws_url = lookup_cfg(&store, &["ALFRED_SERVER_WS_URL", "ALFRED_WS_URL"])
            .ok_or_else(|| "falta ALFRED_SERVER_WS_URL / ALFRED_WS_URL".to_string())?;
        if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
            return Err(format!("ALFRED_SERVER_WS_URL debe usar ws:// o wss:// (recibido: `{ws_url}`)"));
        }

        let access_token = lookup_cfg(&store, &["ALFRED_ACCESS_TOKEN", "ALFRED_TOKEN"])
            .ok_or_else(|| "falta ALFRED_ACCESS_TOKEN".to_string())?;
        let device = lookup_cfg(&store, &["ALFRED_DEVICE"])
            .map(|d| sanitize_device(&d))
            .unwrap_or_else(|| DEFAULT_DEVICE.to_string());

        Ok(Self {
            ws_url,
            access_token,
            device,
            heartbeat_interval: HEARTBEAT_INTERVAL,
            telemetry_interval: TELEMETRY_INTERVAL,
            min_backoff: MIN_BACKOFF,
            max_backoff: MAX_BACKOFF,
        })
    }
}

/// Computes the next exponential reconnect delay capped at `max`.
pub fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

/// Runs the outbound WebSocket daemon loop with exponential backoff (`1s..30s`).
pub async fn run_daemon(config: EdgeConfig, hw: Arc<HardwareController>) {
    let connect_url = build_connect_url(&config.ws_url, &config.device);
    let mut backoff = config.min_backoff;

    loop {
        match run_session(&connect_url, &config, &hw).await {
            Ok(SessionExit::Shutdown) => {
                eprintln!("[alfred-edge] shutdown requested; exiting cleanly");
                return;
            }
            Ok(SessionExit::ConnectedThenClosed) => {
                backoff = config.min_backoff;
                eprintln!(
                    "[alfred-edge] connection closed; reconnecting in {}s",
                    backoff.as_secs()
                );
            }
            Err(err) => {
                eprintln!(
                    "[alfred-edge] session error: {err}; retrying in {}s",
                    backoff.as_secs()
                );
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = shutdown_signal() => {
                eprintln!("[alfred-edge] shutdown signal received during backoff");
                return;
            }
        }
        backoff = next_backoff(backoff, config.max_backoff);
    }
}

enum SessionExit {
    ConnectedThenClosed,
    Shutdown,
}

async fn run_session(
    connect_url: &str,
    config: &EdgeConfig,
    hw: &Arc<HardwareController>,
) -> Result<SessionExit, String> {
    let mut req = connect_url
        .into_client_request()
        .map_err(|err| format!("URL WS inválida: {err}"))?;
    let token_val = HeaderValue::from_str(&config.access_token)
        .map_err(|_| "ALFRED_ACCESS_TOKEN contiene caracteres inválidos para cabecera HTTP".to_string())?;
    req.headers_mut().insert(ALFRED_TOKEN_HEADER, token_val);

    let (ws_stream, _) = connect_async(req)
        .await
        .map_err(|err| format!("fallo conectando a {connect_url}: {err}"))?;
    eprintln!("[alfred-edge] connected device={}", config.device);

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // Emit initial telemetry snapshot right after connecting.
    let initial_tel = make_telemetry_msg(hw);
    if send_edge_msg(&mut ws_tx, &initial_tel).await.is_err() {
        return Ok(SessionExit::ConnectedThenClosed);
    }

    let mut hb_tick = tokio::time::interval(config.heartbeat_interval);
    hb_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    hb_tick.tick().await;

    let mut tel_tick = tokio::time::interval(config.telemetry_interval);
    tel_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tel_tick.tick().await;

    loop {
        tokio::select! {
            _ = shutdown_signal() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return Ok(SessionExit::Shutdown);
            }
            _ = hb_tick.tick() => {
                let hb = EdgeMessage {
                    id: Uuid::new_v4().to_string(),
                    kind: "heartbeat".to_string(),
                    payload: json!({ "device": config.device }),
                    timestamp_ms: now_unix_ms(),
                };
                if send_edge_msg(&mut ws_tx, &hb).await.is_err() {
                    return Ok(SessionExit::ConnectedThenClosed);
                }
            }
            _ = tel_tick.tick() => {
                let tel = make_telemetry_msg(hw);
                if send_edge_msg(&mut ws_tx, &tel).await.is_err() {
                    return Ok(SessionExit::ConnectedThenClosed);
                }
            }
            maybe_frame = ws_rx.next() => {
                let Some(Ok(frame)) = maybe_frame else {
                    return Ok(SessionExit::ConnectedThenClosed);
                };
                match frame {
                    Message::Text(text) => {
                        if let Some(reply_msg) = handle_incoming_text(&text, hw).await {
                            if send_edge_msg(&mut ws_tx, &reply_msg).await.is_err() {
                                return Ok(SessionExit::ConnectedThenClosed);
                            }
                        }
                    }
                    Message::Ping(data) => {
                        if ws_tx.send(Message::Pong(data)).await.is_err() {
                            return Ok(SessionExit::ConnectedThenClosed);
                        }
                    }
                    Message::Close(_) => {
                        return Ok(SessionExit::ConnectedThenClosed);
                    }
                    Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                }
            }
        }
    }
}

async fn handle_incoming_text(text: &str, hw: &Arc<HardwareController>) -> Option<EdgeMessage> {
    let msg = serde_json::from_str::<EdgeMessage>(text).ok()?;
    match msg.kind.as_str() {
        "sync_payload" => {
            if let Ok(sync) = serde_json::from_value::<EdgeSyncPayload>(msg.payload) {
                // Never log raw keys or note bodies.
                eprintln!(
                    "[alfred-edge] sync_payload received source={} notes={} groq_configured={}",
                    sync.source,
                    sync.notes.len(),
                    sync.groq_api_key.is_some()
                );
            }
            None
        }
        "rpc_request" => {
            let reply = match serde_json::from_value::<EdgeCommand>(msg.payload) {
                Ok(cmd) => {
                    let action_name = cmd.action.clone();
                    let hw_clone = Arc::clone(hw);
                    let res = tokio::task::spawn_blocking(move || hw_clone.exec(&cmd))
                        .await
                        .unwrap_or_else(|err| EdgeReply {
                            ok: false,
                            message: format!("error interno ejecutando `{action_name}`: {err}"),
                            data: None,
                        });
                    eprintln!("[alfred-edge] rpc action={} ok={}", action_name, res.ok);
                    res
                }
                Err(err) => EdgeReply {
                    ok: false,
                    message: format!("payload rpc_request inválido: {err}"),
                    data: None,
                },
            };
            Some(EdgeMessage {
                id: msg.id,
                kind: "rpc_reply".to_string(),
                payload: serde_json::to_value(reply).unwrap_or_else(|_| json!({ "ok": false })),
                timestamp_ms: now_unix_ms(),
            })
        }
        "heartbeat_ack" | "capture_ack" => None,
        _ => None,
    }
}

fn make_telemetry_msg(hw: &HardwareController) -> EdgeMessage {
    let payload = serde_json::to_value(hw.telemetry()).unwrap_or_else(|_| json!({}));
    EdgeMessage {
        id: Uuid::new_v4().to_string(),
        kind: "telemetry".to_string(),
        payload,
        timestamp_ms: now_unix_ms(),
    }
}

async fn send_edge_msg<S>(ws_tx: &mut S, msg: &EdgeMessage) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    ws_tx.send(Message::Text(text.into())).await.map_err(|_| ())
}

fn build_connect_url(base_url: &str, device: &str) -> String {
    if base_url.contains("device=") {
        base_url.to_string()
    } else if base_url.contains('?') {
        format!("{base_url}&device={device}")
    } else {
        format!("{base_url}?device={device}")
    }
}

fn lookup_cfg(store: &SecretStore, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = store
            .get(key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(val.to_string());
        }
    }
    for key in keys {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn sanitize_device(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if clean.is_empty() {
        DEFAULT_DEVICE.to_string()
    } else {
        clean
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
