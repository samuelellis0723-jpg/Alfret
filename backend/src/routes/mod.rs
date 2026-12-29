use std::sync::Arc;

use axum::middleware;
use axum::routing::{get, patch, post};
use axum::Router;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::app::AppState;
use crate::controllers::{
    brain_controller, chat_controller, edge_controller, health_controller, keys_controller,
    skills_controller, skydive_controller, voice_controller,
};
use crate::middlewares::tailscale_auth_middleware;

/// Builds the complete Axum router with public `/health`, static PWA fallback,
/// and `/v1/alfred/*` routes protected by [`tailscale_auth_middleware`].
pub fn build_router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/auth/check", get(health_controller::auth_check))
        .route("/chat/stream", post(chat_controller::chat_stream))
        .route("/chat/history", get(chat_controller::chat_history))
        .route(
            "/confirm/{conversation_id}",
            post(chat_controller::confirm_action),
        )
        .route("/brain", get(brain_controller::brain_overview))
        .route(
            "/brain/note",
            get(brain_controller::read_brain_note).post(brain_controller::write_brain_note),
        )
        .route(
            "/skills",
            get(skills_controller::list_skills).post(skills_controller::upsert_skill),
        )
        .route(
            "/skills/{name}",
            patch(skills_controller::update_skill).delete(skills_controller::delete_skill),
        )
        .route(
            "/plugins",
            get(skills_controller::list_plugins).post(skills_controller::create_plugin),
        )
        .route(
            "/plugins/{id}",
            patch(skills_controller::update_plugin).delete(skills_controller::delete_plugin),
        )
        .route(
            "/sources",
            get(skills_controller::list_sources).post(skills_controller::create_source),
        )
        .route(
            "/sources/{id}",
            patch(skills_controller::update_source).delete(skills_controller::delete_source),
        )
        .route("/sources/{id}/query", post(skills_controller::query_source))
        .route(
            "/keys",
            get(keys_controller::get_keys).post(keys_controller::save_keys),
        )
        .route("/voice/status", get(voice_controller::voice_status))
        .route("/voice/transcribe", post(voice_controller::voice_transcribe))
        .route("/voice/speak", post(voice_controller::voice_speak))
        .route("/skydive/status", get(skydive_controller::skydive_status))
        .route("/skydive/start", post(skydive_controller::skydive_start))
        .route("/skydive/stop", post(skydive_controller::skydive_stop))
        .route("/skydive/step", post(skydive_controller::skydive_step))
        .route("/edge/ws", get(edge_controller::edge_ws))
        .route("/edge/status", get(edge_controller::edge_status))
        .route("/edge/pairing", get(edge_controller::edge_pairing))
        .route("/edge/rpc", post(edge_controller::edge_rpc))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            tailscale_auth_middleware,
        ));

    let static_service = ServeDir::new(&state.config.static_dir)
        .fallback(ServeFile::new(state.config.static_dir.join("index.html")));

    Router::new()
        .route("/health", get(health_controller::health))
        .nest("/v1/alfred", protected)
        .fallback_service(static_service)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
