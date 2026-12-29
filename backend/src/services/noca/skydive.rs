use std::io::Cursor;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use alfred_core::{
    ChatMessage, ChatRequest, LlmDelta, LlmRouter, Role, SafetyGuard, SecretStore,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use chrono::Utc;
use futures_util::StreamExt;
use png::{BitDepth, ColorType, Compression, Encoder};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use x11rb::connection::Connection as X11Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, VisualClass, Visualtype};
use x11rb::rust_connection::RustConnection;

use crate::services::noca::{AtSpiSummary, ComputerController, NocaError};

const MAX_MOUSE_DRIFT_PX: f64 = 40.0;
const MAX_FRAME_WIDTH: u32 = 1280;
const LLM_STEP_TIMEOUT: Duration = Duration::from_secs(10);
const XK_ESCAPE: u32 = 0xFF1B;

const SENSITIVE_KEYWORDS: &[&str] = &[
    "password",
    "contraseña",
    "contrasena",
    "passphrase",
    "keepass",
    "bitwarden",
    "1password",
    "pinentry",
    "polkit",
    "keyring",
    "kwallet",
    "seahorse",
];

/// Reason why a live screen frame capture was immediately aborted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkydiveBlocked {
    PasswordFieldActive,
    AtSpiUnavailable,
    EscapePressed,
    MouseMoved { distance_px: f64 },
}

impl SkydiveBlocked {
    /// Returns the stable machine-readable code for JSON responses and UI state.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PasswordFieldActive => "password_field_active",
            Self::AtSpiUnavailable => "atspi_unavailable",
            Self::EscapePressed => "escape_pressed",
            Self::MouseMoved { .. } => "mouse_moved",
        }
    }
}

impl std::fmt::Display for SkydiveBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PasswordFieldActive => write!(
                f,
                "Captura bloqueada: campo de contraseña o gestor de claves activo."
            ),
            Self::AtSpiUnavailable => write!(
                f,
                "Captura bloqueada: AT-SPI no está disponible para verificar campos de contraseña."
            ),
            Self::EscapePressed => {
                write!(f, "Modo Pantalla detenido por la tecla Escape.")
            }
            Self::MouseMoved { distance_px } => write!(
                f,
                "Modo Pantalla detenido por movimiento del ratón ({distance_px:.1} px > {MAX_MOUSE_DRIFT_PX:.0} px)."
            ),
        }
    }
}

impl std::error::Error for SkydiveBlocked {}

/// Errors produced by [`SkydiveSession`].
#[derive(Debug, Error)]
pub enum SkydiveError {
    #[error("La sesión de Modo Pantalla no está activa.")]
    NotActive,
    #[error("{0}")]
    Blocked(#[from] SkydiveBlocked),
    #[error("Error de captura de pantalla X11: {0}")]
    Capture(String),
    #[error("Error de codificación PNG: {0}")]
    Encode(String),
    #[error("Error del controlador del equipo: {0}")]
    Noca(#[from] NocaError),
}

/// Current status snapshot of [`SkydiveSession`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkydiveStatus {
    pub active: bool,
    pub last_blocked_reason: Option<String>,
    pub steps_count: u64,
    pub last_summary: Option<String>,
}

/// Safe captured PNG frame produced only after brake and AT-SPI password checks pass.
#[derive(Debug, Clone)]
pub struct SkydiveFrame {
    pub png_bytes: Vec<u8>,
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub atspi: AtSpiSummary,
    pub captured_at: String,
}

/// Result returned by [`SkydiveSession::step`]. Never includes raw image bytes when blocked.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkydiveStepResult {
    pub summary: String,
    pub atspi: AtSpiSummary,
    pub width: u32,
    pub height: u32,
    pub captured_at: String,
    pub blocked: bool,
}

#[derive(Debug, Default)]
struct SkydiveInner {
    active: bool,
    session_id: u64,
    anchor: Option<(i16, i16)>,
    last_blocked_reason: Option<String>,
    steps_count: u64,
    last_summary: Option<String>,
}

