pub mod stt;
pub mod tts;

use std::path::PathBuf;

pub use stt::{
    build_smoothed_vad, decode_to_16khz_mono_f32, SttEngine, SttError, SttStatus, Transcript,
    TranscriptSegment, DEFAULT_SILERO_THRESHOLD, SILERO_FRAME_SAMPLES, TARGET_SAMPLE_RATE,
};
pub use tts::{
    chunk_tokens, encode_wav_pcm16, strip_markdown, tokenize_ipa, TtsEngine, TtsError, TtsStatus,
    KOKORO_SAMPLE_RATE, MAX_CACHEABLE_CHARS, MAX_PHONEME_TOKENS, VOICE_EN, VOICE_ES,
};

/// Combined speech-to-text and text-to-speech service (100% Rust, offline).
#[derive(Clone)]
pub struct VoiceService {
    pub stt: SttEngine,
    pub tts: TtsEngine,
}

impl VoiceService {
    /// Creates a new [`VoiceService`] backed by local ONNX models (Parakeet + Kokoro) and NVMe TTS cache.
    pub fn new(models_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Self {
        let models_dir = models_dir.into();
        Self {
            stt: SttEngine::new(&models_dir),
            tts: TtsEngine::new(models_dir, cache_dir),
        }
    }
}
