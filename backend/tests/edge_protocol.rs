use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use alfred_core::{EdgeCommand, EdgeMessage, EdgeReply, EdgeSyncPayload, SecretStore, ToolCall};
use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use alfred_server::middlewares::auth::ALFRED_TOKEN_HEADER;
use alfred_server::services::brain::{GateDecision, SseEvent};
use alfred_server::services::edge::{is_safe_action, EdgeError, EdgeHub};
use alfred_server::services::vault::{VaultGuard, VaultService};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tower::ServiceExt;

fn setup_state(tmp: &TempDir) -> Arc<AppState> {
    let vault_root = tmp.path().join("vault");
    let config_dir = tmp.path().join("config");
    let static_dir = tmp.path().join("static");
    fs::create_dir_all(vault_root.join("50-Agenda")).expect("create 50-Agenda");
    fs::create_dir_all(vault_root.join("00-Capturas")).expect("create 00-Capturas");
    fs::create_dir_all(&config_dir).expect("create config_dir");
    fs::create_dir_all(&static_dir).expect("create static_dir");

    fs::write(
        vault_root.join("SOUL.md"),
        "# SOUL\nMayordomo de voz.\nNota con clave sk-or-v1-secretovalue9876543210\n",
    )
    .expect("write SOUL.md");
    fs::write(
        vault_root.join("Inicio.md"),
        "---\ntipo: inicio\nestado: activo\nactualizado: 2026-12-29\n---\n\n# Inicio\nPassword: my_ultra_secret_pw\n",
    )
    .expect("write Inicio.md");
    fs::write(
        vault_root.join("50-Agenda/Recordatorios.md"),
        "---\ntipo: agenda\nestado: activo\nactualizado: 2026-12-29\n---\n\n# Recordatorios\nLlamar al dentista.\n",
    )
    .expect("write Recordatorios.md");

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
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 22)),
        41234,
    ))
}

async fn spawn_server(state: Arc<AppState>) -> SocketAddr {
    let app = build_app(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("serve");
    });
    addr
}

#[test]
fn edge_sync_payload_is_backward_compatible_and_copies_only_groq_and_redacted_vault() {
    // 1. Legacy JSON without new fields still deserializes cleanly.
    let legacy: EdgeSyncPayload = serde_json::from_value(json!({
        "source": "legacy",
        "notes": ["a.md"],
        "timestamp_ms": 42
    }))
    .expect("deserialize legacy EdgeSyncPayload");
    assert_eq!(legacy.source, "legacy");
    assert_eq!(legacy.groq_api_key, None);
    assert_eq!(legacy.groq_model, None);
    assert_eq!(legacy.vault_snapshot, BTreeMap::new());

    // 2. Selective sync payload includes ONLY GROQ_API_KEY + GROQ_MODEL + redacted snapshot.
    let tmp = TempDir::new().expect("tempdir");
    let state = setup_state(&tmp);
    let env_path = tmp.path().join("test.env");
    let mut secrets = SecretStore::load(&env_path).expect("load secret store");
    secrets
        .save_key("GROQ_API_KEY", "gsk_only_groq_key_123456789")
        .unwrap();
    secrets
        .save_key("GROQ_MODEL", "llama-3.3-70b-versatile")
        .unwrap();
    secrets
        .save_key("GMAIL_ADDRESS", "secret-mail@example.com")
        .unwrap();
    secrets
        .save_key("GMAIL_APP_PASSWORD", "gmail_app_pw_99887766")
        .unwrap();
    secrets
        .save_key("CALENDAR_ICS_URL", "https://calendar.example.com/private.ics")
        .unwrap();
    secrets
        .save_key("OPENROUTER_API_KEY", "sk-or-v1-never-sync-this-123456")
        .unwrap();
    secrets
        .save_key("GEMINI_API_KEY", "AIzaSyNeverSyncGemini1234567890")
        .unwrap();
    secrets
        .save_key("OPENAI_API_KEY", "sk-openai-never-sync-123456")
        .unwrap();
    secrets
        .save_key("OLLAMA_API_KEY", "ollama-never-sync-123456")
        .unwrap();
    secrets
        .save_key("ALFRED_ACCESS_TOKEN", "alfred-token-never-sync-abcdef")
        .unwrap();

    // Inject an exact secret value inside Recordatorios.md to confirm secret-value redaction.
    let vault_root = state.config.vault_root.clone();
    fs::write(
        vault_root.join("50-Agenda/Recordatorios.md"),
        "Recordatorio con gmail_app_pw_99887766 y dentista.\n",
    )
    .unwrap();

    let vault = VaultService::new(&vault_root);
    let payload = EdgeHub::build_sync_payload(&secrets, &vault);
    assert_eq!(
        payload.groq_api_key.as_deref(),
        Some("gsk_only_groq_key_123456789")
    );
    assert_eq!(
        payload.groq_model.as_deref(),
        Some("llama-3.3-70b-versatile")
    );
    assert!(payload.vault_snapshot.contains_key("SOUL.md"));
    assert!(payload.vault_snapshot.contains_key("Inicio.md"));
    assert!(payload.vault_snapshot.contains_key("50-Agenda/Recordatorios.md"));

    let serialized = serde_json::to_string(&payload).expect("serialize payload");
    for forbidden in [
        "secret-mail@example.com",
        "gmail_app_pw_99887766",
        "private.ics",
        "sk-or-v1-never-sync-this-123456",
        "AIzaSyNeverSyncGemini1234567890",
        "sk-openai-never-sync-123456",
        "ollama-never-sync-123456",
        "alfred-token-never-sync-abcdef",
        "sk-or-v1-secretovalue9876543210",
        "my_ultra_secret_pw",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "forbidden secret `{forbidden}` leaked into EdgeSyncPayload: {serialized}"
        );
    }
    assert!(
        serialized.contains("Llamar al dentista") || serialized.contains("dentista"),
        "expected legitimate vault note content to remain"
    );
}

