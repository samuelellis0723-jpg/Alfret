use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

/// Default Spanish neural voice (clean, zero robotic FX).
pub const VOICE_ES: &str = "es-MX-JorgeNeural";

/// Default English neural voice (clean, zero robotic FX).
pub const VOICE_EN: &str = "en-US-AndrewNeural";

/// Maximum text length (in Unicode scalar values) eligible for NVMe MP3 caching.
pub const MAX_CACHEABLE_CHARS: usize = 240;

const EDGE_WSS_BASE: &str =
    "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
const EDGE_TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const EDGE_CHROMIUM_FULL_VERSION: &str = "143.0.3650.75";
const EDGE_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
const WIN_EPOCH_SECS: u64 = 11_644_473_600;
const S_TO_100NS_TICKS: u64 = 10_000_000;
const GEC_WINDOW_SECS: u64 = 300;
const WS_TIMEOUT: Duration = Duration::from_secs(20);

const ES_STOPWORDS: &[&str] = &[
    "el", "la", "los", "las", "un", "una", "unos", "unas", "de", "del", "en", "y", "o", "que",
    "qué", "es", "son", "está", "están", "para", "por", "con", "sin", "sobre", "como", "cómo",
    "pero", "todo", "toda", "todos", "todas", "muy", "más", "sí", "hola", "señor", "señora",
    "gracias", "buen", "buenos", "buenas", "día", "días", "orden", "sistema", "sistemas", "listo",
    "listos", "puedo", "puedes", "puede", "quiero", "necesito", "dónde", "cuándo", "este", "esta",
    "estos", "estas", "aquí", "ahora", "bien", "tus", "mis", "sus",
];

const EN_STOPWORDS: &[&str] = &[
    "the", "an", "is", "are", "was", "were", "be", "been", "being", "have", "has", "had", "do",
    "does", "did", "will", "would", "shall", "should", "can", "could", "may", "might", "must",
    "of", "to", "in", "for", "on", "with", "at", "by", "from", "and", "or", "but", "not", "this",
    "that", "these", "those", "hello", "hi", "hey", "sir", "madam", "ready", "systems", "system",
    "please", "thanks", "thank", "good", "morning", "evening", "night", "how", "what", "where",
    "when", "why", "you", "your", "my", "our", "all", "order", "here", "now", "well",
];

