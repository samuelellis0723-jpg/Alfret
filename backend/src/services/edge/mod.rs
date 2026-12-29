use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alfred_core::{EdgeCommand, EdgeMessage, EdgeReply, EdgeSyncPayload, SafetyGuard, SecretStore};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Local;
use qrcode::render::svg::Color as SvgColor;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::services::vault::{VaultError, VaultGuard, VaultService, WriteOutcome};

/// Default device identifier for the companion Android phone.
pub const DEFAULT_EDGE_DEVICE: &str = "moto-g31";

/// Default timeout for RPC commands sent to `alfred-edge`.
pub const DEFAULT_EDGE_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Vault notes replicated read-only (redacted) to the edge companion on connect.
const SYNC_VAULT_NOTES: &[&str] = &["SOUL.md", "Inicio.md", "50-Agenda/Recordatorios.md"];

/// Safe edge actions executable without explicit `ConfirmationGate` approval.
pub const SAFE_EDGE_ACTIONS: &[&str] = &[
    "telemetry",
    "ui_tree",
    "screencap",
    "flashlight",
    "vibrate",
    "volume",
    "media",
    "alarm",
    "launch_app",
    "battery_guard",
];

/// Sensitive touch/input actions that ALWAYS require `ConfirmationGate` approval.
pub const SENSITIVE_EDGE_ACTIONS: &[&str] = &["tap", "swipe", "text_input"];

const OUTBOUND_CHANNEL_CAPACITY: usize = 64;

/// Returns `true` if `action` is a sensitive touch/text-input edge action.
pub fn is_sensitive_action(action: &str) -> bool {
    let norm = action.trim().to_ascii_lowercase();
    SENSITIVE_EDGE_ACTIONS.contains(&norm.as_str())
}

/// Returns `true` if `action` is a safe edge action allowed without confirmation.
pub fn is_safe_action(action: &str) -> bool {
    let norm = action.trim().to_ascii_lowercase();
    SAFE_EDGE_ACTIONS.contains(&norm.as_str())
}

/// Builds a user-facing confirmation description for a sensitive edge command,
/// including a concise `SafetyGuard`-redacted preview of `args`.
pub fn format_edge_command_description(
    action: &str,
    args: &Value,
    extra_secrets: &[String],
) -> String {
    let raw_args = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    let redacted = SafetyGuard::redact_with_secrets(&raw_args, extra_secrets);
    let preview: String = redacted.chars().take(120).collect();
    let suffix = if redacted.chars().count() > 120 {
        "…"
    } else {
        ""
    };
    format!("Ejecutar acción táctil `{action}` en {DEFAULT_EDGE_DEVICE} ({preview}{suffix})")
}

/// Errors produced by [`EdgeHub`] operations.
#[derive(Debug, Error)]
pub enum EdgeError {
    #[error("el dispositivo edge no está conectado")]
    Disconnected,
    #[error("tiempo de espera agotado ({0} ms) esperando respuesta de edge")]
    Timeout(u128),
    #[error("error enviando mensaje a edge: {0}")]
    Send(String),
    #[error("error de serialización edge: {0}")]
    Json(#[from] serde_json::Error),
    #[error("error de bóveda: {0}")]
    Vault(#[from] VaultError),
    #[error("error generando código QR: {0}")]
    Qr(String),
    #[error("acción sensible requiere confirmación explícita: {0}")]
    RequiresConfirmation(String),
    #[error("acción edge inválida o no permitida: {0}")]
    InvalidAction(String),
}

/// Live connection and telemetry snapshot for the paired `alfred-edge` device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeStatus {
    pub connected: bool,
    pub device: Option<String>,
    pub connected_at_ms: Option<u64>,
    pub last_heartbeat_ms: Option<u64>,
    pub telemetry: Option<Value>,
}

/// Offline QR pairing payload generated for the Moto G31 companion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingInfo {
    pub ws_url: String,
    pub token: String,
    pub device: String,
    pub env_snippet: String,
    pub qr_payload: String,
    pub qr_svg: String,
    pub qr_data_uri: String,
}