#[test]
fn pairing_info_generates_offline_svg_qr_and_env_snippet() {
    let hub = EdgeHub::new();
    let info = hub
        .build_pairing_info("wss://pc.tailnet.ts.net/v1/alfred/edge/ws", "tok-abc-123")
        .expect("pairing info");
    assert_eq!(info.ws_url, "wss://pc.tailnet.ts.net/v1/alfred/edge/ws");
    assert_eq!(info.token, "tok-abc-123");
    assert_eq!(info.device, "moto-g31");
    assert!(info.env_snippet.contains("ALFRED_ACCESS_TOKEN=tok-abc-123"));
    assert!(info
        .env_snippet
        .contains("ALFRED_WS_URL=wss://pc.tailnet.ts.net/v1/alfred/edge/ws"));
    assert!(info.qr_svg.contains("<svg"));
    assert!(info.qr_data_uri.starts_with("data:image/svg+xml;base64,"));
    let parsed_qr: Value = serde_json::from_str(&info.qr_payload).expect("qr_payload JSON");
    assert_eq!(parsed_qr["token"], "tok-abc-123");
    assert_eq!(
        parsed_qr["ws_url"],
        "wss://pc.tailnet.ts.net/v1/alfred/edge/ws"
    );
}

#[test]
fn ingest_offline_capture_sanitizes_path_redacts_secrets_and_writes_frontmatter() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_root = tmp.path().join("vault");
    fs::create_dir_all(vault_root.join("00-Capturas")).unwrap();
    let guard = VaultGuard::new(&vault_root);
    let hub = EdgeHub::new();

    let rel = hub
        .ingest_offline_capture(
            &guard,
            "../../Idea rápida: ¡token secreto!",
            "Anotar clave sk-or-v1-shouldredact123456 y comprar café.",
            "cap_ABCDEF123456",
        )
        .expect("ingest capture");

    assert!(
        rel.starts_with("00-Capturas/") && rel.ends_with(".md"),
        "unexpected capture path: {rel}"
    );
    assert!(!rel.contains(".."));
    assert!(!rel.contains("token"));

    let saved = fs::read_to_string(vault_root.join(&rel)).expect("read saved capture");
    assert!(saved.starts_with("---\n"));
    assert!(saved.contains("tipo: captura"));
    assert!(saved.contains("estado: pendiente"));
    assert!(saved.contains("actualizado:"));
    assert!(saved.contains("comprar café"));
    assert!(!saved.contains("sk-or-v1-shouldredact123456"));

    // Case-sensitive API key in title must never leak into filename under 00-Capturas/.
    let key_rel = hub
        .ingest_offline_capture(
            &guard,
            "Nota AIzaSyNeverSyncGemini1234567890",
            "Cuerpo de prueba",
            "cap_key_01",
        )
        .expect("ingest key capture");
    assert!(
        !key_rel.to_ascii_lowercase().contains("aizasyneversyncgemini"),
        "API key leaked into capture filename: {key_rel}"
    );
    assert!(key_rel.contains("-captura-"));
    let key_saved = fs::read_to_string(vault_root.join(&key_rel)).expect("read key capture");
    assert!(!key_saved.contains("AIzaSyNeverSyncGemini1234567890"));

    // Exact extra_secrets value in title must also fall back to `captura`.
    let extra_rel = hub
        .ingest_offline_capture_with_secrets(
            &guard,
            "Recordar frase_privada_exacta_9911",
            "Detalle benigno",
            "cap_extra_02",
            &["frase_privada_exacta_9911".to_string()],
        )
        .expect("ingest extra secret capture");
    assert!(
        !extra_rel.to_ascii_lowercase().contains("frase"),
        "extra secret leaked into capture filename: {extra_rel}"
    );
    assert!(extra_rel.contains("-captura-"));
}