/// Live Screen Mode session controller with AT-SPI password blocking and Esc/mouse brake.
#[derive(Clone, Default)]
pub struct SkydiveSession {
    inner: Arc<Mutex<SkydiveInner>>,
    computer: ComputerController,
    router: Option<Arc<RwLock<LlmRouter>>>,
    secrets: Option<Arc<RwLock<SecretStore>>>,
}

impl SkydiveSession {
    /// Creates a new inactive [`SkydiveSession`] backed by `computer`.
    pub fn new(computer: ComputerController) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SkydiveInner::default())),
            computer,
            router: None,
            secrets: None,
        }
    }

    /// Attaches shared LLM router and secret store references for redacted summaries.
    pub fn with_llm(
        mut self,
        router: Arc<RwLock<LlmRouter>>,
        secrets: Arc<RwLock<SecretStore>>,
    ) -> Self {
        self.router = Some(router);
        self.secrets = Some(secrets);
        self
    }

    /// Blocks screen capture whenever AT-SPI reports a password field, password manager,
    /// or returns no verifiable focus/window metadata (fail-closed privacy guard).
    pub fn guard_frame(tree: &AtSpiSummary) -> Result<(), SkydiveBlocked> {
        let role = tree.focused_role.to_lowercase();
        if role.contains("password") {
            return Err(SkydiveBlocked::PasswordFieldActive);
        }

        for field in [&tree.focused_name, &tree.window_title, &tree.app_name] {
            let lowered = field.to_lowercase();
            if SENSITIVE_KEYWORDS.iter().any(|kw| lowered.contains(kw)) {
                return Err(SkydiveBlocked::PasswordFieldActive);
            }
        }

        if tree.focused_role.trim().is_empty()
            && tree.focused_name.trim().is_empty()
            && tree.window_title.trim().is_empty()
            && tree.app_name.trim().is_empty()
        {
            return Err(SkydiveBlocked::AtSpiUnavailable);
        }

        Ok(())
    }

    /// Emergency brake: aborts on Escape press or mouse movement strictly greater than `40.0` px.
    pub fn check_brake(
        anchor: (i16, i16),
        current: (i16, i16),
        escape_pressed: bool,
    ) -> Result<(), SkydiveBlocked> {
        if escape_pressed {
            return Err(SkydiveBlocked::EscapePressed);
        }
        let dx = f64::from(current.0) - f64::from(anchor.0);
        let dy = f64::from(current.1) - f64::from(anchor.1);
        let distance_px = (dx * dx + dy * dy).sqrt();
        if distance_px > MAX_MOUSE_DRIFT_PX {
            return Err(SkydiveBlocked::MouseMoved { distance_px });
        }
        Ok(())
    }

    /// Activates the session and captures the initial X11 pointer anchor when available.
    pub fn start(&self) -> SkydiveStatus {
        let anchor = self.computer.pointer_position().ok();
        self.start_with_anchor(anchor)
    }

    /// Activates the session using an already-queried pointer anchor (non-blocking helper for async callers).
    pub fn start_with_anchor(&self, anchor: Option<(i16, i16)>) -> SkydiveStatus {
        let mut inner = self.lock_inner();
        inner.active = true;
        inner.session_id = inner.session_id.wrapping_add(1);
        inner.anchor = anchor;
        inner.last_blocked_reason = None;
        inner.steps_count = 0;
        inner.last_summary = None;
        snapshot(&inner)
    }

    /// Cleanly stops the session while preserving the last summary and block reason.
    pub fn stop(&self) -> SkydiveStatus {
        let mut inner = self.lock_inner();
        inner.active = false;
        inner.anchor = None;
        snapshot(&inner)
    }

    /// Returns the current [`SkydiveStatus`] snapshot.
    pub fn status(&self) -> SkydiveStatus {
        let inner = self.lock_inner();
        snapshot(&inner)
    }

    /// Captures a safe PNG frame ONLY after verifying active state, Esc/mouse brake, and AT-SPI password guard.
    pub async fn capture_safe(&self) -> Result<SkydiveFrame, SkydiveError> {
        let (frame, _) = self.capture_safe_for_session().await?;
        Ok(frame)
    }

    async fn capture_safe_for_session(&self) -> Result<(SkydiveFrame, u64), SkydiveError> {
        let (step_session_id, initial_anchor) = {
            let inner = self.lock_inner();
            if !inner.active {
                return Err(SkydiveError::NotActive);
            }
            (inner.session_id, inner.anchor)
        };

        // Step 1: check X11 brake off the Tokio worker thread before inspecting/capturing.
        let brake_probe = tokio::task::spawn_blocking(move || probe_x11_brake(initial_anchor))
            .await
            .map_err(|e| SkydiveError::Capture(format!("error interno en tarea de freno: {e}")))?;

        match brake_probe {
            Some(Err(SkydiveError::Blocked(reason))) => {
                self.abort_with_block_for(step_session_id, &reason);
                return Err(SkydiveError::Blocked(reason));
            }
            Some(Err(err)) => return Err(err),
            Some(Ok(Some(pos))) if initial_anchor.is_none() => {
                let mut inner = self.lock_inner();
                if inner.active && inner.session_id == step_session_id && inner.anchor.is_none() {
                    inner.anchor = Some(pos);
                }
            }
            _ => {}
        }

        // Step 2: check AT-SPI focus BEFORE touching the X11 framebuffer (fails closed if empty/unavailable).
        let atspi = self.computer.inspect_atspi_focus().await;
        if let Err(reason) = Self::guard_frame(&atspi) {
            self.abort_with_block_for(step_session_id, &reason);
            return Err(SkydiveError::Blocked(reason));
        }

        // Step 3: re-verify the exact same session is still active after awaiting AT-SPI.
        let anchor_for_capture = {
            let inner = self.lock_inner();
            if !inner.active || inner.session_id != step_session_id {
                return Err(SkydiveError::NotActive);
            }
            inner.anchor
        };

        // Step 4: re-check brake on the same X11 connection and capture ZPixmap -> compact PNG.
        let capture = tokio::task::spawn_blocking(move || capture_x11_png(anchor_for_capture))
            .await
            .map_err(|e| SkydiveError::Capture(format!("error interno en tarea de captura: {e}")))?;

        let (png_bytes, png_base64, width, height) = match capture {
            Ok(frame) => frame,
            Err(SkydiveError::Blocked(reason)) => {
                self.abort_with_block_for(step_session_id, &reason);
                return Err(SkydiveError::Blocked(reason));
            }
            Err(err) => return Err(err),
        };

        Ok((
            SkydiveFrame {
                png_bytes,
                png_base64,
                width,
                height,
                atspi,
                captured_at: Utc::now().to_rfc3339(),
            },
            step_session_id,
        ))
    }

    /// Runs one safe capture + redacted metadata/LLM step.
    pub async fn step(&self, prompt: Option<&str>) -> Result<SkydiveStepResult, SkydiveError> {
        let (frame, step_session_id) = self.capture_safe_for_session().await?;
        let extra_secrets = self.collect_secrets();

        let redacted_atspi = AtSpiSummary {
            focused_role: SafetyGuard::redact_with_secrets(&frame.atspi.focused_role, &extra_secrets),
            focused_name: SafetyGuard::redact_with_secrets(&frame.atspi.focused_name, &extra_secrets),
            window_title: SafetyGuard::redact_with_secrets(&frame.atspi.window_title, &extra_secrets),
            app_name: SafetyGuard::redact_with_secrets(&frame.atspi.app_name, &extra_secrets),
        };
        let redacted_prompt = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SafetyGuard::redact_with_secrets(s, &extra_secrets));

        let llm_summary = self
            .summarize_with_llm(
                &redacted_atspi,
                frame.width,
                frame.height,
                redacted_prompt.as_deref(),
                &extra_secrets,
            )
            .await;

        let summary = llm_summary.unwrap_or_else(|| {
            deterministic_summary(
                &redacted_atspi,
                frame.width,
                frame.height,
                redacted_prompt.as_deref(),
            )
        });

        self.commit_step_result(step_session_id, &summary)?;

        Ok(SkydiveStepResult {
            summary,
            atspi: redacted_atspi,
            width: frame.width,
            height: frame.height,
            captured_at: frame.captured_at,
            blocked: false,
        })
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, SkydiveInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn abort_with_block_for(&self, step_session_id: u64, reason: &SkydiveBlocked) {
        let mut inner = self.lock_inner();
        if inner.active && inner.session_id == step_session_id {
            inner.active = false;
            inner.anchor = None;
            inner.last_blocked_reason = Some(reason.code().to_string());
        }
    }

    fn commit_step_result(&self, step_session_id: u64, summary: &str) -> Result<(), SkydiveError> {
        let mut inner = self.lock_inner();
        if !inner.active || inner.session_id != step_session_id {
            return Err(SkydiveError::NotActive);
        }
        inner.steps_count = inner.steps_count.saturating_add(1);
        inner.last_summary = Some(summary.to_string());
        Ok(())
    }

    fn collect_secrets(&self) -> Vec<String> {
        self.secrets
            .as_ref()
            .and_then(|s| s.read().ok().map(|guard| guard.all_secret_values()))
            .unwrap_or_default()
    }

    async fn summarize_with_llm(
        &self,
        atspi: &AtSpiSummary,
        width: u32,
        height: u32,
        prompt: Option<&str>,
        extra_secrets: &[String],
    ) -> Option<String> {
        let router = self.router.as_ref()?.read().ok()?.clone();
        if router.configured_providers().is_empty() {
            return None;
        }

        let user_prompt = prompt.unwrap_or("Resume brevemente el contexto actual de la pantalla.");
        let context = format!(
            "Metadatos AT-SPI (sin enviar píxeles crudos):\n- Aplicación: {}\n- Ventana: {}\n- Rol con foco: {}\n- Elemento con foco: {}\n- Frame seguro capturado: {width}x{height} px\n\nSolicitud: {user_prompt}",
            display_or_unknown(&atspi.app_name),
            display_or_unknown(&atspi.window_title),
            display_or_unknown(&atspi.focused_role),
            display_or_unknown(&atspi.focused_name),
        );

        let req = ChatRequest {
            messages: vec![
                ChatMessage {
                    role: Role::System,
                    content: "Eres Alfred en Modo Pantalla en vivo. Responde en español en 1 o 2 frases concisas usando únicamente los metadatos AT-SPI entregados. No inventes contenido visual no descrito.".to_string(),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                },
                ChatMessage {
                    role: Role::User,
                    content: context,
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                },
            ],
            tools: Vec::new(),
            model: None,
            temperature: Some(0.2),
            max_tokens: Some(180),
        };

        let result = tokio::time::timeout(LLM_STEP_TIMEOUT, async {
            let mut stream = router.stream_chat(req).await.ok()?;
            let mut out = String::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(LlmDelta::Text(chunk)) => out.push_str(&chunk),
                    Ok(LlmDelta::Done) => break,
                    Ok(LlmDelta::Error(_)) | Err(_) => break,
                    Ok(LlmDelta::ToolCall(_)) => {}
                }
            }
            Some(out)
        })
        .await
        .ok()
        .flatten()?;

        let trimmed = result.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(SafetyGuard::redact_with_secrets(trimmed, extra_secrets))
    }
}

