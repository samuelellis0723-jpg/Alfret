use std::net::SocketAddr;
use std::time::Duration;

use alfred_core::llm::{LlmError, LlmRouter};
use alfred_core::{ChatMessage, ChatRequest, LlmDelta, ProviderConfig, ProviderId, Role, SecretStore};
use futures_util::StreamExt;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_mock_server<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Vec<u8>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = handler(req).await;
            let _ = socket.write_all(&resp).await;
            let _ = socket.shutdown().await;
        }
    });
    addr
}

fn sse_response(chunks: &[&str]) -> Vec<u8> {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes()
}

fn simple_request() -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage {
            role: Role::User,
            content: "Saluda".to_string(),
            tool_call_id: None,
            tool_calls: vec![],
        }],
        tools: vec![],
        model: None,
        temperature: Some(0.2),
        max_tokens: Some(64),
    }
}

fn mock_provider(name: &str, addr: SocketAddr) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::Custom(name.to_string()),
        base_url: format!("http://{addr}/v1"),
        model: "mock-model".to_string(),
        api_key_env: "MOCK_API_KEY".to_string(),
        enabled: true,
    }
}

#[tokio::test]
async fn fails_over_to_second_provider_on_429_rate_limit() {
    let addr1 = spawn_mock_server(|_| async {
        b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 10\r\nConnection: close\r\n\r\nrate limit"
            .to_vec()
    })
    .await;

    let addr2 = spawn_mock_server(|_| async {
        sse_response(&[
            r#"{"choices":[{"delta":{"content":"Hola "}}]}"#,
            r#"{"choices":[{"delta":{"content":"señor"}}]}"#,
            "[DONE]",
        ])
    })
    .await;

    let router = LlmRouter::with_providers(
        vec![mock_provider("p1", addr1), mock_provider("p2", addr2)],
        Duration::from_secs(2),
    );

    let mut stream = router.stream_chat(simple_request()).await.unwrap();
    let mut text = String::new();
    let mut saw_done = false;
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            LlmDelta::Text(delta) => text.push_str(&delta),
            LlmDelta::Done => saw_done = true,
            other => panic!("unexpected delta: {other:?}"),
        }
    }

    assert_eq!(text, "Hola señor");
    assert!(saw_done);
}

#[tokio::test]
async fn fails_over_on_503_and_first_byte_timeout() {
    let addr_503 = spawn_mock_server(|_| async {
        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 11\r\nConnection: close\r\n\r\nunavailable"
            .to_vec()
    })
    .await;

    let addr_slow = spawn_mock_server(|_| async {
        tokio::time::sleep(Duration::from_millis(350)).await;
        sse_response(&[r#"{"choices":[{"delta":{"content":"late"}}]}"#, "[DONE]"])
    })
    .await;

    let addr_ok = spawn_mock_server(|_| async {
        sse_response(&[
            r#"{"choices":[{"delta":{"content":"Listo"}}]}"#,
            "[DONE]",
        ])
    })
    .await;

    let router = LlmRouter::with_providers(
        vec![
            mock_provider("p503", addr_503),
            mock_provider("pslow", addr_slow),
            mock_provider("pok", addr_ok),
        ],
        Duration::from_millis(100),
    );

    let mut stream = router.stream_chat(simple_request()).await.unwrap();
    let mut text = String::new();
    let mut saw_done = false;
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            LlmDelta::Text(delta) => text.push_str(&delta),
            LlmDelta::Done => saw_done = true,
            other => panic!("unexpected delta: {other:?}"),
        }
    }

    assert_eq!(text, "Listo");
    assert!(saw_done);
}

#[tokio::test]
async fn parses_incremental_tool_calls_and_done_sse_stream() {
    let addr = spawn_mock_server(|_| async {
        sse_response(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"read_note","arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Inicio.md\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "[DONE]",
        ])
    })
    .await;

    let router =
        LlmRouter::with_providers(vec![mock_provider("tools", addr)], Duration::from_secs(2));

    let mut stream = router.stream_chat(simple_request()).await.unwrap();
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }

    assert_eq!(events.len(), 2);
    match &events[0] {
        LlmDelta::ToolCall(tc) => {
            assert_eq!(tc.id, "call_abc");
            assert_eq!(tc.name, "read_note");
            assert_eq!(tc.arguments, json!({"path": "Inicio.md"}));
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
    assert_eq!(events[1], LlmDelta::Done);
}

#[tokio::test]
async fn empty_secret_store_returns_no_providers_configured_without_panicking() {
    let store = SecretStore::empty();
    let router = LlmRouter::from_secrets(&store);

    assert!(router.configured_providers().is_empty());

    let err = match router.stream_chat(simple_request()).await {
        Ok(_) => panic!("expected NoProvidersConfigured error"),
        Err(e) => e,
    };
    assert!(matches!(err, LlmError::NoProvidersConfigured));
}

#[test]
fn from_secrets_orders_providers_by_priority_and_skips_empty_ollama() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.env");
    let mut file_store = SecretStore::load(&path).unwrap();
    file_store.save_key("OPENAI_API_KEY", "sk-openai").unwrap();
    file_store.save_key("GEMINI_API_KEY", "AIza-gemini").unwrap();
    file_store.save_key("GROQ_API_KEY", "gsk_groq").unwrap();
    file_store.save_key("OPENROUTER_API_KEY", "sk-or-v1").unwrap();
    file_store.save_key("OLLAMA_BASE_URL", "").unwrap();

    let router = LlmRouter::from_secrets(&file_store);
    assert_eq!(
        router.configured_providers(),
        vec!["openrouter", "groq", "gemini", "openai"]
    );

    file_store
        .save_key("OLLAMA_BASE_URL", "http://127.0.0.1:11434/v1")
        .unwrap();
    let router_with_ollama = LlmRouter::from_secrets(&file_store);
    assert_eq!(
        router_with_ollama.configured_providers(),
        vec!["openrouter", "groq", "gemini", "openai", "ollama"]
    );
}
