use crate::config::{AppConfig, ModelConfig, ProviderKind};
use anyhow::{anyhow, Result};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use std::sync::{OnceLock, RwLock};
use uuid::Uuid;

#[cfg(windows)]
fn get_windows_system_proxy() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let settings = hkcu
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        .ok()?;
    let enabled: u32 = settings.get_value("ProxyEnable").unwrap_or(0);
    if enabled != 1 {
        return None;
    }
    let server: String = settings.get_value("ProxyServer").ok()?;
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }

    let addr = if trimmed.contains('=') {
        trimmed
            .split(';')
            .find_map(|part| {
                let (k, v) = part.split_once('=')?;
                if k.eq_ignore_ascii_case("https") || k.eq_ignore_ascii_case("http") {
                    Some(v.trim())
                } else {
                    None
                }
            })
            .unwrap_or(trimmed)
    } else {
        trimmed
    };

    if addr.contains("://") {
        Some(addr.to_string())
    } else {
        Some(format!("http://{}", addr))
    }
}

#[cfg(not(windows))]
fn get_windows_system_proxy() -> Option<String> {
    None
}

fn get_active_proxy(cfg: &AppConfig) -> Option<String> {
    if cfg.use_proxy && !cfg.proxy.trim().is_empty() {
        return Some(cfg.proxy.trim().to_string());
    }
    if let Ok(p) = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("HTTP_PROXY")) {
        if !p.trim().is_empty() {
            return Some(p.trim().to_string());
        }
    }
    get_windows_system_proxy()
}

const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 30;
const TTS_HTTP_TIMEOUT_SECS: u64 = 10;

/// Переиспользуемый HTTP-клиент: пул соединений и TLS-сессии живут между запросами
/// (иначе на каждый запрос — новый хендшейк, +100–300 мс к задержке фразы).
/// Пересоздаётся только при смене активного прокси.
static HTTP_CLIENT: RwLock<Option<(Option<String>, Client)>> = RwLock::new(None);

pub fn build_http_client(cfg: &AppConfig) -> Result<Client> {
    let proxy = get_active_proxy(cfg);
    if let Ok(guard) = HTTP_CLIENT.read() {
        if let Some((cached_proxy, client)) = guard.as_ref() {
            if cached_proxy.as_deref() == proxy.as_deref() {
                return Ok(client.clone());
            }
        }
    }
    let mut builder = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS));
    if let Some(proxy_url) = &proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
    }
    let client = builder.build()?;
    if let Ok(mut guard) = HTTP_CLIENT.write() {
        *guard = Some((proxy, client.clone()));
    }
    Ok(client)
}

/// Единый клиент для локального TTS (всегда напрямую, без прокси).
fn local_tts_client() -> Result<&'static Client> {
    static LOCAL_TTS_CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = LOCAL_TTS_CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(12))
        .build()?;
    let _ = LOCAL_TTS_CLIENT.set(client);
    LOCAL_TTS_CLIENT
        .get()
        .ok_or_else(|| anyhow!("Не удалось создать HTTP-клиент локального TTS"))
}

static CACHED_GEMINI_MODELS: RwLock<Vec<(String, Vec<String>)>> = RwLock::new(Vec::new());

/// Автоматически запрашивает у Google AI Studio список актуальных моделей для конкретного ключа,
/// чтобы не зависеть от устаревших названий (404 Not Found).
async fn discover_gemini_flash_models(client: &Client, api_key: &str) -> Vec<String> {
    if let Ok(guard) = CACHED_GEMINI_MODELS.read() {
        if let Some((_, list)) = guard.iter().find(|(k, _)| k == api_key) {
            if !list.is_empty() {
                return list.clone();
            }
        }
    }

    let mut found: Vec<String> = Vec::new();
    let list_url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models?key={}",
        api_key
    );

    if let Ok(resp) = client.get(&list_url).send().await {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<serde_json::Value>().await {
                if let Some(models) = val["models"].as_array() {
                    for m in models {
                        let supports_gen = m["supportedGenerationMethods"]
                            .as_array()
                            .map(|arr| arr.iter().any(|v| v.as_str() == Some("generateContent")))
                            .unwrap_or(false);
                        if !supports_gen {
                            continue;
                        }
                        let raw_name = m["name"].as_str().unwrap_or("");
                        let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                        let low = id.to_lowercase();
                        // Берём мультимодальные Gemini Flash модели (без image/tts/embedding/vision-only)
                        if low.starts_with("gemini-")
                            && low.contains("flash")
                            && !low.contains("image")
                            && !low.contains("tts")
                            && !low.contains("embedding")
                            && !low.contains("2.0")
                            && !low.contains("omni")
                        {
                            found.push(id.to_string());
                        }
                    }
                }
            }
        }
    }

    // Сортируем: сначала gemini-flash-latest, затем более новые версии по убыванию (например 3.x -> 2.5)
    found.sort_by(|a, b| {
        let a_latest = a == "gemini-flash-latest";
        let b_latest = b == "gemini-flash-latest";
        b_latest.cmp(&a_latest).then_with(|| b.cmp(a))
    });
    found.dedup();

    if found.is_empty() {
        found = vec![
            "gemini-flash-latest".to_string(),
            "gemini-3-flash-preview".to_string(),
            "gemini-2.5-flash".to_string(),
        ];
    } else if let Ok(mut guard) = CACHED_GEMINI_MODELS.write() {
        guard.retain(|(k, _)| k != api_key);
        guard.push((api_key.to_string(), found.clone()));
    }

    found
}

