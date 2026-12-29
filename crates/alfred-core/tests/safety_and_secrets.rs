use std::os::unix::fs::PermissionsExt;

use alfred_core::{SafetyGuard, SecretStore};
use tempfile::TempDir;

#[test]
fn redacts_secrets_and_blocks_ssrf_metadata_ip() {
    let input = "Usa sk-or-v1-abc12345678901234567890 y gsk_99999999999999999999";
    let clean = SafetyGuard::redact(input);
    assert!(!clean.contains("abc12345678901234567890"));
    assert!(!clean.contains("99999999999999999999"));
    assert!(SafetyGuard::validate_public_url("http://169.254.169.254/latest").is_err());
    assert!(SafetyGuard::validate_public_url("https://api.open-meteo.com/v1/forecast").is_ok());
}

#[test]
fn redacts_all_secret_patterns_and_preserves_benign_text() {
    let cases = [
        ("rk-live-secret123456789012345", "secret123456789012345"),
        ("pk-test-publickey123456789012", "publickey123456789012"),
        ("nvapi-abcdefghijklmnopqrstuvwxyz1234", "abcdefghijklmnopqrstuvwxyz1234"),
        ("AIzaSyDummyGoogleApiKey1234567890123", "AIzaSyDummyGoogleApiKey1234567890123"),
        ("ghp_1234567890abcdefghijklmnopqrstuvwxyz", "1234567890abcdefghijklmnopqrstuvwxyz"),
        ("github_pat_11AAAAAA0123456789_abcdef", "11AAAAAA0123456789_abcdef"),
        ("AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
        ("xoxb-1234567890-123456789012-abcdef", "1234567890-123456789012-abcdef"),
        (
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        ),
        (
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA",
        ),
        ("password: supersecretvalue", "supersecretvalue"),
        ("pin: 849201", "849201"),
        ("secret: my_top_secret", "my_top_secret"),
        ("api_key=token_value_12345", "token_value_12345"),
        ("Your OTP is 482913", "482913"),
        ("verification code: 5521", "5521"),
        ("Authorization: Bearer topsecretbearer123", "topsecretbearer123"),
        ("Cookie: session=abc123xyz; theme=dark", "abc123xyz"),
        ("https://example.com/cb?token=secrettok&ok=1", "secrettok"),
        ("https://example.com/cb?api_key=mykey123&ok=1", "mykey123"),
    ];

    for (raw, leak) in cases {
        let redacted = SafetyGuard::redact(raw);
        assert!(
            !redacted.contains(leak),
            "expected `{leak}` to be redacted in `{raw}`, got `{redacted}`"
        );
    }

    // Luhn-valid card number (4111 1111 1111 1111) should be redacted
    let card_clean = SafetyGuard::redact("Card 4111-1111-1111-1111 charged");
    assert!(!card_clean.contains("4111"));

    // Non-Luhn 16-digit number should be preserved
    let order = "Order 1234567812345678";
    assert_eq!(SafetyGuard::redact(order), order);

    // Normal text preserved
    let meeting = "Meeting at 10:30";
    assert_eq!(SafetyGuard::redact(meeting), meeting);
}

#[test]
fn redacts_extra_known_secrets_and_detects_secret_names() {
    let extras = vec!["my-custom-token-9988".to_string()];
    let clean = SafetyGuard::redact_with_secrets("token is my-custom-token-9988 here", &extras);
    assert!(!clean.contains("my-custom-token-9988"));

    assert!(SafetyGuard::looks_secret("OPENROUTER_API_KEY"));
    assert!(SafetyGuard::looks_secret("db_password"));
    assert!(!SafetyGuard::looks_secret("display_name"));
}

#[test]
fn looks_secret_avoids_false_positives_on_normal_words() {
    for benign in [
        "Opiniones.md",
        "Carpintero.md",
        "Pinos.md",
        "Author.md",
        "display_name",
        "notas_generales.md",
    ] {
        assert!(
            !SafetyGuard::looks_secret(benign),
            "expected `{benign}` NOT to be flagged as secret"
        );
    }

    for secret_name in [
        "api_key.txt",
        "api-key.json",
        "apiKey.md",
        "pin.txt",
        "pin_codes.md",
        "auth_token.md",
        "auth-token.json",
        "privateKey.pem",
        "OPENROUTER_API_KEY",
    ] {
        assert!(
            SafetyGuard::looks_secret(secret_name),
            "expected `{secret_name}` to be flagged as secret"
        );
    }
}

#[test]
fn is_public_ip_classifies_ipv4_ipv6_and_mapped_addresses() {
    use std::net::IpAddr;

    for blocked in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
    ] {
        let ip: IpAddr = blocked.parse().unwrap();
        assert!(
            !SafetyGuard::is_public_ip(ip),
            "expected `{blocked}` to be non-public"
        );
    }

    for public in ["8.8.8.8", "1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700:4700::1111"] {
        let ip: IpAddr = public.parse().unwrap();
        assert!(
            SafetyGuard::is_public_ip(ip),
            "expected `{public}` to be public"
        );
    }
}

