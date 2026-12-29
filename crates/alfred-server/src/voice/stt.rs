use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hound::{SampleFormat, WavReader};
use serde::{Deserialize, Serialize};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia_opus::OpusDecoder;
use thiserror::Error;
use transcribe_rs::onnx::parakeet::ParakeetModel;
use transcribe_rs::onnx::Quantization;
use transcribe_rs::vad::{SileroVad, SmoothedVad, Vad};
use transcribe_rs::{SpeechModel, TranscribeOptions};

/// Target sample rate expected by Parakeet and Silero VAD.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Silero VAD v4 frame size: 30 ms at 16 kHz.
pub const SILERO_FRAME_SAMPLES: usize = 480;

/// Default Silero speech probability threshold recommended by `transcribe-rs`.
pub const DEFAULT_SILERO_THRESHOLD: f32 = 0.3;

const PARAKEET_DIR_NAME: &str = "parakeet-tdt-0.6b-v3-int8";
const SILERO_VAD_FILE_NAME: &str = "silero_vad_v4.onnx";
const RMS_FALLBACK_THRESHOLD: f32 = 0.008;
const VAD_ONSET_FRAMES: usize = 2;
const VAD_HANGOVER_FRAMES: usize = 15;
const VAD_PREFILL_FRAMES: usize = 15;
const RMS_PAD_FRAMES: usize = 2;

/// Installation status of local STT and VAD model files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SttStatus {
    pub parakeet_dir: PathBuf,
    pub silero_vad_path: PathBuf,
    pub parakeet_installed: bool,
    pub vad_installed: bool,
}

/// Timed segment within a transcription.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptSegment {
    pub start: f32,
    pub end: f32,
    pub text: String,
}

/// Result returned by [`SttEngine::transcribe`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Transcript {
    pub text: String,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub used_vad: bool,
    pub speech_ratio: f32,
    pub segments: Vec<TranscriptSegment>,
}

/// Errors produced by [`SttEngine`] and audio decoding.
#[derive(Debug, Error)]
pub enum SttError {
    #[error("invalid audio input: {0}")]
    InvalidAudio(String),
    #[error("Parakeet STT model not installed at `{}`", path.display())]
    ModelNotInstalled { path: PathBuf },
    #[error("speech inference error: {0}")]
    Inference(String),
    #[error("blocking STT task failed: {0}")]
    TaskJoin(String),
}

/// Local 100% Rust STT engine powered by `transcribe-rs` (Parakeet V3 int8 + Silero VAD).
#[derive(Clone)]
pub struct SttEngine {
    parakeet_dir: PathBuf,
    silero_vad_path: PathBuf,
    model: Arc<Mutex<Option<ParakeetModel>>>,
    vad: Arc<Mutex<Option<SmoothedVad>>>,
}

impl SttEngine {
    /// Creates a new [`SttEngine`] resolving models beneath `models_dir`.
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        let root = models_dir.into();
        Self {
            parakeet_dir: root.join(PARAKEET_DIR_NAME),
            silero_vad_path: root.join(SILERO_VAD_FILE_NAME),
            model: Arc::new(Mutex::new(None)),
            vad: Arc::new(Mutex::new(None)),
        }
    }

    /// Reports the expected paths and installation state of Parakeet and Silero VAD.
    pub fn status(&self) -> SttStatus {
        SttStatus {
            parakeet_installed: is_parakeet_installed(&self.parakeet_dir),
            vad_installed: self.silero_vad_path.is_file(),
            parakeet_dir: self.parakeet_dir.clone(),
            silero_vad_path: self.silero_vad_path.clone(),
        }
    }

    /// Decodes, trims silence (Silero VAD with RMS fallback), and transcribes audio bytes.
    pub async fn transcribe(&self, audio_bytes: &[u8], mime: &str) -> Result<Transcript, SttError> {
        if !is_parakeet_installed(&self.parakeet_dir) {
            return Err(SttError::ModelNotInstalled {
                path: self.parakeet_dir.clone(),
            });
        }

        let audio = audio_bytes.to_vec();
        let mime = mime.to_string();
        let parakeet_dir = self.parakeet_dir.clone();
        let silero_path = self.silero_vad_path.clone();
        let model_slot = Arc::clone(&self.model);
        let vad_slot = Arc::clone(&self.vad);

        tokio::task::spawn_blocking(move || {
            let pcm = decode_to_16khz_mono_f32(&audio, &mime)?;
            let original_duration_ms = samples_to_ms(pcm.len(), TARGET_SAMPLE_RATE);

            let (trimmed, used_vad, speech_ratio) =
                apply_vad_or_rms_trim(&pcm, &silero_path, &vad_slot);
            if trimmed.is_empty() {
                return Ok(Transcript {
                    text: String::new(),
                    duration_ms: original_duration_ms,
                    sample_rate: TARGET_SAMPLE_RATE,
                    used_vad,
                    speech_ratio,
                    segments: Vec::new(),
                });
            }

            let mut guard = model_slot
                .lock()
                .map_err(|_| SttError::Inference("STT model mutex poisoned".to_string()))?;

            if guard.is_none() {
                let loaded = ParakeetModel::load(&parakeet_dir, &Quantization::Int8)
                    .map_err(|e| SttError::Inference(format!("failed to load Parakeet: {e}")))?;
                *guard = Some(loaded);
            }

            let model = guard
                .as_mut()
                .ok_or_else(|| SttError::Inference("Parakeet model unavailable".to_string()))?;

            let result = model
                .transcribe(&trimmed, &TranscribeOptions::default())
                .map_err(|e| SttError::Inference(format!("Parakeet inference failed: {e}")))?;

            let segments = result
                .segments
                .unwrap_or_default()
                .into_iter()
                .map(|seg| TranscriptSegment {
                    start: seg.start,
                    end: seg.end,
                    text: seg.text,
                })
                .collect();

            Ok(Transcript {
                text: result.text.trim().to_string(),
                duration_ms: original_duration_ms,
                sample_rate: TARGET_SAMPLE_RATE,
                used_vad,
                speech_ratio,
                segments,
            })
        })
        .await
        .map_err(|e| SttError::TaskJoin(e.to_string()))?
    }
}

