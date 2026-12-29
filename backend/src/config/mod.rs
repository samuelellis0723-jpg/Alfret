pub mod database;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Runtime configuration for `alfred-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub vault_root: PathBuf,
    pub config_dir: PathBuf,
    pub bind_addr: String,
    pub static_dir: PathBuf,
    pub models_dir: PathBuf,
    pub tts_cache_dir: PathBuf,
    pub keys_path: PathBuf,
    pub db_path: PathBuf,
    pub env_file: Option<PathBuf>,
}

impl ServerConfig {
    /// Builds configuration from environment variables with fallback to `backend/.env` and Linux defaults.
    pub fn from_env() -> Self {
        let env_file = discover_env_file();
        let file_vars = env_file
            .as_deref()
            .map(read_env_map)
            .unwrap_or_default();

        let pick = |key: &str| -> Option<String> {
            env::var(key)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| file_vars.get(key).cloned().filter(|s| !s.trim().is_empty()))
        };

        let vault_root = pick("ALFRED_VAULT_PATH")
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| PathBuf::from("/home/panterita/cerebro-Alfred"));

        let config_dir = pick("ALFRED_CONFIG_DIR")
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(default_config_dir);

        let bind_addr = pick("ALFRED_BIND").unwrap_or_else(|| "127.0.0.1:8787".to_string());

        let static_dir = pick("ALFRED_STATIC_DIR")
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| PathBuf::from("backend/static"));

        let mut cfg = Self::with_roots(vault_root, config_dir, bind_addr, static_dir);
        cfg.env_file = env_file;
        cfg
    }

    /// Builds configuration from explicit root directories and bind address.
    pub fn with_roots(
        vault_root: PathBuf,
        config_dir: PathBuf,
        bind_addr: String,
        static_dir: PathBuf,
    ) -> Self {
        let models_dir = config_dir.join("models");
        let tts_cache_dir = config_dir.join("tts_cache");
        let keys_path = config_dir.join("keys.env");
        let db_path = config_dir.join("alfred.db");
        Self {
            vault_root,
            config_dir,
            bind_addr,
            static_dir,
            models_dir,
            tts_cache_dir,
            keys_path,
            db_path,
            env_file: None,
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::with_roots(
            PathBuf::from("/home/panterita/cerebro-Alfred"),
            default_config_dir(),
            "127.0.0.1:8787".to_string(),
            PathBuf::from("backend/static"),
        )
    }
}

fn discover_env_file() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("ALFRED_ENV_FILE") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    for candidate in ["backend/.env", ".env"] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn read_env_map(path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return map;
    };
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
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if !key.is_empty() && !val.is_empty() {
            map.insert(key.to_string(), val.to_string());
        }
    }
    map
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn default_config_dir() -> PathBuf {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("alfred");
        }
    }
    if let Some(home) = env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config").join("alfred");
        }
    }
    PathBuf::from(".config/alfred")
}
