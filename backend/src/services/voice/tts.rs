use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use hound::{SampleFormat, WavSpec, WavWriter};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// Default Spanish Kokoro voice (male, crisp and natural).
pub const VOICE_ES: &str = "em_alex";

/// Default British English Kokoro voice (male, Alfred-style butler cadence).
pub const VOICE_EN: &str = "bm_george";

/// Output sample rate emitted by Kokoro-82M v1.0.
pub const KOKORO_SAMPLE_RATE: u32 = 24_000;

/// Default Spanish Piper VITS voice (fast local offline).
pub const PIPER_VOICE_ES: &str = "es_MX-ald-medium";

/// Default British English Piper VITS voice (fast local offline).
pub const PIPER_VOICE_EN: &str = "en_GB-alan-medium";

/// Output sample rate emitted by medium Piper VITS voices.
pub const PIPER_SAMPLE_RATE: u32 = 22_050;

/// Maximum text length (in Unicode scalar values) eligible for NVMe WAV caching.
pub const MAX_CACHEABLE_CHARS: usize = 240;

/// Hard maximum phoneme token count supported by Kokoro-82M v1.0 style tables.
pub const MAX_PHONEME_TOKENS: usize = 510;

const MAX_CHUNK_TOKENS: usize = 400;
const STYLE_DIM: usize = 256;
const MAX_STYLE_ROWS: usize = MAX_PHONEME_TOKENS;
const EXPECTED_VOICE_BYTES: usize = MAX_STYLE_ROWS * STYLE_DIM * std::mem::size_of::<f32>();
const INTER_CHUNK_SILENCE_SAMPLES: usize = (KOKORO_SAMPLE_RATE as usize) * 180 / 1000;
const MAX_VOICE_NAME_LEN: usize = 64;
const ONNX_INTRA_THREADS: usize = 4;
const ONNX_INTER_THREADS: usize = 1;

const KOKORO_ENGINE_NAME: &str = "kokoro-82m-int8";
const KOKORO_DIR_NAME: &str = "kokoro";
const KOKORO_MODEL_FILE: &str = "kokoro-v1.0.int8.onnx";
const KOKORO_VOICES_DIR: &str = "voices";
const PIPER_ENGINE_NAME: &str = "piper-vits";
const PIPER_DIR_NAME: &str = "piper";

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

/// Installation status of the local Kokoro-82M int8 ONNX TTS engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TtsStatus {
    pub engine: String,
    pub kokoro_dir: PathBuf,
    pub model_path: PathBuf,
    pub model_installed: bool,
    pub voices_installed: Vec<String>,
    pub ready: bool,
}