/// Decodes WAV (`hound`) or container audio (`symphonia`) into 16 kHz mono `f32` (`-1.0..=1.0`).
pub fn decode_to_16khz_mono_f32(audio_bytes: &[u8], mime: &str) -> Result<Vec<f32>, SttError> {
    if audio_bytes.is_empty() {
        return Err(SttError::InvalidAudio("empty audio payload".to_string()));
    }

    let mime_lower = mime.to_ascii_lowercase();
    let looks_like_wav = mime_lower.contains("wav")
        || mime_lower.contains("wave")
        || (audio_bytes.len() >= 12
            && &audio_bytes[0..4] == b"RIFF"
            && &audio_bytes[8..12] == b"WAVE");

    let (mono, src_rate) = if looks_like_wav {
        decode_wav_mono(audio_bytes)?
    } else {
        decode_with_symphonia_mono(audio_bytes, &mime_lower)?
    };

    if mono.is_empty() || src_rate == 0 {
        return Err(SttError::InvalidAudio("decoded zero audio frames".to_string()));
    }

    Ok(resample_to_rate(&mono, src_rate, TARGET_SAMPLE_RATE))
}

fn is_parakeet_installed(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let has_vocab = dir.join("vocab.txt").is_file();
    let has_preproc = dir.join("nemo128.onnx").is_file();
    let has_encoder =
        dir.join("encoder-model.int8.onnx").is_file() || dir.join("encoder-model.onnx").is_file();
    let has_decoder = dir.join("decoder_joint-model.int8.onnx").is_file()
        || dir.join("decoder_joint-model.onnx").is_file();
    has_vocab && has_preproc && has_encoder && has_decoder
}

fn decode_wav_mono(bytes: &[u8]) -> Result<(Vec<f32>, u32), SttError> {
    let mut reader = WavReader::new(Cursor::new(bytes))
        .map_err(|e| SttError::InvalidAudio(format!("invalid WAV: {e}")))?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels);
    if channels == 0 || spec.sample_rate == 0 {
        return Err(SttError::InvalidAudio(
            "WAV has zero channels or sample rate".to_string(),
        ));
    }

    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Float, 32) => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SttError::InvalidAudio(format!("WAV float decode failed: {e}")))?,
        (SampleFormat::Int, 8) => reader
            .samples::<i8>()
            .map(|r| r.map(|s| s as f32 / 128.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SttError::InvalidAudio(format!("WAV i8 decode failed: {e}")))?,
        (SampleFormat::Int, 16) => reader
            .samples::<i16>()
            .map(|r| r.map(|s| s as f32 / 32_768.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SttError::InvalidAudio(format!("WAV i16 decode failed: {e}")))?,
        (SampleFormat::Int, 24) => reader
            .samples::<i32>()
            .map(|r| r.map(|s| s as f32 / 8_388_608.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SttError::InvalidAudio(format!("WAV i24 decode failed: {e}")))?,
        (SampleFormat::Int, 32) => reader
            .samples::<i32>()
            .map(|r| r.map(|s| s as f32 / 2_147_483_648.0))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SttError::InvalidAudio(format!("WAV i32 decode failed: {e}")))?,
        (fmt, bits) => {
            return Err(SttError::InvalidAudio(format!(
                "unsupported WAV format: {fmt:?} {bits}-bit"
            )));
        }
    };

    let mono = mix_interleaved_to_mono(&interleaved, channels);
    Ok((mono, spec.sample_rate))
}

