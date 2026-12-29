use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use alfred_core::{EdgeCommand, EdgeReply, SafetyGuard};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const BATTERY_UEVENT_PATH: &str = "/sys/class/power_supply/battery/uevent";
const MEMINFO_PATH: &str = "/proc/meminfo";
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
pub const CAPTURE_COMMAND_TIMEOUT: Duration = Duration::from_secs(8);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(20);

const TORCH_SYSFS_CANDIDATES: &[&str] = &[
    "/sys/class/leds/flashlight/brightness",
    "/sys/class/leds/torch-light0/brightness",
    "/sys/class/leds/led:torch_0/brightness",
    "/sys/class/leds/led:flash_0/brightness",
];

const VIBRATOR_DURATION_PATH: &str = "/sys/class/leds/vibrator/duration";
const VIBRATOR_ACTIVATE_PATH: &str = "/sys/class/leds/vibrator/activate";

/// Captured stdout/stderr and exit status from an executed OS command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Abstraction over OS process execution and sysfs/procfs file access for deterministic testing.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CmdOutput>;
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        _timeout: Duration,
    ) -> io::Result<CmdOutput> {
        self.run(program, args)
    }
    fn read_file(&self, path: &str) -> io::Result<String>;
    fn write_file(&self, path: &str, content: &str) -> io::Result<()>;
}

/// Real Linux/Android [`CommandRunner`] backed by direct `execve` (no shell) and `std::fs`.
#[derive(Debug, Default)]
pub struct SystemRunner;

impl SystemRunner {
    fn timeout_for(program: &str) -> Duration {
        if program.ends_with("uiautomator") || program.ends_with("screencap") {
            CAPTURE_COMMAND_TIMEOUT
        } else {
            DEFAULT_COMMAND_TIMEOUT
        }
    }
}

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CmdOutput> {
        self.run_with_timeout(program, args, Self::timeout_for(program))
    }

    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> io::Result<CmdOutput> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let stderr_reader = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait()? {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("comando `{program}` excedió timeout de {}ms", timeout.as_millis()),
                    ));
                }
                None => thread::sleep(CHILD_POLL_INTERVAL),
            }
        };

        let stdout = stdout_reader.join().unwrap_or_default();
        let stderr_bytes = stderr_reader.join().unwrap_or_default();
        Ok(CmdOutput {
            success: status.success(),
            stdout,
            stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
        })
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        fs::read_to_string(path)
    }

    fn write_file(&self, path: &str, content: &str) -> io::Result<()> {
        fs::write(path, content)
    }
}

/// Parsed fields from `/sys/class/power_supply/battery/uevent`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryTelemetry {
    pub percent: Option<u8>,
    pub charging: Option<bool>,
    pub status: Option<String>,
    pub health: Option<String>,
    pub temp_c: Option<f32>,
    pub voltage_mv: Option<u32>,
    pub current_ma: Option<f32>,
}

/// Parsed memory metrics from `/proc/meminfo` (values in KiB).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTelemetry {
    pub mem_total_kb: Option<u64>,
    pub mem_free_kb: Option<u64>,
    pub mem_available_kb: Option<u64>,
}

/// Combined device telemetry snapshot emitted by `--telemetry` and periodic WS frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceTelemetry {
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub battery_status: Option<String>,
    pub battery_health: Option<String>,
    pub temp_c: Option<f32>,
    pub voltage_mv: Option<u32>,
    pub current_ma: Option<f32>,
    pub mem_total_kb: Option<u64>,
    pub mem_free_kb: Option<u64>,
    pub mem_available_kb: Option<u64>,
    pub battery_guard_enabled: bool,
    pub battery_guard_max_percent: u8,
    pub source: String,
}

/// Redacted representation of a single non-password UI hierarchy node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_desc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<String>,
    pub clickable: bool,
    pub password: bool,
}