fn snapshot(inner: &SkydiveInner) -> SkydiveStatus {
    SkydiveStatus {
        active: inner.active,
        last_blocked_reason: inner.last_blocked_reason.clone(),
        steps_count: inner.steps_count,
        last_summary: inner.last_summary.clone(),
    }
}

fn display_or_unknown(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "sin datos"
    } else {
        trimmed
    }
}

fn deterministic_summary(
    atspi: &AtSpiSummary,
    width: u32,
    height: u32,
    prompt: Option<&str>,
) -> String {
    let window = atspi.window_title.trim();
    let app = atspi.app_name.trim();
    let role = atspi.focused_role.trim();
    let name = atspi.focused_name.trim();

    let mut summary = if !window.is_empty() {
        if !app.is_empty() {
            format!("Ventana activa: {window} ({app}) — captura segura {width}×{height} px.")
        } else {
            format!("Ventana activa: {window} — captura segura {width}×{height} px.")
        }
    } else if !app.is_empty() {
        format!("Aplicación activa: {app} — captura segura {width}×{height} px.")
    } else {
        format!("Captura segura lista ({width}×{height} px); AT-SPI sin ventana activa detallada.")
    };

    if !role.is_empty() || !name.is_empty() {
        summary.push_str(&format!(
            " Foco: {} ({}).",
            display_or_unknown(name),
            display_or_unknown(role)
        ));
    }

    if let Some(p) = prompt {
        summary.push_str(&format!(" Consulta: {p}"));
    }

    summary
}

