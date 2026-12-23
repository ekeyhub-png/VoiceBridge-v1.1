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
const GEMINI_RETRY_BASE_MS: u64 = 500;
const GEMINI_RETRY_MAX_MS: u64 = 3000;

/// Транзиентные ошибки Gemini API, которые имеет смысл повторить (перегрузка/лимит).
fn is_transient_status(code: u16) -> bool {
    matches!(code, 429 | 500 | 502 | 503 | 504)
}

/// Короткое человекочитаемое сообщение из тела ошибки Gemini; ключ вырезается.
fn gemini_error_message(body: &str, api_key: &str) -> String {
    let msg = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| body.trim().to_string());
    let cleaned = if api_key.is_empty() {
        msg
    } else {
        msg.replace(api_key, "***")
    };
    cleaned.chars().take(160).collect()
}

/// Текст сетевой ошибки без утечки API-ключа.
fn sanitize_reqwest_err(e: &reqwest::Error, api_key: &str) -> String {
    let s = e.to_string();
    let mut out = s
        .split("?key=")
        .next()
        .unwrap_or("network error")
        .to_string();
    if !api_key.is_empty() {
        out = out.replace(api_key, "***");
    }
    out
}

/// Запрос generateContent к Gemini API: ключ в заголовке (не в URL),
/// авто-повтор при 429/5xx с учётом Retry-After (не дольше GEMINI_RETRY_MAX_MS).
async fn gemini_generate(
    client: &Client,
    base_url: &str,
    model_id: &str,
    api_key: &str,
    body: &serde_json::Value,
    max_attempts: u32,
) -> Result<serde_json::Value> {
    let url = format!(
        "{}/models/{}:generateContent",
        base_url.trim_end_matches('/'),
        model_id
    );
    let attempts = max_attempts.max(1);
    let mut last_err = anyhow!("{}: нет ответа", model_id);
    for attempt in 0..attempts {
        match client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(body)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let retry_after_ms = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map(|secs| secs.saturating_mul(1000));
                let txt = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    return serde_json::from_str::<serde_json::Value>(&txt)
                        .map_err(|e| anyhow!("{}: некорректный JSON ответа ({})", model_id, e));
                }
                last_err = anyhow!(
                    "{} ({}): {}",
                    model_id,
                    status,
                    gemini_error_message(&txt, api_key)
                );
                if is_transient_status(status.as_u16()) && attempt + 1 < attempts {
                    let delay = retry_after_ms
                        .unwrap_or(GEMINI_RETRY_BASE_MS << attempt.min(4))
                        .min(GEMINI_RETRY_MAX_MS);
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(last_err);
            }
            Err(e) => {
                last_err = anyhow!("{}: {}", model_id, sanitize_reqwest_err(&e, api_key));
                if attempt + 1 < attempts {
                    let delay = (GEMINI_RETRY_BASE_MS << attempt.min(4)).min(GEMINI_RETRY_MAX_MS);
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

/// Последняя рабочая flash-модель для ключа: не тратим каждый перевод на 503/429.
static PREFERRED_GEMINI_MODEL: RwLock<Option<(String, String)>> = RwLock::new(None);

fn preferred_gemini_model(api_key: &str) -> Option<String> {
    PREFERRED_GEMINI_MODEL
        .read()
        .ok()
        .and_then(|g| g.as_ref().filter(|(k, _)| k == api_key).map(|(_, m)| m.clone()))
}

fn remember_gemini_model(api_key: &str, model_id: &str) {
    if let Ok(mut g) = PREFERRED_GEMINI_MODEL.write() {
        *g = Some((api_key.to_string(), model_id.to_string()));
    }
}

/// Таймаут одного текстового перевода: лучше быстро перейти к следующей модели,
/// чем ждать «думающую» модель десятки секунд в реальном времени.
const TEXT_TRANSLATE_TIMEOUT_SECS: u64 = 5;

/// Кулдаун недоступных моделей (model key -> момент, до которого не пробуем).
static MODEL_COOLDOWN: RwLock<Option<std::collections::HashMap<String, std::time::Instant>>> =
    RwLock::new(None);
const MODEL_COOLDOWN_SHORT_SECS: u64 = 60;
const MODEL_COOLDOWN_LONG_SECS: u64 = 600;

fn model_key(model: &ModelConfig) -> String {
    format!("{}|{}", model.base_url.trim_end_matches('/'), model.model_id)
}

fn model_on_cooldown(model: &ModelConfig) -> bool {
    let key = model_key(model);
    MODEL_COOLDOWN
        .read()
        .ok()
        .and_then(|g| {
            g.as_ref().and_then(|m| {
                m.get(&key)
                    .map(|until| std::time::Instant::now() < *until)
            })
        })
        .unwrap_or(false)
}

fn mark_model_cooldown(model: &ModelConfig, long: bool) {
    let secs = if long {
        MODEL_COOLDOWN_LONG_SECS
    } else {
        MODEL_COOLDOWN_SHORT_SECS
    };
    if let Ok(mut g) = MODEL_COOLDOWN.write() {
        let map = g.get_or_insert_with(std::collections::HashMap::new);
        map.insert(
            model_key(model),
            std::time::Instant::now() + std::time::Duration::from_secs(secs),
        );
    }
}

fn clear_model_cooldown(model: &ModelConfig) {
    if let Ok(mut g) = MODEL_COOLDOWN.write() {
        if let Some(map) = g.as_mut() {
            map.remove(&model_key(model));
        }
    }
}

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

/// Клиент для русского Kokoro (kokoro-ru): первый запрос лениво грузит модель и
/// RUAccent на сервере, поэтому таймаут больше, чем у обычного локального TTS.
fn local_ru_tts_client() -> Result<&'static Client> {
    static LOCAL_RU_TTS_CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = LOCAL_RU_TTS_CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(90))
        .build()?;
    let _ = LOCAL_RU_TTS_CLIENT.set(client);
    LOCAL_RU_TTS_CLIENT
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
    let list_url = "https://generativelanguage.googleapis.com/v1beta/models?pageSize=100";

    if let Ok(resp) = client
        .get(list_url)
        .header("x-goog-api-key", api_key)
        .send()
        .await
    {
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
                        // Берём мультимодальные Gemini Flash модели (без image/tts/embedding/vision-only
                        // и устаревших 2.0/2.5, которые отдают 404 новым ключам)
                        if low.starts_with("gemini-")
                            && low.contains("flash")
                            && !low.contains("image")
                            && !low.contains("tts")
                            && !low.contains("embedding")
                            && !low.contains("omni")
                            && !low.contains("2.0")
                            && !low.contains("2.5")
                        {
                            found.push(id.to_string());
                        }
                    }
                }
            }
        }
    }

    // Приоритет: проверенные быстрые модели без долгих «размышлений»,
    // затем остальные (lite раньше, свежие версии раньше).
    fn priority(id: &str) -> usize {
        const FAST: &[&str] = &[
            "gemini-3.1-flash-lite",
            "gemini-3.5-flash-lite",
            "gemini-3.1-flash-lite-preview",
            "gemini-flash-lite-latest",
            "gemini-3-flash-preview",
            "gemini-flash-latest",
            "gemini-3.5-flash",
        ];
        FAST.iter().position(|m| *m == id).unwrap_or(FAST.len())
    }
    found.sort_by(|a, b| {
        let (pa, pb) = (priority(a), priority(b));
        let la = a.to_lowercase();
        let lb = b.to_lowercase();
        let (a_lite, b_lite) = (la.contains("lite"), lb.contains("lite"));
        pa.cmp(&pb)
            .then_with(|| b_lite.cmp(&a_lite))
            .then_with(|| lb.cmp(&la))
    });
    found.dedup();

    if found.is_empty() {
        found = vec![
            "gemini-3.1-flash-lite".to_string(),
            "gemini-3.5-flash-lite".to_string(),
            "gemini-flash-lite-latest".to_string(),
            "gemini-flash-latest".to_string(),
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

    let mut candidates = Vec::new();
    if let Some(pref) = preferred_gemini_model(&api_key) {
        candidates.push(pref);
    }
    for m in discover_gemini_flash_models(&client, &api_key).await {
        if !candidates.contains(&m) {
            candidates.push(m);
        }
    }
    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let mut errs = Vec::new();
    for model_id in candidates.iter().take(6) {
        let body = if model_id.to_lowercase().contains("lite") {
            &body_plain
        } else {
            &body_no_think
        };
        match gemini_generate(&client, base_url, model_id, &api_key, body, 1).await {
            Ok(val) => {
                remember_gemini_model(&api_key, model_id);
                let raw_val = extract_gemini_text(&val);
                let raw = raw_val.trim();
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
            Err(e) => errs.push(e.to_string()),
        }
    }
    Err(anyhow!(
        "{}",
        if errs.is_empty() {
            "Gemini: нет доступных flash-моделей".to_string()
        } else {
            errs.join(" | ")
        }
    ))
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

    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let mut candidates = Vec::new();
    if let Some(pref) = preferred_gemini_model(&api_key) {
        candidates.push(pref);
    }
    for m in discover_gemini_flash_models(&client, &api_key).await {
        if !candidates.contains(&m) {
            candidates.push(m);
        }
    }
    let mut last_err = anyhow!("Gemini STT: нет доступных моделей");
    for model_id in candidates.iter().take(4) {
        match gemini_generate(&client, base_url, model_id, &api_key, &body, 1).await {
            Ok(val) => {
                remember_gemini_model(&api_key, model_id);
                let out = extract_gemini_text(&val).trim().to_string();
                return Ok(out);
            }
            Err(e) => last_err = e,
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
        if model_on_cooldown(model) {
            last_err = anyhow!("{} временно недоступна", model.name);
            continue;
        }
        // Основной модели даём один быстрый повтор на 429/5xx, остальным — без задержки.
        let attempts = if idx == start_idx { 2 } else { 1 };
        match call_llm_with_attempts(cfg, model, &system_prompt, text, attempts).await {
            Ok(out) if !out.trim().is_empty() => {
                clear_model_cooldown(model);
                return Ok(out.trim().to_string());
            }
            Ok(_) => last_err = anyhow!("Пустой ответ от {}", model.name),
            Err(e) => {
                mark_model_cooldown(model, e.to_string().contains("(404"));
                last_err = e;
            }
        }
    }

    // Авто-фоллбэк на актуальные Gemini Flash по тому же ключу Google AI Studio,
    // если активная модель недоступна (503/429/404/таймаут и т.п.).
    if cfg.auto_fallback {
        if let Some(gem) = cfg
            .models
            .iter()
            .find(|m| m.provider == ProviderKind::Gemini && !m.api_key.trim().is_empty())
        {
            let api_key = gem.api_key.trim().to_string();
            let mut fb_errs: Vec<String> = Vec::new();
            if let Ok(client) = build_http_client(cfg) {
                let mut candidates = Vec::new();
                if let Some(pref) = preferred_gemini_model(&api_key) {
                    candidates.push(pref);
                }
                for m in discover_gemini_flash_models(&client, &api_key).await {
                    if !candidates.contains(&m) {
                        candidates.push(m);
                    }
                }
                for model_id in candidates.iter().take(8) {
                    let fallback = ModelConfig {
                        name: format!("{} (Fallback)", model_id),
                        provider: ProviderKind::Gemini,
                        base_url: gem.base_url.clone(),
                        model_id: model_id.clone(),
                        api_key: gem.api_key.clone(),
                    };
                    if model_on_cooldown(&fallback) {
                        continue;
                    }
                    match call_llm_with_attempts(cfg, &fallback, &system_prompt, text, 1).await {
                        Ok(out) if !out.trim().is_empty() => {
                            clear_model_cooldown(&fallback);
                            remember_gemini_model(&api_key, model_id);
                            return Ok(out.trim().to_string());
                        }
                        Ok(_) => fb_errs.push(format!("{}: пустой ответ", model_id)),
                        Err(e) => {
                            mark_model_cooldown(&fallback, e.to_string().contains("(404"));
                            fb_errs.push(e.to_string());
                        }
                    }
                }
            } else {
                fb_errs.push("HTTP-клиент недоступен".to_string());
            }
            if !fb_errs.is_empty() {
                last_err = anyhow!("{} | фоллбэк: {}", last_err, fb_errs.join(" | "));
            }
        }
    }

    Err(last_err)
}

/// Достаёт текст ответа Gemini, пропуская «размышления» (parts с thought=true).
fn extract_gemini_text(val: &serde_json::Value) -> String {
    let parts = val["candidates"][0]["content"]["parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut out = String::new();
    for p in &parts {
        if p["thought"].as_bool() == Some(true) {
            continue;
        }
        if let Some(t) = p["text"].as_str() {
            out.push_str(t);
        }
    }
    if out.is_empty() {
        if let Some(t) = val["candidates"][0]["content"]["parts"][0]["text"].as_str() {
            out.push_str(t);
        }
    }
    out
}

async fn call_llm_with_attempts(
    cfg: &AppConfig,
    model: &ModelConfig,
    system_prompt: &str,
    user_text: &str,
    max_attempts: u32,
) -> Result<String> {
    let client = build_http_client(cfg)?;
    match model.provider {
        ProviderKind::Gemini => {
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
            let call = gemini_generate(
                &client,
                &model.base_url,
                &model.model_id,
                model.api_key.trim(),
                &body,
                max_attempts,
            );
            let val = match tokio::time::timeout(
                std::time::Duration::from_secs(TEXT_TRANSLATE_TIMEOUT_SECS),
                call,
            )
            .await
            {
                Ok(res) => res?,
                Err(_) => {
                    return Err(anyhow!(
                        "{}: таймаут ({} с)",
                        model.model_id,
                        TEXT_TRANSLATE_TIMEOUT_SECS
                    ))
                }
            };
            Ok(extract_gemini_text(&val))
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

/// Синтез русской фразы локальным Kokoro (kokoro-ru, голос `subtitles.tts_voice`,
/// по умолчанию `dima`) через тот же OpenAI-совместимый endpoint.
pub async fn synthesize_subtitle_tts(cfg: &AppConfig, text: &str) -> Result<Vec<u8>> {
    let url = cfg.tts.local_tts_url.trim();
    if url.is_empty() {
        return Err(anyhow!("Local TTS URL не задан"));
    }
    let voice = if cfg.subtitles.tts_voice.trim().is_empty() {
        "dima"
    } else {
        cfg.subtitles.tts_voice.trim()
    };
    let speed = cfg.subtitles.tts_speed.clamp(0.5, 2.0);
    // Сервер Kokoro переводит pitch_hz в полутоны как hz / 8 (максимум ±6 полутонов).
    let pitch_hz = cfg.subtitles.tts_pitch_st.clamp(-6.0, 6.0) * 8.0;
    let body = serde_json::json!({
        "model": "kokoro-ru",
        "input": text,
        "voice": voice,
        "response_format": "mp3",
        "speed": speed,
        "pitch_hz": pitch_hz
    });
    let client = local_ru_tts_client()?;
    let resp = client.post(url).json(&body).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let detail: String = resp.text().await.unwrap_or_default().chars().take(300).collect();
        return Err(anyhow!("Kokoro RU HTTP {}: {}", status, detail));
    }
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        return Err(anyhow!("Kokoro RU вернул пустой ответ"));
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

    let mut candidates = Vec::new();
    if let Some(pref) = preferred_gemini_model(&api_key) {
        candidates.push(pref);
    }
    for m in discover_gemini_flash_models(&client, &api_key).await {
        if !candidates.contains(&m) {
            candidates.push(m);
        }
    }
    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let mut errs = Vec::new();
    for model_id in candidates.iter().take(6) {
        let body = if model_id.to_lowercase().contains("lite") {
            &body_plain
        } else {
            &body_no_think
        };
        match gemini_generate(&client, base_url, model_id, &api_key, body, 1).await {
            Ok(val) => {
                remember_gemini_model(&api_key, model_id);
                let raw = extract_gemini_text(&val);
                let raw = raw.trim();
                if raw.is_empty() || raw.contains("[NO_SPEECH]") {
                    return Ok(String::new());
                }
                return Ok(raw.to_string());
            }
            Err(e) => errs.push(e.to_string()),
        }
    }
    Err(anyhow!(
        "{}",
        if errs.is_empty() {
            "Gemini: нет доступных flash-моделей".to_string()
        } else {
            errs.join(" | ")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_statuses_are_retried() {
        for code in [429u16, 500, 502, 503, 504] {
            assert!(is_transient_status(code), "{} должен считаться транзиентным", code);
        }
        for code in [400u16, 401, 403, 404] {
            assert!(!is_transient_status(code), "{} не должен повторяться", code);
        }
    }

    #[test]
    fn gemini_error_message_extracts_and_redacts() {
        let body = r#"{"error":{"code":503,"message":"High demand for key SECRET123, retry later","status":"UNAVAILABLE"}}"#;
        let msg = gemini_error_message(body, "SECRET123");
        assert!(msg.contains("High demand"));
        assert!(!msg.contains("SECRET123"));
        assert!(msg.contains("***"));
    }

    #[test]
    fn gemini_error_message_falls_back_to_raw_body() {
        let msg = gemini_error_message("plain text failure", "KEY");
        assert_eq!(msg, "plain text failure");
    }

    #[test]
    fn extract_gemini_text_skips_thought_parts() {
        let val = json!({
            "candidates": [{
                "content": { "parts": [
                    { "text": "thinking...", "thought": true },
                    { "text": "Привет" }
                ]}
            }]
        });
        assert_eq!(extract_gemini_text(&val), "Привет");
    }

    #[test]
    fn gemini_error_message_redacts_quota_key() {
        let body = r#"{"error":{"code":429,"message":"quota for KEY999","status":"RESOURCE_EXHAUSTED"}}"#;
        let msg = gemini_error_message(body, "KEY999");
        assert!(!msg.contains("KEY999"));
        assert!(msg.contains("quota"));
    }

    /// Живая проверка роутера: VB_LIVE_API_KEY=<ключ> [VB_LIVE_PROXY=http://127.0.0.1:10809]
    #[tokio::test]
    #[ignore]
    async fn live_router_falls_back_from_unavailable_gemma() {
        let Ok(key) = std::env::var("VB_LIVE_API_KEY") else {
            return;
        };
        let mut cfg = AppConfig::default();
        cfg.models = vec![ModelConfig {
            name: "Gemma 4 31B (AI Studio)".to_string(),
            provider: ProviderKind::Gemini,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            model_id: "gemma-4-31b-it".to_string(),
            api_key: key.clone(),
        }];
        if let Ok(proxy) = std::env::var("VB_LIVE_PROXY") {
            cfg.use_proxy = true;
            cfg.proxy = proxy;
        }
        let t0 = std::time::Instant::now();
        let out = translate_with_router(&cfg, "Привет, как дела?")
            .await
            .expect("роутер должен вернуть перевод через фоллбэк");
        let first = t0.elapsed();
        let t1 = std::time::Instant::now();
        let out2 = translate_with_router(&cfg, "Спасибо, до встречи!")
            .await
            .expect("повторный перевод должен пройти по закэшированной модели");
        let second = t1.elapsed();
        println!(
            "LIVE: {:?} за {:?}; повтор: {:?} за {:?}; preferred={:?}",
            out,
            first,
            out2,
            second,
            preferred_gemini_model(&key)
        );
        assert!(!out.trim().is_empty());
        assert!(!out2.trim().is_empty());
        assert!(!out.contains("503"), "в ответе не должно быть текста ошибки: {}", out);
        assert!(
            second < std::time::Duration::from_secs(5),
            "повторный перевод не должен ждать недоступную модель: {:?}",
            second
        );
    }
}