/// Errors returned by [`TtsEngine`].
#[derive(Debug, Error)]
pub enum TtsError {
    #[error("TTS input text is empty")]
    EmptyText,
    #[error("invalid voice name: {0}")]
    InvalidVoice(String),
    #[error("Kokoro TTS model or voice not installed at `{}`", path.display())]
    ModelNotInstalled { path: PathBuf },
    #[error("phonemizer error: {0}")]
    Phonemizer(String),
    #[error("Kokoro inference error: {0}")]
    Inference(String),
    #[error("blocking TTS task failed: {0}")]
    TaskJoin(String),
    #[error("TTS cache I/O error: {0}")]
    CacheIo(#[from] std::io::Error),
}

type VoiceCache = Arc<Mutex<HashMap<String, Arc<Vec<f32>>>>>;

#[derive(Debug, Clone, Deserialize)]
struct PiperAudioConfig {
    sample_rate: u32,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct PiperEspeakConfig {
    #[serde(default)]
    voice: String,
}

fn default_noise_scale() -> f32 {
    0.667
}

fn default_length_scale() -> f32 {
    1.0
}

fn default_noise_w() -> f32 {
    0.8
}

#[derive(Debug, Clone, Deserialize)]
struct PiperInferenceConfig {
    #[serde(default = "default_noise_scale")]
    noise_scale: f32,
    #[serde(default = "default_length_scale")]
    length_scale: f32,
    #[serde(default = "default_noise_w")]
    noise_w: f32,
}

#[derive(Debug, Clone, Deserialize)]
struct PiperConfig {
    audio: PiperAudioConfig,
    #[serde(default)]
    espeak: PiperEspeakConfig,
    inference: PiperInferenceConfig,
    phoneme_id_map: HashMap<String, Vec<i64>>,
}

struct PiperVoiceState {
    session: Session,
    config: PiperConfig,
}

type PiperCache = Arc<Mutex<HashMap<String, Arc<Mutex<PiperVoiceState>>>>>;

fn use_kokoro_env() -> bool {
    std::env::var("ALFRED_TTS_ENGINE")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("kokoro"))
}

/// Local 100% offline Rust TTS engine powered by Piper VITS ONNX (fast default)
/// with Kokoro-82M int8 ONNX fallback + espeak-ng.
#[derive(Clone)]
pub struct TtsEngine {
    kokoro_dir: PathBuf,
    model_path: PathBuf,
    voices_dir: PathBuf,
    piper_dir: PathBuf,
    cache_dir: PathBuf,
    session: Arc<Mutex<Option<Session>>>,
    voices_cache: VoiceCache,
    piper_sessions: PiperCache,
}

impl TtsEngine {
    /// Creates a new [`TtsEngine`] resolving Piper/Kokoro models beneath `models_dir`
    /// and storing short-phrase WAV cache entries in `cache_dir`.
    pub fn new(models_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Self {
        let base_models = models_dir.into();
        let kokoro_dir = base_models.join(KOKORO_DIR_NAME);
        let model_path = kokoro_dir.join(KOKORO_MODEL_FILE);
        let voices_dir = kokoro_dir.join(KOKORO_VOICES_DIR);
        let piper_dir = base_models.join(PIPER_DIR_NAME);
        Self {
            kokoro_dir,
            model_path,
            voices_dir,
            piper_dir,
            cache_dir: cache_dir.into(),
            session: Arc::new(Mutex::new(None)),
            voices_cache: Arc::new(Mutex::new(HashMap::new())),
            piper_sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn piper_voice_files_exist(&self, voice: &str) -> bool {
        self.piper_dir.join(format!("{voice}.onnx")).is_file()
            && self.piper_dir.join(format!("{voice}.onnx.json")).is_file()
    }

    fn piper_available(&self) -> bool {
        !use_kokoro_env()
            && self.piper_voice_files_exist(PIPER_VOICE_ES)
            && self.piper_voice_files_exist(PIPER_VOICE_EN)
    }

    /// Reports the expected paths and installation state of the active local TTS engine.
    pub fn status(&self) -> TtsStatus {
        if self.piper_available() {
            let mut voices_installed = Vec::new();
            if let Ok(entries) = fs::read_dir(&self.piper_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("onnx") {
                        continue;
                    }
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if self.piper_voice_files_exist(stem) {
                            voices_installed.push(stem.to_string());
                        }
                    }
                }
            }
            voices_installed.sort();
            return TtsStatus {
                engine: PIPER_ENGINE_NAME.to_string(),
                kokoro_dir: self.kokoro_dir.clone(),
                model_path: self.piper_dir.join(format!("{PIPER_VOICE_ES}.onnx")),
                model_installed: true,
                voices_installed,
                ready: true,
            };
        }

        let model_installed = self.model_path.is_file();
        let mut voices_installed = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.voices_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("bin") {
                    continue;
                }
                let valid_size = path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == EXPECTED_VOICE_BYTES as u64);
                if valid_size {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        voices_installed.push(stem.to_string());
                    }
                }
            }
        }
        voices_installed.sort();
        let has_es = voices_installed.iter().any(|v| v == VOICE_ES);
        let has_en = voices_installed.iter().any(|v| v == VOICE_EN);
        let ready = model_installed && has_es && has_en;

        TtsStatus {
            engine: KOKORO_ENGINE_NAME.to_string(),
            kokoro_dir: self.kokoro_dir.clone(),
            model_path: self.model_path.clone(),
            model_installed,
            voices_installed,
            ready,
        }
    }

    /// Selects a voice respecting non-empty overrides, otherwise auto-detecting ES vs EN.
    pub fn pick_voice(&self, text: &str, voice_override: Option<&str>) -> String {
        if let Some(ov) = voice_override.map(str::trim).filter(|s| !s.is_empty()) {
            return ov.to_string();
        }

        let mut es_score: usize = 0;
        let mut en_score: usize = 0;

        if text.chars().any(|c| {
            matches!(
                c,
                'á' | 'é'
                    | 'í'
                    | 'ó'
                    | 'ú'
                    | 'ü'
                    | 'ñ'
                    | '¿'
                    | '¡'
                    | 'Á'
                    | 'É'
                    | 'Í'
                    | 'Ó'
                    | 'Ú'
                    | 'Ü'
                    | 'Ñ'
            )
        }) {
            es_score += 3;
        }

        for token in text
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
        {
            let lower = token.to_lowercase();
            if ES_STOPWORDS.contains(&lower.as_str()) {
                es_score += 1;
            }
            if EN_STOPWORDS.contains(&lower.as_str()) {
                en_score += 1;
            }
        }

        if en_score > es_score {
            if self.piper_available() {
                PIPER_VOICE_EN.to_string()
            } else {
                VOICE_EN.to_string()
            }
        } else if self.piper_available() {
            PIPER_VOICE_ES.to_string()
        } else {
            VOICE_ES.to_string()
        }
    }

    /// Pre-loads Piper VITS ONNX sessions and warms up `libespeak-ng` at server startup.
    pub async fn warm_up(&self) {
        if !self.piper_available() {
            return;
        }
        let piper_dir = self.piper_dir.clone();
        let piper_sessions = Arc::clone(&self.piper_sessions);
        let _ = tokio::task::spawn_blocking(move || {
            for voice in [PIPER_VOICE_ES, PIPER_VOICE_EN] {
                if let Err(err) = load_piper_voice_slot(voice, &piper_dir, &piper_sessions) {
                    tracing::warn!("Piper TTS warmup failed for `{voice}`: {err}");
                }
            }
            let _ = phonemize_with_espeak("Listo.", &["es-419", "es"]);
            tracing::info!("Piper VITS TTS sessions warmed up (es + en)");
        })
        .await;
    }

    /// Deterministic SHA-256 hex cache key derived from `(voice, text)`.
    pub fn cache_key(voice: &str, text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(voice.as_bytes());
        hasher.update([0u8]);
        hasher.update(text.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Full filesystem path of the cached WAV file for `(voice, text)`.
    pub fn cache_path(&self, voice: &str, text: &str) -> PathBuf {
        self.cache_dir
            .join(format!("{}.wav", Self::cache_key(voice, text)))
    }

    /// Synthesizes 24 kHz mono 16-bit PCM WAV audio locally via Kokoro-82M int8 ONNX
    /// or serves it directly from the deterministic NVMe cache.
    ///
    /// Returns `(wav_bytes, chosen_voice, cache_hit)`.
    pub async fn synthesize_wav(
        &self,
        text: &str,
        voice_override: Option<&str>,
    ) -> Result<(Vec<u8>, String, bool), TtsError> {
        if text.trim().is_empty() {
            return Err(TtsError::EmptyText);
        }

        let cleaned = strip_markdown(text);
        if cleaned.is_empty() {
            return Err(TtsError::EmptyText);
        }

        let voice = self.pick_voice(&cleaned, voice_override);
        validate_voice_name(&voice)?;

        let cacheable = cleaned.chars().count() <= MAX_CACHEABLE_CHARS;
        let path = self.cache_path(&voice, &cleaned);
        if cacheable && path.is_file() {
            let cached = fs::read(&path)?;
            if !cached.is_empty() {
                return Ok((cached, voice, true));
            }
        }

        let wav_bytes = if self.piper_voice_files_exist(&voice) {
            let piper_dir = self.piper_dir.clone();
            let piper_sessions = Arc::clone(&self.piper_sessions);
            let voice_for_task = voice.clone();
            tokio::task::spawn_blocking(move || {
                synthesize_piper_blocking(&cleaned, &voice_for_task, &piper_dir, &piper_sessions)
            })
            .await
            .map_err(|e| TtsError::TaskJoin(e.to_string()))??
        } else {
            if !self.model_path.is_file() {
                return Err(TtsError::ModelNotInstalled {
                    path: self.model_path.clone(),
                });
            }

            let voice_path = self.voices_dir.join(format!("{voice}.bin"));
            if !voice_path.is_file() {
                return Err(TtsError::ModelNotInstalled { path: voice_path });
            }

            let model_path = self.model_path.clone();
            let session_slot = Arc::clone(&self.session);
            let voices_cache = Arc::clone(&self.voices_cache);
            let voice_for_task = voice.clone();

            tokio::task::spawn_blocking(move || {
                synthesize_kokoro_blocking(
                    &cleaned,
                    &voice_for_task,
                    &model_path,
                    &voice_path,
                    &session_slot,
                    &voices_cache,
                )
            })
            .await
            .map_err(|e| TtsError::TaskJoin(e.to_string()))??
        };

        if cacheable {
            write_cache_atomic(&path, &wav_bytes)?;
        }

        Ok((wav_bytes, voice, false))
    }
}

fn validate_voice_name(voice: &str) -> Result<(), TtsError> {
    let valid = !voice.is_empty()
        && voice.len() <= MAX_VOICE_NAME_LEN
        && voice
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !valid {
        return Err(TtsError::InvalidVoice(voice.to_string()));
    }
    Ok(())
}

/// Strips basic Markdown formatting so spoken output sounds natural.
pub fn strip_markdown(input: &str) -> String {
    static RE_FENCE: OnceLock<Regex> = OnceLock::new();
    static RE_IMAGE: OnceLock<Regex> = OnceLock::new();
    static RE_LINK: OnceLock<Regex> = OnceLock::new();
    static RE_HEADING: OnceLock<Regex> = OnceLock::new();

    let re_fence = RE_FENCE
        .get_or_init(|| Regex::new(r"(?m)^\s*```[^\n]*$").expect("valid fence regex"));
    let re_image = RE_IMAGE
        .get_or_init(|| Regex::new(r"!\[([^\]]*)\]\([^)]*\)").expect("valid image regex"));
    let re_link = RE_LINK
        .get_or_init(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").expect("valid link regex"));
    let re_heading = RE_HEADING
        .get_or_init(|| Regex::new(r"(?m)^\s{0,3}#{1,6}\s+").expect("valid heading regex"));

    let step = re_fence.replace_all(input, " ");
    let step = re_image.replace_all(&step, "$1");
    let step = re_link.replace_all(&step, "$1");
    let step = re_heading.replace_all(&step, "");

    let chars: Vec<char> = step.chars().collect();
    let mut cleaned = String::with_capacity(step.len());
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '*' | '`' | '#' => {}
            '_' => {
                let prev_alnum = i > 0 && chars[i - 1].is_alphanumeric();
                let next_alnum = i + 1 < chars.len() && chars[i + 1].is_alphanumeric();
                if prev_alnum && next_alnum {
                    cleaned.push(' ');
                }
            }
            c if c.is_whitespace() => cleaned.push(' '),
            c => cleaned.push(c),
        }
    }

    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Converts an IPA string into Kokoro-82M v1.0 token IDs.
///
/// Normalizes ASCII `g` to `ɡ` (`\u{0261}`) and multi-character affricate ligatures
/// (`tʃ`, `dʒ`, `ts`, `dz`, `tɕ`, `dʑ`) before lookup. Unknown symbols and the
/// special boundary token `$` (ID 0) are omitted so chunks can safely be framed
/// with `[0, ...tokens, 0]`.
pub fn tokenize_ipa(ipa: &str) -> Vec<i64> {
    let mut tokens = Vec::with_capacity(ipa.len());
    let mut chars = ipa.chars().peekable();
    while let Some(ch) = chars.next() {
        let normalized = match (ch, chars.peek().copied()) {
            ('t', Some('\u{0283}')) => {
                chars.next();
                '\u{02a7}' // ʧ
            }
            ('d', Some('\u{0292}')) => {
                chars.next();
                '\u{02a4}' // ʤ
            }
            ('t', Some('s')) => {
                chars.next();
                '\u{02a6}' // ʦ
            }
            ('d', Some('z')) => {
                chars.next();
                '\u{02a3}' // ʣ
            }
            ('t', Some('\u{0255}')) => {
                chars.next();
                '\u{02a8}' // ʨ
            }
            ('d', Some('\u{0291}')) => {
                chars.next();
                '\u{02a5}' // ʥ
            }
            ('g', _) => '\u{0261}', // ɡ
            (other, _) => other,
        };
        if let Some(id) = kokoro_token_id(normalized) {
            tokens.push(id);
        }
    }
    tokens
}

/// Exact Kokoro v1.0 vocabulary table from `tokenizer.json` (114 non-`$` symbols).
fn kokoro_token_id(ch: char) -> Option<i64> {
    let id = match ch {
        ';' => 1,
        ':' => 2,
        ',' => 3,
        '.' => 4,
        '!' => 5,
        '?' => 6,
        '\u{2014}' => 9,
        '\u{2026}' => 10,
        '"' => 11,
        '(' => 12,
        ')' => 13,
        '\u{201c}' => 14,
        '\u{201d}' => 15,
        ' ' => 16,
        '\u{0303}' => 17,
        '\u{02a3}' => 18,
        '\u{02a5}' => 19,
        '\u{02a6}' => 20,
        '\u{02a8}' => 21,
        '\u{1d5d}' => 22,
        '\u{ab67}' => 23,
        'A' => 24,
        'I' => 25,
        'O' => 31,
        'Q' => 33,
        'S' => 35,
        'T' => 36,
        'W' => 39,
        'Y' => 41,
        '\u{1d4a}' => 42,
        'a' => 43,
        'b' => 44,
        'c' => 45,
        'd' => 46,
        'e' => 47,
        'f' => 48,
        'h' => 50,
        'i' => 51,
        'j' => 52,
        'k' => 53,
        'l' => 54,
        'm' => 55,
        'n' => 56,
        'o' => 57,
        'p' => 58,
        'q' => 59,
        'r' => 60,
        's' => 61,
        't' => 62,
        'u' => 63,
        'v' => 64,
        'w' => 65,
        'x' => 66,
        'y' => 67,
        'z' => 68,
        '\u{0251}' => 69,
        '\u{0250}' => 70,
        '\u{0252}' => 71,
        '\u{00e6}' => 72,
        '\u{03b2}' => 75,
        '\u{0254}' => 76,
        '\u{0255}' => 77,
        '\u{00e7}' => 78,
        '\u{0256}' => 80,
        '\u{00f0}' => 81,
        '\u{02a4}' => 82,
        '\u{0259}' => 83,
        '\u{025a}' => 85,
        '\u{025b}' => 86,
        '\u{025c}' => 87,
        '\u{025f}' => 90,
        '\u{0261}' => 92,
        '\u{0265}' => 99,
        '\u{0268}' => 101,
        '\u{026a}' => 102,
        '\u{029d}' => 103,
        '\u{026f}' => 110,
        '\u{0270}' => 111,
        '\u{014b}' => 112,
        '\u{0273}' => 113,
        '\u{0272}' => 114,
        '\u{0274}' => 115,
        '\u{00f8}' => 116,
        '\u{0278}' => 118,
        '\u{03b8}' => 119,
        '\u{0153}' => 120,
        '\u{0279}' => 123,
        '\u{027e}' => 125,
        '\u{027b}' => 126,
        '\u{0281}' => 128,
        '\u{027d}' => 129,
        '\u{0282}' => 130,
        '\u{0283}' => 131,
        '\u{0288}' => 132,
        '\u{02a7}' => 133,
        '\u{028a}' => 135,
        '\u{028b}' => 136,
        '\u{028c}' => 138,
        '\u{0263}' => 139,
        '\u{0264}' => 140,
        '\u{03c7}' => 142,
        '\u{028e}' => 143,
        '\u{0292}' => 147,
        '\u{0294}' => 148,
        '\u{02c8}' => 156,
        '\u{02cc}' => 157,
        '\u{02d0}' => 158,
        '\u{02b0}' => 162,
        '\u{02b2}' => 164,
        '\u{2193}' => 169,
        '\u{2192}' => 171,
        '\u{2197}' => 172,
        '\u{2198}' => 173,
        '\u{1d7b}' => 177,
        _ => return None,
    };
    Some(id)
}

/// Splits phoneme token IDs into chunks of at most `max_chunk_len` (capped at [`MAX_PHONEME_TOKENS`]),
/// preferring sentence punctuation, then clause punctuation, then word spaces.
pub fn chunk_tokens(tokens: &[i64], max_chunk_len: usize) -> Vec<Vec<i64>> {
    const SPACE_ID: i64 = 16;
    let limit = max_chunk_len.clamp(1, MAX_PHONEME_TOKENS);

    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < tokens.len() {
        while start < tokens.len() && tokens[start] == SPACE_ID {
            start += 1;
        }
        if start >= tokens.len() {
            break;
        }

        let remaining = tokens.len() - start;
        let end = if remaining <= limit {
            tokens.len()
        } else {
            let window = &tokens[start..start + limit];
            let sentence_break = window
                .iter()
                .rposition(|&t| matches!(t, 4 | 5 | 6 | 10))
                .map(|i| i + 1);
            let clause_break = window
                .iter()
                .rposition(|&t| matches!(t, 1 | 2 | 3 | 9))
                .map(|i| i + 1);
            let space_break = window.iter().rposition(|&t| t == SPACE_ID);

            let rel_end = sentence_break
                .or(clause_break)
                .or(space_break)
                .filter(|&n| n > 0)
                .unwrap_or(limit);
            start + rel_end
        };

        let mut chunk_end = end;
        while chunk_end > start && tokens[chunk_end - 1] == SPACE_ID {
            chunk_end -= 1;
        }
        if chunk_end > start {
            chunks.push(tokens[start..chunk_end].to_vec());
        }
        start = end;
    }

    chunks
}

/// Encodes mono `f32` PCM samples into a 16-bit PCM WAV container (clamping to `[-1.0, 1.0]`).
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, TtsError> {
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut buffer = Vec::with_capacity(44 + samples.len() * 2);
    {
        let mut writer = WavWriter::new(Cursor::new(&mut buffer), spec)
            .map_err(|e| TtsError::Inference(format!("WAV writer init failed: {e}")))?;
        for &sample in samples {
            let clamped = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let quantized = (clamped * f32::from(i16::MAX)).round() as i16;
            writer
                .write_sample(quantized)
                .map_err(|e| TtsError::Inference(format!("WAV sample write failed: {e}")))?;
        }
        writer
            .finalize()
            .map_err(|e| TtsError::Inference(format!("WAV finalize failed: {e}")))?;
    }
    Ok(buffer)
}

fn espeak_voices_for_kokoro(voice: &str) -> &'static [&'static str] {
    if voice.starts_with("em_") || voice.starts_with("ef_") || voice.starts_with("es") {
        &["es"]
    } else if voice.starts_with("am_") || voice.starts_with("af_") {
        &["en-us", "en"]
    } else {
        &["gmw/en", "en"]
    }
}