fn probe_x11_brake(
    anchor: Option<(i16, i16)>,
) -> Option<Result<Option<(i16, i16)>, SkydiveError>> {
    // If X11 itself cannot be reached, return None so AT-SPI guard_frame still runs before capture fails.
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
        return Some(Err(SkydiveError::Capture(
            "pantalla X11 no encontrada".to_string(),
        )));
    };
    let esc = match query_escape_pressed(&conn) {
        Ok(pressed) => pressed,
        Err(err) => {
            return Some(Err(SkydiveError::Capture(format!(
                "no se pudo verificar tecla Escape: {err}"
            ))));
        }
    };
    if esc {
        return Some(Err(SkydiveError::Blocked(SkydiveBlocked::EscapePressed)));
    }
    let current = match query_pointer_position(&conn, root) {
        Ok(pos) => pos,
        Err(err) => {
            return Some(Err(SkydiveError::Capture(format!(
                "no se pudo verificar posición del ratón: {err}"
            ))));
        }
    };
    if let Some(a) = anchor {
        if let Err(blocked) = SkydiveSession::check_brake(a, current, false) {
            return Some(Err(SkydiveError::Blocked(blocked)));
        }
    }
    Some(Ok(Some(current)))
}

fn query_pointer_position(conn: &RustConnection, root: u32) -> Result<(i16, i16), NocaError> {
    let reply = conn
        .query_pointer(root)
        .map_err(|e| NocaError::Execution(format!("error enviando query_pointer: {e}")))?
        .reply()
        .map_err(|e| NocaError::Execution(format!("error leyendo query_pointer: {e}")))?;
    Ok((reply.root_x, reply.root_y))
}