/// 1. Прямой перевод аудио (RU audio -> (RU text, EN text)) за ОДИН запрос к Google AI Studio.
/// Экономит лимиты API в 2-3 раза и ускоряет ответ.
pub async fn translate_audio_gemini_direct(
    cfg: &AppConfig,
    wav_bytes: Vec<u8>,
) -> Result<(String, String)> {
    let api_key = cfg
        .models
        .iter()
        .find(|m| m.provider == ProviderKind::Gemini && !m.api_key.trim().is_empty())
        .map(|m| m.api_key.trim().to_string())
        .ok_or_else(|| anyhow!("Вставьте ключ Google AI Studio в настройках"))?;

    let client = build_http_client(cfg)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&wav_bytes);
    let style_prompt = cfg.build_system_prompt();

    let instruction = format!(
        r#"{}

Listen to the ENTIRE Russian speech in the attached audio from start to finish without omitting any words.
If there is only silence, breathing, or background noise, return strictly: {{"ru":"","en":""}}
Otherwise return ONLY a valid JSON object with two string fields:
{{"ru":"exact verbatim Russian transcript","en":"natural English translation ready for TTS"}}
No markdown fences, no extra text."#,
        style_prompt
    );

    let body_no_think = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": instruction },
                { "inline_data": { "mime_type": "audio/ogg", "data": b64 } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.25,
            "responseMimeType": "application/json",
            "thinkingConfig": { "thinkingBudget": 0 }
        }
    });
    let body_plain = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": instruction },
                { "inline_data": { "mime_type": "audio/ogg", "data": b64 } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.25,
            "responseMimeType": "application/json"
        }
    });

    let candidates = discover_gemini_flash_models(&client, &api_key).await;
    let mut errs = Vec::new();
    for model_id in candidates.iter().take(4) {
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            model_id, api_key
        );
        let body = if model_id.to_lowercase().contains("lite") {
            &body_plain
        } else {
            &body_no_think
        };
        match client.post(&url).json(body).send().await {
            Ok(resp) if resp.status().is_success() => {
                let val: serde_json::Value = resp.json().await?;
                let raw = val["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .trim();
                if raw.is_empty() {
                    return Ok((String::new(), String::new()));
                }
                let cleaned = raw
                    .trim_start_matches("```json")
                    .trim_start_matches("```")
                    .trim_end_matches("```")
                    .trim();
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(cleaned) {
                    let ru = parsed["ru"].as_str().unwrap_or("").trim().to_string();
                    let en = parsed["en"].as_str().unwrap_or("").trim().to_string();
                    return Ok((ru, en));
                }
                return Ok((String::from("(речь)"), cleaned.to_string()));
            }
            Ok(resp) => {
                let status = resp.status();
                errs.push(format!("{} ({})", model_id, status.as_u16()));
            }
            Err(e) => {
                let clean_e = e.to_string().split("?key=").next().unwrap_or("network error").to_string();
                errs.push(format!("{}: {}", model_id, clean_e));
            }
        }
    }
    Err(anyhow!("{}", errs.join(" | ")))
}

/// 1a. Универсальный STT (используется, если задан Groq API Key)
pub async fn transcribe_audio(cfg: &AppConfig, wav_bytes: Vec<u8>, lang: &str) -> Result<String> {
    if !cfg.groq_api_key.trim().is_empty() {
        return transcribe_groq(cfg, wav_bytes, lang).await;
    }
    transcribe_gemini(cfg, wav_bytes, lang).await
}

