use std::fmt;
use std::sync::Arc;

use alfred_core::{SafetyGuard, SecretStore};
use base64::Engine;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use super::{truncate_utf8_bytes, IntegrationError, HTTP_TIMEOUT};
use crate::services::brain::PendingAction;

const IMAP_HOST: &str = "imap.gmail.com";
const IMAP_PORT: u16 = 993;
const SMTP_HOST: &str = "smtp.gmail.com";
const MAX_RECENT_LIMIT: usize = 25;
const MAX_SUBJECT_CHARS: usize = 256;
const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_IMAP_LITERAL_BYTES: usize = 64 * 1024;
const MAX_IMAP_RESPONSE_LINES: usize = 2000;

/// Summary of a recent Gmail message retrieved strictly in read-only mode (`EXAMINE INBOX`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailSummary {
    pub uid: String,
    pub from: String,
    pub subject: String,
    pub date: String,
}

/// Optional Gmail IMAP (read-only) and SMTP (confirmation-gated) client.
#[derive(Clone)]
pub struct GmailClient {
    address: String,
    app_password: String,
}

impl fmt::Debug for GmailClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GmailClient")
            .field("address", &self.address)
            .field("app_password", &"[REDACTED]")
            .finish()
    }
}

impl GmailClient {
    /// Returns `Some(GmailClient)` only when both `GMAIL_ADDRESS` and `GMAIL_APP_PASSWORD`
    /// are present, non-empty, and pass basic address validation.
    pub fn from_secrets(secrets: &SecretStore) -> Option<Self> {
        let address = secrets.get("GMAIL_ADDRESS")?.trim().to_string();
        let app_password = secrets.get("GMAIL_APP_PASSWORD")?.trim().to_string();
        if address.is_empty() || app_password.is_empty() {
            return None;
        }
        if app_password.contains('\r') || app_password.contains('\n') || app_password.contains('\0')
        {
            return None;
        }
        validate_single_email(&address).ok()?;
        Some(Self {
            address,
            app_password,
        })
    }

    /// Returns the configured Gmail address.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Lists the most recent messages from `INBOX` over IMAP TLS (`imap.gmail.com:993`)
    /// using strictly read-only `EXAMINE INBOX` and `BODY.PEEK`.
    pub async fn list_recent(&self, limit: usize) -> Result<Vec<EmailSummary>, IntegrationError> {
        let clamped = limit.clamp(1, MAX_RECENT_LIMIT);
        tokio::time::timeout(HTTP_TIMEOUT, self.fetch_recent_imap(clamped))
            .await
            .map_err(|_| IntegrationError::Timeout(HTTP_TIMEOUT.as_secs()))?
    }

