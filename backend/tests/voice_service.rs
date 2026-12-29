use std::fs;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use alfred_server::app::{build_app, AppState};
use alfred_server::config::ServerConfig;
use alfred_server::services::voice::stt::{
    build_smoothed_vad, decode_to_16khz_mono_f32, SttEngine, SttError, SILERO_FRAME_SAMPLES,
    TARGET_SAMPLE_RATE,
};
use alfred_server::services::voice::tts::{
    chunk_tokens, encode_wav_pcm16, strip_markdown, tokenize_ipa, tokenize_piper_ipa, TtsEngine,
    TtsError, KOKORO_SAMPLE_RATE, MAX_CACHEABLE_CHARS, MAX_PHONEME_TOKENS, PIPER_SAMPLE_RATE,
    PIPER_VOICE_EN, PIPER_VOICE_ES, VOICE_EN, VOICE_ES,
};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use hound::{SampleFormat, WavReader};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;
use transcribe_rs::vad::{EnergyVad, Vad};

/// Builds a valid uncompressed 16-bit PCM WAV buffer in memory.
fn build_pcm16_wav(sample_rate: u32, channels: u16, frames: &[[i16; 2]]) -> Vec<u8> {
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = (frames.len() * usize::from(block_align)) as u32;
    let riff_len = 36 + data_len;

    let mut out = Vec::with_capacity((44 + data_len) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());

    for frame in frames {
        for sample in frame.iter().take(usize::from(channels)) {
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    out
}

fn default_models_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join(".config/alfred/models");
    if dir.join("kokoro/kokoro-v1.0.int8.onnx").is_file() {
        Some(dir)
    } else {
        None
    }
}

fn wav_rms(wav_bytes: &[u8]) -> (hound::WavSpec, usize, f32) {
    assert!(wav_bytes.len() >= 12);
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");

    let mut reader = WavReader::new(Cursor::new(wav_bytes)).expect("valid WAV");
    let spec = reader.spec();
    let samples: Vec<i16> = reader
        .samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .expect("readable PCM16 samples");
    let count = samples.len();
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s) / f64::from(i16::MAX);
            v * v
        })
        .sum();
    let rms = if count > 0 {
        (sum_sq / count as f64).sqrt() as f32
    } else {
        0.0
    };
    (spec, count, rms)
}

fn test_state(tmp: &TempDir) -> Arc<AppState> {
    let vault_root = tmp.path().join("vault");
    let config_dir = tmp.path().join("config");
    let static_dir = tmp.path().join("static");
    fs::create_dir_all(vault_root.join("10-Usuario")).expect("create 10-Usuario");
    fs::write(
        vault_root.join("10-Usuario/Perfil.md"),
        "---\ntipo: perfil\nestado: parcial\nactualizado: 2026-12-29\n---\n\n# Perfil\n",
    )
    .expect("write Perfil.md");
    fs::create_dir_all(&config_dir).expect("create config_dir");
    fs::create_dir_all(&static_dir).expect("create static_dir");

    let cfg = ServerConfig::with_roots(
        vault_root,
        config_dir,
        "127.0.0.1:0".to_string(),
        static_dir,
    );
    Arc::new(AppState::new(cfg).expect("init AppState"))
}

fn loopback_connect_info() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234))
}

