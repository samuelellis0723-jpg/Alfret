use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, RwLock};

use alfred_core::{LlmRouter, SecretStore};
use axum::body::Body;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::api::auth::{ensure_access_token, tailscale_auth_middleware};
use crate::brain::{BrainOrchestrator, ConfirmationGate, OrchestratorError, SseEvent};
use crate::config::ServerConfig;
use crate::vault::{
    ApiHub, PluginCreate, PluginPatch, SkillPatch, SkillUpsert, SourceCreate, SourcePatch,
    VaultError, VaultGuard, VaultService, WriteOutcome,
};
use crate::voice::{SttError, TtsError, VoiceService};

const KNOWN_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "OPENROUTER_MODEL",
    "GROQ_API_KEY",
    "GROQ_MODEL",
    "GEMINI_API_KEY",
    "GEMINI_MODEL",
    "OPENAI_API_KEY",
    "OPENAI_MODEL",
    "OLLAMA_BASE_URL",
    "OLLAMA_MODEL",
    "OLLAMA_API_KEY",
    "GMAIL_ADDRESS",
    "GMAIL_APP_PASSWORD",
    "CALENDAR_ICS_URL",
];

#[derive(Debug, Error)]
pub enum AppInitError {
    #[error("secret store error: {0}")]
    Secret(#[from] alfred_core::SecretError),
    #[error("orchestrator init error: {0}")]
    Orchestrator(#[from] OrchestratorError),
}

/// Shared application state injected into Axum handlers.
pub struct AppState {
    pub config: ServerConfig,
    pub access_token: String,
    pub vault: VaultService,
    pub guard: VaultGuard,
    pub hub: ApiHub,
    pub voice: VoiceService,
    pub confirm: Arc<ConfirmationGate>,
    pub router: Arc<RwLock<LlmRouter>>,
    pub secrets: Arc<RwLock<SecretStore>>,
    pub orchestrator: BrainOrchestrator,
}

impl AppState {
    /// Initializes all server services from [`ServerConfig`].
    pub fn new(config: ServerConfig) -> Result<Self, AppInitError> {
        let mut secrets_store = SecretStore::load(&config.keys_path)?;
        let access_token = ensure_access_token(&mut secrets_store)?;
        let llm_router = LlmRouter::from_secrets(&secrets_store);

        let vault = VaultService::new(&config.vault_root);
        let guard = VaultGuard::new(&config.vault_root);
        let hub = ApiHub::new(&config.vault_root, &config.config_dir);
        let voice = VoiceService::new(&config.models_dir, &config.tts_cache_dir);
        let confirm = Arc::new(ConfirmationGate::new());
        let router = Arc::new(RwLock::new(llm_router));
        let secrets = Arc::new(RwLock::new(secrets_store));

        let orchestrator = BrainOrchestrator::new(
            &config.db_path,
            vault.clone(),
            guard.clone(),
            hub.clone(),
            Arc::clone(&confirm),
            Arc::clone(&router),
            Arc::clone(&secrets),
        )?;

        Ok(Self {
            config,
            access_token,
            vault,
            guard,
            hub,
            voice,
            confirm,
            router,
            secrets,
            orchestrator,
        })
    }
}

/// Builds the complete Axum router with public `/health`, static PWA fallback,
/// and `/v1/alfred/*` routes protected by [`tailscale_auth_middleware`].
pub fn build_app(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/auth/check", get(auth_check))
        .route("/chat/stream", post(chat_stream))
        .route("/chat/history", get(chat_history))
        .route("/confirm/{conversation_id}", post(confirm_action))
        .route("/brain", get(brain_overview))
        .route("/brain/note", get(read_brain_note).post(write_brain_note))
        .route("/skills", get(list_skills).post(upsert_skill))
        .route("/skills/{name}", patch(update_skill).delete(delete_skill))
        .route("/plugins", get(list_plugins).post(create_plugin))
        .route("/plugins/{id}", patch(update_plugin).delete(delete_plugin))
        .route("/sources", get(list_sources).post(create_source))
        .route("/sources/{id}", patch(update_source).delete(delete_source))
        .route("/sources/{id}/query", post(query_source))
        .route("/keys", get(get_keys).post(save_keys))
        .route("/voice/status", get(voice_status))
        .route("/voice/transcribe", post(voice_transcribe))
        .route("/voice/speak", post(voice_speak))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            tailscale_auth_middleware,
        ));

    let static_service = ServeDir::new(&state.config.static_dir)
        .fallback(ServeFile::new(state.config.static_dir.join("index.html")));