#[tokio::test]
async fn edge_routes_enforce_tailscale_auth_and_reject_sensitive_unconfirmed_rpc() {
    let tmp = TempDir::new().expect("tempdir");
    let state = setup_state(&tmp);
    let token = state.access_token.clone();
    let app = build_app(state);

    // 1. Remote request without token -> 403 on status, pairing, rpc.
    for (method, uri) in [
        ("GET", "/v1/alfred/edge/status"),
        ("GET", "/v1/alfred/edge/pairing"),
        ("POST", "/v1/alfred/edge/rpc"),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("Content-Type", "application/json")
            .body(if method == "POST" {
                Body::from(json!({ "action": "telemetry", "args": {} }).to_string())
            } else {
                Body::empty()
            })
            .unwrap();
        req.extensions_mut().insert(remote_connect_info());
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must require auth"
        );
    }

    // 2. Pairing endpoint with Tailscale header + valid token builds wss:// URL.
    let mut pair_req = Request::builder()
        .uri("/v1/alfred/edge/pairing")
        .header("Host", "alfred-pc.tailnet.ts.net")
        .header("Tailscale-User-Login", "panterita@tailnet.ts.net")
        .header(ALFRED_TOKEN_HEADER, token.clone())
        .body(Body::empty())
        .unwrap();
    pair_req.extensions_mut().insert(loopback_connect_info());
    let pair_resp = app.clone().oneshot(pair_req).await.unwrap();
    assert_eq!(pair_resp.status(), StatusCode::OK);
    assert_eq!(
        pair_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body: Value =
        serde_json::from_slice(&pair_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["ws_url"],
        "wss://alfred-pc.tailnet.ts.net/v1/alfred/edge/ws"
    );
    assert_eq!(body["token"], token);
    assert!(body["qr_data_uri"]
        .as_str()
        .unwrap()
        .starts_with("data:image/svg+xml;base64,"));

    // 2b. Multi-value proxy headers use first item; invalid host chars fall back safely.
    let mut multi_req = Request::builder()
        .uri("/v1/alfred/edge/pairing")
        .header("X-Forwarded-Host", "pc.tailnet.ts.net, proxy.internal")
        .header("X-Forwarded-Proto", "https, http")
        .header(ALFRED_TOKEN_HEADER, token.clone())
        .body(Body::empty())
        .unwrap();
    multi_req.extensions_mut().insert(loopback_connect_info());
    let multi_resp = app.clone().oneshot(multi_req).await.unwrap();
    assert_eq!(multi_resp.status(), StatusCode::OK);
    let multi_body: Value =
        serde_json::from_slice(&multi_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        multi_body["ws_url"],
        "wss://pc.tailnet.ts.net/v1/alfred/edge/ws"
    );

    let mut spoof_req = Request::builder()
        .uri("/v1/alfred/edge/pairing")
        .header("X-Forwarded-Host", "evil.example@pc.tailnet.ts.net")
        .header(ALFRED_TOKEN_HEADER, token.clone())
        .body(Body::empty())
        .unwrap();
    spoof_req.extensions_mut().insert(loopback_connect_info());
    let spoof_resp = app.clone().oneshot(spoof_req).await.unwrap();
    assert_eq!(spoof_resp.status(), StatusCode::OK);
    let spoof_body: Value =
        serde_json::from_slice(&spoof_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        spoof_body["ws_url"],
        "ws://127.0.0.1:8787/v1/alfred/edge/ws"
    );

    // 3. POST /v1/alfred/edge/rpc rejects unconfirmed tap/swipe/text_input with 400 (even with confirmed: true).
    for action in ["tap", "swipe", "text_input", "TAP"] {
        let mut rpc_req = Request::builder()
            .method("POST")
            .uri("/v1/alfred/edge/rpc")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "action": action,
                    "args": { "x": 100, "y": 200 },
                    "confirmed": true
                })
                .to_string(),
            ))
            .unwrap();
        rpc_req.extensions_mut().insert(loopback_connect_info());
        let resp = app.clone().oneshot(rpc_req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "sensitive action `{action}` must be rejected without ConfirmationGate"
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["requires_confirmation"], true);
    }
}