fn query_escape_pressed(conn: &RustConnection) -> Result<bool, NocaError> {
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

fn capture_x11_png(
    anchor: Option<(i16, i16)>,
) -> Result<(Vec<u8>, String, u32, u32), SkydiveError> {
    let (conn, screen_num) = x11rb::connect(None)
        .map_err(|e| SkydiveError::Capture(format!("no se pudo conectar a X11: {e}")))?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_num)
        .ok_or_else(|| SkydiveError::Capture("pantalla X11 no encontrada".to_string()))?;
    let root = screen.root;

    // Re-check brake strictly on this exact connection right before touching the framebuffer.
    let esc = query_escape_pressed(&conn).map_err(|err| {
        SkydiveError::Capture(format!(
            "no se pudo verificar tecla Escape antes de capturar: {err}"
        ))
    })?;
    if esc {
        return Err(SkydiveError::Blocked(SkydiveBlocked::EscapePressed));
    }
    let Some(anchor_pos) = anchor else {
        return Err(SkydiveError::Capture(
            "no hay ancla inicial del ratón para verificar el freno de emergencia".to_string(),
        ));
    };
    let curr_pos = query_pointer_position(&conn, root).map_err(|err| {
        SkydiveError::Capture(format!(
            "no se pudo verificar posición del ratón antes de capturar: {err}"
        ))
    })?;
    SkydiveSession::check_brake(anchor_pos, curr_pos, false)?;

    let width = u32::from(screen.width_in_pixels);
    let height = u32::from(screen.height_in_pixels);
    if width == 0 || height == 0 {
        return Err(SkydiveError::Capture("dimensiones X11 inválidas".to_string()));
    }

    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            root,
            0,
            0,
            screen.width_in_pixels,
            screen.height_in_pixels,
            !0,
        )
        .map_err(|e| SkydiveError::Capture(format!("error enviando get_image: {e}")))?
        .reply()
        .map_err(|e| SkydiveError::Capture(format!("error leyendo get_image: {e}")))?;

    let format = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == reply.depth)
        .ok_or_else(|| {
            SkydiveError::Capture(format!("formato ZPixmap no soportado (depth={})", reply.depth))
        })?;

    let visual = find_visual_type(screen, screen.root_visual);
    let (red_mask, green_mask, blue_mask) = match visual {
        Some(v)
            if matches!(
                v.class,
                VisualClass::TRUE_COLOR | VisualClass::DIRECT_COLOR
            ) && v.red_mask != 0
                && v.green_mask != 0
                && v.blue_mask != 0 =>
        {
            (v.red_mask, v.green_mask, v.blue_mask)
        }
        _ => (0x00FF_0000, 0x0000_FF00, 0x0000_00FF),
    };

    let (png_bytes, out_w, out_h) = zpixmap_to_compact_png(
        &reply.data,
        width,
        height,
        format.bits_per_pixel,
        format.scanline_pad,
        setup.image_byte_order == ImageOrder::MSB_FIRST,
        (red_mask, green_mask, blue_mask),
    )?;
    let png_base64 = BASE64_STANDARD.encode(&png_bytes);
    Ok((png_bytes, png_base64, out_w, out_h))
}

