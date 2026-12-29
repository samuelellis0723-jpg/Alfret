use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use alfred_core::ToolCall;
use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use alfred_server::middlewares::auth::ALFRED_TOKEN_HEADER;
use alfred_server::services::brain::confirm::{ConfirmationGate, GateDecision, PendingAction};
use alfred_server::services::brain::SseEvent;
use alfred_server::services::vault::{SourceCreate, SourceKind};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tower::ServiceExt;

fn test_state(tmp: &TempDir) -> Arc<AppState> {
    let vault_root = tmp.path().join("vault");
    let config_dir = tmp.path().join("config");
    let static_dir = tmp.path().join("static");
    fs::create_dir_all(vault_root.join("10-Usuario")).expect("create 10-Usuario");
    fs::write(
        vault_root.join("10-Usuario/Perfil.md"),
        "---\ntipo: perfil\nestado: parcial\nactualizado: 2026-12-29\n---\n\n# Perfil\n",
    )
    .expect("write Perfil.md");
    fs::create_dir_all(&config_dir).expect("create config_dir");
    fs::create_dir_all(&static_dir).expect("create static_dir");

    let cfg = ServerConfig::with_roots(
        vault_root,
        config_dir,
        "127.0.0.1:0".to_string(),
        static_dir,
    );
    Arc::new(AppState::new(cfg).expect("init AppState"))
}

fn loopback_connect_info() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234))
}

fn remote_connect_info() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 12)),
        41234,
    ))
}

#[tokio::test]
async fn tailscale_proxy_headers_require_token_even_from_loopback() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let expected_token = state.access_token.clone();
    let app = build_app(state);

    // 1. Loopback without proxy headers -> 200 OK.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 2. Proxy headers (X-Forwarded-For, Forwarded, X-Real-Ip, Tailscale-User-Login) -> 403.
    for (header, val) in [
        ("X-Forwarded-For", "100.64.0.12"),
        ("Forwarded", "for=100.64.0.12"),
        ("X-Real-Ip", "100.64.0.12"),
        ("Tailscale-User-Login", "panterita@tailnet.ts.net"),
    ] {
        let mut req = Request::builder()
            .uri("/v1/alfred/brain")
            .header(header, val)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(loopback_connect_info());
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "header {header} must require token"
        );
    }

    // 3. Non-loopback ConnectInfo without token -> 403 Forbidden.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(remote_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 4. Missing ConnectInfo (fail-closed) without token -> 403 Forbidden.
    let req = Request::builder()
        .uri("/v1/alfred/brain")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 5. Missing ConnectInfo WITH valid token -> 200 OK.
    let req = Request::builder()
        .uri("/v1/alfred/brain")
        .header(ALFRED_TOKEN_HEADER, expected_token.clone())
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 6. Loopback with Tailscale-User-Login + wrong token -> 403 Forbidden.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .header("Tailscale-User-Login", "panterita@tailnet.ts.net")
        .header(ALFRED_TOKEN_HEADER, "wrong-token")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 7. Loopback with Tailscale-User-Login + valid X-Alfred-Token -> 200 OK.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .header("Tailscale-User-Login", "panterita@tailnet.ts.net")
        .header(ALFRED_TOKEN_HEADER, expected_token)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[test]
fn confirmation_gate_rejects_ambiguous_yes_and_expired_ttl() {
    let gate = ConfirmationGate::new();
    let conv = "conv-1";

    // Ambiguous phrase must be rejected and discarded.
    gate.propose(
        conv,
        PendingAction::new(
            "write_note",
            "Actualizar Perfil.md",
            json!({"path": "10-Usuario/Perfil.md"}),
        ),
    );
    assert!(matches!(
        gate.resolve(conv, "sí pero espera"),
        GateDecision::Ambiguous
    ));
    assert!(gate.pending_for(conv).is_none());

    // Strict affirmative within TTL -> Approved.
    let first = gate.propose(
        conv,
        PendingAction::new(
            "write_note",
            "Actualizar Perfil.md",
            json!({"path": "10-Usuario/Perfil.md"}),
        ),
    );
    let second = gate.propose(
        conv,
        PendingAction::new(
            "write_note",
            "Actualizar Metas.md",
            json!({"path": "10-Usuario/Metas.md"}),
        ),
    );

    // Proposing a second action must not drop the first; resolve_by_id binds to exact action_id.
    assert!(matches!(
        gate.resolve_by_id(conv, "wrong-id", true),
        GateDecision::NoPending
    ));
    match gate.resolve_by_id(conv, &second.id, true) {
        GateDecision::Approved(action) => assert_eq!(action.id, second.id),
        other => panic!("expected Approved for second, got {other:?}"),
    }
    match gate.resolve(conv, "sí") {
        GateDecision::Approved(action) => assert_eq!(action.id, first.id),
        other => panic!("expected Approved for first, got {other:?}"),
    }
    assert!(gate.pending_for(conv).is_none());

    // Expired TTL -> Expired.
    let fast_gate = ConfirmationGate::with_ttl(Duration::from_millis(10));
    fast_gate.propose(
        conv,
        PendingAction::new(
            "write_note",
            "Actualizar Perfil.md",
            json!({"path": "10-Usuario/Perfil.md"}),
        ),
    );
    std::thread::sleep(Duration::from_millis(25));
    assert!(matches!(
        fast_gate.resolve(conv, "sí"),
        GateDecision::Expired
    ));
    assert!(fast_gate.pending_for(conv).is_none());
}

