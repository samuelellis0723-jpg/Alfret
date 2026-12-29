use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use alfred_server::middlewares::auth::ALFRED_TOKEN_HEADER;
use alfred_server::services::noca::{AtSpiSummary, SkydiveBlocked, SkydiveSession};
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
        "---\ntipo: perfil\nestado: completo\nactualizado: 2026-12-29\n---\n\n# Perfil\n",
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

#[test]
fn skydive_aborts_frame_when_password_field_is_focused() {
    let cases = [
        AtSpiSummary {
            focused_role: "password text".to_string(),
            focused_name: "Secret".to_string(),
            window_title: "Login".to_string(),
            app_name: "firefox".to_string(),
        },
        AtSpiSummary {
            focused_role: "PASSWORD".to_string(),
            focused_name: String::new(),
            window_title: "Terminal".to_string(),
            app_name: "gnome-terminal".to_string(),
        },
        AtSpiSummary {
            focused_role: "entry".to_string(),
            focused_name: "Master key".to_string(),
            window_title: "KeePassXC - Vault.kdbx".to_string(),
            app_name: "keepassxc".to_string(),
        },
        AtSpiSummary {
            focused_role: "text".to_string(),
            focused_name: "Unlock".to_string(),
            window_title: "Bitwarden".to_string(),
            app_name: "chromium".to_string(),
        },
        AtSpiSummary {
            focused_role: "text".to_string(),
            focused_name: String::new(),
            window_title: "1Password".to_string(),
            app_name: "1password".to_string(),
        },
        AtSpiSummary {
            focused_role: "text".to_string(),
            focused_name: "Ingresa tu contraseña".to_string(),
            window_title: "Autenticación".to_string(),
            app_name: "gnome-shell".to_string(),
        },
        AtSpiSummary {
            focused_role: "text".to_string(),
            focused_name: "Enter passphrase".to_string(),
            window_title: "pinentry-gtk-2".to_string(),
            app_name: "pinentry".to_string(),
        },
        AtSpiSummary {
            focused_role: "dialog".to_string(),
            focused_name: String::new(),
            window_title: "Authentication Required".to_string(),
            app_name: "polkit-gnome-authentication-agent-1".to_string(),
        },
    ];

    for tree in &cases {
        assert_eq!(
            SkydiveSession::guard_frame(tree),
            Err(SkydiveBlocked::PasswordFieldActive),
            "expected password block for {tree:?}"
        );
    }

    let safe = AtSpiSummary {
        focused_role: "text".to_string(),
        focused_name: "Buscar notas".to_string(),
        window_title: "Obsidian — cerebro-Alfred".to_string(),
        app_name: "obsidian".to_string(),
    };
    assert_eq!(SkydiveSession::guard_frame(&safe), Ok(()));

    // Fail closed when AT-SPI is unavailable, timed out, or returns blank metadata.
    assert_eq!(
        SkydiveSession::guard_frame(&AtSpiSummary::default()),
        Err(SkydiveBlocked::AtSpiUnavailable)
    );
    assert_eq!(
        SkydiveSession::guard_frame(&AtSpiSummary {
            focused_role: "  ".to_string(),
            focused_name: String::new(),
            window_title: "\t".to_string(),
            app_name: "\n".to_string(),
        }),
        Err(SkydiveBlocked::AtSpiUnavailable)
    );
}

#[test]
fn skydive_aborts_on_escape_key_or_mouse_movement_over_40px() {
    let anchor = (100, 100);

    assert_eq!(SkydiveSession::check_brake(anchor, (139, 100), false), Ok(()));
    assert_eq!(SkydiveSession::check_brake(anchor, (140, 100), false), Ok(()));
    // Pythagorean 3-4-5 triangle scaled by 8: sqrt(24^2 + 32^2) == 40.0 px exact.
    assert_eq!(SkydiveSession::check_brake(anchor, (124, 132), false), Ok(()));

    match SkydiveSession::check_brake(anchor, (141, 100), false) {
        Err(SkydiveBlocked::MouseMoved { distance_px }) => {
            assert!((distance_px - 41.0).abs() < 1e-6, "unexpected distance {distance_px}");
        }
        other => panic!("expected MouseMoved for 41px, got {other:?}"),
    }

    match SkydiveSession::check_brake(anchor, (140, 101), false) {
        Err(SkydiveBlocked::MouseMoved { distance_px }) => {
            assert!(distance_px > 40.0, "expected > 40.0, got {distance_px}");
        }
        other => panic!("expected MouseMoved for >40px diagonal, got {other:?}"),
    }

    assert_eq!(
        SkydiveSession::check_brake(anchor, anchor, true),
        Err(SkydiveBlocked::EscapePressed)
    );
    assert_eq!(
        SkydiveSession::check_brake(anchor, (200, 200), true),
        Err(SkydiveBlocked::EscapePressed)
    );
}

#[tokio::test]
async fn skydive_routes_require_tailscale_auth_and_manage_lifecycle() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let token = state.access_token.clone();
    let app = build_app(state);

    // 1. Proxy header without token -> 403 Forbidden on every skydive route.
    for (method, uri) in [
        ("GET", "/v1/alfred/skydive/status"),
        ("POST", "/v1/alfred/skydive/start"),
        ("POST", "/v1/alfred/skydive/stop"),
        ("POST", "/v1/alfred/skydive/step"),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("X-Forwarded-For", "100.64.0.12")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(loopback_connect_info());
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must require Tailscale token behind proxy headers"
        );
    }

    // 2. Initial status with valid token -> active == false.
    let mut req = Request::builder()
        .method("GET")
        .uri("/v1/alfred/skydive/status")
        .header(ALFRED_TOKEN_HEADER, &token)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["active"], false);
    assert_eq!(body["steps_count"], 0);

    // 3. Start -> active == true.
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/skydive/start")
        .header(ALFRED_TOKEN_HEADER, &token)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["active"], true);

    // 4. Status reflects active == true.
    let mut req = Request::builder()
        .method("GET")
        .uri("/v1/alfred/skydive/status")
        .header(ALFRED_TOKEN_HEADER, &token)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["active"], true);

    // 5. Stop -> active == false.
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/skydive/stop")
        .header(ALFRED_TOKEN_HEADER, &token)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["active"], false);

    // 6. Step when inactive -> 409 Conflict with clean JSON and zero image data.
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/skydive/step")
        .header(ALFRED_TOKEN_HEADER, &token)
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "prompt": "¿Qué hay en pantalla?" }).to_string()))
        .unwrap();
    req.extensions_mut().insert(loopback_connect_info());
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body["error"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(body["blocked"], false);
    assert!(body.get("image").is_none());
    assert!(body.get("png_base64").is_none());
}
