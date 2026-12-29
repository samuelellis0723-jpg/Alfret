use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use alfred_core::{EdgeSyncPayload, SafetyGuard, SecretError, SecretStore};
use reqwest::multipart::{Form, Part};
use reqwest::Client;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

pub const DEFAULT_DB_PATH: &str = "/data/adb/alfred/offline.db";
pub const DEFAULT_GROQ_CHAT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
pub const DEFAULT_GROQ_MODEL: &str = "llama-3.3-70b-versatile";
pub const DEFAULT_GROQ_WHISPER_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
pub const DEFAULT_GROQ_WHISPER_MODEL: &str = "whisper-large-v3-turbo";

const SNAPSHOT_NOTES_ORDER: &[&str] = &["SOUL.md", "Inicio.md", "50-Agenda/Recordatorios.md"];
const SECRET_ENV_KEYS: &[&str] = &[
    "GROQ_API_KEY",
    "ALFRED_ACCESS_TOKEN",
    "ALFRED_TOKEN",
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "ANTHROPIC_API_KEY",
    "NVIDIA_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "COHERE_API_KEY",
    "TELEGRAM_BOT_TOKEN",
    "GMAIL_APP_PASSWORD",
    "TWILIO_AUTH_TOKEN",
    "HF_TOKEN",
];
const MAX_SNAPSHOT_CHARS_PER_NOTE: usize = 3000;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const ERROR_BODY_SNIPPET_CHARS: usize = 240;

/// Errors produced by [`OfflineSentinel`].
#[derive(Debug)]
pub enum OfflineError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Secret(SecretError),
    Http(reqwest::Error),
    HttpStatus { status: u16, body: String },
    Json(String),
    InvalidInput(String),
    MissingApiKey(&'static str),
}

impl fmt::Display for OfflineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "error de E/S en modo centinela: {err}"),
            Self::Sqlite(err) => write!(f, "error SQLite en modo centinela: {err}"),
            Self::Secret(err) => write!(f, "error de secretos en modo centinela: {err}"),
            Self::Http(err) => write!(f, "error HTTP en modo centinela: {err}"),
            Self::HttpStatus { status, body } => {
                write!(f, "respuesta HTTP {status} desde Groq: {body}")
            }
            Self::Json(msg) => write!(f, "respuesta JSON inválida de Groq: {msg}"),
            Self::InvalidInput(msg) => write!(f, "entrada inválida en modo centinela: {msg}"),
            Self::MissingApiKey(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for OfflineError {}

impl From<std::io::Error> for OfflineError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for OfflineError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<SecretError> for OfflineError {
    fn from(value: SecretError) -> Self {
        Self::Secret(value)
    }
}

impl From<reqwest::Error> for OfflineError {
    fn from(value: reqwest::Error) -> Self {
        Self::Http(value)
    }
}

/// Offline capture row queued locally in SQLite awaiting PC reconnection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedCapture {
    pub id: String,
    pub title: String,
    pub body: String,
    pub created_at: i64,
    pub synced: bool,
}

/// Summary returned by [`OfflineSentinel::drain_with`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DrainReport {
    pub attempted: usize,
    pub synced: usize,
    pub failed: usize,
}

/// Autonomous sentinel storage and Groq-only offline assistant for the Moto G31 companion.
#[derive(Clone)]
pub struct OfflineSentinel {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    http: Client,
    groq_chat_url: String,
    groq_whisper_url: String,
}

impl OfflineSentinel {
    /// Opens (or creates with `0600` permissions) the SQLite WAL database at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self, OfflineError> {
        if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        precreate_mode_0600(db_path)?;

        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS captures (
                 id TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 body TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 synced INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS vault_snapshot (
                 path TEXT PRIMARY KEY,
                 content TEXT NOT NULL,
                 updated_at INTEGER NOT NULL
             );",
        )?;
        ensure_sqlite_files_0600(db_path);

