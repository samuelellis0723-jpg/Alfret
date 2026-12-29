use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alfred_core::{ChatMessage, ChatRequest, LlmDelta, LlmRouter, Role, SafetyGuard, SecretStore, ToolCall, ToolDef};
use futures_util::StreamExt;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::sync::mpsc;

use crate::config::database::open_and_init_db;
use crate::services::brain::confirm::{ConfirmationGate, GateDecision, PendingAction};
use crate::services::noca::{NocaControllers, NocaError, PowerAction};
use crate::services::vault::{ApiHub, VaultGuard, VaultService, WriteOutcome};

const MAX_TOOL_ROUNDS: usize = 5;
const HISTORY_LIMIT: usize = 30;
const NOCA_BLOCKING_TIMEOUT: Duration = Duration::from_secs(15);

/// Errors returned by [`BrainOrchestrator`].
#[derive(Debug, Error)]
pub enum OrchestratorError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("vault error: {0}")]
    Vault(#[from] crate::services::vault::VaultError),
    #[error("noca error: {0}")]
    Noca(#[from] NocaError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Persisted chat message stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: i64,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub created_at: i64,
}

/// Server-Sent Event emitted during a streaming chat turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SseEvent {
    Meta {
        conversation_id: String,
        onboarding_pending: bool,
        providers: Vec<String>,
    },
    Delta {
        text: String,
    },
    Tool {
        name: String,
        status: String,
        detail: String,
    },
    Confirm {
        id: String,
        kind: String,
        description: String,
        path: String,
        reason: String,
    },
    Done {
        conversation_id: String,
    },
    Error {
        message: String,
    },
}

/// Coordinates LLM streaming, graph-first vault context, dynamic API tools,
/// confirmation gating, and SQLite conversation persistence.
#[derive(Clone)]
pub struct BrainOrchestrator {
    db: Arc<Mutex<Connection>>,
    pub vault: VaultService,
    pub guard: VaultGuard,
    pub hub: ApiHub,
    pub confirm: Arc<ConfirmationGate>,
    pub noca: NocaControllers,
    pub router: Arc<RwLock<LlmRouter>>,
    pub secrets: Arc<RwLock<SecretStore>>,
}

impl BrainOrchestrator {
    /// Initializes SQLite (WAL mode + `busy_timeout = 5000`) and creates a new [`BrainOrchestrator`].
    pub fn new(
        db_path: impl Into<PathBuf>,
        vault: VaultService,
        guard: VaultGuard,
        hub: ApiHub,
        confirm: Arc<ConfirmationGate>,
        router: Arc<RwLock<LlmRouter>>,
        secrets: Arc<RwLock<SecretStore>>,
    ) -> Result<Self, OrchestratorError> {
        let db_path = db_path.into();
        let conn = open_and_init_db(&db_path)?;
        Ok(Self {
            db: Arc::new(Mutex::new(conn)),
            vault,
            guard,
            hub,
            confirm,
            noca: NocaControllers::new(),
            router,
            secrets,
        })
    }

    /// Replaces the [`NocaControllers`] bundle used by this orchestrator.
    pub fn with_noca(mut self, noca: NocaControllers) -> Self {
        self.noca = noca;
        self
    }

