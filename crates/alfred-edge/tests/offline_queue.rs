use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use alfred_core::{EdgeSyncPayload, SecretStore};
use alfred_edge::hardware::HardwareController;
use alfred_edge::offline::{DrainReport, OfflineSentinel};
use alfred_edge::ws_client::{run_daemon_with_sentinel, EdgeConfig};
use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    method_line: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> CapturedHttpRequest {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.expect("read http bytes");
        assert!(n > 0, "unexpected EOF reading HTTP headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.split("\r\n");
    let method_line = lines.next().unwrap_or_default().to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.expect("read http body");
        assert!(n > 0, "unexpected EOF reading HTTP body");
        buf.extend_from_slice(&tmp[..n]);
    }

    CapturedHttpRequest {
        method_line,
        headers,
        body: buf[header_end..header_end + content_len].to_vec(),
    }
}

async fn spawn_mock_groq_server() -> (SocketAddr, Arc<Mutex<Vec<CapturedHttpRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("local_addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let req = read_http_request(&mut stream).await;
            let path = req.method_line.split_whitespace().nth(1).unwrap_or("");
            let response_json = if path.ends_with("/chat/completions") {
                json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Modo centinela activo: anotado."
                        }
                    }]
                })
                .to_string()
            } else if path.ends_with("/audio/transcriptions") {
                json!({
                    "text": "Recordar comprar café"
                })
                .to_string()
            } else {
                json!({ "error": "not found" }).to_string()
            };

            let status_line = if path.ends_with("/chat/completions")
                || path.ends_with("/audio/transcriptions")
            {
                "HTTP/1.1 200 OK"
            } else {
                "HTTP/1.1 404 Not Found"
            };
            captured_bg.lock().unwrap().push(req);

            let raw_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_json.len(),
                response_json
            );
            let _ = stream.write_all(raw_resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    (addr, captured)
}

#[tokio::test]
async fn queues_capture_offline_and_drains_on_reconnect() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("sentinel/offline.db");
    let sentinel = OfflineSentinel::open(&db_path).expect("open OfflineSentinel");

    #[cfg(unix)]
    {
        let mode = fs::metadata(&db_path).expect("stat db").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "SQLite DB must be created with 0600 perms");
    }

    assert!(sentinel.queue_capture("   ", "body").is_err());
    assert!(sentinel.queue_capture("title", "   ").is_err());

    let c1 = sentinel
        .queue_capture("Idea café", "Comprar grano y revisar sk-test-secret1234567890")
        .expect("queue c1");
    let c2 = sentinel
        .queue_capture("Llamar mecánico", "Preguntar por frenos")
        .expect("queue c2");

    assert!(!c1.synced);
    assert!(!c2.synced);
    assert!(
        !c1.body.contains("sk-test-secret1234567890"),
        "queue_capture must redact secrets before persisting"
    );

    let pending = sentinel.pending_captures().expect("pending");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, c1.id);
    assert_eq!(pending[1].id, c2.id);

    // Confirm no raw secret leaked into the SQLite file on disk.
    let db_bytes = fs::read(&db_path).expect("read db");
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(!db_lossy.contains("sk-test-secret1234567890"));

    // First drain: c1 is NACKed (Ok(false)), c2 is ACKed (Ok(true)).
    let sent_ids = Arc::new(Mutex::new(Vec::new()));
    let sent_ids_1 = Arc::clone(&sent_ids);
    let c2_id = c2.id.clone();
    let report1 = sentinel
        .drain_with(move |cap| {
            let ids = Arc::clone(&sent_ids_1);
            let target = c2_id.clone();
            async move {
                ids.lock().unwrap().push(cap.id.clone());
                Ok(cap.id == target)
            }
        })
        .await
        .expect("drain 1");
    assert_eq!(
        report1,
        DrainReport {
            attempted: 2,
            synced: 1,
            failed: 1,
        }
    );

    let remaining = sentinel.pending_captures().expect("pending after drain 1");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, c1.id);

    // Second drain: transport failure leaves c1 pending.
    let report2 = sentinel
        .drain_with(|_| async { Err("socket closed".to_string()) })
        .await
        .expect("drain 2");
    assert_eq!(
        report2,
        DrainReport {
            attempted: 1,
            synced: 0,
            failed: 1,
        }
    );
    assert_eq!(sentinel.pending_captures().unwrap().len(), 1);

    // Third drain: c1 gets ACKed; c2 MUST NOT be re-sent.
    let attempts_3 = Arc::new(AtomicUsize::new(0));
    let attempts_3_cb = Arc::clone(&attempts_3);
    let report3 = sentinel
        .drain_with(move |cap| {
            let counter = Arc::clone(&attempts_3_cb);
            let expected = c1.id.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                assert_eq!(cap.id, expected);
                Ok(true)
            }
        })
        .await
        .expect("drain 3");
    assert_eq!(
        report3,
        DrainReport {
            attempted: 1,
            synced: 1,
            failed: 0,
        }
    );
    assert_eq!(attempts_3.load(Ordering::SeqCst), 1);
    assert!(sentinel.pending_captures().unwrap().is_empty());

    // Fourth drain: nothing left to send.
    let report4 = sentinel
        .drain_with(|_| async { panic!("must not send already synced captures") })
        .await
        .expect("drain 4");
    assert_eq!(report4, DrainReport::default());
}