fn extract_clause_punctuation(consumed_span: &str) -> Option<char> {
    if consumed_span.contains("...") {
        return Some('\u{2026}');
    }
    consumed_span
        .chars()
        .rev()
        .find(|c| matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | '\u{2014}' | '\u{2026}'))
}

fn build_ort_session(model_path: &Path, label: &str) -> Result<Session, TtsError> {
    Session::builder()
        .map_err(|e| TtsError::Inference(format!("ORT session builder failed: {e}")))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| TtsError::Inference(format!("ORT optimization config failed: {e}")))?
        .with_intra_threads(ONNX_INTRA_THREADS)
        .map_err(|e| TtsError::Inference(format!("ORT intra_threads config failed: {e}")))?
        .with_inter_threads(ONNX_INTER_THREADS)
        .map_err(|e| TtsError::Inference(format!("ORT inter_threads config failed: {e}")))?
        .commit_from_file(model_path)
        .map_err(|e| TtsError::Inference(format!("failed to load {label} ONNX model: {e}")))
}

/// Converts an IPA string into Piper VITS token IDs using `phoneme_id_map`:
/// `BOS (^), pad (_), phoneme_0, pad (_), ..., EOS ($)`.
pub fn tokenize_piper_ipa(ipa: &str, phoneme_id_map: &HashMap<String, Vec<i64>>) -> Vec<i64> {
    let bos = phoneme_id_map
        .get("^")
        .cloned()
        .unwrap_or_else(|| vec![1]);
    let pad = phoneme_id_map
        .get("_")
        .cloned()
        .unwrap_or_else(|| vec![0]);
    let eos = phoneme_id_map
        .get("$")
        .cloned()
        .unwrap_or_else(|| vec![2]);

    let mut multi_keys: Vec<&String> = phoneme_id_map
        .keys()
        .filter(|k| k.chars().count() > 1)
        .collect();
    multi_keys.sort_by_key(|b| std::cmp::Reverse(b.chars().count()));

    let mut ids = Vec::with_capacity(ipa.len() * 2 + 4);
    ids.extend_from_slice(&bos);
    ids.extend_from_slice(&pad);

    let mut idx = 0usize;
    while idx < ipa.len() {
        let rest = &ipa[idx..];
        let mut matched: Option<(usize, &[i64])> = None;
        for key in &multi_keys {
            if rest.starts_with(key.as_str()) {
                if let Some(val) = phoneme_id_map.get(*key) {
                    matched = Some((key.len(), val.as_slice()));
                    break;
                }
            }
        }
        if let Some((byte_len, vals)) = matched {
            ids.extend_from_slice(vals);
            ids.extend_from_slice(&pad);
            idx += byte_len;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        let char_len = ch.len_utf8();
        let mut buf = [0u8; 4];
        let key_str = ch.encode_utf8(&mut buf);
        let mapped = phoneme_id_map.get(key_str).or_else(|| {
            if ch == 'g' {
                phoneme_id_map.get("\u{0261}")
            } else {
                None
            }
        });
        if let Some(vals) = mapped {
            ids.extend_from_slice(vals);
            ids.extend_from_slice(&pad);
        }
        idx += char_len;
    }

    ids.extend_from_slice(&eos);
    ids
}

fn espeak_voices_for_piper<'a>(config_voice: &'a str, voice: &str) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(3);
    if !config_voice.trim().is_empty() {
        out.push(config_voice.trim());
    }
    if voice.starts_with("es") {
        if !out.contains(&"es-419") {
            out.push("es-419");
        }
        if !out.contains(&"es") {
            out.push("es");
        }
    } else {
        if !out.contains(&"gmw/en") {
            out.push("gmw/en");
        }
        if !out.contains(&"en") {
            out.push("en");
        }
    }
    out
}

