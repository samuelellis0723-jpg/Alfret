use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alfred_core::{EdgeCommand, EdgeMessage};
use alfred_edge::hardware::{
    parse_battery_uevent, parse_meminfo, parse_uiautomator_xml, CmdOutput, CommandRunner,
    HardwareController, SystemRunner,
};
use alfred_edge::ws_client::{
    append_rotated_log, compute_reconnect_delay, next_backoff, run_daemon, EdgeConfig,
    STABLE_SESSION_THRESHOLD,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct MockRunner {
    files: Mutex<HashMap<String, String>>,
    commands: Mutex<Vec<(String, Vec<String>)>>,
    responses: Mutex<HashMap<String, VecDeque<io::Result<CmdOutput>>>>,
    delay: Option<Duration>,
}

impl MockRunner {
    fn with_file(self, path: &str, content: &str) -> Self {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), content.to_string());
        self
    }

    fn with_cmd(self, program: &str, out: io::Result<CmdOutput>) -> Self {
        self.responses
            .lock()
            .unwrap()
            .entry(program.to_string())
            .or_default()
            .push_back(out);
        self
    }

    fn with_cmd_seq(self, program: &str, outs: Vec<io::Result<CmdOutput>>) -> Self {
        self.responses
            .lock()
            .unwrap()
            .insert(program.to_string(), outs.into_iter().collect());
        self
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    fn recorded(&self) -> Vec<(String, Vec<String>)> {
        self.commands.lock().unwrap().clone()
    }
}

impl CommandRunner for MockRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CmdOutput> {
        self.commands.lock().unwrap().push((
            program.to_string(),
            args.iter().map(|s| s.to_string()).collect(),
        ));
        if let Some(d) = self.delay {
            std::thread::sleep(d);
        }
        if let Some(res) = self
            .responses
            .lock()
            .unwrap()
            .get_mut(program)
            .and_then(VecDeque::pop_front)
        {
            return res;
        }
        Ok(CmdOutput {
            success: true,
            stdout: Vec::new(),
            stderr: String::new(),
        })
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path))
    }

    fn write_file(&self, path: &str, content: &str) -> io::Result<()> {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), content.to_string());
        Ok(())
    }
}

#[test]
fn parses_moto_g31_battery_uevent() {
    let raw = "\
POWER_SUPPLY_STATUS=Charging
POWER_SUPPLY_HEALTH=Good
POWER_SUPPLY_CAPACITY=100
POWER_SUPPLY_CURRENT_NOW=278400
POWER_SUPPLY_VOLTAGE_NOW=4412000
POWER_SUPPLY_TEMP=302
";
    let bat = parse_battery_uevent(raw);
    assert_eq!(bat.status.as_deref(), Some("Charging"));
    assert_eq!(bat.health.as_deref(), Some("Good"));
    assert_eq!(bat.charging, Some(true));
    assert_eq!(bat.percent, Some(100));
    assert_eq!(bat.voltage_mv, Some(4412));
    assert!((bat.temp_c.unwrap() - 30.2).abs() < 0.01);
    assert!((bat.current_ma.unwrap() - 278.4).abs() < 0.1);
}

#[test]
fn parses_moto_g31_meminfo() {
    let raw = "\
MemTotal:        3806664 kB
MemFree:          333600 kB
MemAvailable:    1778884 kB
Buffers:            1104 kB
";
    let mem = parse_meminfo(raw);
    assert_eq!(mem.mem_total_kb, Some(3_806_664));
    assert_eq!(mem.mem_free_kb, Some(333_600));
    assert_eq!(mem.mem_available_kb, Some(1_778_884));
}