/// Errors returned by [`TtsEngine`].
#[derive(Debug, Error)]
pub enum TtsError {
    #[error("TTS input text is empty")]
    EmptyText,
    #[error("failed to construct Edge TTS request: {0}")]
    RequestBuild(String),
    #[error("Edge TTS WebSocket error: {0}")]
    WebSocket(String),
    #[error("Edge TTS connection timed out")]
    Timeout,
    #[error("Edge TTS returned no audio bytes")]
    EmptyAudio,
    #[error("TTS cache I/O error: {0}")]
    CacheIo(#[from] std::io::Error),
}

/// Native 100% Rust Edge TTS engine with bilingual ES/EN voice selection and NVMe disk cache.
#[derive(Debug, Clone)]
pub struct TtsEngine {
    cache_dir: PathBuf,
}

impl TtsEngine {
    /// Creates a new [`TtsEngine`] storing short-phrase MP3 cache entries in `cache_dir`.
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
        }
    }

    /// Selects a voice respecting non-empty overrides, otherwise auto-detecting ES vs EN.
    pub fn pick_voice(&self, text: &str, voice_override: Option<&str>) -> String {
        if let Some(ov) = voice_override.map(str::trim).filter(|s| !s.is_empty()) {
            return ov.to_string();
        }

        let mut es_score: usize = 0;
        let mut en_score: usize = 0;

        if text
            .chars()
            .any(|c| matches!(c, 'á' | 'é' | 'í' | 'ó' | 'ú' | 'ü' | 'ñ' | '¿' | '¡' | 'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Ü' | 'Ñ'))
        {
            es_score += 3;
        }

        for token in text.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()) {
            let lower = token.to_lowercase();
            if ES_STOPWORDS.contains(&lower.as_str()) {
                es_score += 1;
            }
            if EN_STOPWORDS.contains(&lower.as_str()) {
                en_score += 1;
            }
        }

        if en_score > es_score {
            VOICE_EN.to_string()
        } else {
            VOICE_ES.to_string()
        }
    }

    /// Deterministic SHA-256 hex cache key derived from `(voice, text)`.
    pub fn cache_key(voice: &str, text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(voice.as_bytes());
        hasher.update([0u8]);
        hasher.update(text.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Full filesystem path of the cached MP3 file for `(voice, text)`.
    pub fn cache_path(&self, voice: &str, text: &str) -> PathBuf {
        self.cache_dir
            .join(format!("{}.mp3", Self::cache_key(voice, text)))
    }

    /// Synthesizes clean MP3 audio via Edge TTS WebSocket or serves it directly from NVMe cache.
    ///
    /// Returns `(mp3_bytes, chosen_voice, cache_hit)`.
    pub async fn synthesize_mp3(
        &self,
        text: &str,
        voice_override: Option<&str>,
    ) -> Result<(Vec<u8>, String, bool), TtsError> {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let gec = compute_sec_ms_gec(unix_secs);
        let conn_id = Uuid::new_v4().simple().to_string();
        let url = format!(
            "{EDGE_WSS_BASE}?TrustedClientToken={EDGE_TRUSTED_CLIENT_TOKEN}&Sec-MS-GEC={gec}&Sec-MS-GEC-Version=1-{EDGE_CHROMIUM_FULL_VERSION}&ConnectionId={conn_id}"
        );
        self.synthesize_mp3_via_url(text, voice_override, &url)
            .await
    }

    pub(crate) async fn synthesize_mp3_via_url(
        &self,
        text: &str,
        voice_override: Option<&str>,
        ws_url: &str,
    ) -> Result<(Vec<u8>, String, bool), TtsError> {
        let normalized = text.trim();
        if normalized.is_empty() {
            return Err(TtsError::EmptyText);
        }

        let voice = self.pick_voice(normalized, voice_override);
        let cacheable = normalized.chars().count() <= MAX_CACHEABLE_CHARS;
        let path = self.cache_path(&voice, normalized);

        if cacheable && path.is_file() {
            let cached = fs::read(&path)?;
            if !cached.is_empty() {
                return Ok((cached, voice, true));
            }
        }

        let mp3 = tokio::time::timeout(WS_TIMEOUT, synthesize_edge_ws(normalized, &voice, ws_url))
            .await
            .map_err(|_| TtsError::Timeout)??;

        if cacheable {
            write_cache_atomic(&path, &mp3)?;
        }

        Ok((mp3, voice, false))
    }
}

/// Computes the Edge TTS `Sec-MS-GEC` SHA-256 uppercase token on 5-minute quantized Windows ticks.
pub fn compute_sec_ms_gec(unix_secs: u64) -> String {
    let mut ticks = unix_secs.saturating_add(WIN_EPOCH_SECS);
    ticks -= ticks % GEC_WINDOW_SECS;
    let win_ticks_100ns = u128::from(ticks) * u128::from(S_TO_100NS_TICKS);
    let payload = format!("{win_ticks_100ns}{EDGE_TRUSTED_CLIENT_TOKEN}");
    hex::encode_upper(Sha256::digest(payload.as_bytes()))
}

/// Builds clean SSML with strict XML escaping and neutral natural prosody (`+0%`, `+0Hz`).
pub fn build_ssml(text: &str, voice: &str) -> String {
    let lang = xml_lang_from_voice(voice);
    let escaped_voice = escape_xml(voice);
    let escaped_text = escape_xml(text);
    format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{lang}'><voice name='{escaped_voice}'><prosody pitch='+0Hz' rate='+0%' volume='+0%'>{escaped_text}</prosody></voice></speak>"
    )
}