fn load_piper_voice_slot(
    voice: &str,
    piper_dir: &Path,
    piper_sessions: &PiperCache,
) -> Result<Arc<Mutex<PiperVoiceState>>, TtsError> {
    {
        let cache = piper_sessions
            .lock()
            .map_err(|_| TtsError::Inference("Piper sessions mutex poisoned".to_string()))?;
        if let Some(slot) = cache.get(voice) {
            return Ok(Arc::clone(slot));
        }
    }

    let model_path = piper_dir.join(format!("{voice}.onnx"));
    let cfg_path = piper_dir.join(format!("{voice}.onnx.json"));
    if !model_path.is_file() {
        return Err(TtsError::ModelNotInstalled { path: model_path });
    }
    if !cfg_path.is_file() {
        return Err(TtsError::ModelNotInstalled { path: cfg_path });
    }

    let cfg_raw = fs::read_to_string(&cfg_path)?;
    let config: PiperConfig = serde_json::from_str(&cfg_raw).map_err(|e| {
        TtsError::Inference(format!("invalid Piper config `{}`: {e}", cfg_path.display()))
    })?;
    let session = build_ort_session(&model_path, "Piper VITS")?;
    let slot = Arc::new(Mutex::new(PiperVoiceState { session, config }));

    let mut cache = piper_sessions
        .lock()
        .map_err(|_| TtsError::Inference("Piper sessions mutex poisoned".to_string()))?;
    let entry = cache.entry(voice.to_string()).or_insert(slot);
    Ok(Arc::clone(entry))
}