#[test]
fn parses_uiautomator_xml_strips_password_nodes_and_redacts_secrets() {
    let xml = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="Hola &amp; bienvenido" content-desc="" resource-id="com.example:id/title" class="android.widget.TextView" package="com.example" clickable="false" password="false" bounds="[0,0][720,100]" />
  <node index="1" text="MiClaveSuperSecreta123" content-desc="campo secreto" resource-id="com.example:id/pin" class="android.widget.EditText" package="com.example" clickable="true" password="true" bounds="[0,100][720,200]" />
  <node index="2" text="token sk-1234567890abcdefghij y OTP 482910" content-desc="Authorization: Bearer xyz999" resource-id="com.example:id/msg" class="android.widget.TextView" package="com.example" clickable="false" password="false" bounds="[0,200][720,300]" />
</hierarchy>UI hierchary dumped to: /dev/tty"#;

    let tree = parse_uiautomator_xml(xml).unwrap();
    assert!(tree.password_field_present);
    assert_eq!(tree.filtered_password_nodes, 1);

    let serialized = serde_json::to_string(&tree).unwrap();
    assert!(!serialized.contains("MiClaveSuperSecreta123"));
    assert!(!serialized.contains("campo secreto"));
    assert!(!serialized.contains("sk-1234567890abcdefghij"));
    assert!(!serialized.contains("482910"));
    assert!(!serialized.contains("Bearer xyz999"));
    assert!(serialized.contains("Hola & bienvenido"));
    assert!(serialized.contains("[REDACTED_KEY]"));
    assert!(serialized.contains("[REDACTED_OTP]"));
}

#[test]
fn telemetry_handles_missing_battery_file_gracefully() {
    let runner = Arc::new(MockRunner::default().with_file(
        "/proc/meminfo",
        "MemTotal:        8000000 kB\nMemFree:         2000000 kB\nMemAvailable:    4000000 kB\n",
    ));
    let hw = HardwareController::with_runner(runner);
    let tel = hw.telemetry();
    assert_eq!(tel.battery_percent, None);
    assert_eq!(tel.mem_total_kb, Some(8_000_000));
    assert_eq!(tel.source, "linux-fallback");
}

#[test]
fn screencap_fails_closed_when_password_field_is_present() {
    let runner = Arc::new(MockRunner::default().with_cmd(
        "/system/bin/uiautomator",
        Ok(CmdOutput {
            success: true,
            stdout: br#"<hierarchy><node text="hunter2" password="true" clickable="true" /></hierarchy>"#.to_vec(),
            stderr: String::new(),
        }),
    ));
    let hw = HardwareController::with_runner(runner.clone());
    let reply = hw.exec(&EdgeCommand {
        action: "screencap".to_string(),
        args: json!({}),
    });
    assert!(!reply.ok);
    assert!(reply.message.to_lowercase().contains("fail-closed"));
    let called = runner.recorded();
    assert!(
        !called.iter().any(|(bin, _)| bin.contains("screencap")),
        "screencap binary must NOT be called when password field is present"
    );
}

#[test]
fn screencap_fails_closed_when_ui_tree_fails() {
    let runner = Arc::new(MockRunner::default().with_cmd(
        "/system/bin/uiautomator",
        Ok(CmdOutput {
            success: false,
            stdout: Vec::new(),
            stderr: "ERROR: could not get idle state".to_string(),
        }),
    ));
    let hw = HardwareController::with_runner(runner.clone());
    let reply = hw.exec(&EdgeCommand {
        action: "screencap".to_string(),
        args: json!({}),
    });
    assert!(!reply.ok);
    assert!(reply.message.to_lowercase().contains("fail-closed"));
    assert!(!runner
        .recorded()
        .iter()
        .any(|(bin, _)| bin.contains("screencap")));
}

#[test]
fn screencap_succeeds_when_no_password_field_present() {
    let mut fake_png = b"\x89PNG\r\n\x1a\n".to_vec();
    fake_png.extend_from_slice(b"FAKEPNGDATA");
    let ok_tree = br#"<hierarchy><node text="Pantalla de inicio" password="false" clickable="false" /></hierarchy>"#;
    let runner = Arc::new(
        MockRunner::default()
            .with_cmd_seq(
                "/system/bin/uiautomator",
                vec![
                    Ok(CmdOutput {
                        success: true,
                        stdout: ok_tree.to_vec(),
                        stderr: String::new(),
                    }),
                    Ok(CmdOutput {
                        success: true,
                        stdout: ok_tree.to_vec(),
                        stderr: String::new(),
                    }),
                ],
            )
            .with_cmd(
                "/system/bin/screencap",
                Ok(CmdOutput {
                    success: true,
                    stdout: fake_png,
                    stderr: String::new(),
                }),
            ),
    );
    let hw = HardwareController::with_runner(runner.clone());
    let reply = hw.exec(&EdgeCommand {
        action: "screencap".to_string(),
        args: json!({}),
    });
    assert!(reply.ok);
    assert!(reply
        .data
        .as_ref()
        .and_then(|d| d.get("png_base64"))
        .and_then(|v| v.as_str())
        .is_some());
    let uia_calls = runner
        .recorded()
        .into_iter()
        .filter(|(bin, _)| bin == "/system/bin/uiautomator")
        .count();
    assert_eq!(uia_calls, 2, "screencap must check ui_tree before and after capture");
}