/// Parsed and redacted `uiautomator` XML hierarchy snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTreeSnapshot {
    pub password_field_present: bool,
    pub filtered_password_nodes: usize,
    pub nodes: Vec<UiNode>,
}

#[derive(Debug, Clone, Copy)]
struct BatteryGuardConfig {
    enabled: bool,
    max_percent: u8,
}

impl Default for BatteryGuardConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_percent: 80,
        }
    }
}

/// Controls physical Android/Linux hardware interfaces with strict validation and fail-closed guards.
pub struct HardwareController {
    runner: Arc<dyn CommandRunner>,
    battery_guard: Mutex<BatteryGuardConfig>,
}

impl Default for HardwareController {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareController {
    /// Creates a [`HardwareController`] backed by the real OS filesystem and binaries.
    pub fn new() -> Self {
        Self::with_runner(Arc::new(SystemRunner))
    }

    /// Creates a [`HardwareController`] with a custom [`CommandRunner`] (useful in unit tests).
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            battery_guard: Mutex::new(BatteryGuardConfig::default()),
        }
    }

    /// Reads battery and memory telemetry, falling back gracefully on desktop Linux hosts.
    pub fn telemetry(&self) -> DeviceTelemetry {
        let bat_raw = self.runner.read_file(BATTERY_UEVENT_PATH).ok();
        let bat = bat_raw
            .as_deref()
            .map(parse_battery_uevent)
            .unwrap_or_default();
        let mem = self
            .runner
            .read_file(MEMINFO_PATH)
            .ok()
            .as_deref()
            .map(parse_meminfo)
            .unwrap_or_default();
        let guard = *self
            .battery_guard
            .lock()
            .expect("battery_guard mutex poisoned");

        let source = if bat_raw.is_some() {
            "android".to_string()
        } else {
            "linux-fallback".to_string()
        };

        DeviceTelemetry {
            battery_percent: bat.percent,
            charging: bat.charging,
            battery_status: bat.status,
            battery_health: bat.health,
            temp_c: bat.temp_c,
            voltage_mv: bat.voltage_mv,
            current_ma: bat.current_ma,
            mem_total_kb: mem.mem_total_kb,
            mem_free_kb: mem.mem_free_kb,
            mem_available_kb: mem.mem_available_kb,
            battery_guard_enabled: guard.enabled,
            battery_guard_max_percent: guard.max_percent,
            source,
        }
    }

    /// Captures and parses the current Android UI tree with password filtering and redaction.
    pub fn ui_tree(&self) -> Result<UiTreeSnapshot, String> {
        let out = self
            .runner
            .run_with_timeout(
                "/system/bin/uiautomator",
                &["dump", "/dev/tty"],
                CAPTURE_COMMAND_TIMEOUT,
            )
            .map_err(|err| format!("no se pudo ejecutar uiautomator: {err}"))?;
        if !out.success {
            let detail = if out.stderr.is_empty() {
                "exit status != 0".to_string()
            } else {
                out.stderr
            };
            return Err(format!("uiautomator falló: {detail}"));
        }
        let xml = String::from_utf8_lossy(&out.stdout);
        if !xml.contains("<hierarchy") && !xml.contains("<node") {
            return Err("salida de uiautomator sin jerarquía XML válida".to_string());
        }
        parse_uiautomator_xml(&xml)
    }

    /// Executes an [`EdgeCommand`] enforcing allowlists, bounds checks, confirmation flags, and fail-closed guards.
    pub fn exec(&self, cmd: &EdgeCommand) -> EdgeReply {
        let action = cmd.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "telemetry" => {
                let tel = self.telemetry();
                let data = serde_json::to_value(tel).ok();
                EdgeReply {
                    ok: true,
                    message: "telemetría recolectada".to_string(),
                    data,
                }
            }
            "ui_tree" => match self.ui_tree() {
                Ok(tree) => EdgeReply {
                    ok: true,
                    message: format!(
                        "ui_tree obtenido ({} nodos, password_field_present={})",
                        tree.nodes.len(),
                        tree.password_field_present
                    ),
                    data: serde_json::to_value(tree).ok(),
                },
                Err(err) => err_reply(err),
            },
            "screencap" => self.exec_screencap(),
            "flashlight" => self.exec_flashlight(&cmd.args),
            "vibrate" => self.exec_vibrate(&cmd.args),
            "media" | "volume" => self.exec_media(&cmd.args),
            "alarm" => self.exec_alarm(&cmd.args),
            "launch_app" => self.exec_launch_app(&cmd.args),
            "battery_guard" => self.exec_battery_guard(&cmd.args),
            "tap" => self.exec_tap(&cmd.args),
            "swipe" => self.exec_swipe(&cmd.args),
            "text_input" => self.exec_text_input(&cmd.args),
            other => err_reply(format!("acción edge desconocida: `{other}`")),
        }
    }

    fn verify_screencap_ui_tree(&self, phase: &str) -> Result<(), EdgeReply> {
        let tree = self.ui_tree().map_err(|err| {
            err_reply(format!(
                "captura bloqueada (fail-closed, {phase}): no se pudo verificar ui_tree ({err})"
            ))
        })?;
        if tree.password_field_present {
            return Err(EdgeReply {
                ok: false,
                message: format!(
                    "captura bloqueada (fail-closed, {phase}): campo de contraseña visible en pantalla"
                ),
                data: Some(json!({
                    "blocked": true,
                    "reason": "password_field_present",
                    "phase": phase,
                    "filtered_password_nodes": tree.filtered_password_nodes,
                })),
            });
        }
        if tree.nodes.is_empty() {
            return Err(EdgeReply {
                ok: false,
                message: format!(
                    "captura bloqueada (fail-closed, {phase}): jerarquía ui_tree vacía"
                ),
                data: Some(json!({
                    "blocked": true,
                    "reason": "empty_ui_tree",
                    "phase": phase,
                })),
            });
        }
        Ok(())
    }

    fn exec_screencap(&self) -> EdgeReply {
        // Fail-closed: verify UI tree before capturing any pixels.
        if let Err(reply) = self.verify_screencap_ui_tree("pre") {
            return reply;
        }

        let out = match self.runner.run_with_timeout(
            "/system/bin/screencap",
            &["-p"],
            CAPTURE_COMMAND_TIMEOUT,
        ) {
            Ok(o) => o,
            Err(err) => return err_reply(format!("no se pudo ejecutar screencap: {err}")),
        };
        if !out.success {
            return err_reply(format!("screencap falló: {}", out.stderr));
        }
        if !out.stdout.starts_with(PNG_MAGIC) {
            return err_reply("screencap devolvió datos que no son PNG válido".to_string());
        }

        // Fail-closed TOCTOU mitigation: re-check UI tree after capture and discard PNG on failure.
        if let Err(reply) = self.verify_screencap_ui_tree("post") {
            drop(out);
            return reply;
        }

        let encoded = BASE64_STANDARD.encode(&out.stdout);
        EdgeReply {
            ok: true,
            message: format!("captura PNG generada ({} bytes)", out.stdout.len()),
            data: Some(json!({
                "mime": "image/png",
                "bytes": out.stdout.len(),
                "png_base64": encoded,
            })),
        }
    }

    fn exec_flashlight(&self, args: &Value) -> EdgeReply {
        let Some(on) = args.get("on").and_then(Value::as_bool) else {
            return err_reply("flashlight requiere `on` booleano".to_string());
        };

        for candidate in TORCH_SYSFS_CANDIDATES {
            if self.runner.read_file(candidate).is_ok() {
                let value = if on {
                    let max_path = Path::new(candidate)
                        .parent()
                        .map(|p| p.join("max_brightness"));
                    max_path
                        .and_then(|p| self.runner.read_file(&p.to_string_lossy()).ok())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
                        .unwrap_or_else(|| "1".to_string())
                } else {
                    "0".to_string()
                };

                return match self.runner.write_file(candidate, &value) {
                    Ok(()) => EdgeReply {
                        ok: true,
                        message: format!("linterna {}", if on { "encendida" } else { "apagada" }),
                        data: Some(json!({ "on": on, "sysfs": candidate })),
                    },
                    Err(err) => err_reply(format!("error escribiendo {candidate}: {err}")),
                };
            }
        }

        err_reply(
            "no se encontró nodo sysfs de linterna escribible (no se usa toggle ciego por statusbar)"
                .to_string(),
        )
    }

    fn exec_vibrate(&self, args: &Value) -> EdgeReply {
        let ms = args
            .get("ms")
            .or_else(|| args.get("duration_ms"))
            .and_then(Value::as_u64);
        let Some(ms) = ms.filter(|v| (10..=2000).contains(v)) else {
            return err_reply("vibrate requiere `ms` entre 10 y 2000".to_string());
        };
        let ms_str = ms.to_string();

        if let Ok(out) = self.runner.run(
            "/system/bin/cmd",
            &["vibrator_manager", "synced", "oneshot", &ms_str],
        ) {
            if out.success {
                return EdgeReply {
                    ok: true,
                    message: format!("vibración ejecutada ({ms} ms)"),
                    data: Some(json!({ "ms": ms })),
                };
            }
        }

        if self.runner.write_file(VIBRATOR_DURATION_PATH, &ms_str).is_ok()
            && self.runner.write_file(VIBRATOR_ACTIVATE_PATH, "1").is_ok()
        {
            return EdgeReply {
                ok: true,
                message: format!("vibración sysfs ejecutada ({ms} ms)"),
                data: Some(json!({ "ms": ms })),
            };
        }

        err_reply("no se pudo activar el vibrador".to_string())
    }

    fn exec_media(&self, args: &Value) -> EdgeReply {
        let cmd_str = args
            .get("command")
            .or_else(|| args.get("key"))
            .or_else(|| args.get("direction"))
            .or_else(|| args.get("action"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());

        let keycode = match cmd_str.as_deref() {
            Some("play_pause") => "85",
            Some("next") => "87",
            Some("prev") | Some("previous") => "88",
            Some("vol_up") | Some("up") => "24",
            Some("vol_down") | Some("down") => "25",
            Some("mute") => "164",
            _ => {
                return err_reply(
                    "media/volume requiere command en [play_pause, next, prev, vol_up, vol_down, mute]"
                        .to_string(),
                );
            }
        };

        match self
            .runner
            .run("/system/bin/input", &["keyevent", keycode])
        {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!(
                    "evento media/volumen enviado ({})",
                    cmd_str.as_deref().unwrap_or_default()
                ),
                data: Some(json!({ "command": cmd_str, "keycode": keycode })),
            },
            Ok(out) => err_reply(format!("input keyevent falló: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar input keyevent: {err}")),
        }
    }

    fn exec_alarm(&self, args: &Value) -> EdgeReply {
        let Some(hour) = args.get("hour").and_then(Value::as_u64).filter(|h| *h <= 23) else {
            return err_reply("alarm requiere `hour` entre 0 y 23".to_string());
        };
        let Some(minute) = args
            .get("minute")
            .and_then(Value::as_u64)
            .filter(|m| *m <= 59)
        else {
            return err_reply("alarm requiere `minute` entre 0 y 59".to_string());
        };

        let label = sanitize_label(
            args.get("label")
                .and_then(Value::as_str)
                .unwrap_or("Alarma Alfred"),
        );
        let hour_s = hour.to_string();
        let min_s = minute.to_string();

        match self.runner.run(
            "/system/bin/am",
            &[
                "start",
                "-a",
                "android.intent.action.SET_ALARM",
                "--ei",
                "android.intent.extra.alarm.HOUR",
                &hour_s,
                "--ei",
                "android.intent.extra.alarm.MINUTES",
                &min_s,
                "--es",
                "android.intent.extra.alarm.MESSAGE",
                &label,
                "--ez",
                "android.intent.extra.alarm.SKIP_UI",
                "true",
            ],
        ) {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!("alarma configurada {:02}:{:02}", hour, minute),
                data: Some(json!({ "hour": hour, "minute": minute, "label": label })),
            },
            Ok(out) => err_reply(format!("am SET_ALARM falló: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar am: {err}")),
        }
    }

    fn exec_launch_app(&self, args: &Value) -> EdgeReply {
        let Some(pkg) = args.get("package").and_then(Value::as_str) else {
            return err_reply("launch_app requiere `package`".to_string());
        };
        if !is_valid_android_package(pkg) {
            return err_reply(format!("nombre de paquete Android inválido: `{pkg}`"));
        }

        match self.runner.run(
            "/system/bin/monkey",
            &[
                "-p",
                pkg,
                "-c",
                "android.intent.category.LAUNCHER",
                "1",
            ],
        ) {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!("app lanzada: {pkg}"),
                data: Some(json!({ "package": pkg })),
            },
            Ok(out) => err_reply(format!("no se pudo lanzar {pkg}: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar monkey: {err}")),
        }
    }

    fn exec_battery_guard(&self, args: &Value) -> EdgeReply {
        let (enabled, max_percent) = {
            let mut guard = self
                .battery_guard
                .lock()
                .expect("battery_guard mutex poisoned");
            if let Some(en) = args.get("enabled").and_then(Value::as_bool) {
                guard.enabled = en;
            }
            if let Some(max_p) = args.get("max_percent").and_then(Value::as_u64) {
                if !(50..=100).contains(&max_p) {
                    return err_reply("battery_guard requiere `max_percent` entre 50 y 100".to_string());
                }
                guard.max_percent = max_p as u8;
            }
            (guard.enabled, guard.max_percent)
        };

        let tel = self.telemetry();
        let threshold_reached =
            enabled && tel.battery_percent.is_some_and(|pct| pct >= max_percent);

        EdgeReply {
            ok: true,
            message: if threshold_reached {
                format!("battery_guard activo: umbral {max_percent}% alcanzado (modo aviso)")
            } else {
                format!("battery_guard actualizado (enabled={enabled}, max={max_percent}%)")
            },
            data: Some(json!({
                "enabled": enabled,
                "max_percent": max_percent,
                "battery_percent": tel.battery_percent,
                "charging": tel.charging,
                "threshold_reached": threshold_reached,
                "mode": "notify_only",
            })),
        }
    }

    fn exec_tap(&self, args: &Value) -> EdgeReply {
        if !is_explicitly_confirmed(args) {
            return err_reply("tap rechazado: requiere `confirmed: true` explícito".to_string());
        }
        let Some(x) = parse_coord(args, "x") else {
            return err_reply("tap requiere coordenada `x` válida (0..=10000)".to_string());
        };
        let Some(y) = parse_coord(args, "y") else {
            return err_reply("tap requiere coordenada `y` válida (0..=10000)".to_string());
        };
        let x_s = x.to_string();
        let y_s = y.to_string();

        match self.runner.run("/system/bin/input", &["tap", &x_s, &y_s]) {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!("tap ejecutado ({x}, {y})"),
                data: Some(json!({ "x": x, "y": y })),
            },
            Ok(out) => err_reply(format!("input tap falló: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar input tap: {err}")),
        }
    }

    fn exec_swipe(&self, args: &Value) -> EdgeReply {
        if !is_explicitly_confirmed(args) {
            return err_reply("swipe rechazado: requiere `confirmed: true` explícito".to_string());
        }
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            parse_coord(args, "x1"),
            parse_coord(args, "y1"),
            parse_coord(args, "x2"),
            parse_coord(args, "y2"),
        ) else {
            return err_reply(
                "swipe requiere coordenadas `x1`, `y1`, `x2`, `y2` válidas (0..=10000)".to_string(),
            );
        };
        let duration_ms = match args.get("duration_ms").and_then(Value::as_u64) {
            Some(d) if (50..=5000).contains(&d) => d,
            Some(_) => return err_reply("swipe `duration_ms` debe estar entre 50 y 5000".to_string()),
            None => 300,
        };
        let (x1s, y1s, x2s, y2s, ds) = (
            x1.to_string(),
            y1.to_string(),
            x2.to_string(),
            y2.to_string(),
            duration_ms.to_string(),
        );

        match self
            .runner
            .run("/system/bin/input", &["swipe", &x1s, &y1s, &x2s, &y2s, &ds])
        {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!("swipe ejecutado ({x1},{y1}) -> ({x2},{y2})"),
                data: Some(json!({
                    "x1": x1, "y1": y1, "x2": x2, "y2": y2, "duration_ms": duration_ms
                })),
            },
            Ok(out) => err_reply(format!("input swipe falló: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar input swipe: {err}")),
        }
    }

    fn exec_text_input(&self, args: &Value) -> EdgeReply {
        if !is_explicitly_confirmed(args) {
            return err_reply(
                "text_input rechazado: requiere `confirmed: true` explícito".to_string(),
            );
        }
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return err_reply("text_input requiere `text`".to_string());
        };
        if text.is_empty() || text.chars().count() > 512 {
            return err_reply("text_input requiere longitud entre 1 y 512 caracteres".to_string());
        }
        if text.chars().any(|c| c == '\0' || c.is_control()) {
            return err_reply(
                "text_input rechazado: contiene caracteres de control o NUL".to_string(),
            );
        }

        let encoded = text.replace(' ', "%s");
        match self.runner.run("/system/bin/input", &["text", &encoded]) {
            Ok(out) if out.success => EdgeReply {
                ok: true,
                message: format!("text_input ejecutado ({} caracteres)", text.chars().count()),
                data: Some(json!({ "chars": text.chars().count() })),
            },
            Ok(out) => err_reply(format!("input text falló: {}", out.stderr)),
            Err(err) => err_reply(format!("no se pudo ejecutar input text: {err}")),
        }
    }
}