#[tokio::test]
async fn websocket_sync_telemetry_rpc_offline_capture_and_timeout_cleanup() {
    let tmp = TempDir::new().expect("tempdir");
    let state = setup_state(&tmp);
    {
        let mut secrets = state.secrets.write().unwrap();
        secrets
            .save_key("GROQ_API_KEY", "gsk_ws_sync_test_1234567890")
            .unwrap();
        secrets.save_key("GROQ_MODEL", "whisper-large-v3").unwrap();
        secrets
            .save_key("GMAIL_APP_PASSWORD", "gmail_secret_ws_no_leak")
            .unwrap();
    }
    let addr = spawn_server(Arc::clone(&state)).await;
    let url = format!("ws://{addr}/v1/alfred/edge/ws?device=moto-g31");

    // Note: real TCP loopback has ConnectInfo(127.0.0.1) so no token required; also send token to exercise header path.
    let mut request = url.into_client_request().expect("ws request");
    request
        .headers_mut()
        .insert(ALFRED_TOKEN_HEADER, state.access_token.parse().unwrap());

    let (mut ws, _) = connect_async(request).await.expect("ws connect");

    // 1. Server immediately sends sync_payload on connect.
    let first = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("sync frame timeout")
        .expect("stream item")
        .expect("ws frame");
    let sync_msg: EdgeMessage = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(sync_msg.kind, "sync_payload");
    let sync_payload: EdgeSyncPayload = serde_json::from_value(sync_msg.payload).unwrap();
    assert_eq!(
        sync_payload.groq_api_key.as_deref(),
        Some("gsk_ws_sync_test_1234567890")
    );
    assert!(sync_payload.vault_snapshot.contains_key("SOUL.md"));
    let raw_sync = first.to_text().unwrap();
    assert!(!raw_sync.contains("gmail_secret_ws_no_leak"));
    assert!(!raw_sync.contains(&state.access_token));

    // 2. Heartbeat + telemetry update edge status.
    let telemetry_msg = EdgeMessage {
        id: "tel-1".to_string(),
        kind: "telemetry".to_string(),
        payload: json!({ "battery_pct": 84, "charging": false, "network": "tailscale" }),
        timestamp_ms: 1000,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&telemetry_msg).unwrap().into(),
    ))
    .await
    .unwrap();
    let hb_msg = EdgeMessage {
        id: "hb-1".to_string(),
        kind: "heartbeat".to_string(),
        payload: json!({}),
        timestamp_ms: 1001,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&hb_msg).unwrap().into(),
    ))
    .await
    .unwrap();
    // Wait for heartbeat_ack so server has processed both telemetry & heartbeat.
    let hb_ack = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("hb_ack timeout")
        .expect("stream item")
        .expect("ws frame");
    let hb_ack_msg: EdgeMessage = serde_json::from_str(hb_ack.to_text().unwrap()).unwrap();
    assert_eq!(hb_ack_msg.kind, "heartbeat_ack");

    let status = state.edge.status();
    assert!(status.connected);
    assert_eq!(status.device.as_deref(), Some("moto-g31"));
    assert_eq!(status.telemetry.unwrap()["battery_pct"], 84);

    // 3. Round-trip RPC request -> rpc_reply.
    let edge_clone = Arc::clone(&state.edge);
    let rpc_handle = tokio::spawn(async move {
        edge_clone
            .send_rpc(
                EdgeCommand {
                    action: "flashlight".to_string(),
                    args: json!({ "on": true }),
                },
                Duration::from_secs(2),
            )
            .await
    });
    let rpc_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("rpc_request timeout")
        .expect("stream item")
        .expect("ws frame");
    let rpc_req: EdgeMessage = serde_json::from_str(rpc_frame.to_text().unwrap()).unwrap();
    assert_eq!(rpc_req.kind, "rpc_request");
    assert_eq!(rpc_req.payload["action"], "flashlight");

    let rpc_reply = EdgeMessage {
        id: rpc_req.id,
        kind: "rpc_reply".to_string(),
        payload: serde_json::to_value(EdgeReply {
            ok: true,
            message: "linterna encendida".to_string(),
            data: Some(json!({ "on": true })),
        })
        .unwrap(),
        timestamp_ms: 1002,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&rpc_reply).unwrap().into(),
    ))
    .await
    .unwrap();
    let reply = rpc_handle.await.unwrap().expect("rpc reply");
    assert!(reply.ok);
    assert_eq!(reply.message, "linterna encendida");
    assert_eq!(state.edge.pending_rpc_count(), 0);

    // 4. Offline capture -> saved in 00-Capturas/ and acked via capture_ack.
    let cap_msg = EdgeMessage {
        id: "cap-99".to_string(),
        kind: "offline_capture".to_string(),
        payload: json!({
            "capture_id": "offline-xyz12345",
            "title": "Nota desde el bus",
            "body": "Revisar proyecto Alfred con gmail_secret_ws_no_leak"
        }),
        timestamp_ms: 1003,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&cap_msg).unwrap().into(),
    ))
    .await
    .unwrap();
    let ack_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("capture_ack timeout")
        .expect("stream item")
        .expect("ws frame");
    let ack_msg: EdgeMessage = serde_json::from_str(ack_frame.to_text().unwrap()).unwrap();
    assert_eq!(ack_msg.kind, "capture_ack");
    assert_eq!(ack_msg.id, "cap-99");
    assert_eq!(ack_msg.payload["ok"], true);
    let saved_rel = ack_msg.payload["path"].as_str().unwrap().to_string();
    assert!(saved_rel.starts_with("00-Capturas/"));
    let saved_content = fs::read_to_string(state.config.vault_root.join(&saved_rel)).unwrap();
    assert!(saved_content.contains("Revisar proyecto Alfred"));
    assert!(!saved_content.contains("gmail_secret_ws_no_leak"));

    // 5. RPC timeout cleans up pending_rpcs map cleanly.
    let err = state
        .edge
        .send_rpc(
            EdgeCommand {
                action: "vibrate".to_string(),
                args: json!({ "ms": 200 }),
            },
            Duration::from_millis(80),
        )
        .await
        .expect_err("expected timeout");
    assert!(matches!(err, EdgeError::Timeout(_)));
    assert_eq!(state.edge.pending_rpc_count(), 0);

    // 6. Close WS and verify hub marks disconnected.
    ws.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!state.edge.status().connected);
}

