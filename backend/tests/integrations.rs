use std::fs;
use std::sync::Arc;

use alfred_core::{SecretStore, ToolCall};
use alfred_server::app::AppState;
use alfred_server::config::ServerConfig;
use alfred_server::services::brain::{PendingAction, SseEvent};
use alfred_server::services::integrations::{
    CalendarClient, GmailClient, IntegrationError, WebTools,
};
use chrono::{TimeZone, Utc};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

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

fn secret_store_from(tmp: &TempDir, name: &str, pairs: &[(&str, &str)]) -> SecretStore {
    let env_path = tmp.path().join(name);
    let mut store = SecretStore::load(&env_path).expect("load temp SecretStore");
    for (k, v) in pairs {
        store.save_key(k, v).expect("save secret key");
    }
    store
}

async fn spawn_mock_http_server(
    handler: impl Fn(String) -> (u16, &'static str, String) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("mock local_addr");
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, content_type, body) = handler(target.to_string());
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    format!("http://{addr}")
}

#[test]
fn optional_gmail_and_calendar_stay_disabled_cleanly_without_keys() {
    let empty = SecretStore::empty();
    assert!(GmailClient::from_secrets(&empty).is_none());
    assert!(CalendarClient::from_secrets(&empty).is_none());

    let tmp = TempDir::new().expect("tempdir");

    // Partial Gmail credentials stay disabled.
    let only_addr = secret_store_from(&tmp, "only_addr.env", &[("GMAIL_ADDRESS", "u@gmail.com")]);
    assert!(GmailClient::from_secrets(&only_addr).is_none());

    let only_pass =
        secret_store_from(&tmp, "only_pass.env", &[("GMAIL_APP_PASSWORD", "abcd efgh ijkl mnop")]);
    assert!(GmailClient::from_secrets(&only_pass).is_none());

    let blank_gmail = secret_store_from(
        &tmp,
        "blank_gmail.env",
        &[("GMAIL_ADDRESS", "   "), ("GMAIL_APP_PASSWORD", "   ")],
    );
    assert!(GmailClient::from_secrets(&blank_gmail).is_none());

    // Valid Gmail credentials enable the client, and Debug never leaks password.
    let valid_gmail = secret_store_from(
        &tmp,
        "valid_gmail.env",
        &[
            ("GMAIL_ADDRESS", "alfred.user@gmail.com"),
            ("GMAIL_APP_PASSWORD", "super-secret-app-pass-1234"),
        ],
    );
    let client = GmailClient::from_secrets(&valid_gmail).expect("valid GmailClient");
    assert_eq!(client.address(), "alfred.user@gmail.com");
    let dbg = format!("{client:?}");
    assert!(
        !dbg.contains("super-secret-app-pass-1234"),
        "GmailClient Debug leaked password: {dbg}"
    );

    // Invalid or non-public Calendar ICS URLs stay disabled.
    for (idx, bad_url) in [
        "",
        "   ",
        "not-a-url",
        "file:///etc/passwd",
        "http://127.0.0.1/cal.ics",
        "http://localhost:8080/cal.ics",
        "http://169.254.169.254/latest/cal.ics",
        "http://192.168.1.50/cal.ics",
    ]
    .iter()
    .enumerate()
    {
        let store = secret_store_from(&tmp, &format!("bad_cal_{idx}.env"), &[("CALENDAR_ICS_URL", bad_url)]);
        assert!(
            CalendarClient::from_secrets(&store).is_none(),
            "expected CalendarClient::from_secrets to return None for `{bad_url}`"
        );
    }

    // Valid public HTTPS Calendar URL enables client, and Debug redacts private path token.
    let cal_token = "private-abc1234567890secret";
    let valid_cal = secret_store_from(
        &tmp,
        "valid_cal.env",
        &[(
            "CALENDAR_ICS_URL",
            &format!("https://calendar.google.com/calendar/ical/user/{cal_token}/basic.ics"),
        )],
    );
    let cal = CalendarClient::from_secrets(&valid_cal).expect("valid CalendarClient");
    let cal_dbg = format!("{cal:?}");
    assert!(
        !cal_dbg.contains(cal_token),
        "CalendarClient Debug leaked secret path token: {cal_dbg}"
    );
}

