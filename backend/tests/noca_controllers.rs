use std::fs;
use std::sync::Arc;
use std::time::Duration;

use alfred_core::ToolCall;
use alfred_server::app::AppState;
use alfred_server::config::ServerConfig;
use alfred_server::services::brain::PendingAction;
use alfred_server::services::brain::SseEvent;
use alfred_server::services::noca::{
    BrowserController, ComputerController, NocaError, PowerAction, TerminalController,
};
use serde_json::json;
use tempfile::TempDir;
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

#[test]
fn terminal_prepare_command_rejects_empty_and_never_executes() {
    let term = TerminalController::new();

    for bad in ["", "   ", "\t\n", "echo hi\0bad"] {
        let err = term
            .prepare_command(bad, None)
            .expect_err("expected empty/NUL command rejection");
        assert!(matches!(err, NocaError::InvalidInput(_)));
    }

    let tmp = TempDir::new().expect("tempdir");
    let marker = tmp.path().join("should_not_exist");
    let cmd = format!("touch '{}'", marker.display());
    let action = term
        .prepare_command(&cmd, Some(tmp.path().to_str().unwrap()))
        .expect("prepare valid command");

    assert_eq!(action.kind, "terminal_exec");
    assert_eq!(action.payload["command"], cmd);
    assert!(!marker.exists(), "prepare_command must never execute");
}

#[tokio::test]
async fn terminal_execute_approved_rejects_wrong_kind_empty_redacts_secrets_and_times_out() {
    let term = TerminalController::new();

    // Rejects mismatched kind.
    let wrong_kind = PendingAction::new(
        "write_vault_note",
        "not a terminal action",
        json!({ "command": "echo nope" }),
    );
    assert!(matches!(
        term.execute_approved(&wrong_kind).await,
        Err(NocaError::InvalidAction(_))
    ));

    // Rejects empty command even if kind matches.
    let empty_cmd = PendingAction::new("terminal_exec", "empty", json!({ "command": "   " }));
    assert!(matches!(
        term.execute_approved(&empty_cmd).await,
        Err(NocaError::InvalidInput(_))
    ));

    // Executes benign command and redacts secrets.
    let secret = "sk-or-v1-1234567890abcdef1234567890abcdef";
    let ok_action = term
        .prepare_command(&format!("echo ok {secret}"), None)
        .expect("prepare echo");
    let out = term
        .execute_approved(&ok_action)
        .await
        .expect("execute approved echo");
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout.contains("ok"));
    assert!(
        !out.stdout.contains(secret),
        "secret must be redacted from stdout: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains("[REDACTED"),
        "expected redaction marker in stdout: {}",
        out.stdout
    );
    assert!(!out.truncated);

    // Enforces output cap of 16 KiB.
    let big_action = term
        .prepare_command("head -c 40000 /dev/zero | tr '\\0' 'a'", None)
        .expect("prepare big output");
    let big_out = term
        .execute_approved(&big_action)
        .await
        .expect("execute big output");
    assert!(big_out.truncated);
    assert!(big_out.stdout.len() + big_out.stderr.len() <= 16 * 1024);

    // Enforces timeout cleanly.
    let fast_term = TerminalController::with_timeout(Duration::from_millis(150));
    let slow_action = fast_term
        .prepare_command("sleep 5", None)
        .expect("prepare sleep");
    assert!(matches!(
        fast_term.execute_approved(&slow_action).await,
        Err(NocaError::Timeout(_))
    ));
}

#[test]
fn computer_prepare_power_action_and_system_status() {
    let computer = ComputerController::new();

    for power in [
        PowerAction::Lock,
        PowerAction::Suspend,
        PowerAction::Reboot,
        PowerAction::Poweroff,
    ] {
        let action = computer.prepare_power_action(power);
        assert_eq!(action.kind, "computer_power");
        assert!(action.payload.get("action").is_some());
    }

    // Wrong kind rejected on execute_approved_power.
    let wrong = PendingAction::new(
        "terminal_exec",
        "wrong",
        json!({ "action": "lock" }),
    );
    assert!(matches!(
        computer.execute_approved_power(&wrong),
        Err(NocaError::InvalidAction(_))
    ));

    // Real system metrics from sysinfo.
    let status = computer.system_status();
    assert!(status.memory_total_mb > 0, "expected real RAM total > 0 MB");
    assert!(!status.hostname.is_empty(), "expected non-empty hostname");

    // Input action always returns PendingAction requiring confirmation.
    let input = computer.prepare_input_action("key", vec!["Return".to_string()]);
    assert_eq!(input.kind, "computer_input");
}