/// Builds a [`SmoothedVad`] using the project's prefill/hangover/onset constants.
///
/// Argument order required by `transcribe_rs::vad::SmoothedVad::new`:
/// `(inner, prefill_frames, hangover_frames, onset_frames)`.
pub fn build_smoothed_vad(inner: Box<dyn Vad>) -> SmoothedVad {
    SmoothedVad::new(inner, VAD_PREFILL_FRAMES, VAD_HANGOVER_FRAMES, VAD_ONSET_FRAMES)
}

fn codec_registry() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut codecs = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut codecs);
        codecs.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
        codecs
    })
}

fn decode_with_symphonia_mono(bytes: &[u8], mime_lower: &str) -> Result<(Vec<f32>, u32), SttError> {
    let mut hint = Hint::new();
    if let Some(ext) = extension_hint_from_mime(mime_lower) {
        hint.with_extension(ext);
    }

    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| SttError::InvalidAudio(format!("unsupported or corrupt audio: {e}")))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| SttError::InvalidAudio("no decodable audio track found".to_string()))?;

    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| {
            SttError::InvalidAudio("track does not carry audio codec parameters".to_string())
        })?
        .clone();

    let mut sample_rate = codec_params.sample_rate.unwrap_or(0);
    let mut decoder = codec_registry()
        .make_audio_decoder(&codec_params, &AudioDecoderOptions::default())
        .map_err(|e| SttError::InvalidAudio(format!("codec initialization failed: {e}")))?;

    let mut mono = Vec::new();
    let mut interleaved = Vec::<f32>::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(pkt)) => pkt,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                if mono.is_empty() {
                    return Err(SttError::InvalidAudio(format!(
                        "failed to read audio packet: {err}"
                    )));
                }
                break;
            }
        };

        if packet.track_id != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(err) => {
                if mono.is_empty() {
                    return Err(SttError::InvalidAudio(format!("audio decode failed: {err}")));
                }
                break;
            }
        };

        let spec = decoded.spec();
        if sample_rate == 0 {
            sample_rate = spec.rate();
        }
        let channels = spec.channels().count().max(1);
        if decoded.is_empty() {
            continue;
        }

        interleaved.clear();
        decoded.copy_to_vec_interleaved(&mut interleaved);
        mono.extend(mix_interleaved_to_mono(&interleaved, channels));
    }

    Ok((mono, sample_rate))
}

fn extension_hint_from_mime(mime_lower: &str) -> Option<&'static str> {
    if mime_lower.contains("webm") || mime_lower.contains("mkv") || mime_lower.contains("matroska") {
        Some("webm")
    } else if mime_lower.contains("ogg") || mime_lower.contains("opus") || mime_lower.contains("vorbis") {
        Some("ogg")
    } else if mime_lower.contains("mpeg") || mime_lower.contains("mp3") {
        Some("mp3")
    } else if mime_lower.contains("mp4") || mime_lower.contains("m4a") {
        Some("m4a")
    } else if mime_lower.contains("aac") {
        Some("aac")
    } else if mime_lower.contains("flac") {
        Some("flac")
    } else if mime_lower.contains("wav") || mime_lower.contains("wave") {
        Some("wav")
    } else {
        None
    }
}

fn mix_interleaved_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.iter().map(|s| s.clamp(-1.0, 1.0)).collect();
    }
    let inv = 1.0 / channels as f32;
    interleaved
        .chunks_exact(channels)
        .map(|frame| {
            let sum: f32 = frame.iter().copied().sum();
            (sum * inv).clamp(-1.0, 1.0)
        })
        .collect()
}