fn find_visual_type(
    screen: &x11rb::protocol::xproto::Screen,
    visual_id: u32,
) -> Option<&Visualtype> {
    for depth in &screen.allowed_depths {
        if let Some(v) = depth.visuals.iter().find(|v| v.visual_id == visual_id) {
            return Some(v);
        }
    }
    None
}

pub(crate) fn zpixmap_to_compact_png(
    data: &[u8],
    width: u32,
    height: u32,
    bits_per_pixel: u8,
    scanline_pad: u8,
    msb_first: bool,
    masks: (u32, u32, u32),
) -> Result<(Vec<u8>, u32, u32), SkydiveError> {
    if width == 0 || height == 0 {
        return Err(SkydiveError::Capture("dimensiones de imagen vacías".to_string()));
    }
    let bytes_per_pixel: usize = match bits_per_pixel {
        24 => 3,
        32 => 4,
        other => {
            return Err(SkydiveError::Capture(format!(
                "bits_per_pixel no soportado: {other}"
            )));
        }
    };
    let w = width as usize;
    let h = height as usize;
    let raw_row_bytes = w
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| SkydiveError::Capture("desbordamiento en ancho de imagen".to_string()))?;
    let pad_bytes = usize::from(scanline_pad.max(8) / 8);
    let stride = raw_row_bytes.div_ceil(pad_bytes) * pad_bytes;
    let required = stride
        .checked_mul(h)
        .ok_or_else(|| SkydiveError::Capture("desbordamiento en tamaño de imagen".to_string()))?;
    if data.len() < required {
        return Err(SkydiveError::Capture(format!(
            "buffer ZPixmap truncado: {} < {required}",
            data.len()
        )));
    }

    let (r_mask, g_mask, b_mask) = masks;
    let rgb_len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| SkydiveError::Capture("desbordamiento en buffer RGB".to_string()))?;
    let mut rgb = Vec::with_capacity(rgb_len);

    for y in 0..h {
        let row = &data[y * stride..y * stride + raw_row_bytes];
        for x in 0..w {
            let off = x * bytes_per_pixel;
            let pixel = if bytes_per_pixel == 4 {
                if msb_first {
                    u32::from_be_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]])
                } else {
                    u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]])
                }
            } else if msb_first {
                u32::from_be_bytes([0, row[off], row[off + 1], row[off + 2]])
            } else {
                u32::from_le_bytes([row[off], row[off + 1], row[off + 2], 0])
            };

            rgb.push(extract_channel(pixel, r_mask));
            rgb.push(extract_channel(pixel, g_mask));
            rgb.push(extract_channel(pixel, b_mask));
        }
    }

    let (scaled_rgb, out_w, out_h) = downscale_if_needed(rgb, width, height, MAX_FRAME_WIDTH);
    let png_bytes = encode_rgb_png(&scaled_rgb, out_w, out_h)?;
    Ok((png_bytes, out_w, out_h))
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else {
        ((val * 255) / max_val).min(255) as u8
    }
}