#[tokio::test]
async fn tts_detects_es_en_override_and_hits_nvme_wav_cache() {
    assert_eq!(VOICE_ES, "em_alex");
    assert_eq!(VOICE_EN, "bm_george");
    assert_eq!(KOKORO_SAMPLE_RATE, 24_000);
    assert_eq!(MAX_CACHEABLE_CHARS, 240);
    assert_eq!(MAX_PHONEME_TOKENS, 510);

    let temp_models = TempDir::new().unwrap();
    let temp_cache = TempDir::new().unwrap();
    let tts = TtsEngine::new(temp_models.path(), temp_cache.path());

    assert_eq!(
        tts.pick_voice("Hola señor, todo en orden.", None),
        VOICE_ES
    );
    assert_eq!(
        tts.pick_voice("Hello sir, systems are ready.", None),
        VOICE_EN
    );
    assert_eq!(
        tts.pick_voice("Hello sir, systems are ready.", Some("af_heart")),
        "af_heart"
    );
    assert_eq!(
        tts.pick_voice("Hola señor, todo en orden.", Some("   ")),
        VOICE_ES
    );

    // Pre-seed NVMe disk cache using exact SHA-256 .wav cache path.
    let text = "Buenos días, señor.";
    let voice = tts.pick_voice(text, None);
    assert_eq!(voice, "em_alex");

    let key = TtsEngine::cache_key(&voice, text);
    assert_eq!(key.len(), 64);
    assert!(key.chars().all(|c| c.is_ascii_hexdigit()));

    let cache_path = tts.cache_path(&voice, text);
    assert_eq!(cache_path.extension().and_then(|e| e.to_str()), Some("wav"));

    let fake_wav = encode_wav_pcm16(&[0.0, 0.25, -0.25, 0.0], KOKORO_SAMPLE_RATE).unwrap();
    fs::write(&cache_path, &fake_wav).unwrap();

    // Must return cached bytes offline with cache_hit == true without touching ONNX models.
    let (bytes, chosen_voice, cache_hit) = tts.synthesize_wav(text, None).await.unwrap();
    assert!(cache_hit);
    assert_eq!(chosen_voice, "em_alex");
    assert_eq!(bytes, fake_wav);

    // Empty and markdown-only text are rejected cleanly.
    let err = tts.synthesize_wav("   ", None).await.unwrap_err();
    assert!(matches!(err, TtsError::EmptyText));

    let err_md = tts
        .synthesize_wav("***   `` [](https://example.com)", None)
        .await
        .unwrap_err();
    assert!(matches!(err_md, TtsError::EmptyText));

    // Path traversal voice overrides are rejected cleanly.
    for bad_voice in ["../secret", "a/b", "..", ".", "em_alex.bin", "a\\b"] {
        let err = tts
            .synthesize_wav("Hola señor.", Some(bad_voice))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TtsError::InvalidVoice(_)),
            "expected InvalidVoice for {bad_voice:?}, got {err:?}"
        );
    }
}

#[tokio::test]
async fn tts_reports_missing_models_and_voices_cleanly() {
    let temp_models = TempDir::new().unwrap();
    let temp_cache = TempDir::new().unwrap();
    let tts = TtsEngine::new(temp_models.path(), temp_cache.path());

    let status = tts.status();
    assert_eq!(status.engine, "kokoro-82m-int8");
    assert_eq!(status.kokoro_dir, temp_models.path().join("kokoro"));
    assert_eq!(
        status.model_path,
        temp_models.path().join("kokoro/kokoro-v1.0.int8.onnx")
    );
    assert!(!status.model_installed);
    assert!(status.voices_installed.is_empty());
    assert!(!status.ready);

    let err = tts
        .synthesize_wav("Hola señor, prueba sin modelo.", None)
        .await
        .unwrap_err();
    match err {
        TtsError::ModelNotInstalled { path } => assert_eq!(path, status.model_path),
        other => panic!("expected ModelNotInstalled for missing model, got {other:?}"),
    }

    // Create dummy ONNX model file without voice bins -> model_installed=true, ready=false.
    fs::create_dir_all(status.kokoro_dir.join("voices")).unwrap();
    fs::write(&status.model_path, b"dummy").unwrap();
    let status2 = tts.status();
    assert!(status2.model_installed);
    assert!(status2.voices_installed.is_empty());
    assert!(!status2.ready);

    let err_voice = tts
        .synthesize_wav("Hola señor, prueba sin voz.", None)
        .await
        .unwrap_err();
    match err_voice {
        TtsError::ModelNotInstalled { path } => {
            assert_eq!(path, status.kokoro_dir.join("voices/em_alex.bin"));
        }
        other => panic!("expected ModelNotInstalled for missing voice, got {other:?}"),
    }
}