#[tokio::test]
async fn orchestrator_edge_command_requires_confirmation_for_sensitive_touch() {
    let tmp = TempDir::new().expect("tempdir");
    let state = setup_state(&tmp);
    let (tx, mut rx) = mpsc::channel(16);

    let tc = ToolCall {
        id: "tc-edge-tap".to_string(),
        name: "edge_command".to_string(),
        arguments: json!({
            "action": "tap",
            "args": { "x": 540, "y": 1200 }
        }),
    };
    let out = state
        .orchestrator
        .run_tool_call("conv-edge", &tc, &tx)
        .await;
    assert!(out.contains("Aprobación requerida"), "got: {out}");

    let mut saw_confirm = false;
    while let Ok(ev) = rx.try_recv() {
        if let SseEvent::Confirm {
            kind, description, ..
        } = ev
        {
            if kind == "edge_command" {
                assert!(
                    description.contains("540") && description.contains("1200"),
                    "confirmation description must preview args, got: {description}"
                );
                saw_confirm = true;
            }
        }
    }
    assert!(saw_confirm, "expected SseEvent::Confirm with kind edge_command");
    assert!(state.confirm.pending_for("conv-edge").is_some());

    // Sensitive text_input containing a secret redacts the preview before displaying to user.
    let secret_tc = ToolCall {
        id: "tc-edge-text".to_string(),
        name: "edge_command".to_string(),
        arguments: json!({
            "action": "text_input",
            "args": { "text": "enviar sk-or-v1-shouldredact123456 ahora" }
        }),
    };
    let _ = state
        .orchestrator
        .run_tool_call("conv-edge-secret", &secret_tc, &tx)
        .await;
    while let Ok(ev) = rx.try_recv() {
        if let SseEvent::Confirm { description, .. } = ev {
            assert!(!description.contains("sk-or-v1-shouldredact123456"));
            assert!(description.contains("[REDACTED_KEY]"));
        }
    }

    // Read-only telemetry tool reports disconnected cleanly without confirmation.
    let tel_tc = ToolCall {
        id: "tc-edge-tel".to_string(),
        name: "edge_telemetry".to_string(),
        arguments: json!({}),
    };
    let tel_out = state
        .orchestrator
        .run_tool_call("conv-edge", &tel_tc, &tx)
        .await;
    assert!(tel_out.contains("\"connected\":false"));

    for action in ["screencap", "alarm", "launch_app", "battery_guard"] {
        assert!(
            is_safe_action(action),
            "expected `{action}` to be enabled in SAFE_EDGE_ACTIONS"
        );
    }
}