#[tokio::test]
async fn brain_note_never_bypasses_confirmation_gate_even_with_approved_true() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let perfil_path = state.config.vault_root.join("10-Usuario/Perfil.md");
    let before = fs::read_to_string(&perfil_path).expect("read before");
    let app = build_app(state);

    // Even if client sends approved: true directly, protected paths MUST go through ConfirmationGate.
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/brain/note")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "path": "10-Usuario/Perfil.md",
                "content": "# Actualizado tras confirmar",
                "approved": true,
                "conversation_id": "conv-ui"
            })
            .to_string(),
        ))
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());

    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["status"], "requires_approval");
    let action_id = body["action_id"].as_str().expect("action_id").to_string();

    let during = fs::read_to_string(&perfil_path).expect("read during");
    assert_eq!(before, during, "protected note must not be modified yet");

    // Confirm via /v1/alfred/confirm/conv-ui with matching action_id.
    let mut confirm_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/confirm/conv-ui")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "approved": true,
                "action_id": action_id
            })
            .to_string(),
        ))
        .unwrap();
    confirm_req.extensions_mut().insert(loopback_connect_info());
    let confirm_resp = app.oneshot(confirm_req).await.unwrap();
    assert_eq!(confirm_resp.status(), StatusCode::OK);

    let after = fs::read_to_string(&perfil_path).expect("read after");
    assert_eq!(after, "# Actualizado tras confirmar");
}

#[tokio::test]
async fn confirm_endpoint_requires_non_empty_action_id_and_defaults_brain_conversation() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let perfil_path = state.config.vault_root.join("10-Usuario/Perfil.md");
    let before = fs::read_to_string(&perfil_path).expect("read before");
    let app = build_app(state);

    // Omitting conversation_id on /v1/alfred/brain/note must isolate under "brain".
    let mut write_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/brain/note")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "path": "10-Usuario/Perfil.md",
                "content": "# Cambio pendiente"
            })
            .to_string(),
        ))
        .unwrap();
    write_req.extensions_mut().insert(loopback_connect_info());

    let write_resp = app.clone().oneshot(write_req).await.unwrap();
    assert_eq!(write_resp.status(), StatusCode::ACCEPTED);
    let bytes = write_resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["conversation_id"], "brain");
    let action_id = body["action_id"].as_str().expect("action_id").to_string();

    // Missing action_id -> 400 Bad Request
    let mut missing_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/confirm/brain")
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "approved": true }).to_string()))
        .unwrap();
    missing_req.extensions_mut().insert(loopback_connect_info());
    let missing_resp = app.clone().oneshot(missing_req).await.unwrap();
    assert_eq!(missing_resp.status(), StatusCode::BAD_REQUEST);

    // Blank action_id -> 400 Bad Request
    let mut blank_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/confirm/brain")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({ "approved": true, "action_id": "   " }).to_string(),
        ))
        .unwrap();
    blank_req.extensions_mut().insert(loopback_connect_info());
    let blank_resp = app.clone().oneshot(blank_req).await.unwrap();
    assert_eq!(blank_resp.status(), StatusCode::BAD_REQUEST);

    // Note must still be unmodified after rejected confirmation calls.
    assert_eq!(fs::read_to_string(&perfil_path).unwrap(), before);

    // Valid action_id -> 200 OK
    let mut ok_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/confirm/brain")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({ "approved": true, "action_id": action_id }).to_string(),
        ))
        .unwrap();
    ok_req.extensions_mut().insert(loopback_connect_info());
    let ok_resp = app.oneshot(ok_req).await.unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(fs::read_to_string(&perfil_path).unwrap(), "# Cambio pendiente");
}