#[tokio::test]
async fn applies_sync_payload_builds_sentinel_prompt_and_calls_mock_groq() {
    let (addr, captured) = spawn_mock_groq_server().await;
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("sentinel/offline.db");
    let secrets_path = tmp.path().join("keys/keys.env");

    let mut initial_secrets = SecretStore::load(&secrets_path).expect("load secrets");
    initial_secrets
        .save_key("ALFRED_SERVER_WS_URL", "ws://100.64.0.1:8765/edge/ws")
        .unwrap();
    initial_secrets
        .save_key("ALFRED_ACCESS_TOKEN", "tok-edge-local")
        .unwrap();

    let sentinel = OfflineSentinel::open(&db_path)
        .expect("open sentinel")
        .with_groq_endpoints(
            format!("http://{addr}/openai/v1/chat/completions"),
            format!("http://{addr}/openai/v1/audio/transcriptions"),
        );

    // Without GROQ_API_KEY, sentinel_chat must return a clear error.
    let missing_err = sentinel
        .sentinel_chat(&initial_secrets, "hola")
        .await
        .expect_err("expected missing GROQ_API_KEY error");
    assert!(
        missing_err.to_string().contains("GROQ_API_KEY"),
        "unexpected error: {missing_err}"
    );

    let mut snapshot = BTreeMap::new();
    snapshot.insert(
        "SOUL.md".to_string(),
        "# SOUL\nMayordomo conciso y sereno.\n".to_string(),
    );
    snapshot.insert(
        "Inicio.md".to_string(),
        "# Inicio\nProyecto Alpha activo.\npassword: should_redact_pw\n".to_string(),
    );
    snapshot.insert(
        "50-Agenda/Recordatorios.md".to_string(),
        "# Recordatorios\nDentista el martes 10:00.\n".to_string(),
    );

    let payload = EdgeSyncPayload {
        source: "pc-hub".to_string(),
        notes: snapshot.keys().cloned().collect(),
        timestamp_ms: 1_700_000_000_000,
        groq_api_key: Some("gsk_mock_sentinel_123456".to_string()),
        groq_model: Some("llama-test-model".to_string()),
        vault_snapshot: snapshot,
    };

    sentinel
        .apply_sync_payload(&payload, &secrets_path)
        .expect("apply sync payload");

    #[cfg(unix)]
    {
        let mode = fs::metadata(&secrets_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "keys.env must stay 0600");
    }

    let reloaded = SecretStore::load(&secrets_path).expect("reload secrets");
    assert_eq!(
        reloaded.get("ALFRED_SERVER_WS_URL"),
        Some("ws://100.64.0.1:8765/edge/ws")
    );
    assert_eq!(reloaded.get("ALFRED_ACCESS_TOKEN"), Some("tok-edge-local"));
    assert_eq!(
        reloaded.get("GROQ_API_KEY"),
        Some("gsk_mock_sentinel_123456")
    );
    assert_eq!(reloaded.get("GROQ_MODEL"), Some("llama-test-model"));
    assert_eq!(reloaded.get("OPENROUTER_API_KEY"), None);
    assert_eq!(reloaded.get("GMAIL_APP_PASSWORD"), None);

    let prompt = sentinel
        .build_sentinel_system_prompt()
        .expect("build sentinel prompt");
    assert!(prompt.contains("Mayordomo conciso y sereno"));
    assert!(prompt.contains("Proyecto Alpha activo"));
    assert!(prompt.contains("Dentista el martes 10:00"));
    assert!(prompt.contains("00-Capturas/"));
    assert!(prompt.to_ascii_lowercase().contains("centinela"));
    assert!(
        !prompt.contains("should_redact_pw"),
        "snapshot must be redacted before storage/prompt"
    );

    let reply = sentinel
        .sentinel_chat(&reloaded, "Hola Alfred, anota mi duda")
        .await
        .expect("sentinel chat");
    assert_eq!(reply, "Modo centinela activo: anotado.");

    let transcript = sentinel
        .transcribe_groq_whisper(&reloaded, b"OggS-fake-audio-bytes", "nota.ogg")
        .await
        .expect("groq whisper");
    assert_eq!(transcript, "Recordar comprar café");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);

    let chat_req = &reqs[0];
    assert_eq!(
        chat_req.headers.get("authorization").map(String::as_str),
        Some("Bearer gsk_mock_sentinel_123456")
    );
    let chat_json: serde_json::Value =
        serde_json::from_slice(&chat_req.body).expect("parse chat body");
    assert_eq!(chat_json["model"], "llama-test-model");
    assert_eq!(chat_json["stream"], false);
    assert_eq!(chat_json["messages"][0]["role"], "system");
    assert_eq!(chat_json["messages"][1]["role"], "user");
    assert_eq!(
        chat_json["messages"][1]["content"],
        "Hola Alfred, anota mi duda"
    );

    let whisper_req = &reqs[1];
    assert_eq!(
        whisper_req.headers.get("authorization").map(String::as_str),
        Some("Bearer gsk_mock_sentinel_123456")
    );
    let ct = whisper_req
        .headers
        .get("content-type")
        .expect("content-type header");
    assert!(
        ct.starts_with("multipart/form-data"),
        "expected multipart content-type, got {ct}"
    );
    let whisper_body = String::from_utf8_lossy(&whisper_req.body);
    assert!(whisper_body.contains("whisper-large-v3-turbo"));
    assert!(whisper_body.contains("nota.ogg"));
    assert!(whisper_body.contains("OggS-fake-audio-bytes"));
}