/// Parses key-value pairs from Android's `/sys/class/power_supply/battery/uevent`.
pub fn parse_battery_uevent(raw: &str) -> BatteryTelemetry {
    let mut out = BatteryTelemetry::default();
    for line in raw.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let val = value.trim();
        match key.trim() {
            "POWER_SUPPLY_STATUS" => {
                if !val.is_empty() {
                    out.charging = Some(val.eq_ignore_ascii_case("charging"));
                    out.status = Some(val.to_string());
                }
            }
            "POWER_SUPPLY_HEALTH" => {
                if !val.is_empty() {
                    out.health = Some(val.to_string());
                }
            }
            "POWER_SUPPLY_CAPACITY" => {
                if let Ok(pct) = val.parse::<u8>() {
                    if pct <= 100 {
                        out.percent = Some(pct);
                    }
                }
            }
            "POWER_SUPPLY_VOLTAGE_NOW" => {
                if let Ok(uv) = val.parse::<u64>() {
                    out.voltage_mv = Some((uv / 1000) as u32);
                }
            }
            "POWER_SUPPLY_CURRENT_NOW" => {
                if let Ok(ua) = val.parse::<f32>() {
                    out.current_ma = Some(ua / 1000.0);
                }
            }
            "POWER_SUPPLY_TEMP" => {
                if let Ok(tenths) = val.parse::<f32>() {
                    out.temp_c = Some(tenths / 10.0);
                }
            }
            _ => {}
        }
    }
    out
}