fn resample_to_rate(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || samples.is_empty() {
        return samples.to_vec();
    }

    let out_len = ((samples.len() as f64) * (dst_rate as f64) / (src_rate as f64)).round() as usize;
    if out_len == 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(out_len);
    let ratio = src_rate as f64 / dst_rate as f64;

    if dst_rate < src_rate {
        // Area-averaging decimation reduces aliasing when downsampling (e.g. 48 kHz -> 16 kHz).
        for i in 0..out_len {
            let start = i as f64 * ratio;
            let end = ((i + 1) as f64 * ratio).min(samples.len() as f64);
            let idx_start = start.floor() as usize;
            let idx_end = end.ceil() as usize;
            let mut acc = 0.0f64;
            let mut weight_sum = 0.0f64;
            for (j, sample) in samples
                .iter()
                .enumerate()
                .take(idx_end.min(samples.len()))
                .skip(idx_start)
            {
                let seg_start = (j as f64).max(start);
                let seg_end = ((j + 1) as f64).min(end);
                let w = (seg_end - seg_start).max(0.0);
                acc += f64::from(*sample) * w;
                weight_sum += w;
            }
            let val = if weight_sum > 0.0 {
                (acc / weight_sum) as f32
            } else {
                0.0
            };
            out.push(val.clamp(-1.0, 1.0));
        }
    } else {
        // Linear interpolation when upsampling.
        let max_idx = samples.len() - 1;
        for i in 0..out_len {
            let pos = (i as f64 * ratio).min(max_idx as f64);
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let s0 = samples[idx];
            let s1 = samples[(idx + 1).min(max_idx)];
            out.push((s0 + (s1 - s0) * frac).clamp(-1.0, 1.0));
        }
    }

    out
}

fn apply_vad_or_rms_trim(
    samples: &[f32],
    silero_vad_path: &Path,
    vad_slot: &Arc<Mutex<Option<SmoothedVad>>>,
) -> (Vec<f32>, bool, f32) {
    if samples.is_empty() {
        return (Vec::new(), false, 0.0);
    }

    if silero_vad_path.is_file() {
        if let Ok(mut guard) = vad_slot.lock() {
            if guard.is_none() {
                if let Ok(raw_vad) = SileroVad::new(silero_vad_path, DEFAULT_SILERO_THRESHOLD) {
                    *guard = Some(build_smoothed_vad(Box::new(raw_vad)));
                }
            }
            if let Some(vad) = guard.as_mut() {
                vad.reset();
                let mut active = Vec::new();
                let mut total_frames = 0usize;
                let mut speech_frames = 0usize;
                let mut was_in_speech = false;
                let mut frame_buf = [0.0f32; SILERO_FRAME_SAMPLES];

                for chunk in samples.chunks(SILERO_FRAME_SAMPLES) {
                    total_frames += 1;
                    frame_buf.fill(0.0);
                    frame_buf[..chunk.len()].copy_from_slice(chunk);

                    let is_speech = vad.is_speech(&frame_buf).unwrap_or(false);
                    if is_speech {
                        speech_frames += 1;
                        if !was_in_speech {
                            active.extend(vad.drain_prefill());
                        }
                        active.extend_from_slice(chunk);
                        was_in_speech = true;
                    } else {
                        was_in_speech = false;
                    }
                }

                let ratio = if total_frames > 0 {
                    speech_frames as f32 / total_frames as f32
                } else {
                    0.0
                };
                return (active, true, ratio);
            }
        }
    }

    // Deterministic RMS silence-trim fallback when Silero ONNX is absent or cannot load.
    let chunks: Vec<&[f32]> = samples.chunks(SILERO_FRAME_SAMPLES).collect();
    if chunks.is_empty() {
        return (Vec::new(), false, 0.0);
    }

    let mut first_active: Option<usize> = None;
    let mut last_active: Option<usize> = None;
    let mut active_count = 0usize;

    for (idx, chunk) in chunks.iter().enumerate() {
        let energy = chunk.iter().map(|s| s * s).sum::<f32>();
        let rms = (energy / chunk.len() as f32).sqrt();
        if rms > RMS_FALLBACK_THRESHOLD {
            if first_active.is_none() {
                first_active = Some(idx);
            }
            last_active = Some(idx);
            active_count += 1;
        }
    }

    let ratio = active_count as f32 / chunks.len() as f32;
    let (Some(first), Some(last)) = (first_active, last_active) else {
        return (Vec::new(), false, 0.0);
    };

    let start_frame = first.saturating_sub(RMS_PAD_FRAMES);
    let end_frame = (last + RMS_PAD_FRAMES + 1).min(chunks.len());
    let start_sample = start_frame * SILERO_FRAME_SAMPLES;
    let end_sample = (end_frame * SILERO_FRAME_SAMPLES).min(samples.len());
    (samples[start_sample..end_sample].to_vec(), false, ratio)
}

fn samples_to_ms(sample_count: usize, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    ((sample_count as u128 * 1_000) / u128::from(sample_rate)) as u64
}