/// Handle representing a registered WebSocket connection in [`EdgeHub`].
pub struct RegisteredEdgeConn {
    pub id: u64,
    pub rx: mpsc::Receiver<EdgeMessage>,
}

struct EdgeConnection {
    id: u64,
    tx: mpsc::Sender<EdgeMessage>,
}

#[derive(Default)]
struct EdgeInner {
    conn_seq: u64,
    active: Option<EdgeConnection>,
    device: Option<String>,
    connected_at_ms: Option<u64>,
    last_heartbeat_ms: Option<u64>,
    telemetry: Option<Value>,
    pending_rpcs: HashMap<String, oneshot::Sender<EdgeReply>>,
}

/// Coordinates the PC <-> Moto G31 WebSocket tunnel, selective sync, RPC correlation,
/// offline capture ingestion, and offline SVG QR pairing.
#[derive(Clone, Default)]
pub struct EdgeHub {
    inner: Arc<Mutex<EdgeInner>>,
}

impl EdgeHub {
    /// Creates an empty, disconnected [`EdgeHub`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an active WebSocket connection and returns its generation ID and outbound queue.
    /// Replaces any prior connection and clears stale pending RPCs.
    pub fn register_connection(&self, device: &str) -> RegisteredEdgeConn {
        let (tx, rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let now = now_unix_ms();
        let clean_device = sanitize_device_name(device);

        let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
        inner.conn_seq = inner.conn_seq.wrapping_add(1).max(1);
        let id = inner.conn_seq;
        inner.active = Some(EdgeConnection { id, tx });
        inner.device = Some(clean_device);
        inner.connected_at_ms = Some(now);
        inner.last_heartbeat_ms = Some(now);
        inner.pending_rpcs.clear();

        RegisteredEdgeConn { id, rx }
    }

    /// Unregisters connection `conn_id` only if it is still the active session,
    /// preventing stale disconnect races from tearing down a newer reconnect.
    pub fn unregister_connection(&self, conn_id: u64) {
        let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
        let is_current = inner
            .active
            .as_ref()
            .is_some_and(|conn| conn.id == conn_id);
        if is_current {
            inner.active = None;
            inner.device = None;
            inner.connected_at_ms = None;
            inner.pending_rpcs.clear();
        }
    }

    /// Records a heartbeat timestamp for the active connection.
    pub fn record_heartbeat(&self, conn_id: u64) {
        let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
        if inner
            .active
            .as_ref()
            .is_some_and(|conn| conn.id == conn_id)
        {
            inner.last_heartbeat_ms = Some(now_unix_ms());
        }
    }

    /// Updates the latest telemetry payload and heartbeat timestamp for the active connection.
    pub fn update_telemetry(&self, conn_id: u64, telemetry: Value) {
        let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
        if inner
            .active
            .as_ref()
            .is_some_and(|conn| conn.id == conn_id)
        {
            inner.last_heartbeat_ms = Some(now_unix_ms());
            inner.telemetry = Some(telemetry);
        }
    }

    /// Resolves a pending RPC request matching `msg_id`.
    pub fn resolve_rpc_reply(&self, msg_id: &str, reply: EdgeReply) -> bool {
        let sender = {
            let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
            inner.pending_rpcs.remove(msg_id)
        };
        if let Some(tx) = sender {
            tx.send(reply).is_ok()
        } else {
            false
        }
    }

    /// Returns the number of currently pending RPC requests (useful for tests/diagnostics).
    pub fn pending_rpc_count(&self) -> usize {
        self.inner
            .lock()
            .expect("edge hub mutex poisoned")
            .pending_rpcs
            .len()
    }

    /// Returns a snapshot of the current edge connection status and latest telemetry.
    pub fn status(&self) -> EdgeStatus {
        let inner = self.inner.lock().expect("edge hub mutex poisoned");
        EdgeStatus {
            connected: inner.active.is_some(),
            device: inner.device.clone(),
            connected_at_ms: inner.connected_at_ms,
            last_heartbeat_ms: inner.last_heartbeat_ms,
            telemetry: inner.telemetry.clone(),
        }
    }

    /// Builds the selective replication payload sent to the phone upon WS connect.
    ///
    /// Copies **only** `GROQ_API_KEY` (and `GROQ_MODEL`) from `secrets`, strictly excluding
    /// all other credentials (`GMAIL_*`, `CALENDAR_ICS_URL`, `OPENROUTER_*`, `GEMINI_*`,
    /// `OPENAI_*`, `OLLAMA_*`, `ALFRED_ACCESS_TOKEN`, etc.). Reads `SOUL.md`, `Inicio.md`,
    /// and `50-Agenda/Recordatorios.md` and redacts every note with `SafetyGuard`.
    pub fn build_sync_payload(secrets: &SecretStore, vault: &VaultService) -> EdgeSyncPayload {
        let groq_api_key = secrets
            .get("GROQ_API_KEY")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let groq_model = secrets
            .get("GROQ_MODEL")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);

        let extra_secrets = secrets.all_secret_values();
        let mut vault_snapshot = BTreeMap::new();
        for &rel in SYNC_VAULT_NOTES {
            if let Ok(note) = vault.read_note(rel) {
                let redacted = SafetyGuard::redact_with_secrets(&note.content, &extra_secrets);
                vault_snapshot.insert(note.path, redacted);
            }
        }

        let notes = vault_snapshot.keys().cloned().collect();
        EdgeSyncPayload {
            source: "pc-hub".to_string(),
            notes,
            timestamp_ms: now_unix_ms(),
            groq_api_key,
            groq_model,
            vault_snapshot,
        }
    }

