use crate::config::{AppConfig, ModelConfig, ProviderKind};
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

pub fn build_http_client(cfg: &AppConfig) -> Result<Client> {
    let mut builder = Client::builder().timeout(std::time::Duration::from_secs(15));
    if cfg.use_proxy && !cfg.proxy.trim().is_empty() {
        builder = builder.proxy(reqwest::Proxy::all(cfg.proxy.trim())?);
    }
    Ok(builder.build()?)
}

/// 1. STT: Groq Whisper Turbo
pub async fn transcribe_groq(cfg: &AppConfig, wav_bytes: Vec<u8>, lang: &str) -> Result<String> {
    if cfg.groq_api_key.trim().is_empty() {
        return Err(anyhow!("Не задан Groq API Key в настройках"));
    }
    let client = build_http_client(cfg)?;
    let part = reqwest::multipart::Part::bytes(wav_bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")?;

    let form = reqwest::multipart::Form::new()
        .text("model", "whisper-large-v3-turbo")
        .text("language", lang.to_string())
        .text("response_format", "json")
        .part("file", part);

    let resp = client
        .post("https://api.groq.com/openai/v1/audio/transcriptions")
        .bearer_auth(cfg.groq_api_key.trim())
        .multipart(form)
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow!("Groq STT error: {}", resp.status()));
    }
    let val: serde_json::Value = resp.json().await?;
    Ok(val["text"].as_str().unwrap_or("").trim().to_string())
}

/// 2. LLM Router с поддержкой Gemma 4 (Gemini API), OpenAI-compatible и авто-фоллбэка
pub async fn translate_with_router(cfg: &AppConfig, text: &str) -> Result<String> {
    if cfg.models.is_empty() {
        return Err(anyhow!("Список моделей пуст"));
    }
    let system_prompt = cfg.build_system_prompt();
    let start_idx = cfg.active_model_index.min(cfg.models.len() - 1);

    let mut indices = vec![start_idx];
    if cfg.auto_fallback {
        for i in 0..cfg.models.len() {
            if i != start_idx {
                indices.push(i);
            }
        }
    }

    let mut last_err = anyhow!("Неизвестная ошибка LLM");
    for idx in indices {
        let model = &cfg.models[idx];
        if model.api_key.trim().is_empty() {
            continue;
        }
        match call_llm(cfg, model, &system_prompt, text).await {
            Ok(out) if !out.trim().is_empty() => return Ok(out.trim().to_string()),
            Ok(_) => last_err = anyhow!("Пустой ответ от {}", model.name),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

async fn call_llm(
    cfg: &AppConfig,
    model: &ModelConfig,
    system_prompt: &str,
    user_text: &str,
) -> Result<String> {
    let client = build_http_client(cfg)?;
    match model.provider {
        ProviderKind::Gemini => {
            let url = format!(
                "{}/models/{}:generateContent?key={}",
                model.base_url.trim_end_matches('/'),
                model.model_id,
                model.api_key.trim()
            );
            let body = json!({
                "system_instruction": { "parts": [{ "text": system_prompt }] },
                "contents": [{ "role": "user", "parts": [{ "text": user_text }] }],
                "generationConfig": { "temperature": 0.7 }
            });
            let resp = client.post(url).json(&body).send().await?;
            if !resp.status().is_success() {
                return Err(anyhow!("Gemini error: {}", resp.status()));
            }
            let val: serde_json::Value = resp.json().await?;
            let out = val["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string();
            Ok(out)
        }
        ProviderKind::OpenaiCompat => {
            let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
            let body = json!({
                "model": model.model_id,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_text }
                ],
                "temperature": 0.7
            });
            let resp = client
                .post(url)
                .bearer_auth(model.api_key.trim())
                .json(&body)
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(anyhow!("OpenAI-compat error: {}", resp.status()));
            }
            let val: serde_json::Value = resp.json().await?;
            let out = val["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string();
            Ok(out)
        }
    }
}

/// 3. Microsoft Edge TTS (WebSocket, бесплатный, поддержка pitch и rate)
pub async fn synthesize_edge_tts(
    text: &str,
    voice: &str,
    pitch_hz: i32,
    rate_percent: i32,
) -> Result<Vec<u8>> {
    let url = "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4";
    let mut request = url.into_client_request()?;
    request.headers_mut().insert(
        "User-Agent",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 Edg/120.0.0.0".parse()?,
    );

    let (mut ws, _) = tokio_tungstenite::connect_async(request).await?;
    let req_id = Uuid::new_v4().simple().to_string();
    let timestamp = chrono::Utc::now().to_rfc2822();

    let config_msg = format!(
        "X-Timestamp:{}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n\
         {{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"audio-24khz-48kbitrate-mono-mp3\"}}}}}}}}",
        timestamp
    );
    ws.send(Message::Text(config_msg)).await?;

    let pitch_str = if pitch_hz >= 0 {
        format!("+{}Hz", pitch_hz)
    } else {
        format!("{}Hz", pitch_hz)
    };
    let rate_str = if rate_percent >= 0 {
        format!("+{}%", rate_percent)
    } else {
        format!("{}%", rate_percent)
    };

    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");

    let ssml = format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'>\
         <voice name='{}'><prosody pitch='{}' rate='{}'>{}</prosody></voice></speak>",
        voice, pitch_str, rate_str, escaped
    );

    let ssml_msg = format!(
        "X-RequestId:{}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{}\r\nPath:ssml\r\n\r\n{}",
        req_id, timestamp, ssml
    );
    ws.send(Message::Text(ssml_msg)).await?;

    let mut audio_bytes = Vec::new();
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Binary(bin) => {
                if let Some(pos) = bin.windows(11).position(|w| w == b"Path:audio\r") {
                    if let Some(body_start) = bin[pos..].windows(4).position(|w| w == b"\r\n\r\n") {
                        audio_bytes.extend_from_slice(&bin[pos + body_start + 4..]);
                    }
                }
            }
            Message::Text(txt) => {
                if txt.contains("Path:turn.end") {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    if audio_bytes.is_empty() {
        return Err(anyhow!("Edge TTS вернул пустой аудиопоток"));
    }
    Ok(audio_bytes)
}