fn xml_lang_from_voice(voice: &str) -> String {
    let mut parts = voice.split('-');
    match (parts.next(), parts.next()) {
        (Some(lang), Some(region)) if !lang.is_empty() && !region.is_empty() => {
            escape_xml(&format!("{lang}-{region}"))
        }
        _ => "es-MX".to_string(),
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

async fn synthesize_edge_ws(text: &str, voice: &str, ws_url: &str) -> Result<Vec<u8>, TtsError> {
    let req_id = Uuid::new_v4().simple().to_string();

    let mut request = ws_url
        .into_client_request()
        .map_err(|e| TtsError::RequestBuild(e.to_string()))?;

    let muid = Uuid::new_v4().simple().to_string().to_uppercase();
    let headers = request.headers_mut();
    headers.insert("Pragma", HeaderValue::from_static("no-cache"));
    headers.insert("Cache-Control", HeaderValue::from_static("no-cache"));
    headers.insert(
        "Origin",
        HeaderValue::from_static("chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold"),
    );
    headers.insert("User-Agent", HeaderValue::from_static(EDGE_USER_AGENT));
    headers.insert(
        "Accept-Encoding",
        HeaderValue::from_static("gzip, deflate, br"),
    );
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    if let Ok(cookie_val) = HeaderValue::from_str(&format!("muid={muid};")) {
        headers.insert("Cookie", cookie_val);
    }

    let (mut ws, _) = connect_async(request)
        .await
        .map_err(|e| TtsError::WebSocket(e.to_string()))?;

    let timestamp = Utc::now()
        .format("%a %b %d %Y %H:%M:%S GMT+0000 (Coordinated Universal Time)")
        .to_string();

    let speech_config = format!(
        "X-Timestamp:{timestamp}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n\
         {{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"audio-24khz-48kbitrate-mono-mp3\"}}}}}}}}\r\n"
    );
    ws.send(Message::Text(speech_config.into()))
        .await
        .map_err(|e| TtsError::WebSocket(e.to_string()))?;

    let ssml = build_ssml(text, voice);
    let ssml_msg = format!(
        "X-RequestId:{req_id}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{timestamp}Z\r\nPath:ssml\r\n\r\n{ssml}"
    );
    ws.send(Message::Text(ssml_msg.into()))
        .await
        .map_err(|e| TtsError::WebSocket(e.to_string()))?;

    let mut audio_bytes = Vec::new();
    let mut saw_turn_end = false;
    while let Some(frame) = ws.next().await {
        let msg = frame.map_err(|e| TtsError::WebSocket(e.to_string()))?;
        match msg {
            Message::Binary(data) => {
                if data.len() < 2 {
                    continue;
                }
                let hdr_len = u16::from_be_bytes([data[0], data[1]]) as usize;
                let audio_start = 2 + hdr_len;
                if data.len() < audio_start {
                    continue;
                }
                let header = std::str::from_utf8(&data[2..audio_start]).unwrap_or_default();
                if header.contains("Path:audio") {
                    audio_bytes.extend_from_slice(&data[audio_start..]);
                }
            }
            Message::Text(txt) => {
                if txt.contains("Path:turn.end") {
                    saw_turn_end = true;
                    break;
                }
            }
            Message::Ping(payload) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    let _ = ws.close(None).await;

    if !saw_turn_end {
        return Err(TtsError::WebSocket(
            "Edge TTS stream closed before Path:turn.end".to_string(),
        ));
    }

    if audio_bytes.is_empty() {
        return Err(TtsError::EmptyAudio);
    }

    Ok(audio_bytes)
}

fn write_cache_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cache.mp3");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}.{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);

    let result = (|| -> Result<(), std::io::Error> {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        #[cfg(unix)]
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;

        fs::rename(&tmp_path, path)?;

        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;

        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn build_audio_binary_frame(payload: &[u8]) -> Vec<u8> {
        let header = b"X-RequestId:test\r\nContent-Type:audio/mpeg\r\nPath:audio\r\n";
        let hdr_len = (header.len() as u16).to_be_bytes();
        let mut frame = Vec::with_capacity(2 + header.len() + payload.len());
        frame.extend_from_slice(&hdr_len);
        frame.extend_from_slice(header);
        frame.extend_from_slice(payload);
        frame
    }

    async fn spawn_mock_edge_ws(send_turn_end: bool, audio_chunk: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // Consume speech.config and ssml text messages.
            let _ = ws.next().await;
            let _ = ws.next().await;
            let frame = build_audio_binary_frame(&audio_chunk);
            ws.send(Message::Binary(frame.into())).await.unwrap();
            if send_turn_end {
                ws.send(Message::Text("Path:turn.end\r\n\r\n".into()))
                    .await
                    .unwrap();
            }
            let _ = ws.close(None).await;
        });
        format!("ws://{addr}/edge")
    }

    #[tokio::test]
    async fn edge_ws_rejects_truncated_stream_without_turn_end_and_does_not_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let tts = TtsEngine::new(dir.path());
        let text = "Hola señor, prueba truncada.";
        let voice = tts.pick_voice(text, None);
        let cache_path = tts.cache_path(&voice, text);

        let url = spawn_mock_edge_ws(false, b"PARTIAL_MP3".to_vec()).await;
        let err = tts
            .synthesize_mp3_via_url(text, None, &url)
            .await
            .unwrap_err();
        assert!(matches!(err, TtsError::WebSocket(_)), "got {err:?}");
        assert!(!cache_path.exists(), "truncated audio must not be cached");

        let ok_url = spawn_mock_edge_ws(true, b"COMPLETE_MP3".to_vec()).await;
        let (bytes, chosen, hit) = tts.synthesize_mp3_via_url(text, None, &ok_url).await.unwrap();
        assert!(!hit);
        assert_eq!(chosen, VOICE_ES);
        assert_eq!(bytes, b"COMPLETE_MP3");
        assert!(cache_path.exists(), "complete audio must be cached");
    }
}