#[tokio::test]
async fn end_to_end_offline_drain_writes_to_server_00_capturas() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_root = tmp.path().join("vault");
    let config_dir = tmp.path().join("server_config");
    let static_dir = tmp.path().join("static");
    fs::create_dir_all(vault_root.join("50-Agenda")).unwrap();
    fs::create_dir_all(vault_root.join("00-Capturas")).unwrap();
    fs::create_dir_all(&config_dir).unwrap();
    fs::create_dir_all(&static_dir).unwrap();

    fs::write(vault_root.join("SOUL.md"), "# SOUL\nAlfred servidor.\n").unwrap();
    fs::write(vault_root.join("Inicio.md"), "# Inicio\nMesa de control.\n").unwrap();
    fs::write(
        vault_root.join("50-Agenda/Recordatorios.md"),
        "# Recordatorios\nPagar agua.\n",
    )
    .unwrap();

    let cfg = ServerConfig::with_roots(
        vault_root.clone(),
        config_dir,
        "127.0.0.1:0".to_string(),
        static_dir,
    );
    let state = Arc::new(AppState::new(cfg).expect("AppState"));
    {
        let mut s = state.secrets.write().unwrap();
        s.save_key("GROQ_API_KEY", "gsk_e2e_groq_only_987654")
            .unwrap();
        s.save_key("GROQ_MODEL", "llama-3.3-70b-versatile").unwrap();
        s.save_key("OPENROUTER_API_KEY", "sk-or-v1-must-never-sync")
            .unwrap();
        s.save_key("GMAIL_APP_PASSWORD", "gmail-pw-must-never-sync")
            .unwrap();
    }

    let token = state.access_token.clone();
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

    let edge_db = tmp.path().join("edge/offline.db");
    let edge_secrets = tmp.path().join("edge/keys.env");
    let sentinel = OfflineSentinel::open(&edge_db).expect("open edge db");

    sentinel
        .queue_capture("Idea offline 1", "Anotación con gsk_secret_in_body_123456")
        .unwrap();
    sentinel
        .queue_capture("Idea offline 2", "Comprar filtro de agua")
        .unwrap();

    let edge_cfg = EdgeConfig {
        ws_url: format!("ws://{addr}/v1/alfred/edge/ws"),
        access_token: token,
        device: "moto-g31".to_string(),
        connect_timeout: Duration::from_secs(5),
        heartbeat_interval: Duration::from_secs(10),
        telemetry_interval: Duration::from_secs(30),
        min_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
    };

    let hw = Arc::new(HardwareController::new());
    let daemon = tokio::spawn(run_daemon_with_sentinel(
        edge_cfg.clone(),
        Arc::clone(&hw),
        sentinel.clone(),
        edge_secrets.clone(),
    ));

    // Wait for both captures to drain and receive capture_ack.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if sentinel.pending_captures().unwrap().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for offline captures to drain"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    daemon.abort();
    let _ = daemon.await;

    let captures_dir = vault_root.join("00-Capturas");
    let mut files = Vec::new();
    for entry in fs::read_dir(&captures_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("md") {
            files.push(path);
        }
    }
    assert_eq!(files.len(), 2, "expected exactly 2 notes in 00-Capturas/");

    let mut combined = String::new();
    for file in &files {
        let content = fs::read_to_string(file).unwrap();
        assert!(content.contains("tipo: captura"));
        assert!(content.contains("estado: pendiente"));
        assert!(content.contains("origen: moto-g31"));
        assert!(!content.contains("gsk_secret_in_body_123456"));
        combined.push_str(&content);
    }
    assert!(combined.contains("Idea offline 1"));
    assert!(combined.contains("Idea offline 2"));
    assert!(combined.contains("Comprar filtro de agua"));

    // Confirm edge keys.env received ONLY Groq settings and not PC secrets.
    let phone_secrets = SecretStore::load(&edge_secrets).expect("load edge secrets");
    assert_eq!(
        phone_secrets.get("GROQ_API_KEY"),
        Some("gsk_e2e_groq_only_987654")
    );
    assert_eq!(phone_secrets.get("OPENROUTER_API_KEY"), None);
    assert_eq!(phone_secrets.get("GMAIL_APP_PASSWORD"), None);
    #[cfg(unix)]
    {
        let mode = fs::metadata(&edge_secrets).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Confirm snapshot was saved read-only on the phone.
    assert!(sentinel
        .read_snapshot("50-Agenda/Recordatorios.md")
        .unwrap()
        .unwrap()
        .contains("Pagar agua"));

    // Reconnect a second time: zero duplicate files created.
    let daemon2 = tokio::spawn(run_daemon_with_sentinel(
        edge_cfg,
        hw,
        sentinel.clone(),
        edge_secrets,
    ));
    tokio::time::sleep(Duration::from_millis(250)).await;
    daemon2.abort();
    let _ = daemon2.await;

    let count_after = fs::read_dir(&captures_dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .ok()
                .is_some_and(|f| f.path().extension().and_then(|x| x.to_str()) == Some("md"))
        })
        .count();
    assert_eq!(count_after, 2, "reconnect must not duplicate synced captures");
}

