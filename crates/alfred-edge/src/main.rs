use std::path::PathBuf;
use std::sync::Arc;

use alfred_edge::hardware::HardwareController;
use alfred_edge::ws_client::{log_line, run_daemon, EdgeConfig, DEFAULT_ENV_FILE};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("alfred-edge {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--telemetry") => {
            let hw = HardwareController::new();
            let tel = hw.telemetry();
            let json = serde_json::to_string_pretty(&tel)
                .unwrap_or_else(|err| format!(r#"{{"error":"{err}"}}"#));
            println!("{json}");
            return;
        }
        Some(other) => {
            eprintln!("uso: alfred-edge [--telemetry | --version] (flag desconocido: `{other}`)");
            std::process::exit(2);
        }
        None => {}
    }

    // `ring` is used here for cmake-free `aarch64-unknown-linux-musl` static cross-compilation.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let env_path = std::env::var("ALFRED_EDGE_ENV_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_ENV_FILE));

    let config = match EdgeConfig::load(&env_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            log_line(&format!("[alfred-edge] configuration error: {err}"));
            std::process::exit(1);
        }
    };

    let hw = Arc::new(HardwareController::new());
    run_daemon(config, hw).await;
}