#[test]
fn tts_strips_markdown_for_speech() {
    let input = "# Estado del sistema\n\n## Resumen\n\nTodo está **listo** y _operativo_ con __cero__ errores. Revisa `cargo test` y la [documentación oficial](https://example.com/guia_completa). Usa snake_case cuando corresponda.\n```rust\nfn main() {}\n```";
    let cleaned = strip_markdown(input);
    assert!(!cleaned.contains('#'), "cleaned={cleaned:?}");
    assert!(!cleaned.contains('*'), "cleaned={cleaned:?}");
    assert!(!cleaned.contains('`'), "cleaned={cleaned:?}");
    assert!(!cleaned.contains("https://"), "cleaned={cleaned:?}");
    assert!(!cleaned.contains('['), "cleaned={cleaned:?}");
    assert!(!cleaned.contains(']'), "cleaned={cleaned:?}");
    assert!(cleaned.contains("Estado del sistema"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("listo"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("operativo"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("cero"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("cargo test"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("documentación oficial"), "cleaned={cleaned:?}");
    assert!(cleaned.contains("snake case"), "cleaned={cleaned:?}");
    assert!(!cleaned.contains("rust\n"), "cleaned={cleaned:?}");
}

#[test]
fn tts_normalizes_and_tokenizes_ipa_to_kokoro_v1_ids() {
    // ASCII 'g' -> 'ɡ' (92) and all 6 ligatures mapped to exact Kokoro v1.0 IDs.
    let ids = tokenize_ipa("g tʃ dʒ ts dz tɕ dʑ $ ~");
    assert_eq!(
        ids,
        vec![
            92,  // g -> ɡ
            16,  // ' '
            133, // tʃ -> ʧ
            16,  // ' '
            82,  // dʒ -> ʤ
            16,  // ' '
            20,  // ts -> ʦ
            16,  // ' '
            18,  // dz -> ʣ
            16,  // ' '
            21,  // tɕ -> ʨ
            16,  // ' '
            19,  // dʑ -> ʥ
            16,  // ' '
            // '$' skipped (reserved pad/BOS/EOS token 0)
            16,
            // '~' skipped (not in Kokoro vocab)
        ]
    );

    // Cross-check every non-'$' entry in tokenizer.json if installed on this machine.
    if let Some(models_dir) = default_models_dir() {
        let tok_path = models_dir.join("kokoro/tokenizer.json");
        let raw = fs::read_to_string(&tok_path).expect("read tokenizer.json");
        let parsed: Value = serde_json::from_str(&raw).expect("parse tokenizer.json");
        let vocab = parsed["model"]["vocab"].as_object().expect("vocab map");
        let mut checked = 0usize;
        for (sym, val) in vocab {
            if sym == "$" {
                continue;
            }
            let expected = val.as_i64().expect("integer token id");
            let got = tokenize_ipa(sym);
            assert_eq!(got, vec![expected], "mismatch for symbol {sym:?}");
            checked += 1;
        }
        assert_eq!(checked, 114);
    }
}

#[test]
fn tts_chunks_long_token_sequences_and_encodes_valid_24khz_wav() {
    // Build a > 600-token sequence with sentence boundary token 4 ('.') and spaces (16).
    let mut seq = Vec::new();
    for sentence_idx in 0..5 {
        seq.extend(std::iter::repeat_n(43, 140)); // 'a'
        if sentence_idx < 4 {
            seq.push(4); // '.'
            seq.push(16); // ' '
        } else {
            seq.push(4); // '.'
        }
    }
    assert!(seq.len() > MAX_PHONEME_TOKENS);

    let chunks = chunk_tokens(&seq, 400);
    assert!(chunks.len() >= 2, "expected multiple chunks");
    for chunk in &chunks {
        assert!(!chunk.is_empty());
        assert!(chunk.len() <= 400, "chunk len {} > 400", chunk.len());
        assert!(chunk.len() < MAX_PHONEME_TOKENS);
    }
    // First chunk should break cleanly right at sentence boundary '.' (token 4).
    assert_eq!(chunks[0].last().copied(), Some(4));

    // Unspaced 900-token run must still hard-split safely under 400 tokens.
    let unspaced = vec![51i64; 900];
    let hard_chunks = chunk_tokens(&unspaced, 400);
    assert_eq!(hard_chunks.len(), 3);
    assert_eq!(hard_chunks[0].len(), 400);
    assert_eq!(hard_chunks[1].len(), 400);
    assert_eq!(hard_chunks[2].len(), 100);

    // WAV encoder clamps out-of-range values and converts NaN to 0.
    let wav = encode_wav_pcm16(&[0.0, 1.5, -1.5, f32::NAN, 0.5], KOKORO_SAMPLE_RATE).unwrap();
    let (spec, count, _) = wav_rms(&wav);
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 24_000);
    assert_eq!(spec.bits_per_sample, 16);
    assert_eq!(spec.sample_format, SampleFormat::Int);
    assert_eq!(count, 5);

    let decoded: Vec<i16> = WavReader::new(Cursor::new(&wav))
        .unwrap()
        .samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(decoded[0], 0);
    assert_eq!(decoded[1], i16::MAX);
    assert_eq!(decoded[2], -i16::MAX);
    assert_eq!(decoded[3], 0);
    assert!(decoded[4] > 16_000 && decoded[4] < 17_000);
}

#[tokio::test]
async fn tts_synthesizes_real_kokoro_es_and_en_when_models_present() {
    let Some(models_dir) = default_models_dir() else {
        eprintln!("skipping real Kokoro synthesis test: model not installed");
        return;
    };

    let temp_cache = TempDir::new().unwrap();
    let tts = TtsEngine::new(&models_dir, temp_cache.path());
    let status = tts.status();
    assert!(status.model_installed);
    assert!(status.ready, "expected ready=true, status={status:?}");

    // Spanish synthesis -> em_alex (explicit Kokoro voice fallback)
    let es_text = "Hola señor, todos los sistemas de Alfred están listos.";
    let (es_wav, es_voice, es_hit) = tts.synthesize_wav(es_text, Some(VOICE_ES)).await.unwrap();
    assert!(!es_hit);
    assert_eq!(es_voice, VOICE_ES);
    let (es_spec, es_samples, es_rms) = wav_rms(&es_wav);
    assert_eq!(es_spec.channels, 1);
    assert_eq!(es_spec.sample_rate, 24_000);
    assert_eq!(es_spec.bits_per_sample, 16);
    assert!(es_samples > 12_000, "unexpectedly short ES audio: {es_samples}");
    assert!(es_rms > 0.005, "ES audio RMS too low (near silence): {es_rms}");

    // Second call must hit NVMe cache with 0o600 permissions.
    let cache_path = tts.cache_path(&es_voice, es_text);
    assert!(cache_path.is_file());
    #[cfg(unix)]
    {
        let mode = fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0o600 cache file mode, got {mode:o}");
    }
    let (es_wav2, es_voice2, es_hit2) = tts.synthesize_wav(es_text, Some(VOICE_ES)).await.unwrap();
    assert!(es_hit2);
    assert_eq!(es_voice2, VOICE_ES);
    assert_eq!(es_wav2, es_wav);

    // English synthesis -> bm_george (explicit Kokoro voice fallback)
    let en_text = "Good morning sir, all local systems are ready for your command.";
    let (en_wav, en_voice, en_hit) = tts.synthesize_wav(en_text, Some(VOICE_EN)).await.unwrap();
    assert!(!en_hit);
    assert_eq!(en_voice, VOICE_EN);
    let (en_spec, en_samples, en_rms) = wav_rms(&en_wav);
    assert_eq!(en_spec.channels, 1);
    assert_eq!(en_spec.sample_rate, 24_000);
    assert_eq!(en_spec.bits_per_sample, 16);
    assert!(en_samples > 12_000, "unexpectedly short EN audio: {en_samples}");
    assert!(en_rms > 0.005, "EN audio RMS too low (near silence): {en_rms}");

    // Long utterance (> 510 phoneme tokens) exercises multi-chunk synthesis end-to-end.
    let long_sentence = "Hola señor, este es un mensaje extenso para comprobar la segmentación automática en fragmentos seguros sin superar el límite de quinientos diez tokens de Kokoro. ";
    let long_text = long_sentence.repeat(5);
    let (long_wav, long_voice, long_hit) = tts
        .synthesize_wav(&long_text, Some(VOICE_ES))
        .await
        .unwrap();
    assert!(!long_hit);
    assert_eq!(long_voice, VOICE_ES);
    let (_, long_samples, long_rms) = wav_rms(&long_wav);
    assert!(long_samples > es_samples * 5, "long audio seems truncated: {long_samples}");
    assert!(long_rms > 0.005, "long audio RMS too low: {long_rms}");
}

#[tokio::test]
async fn voice_controller_status_and_speak_return_wav_and_error_codes() {
    let tmp = TempDir::new().unwrap();
    let state = test_state(&tmp);
    let tts_cache_dir = state.config.tts_cache_dir.clone();
    let app = build_app(Arc::clone(&state));

    // GET /v1/alfred/voice/status includes Kokoro TtsStatus fields.
    let mut status_req = Request::builder()
        .uri("/v1/alfred/voice/status")
        .body(Body::empty())
        .unwrap();
    status_req.extensions_mut().insert(loopback_connect_info());
    let status_resp = app.clone().oneshot(status_req).await.unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_body = status_resp.into_body().collect().await.unwrap().to_bytes();
    let status_json: Value = serde_json::from_slice(&status_body).unwrap();
    assert_eq!(status_json["tts"]["engine"], "kokoro-82m-int8");
    assert_eq!(status_json["tts"]["model_installed"], false);
    assert_eq!(status_json["tts"]["ready"], false);
    assert_eq!(
        status_json["tts"]["cache_dir"],
        tts_cache_dir.to_string_lossy().as_ref()
    );

    // POST /v1/alfred/voice/speak with empty text -> 400 Bad Request.
    let mut empty_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/voice/speak")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "text": "   " }).to_string()))
        .unwrap();
    empty_req.extensions_mut().insert(loopback_connect_info());
    let empty_resp = app.clone().oneshot(empty_req).await.unwrap();
    assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);

    // POST /v1/alfred/voice/speak with missing model -> 503 Service Unavailable.
    let mut missing_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/voice/speak")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "text": "Hola señor." }).to_string()))
        .unwrap();
    missing_req.extensions_mut().insert(loopback_connect_info());
    let missing_resp = app.clone().oneshot(missing_req).await.unwrap();
    assert_eq!(missing_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Pre-seed cached WAV -> 200 OK, audio/wav, X-Alfred-Voice, X-Alfred-Cache-Hit=true.
    let text = "Buenos días, señor.";
    let voice = state.voice.tts.pick_voice(text, None);
    let cache_path = state.voice.tts.cache_path(&voice, text);
    fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
    let fake_wav = encode_wav_pcm16(&[0.0, 0.25, -0.25], KOKORO_SAMPLE_RATE).unwrap();
    fs::write(&cache_path, &fake_wav).unwrap();

    let mut speak_req = Request::builder()
        .method("POST")
        .uri("/v1/alfred/voice/speak")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "text": text }).to_string()))
        .unwrap();
    speak_req.extensions_mut().insert(loopback_connect_info());
    let speak_resp = app.oneshot(speak_req).await.unwrap();
    assert_eq!(speak_resp.status(), StatusCode::OK);
    assert_eq!(
        speak_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "audio/wav"
    );
    assert_eq!(
        speak_resp.headers().get("X-Alfred-Voice").unwrap(),
        "em_alex"
    );
    assert_eq!(
        speak_resp.headers().get("X-Alfred-Cache-Hit").unwrap(),
        "true"
    );
    let body = speak_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), fake_wav.as_slice());
}