#[test]
fn browser_validate_url_blocks_ssrf_and_dangerous_schemes() {
    let browser = BrowserController::new();

    for blocked in [
        "http://169.254.169.254/latest",
        "http://127.0.0.1:8787",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "http://localhost:3000",
        "http://192.168.1.1/admin",
        "",
    ] {
        let err = browser
            .validate_url(blocked)
            .expect_err(&format!("expected URL to be blocked: {blocked}"));
        assert!(
            matches!(err, NocaError::BlockedUrl(_) | NocaError::InvalidInput(_)),
            "unexpected error for {blocked}: {err:?}"
        );
    }

    let ok = browser
        .validate_url("https://example.com")
        .expect("expected https://example.com to be accepted");
    assert_eq!(ok.as_str(), "https://example.com/");
}

#[tokio::test]
async fn orchestrator_noca_tools_require_confirmation_and_reject_ambiguous_reply() {
    let tmp = TempDir::new().expect("tempdir");
    let state = test_state(&tmp);
    let conv_id = "conv-noca";
    let (tx, mut rx) = mpsc::channel(16);

    // 1. computer_power ALWAYS emits SseEvent::Confirm and never executes.
    let power_tc = ToolCall {
        id: "call-power".to_string(),
        name: "computer_power".to_string(),
        arguments: json!({ "action": "reboot" }),
    };
    let power_out = state
        .orchestrator
        .run_tool_call(conv_id, &power_tc, &tx)
        .await;
    assert!(
        power_out.contains("Aprobación requerida"),
        "expected confirmation prompt for computer_power, got: {power_out}"
    );
    let ev = rx.try_recv().expect("expected Confirm event for power");
    assert!(matches!(ev, SseEvent::Confirm { ref kind, .. } if kind == "computer_power"));
    assert!(state.confirm.cancel(conv_id));

    // 2. terminal_run ALWAYS emits SseEvent::Confirm and never executes immediately.
    let marker = tmp.path().join("approved_marker");
    let cmd = format!("echo executed > '{}' && echo done_ok", marker.display());
    let term_tc = ToolCall {
        id: "call-term-1".to_string(),
        name: "terminal_run".to_string(),
        arguments: json!({ "command": cmd }),
    };
    let term_out = state
        .orchestrator
        .run_tool_call(conv_id, &term_tc, &tx)
        .await;
    assert!(term_out.contains("Aprobación requerida"));
    assert!(!marker.exists(), "terminal_run must not execute before approval");
    let ev = rx.try_recv().expect("expected Confirm event for terminal_run");
    assert!(matches!(ev, SseEvent::Confirm { ref kind, .. } if kind == "terminal_exec"));

    // Ambiguous response discards action without executing.
    let mut amb_rx = state
        .orchestrator
        .stream_chat(conv_id.to_string(), "sí pero espera".to_string());
    let mut amb_text = String::new();
    while let Some(ev) = amb_rx.recv().await {
        if let SseEvent::Delta { text } = ev {
            amb_text.push_str(&text);
        }
    }
    assert!(
        amb_text.to_lowercase().contains("ambigua"),
        "expected ambiguous rejection message, got: {amb_text}"
    );
    assert!(!marker.exists(), "ambiguous reply must not execute command");

    // 3. Propose again, then explicit "sí" executes approved command.
    let term_tc2 = ToolCall {
        id: "call-term-2".to_string(),
        name: "terminal_run".to_string(),
        arguments: json!({ "command": cmd }),
    };
    let _ = state
        .orchestrator
        .run_tool_call(conv_id, &term_tc2, &tx)
        .await;
    let ev2 = rx.try_recv().expect("expected second Confirm event");
    assert!(matches!(ev2, SseEvent::Confirm { ref kind, .. } if kind == "terminal_exec"));

    let mut ok_rx = state
        .orchestrator
        .stream_chat(conv_id.to_string(), "sí".to_string());
    let mut ok_text = String::new();
    while let Some(ev) = ok_rx.recv().await {
        if let SseEvent::Delta { text } = ev {
            ok_text.push_str(&text);
        }
    }
    assert!(marker.exists(), "explicit 'sí' must execute approved command");
    assert!(
        ok_text.contains("done_ok"),
        "expected command stdout in assistant reply, got: {ok_text}"
    );
}