        let http = build_http_client()?;
        Ok(Self {
            db_path: db_path.to_path_buf(),
            conn: Arc::new(Mutex::new(conn)),
            http,
            groq_chat_url: DEFAULT_GROQ_CHAT_URL.to_string(),
            groq_whisper_url: DEFAULT_GROQ_WHISPER_URL.to_string(),
        })
    }

    /// Overrides Groq Chat and Whisper endpoints (used by offline mock tests).
    pub fn with_groq_endpoints(
        mut self,
        chat_url: impl Into<String>,
        whisper_url: impl Into<String>,
    ) -> Self {
        self.groq_chat_url = chat_url.into();
        self.groq_whisper_url = whisper_url.into();
        self
    }

    /// Returns the backing SQLite file path.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Stores the read-only vault snapshot in SQLite and persists **only** `GROQ_API_KEY`
    /// and optional `GROQ_MODEL` into `secrets_path` via [`SecretStore`] (`0600`).
    pub fn apply_sync_payload(
        &self,
        payload: &EdgeSyncPayload,
        secrets_path: &Path,
    ) -> Result<(), OfflineError> {
        let updated_at = if payload.timestamp_ms > 0 {
            payload.timestamp_ms as i64
        } else {
            now_unix_ms() as i64
        };

        if !payload.vault_snapshot.is_empty() {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM vault_snapshot", [])?;
            for (path, content) in &payload.vault_snapshot {
                let clean_path = path.trim();
                if clean_path.is_empty() {
                    continue;
                }
                let redacted = SafetyGuard::redact(content);
                tx.execute(
                    "INSERT INTO vault_snapshot (path, content, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(path) DO UPDATE SET
                         content = excluded.content,
                         updated_at = excluded.updated_at",
                    params![clean_path, redacted, updated_at],
                )?;
            }
            tx.commit()?;
            ensure_sqlite_files_0600(&self.db_path);
        }

        let groq_key = payload
            .groq_api_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let groq_model = payload
            .groq_model
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());

        if groq_key.is_some() || groq_model.is_some() {
            let mut store = SecretStore::load(secrets_path)?;
            if let Some(key) = groq_key {
                store.save_key("GROQ_API_KEY", key)?;
            }
            if let Some(model) = groq_model {
                store.save_key("GROQ_MODEL", model)?;
            }
        }

        Ok(())
    }

    /// Reads a single note from the local read-only vault snapshot.
    pub fn read_snapshot(&self, path: &str) -> Result<Option<String>, OfflineError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare("SELECT content FROM vault_snapshot WHERE path = ?1")?;
        let mut rows = stmt.query(params![path])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    /// Returns all notes currently stored in the local read-only vault snapshot.
    pub fn list_snapshot(&self) -> Result<BTreeMap<String, String>, OfflineError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt =
            conn.prepare("SELECT path, content FROM vault_snapshot ORDER BY path ASC")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut out = BTreeMap::new();
        for entry in rows {
            let (k, v) = entry?;
            out.insert(k, v);
        }
        Ok(out)
    }

    /// Validates, redacts secrets, and enqueues an offline capture with `synced = 0`.
    pub fn queue_capture(&self, title: &str, body: &str) -> Result<QueuedCapture, OfflineError> {
        let clean_title = title.trim();
        let clean_body = body.trim();
        if clean_title.is_empty() {
            return Err(OfflineError::InvalidInput(
                "el título de la captura no puede estar vacío".to_string(),
            ));
        }
        if clean_body.is_empty() {
            return Err(OfflineError::InvalidInput(
                "el cuerpo de la captura no puede estar vacío".to_string(),
            ));
        }

        let redacted_title = SafetyGuard::redact(clean_title);
        let redacted_body = SafetyGuard::redact(clean_body);
        let id = Uuid::new_v4().to_string();
        let created_at = now_unix_ms() as i64;

        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO captures (id, title, body, created_at, synced)
             VALUES (?1, ?2, ?3, ?4, 0)",
            params![id, redacted_title, redacted_body, created_at],
        )?;
        drop(conn);
        ensure_sqlite_files_0600(&self.db_path);

        Ok(QueuedCapture {
            id,
            title: redacted_title,
            body: redacted_body,
            created_at,
            synced: false,
        })
    }

    /// Lists unsynced captures in chronological order.
    pub fn pending_captures(&self) -> Result<Vec<QueuedCapture>, OfflineError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, title, body, created_at, synced
             FROM captures
             WHERE synced = 0
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let synced_int: i64 = row.get(4)?;
            Ok(QueuedCapture {
                id: row.get(0)?,
                title: row.get(1)?,
                body: row.get(2)?,
                created_at: row.get(3)?,
                synced: synced_int != 0,
            })
        })?;

        let mut captures = Vec::new();
        for row in rows {
            captures.push(row?);
        }
        Ok(captures)
    }

    /// Marks capture `id` as confirmed/synced (`synced = 1`).
    pub fn mark_synced(&self, id: &str) -> Result<(), OfflineError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("UPDATE captures SET synced = 1 WHERE id = ?1", params![id])?;
        drop(conn);
        ensure_sqlite_files_0600(&self.db_path);
        Ok(())
    }

    /// Drains unsynced captures in chronological order, marking `synced = 1` **only**
    /// when `send_fn` returns `Ok(true)` (confirmed `capture_ack`). Stops early on `Err`.
    pub async fn drain_with<F, Fut>(&self, mut send_fn: F) -> Result<DrainReport, OfflineError>
    where
        F: FnMut(QueuedCapture) -> Fut,
        Fut: Future<Output = Result<bool, String>>,
    {
        let sentinel_list = self.clone();
        let pending = tokio::task::spawn_blocking(move || sentinel_list.pending_captures())
            .await
            .map_err(|err| OfflineError::Io(std::io::Error::other(err)))??;
        let mut report = DrainReport::default();

        for capture in pending {
            report.attempted += 1;
            match send_fn(capture.clone()).await {
                Ok(true) => {
                    let sentinel_mark = self.clone();
                    let capture_id = capture.id.clone();
                    tokio::task::spawn_blocking(move || sentinel_mark.mark_synced(&capture_id))
                        .await
                        .map_err(|err| OfflineError::Io(std::io::Error::other(err)))??;
                    report.synced += 1;
                }
                Ok(false) => {
                    report.failed += 1;
                }
                Err(_) => {
                    report.failed += 1;
                    break;
                }
            }
        }

        Ok(report)
    }

    /// Builds a compact read-only system prompt for autonomous sentinel mode on the Moto G31.
    pub fn build_sentinel_system_prompt(&self) -> Result<String, OfflineError> {
        let snapshot = self.list_snapshot()?;
        let mut prompt = String::from(
            "Eres Alfred en modo centinela autónomo ejecutándose en el teléfono Moto G31.\n\
             La PC principal está fuera de línea en este momento.\n\
             Solo tienes acceso de solo lectura al siguiente snapshot de la bóveda; no puedes ejecutar \
             herramientas de la PC ni editar notas directamente.\n\
             Cuando el usuario pida anotar, recordar o capturar algo, confirma brevemente que quedará \
             encolado localmente para sincronizarse en `00-Capturas/` cuando la PC vuelva a conectarse.\n\
             Responde de forma clara, concisa y en español.",
        );

        for &note_path in SNAPSHOT_NOTES_ORDER {
            if let Some(content) = snapshot.get(note_path) {
                let truncated = truncate_chars(content.trim(), MAX_SNAPSHOT_CHARS_PER_NOTE);
                if !truncated.is_empty() {
                    prompt.push_str("\n\n--- ");
                    prompt.push_str(note_path);
                    prompt.push_str(" (solo lectura) ---\n");
                    prompt.push_str(&truncated);
                }
            }
        }

        Ok(prompt)
    }

    /// Sends a non-streaming Groq chat completion request using only `GROQ_API_KEY` from `secrets`.
    pub async fn sentinel_chat(
        &self,
        secrets: &SecretStore,
        user_message: &str,
    ) -> Result<String, OfflineError> {
        let trimmed = user_message.trim();
        if trimmed.is_empty() {
            return Err(OfflineError::InvalidInput(
                "el mensaje del usuario no puede estar vacío".to_string(),
            ));
        }

        let api_key = required_groq_key(secrets)?;
        let model = secrets
            .get("GROQ_MODEL")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(DEFAULT_GROQ_MODEL);

        let extra_secrets = collect_extra_secrets(secrets);
        let safe_user = SafetyGuard::redact_with_secrets(trimmed, &extra_secrets);
        let system_prompt = self.build_sentinel_system_prompt()?;

        let body = json!({
            "model": model,
            "stream": false,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": safe_user }
            ]
        });

        let resp = self
            .http
            .post(&self.groq_chat_url)
            .bearer_auth(&api_key)
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(OfflineError::HttpStatus {
                status: status.as_u16(),
                body: redact_snippet(&err_body, &extra_secrets),
            });
        }

        let parsed: Value = resp
            .json()
            .await
            .map_err(|err| OfflineError::Json(err.to_string()))?;
        let content = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|choice| choice.get("message"))
            .and_then(|msg| msg.get("content"))
            .and_then(Value::as_str)
            .ok_or_else(|| OfflineError::Json("falta choices[0].message.content".to_string()))?;

        Ok(SafetyGuard::redact_with_secrets(content, &extra_secrets))
    }

    /// Transcribes audio bytes via Groq Whisper (`whisper-large-v3-turbo`) using multipart POST.
    pub async fn transcribe_groq_whisper(
        &self,
        secrets: &SecretStore,
        audio_bytes: &[u8],
        filename: &str,
    ) -> Result<String, OfflineError> {
        if audio_bytes.is_empty() {
            return Err(OfflineError::InvalidInput(
                "el archivo de audio está vacío".to_string(),
            ));
        }

        let api_key = required_groq_key(secrets)?;
        let extra_secrets = collect_extra_secrets(secrets);
        let safe_name = sanitize_audio_filename(filename);

        let file_part = Part::bytes(audio_bytes.to_vec()).file_name(safe_name);
        let form = Form::new()
            .text("model", DEFAULT_GROQ_WHISPER_MODEL)
            .part("file", file_part);

        let resp = self
            .http
            .post(&self.groq_whisper_url)
            .bearer_auth(&api_key)
            .multipart(form)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(OfflineError::HttpStatus {
                status: status.as_u16(),
                body: redact_snippet(&err_body, &extra_secrets),
            });
        }

        let parsed: Value = resp
            .json()
            .await
            .map_err(|err| OfflineError::Json(err.to_string()))?;
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| OfflineError::Json("falta campo `text` en respuesta Whisper".to_string()))?;

        Ok(text.to_string())
    }
}