#[test]
fn stt_decodes_48khz_stereo_wav_to_16khz_mono_f32() {
    let sample_rate = 48_000u32;
    let duration_frames = 48_000usize; // 1.0 second
    let freq_hz = 440.0f32;
    let mut frames = Vec::with_capacity(duration_frames);
    for n in 0..duration_frames {
        let t = n as f32 / sample_rate as f32;
        let sample = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.5;
        let q = (sample * i16::MAX as f32) as i16;
        frames.push([q, q]);
    }
    let wav_bytes = build_pcm16_wav(sample_rate, 2, &frames);

    let pcm = decode_to_16khz_mono_f32(&wav_bytes, "audio/wav").unwrap();
    assert_eq!(TARGET_SAMPLE_RATE, 16_000);
    assert!(
        (pcm.len() as i64 - 16_000).abs() <= 4,
        "expected ~16000 samples, got {}",
        pcm.len()
    );
    let peak = pcm.iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
    assert!(
        (0.45..=0.55).contains(&peak),
        "expected peak ~0.5, got {peak}"
    );
    assert!(pcm.iter().all(|s| (-1.0..=1.0).contains(s)));

    assert!(matches!(
        decode_to_16khz_mono_f32(&[], "audio/wav"),
        Err(SttError::InvalidAudio(_))
    ));
    assert!(matches!(
        decode_to_16khz_mono_f32(b"not valid audio data", "audio/webm"),
        Err(SttError::InvalidAudio(_))
    ));
}