#[test]
fn sensitive_actions_require_strict_boolean_confirmed_true() {
    let runner = Arc::new(MockRunner::default());
    let hw = HardwareController::with_runner(runner.clone());

    for (action, bad_args) in [
        ("tap", json!({ "x": 100, "y": 200 })),
        ("tap", json!({ "x": 100, "y": 200, "confirmed": false })),
        ("tap", json!({ "x": 100, "y": 200, "confirmed": "true" })),
        ("swipe", json!({ "x1": 0, "y1": 0, "x2": 100, "y2": 100 })),
        ("text_input", json!({ "text": "hola" })),
    ] {
        let reply = hw.exec(&EdgeCommand {
            action: action.to_string(),
            args: bad_args,
        });
        assert!(!reply.ok, "{action} must be rejected without confirmed=true");
    }
    assert!(runner.recorded().is_empty());

    // Confirmed valid tap succeeds.
    let ok_tap = hw.exec(&EdgeCommand {
        action: "tap".to_string(),
        args: json!({ "x": 120, "y": 340, "confirmed": true }),
    });
    assert!(ok_tap.ok);

    // Control characters / NUL rejected even when confirmed=true.
    let bad_text = hw.exec(&EdgeCommand {
        action: "text_input".to_string(),
        args: json!({ "text": "hola\nid", "confirmed": true }),
    });
    assert!(!bad_text.ok);
}

#[test]
fn validates_launch_app_package_vibrate_alarm_and_media() {
    let runner = Arc::new(MockRunner::default());
    let hw = HardwareController::with_runner(runner.clone());

    assert!(
        !hw.exec(&EdgeCommand {
            action: "launch_app".to_string(),
            args: json!({ "package": "com.foo;id" }),
        })
        .ok
    );
    assert!(
        !hw.exec(&EdgeCommand {
            action: "launch_app".to_string(),
            args: json!({ "package": "invalid" }),
        })
        .ok
    );
    assert!(
        hw.exec(&EdgeCommand {
            action: "launch_app".to_string(),
            args: json!({ "package": "com.android.settings" }),
        })
        .ok
    );

    assert!(
        !hw.exec(&EdgeCommand {
            action: "vibrate".to_string(),
            args: json!({ "ms": 5 }),
        })
        .ok
    );
    assert!(
        !hw.exec(&EdgeCommand {
            action: "vibrate".to_string(),
            args: json!({ "ms": 5000 }),
        })
        .ok
    );
    assert!(
        hw.exec(&EdgeCommand {
            action: "vibrate".to_string(),
            args: json!({ "ms": 200 }),
        })
        .ok
    );

    assert!(
        !hw.exec(&EdgeCommand {
            action: "alarm".to_string(),
            args: json!({ "hour": 24, "minute": 0 }),
        })
        .ok
    );
    assert!(
        !hw.exec(&EdgeCommand {
            action: "alarm".to_string(),
            args: json!({ "hour": 7, "minute": 60 }),
        })
        .ok
    );
    assert!(
        hw.exec(&EdgeCommand {
            action: "alarm".to_string(),
            args: json!({ "hour": 7, "minute": 30, "label": "Despertar\n!" }),
        })
        .ok
    );

    assert!(
        !hw.exec(&EdgeCommand {
            action: "media".to_string(),
            args: json!({ "command": "format_disk" }),
        })
        .ok
    );
    assert!(
        hw.exec(&EdgeCommand {
            action: "media".to_string(),
            args: json!({ "command": "play_pause" }),
        })
        .ok
    );
}

