use std::process::{Command, Stdio};

use alfred_core::{SafetyError, SafetyGuard};
use url::Url;

use crate::services::noca::{find_in_path, NocaError};

/// Deterministic browser controller with SSRF/scheme validation before invoking `xdg-open`.
#[derive(Debug, Clone, Default)]
pub struct BrowserController;

impl BrowserController {
    /// Creates a new [`BrowserController`].
    pub fn new() -> Self {
        Self
    }

    /// Validates that `raw` is a safe public `http`/`https` URL.
    ///
    /// Blocks `file://`, `javascript:`, loopback, private ranges, CGNAT, and metadata endpoints
    /// such as `169.254.169.254` via [`SafetyGuard::validate_public_url`].
    pub fn validate_url(&self, raw: &str) -> Result<Url, NocaError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
            return Err(NocaError::InvalidInput(
                "URL vacía o con caracteres de control".to_string(),
            ));
        }
        SafetyGuard::validate_public_url(trimmed).map_err(|err| match err {
            SafetyError::BlockedUrl(msg) => NocaError::BlockedUrl(msg),
            SafetyError::InvalidUrl(msg) => NocaError::InvalidInput(msg),
        })
    }

    /// Validates `raw` and opens it in the user's desktop browser via `xdg-open`.
    pub fn open_url(&self, raw: &str) -> Result<String, NocaError> {
        let url = self.validate_url(raw)?;
        let Some(bin) = find_in_path("xdg-open") else {
            return Err(NocaError::ToolUnavailable("xdg-open".to_string()));
        };
        let mut child = Command::new(bin)
            .arg(url.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(format!("URL abierta en el navegador: {}", url.as_str()))
    }
}
