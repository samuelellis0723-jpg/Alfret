use std::fs;
use std::path::{Component, Path, PathBuf};

use alfred_core::SafetyGuard;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    ".obsidian",
    "node_modules",
    ".venv",
    "__pycache__",
];

/// Errors produced by vault operations, path guards, and custom hub sources.
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("invalid vault path: {0}")]
    InvalidPath(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("safety error: {0}")]
    Safety(#[from] alfred_core::SafetyError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
}

/// Result of a guarded vault write or delete operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WriteOutcome {
    Written { path: String },
    RequiresApproval { path: String, reason: String },
}

/// Enforces path confinement, secret filename blocking, and mixed permissions on the vault.
#[derive(Debug, Clone)]
pub struct VaultGuard {
    vault_root: PathBuf,
}

impl VaultGuard {
    /// Creates a new `VaultGuard` rooted at `vault_root`.
    pub fn new(vault_root: impl Into<PathBuf>) -> Self {
        Self {
            vault_root: vault_root.into(),
        }
    }

    /// Returns the configured vault root path.
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    /// Normalizes and validates a relative `.md` note path, rejecting traversal,
    /// absolute paths, non-markdown files, secret filenames, and escaping symlinks.
    pub fn normalize_note_path(&self, rel: &str) -> Result<(PathBuf, String), VaultError> {
        let trimmed = rel.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Err(VaultError::InvalidPath("empty path".to_string()));
        }
        if trimmed.starts_with('/') {
            return Err(VaultError::InvalidPath(format!(
                "absolute path not allowed: {rel}"
            )));
        }

        let mut parts = Vec::new();
        for comp in Path::new(&trimmed).components() {
            match comp {
                Component::Normal(os) => {
                    let s = os
                        .to_str()
                        .ok_or_else(|| VaultError::InvalidPath("non-UTF8 path".to_string()))?;
                    if SKIP_DIRS.contains(&s) {
                        return Err(VaultError::InvalidPath(format!(
                            "forbidden directory `{s}`"
                        )));
                    }
                    if SafetyGuard::looks_secret(s) {
                        return Err(VaultError::InvalidPath(format!(
                            "secret-like path component `{s}`"
                        )));
                    }
                    parts.push(s.to_string());
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(VaultError::InvalidPath(format!(
                        "path traversal or root component not allowed: {rel}"
                    )));
                }
                Component::CurDir => {
                    return Err(VaultError::InvalidPath(format!(
                        "relative `.` component not allowed: {rel}"
                    )));
                }
            }
        }

        if parts.is_empty() {
            return Err(VaultError::InvalidPath("empty path".to_string()));
        }

        let file_name = parts.last().expect("non-empty parts");
        if !file_name.to_ascii_lowercase().ends_with(".md") {
            return Err(VaultError::InvalidPath(format!(
                "only .md notes are allowed: {rel}"
            )));
        }

        let rel_norm = parts.join("/");
        let canon_root = if self.vault_root.exists() {
            fs::canonicalize(&self.vault_root)?
        } else {
            self.vault_root.clone()
        };

        let mut cur = self.vault_root.clone();
        let mut deepest_canon = canon_root.clone();
        let mut deepest_idx = 0usize;
        for (idx, part) in parts.iter().enumerate() {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    let resolved = fs::canonicalize(&cur).map_err(|_| {
                        if meta.file_type().is_symlink() {
                            VaultError::InvalidPath(format!("broken symlink at `{rel_norm}`"))
                        } else {
                            VaultError::InvalidPath(format!("unresolvable path at `{rel_norm}`"))
                        }
                    })?;
                    if !resolved.starts_with(&canon_root) {
                        return Err(VaultError::InvalidPath(format!(
                            "symlink escapes vault_root: {rel_norm}"
                        )));
                    }
                    deepest_canon = resolved;
                    deepest_idx = idx + 1;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(VaultError::Io(err)),
            }
        }

        let mut canon_target = deepest_canon;
        for part in &parts[deepest_idx..] {
            canon_target.push(part);
        }

        let canon_rel_path = canon_target.strip_prefix(&canon_root).map_err(|_| {
            VaultError::InvalidPath(format!("path escapes vault_root: {rel_norm}"))
        })?;
        let mut canon_parts = Vec::new();
        for comp in canon_rel_path.components() {
            match comp {
                Component::Normal(os) => {
                    let s = os.to_str().ok_or_else(|| {
                        VaultError::InvalidPath("non-UTF8 canonical path".to_string())
                    })?;
                    if SKIP_DIRS.contains(&s) {
                        return Err(VaultError::InvalidPath(format!(
                            "forbidden directory `{s}`"
                        )));
                    }
                    if SafetyGuard::looks_secret(s) {
                        return Err(VaultError::InvalidPath(format!(
                            "secret-like path component `{s}`"
                        )));
                    }
                    canon_parts.push(s.to_string());
                }
                _ => {
                    return Err(VaultError::InvalidPath(format!(
                        "invalid canonical path: {rel_norm}"
                    )));
                }
            }
        }
        if canon_parts.is_empty() {
            return Err(VaultError::InvalidPath("empty canonical path".to_string()));
        }
        let canon_file = canon_parts.last().expect("non-empty canon_parts");
        if !canon_file.to_ascii_lowercase().ends_with(".md") {
            return Err(VaultError::InvalidPath(format!(
                "only .md notes are allowed: {rel}"
            )));
        }
        let canon_rel = canon_parts.join("/");

        Ok((canon_target, canon_rel))
    }

    /// Returns a reason if writing to `rel_norm` requires explicit user approval.
    pub fn protected_write_reason(&self, rel_norm: &str, target: &Path) -> Option<&'static str> {
        if rel_norm.starts_with("10-Usuario/") {
            return Some("modificar notas en 10-Usuario/ requiere aprobación previa");
        }
        if (rel_norm == "Decisiones.md" || rel_norm.ends_with("/Decisiones.md")) && target.exists()
        {
            return Some("modificar Decisiones.md existente requiere aprobación previa");
        }
        if matches!(
            rel_norm,
            "AGENTS.md" | "SOUL.md" | "GLOBAL.md" | "Inicio.md"
        ) {
            return Some("modificar archivos raíz de contrato requiere aprobación previa");
        }
        None
    }

    /// Writes `content` to `rel`, enforcing path confinement and mixed permissions.
    pub fn write_note(
        &self,
        rel: &str,
        content: &str,
        approved: bool,
    ) -> Result<WriteOutcome, VaultError> {
        let (target, rel_norm) = self.normalize_note_path(rel)?;
        if !approved {
            if let Some(reason) = self.protected_write_reason(&rel_norm, &target) {
                return Ok(WriteOutcome::RequiresApproval {
                    path: rel_norm,
                    reason: reason.to_string(),
                });
            }
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, content)?;
        Ok(WriteOutcome::Written { path: rel_norm })
    }

    /// Deletes a note at `rel`; always requires `approved == true`.
    pub fn delete_note(&self, rel: &str, approved: bool) -> Result<WriteOutcome, VaultError> {
        let (target, rel_norm) = self.normalize_note_path(rel)?;
        if !target.is_file() {
            return Err(VaultError::NotFound(rel_norm));
        }
        if !approved {
            return Ok(WriteOutcome::RequiresApproval {
                path: rel_norm,
                reason: "borrar notas requiere aprobación previa".to_string(),
            });
        }
        fs::remove_file(&target)?;
        Ok(WriteOutcome::Written { path: rel_norm })
    }
}