#[tokio::test]
async fn gmail_prepare_send_always_requires_confirmation_and_validates_fields() {
    let tmp = TempDir::new().expect("tempdir");
    let store = secret_store_from(
        &tmp,
        "gmail.env",
        &[
            ("GMAIL_ADDRESS", "sender@gmail.com"),
            ("GMAIL_APP_PASSWORD", "app-pass-ultra-secret"),
        ],
    );
    let client = GmailClient::from_secrets(&store).expect("gmail client");

    // Rejects invalid recipients (including CRLF header injection and multiple recipients).
    for bad_to in [
        "",
        "   ",
        "not-an-email",
        "missing@domain",
        "a@b.com, c@d.com",
        "a@b.com\r\nBcc: evil@attacker.com",
        "a@b.com\nCc: evil@attacker.com",
        "Name <a@b.com>",
    ] {
        let err = client
            .prepare_send(bad_to, "Asunto", "Cuerpo")
            .expect_err(&format!("expected invalid recipient error for `{bad_to}`"));
        assert!(
            matches!(err, IntegrationError::InvalidInput(_)),
            "unexpected error for `{bad_to}`: {err:?}"
        );
    }

    // Rejects empty/CRLF subject and empty/NUL body.
    assert!(matches!(
        client.prepare_send("dest@example.com", "   ", "Cuerpo"),
        Err(IntegrationError::InvalidInput(_))
    ));
    assert!(matches!(
        client.prepare_send("dest@example.com", "Hola\r\nBcc: x@y.com", "Cuerpo"),
        Err(IntegrationError::InvalidInput(_))
    ));
    assert!(matches!(
        client.prepare_send("dest@example.com", "Hola", "   "),
        Err(IntegrationError::InvalidInput(_))
    ));
    assert!(matches!(
        client.prepare_send("dest@example.com", "Hola", "texto\0nulo"),
        Err(IntegrationError::InvalidInput(_))
    ));

    // Valid call returns PendingAction without touching network, redacting secrets from description.
    let custom_secret = "mi-secreto-smtp-unico-9988";
    let api_key = "sk-or-v1-secretkeyabcdef1234567890";
    let action = client
        .prepare_send_with_secrets(
            "dest@example.com",
            &format!("Resumen {api_key}"),
            &format!("Contenido con {custom_secret}"),
            &[custom_secret.to_string()],
        )
        .expect("prepare valid email");
    assert_eq!(action.kind, "gmail_send");
    assert_eq!(action.payload["from"], "sender@gmail.com");
    assert_eq!(action.payload["to"], "dest@example.com");
    assert!(
        !action.description.contains(api_key),
        "API key leaked in description: {}",
        action.description
    );
    assert!(
        !action.description.contains(custom_secret),
        "custom secret leaked in description: {}",
        action.description
    );
    assert!(
        !action.description.contains("app-pass-ultra-secret"),
        "app password leaked in description: {}",
        action.description
    );

    // execute_approved_send rejects wrong PendingAction kind.
    let wrong = PendingAction::new(
        "write_vault_note",
        "not email",
        json!({ "to": "dest@example.com", "subject": "Hola", "body": "Cuerpo" }),
    );
    assert!(matches!(
        client.execute_approved_send(&wrong).await,
        Err(IntegrationError::InvalidAction(_))
    ));
}