#[tokio::test]
async fn approved_sensitive_edge_command_injects_confirmed_true_over_websocket() {
    let tmp = TempDir::new().expect("tempdir");
    let state = setup_state(&tmp);
    let addr = spawn_server(Arc::clone(&state)).await;
    let url = format!("ws://{addr}/v1/alfred/edge/ws?device=moto-g31");

    let mut request = url.into_client_request().expect("ws request");
    request
        .headers_mut()
        .insert(ALFRED_TOKEN_HEADER, state.access_token.parse().unwrap());
    let (mut ws, _) = connect_async(request).await.expect("ws connect");

    // Drain initial sync_payload frame.
    let first = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("sync frame timeout")
        .expect("stream item")
        .expect("ws frame");
    let sync_msg: EdgeMessage = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(sync_msg.kind, "sync_payload");

    // 1. Propose sensitive `tap` tool call -> ConfirmationGate queues PendingAction.
    let (tx, _rx) = mpsc::channel(8);
    let tc = ToolCall {
        id: "tc-tap-confirm".to_string(),
        name: "edge_command".to_string(),
        arguments: json!({
            "action": "tap",
            "args": { "x": 540, "y": 1200 }
        }),
    };
    let out = state
        .orchestrator
        .run_tool_call("conv-edge-approved", &tc, &tx)
        .await;
    assert!(out.contains("Aprobación requerida"), "got: {out}");

    let pending = state
        .confirm
        .pending_for("conv-edge-approved")
        .expect("pending edge_command confirmation");
    let GateDecision::Approved(approved_action) =
        state
            .confirm
            .resolve_by_id("conv-edge-approved", &pending.id, true)
    else {
        panic!("expected GateDecision::Approved");
    };

    // 2. Execute approved action and verify outgoing WS rpc_request carries confirmed=true.
    let state_exec = Arc::clone(&state);
    let exec_handle = tokio::spawn(async move {
        state_exec
            .orchestrator
            .execute_pending_action(&approved_action)
            .await
    });

    let rpc_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("rpc_request timeout")
        .expect("stream item")
        .expect("ws frame");
    let rpc_msg: EdgeMessage = serde_json::from_str(rpc_frame.to_text().unwrap()).unwrap();
    assert_eq!(rpc_msg.kind, "rpc_request");
    let sent_cmd: EdgeCommand = serde_json::from_value(rpc_msg.payload).unwrap();
    assert_eq!(sent_cmd.action, "tap");
    assert_eq!(sent_cmd.args["x"], 540);
    assert_eq!(sent_cmd.args["y"], 1200);
    assert_eq!(sent_cmd.args["confirmed"].as_bool(), Some(true));

    let rpc_reply = EdgeMessage {
        id: rpc_msg.id,
        kind: "rpc_reply".to_string(),
        payload: serde_json::to_value(EdgeReply {
            ok: true,
            message: "tap ejecutado (540, 1200)".to_string(),
            data: Some(json!({ "x": 540, "y": 1200 })),
        })
        .unwrap(),
        timestamp_ms: 2001,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&rpc_reply).unwrap().into(),
    ))
    .await
    .unwrap();

    let exec_result = exec_handle
        .await
        .unwrap()
        .expect("execute_pending_action ok");
    assert!(
        exec_result.contains("tap ejecutado"),
        "expected edge reply in output, got: {exec_result}"
    );

    // 3. Even if args was Null, confirmed=true is still injected into a JSON object.
    let null_tc = ToolCall {
        id: "tc-tap-null-args".to_string(),
        name: "edge_command".to_string(),
        arguments: json!({
            "action": "tap",
            "args": null
        }),
    };
    let _ = state
        .orchestrator
        .run_tool_call("conv-edge-null-args", &null_tc, &tx)
        .await;
    let null_pending = state
        .confirm
        .pending_for("conv-edge-null-args")
        .expect("pending null-args edge_command");
    let GateDecision::Approved(null_approved) =
        state
            .confirm
            .resolve_by_id("conv-edge-null-args", &null_pending.id, true)
    else {
        panic!("expected GateDecision::Approved for null args");
    };

    let state_exec2 = Arc::clone(&state);
    let exec_handle2 = tokio::spawn(async move {
        state_exec2
            .orchestrator
            .execute_pending_action(&null_approved)
            .await
    });

    let rpc_frame2 = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("rpc_request timeout (null args)")
        .expect("stream item")
        .expect("ws frame");
    let rpc_msg2: EdgeMessage = serde_json::from_str(rpc_frame2.to_text().unwrap()).unwrap();
    let sent_cmd2: EdgeCommand = serde_json::from_value(rpc_msg2.payload).unwrap();
    assert_eq!(sent_cmd2.action, "tap");
    assert_eq!(sent_cmd2.args, json!({ "confirmed": true }));

    let rpc_reply2 = EdgeMessage {
        id: rpc_msg2.id,
        kind: "rpc_reply".to_string(),
        payload: serde_json::to_value(EdgeReply {
            ok: false,
            message: "tap requiere coordenada x".to_string(),
            data: None,
        })
        .unwrap(),
        timestamp_ms: 2002,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&rpc_reply2).unwrap().into(),
    ))
    .await
    .unwrap();
    let _ = exec_handle2.await.unwrap();

    ws.close(None).await.unwrap();
}