    Router::new()
        .route("/health", get(health))
        .nest("/v1/alfred", protected)
        .fallback_service(static_service)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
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

async fn auth_check() -> Json<Value> {
    Json(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct ChatStreamReq {
    #[serde(default = "default_conv_id")]
    conversation_id: String,
    message: String,
}

fn default_conv_id() -> String {
    "default".to_string()
}

fn default_brain_conv_id() -> String {
    "brain".to_string()
}

async fn chat_stream(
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

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default = "default_conv_id")]
    conversation_id: String,
}

async fn chat_history(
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

#[derive(Deserialize)]
struct ConfirmReq {
    approved: bool,
    #[serde(default)]
    action_id: Option<String>,
}

async fn confirm_action(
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
        crate::brain::GateDecision::Approved(action) => {
            match state.orchestrator.execute_pending_action(&action) {
                Ok(message) => {
                    let _ = state
                        .orchestrator
                        .record_message(&conversation_id, "assistant", &message);
                    Json(json!({ "status": "approved", "message": message })).into_response()
                }
                Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
            }
        }
        crate::brain::GateDecision::Cancelled => {
            Json(json!({ "status": "cancelled" })).into_response()
        }
        crate::brain::GateDecision::Expired => {
            Json(json!({ "status": "expired" })).into_response()
        }
        crate::brain::GateDecision::Ambiguous => {
            Json(json!({ "status": "ambiguous" })).into_response()
        }
        crate::brain::GateDecision::NoPending => api_error(
            StatusCode::NOT_FOUND,
            "no pending confirmation for conversation",
        ),
    }
}

async fn brain_overview(State(state): State<Arc<AppState>>) -> Response {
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

#[derive(Deserialize)]
struct NotePathQuery {
    path: String,
}

async fn read_brain_note(
    State(state): State<Arc<AppState>>,
    Query(q): Query<NotePathQuery>,
) -> Response {
    match state.vault.read_note(&q.path) {
        Ok(note) => Json(note).into_response(),
        Err(err) => vault_err_response(err),
    }
}

#[derive(Deserialize)]
struct WriteNoteReq {
    path: String,
    content: String,
    #[serde(default)]
    conversation_id: Option<String>,
}

async fn write_brain_note(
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
                crate::brain::PendingAction::new(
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

async fn list_skills(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_skills() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn upsert_skill(
    State(state): State<Arc<AppState>>,
    Json(input): Json<SkillUpsert>,
) -> Response {
    match state.hub.upsert_skill(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn update_skill(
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

async fn delete_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Response {
    match state.hub.delete_skill(&name) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "skill not found"),
        Err(err) => vault_err_response(err),
    }
}

async fn list_plugins(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_plugins() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn create_plugin(
    State(state): State<Arc<AppState>>,
    Json(input): Json<PluginCreate>,
) -> Response {
    match state.hub.create_plugin(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn update_plugin(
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

async fn delete_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.hub.delete_plugin(&id) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "plugin not found"),
        Err(err) => vault_err_response(err),
    }
}

async fn list_sources(State(state): State<Arc<AppState>>) -> Response {
    match state.hub.list_sources() {
        Ok(items) => Json(items).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn create_source(
    State(state): State<Arc<AppState>>,
    Json(input): Json<SourceCreate>,
) -> Response {
    match state.hub.create_source(input) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(err) => vault_err_response(err),
    }
}

async fn update_source(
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

async fn delete_source(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.hub.delete_source(&id) {
        Ok(true) => Json(json!({ "deleted": true })).into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "source not found"),
        Err(err) => vault_err_response(err),
    }
}

#[derive(Deserialize)]
struct SourceQueryReq {
    #[serde(default)]
    query: String,
    #[serde(default)]
    allow_disabled: bool,
}

async fn query_source(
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

#[derive(Serialize)]
struct KeysSummaryResponse {
    keys: Vec<alfred_core::MaskedKey>,
    gmail_configured: bool,
    calendar_configured: bool,
    providers: Vec<String>,
}

fn build_keys_summary(secrets: &SecretStore, router: &LlmRouter) -> KeysSummaryResponse {
    let gmail_configured = secrets
        .get("GMAIL_ADDRESS")
        .is_some_and(|v| !v.trim().is_empty())
        && secrets
            .get("GMAIL_APP_PASSWORD")
            .is_some_and(|v| !v.trim().is_empty());
    let calendar_configured = secrets
        .get("CALENDAR_ICS_URL")
        .is_some_and(|v| !v.trim().is_empty());

    KeysSummaryResponse {
        keys: secrets.masked_summary(KNOWN_KEYS),
        gmail_configured,
        calendar_configured,
        providers: router.configured_providers(),
    }
}

async fn get_keys(State(state): State<Arc<AppState>>) -> Response {
    let Ok(secrets) = state.secrets.read() else {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "secrets lock poisoned");
    };
    let Ok(router) = state.router.read() else {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, "router lock poisoned");
    };
    Json(build_keys_summary(&secrets, &router)).into_response()
}

#[derive(Deserialize)]
struct SaveKeysReq {
    #[serde(default)]
    keys: BTreeMap<String, String>,
    key: Option<String>,
    value: Option<String>,
}

async fn save_keys(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<SaveKeysReq>,
) -> Response {
    if let (Some(k), Some(v)) = (req.key.take(), req.value.take()) {
        req.keys.insert(k, v);
    }

    // Validate all entries before mutating or persisting anything.
    let mut validated = Vec::new();
    for (k, v) in req.keys {
        if k == crate::api::auth::ALFRED_ACCESS_TOKEN_KEY {
            continue;
        }
        if k.is_empty() || k.contains('=') || k.contains('\n') || k.contains('\r') {
            return api_error(StatusCode::BAD_REQUEST, &format!("invalid key `{k}`"));
        }
        let trimmed = v.trim().to_string();
        if trimmed.contains('\n') || trimmed.contains('\r') {
            return api_error(
                StatusCode::BAD_REQUEST,
                "secret value must not contain newlines",
            );
        }
        validated.push((k, trimmed));
    }

    let mut secrets = match state.secrets.write() {
        Ok(guard) => guard,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "secrets lock poisoned"),
    };

    let mut mutated = false;
    for (k, v) in validated {
        let res = if v.is_empty() {
            secrets.delete_key(&k)
        } else {
            secrets.save_key(&k, &v)
        };
        if let Err(err) = res {
            // Best-effort router reload if any earlier key was already persisted.
            if mutated {
                if let Ok(mut router_guard) = state.router.write() {
                    *router_guard = LlmRouter::from_secrets(&secrets);
                }
            }
            return api_error(StatusCode::BAD_REQUEST, &err.to_string());
        }
        mutated = true;
    }

    let new_router = LlmRouter::from_secrets(&secrets);
    let mut router_guard = match state.router.write() {
        Ok(guard) => guard,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "router lock poisoned"),
    };
    *router_guard = new_router;

    Json(build_keys_summary(&secrets, &router_guard)).into_response()
}

async fn voice_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let stt = state.voice.stt.status();
    Json(json!({
        "stt": stt,
        "tts": {
            "enabled": true,
            "cache_dir": state.config.tts_cache_dir,
        }
    }))
}

async fn voice_transcribe(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Response {
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut mime = "audio/wav".to_string();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or_default().to_string();
        if name == "audio" || name == "file" {
            if let Some(ct) = field.content_type() {
                mime = ct.to_string();
            }
            match field.bytes().await {
                Ok(b) => {
                    audio_bytes = Some(b.to_vec());
                    break;
                }
                Err(err) => {
                    return api_error(
                        StatusCode::BAD_REQUEST,
                        &format!("failed to read multipart audio: {err}"),
                    );
                }
            }
        }
    }

    let Some(bytes) = audio_bytes else {
        return api_error(StatusCode::BAD_REQUEST, "missing 'audio' or 'file' field");
    };

    match state.voice.stt.transcribe(&bytes, &mime).await {
        Ok(transcript) => Json(transcript).into_response(),
        Err(SttError::ModelNotInstalled { path }) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("STT model not installed at {}", path.display()),
        ),
        Err(err) => api_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

#[derive(Deserialize)]
struct SpeakReq {
    text: String,
    voice: Option<String>,
}

async fn voice_speak(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SpeakReq>,
) -> Response {
    match state
        .voice
        .tts
        .synthesize_mp3(&req.text, req.voice.as_deref())
        .await
    {
        Ok((mp3_bytes, chosen_voice, cache_hit)) => {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("audio/mpeg"),
            );
            if let Ok(val) = HeaderValue::from_str(&chosen_voice) {
                headers.insert("X-Alfred-Voice", val);
            }
            headers.insert(
                "X-Alfred-Cache-Hit",
                HeaderValue::from_static(if cache_hit { "true" } else { "false" }),
            );
            (StatusCode::OK, headers, Body::from(mp3_bytes)).into_response()
        }
        Err(TtsError::EmptyText) => api_error(StatusCode::BAD_REQUEST, "text cannot be empty"),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, &err.to_string()),
    }
}

fn vault_err_response(err: VaultError) -> Response {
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

fn api_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