    /// Sends an `rpc_request` frame over the active WebSocket connection and waits for the
    /// correlated `rpc_reply`, always cleaning up `pending_rpcs` on send error, disconnect, or timeout.
    pub async fn send_rpc(
        &self,
        cmd: EdgeCommand,
        timeout: Duration,
    ) -> Result<EdgeReply, EdgeError> {
        let id = Uuid::new_v4().to_string();
        let (reply_tx, reply_rx) = oneshot::channel();
        let outbound_tx = {
            let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
            let Some(conn) = inner.active.as_ref() else {
                return Err(EdgeError::Disconnected);
            };
            let tx = conn.tx.clone();
            inner.pending_rpcs.insert(id.clone(), reply_tx);
            tx
        };

        let payload = match serde_json::to_value(&cmd) {
            Ok(v) => v,
            Err(err) => {
                self.remove_pending_rpc(&id);
                return Err(EdgeError::Json(err));
            }
        };

        let msg = EdgeMessage {
            id: id.clone(),
            kind: "rpc_request".to_string(),
            payload,
            timestamp_ms: now_unix_ms(),
        };

        if let Err(err) = outbound_tx.send(msg).await {
            self.remove_pending_rpc(&id);
            return Err(EdgeError::Send(err.to_string()));
        }

        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => {
                self.remove_pending_rpc(&id);
                Err(EdgeError::Disconnected)
            }
            Err(_) => {
                self.remove_pending_rpc(&id);
                Err(EdgeError::Timeout(timeout.as_millis()))
            }
        }
    }

    /// Sanitizes and persists an offline capture note into `00-Capturas/` with YAML frontmatter.
    pub fn ingest_offline_capture(
        &self,
        guard: &VaultGuard,
        title: &str,
        body: &str,
        capture_id: &str,
    ) -> Result<String, EdgeError> {
        self.ingest_offline_capture_with_secrets(guard, title, body, capture_id, &[])
    }

    /// Variant of [`Self::ingest_offline_capture`] that also redacts exact secret values.
    pub fn ingest_offline_capture_with_secrets(
        &self,
        guard: &VaultGuard,
        title: &str,
        body: &str,
        capture_id: &str,
        extra_secrets: &[String],
    ) -> Result<String, EdgeError> {
        let date = Local::now().format("%Y-%m-%d").to_string();
        let trimmed_title = title.trim();
        let redacted_title = SafetyGuard::redact_with_secrets(trimmed_title, extra_secrets);
        let slug = if SafetyGuard::looks_secret(trimmed_title) || redacted_title != trimmed_title {
            "captura".to_string()
        } else {
            sanitize_slug(&redacted_title)
        };
        let short_id = sanitize_short_id(capture_id);
        let rel = format!("00-Capturas/{date}-{slug}-{short_id}.md");

        let clean_title = redacted_title.replace(['\r', '\n'], " ");
        let heading = if clean_title.is_empty() {
            "Captura móvil".to_string()
        } else {
            clean_title
        };
        let clean_body = SafetyGuard::redact_with_secrets(body.trim(), extra_secrets);

        let markdown = format!(
            "---\ntipo: captura\nestado: pendiente\nactualizado: {date}\norigen: {DEFAULT_EDGE_DEVICE}\n---\n\n# {heading}\n\n{clean_body}\n"
        );

        match guard.write_note(&rel, &markdown, false)? {
            WriteOutcome::Written { path } => Ok(path),
            WriteOutcome::RequiresApproval { path, reason } => Err(EdgeError::Vault(
                VaultError::Validation(format!("no se pudo guardar `{path}`: {reason}")),
            )),
        }
    }

    /// Generates an offline SVG QR pairing bundle for the companion Moto G31 device.
    pub fn build_pairing_info(&self, base_ws_url: &str, token: &str) -> Result<PairingInfo, EdgeError> {
        let ws_url = base_ws_url.trim().to_string();
        let token = token.trim().to_string();
        let device = DEFAULT_EDGE_DEVICE.to_string();

        let qr_payload = serde_json::json!({
            "ws_url": ws_url,
            "token": token,
            "device": device,
        })
        .to_string();

        let env_snippet = format!(
            "ALFRED_WS_URL={ws_url}\nALFRED_ACCESS_TOKEN={token}\nALFRED_DEVICE={device}\n"
        );

        let code = QrCode::new(qr_payload.as_bytes()).map_err(|e| EdgeError::Qr(e.to_string()))?;
        let qr_svg = code
            .render::<SvgColor<'_>>()
            .min_dimensions(240, 240)
            .dark_color(SvgColor("#111317"))
            .light_color(SvgColor("#ffffff"))
            .build();
        let qr_data_uri = format!(
            "data:image/svg+xml;base64,{}",
            BASE64_STANDARD.encode(qr_svg.as_bytes())
        );

        Ok(PairingInfo {
            ws_url,
            token,
            device,
            env_snippet,
            qr_payload,
            qr_svg,
            qr_data_uri,
        })
    }

    fn remove_pending_rpc(&self, id: &str) {
        let mut inner = self.inner.lock().expect("edge hub mutex poisoned");
        inner.pending_rpcs.remove(id);
    }
}