/// Parses `MemTotal`, `MemFree`, and `MemAvailable` (in KiB) from `/proc/meminfo`.
pub fn parse_meminfo(raw: &str) -> MemoryTelemetry {
    let mut out = MemoryTelemetry::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("MemTotal:") {
            out.mem_total_kb = parse_leading_u64(rest);
        } else if let Some(rest) = trimmed.strip_prefix("MemFree:") {
            out.mem_free_kb = parse_leading_u64(rest);
        } else if let Some(rest) = trimmed.strip_prefix("MemAvailable:") {
            out.mem_available_kb = parse_leading_u64(rest);
        }
    }
    out
}

/// Parses `uiautomator` XML, failing on truncated hierarchies or unclosed `<node>` tags,
/// dropping every `password="true"` node and its descendants, and redacting remaining text
/// fields with [`SafetyGuard::redact`].
pub fn parse_uiautomator_xml(raw: &str) -> Result<UiTreeSnapshot, String> {
    let slice = find_hierarchy_slice(raw)?;

    let mut snapshot = UiTreeSnapshot::default();
    let mut i = 0;
    let mut password_depth: usize = 0;

    while let Some((is_close, tag_start)) = find_next_node_tag(slice, i) {
        if is_close {
            let after_name = tag_start + "</node".len();
            let Some(close_end) = find_tag_end(slice, after_name) else {
                return Err("jerarquía XML truncada: etiqueta </node sin cerrar".to_string());
            };
            i = close_end + 1;
            password_depth = password_depth.saturating_sub(1);
            continue;
        }

        let after_name = tag_start + "<node".len();
        let Some(tag_end) = find_tag_end(slice, after_name) else {
            return Err("jerarquía XML truncada: etiqueta <node sin cerrar".to_string());
        };
        let inner = &slice[after_name..tag_end];
        let trimmed_inner = inner.trim_end();
        let self_closing = trimmed_inner.ends_with('/');
        let attrs_raw = if self_closing {
            trimmed_inner.strip_suffix('/').unwrap_or(trimmed_inner).trim()
        } else {
            trimmed_inner.trim()
        };
        i = tag_end + 1;

        if password_depth > 0 {
            snapshot.password_field_present = true;
            snapshot.filtered_password_nodes += 1;
            if !self_closing {
                password_depth += 1;
            }
            continue;
        }

        let attrs = parse_xml_attributes(attrs_raw);
        let is_password = attrs
            .iter()
            .any(|(k, v)| k == "password" && v.trim().eq_ignore_ascii_case("true"));
        if is_password {
            snapshot.password_field_present = true;
            snapshot.filtered_password_nodes += 1;
            if !self_closing {
                password_depth = 1;
            }
            continue;
        }

        let mut text = None;
        let mut content_desc = None;
        let mut resource_id = None;
        let mut class_name = None;
        let mut package = None;
        let mut bounds = None;
        let mut clickable = false;

        for (k, v) in attrs {
            let trimmed = v.trim();
            match k.as_str() {
                "text" if !trimmed.is_empty() => {
                    text = Some(SafetyGuard::redact(trimmed));
                }
                "content-desc" if !trimmed.is_empty() => {
                    content_desc = Some(SafetyGuard::redact(trimmed));
                }
                "resource-id" if !trimmed.is_empty() => {
                    resource_id = Some(SafetyGuard::redact(trimmed));
                }
                "class" if !trimmed.is_empty() => {
                    class_name = Some(trimmed.to_string());
                }
                "package" if !trimmed.is_empty() => {
                    package = Some(trimmed.to_string());
                }
                "bounds" if !trimmed.is_empty() => {
                    bounds = Some(trimmed.to_string());
                }
                "clickable" => {
                    clickable = trimmed.eq_ignore_ascii_case("true");
                }
                _ => {}
            }
        }

        if text.is_some() || content_desc.is_some() || resource_id.is_some() || clickable {
            snapshot.nodes.push(UiNode {
                text,
                content_desc,
                resource_id,
                class_name,
                package,
                bounds,
                clickable,
                password: false,
            });
        }
    }

    Ok(snapshot)
}