#[tokio::test]
async fn sentinel_chat_redacts_secrets_without_redacting_config_values() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("local_addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let req = read_http_request(&mut stream).await;
        captured_bg.lock().unwrap().push(req);

        let response_json = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Dispositivo moto-g31 con llama-3.3-70b-versatile en ws://100.64.0.1:8765/v1/alfred/edge/ws y db /data/adb/alfred/offline.db; clave plain-groq-secret-value-99 y tok-edge-secret-99"
                }
            }]
        })
        .to_string();
        let raw_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_json.len(),
            response_json
        );
        let _ = stream.write_all(raw_resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });

    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("sentinel/offline.db");
    let secrets_path = tmp.path().join("keys/keys.env");
    let mut secrets = SecretStore::load(&secrets_path).expect("load secrets");
    secrets.save_key("ALFRED_DEVICE", "moto-g31").unwrap();
    secrets
        .save_key("GROQ_MODEL", "llama-3.3-70b-versatile")
        .unwrap();
    secrets
        .save_key(
            "ALFRED_SERVER_WS_URL",
            "ws://100.64.0.1:8765/v1/alfred/edge/ws",
        )
        .unwrap();
    secrets
        .save_key("ALFRED_EDGE_DB_PATH", "/data/adb/alfred/offline.db")
        .unwrap();
    secrets
        .save_key("ALFRED_ACCESS_TOKEN", "tok-edge-secret-99")
        .unwrap();
    secrets
        .save_key("GROQ_API_KEY", "plain-groq-secret-value-99")
        .unwrap();

    let sentinel = OfflineSentinel::open(&db_path)
        .expect("open sentinel")
        .with_groq_endpoints(
            format!("http://{addr}/openai/v1/chat/completions"),
            format!("http://{addr}/openai/v1/audio/transcriptions"),
        );

    let prompt = "Estado de moto-g31 usando llama-3.3-70b-versatile hacia ws://100.64.0.1:8765/v1/alfred/edge/ws (/data/adb/alfred/offline.db) con plain-groq-secret-value-99 y tok-edge-secret-99";
    let reply = sentinel
        .sentinel_chat(&secrets, prompt)
        .await
        .expect("sentinel chat");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let chat_json: serde_json::Value =
        serde_json::from_slice(&reqs[0].body).expect("parse chat body");
    let sent_user = chat_json["messages"][1]["content"]
        .as_str()
        .expect("user message string");

    for expected_visible in [
        "moto-g31",
        "llama-3.3-70b-versatile",
        "ws://100.64.0.1:8765/v1/alfred/edge/ws",
        "/data/adb/alfred/offline.db",
    ] {
        assert!(
            sent_user.contains(expected_visible),
            "user prompt must preserve `{expected_visible}`, got: {sent_user}"
        );
        assert!(
            reply.contains(expected_visible),
            "reply must preserve `{expected_visible}`, got: {reply}"
        );
    }

    for expected_hidden in ["plain-groq-secret-value-99", "tok-edge-secret-99"] {
        assert!(
            !sent_user.contains(expected_hidden),
            "user prompt must redact `{expected_hidden}`, got: {sent_user}"
        );
        assert!(
            !reply.contains(expected_hidden),
            "reply must redact `{expected_hidden}`, got: {reply}"
        );
    }
}