fn synthesize_piper_blocking(
    text: &str,
    voice: &str,
    piper_dir: &Path,
    piper_sessions: &PiperCache,
) -> Result<Vec<u8>, TtsError> {
    let slot = load_piper_voice_slot(voice, piper_dir, piper_sessions)?;
    let mut guard = slot
        .lock()
        .map_err(|_| TtsError::Inference("Piper voice mutex poisoned".to_string()))?;

    let espeak_candidates = espeak_voices_for_piper(&guard.config.espeak.voice, voice);
    let ipa = phonemize_with_espeak(text, &espeak_candidates)?;
    let ids = tokenize_piper_ipa(&ipa, &guard.config.phoneme_id_map);
    if ids.len() <= 3 {
        return Err(TtsError::Phonemizer(
            "espeak-ng produced no Piper-compatible phoneme tokens".to_string(),
        ));
    }

    let seq_len = ids.len();
    let sample_rate = guard.config.audio.sample_rate;
    let scales_data = vec![
        guard.config.inference.noise_scale,
        guard.config.inference.length_scale,
        guard.config.inference.noise_w,
    ];

    let input_tensor = Tensor::from_array(([1usize, seq_len], ids))
        .map_err(|e| TtsError::Inference(format!("failed to build Piper input tensor: {e}")))?;
    let lengths_tensor = Tensor::from_array(([1usize], vec![seq_len as i64]))
        .map_err(|e| TtsError::Inference(format!("failed to build Piper lengths tensor: {e}")))?;
    let scales_tensor = Tensor::from_array(([3usize], scales_data))
        .map_err(|e| TtsError::Inference(format!("failed to build Piper scales tensor: {e}")))?;

    let outputs = guard
        .session
        .run(ort::inputs![
            "input" => input_tensor,
            "input_lengths" => lengths_tensor,
            "scales" => scales_tensor
        ])
        .map_err(|e| TtsError::Inference(format!("Piper ONNX inference failed: {e}")))?;

    let (_shape, audio_slice) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| TtsError::Inference(format!("failed to extract Piper PCM output: {e}")))?;

    encode_wav_pcm16(audio_slice, sample_rate)
}