#[test]
fn blocks_ssrf_private_and_special_urls() {
    let blocked = [
        "ftp://example.com/file",
        "file:///etc/passwd",
        "http://localhost:8080/api",
        "http://service.local/health",
        "http://metadata.internal/compute",
        "http://127.0.0.1:3000",
        "http://127.1.2.3/",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.5/admin",
        "http://172.16.0.1/internal",
        "http://172.31.255.254/",
        "http://192.168.1.1/",
        "http://0.0.0.0/",
        "http://100.64.0.1/",
        "http://224.0.0.1/",
        "http://[::1]:8080/",
        "http://[::]/",
        "http://[fc00::1]/",
        "http://[fd12:3456::1]/",
        "http://[fe80::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:169.254.169.254]/",
    ];
    for url in blocked {
        assert!(
            SafetyGuard::validate_public_url(url).is_err(),
            "expected `{url}` to be blocked"
        );
    }

    let allowed = [
        "https://api.open-meteo.com/v1/forecast",
        "https://8.8.8.8/resolve",
        "http://172.32.0.1/public",
        "http://100.128.0.1/public",
    ];
    for url in allowed {
        assert!(
            SafetyGuard::validate_public_url(url).is_ok(),
            "expected `{url}` to be allowed"
        );
    }
}

#[test]
fn secret_store_crud_permissions_and_masking() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("nested").join("keys.env");

    let mut store = SecretStore::load(&path).unwrap();
    assert_eq!(store.get("GROQ_API_KEY"), None);

    store.save_key("GROQ_API_KEY", "gsk_1234567890abcdef").unwrap();
    store.save_key("OPENROUTER_API_KEY", "sk-or-v1-abcdef123456").unwrap();

    // Verify permissions: dir 0o700, file 0o600
    let dir_mode = std::fs::metadata(path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);

    // Reload from disk
    let reloaded = SecretStore::load(&path).unwrap();
    assert_eq!(reloaded.get("GROQ_API_KEY"), Some("gsk_1234567890abcdef"));
    assert_eq!(
        reloaded.get("OPENROUTER_API_KEY"),
        Some("sk-or-v1-abcdef123456")
    );

    let summary = reloaded.masked_summary(&["GROQ_API_KEY", "OPENAI_API_KEY"]);
    assert_eq!(summary.len(), 2);
    assert!(summary[0].configured);
    assert_ne!(summary[0].masked, "gsk_1234567890abcdef");
    assert!(!summary[1].configured);

    let values = reloaded.all_secret_values();
    assert!(values.contains(&"gsk_1234567890abcdef".to_string()));
    assert!(values.contains(&"sk-or-v1-abcdef123456".to_string()));

    store.delete_key("GROQ_API_KEY").unwrap();
    assert_eq!(store.get("GROQ_API_KEY"), None);

    let empty = SecretStore::empty();
    assert!(empty.all_secret_values().is_empty());

    let default_path = SecretStore::default_linux_path();
    assert!(default_path.ends_with(".config/alfred/keys.env"));
}

#[test]
fn secret_store_merges_non_empty_env_file_without_changing_backing_path() {
    let dir = TempDir::new().unwrap();
    let keys_path = dir.path().join("keys.env");
    let env_path = dir.path().join(".env");

    let mut store = SecretStore::load(&keys_path).unwrap();
    store.save_key("GROQ_API_KEY", "gsk_from_keys_env").unwrap();

    std::fs::write(
        &env_path,
        "# Comentario\nOPENROUTER_API_KEY=sk-or-v1-fromdotenv123456789\nOPENROUTER_MODEL=deepseek/deepseek-v4.1-flash-1214\nGROQ_API_KEY=\n",
    )
    .unwrap();

    store.merge_env_file(&env_path).unwrap();
    assert_eq!(
        store.get("OPENROUTER_API_KEY"),
        Some("sk-or-v1-fromdotenv123456789")
    );
    assert_eq!(
        store.get("OPENROUTER_MODEL"),
        Some("deepseek/deepseek-v4.1-flash-1214")
    );
    assert_eq!(store.get("GROQ_API_KEY"), Some("gsk_from_keys_env"));
}