async fn transcribe_gemini(cfg: &AppConfig, wav_bytes: Vec<u8>, lang: &str) -> Result<String> {
    let api_key = cfg
        .models
        .iter()
        .find(|m| m.provider == ProviderKind::Gemini && !m.api_key.trim().is_empty())
        .map(|m| m.api_key.trim().to_string())
        .ok_or_else(|| anyhow!("Вставьте ключ Google AI Studio в настройках"))?;

    let client = build_http_client(cfg)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&wav_bytes);
    let prompt = if lang == "ru" {
        "Transcribe the following spoken Russian audio verbatim. Output ONLY the exact Russian text. If there is only silence or noise, output an empty string."
    } else {
        "Transcribe the following spoken audio verbatim. Output ONLY the exact text. If there is only silence or noise, output an empty string."
    };

    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": prompt },
                { "inline_data": { "mime_type": "audio/ogg", "data": b64 } }
            ]
        }],
        "generationConfig": { "temperature": 0.0 }
    });

    let mut last_err = anyhow!("Gemini STT error");
    for model_id in ["gemini-2.5-flash", "gemini-2.5-flash-lite"] {
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            model_id, api_key
        );
        match client.post(&url).json(&body).send().await {
            Ok(resp) if resp.status().is_success() => {
                let val: serde_json::Value = resp.json().await?;
                let out = val["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                return Ok(out);
            }
            Ok(resp) => {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                let short: String = txt.chars().take(100).collect();
                last_err = anyhow!("{} ({}): {}", model_id, status, short);
            }
            Err(e) => {
                last_err = anyhow!("{}: {}", model_id, e);
            }
        }
    }
    Err(last_err)
}

