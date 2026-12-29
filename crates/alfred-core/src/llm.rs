use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::time::Duration;

use futures_util::stream::{self, Stream, StreamExt};
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tokio::time::Instant;

use crate::secrets::SecretStore;
use crate::types::{ChatMessage, ChatRequest, LlmDelta, ProviderConfig, ProviderId, ToolCall, ToolDef};

const DEFAULT_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(15);

/// Result alias for [`LlmRouter`] operations.
pub type Result<T> = std::result::Result<T, LlmError>;

/// Errors returned by [`LlmRouter`].
#[derive(Debug, Error)]
pub enum LlmError {
    #[error("no LLM providers configured")]
    NoProvidersConfigured,
    #[error("all LLM providers failed: {0}")]
    AllProvidersFailed(String),
    #[error("HTTP error calling LLM provider: {0}")]
    Http(#[from] reqwest::Error),
    #[error("JSON error parsing LLM payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("LLM stream error: {0}")]
    Stream(String),
    #[error("timed out waiting for first byte from LLM provider")]
    Timeout,
}

#[derive(Debug, Clone)]
struct ResolvedProvider {
    config: ProviderConfig,
    api_key: Option<String>,
}

/// Native OpenAI-compatible streaming LLM router with ordered failover.
#[derive(Debug, Clone)]
pub struct LlmRouter {
    client: Client,
    providers: Vec<ResolvedProvider>,
    first_byte_timeout: Duration,
}

impl LlmRouter {
    /// Builds an [`LlmRouter`] from a [`SecretStore`] using the standard provider priority order:
    /// OpenRouter -> Groq -> Gemini -> OpenAI -> Ollama (optional).
    pub fn from_secrets(secrets: &SecretStore) -> Self {
        let mut providers = Vec::new();

        if let Some(key) = non_empty_secret(secrets, "OPENROUTER_API_KEY") {
            let model = non_empty_secret(secrets, "OPENROUTER_MODEL")
                .unwrap_or_else(|| "deepseek/deepseek-v4.1-flash-1214".to_string());
            providers.push(ResolvedProvider {
                config: ProviderConfig {
                    id: ProviderId::OpenRouter,
                    base_url: "https://openrouter.ai/api/v1".to_string(),
                    model,
                    api_key_env: "OPENROUTER_API_KEY".to_string(),
                    enabled: true,
                },
                api_key: Some(key),
            });
        }

        if let Some(key) = non_empty_secret(secrets, "GROQ_API_KEY") {
            let model = non_empty_secret(secrets, "GROQ_MODEL")
                .unwrap_or_else(|| "llama-3.3-70b-versatile".to_string());
            providers.push(ResolvedProvider {
                config: ProviderConfig {
                    id: ProviderId::Groq,
                    base_url: "https://api.groq.com/openai/v1".to_string(),
                    model,
                    api_key_env: "GROQ_API_KEY".to_string(),
                    enabled: true,
                },
                api_key: Some(key),
            });
        }

        if let Some(key) = non_empty_secret(secrets, "GEMINI_API_KEY") {
            let model = non_empty_secret(secrets, "GEMINI_MODEL")
                .unwrap_or_else(|| "gemini-2.5-flash".to_string());
            providers.push(ResolvedProvider {
                config: ProviderConfig {
                    id: ProviderId::Gemini,
                    base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
                    model,
                    api_key_env: "GEMINI_API_KEY".to_string(),
                    enabled: true,
                },
                api_key: Some(key),
            });
        }

        if let Some(key) = non_empty_secret(secrets, "OPENAI_API_KEY") {
            let model = non_empty_secret(secrets, "OPENAI_MODEL")
                .unwrap_or_else(|| "gpt-4o-mini".to_string());
            providers.push(ResolvedProvider {
                config: ProviderConfig {
                    id: ProviderId::Custom("openai".to_string()),
                    base_url: "https://api.openai.com/v1".to_string(),
                    model,
                    api_key_env: "OPENAI_API_KEY".to_string(),
                    enabled: true,
                },
                api_key: Some(key),
            });
        }

        if let Some(base_url) = non_empty_secret(secrets, "OLLAMA_BASE_URL") {
            let model = non_empty_secret(secrets, "OLLAMA_MODEL")
                .unwrap_or_else(|| "llama3.2".to_string());
            let api_key = non_empty_secret(secrets, "OLLAMA_API_KEY");
            providers.push(ResolvedProvider {
                config: ProviderConfig {
                    id: ProviderId::Custom("ollama".to_string()),
                    base_url,
                    model,
                    api_key_env: "OLLAMA_API_KEY".to_string(),
                    enabled: true,
                },
                api_key,
            });
        }

        Self {
            client: Client::new(),
            providers,
            first_byte_timeout: DEFAULT_FIRST_BYTE_TIMEOUT,
        }
    }

