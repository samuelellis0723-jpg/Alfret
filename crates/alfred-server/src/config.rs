use std::env;
use std::path::PathBuf;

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
}

impl ServerConfig {
    /// Builds configuration from environment variables with standard Linux defaults.
    pub fn from_env() -> Self {
        let vault_root = env::var_os("ALFRED_VAULT_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/panterita/cerebro-Alfred"));

        let config_dir = env::var_os("ALFRED_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(default_config_dir);

        let bind_addr = env::var("ALFRED_BIND")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "127.0.0.1:8787".to_string());

        let static_dir = env::var_os("ALFRED_STATIC_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("crates/alfred-server/static"));

        Self::with_roots(vault_root, config_dir, bind_addr, static_dir)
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
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::with_roots(
            PathBuf::from("/home/panterita/cerebro-Alfred"),
            default_config_dir(),
            "127.0.0.1:8787".to_string(),
            PathBuf::from("crates/alfred-server/static"),
        )
    }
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