#[test]
fn config_loads_env_and_backoff_doubles_capped_at_30s() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("keys.env");
    std::fs::write(
        &env_path,
        "ALFRED_SERVER_WS_URL=wss://example.ts.net/v1/alfred/edge/ws\nALFRED_ACCESS_TOKEN=tok123\nALFRED_DEVICE=moto-g31\n",
    )
    .unwrap();

    let cfg = EdgeConfig::load(&env_path).unwrap();
    assert_eq!(cfg.ws_url, "wss://example.ts.net/v1/alfred/edge/ws");
    assert_eq!(cfg.access_token, "tok123");
    assert_eq!(cfg.device, "moto-g31");

    let max = Duration::from_secs(30);
    assert_eq!(next_backoff(Duration::from_secs(1), max), Duration::from_secs(2));
    assert_eq!(next_backoff(Duration::from_secs(16), max), Duration::from_secs(30));
    assert_eq!(next_backoff(Duration::from_secs(30), max), Duration::from_secs(30));
}

#[test]
fn parse_uiautomator_xml_rejects_truncated_hierarchy_and_unclosed_node() {
    for bad in [
        r#"<hierarchy rotation="0"><node text="ok" password="false" />"#,
        r#"<hierarchy rotation="0""#,
        r#"<hierarchy><node text="ok" password="false" </hierarchy>"#,
        r#"<hierarchy><node text="ok" password="false" /></node"#,
        r#"<node text="ok" password="false""#,
    ] {
        assert!(
            parse_uiautomator_xml(bad).is_err(),
            "expected truncated XML to fail: {bad}"
        );
    }
}

#[test]
fn parse_uiautomator_xml_drops_descendants_of_password_container() {
    let xml = r#"<hierarchy rotation="0">
      <node text="pw_container" password="true">
        <node text="nested_secret" password="false" />
        <node text="deep" password="false">
          <node text="deeper_secret" password="false" />
        </node>
      </node>
      <node text="visible" password="false" />
    </hierarchy>"#;

    let tree = parse_uiautomator_xml(xml).unwrap();
    assert!(tree.password_field_present);
    assert_eq!(tree.filtered_password_nodes, 4);
    let serialized = serde_json::to_string(&tree).unwrap();
    assert!(!serialized.contains("pw_container"));
    assert!(!serialized.contains("nested_secret"));
    assert!(!serialized.contains("deeper_secret"));
    assert!(serialized.contains("visible"));
}

#[test]
fn screencap_fails_closed_on_empty_hierarchy_and_truncated_xml() {
    for payload in [
        br#"<hierarchy rotation="0" />"#.as_slice(),
        br#"<hierarchy rotation="0"></hierarchy>"#.as_slice(),
        br#"<hierarchy rotation="0"><node text="ok" password="false" />"#.as_slice(),
        br#"<hierarchy><node text="ok" password="false" </hierarchy>"#.as_slice(),
    ] {
        let runner = Arc::new(MockRunner::default().with_cmd(
            "/system/bin/uiautomator",
            Ok(CmdOutput {
                success: true,
                stdout: payload.to_vec(),
                stderr: String::new(),
            }),
        ));
        let hw = HardwareController::with_runner(runner.clone());
        let reply = hw.exec(&EdgeCommand {
            action: "screencap".to_string(),
            args: json!({}),
        });
        assert!(!reply.ok, "expected fail-closed for {:?}", String::from_utf8_lossy(payload));
        assert!(reply.message.to_lowercase().contains("fail-closed"));
        assert!(!runner
            .recorded()
            .iter()
            .any(|(bin, _)| bin.contains("screencap")));
    }
}