    /// Builds an [`LlmRouter`] from explicit [`ProviderConfig`] entries and a first-byte timeout.
    pub fn with_providers(providers: Vec<ProviderConfig>, first_byte_timeout: Duration) -> Self {
        let resolved = providers
            .into_iter()
            .filter(|p| p.enabled)
            .map(|config| {
                let api_key = std::env::var(&config.api_key_env)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                ResolvedProvider { config, api_key }
            })
            .collect();

        Self {
            client: Client::new(),
            providers: resolved,
            first_byte_timeout,
        }
    }

    /// Returns the ordered list of configured provider names.
    pub fn configured_providers(&self) -> Vec<String> {
        self.providers
            .iter()
            .map(|p| provider_name(&p.config.id).to_string())
            .collect()
    }

    /// Sends a streaming chat completion request, failing over across configured providers on
    /// `429`, `5xx`, connection/request errors, or first-byte timeouts.
    pub async fn stream_chat(
        &self,
        req: ChatRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<LlmDelta>> + Send>>> {
        if self.providers.is_empty() {
            return Err(LlmError::NoProvidersConfigured);
        }

        let mut failures = Vec::new();

        for provider in &self.providers {
            match self.try_provider_stream(provider, &req).await {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    failures.push(format!(
                        "{}: {err}",
                        provider_name(&provider.config.id)
                    ));
                }
            }
        }

        Err(LlmError::AllProvidersFailed(failures.join("; ")))
    }

    async fn try_provider_stream(
        &self,
        provider: &ResolvedProvider,
        req: &ChatRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<LlmDelta>> + Send>>> {
        let url = format!(
            "{}/chat/completions",
            provider.config.base_url.trim_end_matches('/')
        );
        let model = req
            .model
            .clone()
            .unwrap_or_else(|| provider.config.model.clone());

        let payload = OpenAiChatRequest {
            model,
            messages: req.messages.iter().map(OpenAiMessage::from).collect(),
            stream: true,
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            tools: req.tools.iter().map(OpenAiTool::from).collect(),
        };

        let mut builder = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .json(&payload);

        if let Some(key) = &provider.api_key {
            builder = builder.bearer_auth(key);
        }

        if provider.config.id == ProviderId::OpenRouter {
            builder = builder
                .header("HTTP-Referer", "https://alfred.local")
                .header("X-Title", "Alfred");
        }

        let deadline = Instant::now() + self.first_byte_timeout;

        let response = tokio::time::timeout_at(deadline, builder.send())
            .await
            .map_err(|_| LlmError::Timeout)??;

        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Stream(format!("HTTP {status}: {body}")));
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Stream(format!("HTTP {status}: {body}")));
        }

        let mut byte_stream = Box::pin(response.bytes_stream());
        let first_chunk = match tokio::time::timeout_at(deadline, byte_stream.next()).await {
            Ok(Some(Ok(bytes))) => Some(bytes),
            Ok(Some(Err(err))) => return Err(LlmError::Http(err)),
            Ok(None) => None,
            Err(_) => return Err(LlmError::Timeout),
        };

        let mut state = SseParserState {
            byte_stream,
            buffer: Vec::new(),
            pending: VecDeque::new(),
            tool_calls: BTreeMap::new(),
            finished: false,
        };

        if let Some(chunk) = first_chunk {
            state.push_bytes(&chunk);
        } else {
            state.finished = true;
            state.pending.push_back(Ok(LlmDelta::Done));
        }

        let out_stream = stream::unfold(state, |mut state| async move {
            loop {
                if let Some(item) = state.pending.pop_front() {
                    return Some((item, state));
                }

                if state.finished {
                    return None;
                }

                match state.byte_stream.next().await {
                    Some(Ok(chunk)) => state.push_bytes(&chunk),
                    Some(Err(err)) => {
                        state.finished = true;
                        return Some((Err(LlmError::Http(err)), state));
                    }
                    None => {
                        state.flush_remaining();
                        state.finished = true;
                    }
                }
            }
        });

        Ok(Box::pin(out_stream))
    }
}

