#[cfg(feature = "llm")]
pub mod llm;
pub mod safety;
pub mod secrets;
pub mod types;

#[cfg(feature = "llm")]
pub use llm::{LlmError, LlmRouter};
pub use safety::{SafetyError, SafetyGuard};
pub use secrets::{SecretError, SecretStore};
pub use types::{
    ChatMessage, ChatRequest, EdgeCommand, EdgeMessage, EdgeReply, EdgeSyncPayload, LlmDelta,
    MaskedKey, ProviderConfig, ProviderId, Role, ToolCall, ToolDef,
};