    async fn fetch_recent_imap(&self, limit: usize) -> Result<Vec<EmailSummary>, IntegrationError> {
        ensure_crypto_provider();
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| IntegrationError::Protocol(format!("TLS config error: {e}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT))
            .await
            .map_err(|e| IntegrationError::Protocol(format!("No se pudo conectar a IMAP: {e}")))?;
        let server_name = ServerName::try_from(IMAP_HOST)
            .map_err(|_| IntegrationError::Protocol("IMAP server name inválido".to_string()))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| IntegrationError::Protocol(format!("Error TLS con IMAP: {e}")))?;

        let mut reader = BufReader::new(tls);

        // Read greeting line.
        let mut greeting = String::new();
        let n = reader
            .read_line(&mut greeting)
            .await
            .map_err(|e| IntegrationError::Protocol(format!("Error leyendo saludo IMAP: {e}")))?;
        if n == 0 || !greeting.starts_with("* OK") {
            return Err(IntegrationError::Protocol(
                "Saludo IMAP inesperado.".to_string(),
            ));
        }

        // Authenticate using IMAP quoted strings (rejects CRLF/NUL and escapes `\` and `"`).
        let user_q = imap_quoted(&self.address)?;
        let pass_q = imap_quoted(&self.app_password)?;
        send_imap_command(&mut reader, &format!("A001 LOGIN {user_q} {pass_q}\r\n")).await?;
        let (login_status, _lines) = read_imap_tagged(&mut reader, "A001").await?;
        if !login_status.starts_with("OK") {
            return Err(IntegrationError::Protocol(
                "Autenticación IMAP rechazada. Verifica GMAIL_ADDRESS y GMAIL_APP_PASSWORD."
                    .to_string(),
            ));
        }

        // Strictly read-only mailbox inspection.
        send_imap_command(&mut reader, "A002 EXAMINE INBOX\r\n").await?;
        let (examine_status, examine_lines) = read_imap_tagged(&mut reader, "A002").await?;
        if !examine_status.starts_with("OK") {
            let _ = send_imap_command(&mut reader, "A003 LOGOUT\r\n").await;
            return Err(IntegrationError::Protocol(
                "No se pudo abrir INBOX en modo solo lectura.".to_string(),
            ));
        }

        let exists = examine_lines
            .iter()
            .find_map(|ln| parse_imap_exists(ln))
            .unwrap_or(0);
        if exists == 0 {
            let _ = send_imap_command(&mut reader, "A003 LOGOUT\r\n").await;
            return Ok(Vec::new());
        }

        let start = exists.saturating_sub(limit.saturating_sub(1)).max(1);
        let fetch_cmd = format!(
            "A003 FETCH {start}:{exists} (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])\r\n"
        );
        send_imap_command(&mut reader, &fetch_cmd).await?;
        let (fetch_status, mut summaries) =
            read_imap_fetch_summaries(&mut reader, "A003", &self.app_password).await?;

        let _ = send_imap_command(&mut reader, "A004 LOGOUT\r\n").await;
        if !fetch_status.starts_with("OK") {
            return Err(IntegrationError::Protocol(
                "No se pudieron leer encabezados recientes de Gmail.".to_string(),
            ));
        }

        summaries.reverse();
        Ok(summaries)
    }

    /// Validates an outgoing email and ALWAYS returns a [`PendingAction`] for `ConfirmationGate`.
    /// Never connects to the network.
    pub fn prepare_send(
        &self,
        to: &str,
        subject: &str,
        body: &str,
    ) -> Result<PendingAction, IntegrationError> {
        self.prepare_send_with_secrets(to, subject, body, &[])
    }

    /// Validates an outgoing email and redacts both built-in patterns and `extra_secrets`
    /// from the confirmation preview description. Never connects to the network.
    pub fn prepare_send_with_secrets(
        &self,
        to: &str,
        subject: &str,
        body: &str,
        extra_secrets: &[String],
    ) -> Result<PendingAction, IntegrationError> {
        let from_clean = validate_single_email(&self.address)?;
        let to_clean = validate_single_email(to)?;
        let subject_clean = validate_subject(subject)?;
        let body_clean = validate_body(body)?;

        let mut all_secrets = extra_secrets.to_vec();
        all_secrets.push(self.app_password.clone());

        // Redact the full fields BEFORE truncating so secrets straddling the preview
        // boundary are completely redacted instead of sliced in half.
        let safe_to = SafetyGuard::redact_with_secrets(&to_clean, &all_secrets);
        let safe_subject = SafetyGuard::redact_with_secrets(&subject_clean, &all_secrets);
        let redacted_body = SafetyGuard::redact_with_secrets(&body_clean, &all_secrets);
        let preview_body = truncate_preview_preserving_redaction(&redacted_body, 180);
        let omitted_bytes = redacted_body.len().saturating_sub(preview_body.len());
        let suffix = if omitted_bytes > 0 {
            format!(
                "... (+{omitted_bytes} bytes adicionales omitidos en vista previa; total cuerpo: {} bytes)",
                body_clean.len()
            )
        } else {
            String::new()
        };
        let redacted_desc = format!(
            "Enviar correo a {safe_to} — Asunto: \"{safe_subject}\"\nVista previa: {preview_body}{suffix}"
        );

        Ok(PendingAction::new(
            "gmail_send",
            redacted_desc,
            json!({
                "from": from_clean,
                "to": to_clean,
                "subject": subject_clean,
                "body": body_clean,
            }),
        ))
    }

    /// Executes an already-approved `"gmail_send"` [`PendingAction`] over SMTP TLS (`rustls`).
    pub async fn execute_approved_send(
        &self,
        action: &PendingAction,
    ) -> Result<String, IntegrationError> {
        if action.kind != "gmail_send" {
            return Err(IntegrationError::InvalidAction(format!(
                "expected action kind `gmail_send`, got `{}`",
                action.kind
            )));
        }
        let from_clean = validate_single_email(&self.address)?;
        let to_raw = action
            .payload
            .get("to")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let subject_raw = action
            .payload
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let body_raw = action
            .payload
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default();

        let to_clean = validate_single_email(to_raw)?;
        let subject_clean = validate_subject(subject_raw)?;
        let body_clean = validate_body(body_raw)?;

        let from_mbox = from_clean
            .parse()
            .map_err(|_| IntegrationError::InvalidInput("GMAIL_ADDRESS inválido".to_string()))?;
        let to_mbox = to_clean
            .parse()
            .map_err(|_| IntegrationError::InvalidInput("destinatario inválido".to_string()))?;

        let email = Message::builder()
            .from(from_mbox)
            .to(to_mbox)
            .subject(&subject_clean)
            .header(ContentType::TEXT_PLAIN)
            .body(body_clean)
            .map_err(|e| IntegrationError::Protocol(format!("error construyendo correo: {e}")))?;

        ensure_crypto_provider();
        let creds = Credentials::new(from_clean, self.app_password.clone());
        let mailer: AsyncSmtpTransport<Tokio1Executor> =
            AsyncSmtpTransport::<Tokio1Executor>::relay(SMTP_HOST)
                .map_err(|e| IntegrationError::Protocol(format!("error SMTP TLS: {e}")))?
                .credentials(creds)
                .timeout(Some(HTTP_TIMEOUT))
                .build();

        mailer
            .send(email)
            .await
            .map_err(|e| {
                IntegrationError::Protocol(format!(
                    "error enviando correo SMTP: {}",
                    SafetyGuard::redact_with_secrets(
                        &e.to_string(),
                        std::slice::from_ref(&self.app_password),
                    )
                ))
            })?;

        let summary = format!("Correo enviado a {to_clean} con asunto \"{subject_clean}\".");
        Ok(SafetyGuard::redact_with_secrets(
            &summary,
            std::slice::from_ref(&self.app_password),
        ))
    }
}

fn truncate_preview_preserving_redaction(redacted: &str, max_bytes: usize) -> String {
    let (mut preview, truncated) = truncate_utf8_bytes(redacted, max_bytes);
    if !truncated {
        return preview;
    }
    if let Some(open) = preview.rfind('[') {
        if !preview[open..].contains(']') && redacted[open..].starts_with("[REDACTED") {
            if let Some(rel_close) = redacted[open..].find(']') {
                let end = open + rel_close + 1;
                if end <= redacted.len() && end - open <= 32 {
                    preview = redacted[..end].to_string();
                } else {
                    preview.truncate(open);
                }
            } else {
                preview.truncate(open);
            }
        }
    }
    preview
}

fn ensure_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

fn validate_single_email(raw: &str) -> Result<String, IntegrationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\r', '\n', '\0', ',', ';', '<', '>', '"'])
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(IntegrationError::InvalidInput(
            "Correo electrónico inválido; se requiere una sola dirección limpia.".to_string(),
        ));
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err(IntegrationError::InvalidInput(
            "Correo electrónico inválido (falta `@`).".to_string(),
        ));
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') || !domain.contains('.') {
        return Err(IntegrationError::InvalidInput(
            "Correo electrónico inválido.".to_string(),
        ));
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return Err(IntegrationError::InvalidInput(
            "Dominio de correo inválido.".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_subject(raw: &str) -> Result<String, IntegrationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IntegrationError::InvalidInput(
            "El asunto del correo no puede estar vacío.".to_string(),
        ));
    }
    if trimmed.contains(['\r', '\n', '\0']) {
        return Err(IntegrationError::InvalidInput(
            "El asunto no puede contener saltos de línea ni caracteres nulos.".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_SUBJECT_CHARS {
        return Err(IntegrationError::InvalidInput(format!(
            "El asunto excede el máximo de {MAX_SUBJECT_CHARS} caracteres."
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_body(raw: &str) -> Result<String, IntegrationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IntegrationError::InvalidInput(
            "El cuerpo del correo no puede estar vacío.".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(IntegrationError::InvalidInput(
            "El cuerpo del correo contiene caracteres nulos.".to_string(),
        ));
    }
    if trimmed.len() > MAX_BODY_BYTES {
        return Err(IntegrationError::InvalidInput(format!(
            "El cuerpo del correo excede el máximo de {MAX_BODY_BYTES} bytes."
        )));
    }
    Ok(trimmed.to_string())
}

fn imap_quoted(val: &str) -> Result<String, IntegrationError> {
    if val.contains(['\r', '\n', '\0']) {
        return Err(IntegrationError::InvalidInput(
            "Credencial IMAP contiene caracteres de control inválidos.".to_string(),
        ));
    }
    let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

async fn send_imap_command<S>(reader: &mut BufReader<S>, cmd: &str) -> Result<(), IntegrationError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    reader
        .get_mut()
        .write_all(cmd.as_bytes())
        .await
        .map_err(|e| IntegrationError::Protocol(format!("error escribiendo comando IMAP: {e}")))?;
    reader
        .get_mut()
        .flush()
        .await
        .map_err(|e| IntegrationError::Protocol(format!("error enviando comando IMAP: {e}")))?;
    Ok(())
}

async fn read_imap_tagged<S>(
    reader: &mut BufReader<S>,
    tag: &str,
) -> Result<(String, Vec<String>), IntegrationError>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let prefix = format!("{tag} ");
    let mut lines = Vec::new();
    for _ in 0..MAX_IMAP_RESPONSE_LINES {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| IntegrationError::Protocol(format!("error leyendo IMAP: {e}")))?;
        if n == 0 {
            return Err(IntegrationError::Protocol(
                "Conexión IMAP cerrada antes de tiempo.".to_string(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            return Ok((rest.to_string(), lines));
        }
        lines.push(trimmed);
    }
    Err(IntegrationError::Protocol(
        "Respuesta IMAP demasiado extensa.".to_string(),
    ))
}

async fn read_imap_fetch_summaries<S>(
    reader: &mut BufReader<S>,
    tag: &str,
    app_password: &str,
) -> Result<(String, Vec<EmailSummary>), IntegrationError>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let prefix = format!("{tag} ");
    let mut summaries = Vec::new();
    let secret_slice = [app_password.to_string()];

    for _ in 0..MAX_IMAP_RESPONSE_LINES {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| IntegrationError::Protocol(format!("error leyendo FETCH IMAP: {e}")))?;
        if n == 0 {
            return Err(IntegrationError::Protocol(
                "Conexión IMAP cerrada durante FETCH.".to_string(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            return Ok((rest.to_string(), summaries));
        }
        if !trimmed.starts_with("* ") || !trimmed.to_ascii_uppercase().contains("FETCH") {
            continue;
        }

        let mut uid = parse_imap_uid(trimmed).unwrap_or_default();
        let literal_len = parse_imap_literal_len(trimmed);
        let mut raw_headers = String::new();
        if let Some(len) = literal_len {
            let safe_len = len.min(MAX_IMAP_LITERAL_BYTES);
            let mut buf = vec![0u8; safe_len];
            reader
                .read_exact(&mut buf)
                .await
                .map_err(|e| IntegrationError::Protocol(format!("error leyendo literal IMAP: {e}")))?;
            if len > safe_len {
                let mut discard = len - safe_len;
                let mut scratch = [0u8; 4096];
                while discard > 0 {
                    let take = discard.min(scratch.len());
                    reader.read_exact(&mut scratch[..take]).await.map_err(|e| {
                        IntegrationError::Protocol(format!("error drenando literal IMAP: {e}"))
                    })?;
                    discard -= take;
                }
            }
            raw_headers = String::from_utf8_lossy(&buf).into_owned();
            // Consume closing line (usually `)\r\n`, occasionally carrying trailing `UID`).
            let mut tail = String::new();
            let _ = reader.read_line(&mut tail).await;
            if uid.is_empty() {
                uid = parse_imap_uid(&tail).unwrap_or_default();
            }
        }

        let (from, subject, date) = parse_email_headers(&raw_headers);
        summaries.push(EmailSummary {
            uid,
            from: SafetyGuard::redact_with_secrets(&from, &secret_slice),
            subject: SafetyGuard::redact_with_secrets(&subject, &secret_slice),
            date: SafetyGuard::redact_with_secrets(&date, &secret_slice),
        });
    }

    Err(IntegrationError::Protocol(
        "Respuesta FETCH IMAP demasiado extensa.".to_string(),
    ))
}

fn parse_imap_exists(line: &str) -> Option<usize> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() == 3 && parts[0] == "*" && parts[2].eq_ignore_ascii_case("EXISTS") {
        parts[1].parse::<usize>().ok()
    } else {
        None
    }
}

fn parse_imap_uid(line: &str) -> Option<String> {
    let upper = line.to_ascii_uppercase();
    let idx = upper.find("UID ")?;
    let rest = &line[idx + 4..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

fn parse_imap_literal_len(line: &str) -> Option<usize> {
    let end = line.rfind('}')?;
    let start = line[..end].rfind('{')?;
    line[start + 1..end].parse::<usize>().ok()
}

fn parse_email_headers(raw: &str) -> (String, String, String) {
    let mut unfolded: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !unfolded.is_empty() {
            if let Some(last) = unfolded.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else if !line.trim().is_empty() {
            unfolded.push(line.to_string());
        }
    }

    let mut from = String::new();
    let mut subject = String::new();
    let mut date = String::new();
    for line in unfolded {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "from" => from = decode_mime_words(val),
                "subject" => subject = decode_mime_words(val),
                "date" => date = val.to_string(),
                _ => {}
            }
        }
    }
    (from, subject, date)
}

fn decode_mime_words(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after[..end];
        let parts: Vec<&str> = token.splitn(3, '?').collect();
        if parts.len() == 3 {
            let enc = parts[1].to_ascii_uppercase();
            let payload = parts[2];
            if enc == "B" {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(payload) {
                    out.push_str(&String::from_utf8_lossy(&bytes));
                    rest = &after[end + 2..];
                    continue;
                }
            } else if enc == "Q" {
                out.push_str(&decode_q_word(payload));
                rest = &after[end + 2..];
                continue;
            }
        }
        out.push_str("=?");
        out.push_str(token);
        out.push_str("?=");
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn decode_q_word(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'_' => {
                bytes.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < raw.len() => {
                if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex, 16) {
                        bytes.push(val);
                        i += 3;
                        continue;
                    }
                }
                bytes.push(b'=');
                i += 1;
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