#[test]
fn screencap_post_check_discards_png_on_password_or_ui_tree_failure() {
    let mut fake_png = b"\x89PNG\r\n\x1a\n".to_vec();
    fake_png.extend_from_slice(b"SENSITIVEPNG");
    let ok_tree = br#"<hierarchy><node text="Inicio" password="false" /></hierarchy>"#;
    let pw_tree = br#"<hierarchy><node text="secret" password="true" /></hierarchy>"#;

    let runner_pw = Arc::new(
        MockRunner::default()
            .with_cmd_seq(
                "/system/bin/uiautomator",
                vec![
                    Ok(CmdOutput {
                        success: true,
                        stdout: ok_tree.to_vec(),
                        stderr: String::new(),
                    }),
                    Ok(CmdOutput {
                        success: true,
                        stdout: pw_tree.to_vec(),
                        stderr: String::new(),
                    }),
                ],
            )
            .with_cmd(
                "/system/bin/screencap",
                Ok(CmdOutput {
                    success: true,
                    stdout: fake_png.clone(),
                    stderr: String::new(),
                }),
            ),
    );
    let reply_pw = HardwareController::with_runner(runner_pw).exec(&EdgeCommand {
        action: "screencap".to_string(),
        args: json!({}),
    });
    assert!(!reply_pw.ok);
    assert!(reply_pw
        .data
        .as_ref()
        .and_then(|d| d.get("png_base64"))
        .is_none());
    assert_eq!(
        reply_pw.data.as_ref().and_then(|d| d.get("phase")).and_then(|v| v.as_str()),
        Some("post")
    );

    let runner_err = Arc::new(
        MockRunner::default()
            .with_cmd_seq(
                "/system/bin/uiautomator",
                vec![
                    Ok(CmdOutput {
                        success: true,
                        stdout: ok_tree.to_vec(),
                        stderr: String::new(),
                    }),
                    Ok(CmdOutput {
                        success: false,
                        stdout: Vec::new(),
                        stderr: "timeout".to_string(),
                    }),
                ],
            )
            .with_cmd(
                "/system/bin/screencap",
                Ok(CmdOutput {
                    success: true,
                    stdout: fake_png,
                    stderr: String::new(),
                }),
            ),
    );
    let reply_err = HardwareController::with_runner(runner_err).exec(&EdgeCommand {
        action: "screencap".to_string(),
        args: json!({}),
    });
    assert!(!reply_err.ok);
    assert!(reply_err.data.is_none());
}

#[test]
fn system_runner_enforces_subprocess_timeout() {
    let runner = SystemRunner;
    let started = Instant::now();
    let err = runner
        .run_with_timeout("sh", &["-c", "sleep 5"], Duration::from_millis(120))
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(2));

    let ok = runner
        .run_with_timeout("sh", &["-c", "printf ok"], Duration::from_secs(2))
        .unwrap();
    assert!(ok.success);
    assert_eq!(ok.stdout, b"ok");
}

#[test]
fn reconnect_delay_only_resets_after_stable_session_without_double_bump() {
    let min = Duration::from_secs(1);
    let max = Duration::from_secs(30);
    let stable = STABLE_SESSION_THRESHOLD;

    assert_eq!(
        compute_reconnect_delay(Duration::from_secs(1), None, min, max, stable),
        (Duration::from_secs(1), Duration::from_secs(2))
    );
    assert_eq!(
        compute_reconnect_delay(Duration::from_secs(4), Some(Duration::from_secs(5)), min, max, stable),
        (Duration::from_secs(4), Duration::from_secs(8))
    );
    assert_eq!(
        compute_reconnect_delay(Duration::from_secs(16), None, min, max, stable),
        (Duration::from_secs(16), Duration::from_secs(30))
    );
    // Reset happens on >= 30s without doubling in the same iteration.
    let (delay_after_stable, stored_after_stable) =
        compute_reconnect_delay(Duration::from_secs(16), Some(Duration::from_secs(30)), min, max, stable);
    assert_eq!(delay_after_stable, Duration::from_secs(1));
    assert_eq!(stored_after_stable, Duration::from_secs(1));
    // Next immediate failure sleeps 1s and bumps to 2s.
    assert_eq!(
        compute_reconnect_delay(stored_after_stable, None, min, max, stable),
        (Duration::from_secs(1), Duration::from_secs(2))
    );
}

