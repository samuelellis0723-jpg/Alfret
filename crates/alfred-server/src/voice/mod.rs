pub mod stt;
pub mod tts;

use std::path::PathBuf;

pub use stt::{
    build_smoothed_vad, decode_to_16khz_mono_f32, SttEngine, SttError, SttStatus, Transcript,
    TranscriptSegment, DEFAULT_SILERO_THRESHOLD, SILERO_FRAME_SAMPLES, TARGET_SAMPLE_RATE,
};
pub use tts::{
    build_ssml, compute_sec_ms_gec, TtsEngine, TtsError, MAX_CACHEABLE_CHARS, VOICE_EN, VOICE_ES,
};

/// Combined speech-to-text and text-to-speech service (100% Rust).
#[derive(Clone)]
pub struct VoiceService {
    pub stt: SttEngine,
    pub tts: TtsEngine,
}

impl VoiceService {
    /// Creates a new [`VoiceService`] backed by local Handy ONNX models and NVMe TTS cache.
    pub fn new(models_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            stt: SttEngine::new(models_dir),
            tts: TtsEngine::new(cache_dir),
        }
    }
}
