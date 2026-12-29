use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alfred_core::{EdgeCommand, EdgeMessage, EdgeReply, EdgeSyncPayload, SecretStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::hardware::HardwareController;
use crate::offline::{OfflineSentinel, DEFAULT_DB_PATH};

pub const DEFAULT_ENV_FILE: &str = "/data/adb/alfred/keys.env";
pub const DEFAULT_DEVICE: &str = "moto-g31";
pub const MAX_LOG_BYTES: u64 = 256 * 1024;
pub const STABLE_SESSION_THRESHOLD: Duration = Duration::from_secs(30);
const ALFRED_TOKEN_HEADER: &str = "X-Alfred-Token";
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const TELEMETRY_INTERVAL: Duration = Duration::from_secs(30);
const CAPTURE_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const OUTBOUND_QUEUE_CAP: usize = 32;

type PendingAcks = Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>;

#[derive(Clone)]
struct SentinelContext {
    sentinel: OfflineSentinel,
    secrets_path: PathBuf,
}

/// Resolves the offline sentinel SQLite path from `ALFRED_EDGE_DB_PATH` (in `env_path`
/// or process environment), defaulting to [`DEFAULT_DB_PATH`].
pub fn resolve_offline_db_path(env_path: &Path) -> PathBuf {
    let store = SecretStore::load(env_path).unwrap_or_else(|_| SecretStore::empty());
    lookup_cfg(&store, &["ALFRED_EDGE_DB_PATH"])
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DB_PATH))
}

