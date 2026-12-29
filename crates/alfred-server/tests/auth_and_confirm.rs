use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use alfred_server::api::auth::ALFRED_TOKEN_HEADER;
use alfred_server::brain::confirm::{ConfirmationGate, GateDecision, PendingAction};
use alfred_server::config::ServerConfig;
use alfred_server::{build_app, AppState};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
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

    // 2. Loopback with X-Forwarded-For without X-Alfred-Token -> 403 Forbidden.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .header("X-Forwarded-For", "100.64.0.12")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 3. Loopback with Tailscale-User-Login without X-Alfred-Token -> 403 Forbidden.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .header("Tailscale-User-Login", "panterita@tailnet.ts.net")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 4. Loopback with Tailscale-User-Login + wrong token -> 403 Forbidden.
    let mut req = Request::builder()
        .uri("/v1/alfred/brain")
        .header("Tailscale-User-Login", "panterita@tailnet.ts.net")
        .header(ALFRED_TOKEN_HEADER, "wrong-token")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 5. Loopback with Tailscale-User-Login + valid X-Alfred-Token -> 200 OK.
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
    gate.propose(
        conv,
        PendingAction::new(
            "write_note",
            "Actualizar Perfil.md",
            json!({"path": "10-Usuario/Perfil.md"}),
        ),
    );
    match gate.resolve(conv, "sí") {
        GateDecision::Approved(action) => {
            assert_eq!(action.kind, "write_note");
        }
        other => panic!("expected Approved, got {other:?}"),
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
async fn brain_note_requires_approval_for_protected_user_notes() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let perfil_path = state.config.vault_root.join("10-Usuario/Perfil.md");
    let before = fs::read_to_string(&perfil_path).expect("read before");
    let app = build_app(state);

    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/brain/note")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "path": "10-Usuario/Perfil.md",
                "content": "# Sobrescrito sin permiso",
                "approved": false
            })
            .to_string(),
        ))
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["status"], "requires_approval");

    let after = fs::read_to_string(&perfil_path).expect("read after");
    assert_eq!(before, after, "protected note must not be modified");
}

#[tokio::test]
async fn keys_endpoint_returns_200_with_empty_secret_store() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let app = build_app(state);

    let mut req = Request::builder()
        .uri("/v1/alfred/keys")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["gmail_configured"], false);
    assert_eq!(body["calendar_configured"], false);
    assert!(body["keys"].is_array());
}
