use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alfred_core::EdgeCommand;
use alfred_edge::hardware::{
    parse_battery_uevent, parse_meminfo, parse_uiautomator_xml, CmdOutput, CommandRunner,
    HardwareController,
};
use alfred_edge::ws_client::{next_backoff, EdgeConfig};
use serde_json::json;

#[derive(Default)]
struct MockRunner {
    files: Mutex<HashMap<String, String>>,
    commands: Mutex<Vec<(String, Vec<String>)>>,
    responses: Mutex<HashMap<String, io::Result<CmdOutput>>>,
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
            .insert(program.to_string(), out);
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
        if let Some(res) = self.responses.lock().unwrap().remove(program) {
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

    let tree = parse_uiautomator_xml(xml);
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
    let runner = Arc::new(
        MockRunner::default()
            .with_cmd(
                "/system/bin/uiautomator",
                Ok(CmdOutput {
                    success: true,
                    stdout: br#"<hierarchy><node text="Pantalla de inicio" password="false" clickable="false" /></hierarchy>"#.to_vec(),
                    stderr: String::new(),
                }),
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
    let hw = HardwareController::with_runner(runner);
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
