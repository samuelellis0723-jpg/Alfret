pub mod browser;
pub mod computer;
pub mod skydive;
pub mod terminal;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

pub use browser::BrowserController;
pub use computer::{AtSpiSummary, ComputerController, PowerAction, SystemStatus};
pub use skydive::{
    SkydiveBlocked, SkydiveError, SkydiveFrame, SkydiveSession, SkydiveStatus, SkydiveStepResult,
};
pub use terminal::{TerminalController, TerminalOutput, DEFAULT_TERMINAL_TIMEOUT, MAX_TERMINAL_OUTPUT_BYTES};
use thiserror::Error;

/// Errors returned by NVIDIA NOCA-style deterministic host controllers.
#[derive(Debug, Error)]
pub enum NocaError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("blocked URL: {0}")]
    BlockedUrl(String),
    #[error("action not approved or mismatched kind: {0}")]
    InvalidAction(String),
    #[error("required host tool unavailable: {0}")]
    ToolUnavailable(String),
    #[error("command timed out after {0}s")]
    Timeout(u64),
    #[error("execution error: {0}")]
    Execution(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Bundle of deterministic host controllers inspired by NVIDIA NOCA.
#[derive(Debug, Clone, Default)]
pub struct NocaControllers {
    pub computer: ComputerController,
    pub browser: BrowserController,
    pub terminal: TerminalController,
}

impl NocaControllers {
    /// Creates a new [`NocaControllers`] instance with default host controllers.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Searches `PATH` for an executable file named `bin` without invoking a shell.
pub(crate) fn find_in_path(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() || bin.contains('/') || bin.contains('\0') {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return Some(candidate);
            }
        }
    }
    None
}