fn required_groq_key(secrets: &SecretStore) -> Result<String, OfflineError> {
    secrets
        .get("GROQ_API_KEY")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .ok_or(OfflineError::MissingApiKey(
            "falta GROQ_API_KEY para modo centinela autónomo",
        ))
}

fn collect_extra_secrets(secrets: &SecretStore) -> Vec<String> {
    let mut out = Vec::new();
    for &key in SECRET_ENV_KEYS {
        if let Some(val) = secrets.get(key).map(str::trim).filter(|v| !v.is_empty()) {
            if !out.iter().any(|existing| existing == val) {
                out.push(val.to_string());
            }
        }
    }
    out
}

fn build_http_client() -> Result<Client, OfflineError> {
    // Ensure a rustls CryptoProvider (`ring`) is installed for cmake-free musl TLS builds
    // (also covers tokio-tungstenite `wss://`).
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.clone().install_default();

    // Bundle webpki-roots directly so static musl builds on Android do not depend on /etc/ssl/certs.
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|err| OfflineError::InvalidInput(format!("error configurando TLS: {err}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    Client::builder()
        .use_preconfigured_tls(tls_config)
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(OfflineError::Http)
}

fn precreate_mode_0600(path: &Path) -> Result<(), OfflineError> {
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let _ = opts.open(path)?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn ensure_sqlite_files_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        for suffix in ["", "-wal", "-shm"] {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(suffix);
            let p = PathBuf::from(os);
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = db_path;
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn redact_snippet(body: &str, extra_secrets: &[String]) -> String {
    let redacted = SafetyGuard::redact_with_secrets(body.trim(), extra_secrets);
    truncate_chars(&redacted, ERROR_BODY_SNIPPET_CHARS)
}

fn sanitize_audio_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let clean: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(64)
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "audio.ogg".to_string()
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
