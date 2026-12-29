use std::collections::{HashMap, VecDeque};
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

/// Per-conversation confirmation gate with strict affirmative matching, `action_id` binding,
/// queued pending actions, and TTL expiry.
#[derive(Debug)]
pub struct ConfirmationGate {
    ttl: Duration,
    pending: Mutex<HashMap<String, VecDeque<PendingAction>>>,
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

    /// Enqueues a pending action for `conv_id` without dropping earlier pending actions.
    pub fn propose(&self, conv_id: &str, mut action: PendingAction) -> PendingAction {
        action.created_at = Instant::now();
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        guard
            .entry(conv_id.to_string())
            .or_default()
            .push_back(action.clone());
        action
    }

    /// Resolves `user_text` against the oldest pending action for `conv_id`.
    ///
    /// The resolved action is always popped from the queue: ambiguous or expired responses
    /// discard it and never execute it.
    pub fn resolve(&self, conv_id: &str, user_text: &str) -> GateDecision {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        let Some(queue) = guard.get_mut(conv_id) else {
            return GateDecision::NoPending;
        };
        let Some(action) = queue.pop_front() else {
            guard.remove(conv_id);
            return GateDecision::NoPending;
        };
        if queue.is_empty() {
            guard.remove(conv_id);
        }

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

    /// Resolves a specific pending action bound by `action_id` for `conv_id`.
    pub fn resolve_by_id(&self, conv_id: &str, action_id: &str, approved: bool) -> GateDecision {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        let Some(queue) = guard.get_mut(conv_id) else {
            return GateDecision::NoPending;
        };
        let Some(pos) = queue.iter().position(|a| a.id == action_id) else {
            return GateDecision::NoPending;
        };
        let action = queue.remove(pos).expect("valid index");
        if queue.is_empty() {
            guard.remove(conv_id);
        }

        if action.created_at.elapsed() > self.ttl {
            return GateDecision::Expired;
        }

        if approved {
            GateDecision::Approved(action)
        } else {
            GateDecision::Cancelled
        }
    }

    /// Cancels and discards all pending actions for `conv_id`, returning `true` if any existed.
    pub fn cancel(&self, conv_id: &str) -> bool {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        guard.remove(conv_id).is_some_and(|q| !q.is_empty())
    }

    /// Returns the oldest active (non-expired) pending action for `conv_id`, if any.
    pub fn pending_for(&self, conv_id: &str) -> Option<PendingAction> {
        let mut guard = self.pending.lock().expect("confirmation gate mutex poisoned");
        let queue = guard.get_mut(conv_id)?;
        while let Some(front) = queue.front() {
            if front.created_at.elapsed() > self.ttl {
                queue.pop_front();
            } else {
                return Some(front.clone());
            }
        }
        guard.remove(conv_id);
        None
    }
}