#[test]
fn calendar_parse_ics_unfolds_lines_and_filters_upcoming_events() {
    let now = Utc.with_ymd_and_hms(2026, 12, 29, 12, 0, 0).unwrap();
    let raw_ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Alfred//Test//ES\r\n",
        // Past event (excluded)
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Reunion pasada\r\n",
        "DTSTART:20261229T080000Z\r\n",
        "DTEND:20261229T090000Z\r\n",
        "END:VEVENT\r\n",
        // Cancelled upcoming event (excluded)
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Reunion cancelada\r\n",
        "STATUS:CANCELLED\r\n",
        "DTSTART:20261230T100000Z\r\n",
        "END:VEVENT\r\n",
        // Far future event beyond days_ahead=7 (excluded)
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Conferencia lejana\r\n",
        "DTSTART:20270215T150000Z\r\n",
        "END:VEVENT\r\n",
        // Upcoming event #2 (out of order in file, folded lines + escapes + secret)
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Revision de arquitectura\\, fase \r\n",
        " dos y tres\r\n",
        "LOCATION:Sala Norte\\;\r\n",
        "\tPiso 4\r\n",
        "DESCRIPTION:Revisar pendientes\\nClave accidental sk-or-v1-calendarsecret12345678 \r\n",
        " y notas\\\\finales\r\n",
        "DTSTART;TZID=America/Mexico_City:20261231T100000\r\n",
        "DTEND;TZID=America/Mexico_City:20261231T110000\r\n",
        "END:VEVENT\r\n",
        // Upcoming event #1 (all-day VALUE=DATE)
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Cierre anual\r\n",
        "DTSTART;VALUE=DATE:20261230\r\n",
        "DTEND;VALUE=DATE:20261231\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let events = CalendarClient::parse_ics(raw_ics, now, 7);
    assert_eq!(events.len(), 2, "expected 2 upcoming events, got: {events:?}");

    assert_eq!(events[0].summary, "Cierre anual");
    assert!(events[0].all_day);
    assert_eq!(events[0].start, "2026-12-30");

    assert_eq!(events[1].summary, "Revision de arquitectura, fase dos y tres");
    assert!(!events[1].all_day);
    assert_eq!(events[1].location, "Sala Norte;Piso 4");
    assert!(
        events[1].description.contains('\n'),
        "expected \\n unescaped in description: {:?}",
        events[1].description
    );
    assert!(
        events[1].description.contains("notas\\finales"),
        "expected \\\\ unescaped in description: {:?}",
        events[1].description
    );
    assert!(
        !events[1].description.contains("sk-or-v1-calendarsecret12345678"),
        "secret leaked in calendar description: {:?}",
        events[1].description
    );
}