    /// Returns persisted messages for `conv_id` in chronological order.
    pub fn chat_history(&self, conv_id: &str) -> Result<Vec<StoredMessage>, OrchestratorError> {
        let conn = self.db.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, conversation_id, role, content, created_at
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![conv_id], |row| {
            Ok(StoredMessage {
                id: row.get(0)?,
                conversation_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Executes an already-approved [`PendingAction`] (e.g. from `ConfirmationGate`).
    pub async fn execute_pending_action(
        &self,
        action: &PendingAction,
    ) -> Result<String, OrchestratorError> {
        match action.kind.as_str() {
            "write_vault_note" => {
                let path = action
                    .payload
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let content = action
                    .payload
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.guard.write_note(path, content, true)? {
                    WriteOutcome::Written { path } => {
                        Ok(format!("Nota `{path}` actualizada tras tu confirmación."))
                    }
                    WriteOutcome::RequiresApproval { path, reason } => Ok(format!(
                        "No se pudo escribir `{path}`: {reason}."
                    )),
                }
            }
            "delete_vault_note" => {
                let path = action
                    .payload
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.guard.delete_note(path, true)? {
                    WriteOutcome::Written { path } => {
                        Ok(format!("Nota `{path}` eliminada tras tu confirmación."))
                    }
                    WriteOutcome::RequiresApproval { path, reason } => Ok(format!(
                        "No se pudo eliminar `{path}`: {reason}."
                    )),
                }
            }
            "terminal_exec" => {
                let extra_secrets = self
                    .secrets
                    .read()
                    .map(|s| s.all_secret_values())
                    .unwrap_or_default();
                let out = self
                    .noca
                    .terminal
                    .execute_approved_with_secrets(action, &extra_secrets)
                    .await?;
                let code = out
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "señal".to_string());
                let mut msg = format!("Comando ejecutado (código {code}).");
                if !out.stdout.is_empty() {
                    msg.push_str(&format!("\nstdout:\n{}", out.stdout));
                }
                if !out.stderr.is_empty() {
                    msg.push_str(&format!("\nstderr:\n{}", out.stderr));
                }
                if out.truncated {
                    msg.push_str("\n[salida truncada a 16 KiB]");
                }
                Ok(msg)
            }
            "computer_power" => {
                let computer = self.noca.computer.clone();
                let action_owned = action.clone();
                let res = tokio::time::timeout(
                    NOCA_BLOCKING_TIMEOUT,
                    tokio::task::spawn_blocking(move || {
                        computer.execute_approved_power(&action_owned)
                    }),
                )
                .await
                .map_err(|_| NocaError::Timeout(NOCA_BLOCKING_TIMEOUT.as_secs()))?
                .map_err(|e| NocaError::Execution(format!("error en tarea bloqueante: {e}")))??;
                Ok(res)
            }
            "computer_input" => {
                let computer = self.noca.computer.clone();
                let action_owned = action.clone();
                let res = tokio::time::timeout(
                    NOCA_BLOCKING_TIMEOUT,
                    tokio::task::spawn_blocking(move || {
                        computer.execute_approved_input(&action_owned)
                    }),
                )
                .await
                .map_err(|_| NocaError::Timeout(NOCA_BLOCKING_TIMEOUT.as_secs()))?
                .map_err(|e| NocaError::Execution(format!("error en tarea bloqueante: {e}")))??;
                Ok(res)
            }
            other => Ok(format!("Acción `{other}` confirmada, sin manejador registrado.")),
        }
    }

    /// Appends a message to SQLite for `conv_id`, creating the conversation row if needed.
    pub fn record_message(
        &self,
        conv_id: &str,
        role: &str,
        content: &str,
    ) -> Result<(), OrchestratorError> {
        let conn = self.db.lock().expect("sqlite mutex poisoned");
        let now = now_unix_secs();
        conn.execute(
            "INSERT INTO conversations (id, title, created_at, updated_at)
             VALUES (?1, '', ?2, ?2)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at",
            params![conv_id, now],
        )?;
        conn.execute(
            "INSERT INTO messages (conversation_id, role, content, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![conv_id, role, content, now],
        )?;
        Ok(())
    }

    /// Runs a streaming chat turn on a background task and returns a channel of [`SseEvent`]s.
    pub fn stream_chat(&self, conv_id: String, user_message: String) -> mpsc::Receiver<SseEvent> {
        let (tx, rx) = mpsc::channel(64);
        let this = self.clone();

        tokio::spawn(async move {
            this.run_turn(&conv_id, &user_message, &tx).await;
        });

        rx
    }

    async fn run_turn(&self, conv_id: &str, user_message: &str, tx: &mpsc::Sender<SseEvent>) {
        let providers = self
            .router
            .read()
            .map(|r| r.configured_providers())
            .unwrap_or_default();
        let onboarding_pending = self.vault.is_onboarding_pending();

        let _ = tx
            .send(SseEvent::Meta {
                conversation_id: conv_id.to_string(),
                onboarding_pending,
                providers,
            })
            .await;

        if let Err(err) = self.record_message(conv_id, "user", user_message) {
            let _ = tx
                .send(SseEvent::Error {
                    message: format!("Error guardando mensaje: {err}"),
                })
                .await;
            return;
        }

        // 1. Check ConfirmationGate before calling any LLM.
        match self.confirm.resolve(conv_id, user_message) {
            GateDecision::Approved(action) => {
                let msg = match self.execute_pending_action(&action).await {
                    Ok(ok) => ok,
                    Err(err) => format!("Error ejecutando acción confirmada: {err}"),
                };
                let _ = self.record_message(conv_id, "assistant", &msg);
                let _ = tx.send(SseEvent::Delta { text: msg }).await;
                let _ = tx
                    .send(SseEvent::Done {
                        conversation_id: conv_id.to_string(),
                    })
                    .await;
                return;
            }
            GateDecision::Ambiguous => {
                let msg = "Respuesta ambigua: la acción pendiente fue descartada y no se ejecutó. Si deseas intentarlo de nuevo, indícamelo claramente.".to_string();
                let _ = self.record_message(conv_id, "assistant", &msg);
                let _ = tx.send(SseEvent::Delta { text: msg }).await;
                let _ = tx
                    .send(SseEvent::Done {
                        conversation_id: conv_id.to_string(),
                    })
                    .await;
                return;
            }
            GateDecision::Cancelled => {
                let msg = "Acción cancelada. No se realizaron cambios.".to_string();
                let _ = self.record_message(conv_id, "assistant", &msg);
                let _ = tx.send(SseEvent::Delta { text: msg }).await;
                let _ = tx
                    .send(SseEvent::Done {
                        conversation_id: conv_id.to_string(),
                    })
                    .await;
                return;
            }
            GateDecision::Expired => {
                let msg = "La confirmación expiró (tiempo límite superado). La acción pendiente fue descartada y no se ejecutó.".to_string();
                let _ = self.record_message(conv_id, "assistant", &msg);
                let _ = tx.send(SseEvent::Delta { text: msg }).await;
                let _ = tx
                    .send(SseEvent::Done {
                        conversation_id: conv_id.to_string(),
                    })
                    .await;
                return;
            }
            GateDecision::NoPending => {}
        }

        // 2. Build graph-first system prompt + dynamic skills/sources.
        // VaultService::build_system_prompt already injects onboarding interview instructions when pending.
        let skills_summary = self.hub.active_skills_summary().unwrap_or_default();
        let sources_prompt = self.hub.enabled_sources_prompt();
        let system_prompt = match self.vault.build_system_prompt(
            user_message,
            &skills_summary,
            &sources_prompt,
        ) {
            Ok(p) => p,
            Err(err) => {
                let _ = tx
                    .send(SseEvent::Error {
                        message: format!("Error construyendo contexto de bóveda: {err}"),
                    })
                    .await;
                return;
            }
        };

        // 3. Build conversation history + tool definitions.
        let mut messages = vec![ChatMessage {
            role: Role::System,
            content: system_prompt,
            tool_call_id: None,
            tool_calls: Vec::new(),
        }];

        if let Ok(history) = self.chat_history(conv_id) {
            let start = history.len().saturating_sub(HISTORY_LIMIT);
            for item in &history[start..] {
                let role = match item.role.as_str() {
                    "assistant" => Role::Assistant,
                    "system" => Role::System,
                    "tool" => Role::Tool,
                    _ => Role::User,
                };
                messages.push(ChatMessage {
                    role,
                    content: item.content.clone(),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                });
            }
        }

        let mut tools = builtin_vault_tools();
        tools.extend(builtin_noca_tools());
        tools.extend(self.hub.dynamic_tool_defs());

        // 4. Bounded LLM + tool-call loop.
        let mut final_assistant_text = String::new();
        for _round in 0..MAX_TOOL_ROUNDS {
            let router = match self.router.read().map(|guard| guard.clone()).map_err(|_| ()) {
                Ok(r) => r,
                Err(()) => {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: "LLM router lock poisoned".to_string(),
                        })
                        .await;
                    return;
                }
            };

            let req = ChatRequest {
                messages: messages.clone(),
                tools: tools.clone(),
                model: None,
                temperature: None,
                max_tokens: None,
            };

            let mut stream = match router.stream_chat(req).await {
                Ok(s) => s,
                Err(err) => {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: format!("Error del proveedor LLM: {err}"),
                        })
                        .await;
                    return;
                }
            };

            let mut round_text = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();

            while let Some(item) = stream.next().await {
                match item {
                    Ok(LlmDelta::Text(delta)) => {
                        round_text.push_str(&delta);
                        let _ = tx.send(SseEvent::Delta { text: delta }).await;
                    }
                    Ok(LlmDelta::ToolCall(tc)) => {
                        tool_calls.push(tc);
                    }
                    Ok(LlmDelta::Done) => break,
                    Ok(LlmDelta::Error(msg)) => {
                        let _ = tx.send(SseEvent::Error { message: msg }).await;
                        return;
                    }
                    Err(err) => {
                        let _ = tx
                            .send(SseEvent::Error {
                                message: format!("Error en stream LLM: {err}"),
                            })
                            .await;
                        return;
                    }
                }
            }

            if tool_calls.is_empty() {
                final_assistant_text.push_str(&round_text);
                break;
            }

            messages.push(ChatMessage {
                role: Role::Assistant,
                content: round_text,
                tool_call_id: None,
                tool_calls: tool_calls.clone(),
            });

            for tc in tool_calls {
                let _ = tx
                    .send(SseEvent::Tool {
                        name: tc.name.clone(),
                        status: "running".to_string(),
                        detail: String::new(),
                    })
                    .await;

                let raw_output = self.run_tool_call(conv_id, &tc, tx).await;
                let extra_secrets = self
                    .secrets
                    .read()
                    .map(|s| s.all_secret_values())
                    .unwrap_or_default();
                let redacted = SafetyGuard::redact_with_secrets(&raw_output, &extra_secrets);

                let _ = tx
                    .send(SseEvent::Tool {
                        name: tc.name.clone(),
                        status: "done".to_string(),
                        detail: redacted.chars().take(240).collect(),
                    })
                    .await;

                messages.push(ChatMessage {
                    role: Role::Tool,
                    content: redacted,
                    tool_call_id: Some(tc.id),
                    tool_calls: Vec::new(),
                });
            }
        }

