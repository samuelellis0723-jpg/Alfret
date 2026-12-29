use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use thiserror::Error;

use crate::types::MaskedKey;

/// Errors returned by [`SecretStore`] operations.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("I/O error accessing secret store: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid secret key or store state: {0}")]
    InvalidKey(String),
}

/// File-backed key-value store for API keys and credentials (`0600` permissions).
#[derive(Debug, Clone, Default)]
pub struct SecretStore {
    path: Option<PathBuf>,
    entries: BTreeMap<String, String>,
}

impl SecretStore {
    /// Creates an empty in-memory [`SecretStore`] with no backing file.
    pub fn empty() -> Self {
        Self {
            path: None,
            entries: BTreeMap::new(),
        }
    }

    /// Returns the default Linux path (`~/.config/alfred/keys.env`).
    pub fn default_linux_path() -> PathBuf {
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(".config/alfred/keys.env")
        } else {
            PathBuf::from(".config/alfred/keys.env")
        }
    }

    /// Loads secrets from `path`. If the file does not exist yet, returns an empty store
    /// bound to `path` so subsequent writes create it atomically.
    pub fn load(path: &Path) -> Result<Self, SecretError> {
        let mut entries = BTreeMap::new();
        if path.exists() {
            let raw = fs::read_to_string(path)?;
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let key = k.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let val = unquote(v.trim());
                    entries.insert(key.to_string(), val.to_string());
                }
            }
        }
        Ok(Self {
            path: Some(path.to_path_buf()),
            entries,
        })
    }

    /// Merges non-empty `KEY=VALUE` pairs from an external `.env` file into memory
    /// without changing the backing `keys.env` path or overwriting existing keys with empty values.
    pub fn merge_env_file(&mut self, path: &Path) -> Result<(), SecretError> {
        if !path.is_file() {
            return Ok(());
        }
        let raw = fs::read_to_string(path)?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
            let Some((k, v)) = cleaned.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = unquote(v.trim());
            if key.is_empty() || val.trim().is_empty() {
                continue;
            }
            self.entries.insert(key.to_string(), val.to_string());
        }
        Ok(())
    }

    /// Retrieves the secret value for `key`, if present.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Saves or updates `key` with `val` and persists atomically with `0600` permissions.
    pub fn save_key(&mut self, key: &str, val: &str) -> Result<(), SecretError> {
        validate_key_and_val(key, val)?;
        self.entries.insert(key.to_string(), val.to_string());
        self.persist_if_backed()
    }

    /// Deletes `key` from the store and persists atomically.
    pub fn delete_key(&mut self, key: &str) -> Result<(), SecretError> {
        self.entries.remove(key);
        self.persist_if_backed()
    }

    /// Returns a masked summary for each requested key name without exposing raw secrets.
    pub fn masked_summary(&self, known_keys: &[&str]) -> Vec<MaskedKey> {
        known_keys
            .iter()
            .map(|&key| match self.entries.get(key) {
                Some(val) if !val.is_empty() => MaskedKey {
                    key: key.to_string(),
                    masked: mask_value(val),
                    configured: true,
                },
                _ => MaskedKey {
                    key: key.to_string(),
                    masked: String::new(),
                    configured: false,
                },
            })
            .collect()
    }

    /// Returns all non-empty secret values currently stored (for redaction).
    pub fn all_secret_values(&self) -> Vec<String> {
        self.entries
            .values()
            .filter(|v| !v.is_empty())
            .cloned()
            .collect()
    }

    fn persist_if_backed(&self) -> Result<(), SecretError> {
        let Some(path) = &self.path else {
            return Err(SecretError::InvalidKey(
                "SecretStore has no backing file path".to_string(),
            ));
        };
        persist_atomic(path, &self.entries)
    }
}

fn validate_key_and_val(key: &str, val: &str) -> Result<(), SecretError> {
    if key.is_empty() || key.contains('=') || key.contains('\n') || key.contains('\r') {
        return Err(SecretError::InvalidKey(format!("invalid key `{key}`")));
    }
    if val.contains('\n') || val.contains('\r') {
        return Err(SecretError::InvalidKey(
            "secret value must not contain newlines".to_string(),
        ));
    }
    Ok(())
}

fn unquote(val: &str) -> &str {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        &val[1..val.len() - 1]
    } else {
        val
    }
}

fn mask_value(val: &str) -> String {
    let chars: Vec<char> = val.chars().collect();
    if chars.len() <= 10 {
        "****".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}...{suffix}")
    }
}

fn persist_atomic(path: &Path, entries: &BTreeMap<String, String>) -> Result<(), SecretError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("keys.env");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let mut content = String::new();
    for (k, v) in entries {
        content.push_str(k);
        content.push('=');
        content.push_str(v);
        content.push('\n');
    }

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);

    {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }

    #[cfg(unix)]
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;

    fs::rename(&tmp_path, path)?;

    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;

    Ok(())
}