#[tokio::test]
async fn web_tools_html_to_markdown_search_weather_and_ssrf_block() {
    let base = spawn_mock_http_server(|target| {
        if target.starts_with("/search") {
            let html = concat!(
                "<html><body>",
                "<div class='result'>",
                "<a class='result__a' href='//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=1'><b>Rust</b> &amp; Tokio</a>",
                "<a class='result__snippet'>Lenguaje seguro con token sk-or-v1-searchsecret12345678</a>",
                "</div>",
                "<div class='result'>",
                "<a class='result__a' href='https://docs.rs/tokio'>Docs Tokio</a>",
                "<div class='result__snippet'>Runtime as&iacute;ncrono &#169; 2026</div>",
                "</div>",
                "</body></html>"
            );
            (200, "text/html; charset=utf-8", html.to_string())
        } else if target.starts_with("/geocode") {
            let body = json!({
                "results": [{
                    "name": "Ciudad de México",
                    "admin1": "CDMX",
                    "country": "México",
                    "latitude": 19.4326,
                    "longitude": -99.1332,
                    "timezone": "America/Mexico_City"
                }]
            })
            .to_string();
            (200, "application/json", body)
        } else if target.starts_with("/forecast") {
            let body = json!({
                "timezone": "America/Mexico_City",
                "current": {
                    "temperature_2m": 21.5,
                    "apparent_temperature": 20.8,
                    "relative_humidity_2m": 45.0,
                    "wind_speed_10m": 12.3,
                    "weather_code": 2
                },
                "daily": {
                    "time": ["2026-12-29", "2026-12-30"],
                    "weather_code": [2, 61],
                    "temperature_2m_max": [24.0, 19.5],
                    "temperature_2m_min": [10.0, 9.0],
                    "precipitation_sum": [0.0, 4.2]
                }
            })
            .to_string();
            (200, "application/json", body)
        } else {
            (404, "text/plain", "not found".to_string())
        }
    })
    .await;

    let web = WebTools::with_endpoints(
        format!("{base}/search"),
        format!("{base}/geocode"),
        format!("{base}/forecast"),
    );

    // Search parsing + DuckDuckGo redirect unwrap + entity decode + redaction.
    let results = web.search("rust tokio", 5).await.expect("mock search");
    assert_eq!(results.len(), 2, "unexpected search results: {results:?}");
    assert_eq!(results[0].title, "Rust & Tokio");
    assert_eq!(results[0].url, "https://rust-lang.org/");
    assert!(!results[0].snippet.contains("sk-or-v1-searchsecret12345678"));
    assert!(results[0].snippet.contains("[REDACTED"));
    assert_eq!(results[1].url, "https://docs.rs/tokio");

    // Weather geocoding + forecast + WMO Spanish descriptions.
    let report = web
        .weather("Ciudad de México")
        .await
        .expect("mock weather");
    assert!(report.location.contains("Ciudad de México"));
    assert!((report.temperature_c - 21.5).abs() < f64::EPSILON);
    assert!((report.feels_like_c - 20.8).abs() < f64::EPSILON);
    assert!((report.humidity_pct - 45.0).abs() < f64::EPSILON);
    assert!((report.wind_kmh - 12.3).abs() < f64::EPSILON);
    assert_eq!(report.description, "Parcialmente nublado");
    assert_eq!(report.daily.len(), 2);
    assert_eq!(report.daily[1].description, "Lluvia ligera");

    // SSRF protection MUST remain active on fetch_markdown even with custom endpoints.
    for blocked in [
        "http://169.254.169.254/latest",
        "http://127.0.0.1:8787/health",
        "http://localhost:8080/",
        "file:///etc/passwd",
    ] {
        let err = web
            .fetch_markdown(blocked)
            .await
            .expect_err(&format!("expected SSRF block for `{blocked}`"));
        assert!(
            matches!(err, IntegrationError::BlockedUrl(_)),
            "expected BlockedUrl for `{blocked}`, got: {err:?}"
        );
    }

    // HTML -> Markdown strips script/style/noscript/svg/comments, decodes entities, blocks javascript: links, redacts secrets.
    let sample_html = concat!(
        "<html><head><title>Guía &amp; Notas</title>",
        "<style>body { color: red; }</style>",
        "<script>alert('xss_secret_payload');</script></head>",
        "<body><!-- hidden comment -->",
        "<noscript>enable js</noscript>",
        "<svg><path d='M0 0'/></svg>",
        "<h1>Título principal</h1>",
        "<p>Visita <a href='/docs'>la documentación</a> o <a href='javascript:alert(1)'>enlace malo</a>.</p>",
        "<ul><li>Uno</li><li>Dos con token sk-or-v1-htmlsecret1234567890</li></ul>",
        "</body></html>"
    );
    let page = WebTools::html_to_markdown(sample_html, "https://example.com/guide");
    assert_eq!(page.title, "Guía & Notas");
    assert!(!page.truncated);
    assert!(!page.markdown.contains("xss_secret_payload"));
    assert!(!page.markdown.contains("color: red"));
    assert!(!page.markdown.contains("enable js"));
    assert!(!page.markdown.contains("hidden comment"));
    assert!(!page.markdown.contains("M0 0"));
    assert!(!page.markdown.contains("javascript:"));
    assert!(page.markdown.contains("# Título principal"));
    assert!(page.markdown.contains("[la documentación](https://example.com/docs)"));
    assert!(page.markdown.contains("- Uno"));
    assert!(!page.markdown.contains("sk-or-v1-htmlsecret1234567890"));
    assert!(page.markdown.contains("[REDACTED"));

    // Size cap truncates cleanly.
    let huge_html = format!("<p>{}</p>", "palabra ".repeat(4000));
    let huge_page = WebTools::html_to_markdown(&huge_html, "https://example.com/big");
    assert!(huge_page.truncated);
    assert!(huge_page.markdown.len() <= 12 * 1024);
}

