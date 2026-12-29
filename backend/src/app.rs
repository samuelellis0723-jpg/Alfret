use std::sync::{Arc, RwLock};

use alfred_core::{LlmRouter, SecretStore};
use axum::Router;
use thiserror::Error;

use crate::config::ServerConfig;
use crate::middlewares::ensure_access_token;
use crate::routes::build_router;
use crate::services::brain::{BrainOrchestrator, ConfirmationGate, OrchestratorError};
use crate::services::edge::EdgeHub;
use crate::services::integrations::WebTools;
use crate::services::noca::{NocaControllers, SkydiveSession};
use crate::services::vault::{ApiHub, VaultGuard, VaultService};
use crate::services::voice::VoiceService;

#[derive(Debug, Error)]
pub enum AppInitError {
    #[error("secret store error: {0}")]
    Secret(#[from] alfred_core::SecretError),
    #[error("orchestrator init error: {0}")]
    Orchestrator(#[from] OrchestratorError),
}

/// Shared application state injected into Axum handlers.
pub struct AppState {
    pub config: ServerConfig,
    pub access_token: String,
    pub vault: VaultService,
    pub guard: VaultGuard,
    pub hub: ApiHub,
    pub voice: VoiceService,
    pub confirm: Arc<ConfirmationGate>,
    pub noca: NocaControllers,
    pub web: WebTools,
    pub edge: Arc<EdgeHub>,
    pub skydive: SkydiveSession,
    pub router: Arc<RwLock<LlmRouter>>,
    pub secrets: Arc<RwLock<SecretStore>>,
    pub orchestrator: BrainOrchestrator,
}

impl AppState {
    /// Initializes all server services from [`ServerConfig`].
    pub fn new(config: ServerConfig) -> Result<Self, AppInitError> {
        let mut secrets_store = SecretStore::load(&config.env_path)?;
        let access_token = ensure_access_token(&mut secrets_store)?;
        let llm_router = LlmRouter::from_secrets(&secrets_store);

        let vault = VaultService::new(&config.vault_root);
        let guard = VaultGuard::new(&config.vault_root);
        let hub = ApiHub::new(&config.vault_root, &config.config_dir);
        let voice = VoiceService::new(&config.models_dir, &config.tts_cache_dir);
        let confirm = Arc::new(ConfirmationGate::new());
        let noca = NocaControllers::new();
        let web = WebTools::new();
        let edge = Arc::new(EdgeHub::new());
        let router = Arc::new(RwLock::new(llm_router));
        let secrets = Arc::new(RwLock::new(secrets_store));
        let skydive = SkydiveSession::new(noca.computer.clone())
            .with_llm(Arc::clone(&router), Arc::clone(&secrets));

        let orchestrator = BrainOrchestrator::new(
            &config.db_path,
            vault.clone(),
            guard.clone(),
            hub.clone(),
            Arc::clone(&confirm),
            Arc::clone(&router),
            Arc::clone(&secrets),
        )?
        .with_noca(noca.clone())
        .with_web(web.clone())
        .with_edge(Arc::clone(&edge));

        Ok(Self {
            config,
            access_token,
            vault,
            guard,
            hub,
            voice,
            confirm,
            noca,
            web,
            edge,
            skydive,
            router,
            secrets,
            orchestrator,
        })
    }
}

/// Builds the complete Axum application router.
pub fn build_app(state: Arc<AppState>) -> Router {
    build_router(state)
}