fn synthesize_kokoro_blocking(
    text: &str,
    voice: &str,
    model_path: &Path,
    voice_path: &Path,
    session_slot: &Arc<Mutex<Option<Session>>>,
    voices_cache: &VoiceCache,
) -> Result<Vec<u8>, TtsError> {
    let espeak_candidates = espeak_voices_for_kokoro(voice);
    let ipa = phonemize_with_espeak(text, espeak_candidates)?;
    let tokens = tokenize_ipa(&ipa);
    let chunks = chunk_tokens(&tokens, MAX_CHUNK_TOKENS);
    if chunks.is_empty() {
        return Err(TtsError::Phonemizer(
            "espeak-ng produced no Kokoro-compatible phoneme tokens".to_string(),
        ));
    }

    let style_table = load_voice_style(voice, voice_path, voices_cache)?;

    let mut guard = session_slot
        .lock()
        .map_err(|_| TtsError::Inference("Kokoro ONNX session mutex poisoned".to_string()))?;
    if guard.is_none() {
        let session = build_ort_session(model_path, "Kokoro")?;
        *guard = Some(session);
    }

    let session = guard
        .as_mut()
        .ok_or_else(|| TtsError::Inference("Kokoro ONNX session unavailable".to_string()))?;

    let mut all_pcm = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut padded = Vec::with_capacity(chunk.len() + 2);
        padded.push(0i64);
        padded.extend_from_slice(chunk);
        padded.push(0i64);

        let style_row = chunk.len().saturating_sub(1).min(MAX_STYLE_ROWS - 1);
        let row_start = style_row * STYLE_DIM;
        let style_vec = style_table[row_start..row_start + STYLE_DIM].to_vec();

        let tokens_tensor = Tensor::from_array(([1usize, padded.len()], padded))
            .map_err(|e| TtsError::Inference(format!("tokens tensor error: {e}")))?;
        let style_tensor = Tensor::from_array(([1usize, STYLE_DIM], style_vec))
            .map_err(|e| TtsError::Inference(format!("style tensor error: {e}")))?;
        let speed_tensor = Tensor::from_array(([1usize], vec![1.0f32]))
            .map_err(|e| TtsError::Inference(format!("speed tensor error: {e}")))?;

        let outputs = session
            .run(ort::inputs![
                "tokens" => tokens_tensor,
                "style" => style_tensor,
                "speed" => speed_tensor,
            ])
            .map_err(|e| TtsError::Inference(format!("Kokoro inference run failed: {e}")))?;

        let (_, audio) = outputs
            .get("audio")
            .ok_or_else(|| TtsError::Inference("missing audio output tensor".to_string()))?
            .try_extract_tensor::<f32>()
            .map_err(|e| TtsError::Inference(format!("failed to extract audio tensor: {e}")))?;

        if idx > 0 {
            all_pcm.resize(all_pcm.len() + INTER_CHUNK_SILENCE_SAMPLES, 0.0);
        }
        all_pcm.extend_from_slice(audio);
    }

    if all_pcm.is_empty() {
        return Err(TtsError::Inference(
            "Kokoro produced zero audio samples".to_string(),
        ));
    }

    encode_wav_pcm16(&all_pcm, KOKORO_SAMPLE_RATE)
}