#[tokio::test]
async fn orchestrator_exposes_phase2_tools_and_handles_unconfigured_gmail_calendar_cleanly() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);

    let tool_names: Vec<String> = state
        .orchestrator
        .tool_defs()
        .into_iter()
        .map(|t| t.name)
        .collect();
    for required in [
        "web_search",
        "web_fetch_markdown",
        "get_weather",
        "gmail_list_recent",
        "gmail_prepare_send",
        "calendar_upcoming",
    ] {
        assert!(
            tool_names.iter().any(|n| n == required),
            "missing tool `{required}` in orchestrator tool_defs: {tool_names:?}"
        );
    }

    let conv_id = "conv-phase2";
    let (tx, mut rx) = mpsc::channel(16);

    // Without keys, Gmail and Calendar tools degrade gracefully without panic or Confirm events.
    for (name, args) in [
        ("gmail_list_recent", json!({ "limit": 5 })),
        (
            "gmail_prepare_send",
            json!({ "to": "a@example.com", "subject": "Hola", "body": "Prueba" }),
        ),
        ("calendar_upcoming", json!({ "days_ahead": 7 })),
    ] {
        let tc = ToolCall {
            id: format!("call-{name}"),
            name: name.to_string(),
            arguments: args,
        };
        let out = state.orchestrator.run_tool_call(conv_id, &tc, &tx).await;
        assert!(
            out.to_lowercase().contains("no está configurado"),
            "expected unconfigured message for `{name}`, got: {out}"
        );
        assert!(
            rx.try_recv().is_err(),
            "unconfigured `{name}` must not emit SSE events"
        );
    }

    // web_fetch_markdown through orchestrator also enforces SSRF block.
    let ssrf_tc = ToolCall {
        id: "call-ssrf".to_string(),
        name: "web_fetch_markdown".to_string(),
        arguments: json!({ "url": "http://169.254.169.254/latest" }),
    };
    let ssrf_out = state
        .orchestrator
        .run_tool_call(conv_id, &ssrf_tc, &tx)
        .await;
    assert!(
        ssrf_out.to_lowercase().contains("blocked")
            || ssrf_out.to_lowercase().contains("bloqueada"),
        "expected SSRF block message, got: {ssrf_out}"
    );

    // Hot-reload Gmail secrets into state.secrets without rebuilding orchestrator.
    {
        let mut secrets = state.secrets.write().expect("write secrets");
        secrets
            .save_key("GMAIL_ADDRESS", "alfred@gmail.com")
            .expect("save GMAIL_ADDRESS");
        secrets
            .save_key("GMAIL_APP_PASSWORD", "hot-reload-pass-9999")
            .expect("save GMAIL_APP_PASSWORD");
    }

    let send_tc = ToolCall {
        id: "call-gmail-send".to_string(),
        name: "gmail_prepare_send".to_string(),
        arguments: json!({
            "to": "dest@example.com",
            "subject": "Nota",
            "body": "Mensaje con secreto hot-reload-pass-9999"
        }),
    };
    let send_out = state
        .orchestrator
        .run_tool_call(conv_id, &send_tc, &tx)
        .await;
    assert!(
        send_out.contains("Aprobación requerida"),
        "expected confirmation prompt for gmail_prepare_send, got: {send_out}"
    );
    assert!(!send_out.contains("hot-reload-pass-9999"));

    let ev = rx.try_recv().expect("expected Confirm event for gmail_send");
    match ev {
        SseEvent::Confirm {
            kind, description, ..
        } => {
            assert_eq!(kind, "gmail_send");
            assert!(
                !description.contains("hot-reload-pass-9999"),
                "secret leaked in Confirm description: {description}"
            );
        }
        other => panic!("expected SseEvent::Confirm, got: {other:?}"),
    }

    // Clear Gmail secrets and ensure execute_pending_action degrades cleanly without sending.
    let pending = state
        .confirm
        .pending_for(conv_id)
        .expect("pending gmail_send");
    {
        let mut secrets = state.secrets.write().expect("write secrets");
        secrets.delete_key("GMAIL_APP_PASSWORD").expect("delete pass");
    }
    let exec_msg = state
        .orchestrator
        .execute_pending_action(&pending)
        .await
        .expect("graceful unconfigured execute_pending_action");
    assert!(
        exec_msg.to_lowercase().contains("no está configurado"),
        "expected graceful unconfigured execution message, got: {exec_msg}"
    );
}