#[tokio::test]
async fn computer_degrades_cleanly_for_missing_tools_and_blocks_shell_meta_in_open_app() {
    let computer = ComputerController::new();

    // open_app rejects shell metacharacters and non-allowlisted names.
    for bad in ["", "firefox; rm -rf /", "term$(id)", "not-an-allowlisted-app"] {
        assert!(matches!(
            computer.open_app(bad),
            Err(NocaError::InvalidInput(_))
        ));
    }

    // Clipboard read/write must never panic; without clipboard utilities it returns ToolUnavailable.
    if let Err(err) = computer.clipboard_read() {
        assert!(matches!(
            err,
            NocaError::ToolUnavailable(_) | NocaError::Execution(_)
        ));
    }
    if let Err(err) = computer.clipboard_write("alfred-test") {
        assert!(matches!(
            err,
            NocaError::ToolUnavailable(_) | NocaError::Execution(_)
        ));
    }

    // execute_approved_input rejects wrong kind and invalid subcommand, and returns ToolUnavailable without xdotool.
    let wrong_input = PendingAction::new("terminal_exec", "wrong", json!({ "input_kind": "key" }));
    assert!(matches!(
        computer.execute_approved_input(&wrong_input),
        Err(NocaError::InvalidAction(_))
    ));
    let bad_subcmd = computer.prepare_input_action("exec", vec!["id".to_string()]);
    assert!(matches!(
        computer.execute_approved_input(&bad_subcmd),
        Err(NocaError::InvalidInput(_))
    ));
    let valid_input = computer.prepare_input_action("key", vec!["Escape".to_string()]);
    if let Err(err) = computer.execute_approved_input(&valid_input) {
        assert!(matches!(
            err,
            NocaError::ToolUnavailable(_) | NocaError::Execution(_)
        ));
    }

    // AT-SPI and X11 helpers must never panic even if unavailable.
    let _summary = computer.inspect_atspi_focus().await;
    if let Ok((x, y)) = computer.pointer_position() {
        assert!(x >= 0 && y >= 0, "unexpected pointer coords: ({x}, {y})");
    }
    let _ = computer.is_escape_pressed();
}

#[test]
fn xdotool_validation_blocks_exec_chaining_and_non_string_args() {
    let computer = ComputerController::new();

    // Non-string JSON element inside args must be rejected (never silently dropped).
    let non_string_args = PendingAction::new(
        "computer_input",
        "non-string",
        json!({ "input_kind": "click", "args": [1] }),
    );
    assert!(matches!(
        computer.execute_approved_input(&non_string_args),
        Err(NocaError::InvalidInput(_))
    ));

    // Chained `exec` smuggling via `key` must be rejected.
    for bad_keys in [
        vec!["Return".to_string(), "exec".to_string(), "id".to_string()],
        vec!["Return exec id".to_string()],
        vec!["--window".to_string(), "1".to_string()],
        vec!["exec".to_string()],
        vec![],
    ] {
        let action = computer.prepare_input_action("key", bad_keys.clone());
        assert!(
            matches!(
                computer.execute_approved_input(&action),
                Err(NocaError::InvalidInput(_))
            ),
            "expected key args to be rejected: {bad_keys:?}"
        );
    }

    // `type` with multiple args (exec smuggling) or empty text must be rejected.
    for bad_type in [
        vec!["hello".to_string(), "exec".to_string(), "id".to_string()],
        vec!["".to_string()],
        vec![],
    ] {
        let action = computer.prepare_input_action("type", bad_type.clone());
        assert!(
            matches!(
                computer.execute_approved_input(&action),
                Err(NocaError::InvalidInput(_))
            ),
            "expected type args to be rejected: {bad_type:?}"
        );
    }

    // `mousemove`, `click`, and `windowactivate` strict arg validation.
    for (kind, bad_args) in [
        ("mousemove", vec!["10".to_string()]),
        ("mousemove", vec!["--sync".to_string(), "10".to_string()]),
        ("click", vec!["9".to_string()]),
        ("click", vec!["1".to_string(), "exec".to_string()]),
        ("windowactivate", vec!["-1".to_string()]),
        ("windowactivate", vec!["12abc".to_string()]),
    ] {
        let action = computer.prepare_input_action(kind, bad_args.clone());
        assert!(
            matches!(
                computer.execute_approved_input(&action),
                Err(NocaError::InvalidInput(_))
            ),
            "expected {kind} args to be rejected: {bad_args:?}"
        );
    }

    // Secret redaction in prepare_input_action preview.
    let api_key = "sk-or-v1-inputpreviewsecret1234567890";
    let secret_input = computer.prepare_input_action("type", vec![format!("token {api_key}")]);
    assert!(
        !secret_input.description.contains(api_key),
        "secret must not leak in input action preview: {}",
        secret_input.description
    );
}

#[test]
fn terminal_prepare_command_with_secrets_redacts_custom_secret_from_preview() {
    let term = TerminalController::new();
    let custom_secret = "alfred-super-custom-token-987654";
    let action = term
        .prepare_command_with_secrets(
            &format!("curl -H 'X-Key: {custom_secret}' https://example.com"),
            None,
            &[custom_secret.to_string()],
        )
        .expect("prepare command with secrets");
    assert!(
        !action.description.contains(custom_secret),
        "custom secret leaked into PendingAction description: {}",
        action.description
    );
    assert!(
        action.description.contains("[REDACTED"),
        "expected redaction marker in description: {}",
        action.description
    );
}
