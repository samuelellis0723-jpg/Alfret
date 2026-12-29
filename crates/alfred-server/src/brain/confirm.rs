use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const DEFAULT_TTL: Duration = Duration::from_secs(120);

const STRICT_AFFIRMATIVES: &[&str] = &[
    "sí",
    "si",
    "confirmar",
    "confirmo",
    "adelante",
    "sí, adelante",
    "si, adelante",
    "yes",
    "confirm",
    "proceed",
];

const EXPLICIT_NEGATIVES: &[&str] = &[
    "no",
    "cancelar",
    "cancela",
    "cancel",
    "abort",
    "abortar",
    "detener",
    "para",
];

/// A pending protected action awaiting explicit user confirmation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingAction {
    pub id: String,
    pub kind: String,
    pub description: String,
    pub payload: serde_json::Value,
    #[serde(skip, default = "Instant::now")]
    pub created_at: Instant,
}

impl PendingAction {
    /// Creates a new [`PendingAction`] stamped at the current instant.
    pub fn new(
        kind: impl Into<String>,
        description: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            kind: kind.into(),
            description: description.into(),
            payload,
            created_at: Instant::now(),
        }
    }
}

/// Outcome of resolving a user message against a pending confirmation.
#[derive(Debug, Clone)]
pub enum GateDecision {
    NoPending,
    Approved(PendingAction),
    Cancelled,
    Ambiguous,
    Expired,
}

/// Per-conversation confirmation gate with strict affirmative matching and TTL expiry.
#[derive(Debug)]
pub struct ConfirmationGate {
    ttl: Duration,
    pending: Mutex<HashMap<String, PendingAction>>,
}

impl Default for ConfirmationGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfirmationGate {
    /// Creates a [`ConfirmationGate`] with the default 120-second TTL.
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_TTL)
    }

    /// Creates a [`ConfirmationGate`] with a custom TTL (useful for deterministic tests).
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Stores (or replaces) the pending action for `conv_id` and returns a clone of it.
    pub fn propose(&self, conv_id: &str, mut action: PendingAction) -> PendingAction {
        action.created_at = Instant::now();
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        guard.insert(conv_id.to_string(), action.clone());
        action
    }

    /// Resolves `user_text` against any pending action for `conv_id`.
    ///
    /// Any pending action is always consumed on resolution: ambiguous or expired responses
    /// discard the pending action and never execute it.
    pub fn resolve(&self, conv_id: &str, user_text: &str) -> GateDecision {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        let Some(action) = guard.remove(conv_id) else {
            return GateDecision::NoPending;
        };

        if action.created_at.elapsed() > self.ttl {
            return GateDecision::Expired;
        }

        let normalized = user_text
            .trim()
            .to_lowercase()
            .trim_end_matches(['.', '!'])
            .trim()
            .to_string();

        if STRICT_AFFIRMATIVES.contains(&normalized.as_str()) {
            GateDecision::Approved(action)
        } else if EXPLICIT_NEGATIVES.contains(&normalized.as_str()) {
            GateDecision::Cancelled
        } else {
            GateDecision::Ambiguous
        }
    }

    /// Cancels and discards any pending action for `conv_id`, returning `true` if one existed.
    pub fn cancel(&self, conv_id: &str) -> bool {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        guard.remove(conv_id).is_some()
    }

    /// Returns the active (non-expired) pending action for `conv_id`, if any.
    pub fn pending_for(&self, conv_id: &str) -> Option<PendingAction> {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        let action = guard.get(conv_id)?;
        if action.created_at.elapsed() > self.ttl {
            guard.remove(conv_id);
            return None;
        }
        Some(action.clone())
    }
}