        if !final_assistant_text.is_empty() {
            let _ = self.record_message(conv_id, "assistant", &final_assistant_text);
        }

        let _ = tx
            .send(SseEvent::Done {
                conversation_id: conv_id.to_string(),
            })
            .await;
    }

    /// Executes a single LLM tool call (vault or dynamic API hub) and emits any confirmation events.
    pub async fn run_tool_call(
        &self,
        conv_id: &str,
        tc: &ToolCall,
        tx: &mpsc::Sender<SseEvent>,
    ) -> String {
        match tc.name.as_str() {
            "read_vault_note" => {
                let path = tc
                    .arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.vault.read_note(path) {
                    Ok(note) => note.content,
                    Err(err) => format!("Error leyendo `{path}`: {err}"),
                }
            }
            "list_vault_tree" => match self.vault.list_tree() {
                Ok(tree) => serde_json::to_string_pretty(&tree).unwrap_or_default(),
                Err(err) => format!("Error listando bóveda: {err}"),
            },
            "write_vault_note" => {
                let path = tc
                    .arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let content = tc
                    .arguments
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.guard.write_note(path, content, false) {
                    Ok(WriteOutcome::Written { path }) => {
                        format!("Nota `{path}` escrita correctamente.")
                    }
                    Ok(WriteOutcome::RequiresApproval { path, reason }) => {
                        let action = self.confirm.propose(
                            conv_id,
                            PendingAction::new(
                                "write_vault_note",
                                format!("Escribir nota protegida `{path}`"),
                                json!({ "path": path, "content": content }),
                            ),
                        );
                        let _ = tx
                            .send(SseEvent::Confirm {
                                id: action.id,
                                kind: action.kind,
                                description: action.description,
                                path: path.clone(),
                                reason: reason.clone(),
                            })
                            .await;
                        format!(
                            "Aprobación requerida para `{path}` ({reason}). Se solicitó confirmación al usuario; espera su respuesta explícita."
                        )
                    }
                    Err(err) => format!("Error escribiendo `{path}`: {err}"),
                }
            }
            "query_custom_api" => {
                let source = tc
                    .arguments
                    .get("source_id")
                    .or_else(|| tc.arguments.get("source"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let query = tc
                    .arguments
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.hub.query_source(source, query, false).await {
                    Ok(res) => serde_json::to_string(&res).unwrap_or(res.data),
                    Err(err) => format!("Error consultando fuente `{source}`: {err}"),
                }
            }
            "system_status" => {
                let computer = self.noca.computer.clone();
                match tokio::task::spawn_blocking(move || computer.system_status()).await {
                    Ok(status) => serde_json::to_string(&status).unwrap_or_default(),
                    Err(err) => format!("Error leyendo estado del sistema: {err}"),
                }
            }
            "browser_open" => {
                let url = tc
                    .arguments
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.noca.browser.open_url(url) {
                    Ok(msg) => msg,
                    Err(err) => format!("Error abriendo URL: {err}"),
                }
            }
            "terminal_run" => {
                let command = tc
                    .arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let cwd = tc.arguments.get("cwd").and_then(Value::as_str);
                let extra_secrets = self
                    .secrets
                    .read()
                    .map(|s| s.all_secret_values())
                    .unwrap_or_default();
                match self
                    .noca
                    .terminal
                    .prepare_command_with_secrets(command, cwd, &extra_secrets)
                {
                    Ok(pending) => {
                        let action = self.confirm.propose(conv_id, pending);
                        let reason = "Ejecución de comando en terminal requiere confirmación explícita".to_string();
                        let _ = tx
                            .send(SseEvent::Confirm {
                                id: action.id,
                                kind: action.kind,
                                description: action.description,
                                path: cwd.unwrap_or_default().to_string(),
                                reason: reason.clone(),
                            })
                            .await;
                        format!(
                            "Aprobación requerida para ejecutar comando en terminal ({reason}). Espera la confirmación explícita del usuario."
                        )
                    }
                    Err(err) => format!("Comando rechazado: {err}"),
                }
            }
            "computer_power" => {
                let raw_action = tc
                    .arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(power) = PowerAction::parse_str(raw_action) else {
                    return format!(
                        "Acción de energía inválida `{raw_action}`. Opciones: lock, suspend, reboot, poweroff."
                    );
                };
                let pending = self.noca.computer.prepare_power_action(power);
                let action = self.confirm.propose(conv_id, pending);
                let reason = "Acción de energía del equipo requiere confirmación explícita".to_string();
                let _ = tx
                    .send(SseEvent::Confirm {
                        id: action.id,
                        kind: action.kind,
                        description: action.description,
                        path: String::new(),
                        reason: reason.clone(),
                    })
                    .await;
                format!(
                    "Aprobación requerida para {} ({reason}). Espera la confirmación explícita del usuario.",
                    power.description()
                )
            }
            other => format!("Herramienta desconocida: `{other}`"),
        }
    }
}

fn builtin_vault_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_vault_note".to_string(),
            description: "Lee el contenido completo de una nota Markdown (.md) de la bóveda.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Ruta relativa de la nota .md dentro de la bóveda." }
                },
                "required": ["path"]
            }),
        },
        ToolDef {
            name: "write_vault_note".to_string(),
            description: "Escribe o actualiza una nota Markdown (.md) en la bóveda respetando permisos mixtos.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Ruta relativa de la nota .md dentro de la bóveda." },
                    "content": { "type": "string", "description": "Contenido completo en Markdown." }
                },
                "required": ["path", "content"]
            }),
        },
        ToolDef {
            name: "list_vault_tree".to_string(),
            description: "Lista las carpetas y notas disponibles en la bóveda.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
    ]
}

fn builtin_noca_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "system_status".to_string(),
            description: "Consulta métricas reales del equipo (CPU, RAM, swap, uptime, hostname y sistema operativo).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDef {
            name: "browser_open".to_string(),
            description: "Abre una URL pública http/https en el navegador del escritorio tras validar protección SSRF.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL pública http:// o https://." }
                },
                "required": ["url"]
            }),
        },
        ToolDef {
            name: "terminal_run".to_string(),
            description: "Propone ejecutar un comando de terminal. Siempre solicita confirmación explícita del usuario antes de ejecutarse.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Comando de shell a proponer." },
                    "cwd": { "type": "string", "description": "Directorio de trabajo opcional." }
                },
                "required": ["command"]
            }),
        },
        ToolDef {
            name: "computer_power".to_string(),
            description: "Propone una acción de energía del equipo (lock, suspend, reboot, poweroff). Siempre requiere confirmación explícita.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["lock", "suspend", "reboot", "poweroff"],
                        "description": "Acción de energía a proponer."
                    }
                },
                "required": ["action"]
            }),
        },
    ]
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
