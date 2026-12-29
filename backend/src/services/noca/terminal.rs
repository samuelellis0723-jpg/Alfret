use std::os::unix::process::CommandExt as _;
use std::process::Stdio;
use std::time::Duration;

use alfred_core::SafetyGuard;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::services::brain::PendingAction;
use crate::services::noca::NocaError;

/// Default execution timeout for approved terminal commands (30 seconds).
pub const DEFAULT_TERMINAL_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum combined captured output size for terminal commands (16 KiB).
pub const MAX_TERMINAL_OUTPUT_BYTES: usize = 16 * 1024;

/// Output captured from an approved terminal execution after redaction and truncation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

/// Deterministic terminal controller that always gates execution behind [`PendingAction`].
#[derive(Debug, Clone)]
pub struct TerminalController {
    timeout: Duration,
    max_output_bytes: usize,
}

impl Default for TerminalController {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TERMINAL_TIMEOUT,
            max_output_bytes: MAX_TERMINAL_OUTPUT_BYTES,
        }
    }
}

impl TerminalController {
    /// Creates a [`TerminalController`] with the default 30 s timeout and 16 KiB output cap.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`TerminalController`] with a custom timeout (useful for deterministic tests).
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            max_output_bytes: MAX_TERMINAL_OUTPUT_BYTES,
        }
    }

    /// Validates `cmd`/`cwd` and returns a [`PendingAction`] (`kind = "terminal_exec"`)
    /// without executing anything.
    pub fn prepare_command(&self, cmd: &str, cwd: Option<&str>) -> Result<PendingAction, NocaError> {
        self.prepare_command_with_secrets(cmd, cwd, &[])
    }

    /// Validates `cmd`/`cwd` and returns a [`PendingAction`] (`kind = "terminal_exec"`),
    /// redacting built-in secret patterns and exact `extra_secrets` from its description.
    /// Never executes anything.
    pub fn prepare_command_with_secrets(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        extra_secrets: &[String],
    ) -> Result<PendingAction, NocaError> {
        if cmd.trim().is_empty() || cmd.contains('\0') {
            return Err(NocaError::InvalidInput(
                "El comando de terminal no puede estar vacío ni contener bytes NUL.".to_string(),
            ));
        }
        let normalized_cwd = match cwd {
            Some(dir) if dir.trim().is_empty() || dir.contains('\0') => {
                return Err(NocaError::InvalidInput(
                    "El directorio de trabajo (`cwd`) es inválido.".to_string(),
                ));
            }
            Some(dir) => Some(dir.to_string()),
            None => None,
        };

        let preview = SafetyGuard::redact_with_secrets(cmd, extra_secrets);
        Ok(PendingAction::new(
            "terminal_exec",
            format!("Ejecutar comando en terminal: `{preview}`"),
            json!({
                "command": cmd,
                "cwd": normalized_cwd,
            }),
        ))
    }

    /// Executes an already-approved `terminal_exec` [`PendingAction`] with default secret redaction.
    pub async fn execute_approved(&self, action: &PendingAction) -> Result<TerminalOutput, NocaError> {
        self.execute_approved_with_secrets(action, &[]).await
    }

    /// Executes an already-approved `terminal_exec` [`PendingAction`], redacting both built-in
    /// secret patterns and any exact `extra_secrets`.
    pub async fn execute_approved_with_secrets(
        &self,
        action: &PendingAction,
        extra_secrets: &[String],
    ) -> Result<TerminalOutput, NocaError> {
        if action.kind != "terminal_exec" {
            return Err(NocaError::InvalidAction(format!(
                "esperado `terminal_exec`, recibido `{}`",
                action.kind
            )));
        }
        let command = action
            .payload
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| NocaError::InvalidInput("falta el campo `command`".to_string()))?;
        if command.trim().is_empty() || command.contains('\0') {
            return Err(NocaError::InvalidInput(
                "El comando aprobado no puede estar vacío ni contener bytes NUL.".to_string(),
            ));
        }
        let cwd = match action.payload.get("cwd").and_then(Value::as_str) {
            Some(dir) if dir.contains('\0') => {
                return Err(NocaError::InvalidInput(
                    "El directorio de trabajo (`cwd`) contiene bytes NUL.".to_string(),
                ));
            }
            Some(dir) if !dir.trim().is_empty() => Some(dir),
            _ => None,
        };

        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        // Place the shell in its own process group so timeout kills child commands too.
        cmd.as_std_mut().process_group(0);

        let mut child = cmd.spawn()?;
        let pgid = child.id().and_then(|id| i32::try_from(id).ok()).filter(|&p| p > 0);
        let stdout_pipe = child
            .stdout
            .take()
            .ok_or_else(|| NocaError::Execution("no se pudo capturar stdout".to_string()))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| NocaError::Execution("no se pudo capturar stderr".to_string()))?;

        let cap = self.max_output_bytes;
        let run = async {
            let (out_res, err_res, status_res) = tokio::join!(
                read_capped(stdout_pipe, cap),
                read_capped(stderr_pipe, cap),
                child.wait(),
            );
            let (mut stdout_bytes, out_truncated) = out_res?;
            let (mut stderr_bytes, err_truncated) = err_res?;
            let status = status_res?;

            let mut truncated = out_truncated || err_truncated;
            let remaining = cap.saturating_sub(stdout_bytes.len());
            if stderr_bytes.len() > remaining {
                stderr_bytes.truncate(remaining);
                truncated = true;
            }
            if stdout_bytes.len() > cap {
                stdout_bytes.truncate(cap);
                truncated = true;
            }

            let stdout_raw = String::from_utf8_lossy(&stdout_bytes);
            let stderr_raw = String::from_utf8_lossy(&stderr_bytes);
            let stdout = SafetyGuard::redact_with_secrets(&stdout_raw, extra_secrets);
            let stderr = SafetyGuard::redact_with_secrets(&stderr_raw, extra_secrets);

            Ok::<TerminalOutput, NocaError>(TerminalOutput {
                exit_code: status.code(),
                stdout,
                stderr,
                truncated,
            })
        };

        match tokio::time::timeout(self.timeout, run).await {
            Ok(result) => result,
            Err(_elapsed) => {
                if let Some(group_id) = pgid {
                    // Safety: group_id is a positive child PID returned by Command::spawn with
                    // process_group(0), so sending SIGKILL to -group_id targets only that group.
                    unsafe {
                        libc::kill(-group_id, libc::SIGKILL);
                    }
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(NocaError::Timeout(self.timeout.as_secs()))
            }
        }
    }
}

async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if buf.len() < cap {
            let take = (cap - buf.len()).min(n);
            buf.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }

    Ok((buf, truncated))
}