#[tokio::test]
async fn keys_endpoint_handles_empty_gmail_calendar_and_reloads_llm_router() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let app = build_app(state);

    // 1. GET /v1/alfred/keys on empty SecretStore -> 200 OK.
    let mut req = Request::builder()
        .uri("/v1/alfred/keys")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["gmail_configured"], false);
    assert_eq!(body["calendar_configured"], false);
    assert!(body["keys"].is_array());

    // 2. POST /v1/alfred/keys with empty Gmail/Calendar and a valid GROQ_API_KEY.
    let mut post_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/keys")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "keys": {
                    "GMAIL_ADDRESS": "",
                    "GMAIL_APP_PASSWORD": "",
                    "CALENDAR_ICS_URL": "",
                    "GROQ_API_KEY": "gsk_test_1234567890abcdef"
                }
            })
            .to_string(),
        ))
        .unwrap();
    post_req.extensions_mut().insert(loopback_connect_info());
    let post_resp = app.clone().oneshot(post_req).await.unwrap();
    assert_eq!(post_resp.status(), StatusCode::OK);
    let bytes = post_resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["gmail_configured"], false);
    assert_eq!(body["calendar_configured"], false);
    assert!(body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "groq"));

    // 3. GET /health reflects reloaded LlmRouter providers.
    let health_req = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let health_resp = app.oneshot(health_req).await.unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
    let bytes = health_resp.into_body().collect().await.unwrap().to_bytes();
    let health: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(health["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "groq"));
}

#[tokio::test]
async fn orchestrator_tools_use_source_id_and_propose_confirmation_for_protected_notes() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);

    // Create a local directory source in ApiHub.
    let docs_dir = tmp.path().join("docs");
    fs::create_dir_all(&docs_dir).unwrap();
    fs::write(docs_dir.join("notes.md"), "Alfred local source payload").unwrap();

    let created = state
        .hub
        .create_source(SourceCreate {
            name: "Local Docs".to_string(),
            kind: Some(SourceKind::LocalDir),
            url: docs_dir.to_string_lossy().to_string(),
            description: Some("Local docs".to_string()),
            method: None,
            auth_header: None,
            auth_value: None,
            enabled: Some(true),
        })
        .unwrap();

    let (tx, mut rx) = mpsc::channel(16);

    // 1. query_custom_api using `source_id` matching ApiHub::dynamic_tool_defs().
    let tc = ToolCall {
        id: "call-1".to_string(),
        name: "query_custom_api".to_string(),
        arguments: json!({
            "source_id": created.id,
            "query": "payload"
        }),
    };
    let out = state
        .orchestrator
        .run_tool_call("conv-tools", &tc, &tx)
        .await;
    assert!(
        out.contains("Alfred local source payload"),
        "expected source content in tool output, got: {out}"
    );

    // 2. write_vault_note on protected 10-Usuario/Perfil.md must propose confirmation, not write.
    let write_tc = ToolCall {
        id: "call-2".to_string(),
        name: "write_vault_note".to_string(),
        arguments: json!({
            "path": "10-Usuario/Perfil.md",
            "content": "# No debería escribirse directo"
        }),
    };
    let write_out = state
        .orchestrator
        .run_tool_call("conv-tools", &write_tc, &tx)
        .await;
    assert!(write_out.contains("Aprobación requerida"));

    let mut saw_confirm = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, SseEvent::Confirm { .. }) {
            saw_confirm = true;
        }
    }
    assert!(saw_confirm, "expected SseEvent::Confirm to be emitted");
    assert!(state.confirm.pending_for("conv-tools").is_some());
}

#[tokio::test]
async fn app_state_loads_credentials_from_env_file_when_configured() {
    let tmp = TempDir::new().expect("tempdir");
    let env_file = tmp.path().join("backend.env");
    fs::write(
        &env_file,
        "OPENROUTER_API_KEY=sk-or-v1-testdotenv9876543210\nOPENROUTER_MODEL=deepseek/deepseek-v4.1-flash-1214\nGROQ_API_KEY=\n",
    )
    .expect("write env");

    let mut cfg = ServerConfig::with_roots(
        tmp.path().join("vault"),
        tmp.path().join("cfg"),
        "127.0.0.1:0".to_string(),
        tmp.path().join("static"),
    );
    cfg.env_file = Some(env_file);
    fs::create_dir_all(&cfg.vault_root).expect("vault dir");

    let state = Arc::new(AppState::new(cfg).expect("AppState with env_file"));
    let providers = state.router.read().unwrap().configured_providers();
    assert!(
        providers.iter().any(|p| p == "openrouter"),
        "expected openrouter provider from .env, got {providers:?}"
    );
}