/// Runtime configuration loaded from `/data/adb/alfred/keys.env` (or `ALFRED_EDGE_ENV_FILE`).
#[derive(Debug, Clone)]
pub struct EdgeConfig {
    pub ws_url: String,
    pub access_token: String,
    pub device: String,
    pub connect_timeout: Duration,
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
            connect_timeout: CONNECT_TIMEOUT,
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

/// Computes `(sleep_delay, next_backoff_state)` after a reconnectable session exit.
/// Resets to `min_backoff` (without doubling on the same iteration) only when the session
/// stayed connected for at least `stable_threshold`.
pub fn compute_reconnect_delay(
    current: Duration,
    connected_for: Option<Duration>,
    min_backoff: Duration,
    max_backoff: Duration,
    stable_threshold: Duration,
) -> (Duration, Duration) {
    if connected_for.is_some_and(|d| d >= stable_threshold) {
        (min_backoff, min_backoff)
    } else {
        let next = next_backoff(current, max_backoff);
        (current, next)
    }
}

/// Writes a log line to `ALFRED_EDGE_LOG_FILE` (with bounded rotation at [`MAX_LOG_BYTES`])
/// when configured, falling back to stderr otherwise.
pub fn log_line(msg: &str) {
    static LOG_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    let path = LOG_PATH.get_or_init(|| {
        std::env::var("ALFRED_EDGE_LOG_FILE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    });
    if let Some(log_path) = path {
        if append_rotated_log(log_path, msg, MAX_LOG_BYTES).is_ok() {
            return;
        }
    }
    eprintln!("{msg}");
}

/// Appends `line` to `path`, rotating `path` -> `path.1` beforehand if its size exceeds `max_bytes`.
pub fn append_rotated_log(path: &Path, line: &str, max_bytes: u64) -> io::Result<()> {
    static LOG_LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > max_bytes {
            let mut backup = path.as_os_str().to_os_string();
            backup.push(".1");
            let backup_path = PathBuf::from(backup);
            match fs::rename(path, &backup_path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    writeln!(file, "{line}")
}

/// Runs the outbound WebSocket daemon loop with exponential backoff (`1s..30s`).
pub async fn run_daemon(config: EdgeConfig, hw: Arc<HardwareController>) {
    run_daemon_inner(config, hw, None).await;
}

/// Runs the outbound WebSocket daemon loop wired to [`OfflineSentinel`] so incoming
/// `sync_payload` frames persist the read-only snapshot / Groq credentials and drain
/// queued captures toward `00-Capturas/` (marking `synced = 1` only on `capture_ack`).
pub async fn run_daemon_with_sentinel(
    config: EdgeConfig,
    hw: Arc<HardwareController>,
    sentinel: OfflineSentinel,
    secrets_path: PathBuf,
) {
    run_daemon_inner(
        config,
        hw,
        Some(SentinelContext {
            sentinel,
            secrets_path,
        }),
    )
    .await;
}

async fn run_daemon_inner(
    config: EdgeConfig,
    hw: Arc<HardwareController>,
    sentinel_ctx: Option<SentinelContext>,
) {
    let connect_url = build_connect_url(&config.ws_url, &config.device);
    let mut backoff = config.min_backoff;

    loop {
        let (delay, next_backoff_state) =
            match run_session(&connect_url, &config, &hw, sentinel_ctx.as_ref()).await {
            Ok(SessionExit::Shutdown) => {
                log_line("[alfred-edge] shutdown requested; exiting cleanly");
                return;
            }
            Ok(SessionExit::ConnectedThenClosed { connected_for }) => {
                let (delay, next) = compute_reconnect_delay(
                    backoff,
                    Some(connected_for),
                    config.min_backoff,
                    config.max_backoff,
                    STABLE_SESSION_THRESHOLD,
                );
                log_line(&format!(
                    "[alfred-edge] connection closed after {}s; reconnecting in {}s",
                    connected_for.as_secs(),
                    delay.as_secs()
                ));
                (delay, next)
            }
            Err(err) => {
                let (delay, next) = compute_reconnect_delay(
                    backoff,
                    None,
                    config.min_backoff,
                    config.max_backoff,
                    STABLE_SESSION_THRESHOLD,
                );
                log_line(&format!(
                    "[alfred-edge] session error: {err}; retrying in {}s",
                    delay.as_secs()
                ));
                (delay, next)
            }
        };

        backoff = next_backoff_state;
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = shutdown_signal() => {
                log_line("[alfred-edge] shutdown signal received during backoff");
                return;
            }
        }
    }
}

enum SessionExit {
    ConnectedThenClosed { connected_for: Duration },
    Shutdown,
}

async fn run_session(
    connect_url: &str,
    config: &EdgeConfig,
    hw: &Arc<HardwareController>,
    sentinel_ctx: Option<&SentinelContext>,
) -> Result<SessionExit, String> {
    let mut req = connect_url
        .into_client_request()
        .map_err(|err| format!("URL WS inválida: {err}"))?;
    let token_val = HeaderValue::from_str(&config.access_token)
        .map_err(|_| "ALFRED_ACCESS_TOKEN contiene caracteres inválidos para cabecera HTTP".to_string())?;
    req.headers_mut().insert(ALFRED_TOKEN_HEADER, token_val);

    let (ws_stream, _) = tokio::time::timeout(config.connect_timeout, connect_async(req))
        .await
        .map_err(|_| {
            format!(
                "timeout conectando a {connect_url} ({}s)",
                config.connect_timeout.as_secs()
            )
        })?
        .map_err(|err| format!("fallo conectando a {connect_url}: {err}"))?;
    log_line(&format!("[alfred-edge] connected device={}", config.device));

    let connected_at = Instant::now();
    let mut last_inbound = connected_at;
    let inbound_timeout = config.heartbeat_interval.saturating_mul(3);
    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<EdgeMessage>(OUTBOUND_QUEUE_CAP);
    let pending_acks: PendingAcks = Arc::new(Mutex::new(HashMap::new()));
    let drain_lock = Arc::new(AsyncMutex::new(()));

    // Emit initial telemetry snapshot right after connecting.
    let initial_tel = make_telemetry_msg(hw);
    if send_edge_msg(&mut ws_tx, &initial_tel).await.is_err() {
        return Ok(SessionExit::ConnectedThenClosed {
            connected_for: connected_at.elapsed(),
        });
    }

    let mut hb_tick = tokio::time::interval(config.heartbeat_interval);
    hb_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    hb_tick.tick().await;

    let mut tel_tick = tokio::time::interval(config.telemetry_interval);
    tel_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tel_tick.tick().await;

    let exit = loop {
        tokio::select! {
            _ = shutdown_signal() => {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws_tx.send(Message::Close(None))).await;
                break Ok(SessionExit::Shutdown);
            }
            _ = tokio::time::sleep_until(last_inbound + inbound_timeout) => {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws_tx.send(Message::Close(None))).await;
                break Err(format!(
                    "sin tramas entrantes durante {}ms (heartbeat timeout)",
                    last_inbound.elapsed().as_millis()
                ));
            }
            _ = hb_tick.tick() => {
                let hb = EdgeMessage {
                    id: Uuid::new_v4().to_string(),
                    kind: "heartbeat".to_string(),
                    payload: json!({ "device": config.device }),
                    timestamp_ms: now_unix_ms(),
                };
                if send_edge_msg(&mut ws_tx, &hb).await.is_err() {
                    break Ok(SessionExit::ConnectedThenClosed {
                        connected_for: connected_at.elapsed(),
                    });
                }
            }
            _ = tel_tick.tick() => {
                let tel = make_telemetry_msg(hw);
                if send_edge_msg(&mut ws_tx, &tel).await.is_err() {
                    break Ok(SessionExit::ConnectedThenClosed {
                        connected_for: connected_at.elapsed(),
                    });
                }
            }
            Some(out_msg) = outbound_rx.recv() => {
                if send_edge_msg(&mut ws_tx, &out_msg).await.is_err() {
                    break Ok(SessionExit::ConnectedThenClosed {
                        connected_for: connected_at.elapsed(),
                    });
                }
            }
            maybe_frame = ws_rx.next() => {
                let Some(Ok(frame)) = maybe_frame else {
                    break Ok(SessionExit::ConnectedThenClosed {
                        connected_for: connected_at.elapsed(),
                    });
                };
                match frame {
                    Message::Text(text) => {
                        last_inbound = Instant::now();
                        if let Some(reply_msg) = handle_incoming_text(
                            &text,
                            hw,
                            &outbound_tx,
                            sentinel_ctx,
                            &pending_acks,
                            &drain_lock,
                        ) {
                            if send_edge_msg(&mut ws_tx, &reply_msg).await.is_err() {
                                break Ok(SessionExit::ConnectedThenClosed {
                                    connected_for: connected_at.elapsed(),
                                });
                            }
                        }
                    }
                    Message::Ping(data) => {
                        last_inbound = Instant::now();
                        if ws_tx.send(Message::Pong(data)).await.is_err() {
                            break Ok(SessionExit::ConnectedThenClosed {
                                connected_for: connected_at.elapsed(),
                            });
                        }
                    }
                    Message::Pong(_) | Message::Binary(_) => {
                        last_inbound = Instant::now();
                    }
                    Message::Close(_) => {
                        break Ok(SessionExit::ConnectedThenClosed {
                            connected_for: connected_at.elapsed(),
                        });
                    }
                    Message::Frame(_) => {}
                }
            }
        }
    };

    // Wake any in-flight offline drain waiter immediately so unacked captures stay pending.
    pending_acks.lock().unwrap_or_else(|e| e.into_inner()).clear();
    exit
}

fn handle_incoming_text(
    text: &str,
    hw: &Arc<HardwareController>,
    outbound_tx: &mpsc::Sender<EdgeMessage>,
    sentinel_ctx: Option<&SentinelContext>,
    pending_acks: &PendingAcks,
    drain_lock: &Arc<AsyncMutex<()>>,
) -> Option<EdgeMessage> {
    let msg = serde_json::from_str::<EdgeMessage>(text).ok()?;
    match msg.kind.as_str() {
        "sync_payload" => {
            if let Ok(sync) = serde_json::from_value::<EdgeSyncPayload>(msg.payload) {
                // Never log raw keys or note bodies.
                log_line(&format!(
                    "[alfred-edge] sync_payload received source={} notes={} groq_configured={}",
                    sync.source,
                    sync.notes.len(),
                    sync.groq_api_key.is_some()
                ));
                if let Some(ctx) = sentinel_ctx.cloned() {
                    let tx = outbound_tx.clone();
                    let acks = Arc::clone(pending_acks);
                    let lock = Arc::clone(drain_lock);
                    tokio::spawn(async move {
                        let _guard = lock.lock().await;
                        let sentinel_apply = ctx.sentinel.clone();
                        let secrets_path = ctx.secrets_path.clone();
                        let apply_res = tokio::task::spawn_blocking(move || {
                            sentinel_apply.apply_sync_payload(&sync, &secrets_path)
                        })
                        .await;
                        match apply_res {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => log_line(&format!(
                                "[alfred-edge] failed applying sync_payload: {err}"
                            )),
                            Err(err) => log_line(&format!(
                                "[alfred-edge] sync_payload worker join error: {err}"
                            )),
                        }

                        let drain_res = ctx
                            .sentinel
                            .drain_with(|capture| {
                                let tx = tx.clone();
                                let acks = Arc::clone(&acks);
                                async move {
                                    let (ack_tx, ack_rx) = oneshot::channel();
                                    acks.lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(capture.id.clone(), ack_tx);

                                    let out = EdgeMessage {
                                        id: capture.id.clone(),
                                        kind: "offline_capture".to_string(),
                                        payload: json!({
                                            "capture_id": capture.id,
                                            "id": capture.id,
                                            "title": capture.title,
                                            "body": capture.body,
                                        }),
                                        timestamp_ms: now_unix_ms(),
                                    };
                                    if tx.send(out).await.is_err() {
                                        acks.lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .remove(&capture.id);
                                        return Err("canal saliente WS cerrado".to_string());
                                    }

                                    match tokio::time::timeout(CAPTURE_ACK_TIMEOUT, ack_rx).await {
                                        Ok(Ok(ok)) => Ok(ok),
                                        Ok(Err(_)) => {
                                            acks.lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .remove(&capture.id);
                                            Err("sesión WS cerrada esperando capture_ack".to_string())
                                        }
                                        Err(_) => {
                                            acks.lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .remove(&capture.id);
                                            Ok(false)
                                        }
                                    }
                                }
                            })
                            .await;

                        match drain_res {
                            Ok(report) if report.attempted > 0 => log_line(&format!(
                                "[alfred-edge] offline drain attempted={} synced={} failed={}",
                                report.attempted, report.synced, report.failed
                            )),
                            Ok(_) => {}
                            Err(err) => log_line(&format!(
                                "[alfred-edge] offline drain error: {err}"
                            )),
                        }
                    });
                }
            }
            None
        }
        "rpc_request" => match serde_json::from_value::<EdgeCommand>(msg.payload) {
            Ok(cmd) => {
                let hw_clone = Arc::clone(hw);
                let tx = outbound_tx.clone();
                let reply_id = msg.id;
                tokio::spawn(async move {
                    let action_name = cmd.action.clone();
                    let res = tokio::task::spawn_blocking(move || hw_clone.exec(&cmd))
                        .await
                        .unwrap_or_else(|err| EdgeReply {
                            ok: false,
                            message: format!("error interno ejecutando `{action_name}`: {err}"),
                            data: None,
                        });
                    log_line(&format!(
                        "[alfred-edge] rpc action={} ok={}",
                        action_name, res.ok
                    ));
                    let reply_msg = EdgeMessage {
                        id: reply_id,
                        kind: "rpc_reply".to_string(),
                        payload: serde_json::to_value(res)
                            .unwrap_or_else(|_| json!({ "ok": false })),
                        timestamp_ms: now_unix_ms(),
                    };
                    let _ = tx.send(reply_msg).await;
                });
                None
            }
            Err(err) => {
                let reply = EdgeReply {
                    ok: false,
                    message: format!("payload rpc_request inválido: {err}"),
                    data: None,
                };
                Some(EdgeMessage {
                    id: msg.id,
                    kind: "rpc_reply".to_string(),
                    payload: serde_json::to_value(reply).unwrap_or_else(|_| json!({ "ok": false })),
                    timestamp_ms: now_unix_ms(),
                })
            }
        },
        "capture_ack" => {
            let ack_id = msg
                .payload
                .get("capture_id")
                .or_else(|| msg.payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or(msg.id.as_str());
            let ok = msg
                .payload
                .get("ok")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let waiter = {
                let mut map = pending_acks.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(ack_id).or_else(|| map.remove(&msg.id))
            };
            if let Some(tx) = waiter {
                let _ = tx.send(ok);
            }
            None
        }
        "heartbeat_ack" => None,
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
