use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use alfred_core::SafetyGuard;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use x11rb::connection::Connection as X11Connection;
use x11rb::protocol::xproto::ConnectionExt as _;
use zbus::proxy::CacheProperties;
use zbus::OwnedObjectPath;

use crate::services::brain::PendingAction;
use crate::services::noca::{find_in_path, NocaError};

const ATSPI_TIMEOUT: Duration = Duration::from_millis(800);
const ATSPI_STATE_ACTIVE_BIT: u32 = 1 << 1;
const ATSPI_STATE_FOCUSED_BIT: u32 = 1 << 12;
const ATSPI_MAX_APPS: usize = 32;
const ATSPI_MAX_NODES: usize = 64;
const ATSPI_MAX_DEPTH: usize = 4;
const XK_ESCAPE: u32 = 0xFF1B;

/// Power actions supported by [`ComputerController`], always gated by user confirmation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Lock,
    Suspend,
    Reboot,
    Poweroff,
}

impl PowerAction {
    /// Returns the canonical snake_case identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Suspend => "suspend",
            Self::Reboot => "reboot",
            Self::Poweroff => "poweroff",
        }
    }

    /// Parses a canonical action name into a [`PowerAction`].
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lock" => Some(Self::Lock),
            "suspend" => Some(Self::Suspend),
            "reboot" => Some(Self::Reboot),
            "poweroff" | "shutdown" => Some(Self::Poweroff),
            _ => None,
        }
    }

    /// Human-readable Spanish description shown in confirmation prompts.
    pub fn description(self) -> &'static str {
        match self {
            Self::Lock => "Bloquear la sesión del equipo",
            Self::Suspend => "Suspender el equipo",
            Self::Reboot => "Reiniciar el equipo",
            Self::Poweroff => "Apagar el equipo",
        }
    }

    fn command_and_args(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Lock => ("loginctl", &["lock-session"]),
            Self::Suspend => ("systemctl", &["suspend"]),
            Self::Reboot => ("systemctl", &["reboot"]),
            Self::Poweroff => ("systemctl", &["poweroff"]),
        }
    }
}

/// Snapshot of host CPU, memory, swap, uptime, hostname, and OS name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemStatus {
    pub cpu_usage_percent: f32,
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
    pub swap_used_mb: u64,
    pub swap_total_mb: u64,
    pub uptime_secs: u64,
    pub hostname: String,
    pub os_name: String,
}

/// Summary of the currently active window and focused widget reported by AT-SPI over D-Bus.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtSpiSummary {
    pub focused_role: String,
    pub focused_name: String,
    pub window_title: String,
    pub app_name: String,
}

/// Deterministic desktop/host controller using pure-Rust `sysinfo`, `x11rb`, and `zbus`.
#[derive(Debug, Clone, Default)]
pub struct ComputerController;

impl ComputerController {
    /// Creates a new [`ComputerController`].
    pub fn new() -> Self {
        Self
    }

    /// Collects real host telemetry via `sysinfo` without invoking external commands.
    pub fn system_status(&self) -> SystemStatus {
        const MIB: u64 = 1024 * 1024;
        let (cpu_usage_percent, memory_used_mb, memory_total_mb, swap_used_mb, swap_total_mb) =
            match System::new_with_specifics(
                RefreshKind::nothing()
                    .with_memory(MemoryRefreshKind::everything())
                    .with_cpu(CpuRefreshKind::nothing().with_usage()),
            ) {
                Ok(mut sys) => {
                    sys.refresh_memory();
                    sys.refresh_cpu_usage();
                    std::thread::sleep(
                        sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.min(Duration::from_millis(200)),
                    );
                    sys.refresh_cpu_usage();
                    (
                        sys.global_cpu_usage(),
                        sys.used_memory() / MIB,
                        sys.total_memory() / MIB,
                        sys.used_swap() / MIB,
                        sys.total_swap() / MIB,
                    )
                }
                Err(_) => (0.0, 0, 0, 0, 0),
            };

        SystemStatus {
            cpu_usage_percent,
            memory_used_mb,
            memory_total_mb,
            swap_used_mb,
            swap_total_mb,
            uptime_secs: System::uptime().unwrap_or(0),
            hostname: System::host_name().unwrap_or_default(),
            os_name: System::name().unwrap_or_default(),
        }
    }