#[test]
fn html_to_markdown_handles_adversarial_unclosed_tags_and_ampersands_linearly() {
    use std::time::{Duration, Instant};

    let unclosed_tags = format!("<p>{}</p>", "<a ".repeat(10_000));
    let unclosed_tags_with_gt = format!("<p>{}>", "<a ".repeat(10_000));
    let many_amps = format!("<p>{};</p>", "&".repeat(10_000));

    let start = Instant::now();
    let p1 = WebTools::html_to_markdown(&unclosed_tags, "https://example.com/");
    let p2 = WebTools::html_to_markdown(&unclosed_tags_with_gt, "https://example.com/");
    let p3 = WebTools::html_to_markdown(&many_amps, "https://example.com/");
    let elapsed = start.elapsed();

    assert!(!p1.markdown.is_empty());
    assert!(!p2.markdown.is_empty());
    assert!(p3.markdown.contains('&'));
    assert!(
        elapsed < Duration::from_secs(2),
        "adversarial HTML took too long (possible O(N^2)): {elapsed:?}"
    );
}

#[test]
fn gmail_prepare_send_redacts_secret_straddling_preview_boundary_and_reports_omitted_bytes() {
    let tmp = TempDir::new().expect("tempdir");
    let store = secret_store_from(
        &tmp,
        "gmail_boundary.env",
        &[
            ("GMAIL_ADDRESS", "sender@gmail.com"),
            ("GMAIL_APP_PASSWORD", "app-pass-boundary-check"),
        ],
    );
    let client = GmailClient::from_secrets(&store).expect("gmail client");

    // Place a secret on a word boundary starting at byte 175 so both the raw secret
    // and its `[REDACTED_KEY]` replacement straddle the 180-byte preview cutoff,
    // followed by extra text so the confirmation description reports omitted bytes.
    let prefix = format!("{} ", "A".repeat(174));
    let straddling_secret = "sk-or-v1-straddlingsecret1234567890abcdef";
    let body = format!("{prefix}{straddling_secret} y texto adicional oculto al final del correo.");
    let action = client
        .prepare_send("dest@example.com", "Asunto largo", &body)
        .expect("prepare send");

    assert!(
        !action.description.contains("sk-or-v1-"),
        "partial secret prefix leaked across truncation boundary: {}",
        action.description
    );
    assert!(
        !action.description.contains("straddlingsecret"),
        "secret leaked in confirmation preview: {}",
        action.description
    );
    assert!(
        action.description.contains("[REDACTED_KEY]"),
        "full redaction token should be preserved intact: {}",
        action.description
    );
    assert!(
        action.description.contains("bytes adicionales omitidos"),
        "expected omitted byte count warning in description: {}",
        action.description
    );
    assert!(
        action.description.contains(&format!("total cuerpo: {} bytes", body.len())),
        "expected total body byte count in description: {}",
        action.description
    );
}

#[test]
fn calendar_parse_ics_ignores_nested_valarm_properties() {
    let now = Utc.with_ymd_and_hms(2026, 12, 29, 12, 0, 0).unwrap();
    let raw_ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "SUMMARY:Cena de equipo\r\n",
        "DESCRIPTION:Confirmar asistencia antes del mediodia\r\n",
        "LOCATION:Restaurante Central\r\n",
        "DTSTART:20261230T200000Z\r\n",
        "DTEND:20261230T220000Z\r\n",
        "BEGIN:VALARM\r\n",
        "ACTION:DISPLAY\r\n",
        "DESCRIPTION:This is an event reminder\r\n",
        "SUMMARY:Alarma falsa\r\n",
        "LOCATION:Lugar falso\r\n",
        "TRIGGER:-PT30M\r\n",
        "END:VALARM\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let events = CalendarClient::parse_ics(raw_ics, now, 7);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].summary, "Cena de equipo");
    assert_eq!(events[0].description, "Confirmar asistencia antes del mediodia");
    assert_eq!(events[0].location, "Restaurante Central");
}

#[test]
fn calendar_parse_ics_handles_multibyte_utf8_at_prefix_boundaries_without_panic() {
    let now = Utc.with_ymd_and_hms(2026, 12, 29, 12, 0, 0).unwrap();
    let raw_ics = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        // Multi-byte UTF-8 lines straddling byte indices 4 and 6 directly.
        "ab🎉x\r\n",
        "abcd🎉x\r\n",
        "••áé\r\n",
        "SUMMARY:•á Reunión 🎉\r\n",
        "DESCRIPTION:a🎉b\r\n",
        "DTSTART:20261230T150000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let events = CalendarClient::parse_ics(raw_ics, now, 7);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].summary, "•á Reunión 🎉");
    assert_eq!(events[0].description, "a🎉b");
}