fn load_voice_style(
    voice: &str,
    voice_path: &Path,
    voices_cache: &VoiceCache,
) -> Result<Arc<Vec<f32>>, TtsError> {
    if let Ok(cache) = voices_cache.lock() {
        if let Some(existing) = cache.get(voice) {
            return Ok(Arc::clone(existing));
        }
    }

    let raw = fs::read(voice_path)?;
    if raw.len() != EXPECTED_VOICE_BYTES {
        return Err(TtsError::Inference(format!(
            "voice file `{}` has unexpected size {} bytes (expected {EXPECTED_VOICE_BYTES})",
            voice_path.display(),
            raw.len()
        )));
    }

    let mut table = Vec::with_capacity(MAX_STYLE_ROWS * STYLE_DIM);
    for &chunk in raw.as_chunks::<4>().0 {
        table.push(f32::from_le_bytes(chunk));
    }

    let shared = Arc::new(table);
    if let Ok(mut cache) = voices_cache.lock() {
        cache.insert(voice.to_string(), Arc::clone(&shared));
    }
    Ok(shared)
}

fn phonemize_with_espeak(text: &str, voice_candidates: &[&str]) -> Result<String, TtsError> {
    #[cfg(unix)]
    if let Some(res) = espeak_so::phonemize(text, voice_candidates) {
        return res;
    }

    phonemize_with_espeak_cli(text, voice_candidates)
}

fn phonemize_with_espeak_cli(text: &str, voice_candidates: &[&str]) -> Result<String, TtsError> {
    let mut last_err = String::from("no espeak-ng voice candidate tried");
    for &voice in voice_candidates {
        let output = match Command::new("espeak-ng")
            .args(["-q", "--ipa", "-v", voice, "--", text])
            .output()
        {
            Ok(out) => out,
            Err(e) => {
                return Err(TtsError::Phonemizer(format!(
                    "libespeak-ng.so.1 unavailable and espeak-ng CLI failed: {e}"
                )));
            }
        };

        if output.status.success() {
            let ipa = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            return Ok(ipa);
        }

        last_err = format!(
            "espeak-ng CLI failed for voice `{voice}` with status {}",
            output.status
        );
    }

    Err(TtsError::Phonemizer(last_err))
}

#[cfg(unix)]
mod espeak_so {
    use super::*;
    use libc::{c_char, c_int, c_void, dlopen, dlsym, RTLD_LAZY};

    const AUDIO_OUTPUT_SYNCHRONOUS: c_int = 2;
    const ESPEAK_INIT_DONT_EXIT: c_int = 0x8000;
    const ESPEAK_CHARS_UTF8: c_int = 1;
    const ESPEAK_PHONEMES_IPA: c_int = 2;

    const LIB_CANDIDATES: &[&str] = &[
        "libespeak-ng.so.1",
        "/lib/x86_64-linux-gnu/libespeak-ng.so.1",
    ];

    type EspeakInitFn = unsafe extern "C" fn(c_int, c_int, *const c_char, c_int) -> c_int;
    type EspeakSetVoiceFn = unsafe extern "C" fn(*const c_char) -> c_int;
    type EspeakTextToPhonemesFn = unsafe extern "C" fn(*mut *const c_void, c_int, c_int) -> *const c_char;

    struct EspeakHandle {
        _lib: *mut c_void,
        set_voice: EspeakSetVoiceFn,
        text_to_phonemes: EspeakTextToPhonemesFn,
    }

    // SAFETY: All calls into the global libespeak-ng instance are serialized behind `ESPEAK_STATE`.
    unsafe impl Send for EspeakHandle {}