fn ogg_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn build_ogg_page(
    serial: u32,
    seq: u32,
    header_type: u8,
    granule_pos: u64,
    packets: &[&[u8]],
) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for pkt in packets {
        let mut remaining = pkt.len();
        while remaining >= 255 {
            lacing.push(255u8);
            remaining -= 255;
        }
        lacing.push(remaining as u8);
        body.extend_from_slice(pkt);
    }

    let mut page = Vec::with_capacity(27 + lacing.len() + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(header_type);
    page.extend_from_slice(&granule_pos.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes());
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    page.extend_from_slice(&body);

    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn build_ogg_opus_1s_stereo() -> Vec<u8> {
    let serial = 0x1234_5678u32;
    let opus_head: [u8; 19] = [
        b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 2, 0x00, 0x00, 0x80, 0xBB, 0x00, 0x00,
        0x00, 0x00, 0,
    ];
    let mut opus_tags = Vec::new();
    opus_tags.extend_from_slice(b"OpusTags");
    let vendor = b"alfred-test";
    opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    opus_tags.extend_from_slice(&0u32.to_le_bytes());

    let packet = [0xFCu8, 0xFF, 0xFE];
    let packets: Vec<&[u8]> = vec![&packet; 50];

    let mut stream = Vec::new();
    stream.extend_from_slice(&build_ogg_page(serial, 0, 0x02, 0, &[&opus_head]));
    stream.extend_from_slice(&build_ogg_page(serial, 1, 0x00, 0, &[&opus_tags]));
    stream.extend_from_slice(&build_ogg_page(serial, 2, 0x04, 48_000, &packets));
    stream
}

#[test]
fn smoothed_vad_respects_onset_and_prefill_order() {
    let mut vad = build_smoothed_vad(Box::new(EnergyVad::new(SILERO_FRAME_SAMPLES, 0.1)));
    let silence = vec![0.0f32; SILERO_FRAME_SAMPLES];
    let speech = vec![0.5f32; SILERO_FRAME_SAMPLES];

    for _ in 0..15 {
        assert!(!vad.is_speech(&silence).unwrap());
    }

    assert!(!vad.is_speech(&speech).unwrap());
    assert!(vad.is_speech(&speech).unwrap());

    let prefill = vad.drain_prefill();
    assert_eq!(prefill.len(), 15 * SILERO_FRAME_SAMPLES);
}

#[test]
fn stt_decodes_ogg_opus_to_16khz_mono_f32() {
    let ogg_opus = build_ogg_opus_1s_stereo();
    let pcm = decode_to_16khz_mono_f32(&ogg_opus, "audio/ogg;codecs=opus").unwrap();
    assert!(
        (pcm.len() as i64 - 16_000).abs() <= 32,
        "expected ~16000 mono samples from 1s Ogg/Opus, got {}",
        pcm.len()
    );
    assert!(pcm.iter().all(|s| (-1.0..=1.0).contains(s)));
}

#[tokio::test]
async fn stt_reports_missing_models_cleanly_without_panicking() {
    let temp_models = TempDir::new().unwrap();
    let stt = SttEngine::new(temp_models.path());

    let status = stt.status();
    assert!(!status.parakeet_installed);
    assert!(!status.vad_installed);
    assert!(status.parakeet_dir.starts_with(temp_models.path()));
    assert!(status.silero_vad_path.starts_with(temp_models.path()));

    let wav_bytes = build_pcm16_wav(16_000, 1, &[[1000, 0]; 1600]);
    let err = stt.transcribe(&wav_bytes, "audio/wav").await.unwrap_err();
    match err {
        SttError::ModelNotInstalled { path } => {
            assert_eq!(path, status.parakeet_dir);
            assert!(Path::new(&path).starts_with(temp_models.path()));
        }
        other => panic!("expected ModelNotInstalled, got {other:?}"),
    }
}

#[test]
fn piper_tokenize_ipa_interleaves_bos_pad_eos_and_handles_diphthongs() {
    let mut map = std::collections::HashMap::new();
    map.insert("_".to_string(), vec![0i64]);
    map.insert("^".to_string(), vec![1i64]);
    map.insert("$".to_string(), vec![2i64]);
    map.insert(" ".to_string(), vec![3i64]);
    map.insert("a".to_string(), vec![14i64]);
    map.insert("h".to_string(), vec![20i64]);
    map.insert("ɪ".to_string(), vec![60i64]);
    map.insert("aɪ".to_string(), vec![101i64]);

    // "haɪ a" -> BOS(1), pad(0), 'h'(20), pad(0), 'aɪ'(101), pad(0), ' '(3), pad(0), 'a'(14), pad(0), EOS(2)
    let ids = tokenize_piper_ipa("haɪ a", &map);
    assert_eq!(ids, vec![1, 0, 20, 0, 101, 0, 3, 0, 14, 0, 2]);
}

#[tokio::test]
async fn piper_synthesizes_es_and_en_under_one_second_when_warm() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let models_dir = PathBuf::from(home).join(".config/alfred/models");
    if !models_dir
        .join("piper/es_MX-ald-medium.onnx")
        .is_file()
        || !models_dir
            .join("piper/en_GB-alan-medium.onnx")
            .is_file()
    {
        return;
    }

    let temp_cache = TempDir::new().unwrap();
    let tts = TtsEngine::new(&models_dir, temp_cache.path());
    let status = tts.status();
    assert_eq!(status.engine, "piper-vits");
    assert!(status.ready);

    tts.warm_up().await;

    let t_es = std::time::Instant::now();
    let (wav_es, voice_es, hit_es) = tts
        .synthesize_wav("Buenos días señor, sistemas listos para operar.", None)
        .await
        .expect("Piper ES synthesis");
    let elapsed_es = t_es.elapsed();
    assert!(!hit_es);
    assert_eq!(voice_es, PIPER_VOICE_ES);
    let (spec_es, samples_es, rms_es) = wav_rms(&wav_es);
    assert_eq!(spec_es.sample_rate, PIPER_SAMPLE_RATE);
    assert_eq!(spec_es.channels, 1);
    assert!(samples_es > 4000, "too few ES samples: {samples_es}");
    assert!(rms_es > 0.005, "ES audio too quiet: rms={rms_es}");
    assert!(
        elapsed_es.as_secs_f32() < 1.0,
        "Piper ES latency too high: {elapsed_es:?}"
    );

    let t_en = std::time::Instant::now();
    let (wav_en, voice_en, hit_en) = tts
        .synthesize_wav("Good morning sir, all systems are ready.", None)
        .await
        .expect("Piper EN synthesis");
    let elapsed_en = t_en.elapsed();
    assert!(!hit_en);
    assert_eq!(voice_en, PIPER_VOICE_EN);
    let (spec_en, samples_en, rms_en) = wav_rms(&wav_en);
    assert_eq!(spec_en.sample_rate, PIPER_SAMPLE_RATE);
    assert_eq!(spec_en.channels, 1);
    assert!(samples_en > 4000, "too few EN samples: {samples_en}");
    assert!(rms_en > 0.005, "EN audio too quiet: rms={rms_en}");
    assert!(
        elapsed_en.as_secs_f32() < 1.0,
        "Piper EN latency too high: {elapsed_en:?}"
    );
}