fn find_hierarchy_slice(raw: &str) -> Result<&str, String> {
    let mut search = 0;
    while let Some(rel) = raw[search..].find("<hierarchy") {
        let start = search + rel;
        let after = start + "<hierarchy".len();
        let valid_boundary = raw[after..]
            .chars()
            .next()
            .is_none_or(|ch| ch.is_whitespace() || ch == '>' || ch == '/');
        if !valid_boundary {
            search = after;
            continue;
        }
        let Some(open_end) = find_tag_end(raw, after) else {
            return Err("jerarquía XML truncada: etiqueta <hierarchy sin cerrar".to_string());
        };
        if raw[after..open_end].trim_end().ends_with('/') {
            return Ok(&raw[start..=open_end]);
        }
        let close_tag = "</hierarchy>";
        let Some(rel_close) = raw[open_end + 1..].rfind(close_tag) else {
            return Err("jerarquía XML truncada: falta </hierarchy>".to_string());
        };
        let close_end = open_end + 1 + rel_close + close_tag.len();
        return Ok(&raw[start..close_end]);
    }
    Ok(raw)
}

fn find_next_node_tag(s: &str, from: usize) -> Option<(bool, usize)> {
    let mut cursor = from;
    while cursor < s.len() {
        let next_open = s[cursor..].find("<node").map(|o| (false, cursor + o));
        let next_close = s[cursor..].find("</node").map(|o| (true, cursor + o));
        let (is_close, pos) = match (next_open, next_close) {
            (Some(a), Some(b)) => {
                if a.1 <= b.1 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        let prefix_len = if is_close { "</node".len() } else { "<node".len() };
        let after = pos + prefix_len;
        let valid_boundary = match s[after..].chars().next() {
            None => true,
            Some(ch) if is_close => ch.is_whitespace() || ch == '>',
            Some(ch) => ch.is_whitespace() || ch == '>' || ch == '/',
        };
        if valid_boundary {
            return Some((is_close, pos));
        }
        cursor = after;
    }
    None
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate().skip(start) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'<' => return None,
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn parse_xml_attributes(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = input.trim();

    while !rest.is_empty() {
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_idx].trim().to_ascii_lowercase();
        let after_eq = rest[eq_idx + 1..].trim_start();
        let Some(quote_ch) = after_eq.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let val_start = after_eq.len() - after_eq[quote_ch.len_utf8()..].len();
        let Some(val_end_rel) = after_eq[val_start..].find(quote_ch) else {
            break;
        };
        let raw_val = &after_eq[val_start..val_start + val_end_rel];
        attrs.push((key, unescape_xml(raw_val)));
        rest = after_eq[val_start + val_end_rel + quote_ch.len_utf8()..].trim_start();
    }

    attrs
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let decoded = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_leading_u64(s: &str) -> Option<u64> {
    s.split_whitespace().next()?.parse::<u64>().ok()
}

fn is_valid_android_package(pkg: &str) -> bool {
    static PKG_RE: OnceLock<Regex> = OnceLock::new();
    let re = PKG_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z0-9_]+)+$").expect("valid package regex")
    });
    pkg.len() <= 255 && re.is_match(pkg)
}

fn sanitize_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Alarma Alfred".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_explicitly_confirmed(args: &Value) -> bool {
    args.get("confirmed").and_then(Value::as_bool) == Some(true)
}

fn parse_coord(args: &Value, key: &str) -> Option<u32> {
    let v = args.get(key)?.as_u64()?;
    (v <= 10_000).then_some(v as u32)
}

fn err_reply(message: String) -> EdgeReply {
    EdgeReply {
        ok: false,
        message,
        data: None,
    }
}