    static ESPEAK_STATE: OnceLock<Mutex<Option<EspeakHandle>>> = OnceLock::new();

    unsafe fn load_symbol<T: Copy>(lib: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = dlsym(lib, name.as_ptr().cast::<c_char>());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy::<*mut c_void, T>(&ptr))
        }
    }

    fn init_handle() -> Option<EspeakHandle> {
        for candidate in LIB_CANDIDATES {
            let Ok(c_path) = CString::new(*candidate) else {
                continue;
            };
            // SAFETY: `c_path` is a valid NUL-terminated library name/path.
            let lib = unsafe { dlopen(c_path.as_ptr(), RTLD_LAZY) };
            if lib.is_null() {
                continue;
            }
            // SAFETY: Function signatures match libespeak-ng C API (`espeak_ng.h`).
            unsafe {
                let (Some(init), Some(set_voice), Some(text_to_phonemes)) = (
                    load_symbol::<EspeakInitFn>(lib, b"espeak_Initialize\0"),
                    load_symbol::<EspeakSetVoiceFn>(lib, b"espeak_SetVoiceByName\0"),
                    load_symbol::<EspeakTextToPhonemesFn>(lib, b"espeak_TextToPhonemes\0"),
                ) else {
                    continue;
                };

                let sample_rate = init(
                    AUDIO_OUTPUT_SYNCHRONOUS,
                    0,
                    std::ptr::null(),
                    ESPEAK_INIT_DONT_EXIT,
                );
                if sample_rate <= 0 {
                    continue;
                }

                return Some(EspeakHandle {
                    _lib: lib,
                    set_voice,
                    text_to_phonemes,
                });
            }
        }
        None
    }

    /// Returns `None` if `libespeak-ng.so.1` could not be loaded (caller should try CLI fallback).
    pub(super) fn phonemize(text: &str, voice_candidates: &[&str]) -> Option<Result<String, TtsError>> {
        let mutex = ESPEAK_STATE.get_or_init(|| Mutex::new(init_handle()));
        let guard = match mutex.lock() {
            Ok(g) => g,
            Err(_) => {
                return Some(Err(TtsError::Phonemizer(
                    "espeak-ng global mutex poisoned".to_string(),
                )));
            }
        };
        let handle = guard.as_ref()?;

        let mut selected = false;
        for &voice in voice_candidates {
            let Ok(c_voice) = CString::new(voice) else {
                continue;
            };
            // SAFETY: Serialized via global mutex; `c_voice` is NUL-terminated.
            let rc = unsafe { (handle.set_voice)(c_voice.as_ptr()) };
            if rc == 0 {
                selected = true;
                break;
            }
        }
        // CRITICAL: Never call espeak_TextToPhonemes unless a voice was loaded successfully.
        if !selected {
            return Some(Err(TtsError::Phonemizer(format!(
                "espeak_SetVoiceByName failed for all candidates: {voice_candidates:?}"
            ))));
        }

        let sanitized = text.replace('\0', " ");
        let Ok(c_text) = CString::new(sanitized) else {
            return Some(Err(TtsError::Phonemizer(
                "failed to encode text as CString".to_string(),
            )));
        };

        let bytes = c_text.as_bytes();
        if bytes.is_empty() {
            return Some(Ok(String::new()));
        }

        let base = bytes.as_ptr() as usize;
        let end = base + bytes.len();
        let mut ptr: *const c_void = bytes.as_ptr().cast();
        let mut prev_offset = 0usize;
        let mut clauses = Vec::new();
        let max_iters = bytes.len() + 1;

        for _ in 0..max_iters {
            if ptr.is_null() {
                break;
            }
            let cur = ptr as usize;
            if cur < base || cur >= end {
                break;
            }
            // SAFETY: `cur` lies within `[base, end)` of `c_text`.
            if unsafe { *ptr.cast::<u8>() } == 0 {
                break;
            }

            // SAFETY: Voice is verified loaded, `ptr` points inside live `c_text`, call is serialized.
            let ph_ptr = unsafe {
                (handle.text_to_phonemes)(&mut ptr, ESPEAK_CHARS_UTF8, ESPEAK_PHONEMES_IPA)
            };

            let next_offset = if ptr.is_null() {
                bytes.len()
            } else {
                (ptr as usize).saturating_sub(base).min(bytes.len())
            };
            let span_end = next_offset.max(prev_offset);
            let span = String::from_utf8_lossy(&bytes[prev_offset..span_end]);

            if !ph_ptr.is_null() {
                // SAFETY: `espeak_TextToPhonemes` returns a static NUL-terminated UTF-8 buffer.
                let clause = unsafe { CStr::from_ptr(ph_ptr) }
                    .to_string_lossy()
                    .trim()
                    .to_string();
                if !clause.is_empty() {
                    let mut piece = clause;
                    let ends_with_punct = piece.ends_with([',', '.', '!', '?', ';', ':', '\u{2014}', '\u{2026}']);
                    if !ends_with_punct {
                        if let Some(punct) = extract_clause_punctuation(&span) {
                            piece.push(punct);
                        }
                    }
                    clauses.push(piece);
                }
            }

            if ptr.is_null() || next_offset <= prev_offset {
                break;
            }
            prev_offset = next_offset;
        }

        Some(Ok(clauses.join(" ")))
    }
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
        .unwrap_or("cache.wav");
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
