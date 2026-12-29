use std::net::SocketAddr;
use std::sync::Arc;

use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("alfred_server=info,tower_http=info")),
        )
        .init();

    let config = ServerConfig::from_env();
    let bind_addr = config.bind_addr.clone();
    let state = Arc::new(AppState::new(config)?);
    let tts_warmup = state.voice.tts.clone();
    tokio::spawn(async move {
        tts_warmup.warm_up().await;
    });
    let app = build_app(state);

    let listener = TcpListener::bind(&bind_addr).await?;
    tracing::info!("alfred-server listening on http://{bind_addr}");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}