/// Returns current UNIX timestamp in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sanitize_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        DEFAULT_EDGE_DEVICE.to_string()
    } else {
        cleaned
    }
}

fn sanitize_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;

    for ch in title.chars() {
        let mapped = match ch.to_ascii_lowercase() {
            'a'..='z' | '0'..='9' => Some(ch.to_ascii_lowercase()),
            'á' | 'à' | 'ä' | 'â' => Some('a'),
            'é' | 'è' | 'ë' | 'ê' => Some('e'),
            'í' | 'ì' | 'ï' | 'î' => Some('i'),
            'ó' | 'ò' | 'ö' | 'ô' => Some('o'),
            'ú' | 'ù' | 'ü' | 'û' => Some('u'),
            'ñ' => Some('n'),
            'ç' => Some('c'),
            _ => None,
        };
        match mapped {
            Some(c) => {
                slug.push(c);
                last_dash = false;
            }
            None => {
                if !slug.is_empty() && !last_dash {
                    slug.push('-');
                    last_dash = true;
                }
            }
        }
        if slug.len() >= 48 {
            break;
        }
    }

    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() || SafetyGuard::looks_secret(&trimmed) {
        "captura".to_string()
    } else {
        trimmed
    }
}

fn sanitize_short_id(capture_id: &str) -> String {
    let alnum: String = capture_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();

    let tail = if alnum.len() > 8 {
        alnum[alnum.len() - 8..].to_string()
    } else {
        alnum
    };

    if tail.is_empty() || SafetyGuard::looks_secret(&tail) {
        Uuid::new_v4().simple().to_string()[..8].to_string()
    } else {
        tail
    }
}