/// 1b. STT: Groq Whisper Turbo (если задан ключ Groq)
pub async fn transcribe_groq(cfg: &AppConfig, wav_bytes: Vec<u8>, lang: &str) -> Result<String> {
    if cfg.groq_api_key.trim().is_empty() {
        return Err(anyhow!("Не задан Groq API Key в настройках"));
    }
    let client = build_http_client(cfg)?;
    let part = reqwest::multipart::Part::bytes(wav_bytes)
        .file_name("speech.ogg")
        .mime_str("audio/ogg")?;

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

    let mut last_err = anyhow!("Нет активного API-ключа в настройках");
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

    // Авто-фоллбэк на gemini-2.5-flash по тому же ключу Google AI Studio, если Gemma недоступна
    if cfg.auto_fallback {
        if let Some(gem) = cfg
            .models
            .iter()
            .find(|m| m.provider == ProviderKind::Gemini && !m.api_key.trim().is_empty())
        {
            let fallback = ModelConfig {
                name: "Gemini 2.5 Flash (Fallback)".to_string(),
                provider: ProviderKind::Gemini,
                base_url: gem.base_url.clone(),
                model_id: "gemini-2.5-flash".to_string(),
                api_key: gem.api_key.clone(),
            };
            if let Ok(out) = call_llm(cfg, &fallback, &system_prompt, text).await {
                if !out.trim().is_empty() {
                    return Ok(out.trim().to_string());
                }
            }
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
            // Модели семейства Gemma не поддерживают system_instruction в API — передаём промпт в user-части
            let is_gemma = model.model_id.to_lowercase().contains("gemma");
            let body = if is_gemma {
                json!({
                    "contents": [{
                        "role": "user",
                        "parts": [{
                            "text": format!("{}\n\nSpeech to translate:\n{}", system_prompt, user_text)
                        }]
                    }],
                    "generationConfig": { "temperature": 0.7 }
                })
            } else {
                json!({
                    "system_instruction": { "parts": [{ "text": system_prompt }] },
                    "contents": [{ "role": "user", "parts": [{ "text": user_text }] }],
                    "generationConfig": { "temperature": 0.7 }
                })
            };
            let resp = client.post(url).json(&body).send().await?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                let short: String = txt.chars().take(100).collect();
                return Err(anyhow!("{} ({}): {}", model.model_id, status, short));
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

/// Вычисление Sec-MS-GEC токена для Microsoft Edge TTS (без него сервер отдаёт 403 Forbidden)
fn generate_sec_ms_gec() -> String {
    use sha2::{Digest, Sha256};
    const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
    const WIN_EPOCH: u64 = 11644473600;

    let unix_secs = chrono::Utc::now().timestamp().max(0) as u64;
    let mut ticks = unix_secs + WIN_EPOCH;
    ticks -= ticks % 300;
    let ticks_100ns = ticks.saturating_mul(10_000_000);

    let to_hash = format!("{}{}", ticks_100ns, TRUSTED_CLIENT_TOKEN);
    let digest = Sha256::digest(to_hash.as_bytes());
    digest.iter().map(|b| format!("{:02X}", b)).collect()
}

/// 3. Microsoft Edge TTS (WebSocket с Sec-MS-GEC) + автоматический фоллбэк на Google TTS
/// 3. Microsoft Edge TTS (WebSocket через прокси Happ + Sec-MS-GEC) + фоллбэк на Google TTS
pub async fn synthesize_edge_tts(
    cfg: &AppConfig,
    text: &str,
    voice: &str,
    pitch_hz: i32,
    rate_percent: i32,
) -> Result<Vec<u8>> {
    let (mp3, _) = synthesize_edge_tts_with_diag(cfg, text, voice, pitch_hz, rate_percent).await?;
    Ok(mp3)
}

async fn synthesize_local_openai_tts(
    url: &str,
    text: &str,
    voice: &str,
    rate_percent: i32,
    pitch_hz: i32,
) -> Result<Vec<u8>> {
    let client = local_tts_client()?;
    let speed = (1.0 + (rate_percent as f32 / 100.0)).clamp(0.5, 2.0);
    let body = serde_json::json!({
        "model": "kokoro",
        "input": text,
        "voice": voice,
        "response_format": "mp3",
        "speed": speed,
        "pitch_hz": pitch_hz
    });
    let resp = client.post(url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Local TTS HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        return Err(anyhow!("Local TTS вернул пустой ответ"));
    }
    Ok(bytes)
}

/// Возвращает (mp3_bytes, Option<причина_сбоя_если_сработал_фоллбэк>)
pub async fn synthesize_edge_tts_with_diag(
    cfg: &AppConfig,
    text: &str,
    voice: &str,
    pitch_hz: i32,
    rate_percent: i32,
) -> Result<(Vec<u8>, Option<String>)> {
    if cfg.tts.use_local_tts && !cfg.tts.local_tts_url.trim().is_empty() {
        let local_voice = if cfg.tts.local_tts_voice.trim().is_empty() {
            "bf_emma"
        } else {
            cfg.tts.local_tts_voice.trim()
        };
        match synthesize_local_openai_tts(
            cfg.tts.local_tts_url.trim(),
            text,
            local_voice,
            rate_percent,
            pitch_hz,
        )
        .await
        {
            Ok(mp3) => return Ok((mp3, None)),
            Err(local_err) => {
                // Фоллбэк на Google TTS, если локальный сервер не запущен
                match synthesize_google_tts(cfg, text).await {
                    Ok(mp3) => return Ok((mp3, Some(format!("Local: {}", local_err)))),
                    Err(g_err) => return Err(anyhow!("Local: {} | Fallback: {}", local_err, g_err)),
                }
            }
        }
    }

    let ws_res = tokio::time::timeout(
        std::time::Duration::from_secs(7),
        synthesize_edge_tts_ws(cfg, text, voice, pitch_hz, rate_percent),
    )
    .await
    .unwrap_or_else(|_| Err(anyhow!("Edge TTS timeout (7s)")));

    match ws_res {
        Ok(mp3) => Ok((mp3, None)),
        Err(edge_err) => {
            let err_str = edge_err.to_string();
            // Если Edge TTS не прошёл — подхватываем через Google Translate TTS (один женский голос, без pitch)
            match synthesize_google_tts(cfg, text).await {
                Ok(mp3) => Ok((mp3, Some(err_str))),
                Err(g_err) => Err(anyhow!("Edge: {} | Fallback: {}", err_str, g_err)),
            }
        }
    }
}

async fn connect_ws_with_proxy(
    cfg: &AppConfig,
    request: tokio_tungstenite::tungstenite::http::Request<()>,
) -> Result<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::{timeout, Duration};

    if let Some(proxy_url) = get_active_proxy(cfg) {
        let lower = proxy_url.to_lowercase();
        if lower.starts_with("http://") {
            let host_port = proxy_url
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .trim_end_matches('/');
            if let Ok(Ok(mut tcp)) = timeout(Duration::from_secs(3), TcpStream::connect(host_port)).await {
                let connect_req = "CONNECT speech.platform.bing.com:443 HTTP/1.1\r\nHost: speech.platform.bing.com:443\r\nProxy-Connection: Keep-Alive\r\n\r\n";
                if timeout(Duration::from_secs(3), tcp.write_all(connect_req.as_bytes())).await.is_ok() {
                    let mut resp_buf = Vec::with_capacity(256);
                    let mut byte = [0u8; 1];
                    let _ = timeout(Duration::from_secs(3), async {
                        while resp_buf.len() < 2048 {
                            match tcp.read_exact(&mut byte).await {
                                Ok(_) => {
                                    resp_buf.push(byte[0]);
                                    if resp_buf.ends_with(b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    })
                    .await;
                    let resp_str = String::from_utf8_lossy(&resp_buf);
                    if resp_str.contains(" 200 ") {
                        if let Ok(Ok((ws, _))) = timeout(
                            Duration::from_secs(4),
                            tokio_tungstenite::client_async_tls(request.clone(), tcp),
                        )
                        .await
                        {
                            return Ok(ws);
                        }
                    }
                }
            }
        }
    }

    let (ws, _) = timeout(Duration::from_secs(5), tokio_tungstenite::connect_async(request))
        .await
        .map_err(|_| anyhow!("Edge TTS WS timeout"))??;
    Ok(ws)
}

async fn synthesize_edge_tts_ws(
    cfg: &AppConfig,
    text: &str,
    voice: &str,
    pitch_hz: i32,
    rate_percent: i32,
) -> Result<Vec<u8>> {
    let conn_id = Uuid::new_v4().simple().to_string();
    let muid = Uuid::new_v4().simple().to_string().to_uppercase();
    let sec_ms_gec = generate_sec_ms_gec();
    let url = format!(
        "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1\
         ?TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4\
         &Sec-MS-GEC={}&Sec-MS-GEC-Version=1-131.0.2903.51&ConnectionId={}",
        sec_ms_gec, conn_id
    );

    let mut request = url.into_client_request()?;
    let headers = request.headers_mut();
    let _ = muid;
    headers.insert(
        "User-Agent",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".parse()?,
    );
    headers.insert(
        "Origin",
        "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold".parse()?,
    );

    let mut ws = connect_ws_with_proxy(cfg, request).await?;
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

async fn synthesize_google_tts(cfg: &AppConfig, text: &str) -> Result<Vec<u8>> {
    let client = build_http_client(cfg)?;
    let resp = client
        .get("https://translate.google.com/translate_tts")
        .query(&[
            ("ie", "UTF-8"),
            ("client", "tw-ob"),
            ("tl", "en"),
            ("q", text),
        ])
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36",
        )
        .timeout(std::time::Duration::from_secs(TTS_HTTP_TIMEOUT_SECS))
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        return Err(anyhow!("Пустой ответ Google TTS"));
    }
    Ok(bytes)
}

/// Прямой перевод входящей речи собеседника (EN audio -> RU text для субтитров).
/// Использует отдельный incoming_api_key, если задан, иначе основной ключ Google AI Studio.
pub async fn translate_incoming_audio_gemini(
    cfg: &AppConfig,
    ogg_bytes: Vec<u8>,
) -> Result<String> {
    let api_key = if !cfg.incoming_api_key.trim().is_empty() {
        cfg.incoming_api_key.trim().to_string()
    } else {
        cfg.models
            .iter()
            .find(|m| m.provider == ProviderKind::Gemini && !m.api_key.trim().is_empty())
            .map(|m| m.api_key.trim().to_string())
            .ok_or_else(|| anyhow!("Нет ключа Google AI Studio для субтитров"))?
    };

    let client = build_http_client(cfg)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&ogg_bytes);
    let instruction = if cfg.incoming_prompt.trim().is_empty() {
        AppConfig::default_incoming_prompt()
    } else {
        cfg.incoming_prompt.clone()
    };

    let body_no_think = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": instruction },
                { "inline_data": { "mime_type": "audio/ogg", "data": b64 } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.3,
            "thinkingConfig": { "thinkingBudget": 0 }
        }
    });
    let body_plain = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": instruction },
                { "inline_data": { "mime_type": "audio/ogg", "data": b64 } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.3
        }
    });

    let candidates = discover_gemini_flash_models(&client, &api_key).await;
    let mut errs = Vec::new();
    for model_id in candidates.iter().take(4) {
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            model_id, api_key
        );
        let body = if model_id.to_lowercase().contains("lite") {
            &body_plain
        } else {
            &body_no_think
        };
        match client.post(&url).json(body).send().await {
            Ok(resp) if resp.status().is_success() => {
                let val: serde_json::Value = resp.json().await?;
                let raw = val["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .trim();
                if raw.is_empty() || raw.contains("[NO_SPEECH]") {
                    return Ok(String::new());
                }
                return Ok(raw.to_string());
            }
            Ok(resp) => {
                errs.push(format!("{} ({})", model_id, resp.status().as_u16()));
            }
            Err(e) => {
                let clean_e = e
                    .to_string()
                    .split("?key=")
                    .next()
                    .unwrap_or("network error")
                    .to_string();
                errs.push(format!("{}: {}", model_id, clean_e));
            }
        }
    }
    Err(anyhow!("{}", errs.join(" | ")))
}