fn non_empty_secret(secrets: &SecretStore, key: &str) -> Option<String> {
    secrets
        .get(key)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

fn provider_name(id: &ProviderId) -> &str {
    match id {
        ProviderId::OpenRouter => "openrouter",
        ProviderId::Groq => "groq",
        ProviderId::Nvidia => "nvidia",
        ProviderId::Gemini => "gemini",
        ProviderId::Custom(name) => name.as_str(),
    }
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

struct SseParserState<S> {
    byte_stream: S,
    buffer: Vec<u8>,
    pending: VecDeque<Result<LlmDelta>>,
    tool_calls: BTreeMap<usize, PartialToolCall>,
    finished: bool,
}

impl<S> SseParserState<S> {
    fn push_bytes(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut line_bytes = self.buffer.drain(..=pos).collect::<Vec<u8>>();
            if line_bytes.ends_with(b"\n") {
                line_bytes.pop();
            }
            if line_bytes.ends_with(b"\r") {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            self.process_line(&line);
        }
    }

    fn flush_remaining(&mut self) {
        if !self.buffer.is_empty() {
            let line_bytes = std::mem::take(&mut self.buffer);
            let line = String::from_utf8_lossy(&line_bytes);
            self.process_line(line.trim_end_matches('\r'));
        }
        if !self.finished {
            self.flush_tool_calls();
            self.pending.push_back(Ok(LlmDelta::Done));
            self.finished = true;
        }
    }

    fn flush_tool_calls(&mut self) {
        let calls = std::mem::take(&mut self.tool_calls);
        for (_, partial) in calls {
            let arguments = if partial.arguments.trim().is_empty() {
                Value::Object(Default::default())
            } else {
                let parsed = serde_json::from_str::<Value>(&partial.arguments);
                parsed.unwrap_or(Value::String(partial.arguments))
            };
            self.pending.push_back(Ok(LlmDelta::ToolCall(ToolCall {
                id: partial.id,
                name: partial.name,
                arguments,
            })));
        }
    }

    fn process_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return;
        }

        let Some(data) = trimmed.strip_prefix("data:") else {
            return;
        };
        let payload = data.trim();
        if payload.is_empty() {
            return;
        }

        if payload == "[DONE]" {
            self.flush_tool_calls();
            if !self.finished {
                self.pending.push_back(Ok(LlmDelta::Done));
                self.finished = true;
            }
            return;
        }

        let parsed: Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(err) => {
                self.pending.push_back(Err(LlmError::Json(err)));
                return;
            }
        };

        if let Some(err_msg) = parsed
            .get("error")
            .and_then(|e| e.get("message").and_then(Value::as_str))
        {
            self.pending
                .push_back(Ok(LlmDelta::Error(err_msg.to_string())));
            return;
        }

        let Some(choice) = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return;
        };

        if let Some(delta) = choice.get("delta") {
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    self.pending
                        .push_back(Ok(LlmDelta::Text(content.to_string())));
                }
            }

            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = self.tool_calls.entry(index).or_default();

                    if let Some(id) = tc.get("id").and_then(Value::as_str) {
                        entry.id.push_str(id);
                    }
                    if let Some(func) = tc.get("function") {
                        if let Some(name) = func.get("name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                            entry.arguments.push_str(args);
                        }
                    }
                }
            }
        }

        if let Some("tool_calls") = choice.get("finish_reason").and_then(Value::as_str) {
            self.flush_tool_calls();
        }
    }
}

#[derive(Debug, Serialize)]
struct OpenAiChatRequest {
    model: String,
    messages: Vec<OpenAiMessage>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<OpenAiTool>,
}

#[derive(Debug, Serialize)]
struct OpenAiMessage {
    role: crate::types::Role,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<OpenAiToolCall>,
}

impl From<&ChatMessage> for OpenAiMessage {
    fn from(msg: &ChatMessage) -> Self {
        Self {
            role: msg.role.clone(),
            content: msg.content.clone(),
            tool_call_id: msg.tool_call_id.clone(),
            tool_calls: msg
                .tool_calls
                .iter()
                .map(|tc| OpenAiToolCall {
                    id: tc.id.clone(),
                    kind: "function",
                    function: OpenAiToolCallFunction {
                        name: tc.name.clone(),
                        arguments: tc.arguments.to_string(),
                    },
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
struct OpenAiToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: OpenAiToolCallFunction,
}

#[derive(Debug, Serialize)]
struct OpenAiToolCallFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Serialize)]
struct OpenAiTool {
    #[serde(rename = "type")]
    kind: &'static str,
    function: OpenAiToolFunction,
}

#[derive(Debug, Serialize)]
struct OpenAiToolFunction {
    name: String,
    description: String,
    parameters: Value,
}

impl From<&ToolDef> for OpenAiTool {
    fn from(tool: &ToolDef) -> Self {
        Self {
            kind: "function",
            function: OpenAiToolFunction {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.parameters.clone(),
            },
        }
    }
}