#[test]
fn append_rotated_log_rotates_above_limit_with_0600_perms() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("alfred-edge.log");
    let backup_path = dir.path().join("alfred-edge.log.1");

    append_rotated_log(&log_path, "first-line", 10).unwrap();
    // Size is 11 bytes (> 10), so the next append rotates it to .1.
    append_rotated_log(&log_path, "second", 10).unwrap();
    assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "first-line\n");
    assert_eq!(std::fs::read_to_string(&log_path).unwrap(), "second\n");

    // Size is 7 bytes (<= 10), so next append stays in place without rotating.
    append_rotated_log(&log_path, "third", 10).unwrap();
    assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "first-line\n");
    assert_eq!(
        std::fs::read_to_string(&log_path).unwrap(),
        "second\nthird\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn ws_daemon_slow_rpc_does_not_stall_ping_pong() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let cfg = EdgeConfig {
        ws_url: format!("ws://{addr}/v1/alfred/edge/ws"),
        access_token: "test-token".to_string(),
        device: "moto-g31".to_string(),
        connect_timeout: Duration::from_secs(2),
        heartbeat_interval: Duration::from_secs(5),
        telemetry_interval: Duration::from_secs(30),
        min_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(100),
    };
    let hw = Arc::new(HardwareController::with_runner(Arc::new(
        MockRunner::default().with_delay(Duration::from_millis(500)),
    )));
    let daemon = tokio::spawn(run_daemon(cfg, hw));

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = accept_async(stream).await.unwrap();

    // Consume initial telemetry frame.
    let first = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));

    // Trigger a slow RPC and immediately send Ping.
    let rpc = EdgeMessage {
        id: "rpc-slow-1".to_string(),
        kind: "rpc_request".to_string(),
        payload: json!({
            "action": "launch_app",
            "args": { "package": "com.android.settings" }
        }),
        timestamp_ms: 0,
    };
    ws.send(Message::Text(serde_json::to_string(&rpc).unwrap().into()))
        .await
        .unwrap();
    let ping_sent = Instant::now();
    ws.send(Message::Ping(b"alive".to_vec().into()))
        .await
        .unwrap();

    let pong = tokio::time::timeout(Duration::from_millis(250), ws.next())
        .await
        .expect("pong must not wait for 500ms blocking RPC")
        .unwrap()
        .unwrap();
    assert_eq!(pong, Message::Pong(b"alive".to_vec().into()));
    assert!(ping_sent.elapsed() < Duration::from_millis(350));

    let reply_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(text) = reply_frame else {
        panic!("expected rpc_reply text frame");
    };
    let reply_msg: EdgeMessage = serde_json::from_str(&text).unwrap();
    assert_eq!(reply_msg.kind, "rpc_reply");
    assert_eq!(reply_msg.id, "rpc-slow-1");
    assert_eq!(reply_msg.payload.get("ok").and_then(|v| v.as_bool()), Some(true));

    daemon.abort();
}

#[tokio::test]
async fn ws_daemon_connect_timeout_and_inbound_heartbeat_timeout_reconnect() {
    // Subtest A: connect timeout when peer accepts TCP but never completes WS upgrade.
    let hang_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_addr = hang_listener.local_addr().unwrap();
    let hang_cfg = EdgeConfig {
        ws_url: format!("ws://{hang_addr}/ws"),
        access_token: "test-token".to_string(),
        device: "moto-g31".to_string(),
        connect_timeout: Duration::from_millis(120),
        heartbeat_interval: Duration::from_secs(5),
        telemetry_interval: Duration::from_secs(30),
        min_backoff: Duration::from_millis(40),
        max_backoff: Duration::from_millis(80),
    };
    let hang_daemon = tokio::spawn(run_daemon(
        hang_cfg,
        Arc::new(HardwareController::with_runner(Arc::new(MockRunner::default()))),
    ));

    let (_sock1, _) = tokio::time::timeout(Duration::from_secs(2), hang_listener.accept())
        .await
        .unwrap()
        .unwrap();
    let (_sock2, _) = tokio::time::timeout(Duration::from_secs(2), hang_listener.accept())
        .await
        .expect("daemon must time out stuck handshake and retry")
        .unwrap();
    hang_daemon.abort();

    // Subtest B: inbound heartbeat timeout when server never sends any frame back.
    let silent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_addr = silent_listener.local_addr().unwrap();
    let silent_cfg = EdgeConfig {
        ws_url: format!("ws://{silent_addr}/ws"),
        access_token: "test-token".to_string(),
        device: "moto-g31".to_string(),
        connect_timeout: Duration::from_secs(2),
        heartbeat_interval: Duration::from_millis(80),
        telemetry_interval: Duration::from_secs(30),
        min_backoff: Duration::from_millis(40),
        max_backoff: Duration::from_millis(80),
    };
    let silent_daemon = tokio::spawn(run_daemon(
        silent_cfg,
        Arc::new(HardwareController::with_runner(Arc::new(MockRunner::default()))),
    ));

    let (s1, _) = tokio::time::timeout(Duration::from_secs(2), silent_listener.accept())
        .await
        .unwrap()
        .unwrap();
    let _ws1 = accept_async(s1).await.unwrap();
    let (s2, _) = tokio::time::timeout(Duration::from_secs(2), silent_listener.accept())
        .await
        .expect("daemon must close silent socket after 3x heartbeat_interval and reconnect")
        .unwrap();
    let _ws2 = accept_async(s2).await.unwrap();
    silent_daemon.abort();
}
