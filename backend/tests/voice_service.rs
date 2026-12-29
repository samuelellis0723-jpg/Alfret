use std::fs;
use std::path::Path;

use alfred_server::services::voice::stt::{
    build_smoothed_vad, decode_to_16khz_mono_f32, SttEngine, SttError, SILERO_FRAME_SAMPLES,
    TARGET_SAMPLE_RATE,
};
use alfred_server::services::voice::tts::{
    build_ssml, compute_sec_ms_gec, TtsEngine, TtsError, VOICE_EN, VOICE_ES,
};
use tempfile::TempDir;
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

#[tokio::test]
async fn tts_detects_es_en_and_hits_nvme_cache() {
    let temp_cache = TempDir::new().unwrap();
    let tts = TtsEngine::new(temp_cache.path());

    assert_eq!(
        tts.pick_voice("Hola señor, todo en orden.", None),
        VOICE_ES
    );
    assert_eq!(
        tts.pick_voice("Hello sir, systems are ready.", None),
        VOICE_EN
    );
    assert_eq!(
        tts.pick_voice("Hello sir, systems are ready.", Some("es-MX-DaliaNeural")),
        "es-MX-DaliaNeural"
    );
    assert_eq!(
        tts.pick_voice("Hola señor, todo en orden.", Some("   ")),
        VOICE_ES
    );

    // Pre-seed NVMe disk cache using exact SHA-256 cache path.
    let text = "Buenos días, señor.";
    let voice = tts.pick_voice(text, None);
    assert_eq!(voice, "es-MX-JorgeNeural");

    let key = TtsEngine::cache_key(&voice, text);
    assert!(key.len() >= 16);
    assert!(key.chars().all(|c| c.is_ascii_hexdigit()));

    let cache_path = tts.cache_path(&voice, text);
    let fake_mp3 = b"ID3\x03\x00\x00\x00\x00\x00\x00FAKE_MP3_PAYLOAD".to_vec();
    fs::write(&cache_path, &fake_mp3).unwrap();

    // Must return cached bytes offline with cache_hit == true.
    let (bytes, chosen_voice, cache_hit) = tts.synthesize_mp3(text, None).await.unwrap();
    assert!(cache_hit);
    assert_eq!(chosen_voice, "es-MX-JorgeNeural");
    assert_eq!(bytes, fake_mp3);

    // Empty text is rejected cleanly.
    let err = tts.synthesize_mp3("   ", None).await.unwrap_err();
    assert!(matches!(err, TtsError::EmptyText));
}

#[test]
fn tts_sec_ms_gec_is_deterministic_and_ssml_escapes_xml() {
    // Two timestamps within the same 5-minute (300 s) window must produce the same token.
    let t0 = 1_735_440_000u64; // divisible by 300
    let t1 = t0 + 123;
    let t_next_window = t0 + 300;

    let g0 = compute_sec_ms_gec(t0);
    let g1 = compute_sec_ms_gec(t1);
    let g_next = compute_sec_ms_gec(t_next_window);

    assert_eq!(g0.len(), 64);
    assert!(g0
        .chars()
        .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)));
    assert_eq!(g0, g1);
    assert_ne!(g0, g_next);

    // Known SHA-256 reference for t0 = 1_735_440_000:
    // (1_735_440_000 + 11_644_473_600) * 10_000_000 = 133799136000000000
    // SHA256("1337991360000000006A5AA1D4EAFF4E9FB37E23D68491D6F4") uppercase.
    assert_eq!(
        g0,
        "6051A7D781FCB8D1BCE6C11AA36D80C8D19E9A6B622EA1C62E4C25A8B2030613"
    );
    let ssml = build_ssml("A & B < C > \"D\" 'E'", "es-MX-JorgeNeural");
    assert!(ssml.contains("xml:lang='es-MX'"));
    assert!(ssml.contains("name='es-MX-JorgeNeural'"));
    assert!(ssml.contains("rate='+0%'"));
    assert!(ssml.contains("pitch='+0Hz'"));
    assert!(ssml.contains("A &amp; B &lt; C &gt; &quot;D&quot; &apos;E&apos;"));
    assert!(!ssml.contains("< C >"));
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
        // Left = +q, Right = q (mono mix should preserve ~0.5 peak)
        frames.push([q, q]);
    }
    let wav_bytes = build_pcm16_wav(sample_rate, 2, &frames);

    let pcm = decode_to_16khz_mono_f32(&wav_bytes, "audio/wav").unwrap();
    assert_eq!(TARGET_SAMPLE_RATE, 16_000);
    // 1.0s at 16 kHz should be ~16,000 samples.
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

    // Empty and corrupt bytes produce InvalidAudio cleanly.
    assert!(matches!(
        decode_to_16khz_mono_f32(&[], "audio/wav"),
        Err(SttError::InvalidAudio(_))
    ));
    assert!(matches!(
        decode_to_16khz_mono_f32(b"not valid audio data", "audio/webm"),
        Err(SttError::InvalidAudio(_))
    ));
}

/// Computes the standard Ogg CRC-32 (polynomial 0x04C11DB7, non-reflected).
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

/// Serializes one Ogg page containing the supplied packet payloads.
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
    page.push(0); // version
    page.push(header_type);
    page.extend_from_slice(&granule_pos.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    page.extend_from_slice(&body);

    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

/// Builds a valid RFC 7845 Ogg Opus stream with 50 × 20 ms Fullband stereo frames (1.0 s).
fn build_ogg_opus_1s_stereo() -> Vec<u8> {
    let serial = 0x1234_5678u32;
    let opus_head: [u8; 19] = [
        b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', // magic
        1,    // version
        2,    // stereo
        0x00, 0x00, // pre-skip = 0 samples (LE) for exact 1.0 s check
        0x80, 0xBB, 0x00, 0x00, // input sample rate = 48000 Hz (LE)
        0x00, 0x00, // output gain = 0 dB
        0,    // mapping family 0
    ];
    let mut opus_tags = Vec::new();
    opus_tags.extend_from_slice(b"OpusTags");
    let vendor = b"alfred-test";
    opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    opus_tags.extend_from_slice(&0u32.to_le_bytes()); // 0 user comments

    // Valid RFC 6716 20 ms Fullband stereo CELT silence packet (decodes to 960 frames @ 48 kHz).
    let packet = [0xFCu8, 0xFF, 0xFE];
    let packets: Vec<&[u8]> = vec![&packet; 50];

    let mut stream = Vec::new();
    stream.extend_from_slice(&build_ogg_page(serial, 0, 0x02, 0, &[&opus_head])); // BOS
    stream.extend_from_slice(&build_ogg_page(serial, 1, 0x00, 0, &[&opus_tags]));
    stream.extend_from_slice(&build_ogg_page(serial, 2, 0x04, 48_000, &packets)); // EOS
    stream
}

#[test]
fn smoothed_vad_respects_onset_and_prefill_order() {
    let mut vad = build_smoothed_vad(Box::new(EnergyVad::new(SILERO_FRAME_SAMPLES, 0.1)));
    let silence = vec![0.0f32; SILERO_FRAME_SAMPLES];
    let speech = vec![0.5f32; SILERO_FRAME_SAMPLES];

    // Feed 15 silent prefill frames.
    for _ in 0..15 {
        assert!(!vad.is_speech(&silence).unwrap());
    }

    // Onset requires 2 consecutive speech frames (60 ms), NOT 15!
    assert!(!vad.is_speech(&speech).unwrap());
    assert!(vad.is_speech(&speech).unwrap());

    // Prefill retains 15 prior frames (14 silent + 1st speech frame = 15 * 480 samples).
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