    /// Reads the clipboard using `wl-paste` (only under Wayland), `xclip`, or `xsel`,
    /// falling back across available candidates and returning [`NocaError::ToolUnavailable`]
    /// cleanly if none are installed.
    pub fn clipboard_read(&self) -> Result<String, NocaError> {
        let mut candidates: Vec<(&str, &[&str])> = Vec::with_capacity(3);
        if wayland_active() {
            candidates.push(("wl-paste", &["--no-newline"]));
        }
        candidates.push(("xclip", &["-o", "-selection", "clipboard"]));
        candidates.push(("xsel", &["--clipboard", "--output"]));

        let mut last_err: Option<NocaError> = None;
        for (bin, args) in candidates {
            let Some(path) = find_in_path(bin) else {
                continue;
            };
            match Command::new(path).args(args).output() {
                Ok(output) if output.status.success() => {
                    return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    last_err = Some(NocaError::Execution(format!(
                        "`{bin}` falló al leer el portapapeles: {}",
                        stderr.trim()
                    )));
                }
                Err(err) => {
                    last_err = Some(NocaError::Io(err));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| NocaError::ToolUnavailable("wl-paste/xclip/xsel".to_string())))
    }

    /// Writes `text` to the clipboard using `wl-copy` (only under Wayland), `xclip`, or `xsel`,
    /// falling back across available candidates, reaping children even on `BrokenPipe`, and
    /// returning [`NocaError::ToolUnavailable`] cleanly if none are installed.
    pub fn clipboard_write(&self, text: &str) -> Result<(), NocaError> {
        let mut candidates: Vec<(&str, &[&str])> = Vec::with_capacity(3);
        if wayland_active() {
            candidates.push(("wl-copy", &[]));
        }
        candidates.push(("xclip", &["-selection", "clipboard"]));
        candidates.push(("xsel", &["--clipboard", "--input"]));

        let mut last_err: Option<NocaError> = None;
        for (bin, args) in candidates {
            let Some(path) = find_in_path(bin) else {
                continue;
            };
            let mut child = match Command::new(path)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(err) => {
                    last_err = Some(NocaError::Io(err));
                    continue;
                }
            };

            let mut write_err: Option<std::io::Error> = None;
            if let Some(mut stdin) = child.stdin.take() {
                if let Err(err) = stdin.write_all(text.as_bytes()) {
                    if err.kind() != ErrorKind::BrokenPipe {
                        write_err = Some(err);
                    }
                }
            }

            let output = match child.wait_with_output() {
                Ok(o) => o,
                Err(err) => {
                    last_err = Some(NocaError::Io(err));
                    continue;
                }
            };

            if output.status.success() && write_err.is_none() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                last_err = Some(NocaError::Execution(format!(
                    "`{bin}` falló al escribir en el portapapeles: {}",
                    stderr.trim()
                )));
            } else if let Some(err) = write_err {
                last_err = Some(NocaError::Io(err));
            } else {
                last_err = Some(NocaError::Execution(format!(
                    "`{bin}` falló al escribir en el portapapeles (código {:?})",
                    output.status.code()
                )));
            }
        }
        Err(last_err.unwrap_or_else(|| NocaError::ToolUnavailable("wl-copy/xclip/xsel".to_string())))
    }

    /// Launches an allowlisted desktop application directly (never via a shell).
    pub fn open_app(&self, app: &str) -> Result<String, NocaError> {
        let trimmed = app.trim();
        if trimmed.is_empty() || contains_shell_meta_or_nul(trimmed) {
            return Err(NocaError::InvalidInput(
                "Nombre de aplicación vacío o con caracteres no permitidos.".to_string(),
            ));
        }
        let candidates = allowlisted_app_binaries(&trimmed.to_ascii_lowercase()).ok_or_else(|| {
            NocaError::InvalidInput(format!(
                "Aplicación no incluida en la lista blanca segura: `{trimmed}`"
            ))
        })?;
        for &bin in candidates {
            if let Some(path) = find_in_path(bin) {
                let mut child = Command::new(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(format!("Aplicación `{bin}` iniciada."));
            }
        }
        Err(NocaError::ToolUnavailable(candidates.join("/")))
    }

    /// Prepares a power action as a [`PendingAction`] (`kind = "computer_power"`).
    /// Never executes directly.
    pub fn prepare_power_action(&self, action: PowerAction) -> PendingAction {
        PendingAction::new(
            "computer_power",
            action.description(),
            json!({ "action": action.as_str() }),
        )
    }

    /// Executes an already-approved `computer_power` [`PendingAction`] via `loginctl`/`systemctl`.
    pub fn execute_approved_power(&self, action: &PendingAction) -> Result<String, NocaError> {
        if action.kind != "computer_power" {
            return Err(NocaError::InvalidAction(format!(
                "esperado `computer_power`, recibido `{}`",
                action.kind
            )));
        }
        let raw_action = action
            .payload
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| NocaError::InvalidInput("falta el campo `action`".to_string()))?;
        let power = PowerAction::parse_str(raw_action).ok_or_else(|| {
            NocaError::InvalidInput(format!("acción de energía inválida: `{raw_action}`"))
        })?;

        let (bin, args) = power.command_and_args();
        let Some(path) = find_in_path(bin) else {
            return Err(NocaError::ToolUnavailable(bin.to_string()));
        };
        let output = Command::new(path).args(args).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(NocaError::Execution(format!(
                "`{bin}` falló: {}",
                stderr.trim()
            )));
        }
        Ok(format!("Acción ejecutada: {}.", power.description()))
    }

    /// Prepares a GUI input action (`xdotool`) behind confirmation (`kind = "computer_input"`).
    ///
    /// Redacts secrets from the confirmation preview and records any validation failure so
    /// invalid actions are flagged early and always re-validated before execution.
    pub fn prepare_input_action(
        &self,
        kind: impl Into<String>,
        args: Vec<String>,
    ) -> PendingAction {
        let kind_str = kind.into();
        let raw_preview = if args.is_empty() {
            kind_str.clone()
        } else {
            format!("{kind_str} {}", args.join(" "))
        };
        let preview = SafetyGuard::redact(&raw_preview);
        let mut payload = json!({
            "input_kind": kind_str,
            "args": args,
        });
        if let Err(err) = validate_xdotool_args(&kind_str, &args) {
            payload["validation_error"] = json!(err.to_string());
        }
        PendingAction::new(
            "computer_input",
            format!("Ejecutar acción GUI (`xdotool {preview}`)"),
            payload,
        )
    }

    /// Executes an already-approved `computer_input` action using `xdotool` with strict
    /// per-subcommand validation (blocking `exec` chaining and non-string args), returning
    /// [`NocaError::ToolUnavailable`] cleanly if `xdotool` is absent.
    pub fn execute_approved_input(&self, action: &PendingAction) -> Result<String, NocaError> {
        if action.kind != "computer_input" {
            return Err(NocaError::InvalidAction(format!(
                "esperado `computer_input`, recibido `{}`",
                action.kind
            )));
        }
        let input_kind = action
            .payload
            .get("input_kind")
            .and_then(Value::as_str)
            .ok_or_else(|| NocaError::InvalidInput("falta el campo `input_kind`".to_string()))?;
        let raw_args = action
            .payload
            .get("args")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                NocaError::InvalidInput("el campo `args` debe ser una lista de cadenas".to_string())
            })?;
        let mut args = Vec::with_capacity(raw_args.len());
        for item in raw_args {
            let s = item.as_str().ok_or_else(|| {
                NocaError::InvalidInput("todos los elementos de `args` deben ser cadenas".to_string())
            })?;
            args.push(s.to_string());
        }
        let safe_argv = validate_xdotool_args(input_kind, &args)?;

        let Some(path) = find_in_path("xdotool") else {
            return Err(NocaError::ToolUnavailable("xdotool".to_string()));
        };
        let output = Command::new(path)
            .arg(input_kind)
            .args(&safe_argv)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(NocaError::Execution(format!(
                "`xdotool` falló: {}",
                stderr.trim()
            )));
        }
        Ok(format!("Acción GUI `{input_kind}` ejecutada."))
    }

    /// Queries the active window and focused accessible element via AT-SPI D-Bus (`zbus`)
    /// with a short timeout and clean degradation to [`AtSpiSummary::default`].
    pub async fn inspect_atspi_focus(&self) -> AtSpiSummary {
        tokio::time::timeout(ATSPI_TIMEOUT, query_atspi_focus())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Queries the global X11 pointer coordinates `(root_x, root_y)` via pure-Rust `x11rb`.
    pub fn pointer_position(&self) -> Result<(i16, i16), NocaError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| NocaError::Execution(format!("no se pudo conectar a X11: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        let reply = conn
            .query_pointer(root)
            .map_err(|e| NocaError::Execution(format!("error enviando query_pointer: {e}")))?
            .reply()
            .map_err(|e| NocaError::Execution(format!("error leyendo query_pointer: {e}")))?;
        Ok((reply.root_x, reply.root_y))
    }

    /// Checks whether the X11 Escape key (`XK_Escape` / `0xFF1B`) is currently pressed
    /// using pure-Rust `x11rb` (`query_keymap` + `get_keyboard_mapping`).
    pub fn is_escape_pressed(&self) -> Result<bool, NocaError> {
        let (conn, _) = x11rb::connect(None)
            .map_err(|e| NocaError::Execution(format!("no se pudo conectar a X11: {e}")))?;
        let setup = conn.setup();
        let min_keycode = setup.min_keycode;
        let count = setup.max_keycode.saturating_sub(min_keycode).saturating_add(1);
        let mapping = conn
            .get_keyboard_mapping(min_keycode, count)
            .map_err(|e| NocaError::Execution(format!("error enviando keyboard_mapping: {e}")))?
            .reply()
            .map_err(|e| NocaError::Execution(format!("error leyendo keyboard_mapping: {e}")))?;
        let keymap = conn
            .query_keymap()
            .map_err(|e| NocaError::Execution(format!("error enviando query_keymap: {e}")))?
            .reply()
            .map_err(|e| NocaError::Execution(format!("error leyendo query_keymap: {e}")))?;

        let per_code = mapping.keysyms_per_keycode as usize;
        if per_code == 0 {
            return Ok(false);
        }
        for offset in 0..usize::from(count) {
            let start = offset * per_code;
            let end = start + per_code;
            if let Some(row) = mapping.keysyms.get(start..end) {
                if row.contains(&XK_ESCAPE) {
                    let keycode = min_keycode.saturating_add(offset as u8);
                    let byte_idx = usize::from(keycode / 8);
                    let bit = 1u8 << (keycode % 8);
                    if keymap.keys.get(byte_idx).is_some_and(|b| (*b & bit) != 0) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

fn wayland_active() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

fn validate_xdotool_args(input_kind: &str, args: &[String]) -> Result<Vec<String>, NocaError> {
    if args.iter().any(|a| a.contains('\0')) {
        return Err(NocaError::InvalidInput(
            "Los argumentos GUI contienen bytes NUL.".to_string(),
        ));
    }
    match input_kind {
        "mousemove" => {
            if args.len() != 2 {
                return Err(NocaError::InvalidInput(
                    "`mousemove` requiere exactamente 2 coordenadas enteras.".to_string(),
                ));
            }
            if !args.iter().all(|a| a.parse::<i32>().is_ok()) {
                return Err(NocaError::InvalidInput(
                    "Las coordenadas de `mousemove` deben ser enteros válidos.".to_string(),
                ));
            }
            Ok(vec!["--".to_string(), args[0].clone(), args[1].clone()])
        }
        "click" => {
            if args.len() != 1 || !matches!(args[0].as_str(), "1" | "2" | "3" | "4" | "5") {
                return Err(NocaError::InvalidInput(
                    "`click` requiere exactamente un botón válido (1..=5).".to_string(),
                ));
            }
            Ok(vec!["--".to_string(), args[0].clone()])
        }
        "windowactivate" => {
            if args.len() != 1
                || args[0].is_empty()
                || !args[0].bytes().all(|b| b.is_ascii_digit())
                || args[0].parse::<u64>().is_err()
            {
                return Err(NocaError::InvalidInput(
                    "`windowactivate` requiere exactamente un ID numérico no negativo.".to_string(),
                ));
            }
            Ok(vec!["--".to_string(), args[0].clone()])
        }
        "type" => {
            if args.len() != 1 || args[0].is_empty() {
                return Err(NocaError::InvalidInput(
                    "`type` requiere exactamente un argumento de texto no vacío.".to_string(),
                ));
            }
            Ok(vec![
                "--clearmodifiers".to_string(),
                "--".to_string(),
                args[0].clone(),
            ])
        }
        "key" => {
            if args.is_empty() || args.len() > 8 {
                return Err(NocaError::InvalidInput(
                    "`key` requiere entre 1 y 8 combinaciones de teclas.".to_string(),
                ));
            }
            for key in args {
                if key.is_empty()
                    || key.starts_with('-')
                    || key.eq_ignore_ascii_case("exec")
                    || !key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'+')
                {
                    return Err(NocaError::InvalidInput(format!(
                        "Tecla o secuencia `xdotool key` no permitida: `{key}`"
                    )));
                }
            }
            let mut argv = Vec::with_capacity(args.len() + 1);
            argv.push("--".to_string());
            argv.extend(args.iter().cloned());
            Ok(argv)
        }
        other => Err(NocaError::InvalidInput(format!(
            "subcomando `xdotool` no permitido: `{other}`"
        ))),
    }
}

fn contains_shell_meta_or_nul(s: &str) -> bool {
    s.chars().any(|c| {
        c == '\0'
            || c.is_control()
            || matches!(
                c,
                ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>' | '\\' | '"' | '\''
            )
    })
}

fn allowlisted_app_binaries(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "firefox" => Some(&["firefox"]),
        "chromium" => Some(&["chromium", "chromium-browser"]),
        "chrome" | "google-chrome" => Some(&["google-chrome", "chromium"]),
        "brave" => Some(&["brave-browser", "brave"]),
        "terminal" => Some(&[
            "gnome-terminal",
            "xfce4-terminal",
            "konsole",
            "alacritty",
            "kitty",
            "x-terminal-emulator",
        ]),
        "gnome-terminal" => Some(&["gnome-terminal"]),
        "xfce4-terminal" => Some(&["xfce4-terminal"]),
        "konsole" => Some(&["konsole"]),
        "alacritty" => Some(&["alacritty"]),
        "kitty" => Some(&["kitty"]),
        "files" | "archivos" => Some(&["nemo", "nautilus", "thunar"]),
        "nemo" => Some(&["nemo"]),
        "nautilus" => Some(&["nautilus"]),
        "thunar" => Some(&["thunar"]),
        "calculator" | "calculadora" | "gnome-calculator" => Some(&["gnome-calculator"]),
        "editor" | "xed" => Some(&["xed", "gedit"]),
        "gedit" => Some(&["gedit"]),
        "code" | "vscode" => Some(&["code"]),
        "obsidian" => Some(&["obsidian"]),
        "vlc" => Some(&["vlc"]),
        "libreoffice" => Some(&["libreoffice"]),
        _ => None,
    }
}

async fn resolve_atspi_address() -> Option<String> {
    if let Ok(addr) = std::env::var("AT_SPI_BUS_ADDRESS") {
        let trimmed = addr.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let session = zbus::connection::Builder::session().build().await.ok()?;
    let bus_proxy: zbus::Proxy<'_> = zbus::proxy::Builder::new(&session)
        .destination("org.a11y.Bus")
        .path("/org/a11y/bus")
        .interface("org.a11y.Bus")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()?;
    let addr: String = bus_proxy.call("GetAddress", &()).await.ok()?;
    if addr.trim().is_empty() {
        None
    } else {
        Some(addr)
    }
}

async fn query_atspi_focus() -> Option<AtSpiSummary> {
    let addr = resolve_atspi_address().await?;
    let conn = zbus::connection::Builder::address(addr.as_str())
        .build()
        .await
        .ok()?;
    let root_refs = get_children(
        &conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
    )
    .await?;

    let mut summary = AtSpiSummary::default();
    let mut visited = 0usize;

    for (app_dest, app_path) in root_refs.into_iter().take(ATSPI_MAX_APPS) {
        let windows = get_children(&conn, &app_dest, app_path.as_str())
            .await
            .unwrap_or_default();
        for (win_dest, win_path) in windows.into_iter().take(ATSPI_MAX_APPS) {
            let states = get_state(&conn, &win_dest, win_path.as_str())
                .await
                .unwrap_or_default();
            let is_active = states.first().is_some_and(|bits| (bits & ATSPI_STATE_ACTIVE_BIT) != 0);
            if !is_active {
                continue;
            }
            summary.app_name = get_name(&conn, &app_dest, app_path.as_str())
                .await
                .unwrap_or_default();
            summary.window_title = get_name(&conn, &win_dest, win_path.as_str())
                .await
                .unwrap_or_default();
            if let Some((role, name)) =
                find_focused_descendant(&conn, &win_dest, win_path.as_str(), 0, &mut visited).await
            {
                summary.focused_role = role;
                summary.focused_name = name;
            } else {
                summary.focused_role = get_role_name(&conn, &win_dest, win_path.as_str())
                    .await
                    .unwrap_or_default();
                summary.focused_name = summary.window_title.clone();
            }
            return Some(summary);
        }
    }

    Some(summary)
}

async fn find_focused_descendant(
    conn: &zbus::Connection,
    dest: &str,
    path: &str,
    depth: usize,
    visited: &mut usize,
) -> Option<(String, String)> {
    if depth > ATSPI_MAX_DEPTH || *visited >= ATSPI_MAX_NODES {
        return None;
    }
    *visited += 1;
    let states = get_state(conn, dest, path).await.unwrap_or_default();
    if states
        .first()
        .is_some_and(|bits| (bits & ATSPI_STATE_FOCUSED_BIT) != 0)
    {
        let role = get_role_name(conn, dest, path).await.unwrap_or_default();
        let name = get_name(conn, dest, path).await.unwrap_or_default();
        return Some((role, name));
    }
    if depth == ATSPI_MAX_DEPTH {
        return None;
    }
    let children = get_children(conn, dest, path).await.unwrap_or_default();
    for (child_dest, child_path) in children {
        if *visited >= ATSPI_MAX_NODES {
            break;
        }
        if let Some(found) =
            Box::pin(find_focused_descendant(conn, &child_dest, child_path.as_str(), depth + 1, visited))
                .await
        {
            return Some(found);
        }
    }
    None
}

async fn accessible_proxy<'a>(
    conn: &'a zbus::Connection,
    dest: &'a str,
    path: &'a str,
) -> Option<zbus::Proxy<'a>> {
    zbus::proxy::Builder::new(conn)
        .destination(dest)
        .path(path)
        .interface("org.a11y.atspi.Accessible")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

async fn get_children(
    conn: &zbus::Connection,
    dest: &str,
    path: &str,
) -> Option<Vec<(String, OwnedObjectPath)>> {
    let proxy = accessible_proxy(conn, dest, path).await?;
    proxy.call("GetChildren", &()).await.ok()
}

async fn get_state(conn: &zbus::Connection, dest: &str, path: &str) -> Option<Vec<u32>> {
    let proxy = accessible_proxy(conn, dest, path).await?;
    proxy.call("GetState", &()).await.ok()
}

async fn get_name(conn: &zbus::Connection, dest: &str, path: &str) -> Option<String> {
    let proxy = accessible_proxy(conn, dest, path).await?;
    proxy.get_property("Name").await.ok()
}

async fn get_role_name(conn: &zbus::Connection, dest: &str, path: &str) -> Option<String> {
    let proxy = accessible_proxy(conn, dest, path).await?;
    proxy.call("GetRoleName", &()).await.ok()
}
