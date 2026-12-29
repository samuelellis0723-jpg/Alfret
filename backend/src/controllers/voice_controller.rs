use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::models::{api_error, SpeakReq};
use crate::services::voice::{SttError, TtsError};

pub async fn voice_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let stt = state.voice.stt.status();
    let tts = state.voice.tts.status();
    Json(json!({
        "stt": stt,
        "tts": {
            "engine": tts.engine,
            "kokoro_dir": tts.kokoro_dir,
            "model_path": tts.model_path,
            "model_installed": tts.model_installed,
            "voices_installed": tts.voices_installed,
            "ready": tts.ready,
            "enabled": tts.ready,
            "cache_dir": state.config.tts_cache_dir,
        }
    }))
}

pub async fn voice_transcribe(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Response {
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut mime = "audio/wav".to_string();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or_default().to_string();
        if name == "audio" || name == "file" {
            if let Some(ct) = field.content_type() {
                mime = ct.to_string();
            }
            match field.bytes().await {
                Ok(b) => {
                    audio_bytes = Some(b.to_vec());
                    break;
                }
                Err(err) => {
                    return api_error(
                        StatusCode::BAD_REQUEST,
                        &format!("failed to read multipart audio: {err}"),
                    );
                }
            }
        }
    }

    let Some(bytes) = audio_bytes else {
        return api_error(StatusCode::BAD_REQUEST, "missing 'audio' or 'file' field");
    };

    match state.voice.stt.transcribe(&bytes, &mime).await {
        Ok(transcript) => Json(transcript).into_response(),
        Err(SttError::ModelNotInstalled { path }) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("STT model not installed at {}", path.display()),
        ),
        Err(err) => api_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

pub async fn voice_speak(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SpeakReq>,
) -> Response {
    match state
        .voice
        .tts
        .synthesize_wav(&req.text, req.voice.as_deref())
        .await
    {
        Ok((wav_bytes, chosen_voice, cache_hit)) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
            if let Ok(val) = HeaderValue::from_str(&chosen_voice) {
                headers.insert("X-Alfred-Voice", val);
            }
            headers.insert(
                "X-Alfred-Cache-Hit",
                HeaderValue::from_static(if cache_hit { "true" } else { "false" }),
            );
            (StatusCode::OK, headers, Body::from(wav_bytes)).into_response()
        }
        Err(TtsError::EmptyText) => api_error(StatusCode::BAD_REQUEST, "text cannot be empty"),
        Err(TtsError::InvalidVoice(msg)) => api_error(StatusCode::BAD_REQUEST, &msg),
        Err(TtsError::ModelNotInstalled { path }) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("TTS model or voice not installed at {}", path.display()),
        ),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}