fn downscale_if_needed(rgb: Vec<u8>, width: u32, height: u32, max_width: u32) -> (Vec<u8>, u32, u32) {
    if width <= max_width {
        return (rgb, width, height);
    }
    let mut cur = rgb;
    let mut cw = width;
    let mut ch = height;
    while cw > max_width && cw >= 2 && ch >= 2 {
        let nw = (cw / 2).max(1);
        let nh = (ch / 2).max(1);
        let mut next = Vec::with_capacity((nw * nh * 3) as usize);
        for y in 0..nh {
            for x in 0..nw {
                let mut sums = [0u32; 3];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = (x * 2 + dx).min(cw - 1);
                        let sy = (y * 2 + dy).min(ch - 1);
                        let idx = ((sy * cw + sx) * 3) as usize;
                        sums[0] += u32::from(cur[idx]);
                        sums[1] += u32::from(cur[idx + 1]);
                        sums[2] += u32::from(cur[idx + 2]);
                    }
                }
                next.push((sums[0] / 4) as u8);
                next.push((sums[1] / 4) as u8);
                next.push((sums[2] / 4) as u8);
            }
        }
        cur = next;
        cw = nw;
        ch = nh;
    }
    (cur, cw, ch)
}

fn encode_rgb_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, SkydiveError> {
    let mut buf = Vec::new();
    {
        let mut encoder = Encoder::new(Cursor::new(&mut buf), width, height);
        encoder.set_color(ColorType::Rgb);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| SkydiveError::Encode(e.to_string()))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| SkydiveError::Encode(e.to_string()))?;
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zpixmap_decodes_bgrx_and_downscales_wide_frames() {
        let width = 1600u32;
        let height = 4u32;
        // 32-bit LSB-first BGRX pure red pixel: [0x00, 0x00, 0xFF, 0x00].
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            data.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00]);
        }

        let (png_bytes, out_w, out_h) = zpixmap_to_compact_png(
            &data,
            width,
            height,
            32,
            32,
            false,
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF),
        )
        .expect("encode compact png");

        assert_eq!(out_w, 800);
        assert_eq!(out_h, 2);
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let decoder = png::Decoder::new(Cursor::new(&png_bytes));
        let mut reader = decoder.read_info().expect("read png info");
        let mut out_buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut out_buf).expect("decode frame");
        assert_eq!(info.width, 800);
        assert_eq!(info.height, 2);
        assert_eq!(&out_buf[0..3], &[255, 0, 0]);
    }

    #[test]
    fn guard_frame_fails_closed_on_empty_atspi_summary() {
        assert_eq!(
            SkydiveSession::guard_frame(&AtSpiSummary::default()),
            Err(SkydiveBlocked::AtSpiUnavailable)
        );
        let whitespace = AtSpiSummary {
            focused_role: "   ".to_string(),
            focused_name: "\t".to_string(),
            window_title: "\n".to_string(),
            app_name: " ".to_string(),
        };
        assert_eq!(
            SkydiveSession::guard_frame(&whitespace),
            Err(SkydiveBlocked::AtSpiUnavailable)
        );
    }

    #[test]
    fn stale_session_id_cannot_commit_or_abort_restarted_session() {
        let session = SkydiveSession::new(ComputerController::new());
        session.start_with_anchor(Some((10, 10)));
        let old_id = session.lock_inner().session_id;

        // Simulate stop -> immediate restart while an older step() is still in flight.
        session.stop();
        session.start_with_anchor(Some((20, 20)));
        let new_id = session.lock_inner().session_id;
        assert_ne!(old_id, new_id);

        assert!(matches!(
            session.commit_step_result(old_id, "Resumen obsoleto"),
            Err(SkydiveError::NotActive)
        ));
        session.abort_with_block_for(old_id, &SkydiveBlocked::EscapePressed);

        let status = session.status();
        assert!(status.active);
        assert_eq!(status.steps_count, 0);
        assert_eq!(status.last_summary, None);
        assert_eq!(status.last_blocked_reason, None);

        // Current session commits normally.
        session
            .commit_step_result(new_id, "Resumen vigente")
            .expect("current session should commit");
        let updated = session.status();
        assert_eq!(updated.steps_count, 1);
        assert_eq!(updated.last_summary.as_deref(), Some("Resumen vigente"));
    }
}
