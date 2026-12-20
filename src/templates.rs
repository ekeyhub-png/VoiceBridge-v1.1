//! Templates («Заготовки»): заранее сгенерированные фразы RU -> EN -> mp3.
//! Спецификация: TEMPLATES.md.

use crate::config::AppConfig;
use crate::net::{synthesize_edge_tts_with_diag, translate_with_router};
use crate::state::SharedState;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::Notify;

pub const MAX_TEMPLATES: usize = 5;
const STORE_FILE: &str = "templates.json";

fn default_speed() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Template {
    pub id: String,
    pub ru: String,
    pub en: String,
    /// Имя mp3-файла внутри папки Templates/.
    pub file: String,
    /// Подпись голоса/настроек TTS на момент генерации (см. voice_signature).
    #[serde(default)]
    pub voice_sig: String,
    /// Скорость воспроизведения (нужна только для фоллбэка Google TTS).
    #[serde(default = "default_speed")]
    pub speed: f32,
    /// Unix-время в миллисекундах.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    items: Vec<Template>,
}

/// События фоновой генерации для окна ввода (UI опрашивает канал раз в кадр).
#[derive(Debug, Clone)]
pub enum TemplateEvent {
    Progress(String),
    Done { id: String },
    Error(String),
    Cancelled,
}

/// Токен отмены фоновой генерации заготовки.
#[derive(Default)]
pub struct CancelToken {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // notify_one сохраняет permit, если ожидающего ещё нет — сигнал не теряется.
        self.notify.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn wait(&self) {
        while !self.is_cancelled() {
            self.notify.notified().await;
        }
    }
}

/// Ждёт future, но прерывает его при отмене. None — генерация отменена.
async fn cancellable<F: std::future::Future>(cancel: &CancelToken, fut: F) -> Option<F::Output> {
    if cancel.is_cancelled() {
        return None;
    }
    tokio::select! {
        biased;
        _ = cancel.wait() => None,
        out = fut => Some(out),
    }
}

pub fn templates_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("Templates")))
        .unwrap_or_else(|| PathBuf::from("Templates"))
}

/// Подпись настроек озвучки: при её изменении заготовки помечаются «устарело».
pub fn voice_signature(cfg: &AppConfig) -> String {
    format!(
        "local={};voice={};kokoro={};pitch={};rate={}",
        cfg.tts.use_local_tts,
        cfg.tts.voice.trim(),
        cfg.tts.local_tts_voice.trim(),
        cfg.tts.pitch_hz,
        cfg.tts.rate_percent,
    )
}

/// Скорость воспроизведения для mp3, полученного через фоллбэк Google TTS.
pub fn fallback_speed(cfg: &AppConfig) -> f32 {
    let rate_factor = 1.0 + (cfg.tts.rate_percent as f32 / 100.0);
    let pitch_factor = 1.0 + (cfg.tts.pitch_hz as f32 * 0.004);
    (rate_factor * pitch_factor).clamp(0.6, 1.4)
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        fs::write(path, bytes)?;
    }
    Ok(())
}

pub struct TemplateStore {
    pub dir: PathBuf,
    pub items: Vec<Template>,
    /// id -> статус текущей генерации (не сохраняется на диск).
    pub busy: HashMap<String, String>,
    /// id -> последняя ошибка генерации (не сохраняется на диск).
    pub errors: HashMap<String, String>,
}

impl TemplateStore {
    pub fn load() -> Self {
        Self::load_from(templates_dir())
    }

    pub fn empty(dir: PathBuf) -> Self {
        Self {
            dir,
            items: Vec::new(),
            busy: HashMap::new(),
            errors: HashMap::new(),
        }
    }

    pub fn load_from(dir: PathBuf) -> Self {
        let mut store = Self::empty(dir);
        let path = store.dir.join(STORE_FILE);
        if let Ok(text) = fs::read_to_string(&path) {
            match serde_json::from_str::<StoreFile>(&text) {
                Ok(file) => store.items = file.items,
                Err(e) => {
                    let backup = path.with_extension("json.bak");
                    let _ = fs::copy(&path, &backup);
                    tracing::warn!(
                        "templates.json не прочитан: {} (копия {})",
                        e,
                        backup.display()
                    );
                }
            }
        }
        store.cleanup_orphans();
        store
    }

    /// Удаляет из Templates/ файлы, на которые не ссылается templates.json.
    fn cleanup_orphans(&self) {
        let referenced: HashSet<&str> = self.items.iter().map(|t| t.file.as_str()).collect();
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if (name.ends_with(".mp3") || name.ends_with(".tmp"))
                && !referenced.contains(name.as_str())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    pub fn mp3_path(&self, tpl: &Template) -> PathBuf {
        self.dir.join(&tpl.file)
    }

    pub fn get(&self, id: &str) -> Option<&Template> {
        self.items.iter().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|t| t.id == id)
    }

    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(STORE_FILE);
        let payload = StoreFile {
            items: self.items.clone(),
        };
        let text = serde_json::to_string_pretty(&payload)?;
        write_atomic(&path, text.as_bytes())
    }

    pub fn write_mp3(&self, file: &str, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomic(&self.dir.join(file), bytes)
    }

    /// Индекс самой старой заготовки по дате создания (при равных created_at —
    /// первая в списке), не считая `except_id`.
    fn oldest_index(&self, except_id: &str) -> Option<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, t)| t.id != except_id)
            .min_by_key(|(i, t)| (t.created_at, *i))
            .map(|(i, _)| i)
    }

    /// Добавляет заготовку. Если стало больше MAX_TEMPLATES — удаляет самую давно
    /// добавленную (минимальный created_at), кроме только что добавленной:
    /// при 5 заготовках 6-я вытесняет 1-ю, а не последнюю созданную.
    pub fn insert_and_evict(&mut self, tpl: Template) -> Vec<String> {
        let keep_id = tpl.id.clone();
        self.items.push(tpl);
        let mut evicted = Vec::new();
        while self.items.len() > MAX_TEMPLATES {
            let Some(idx) = self.oldest_index(&keep_id) else {
                break;
            };
            let removed = self.items.remove(idx);
            let _ = fs::remove_file(self.dir.join(&removed.file));
            self.busy.remove(&removed.id);
            self.errors.remove(&removed.id);
            evicted.push(removed.id);
        }
        evicted
    }

    /// Удаляет все заготовки и их mp3, сохраняет пустой список.
    /// Возвращает количество удалённых заготовок.
    pub fn clear(&mut self) -> usize {
        let removed = self.items.len();
        for t in self.items.drain(..) {
            let _ = fs::remove_file(self.dir.join(&t.file));
        }
        self.busy.clear();
        self.errors.clear();
        if removed > 0 {
            let _ = self.save();
        }
        removed
    }

    /// Удаляет заготовку и её mp3, сохраняет список. Возвращает true, если была удалена.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        let removed = self.items.remove(idx);
        let _ = fs::remove_file(self.dir.join(&removed.file));
        self.busy.remove(id);
        self.errors.remove(id);
        let _ = self.save();
        true
    }
}

struct Synthesized {
    mp3: Vec<u8>,
    speed: f32,
    voice_sig: String,
}

async fn synthesize_template_speech(cfg: &AppConfig, en: &str) -> Result<Synthesized> {
    let (mp3, fallback_err) = synthesize_edge_tts_with_diag(
        cfg,
        en,
        &cfg.tts.voice,
        cfg.tts.pitch_hz,
        cfg.tts.rate_percent,
    )
    .await?;
    let speed = if fallback_err.is_some() {
        fallback_speed(cfg)
    } else {
        1.0
    };
    Ok(Synthesized {
        mp3,
        speed,
        voice_sig: voice_signature(cfg),
    })
}

async fn translate_template_text(cfg: &AppConfig, ru: &str) -> Result<String> {
    let en = translate_with_router(cfg, ru).await?.trim().to_string();
    if en.is_empty() {
        return Err(anyhow!("пустой перевод"));
    }
    Ok(en)
}

fn cfg_snapshot(state: &SharedState) -> Result<AppConfig> {
    state
        .config
        .read()
        .map(|c| c.clone())
        .map_err(|_| anyhow!("конфиг недоступен"))
}

fn set_busy(state: &SharedState, id: &str, text: &str) {
    if let Ok(mut store) = state.templates.write() {
        store.busy.insert(id.to_string(), text.to_string());
        store.errors.remove(id);
    }
}

/// Добавление одной или нескольких заготовок (каждая непустая строка — отдельная фраза).
/// Генерация идёт последовательно; вытеснение старой заготовки — только после успешной записи новой.
pub fn spawn_add_templates(
    state: Arc<SharedState>,
    rt: &Handle,
    tx: Sender<TemplateEvent>,
    lines: Vec<String>,
    cancel: Arc<CancelToken>,
) {
    rt.spawn(async move {
        let total = lines.len();
        let mut last_id = String::new();
        for (i, line) in lines.iter().enumerate() {
            if cancel.is_cancelled() {
                let _ = tx.send(TemplateEvent::Cancelled);
                return;
            }
            let prefix = if total > 1 {
                format!("Фраза {}/{}: ", i + 1, total)
            } else {
                String::new()
            };
            let _ = tx.send(TemplateEvent::Progress(format!("{}перевод…", prefix)));
            let cfg = match cfg_snapshot(&state) {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(TemplateEvent::Error(e.to_string()));
                    return;
                }
            };
            let en = match cancellable(&cancel, translate_template_text(&cfg, line)).await {
                None => {
                    let _ = tx.send(TemplateEvent::Cancelled);
                    return;
                }
                Some(Ok(e)) => e,
                Some(Err(e)) => {
                    let _ =
                        tx.send(TemplateEvent::Error(format!("{}перевод: {}", prefix, e)));
                    return;
                }
            };
            if cancel.is_cancelled() {
                let _ = tx.send(TemplateEvent::Cancelled);
                return;
            }
            let _ = tx.send(TemplateEvent::Progress(format!("{}озвучка…", prefix)));
            let syn = match cancellable(&cancel, synthesize_template_speech(&cfg, &en)).await {
                None => {
                    let _ = tx.send(TemplateEvent::Cancelled);
                    return;
                }
                Some(Ok(s)) => s,
                Some(Err(e)) => {
                    let _ = tx.send(TemplateEvent::Error(format!("{}озвучка: {}", prefix, e)));
                    return;
                }
            };
            if cancel.is_cancelled() {
                let _ = tx.send(TemplateEvent::Cancelled);
                return;
            }
            let id = new_id();
            let file = format!("{}.mp3", id);
            let now = now_ms();
            let tpl = Template {
                id: id.clone(),
                ru: line.clone(),
                en,
                file: file.clone(),
                voice_sig: syn.voice_sig,
                speed: syn.speed,
                created_at: now,
                updated_at: now,
            };
            let write_res = match state.templates.write() {
                Ok(mut store) => {
                    if let Err(e) = store.write_mp3(&file, &syn.mp3) {
                        Err(anyhow!("запись файла: {}", e))
                    } else {
                        store.insert_and_evict(tpl);
                        if let Err(e) = store.save() {
                            tracing::warn!("templates.json не сохранён: {}", e);
                        }
                        Ok(())
                    }
                }
                Err(_) => Err(anyhow!("хранилище заготовок недоступно")),
            };
            if let Err(e) = write_res {
                let _ = tx.send(TemplateEvent::Error(format!("{}{}", prefix, e)));
                return;
            }
            last_id = id;
        }
        let _ = tx.send(TemplateEvent::Done { id: last_id });
    });
}

/// Правка существующей заготовки: если RU изменён — перевод пересчитывается,
/// иначе озвучивается отредактированный EN. Файл mp3 перезаписывается.
pub fn spawn_edit_template(
    state: Arc<SharedState>,
    rt: &Handle,
    tx: Sender<TemplateEvent>,
    id: String,
    ru: String,
    en_input: String,
    ru_changed: bool,
    cancel: Arc<CancelToken>,
) {
    rt.spawn(async move {
        set_busy(&state, &id, "Перевод…");
        let finish_cancel = |state: &SharedState, id: &str, tx: &Sender<TemplateEvent>| {
            if let Ok(mut store) = state.templates.write() {
                store.busy.remove(id);
            }
            let _ = tx.send(TemplateEvent::Cancelled);
        };
        if cancel.is_cancelled() {
            finish_cancel(&state, &id, &tx);
            return;
        }
        let cfg = match cfg_snapshot(&state) {
            Ok(c) => c,
            Err(e) => {
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                    store.errors.insert(id.clone(), e.to_string());
                }
                let _ = tx.send(TemplateEvent::Error(e.to_string()));
                return;
            }
        };
        let en = if ru_changed {
            let _ = tx.send(TemplateEvent::Progress("Перевод…".to_string()));
            match cancellable(&cancel, translate_template_text(&cfg, &ru)).await {
                None => {
                    finish_cancel(&state, &id, &tx);
                    return;
                }
                Some(Ok(e)) => e,
                Some(Err(e)) => {
                    let msg = format!("Перевод: {}", e);
                    if let Ok(mut store) = state.templates.write() {
                        store.busy.remove(&id);
                        store.errors.insert(id.clone(), msg.clone());
                    }
                    let _ = tx.send(TemplateEvent::Error(msg));
                    return;
                }
            }
        } else {
            let e = en_input.trim().to_string();
            if e.is_empty() {
                let msg = "Английский текст пуст".to_string();
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                }
                let _ = tx.send(TemplateEvent::Error(msg));
                return;
            }
            e
        };

        if cancel.is_cancelled() {
            finish_cancel(&state, &id, &tx);
            return;
        }
        set_busy(&state, &id, "Озвучка…");
        let _ = tx.send(TemplateEvent::Progress("Озвучка…".to_string()));
        let syn = match cancellable(&cancel, synthesize_template_speech(&cfg, &en)).await {
            None => {
                finish_cancel(&state, &id, &tx);
                return;
            }
            Some(Ok(s)) => s,
            Some(Err(e)) => {
                let msg = format!("Озвучка: {}", e);
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                    store.errors.insert(id.clone(), msg.clone());
                }
                let _ = tx.send(TemplateEvent::Error(msg));
                return;
            }
        };
        if cancel.is_cancelled() {
            finish_cancel(&state, &id, &tx);
            return;
        }

        let save_res = match state.templates.write() {
            Ok(mut store) => {
                if let Some(idx) = store.index_of(&id) {
                    let file = store.items[idx].file.clone();
                    if let Err(e) = store.write_mp3(&file, &syn.mp3) {
                        Err(anyhow!("запись файла: {}", e))
                    } else {
                        let now = now_ms();
                        let t = &mut store.items[idx];
                        t.ru = ru;
                        t.en = en;
                        t.voice_sig = syn.voice_sig;
                        t.speed = syn.speed;
                        t.updated_at = now;
                        store.busy.remove(&id);
                        store.errors.remove(&id);
                        if let Err(e) = store.save() {
                            tracing::warn!("templates.json не сохранён: {}", e);
                        }
                        Ok(())
                    }
                } else {
                    Err(anyhow!("заготовка не найдена"))
                }
            }
            Err(_) => Err(anyhow!("хранилище заготовок недоступно")),
        };
        match save_res {
            Ok(()) => {
                let _ = tx.send(TemplateEvent::Done { id });
            }
            Err(e) => {
                let msg = e.to_string();
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                    store.errors.insert(id.clone(), msg.clone());
                }
                let _ = tx.send(TemplateEvent::Error(msg));
            }
        }
    });
}

/// Переозвучка заготовки текущим голосом (RU/EN не меняются) — для бейджа «устарело».
pub fn spawn_regenerate_template(state: Arc<SharedState>, rt: &Handle, id: String) {
    rt.spawn(async move {
        set_busy(&state, &id, "Озвучка…");
        let en = match state.templates.read() {
            Ok(store) => store.get(&id).map(|t| t.en.clone()),
            Err(_) => None,
        };
        let Some(en) = en else {
            if let Ok(mut store) = state.templates.write() {
                store.busy.remove(&id);
            }
            return;
        };
        let cfg = match cfg_snapshot(&state) {
            Ok(c) => c,
            Err(e) => {
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                    store.errors.insert(id.clone(), e.to_string());
                }
                return;
            }
        };
        let syn = match synthesize_template_speech(&cfg, &en).await {
            Ok(s) => s,
            Err(e) => {
                if let Ok(mut store) = state.templates.write() {
                    store.busy.remove(&id);
                    store.errors.insert(id.clone(), format!("Озвучка: {}", e));
                }
                return;
            }
        };
        if let Ok(mut store) = state.templates.write() {
            if let Some(idx) = store.index_of(&id) {
                let file = store.items[idx].file.clone();
                match store.write_mp3(&file, &syn.mp3) {
                    Ok(()) => {
                        let t = &mut store.items[idx];
                        t.voice_sig = syn.voice_sig;
                        t.speed = syn.speed;
                        t.updated_at = now_ms();
                        store.busy.remove(&id);
                        store.errors.remove(&id);
                        if let Err(e) = store.save() {
                            tracing::warn!("templates.json не сохранён: {}", e);
                        }
                    }
                    Err(e) => {
                        store.busy.remove(&id);
                        store
                            .errors
                            .insert(id.clone(), format!("Запись файла: {}", e));
                    }
                }
            } else {
                store.busy.remove(&id);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vb_templates_test_{}_{}", tag, new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tpl(id: &str, created_at: i64) -> Template {
        Template {
            id: id.to_string(),
            ru: format!("ru {}", id),
            en: format!("en {}", id),
            file: format!("{}.mp3", id),
            voice_sig: "sig".to_string(),
            speed: 1.0,
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn insert_evicts_oldest_by_created_at() {
        let dir = tmp_dir("evict");
        let mut store = TemplateStore::empty(dir.clone());
        for (i, id) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            let t = tpl(id, 100 + i as i64);
            store.write_mp3(&t.file, b"mp3").unwrap();
            assert!(store.insert_and_evict(t).is_empty());
        }
        // Новая заготовка с более старым created_at не должна вытеснить саму себя.
        let new = tpl("f", 50);
        store.write_mp3(&new.file, b"mp3").unwrap();
        let evicted = store.insert_and_evict(new);
        assert_eq!(evicted, vec!["a".to_string()]);
        assert_eq!(store.items.len(), MAX_TEMPLATES);
        assert!(store.get("f").is_some());
        assert!(!dir.join("a.mp3").exists());
        assert!(dir.join("b.mp3").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sixth_template_evicts_first_not_last() {
        let dir = tmp_dir("evict_first");
        let mut store = TemplateStore::empty(dir.clone());
        let base = now_ms();
        for (i, id) in ["t1", "t2", "t3", "t4", "t5"].iter().enumerate() {
            let t = tpl(id, base + i as i64 * 1000);
            store.write_mp3(&t.file, b"mp3").unwrap();
            assert!(store.insert_and_evict(t).is_empty());
        }
        let t6 = tpl("t6", base + 5000);
        store.write_mp3(&t6.file, b"mp3").unwrap();
        let evicted = store.insert_and_evict(t6);
        assert_eq!(evicted, vec!["t1".to_string()]);
        let ids: Vec<&str> = store.items.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["t2", "t3", "t4", "t5", "t6"]);
        assert!(!dir.join("t1.mp3").exists());
        assert!(dir.join("t5.mp3").exists());
        assert!(dir.join("t6.mp3").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evicts_oldest_even_if_list_is_not_sorted() {
        let dir = tmp_dir("evict_unsorted");
        let mut store = TemplateStore::empty(dir.clone());
        // Порядок в списке не совпадает с датами создания.
        for (id, ts) in [("new", 500), ("old", 100), ("mid", 300), ("m2", 200), ("m3", 400)] {
            let t = tpl(id, ts);
            store.write_mp3(&t.file, b"mp3").unwrap();
            store.insert_and_evict(t);
        }
        let t = tpl("z", 600);
        store.write_mp3(&t.file, b"mp3").unwrap();
        assert_eq!(store.insert_and_evict(t), vec!["old".to_string()]);
        assert!(store.get("old").is_none());
        assert!(store.get("new").is_some());
        assert_eq!(store.items.len(), MAX_TEMPLATES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_removes_all_entries_and_files() {
        let dir = tmp_dir("clear");
        let mut store = TemplateStore::empty(dir.clone());
        for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
            let t = tpl(id, 10 + i as i64);
            store.write_mp3(&t.file, b"mp3").unwrap();
            store.insert_and_evict(t);
        }
        store.busy.insert("c1".to_string(), "Озвучка…".to_string());
        store.errors.insert("c2".to_string(), "err".to_string());
        store.save().unwrap();
        assert_eq!(store.clear(), 3);
        assert!(store.items.is_empty());
        assert!(store.busy.is_empty());
        assert!(store.errors.is_empty());
        for id in ["c1", "c2", "c3"] {
            assert!(!dir.join(format!("{}.mp3", id)).exists());
        }
        let reloaded = TemplateStore::load_from(dir.clone());
        assert!(reloaded.items.is_empty());
        assert_eq!(store.clear(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_load_roundtrip_and_orphan_cleanup() {
        let dir = tmp_dir("roundtrip");
        let mut store = TemplateStore::empty(dir.clone());
        let t = tpl("x1", 1000);
        store.write_mp3(&t.file, b"data").unwrap();
        store.insert_and_evict(t);
        store.save().unwrap();
        // Сироты: лишний mp3 и временный файл.
        fs::write(dir.join("orphan.mp3"), b"x").unwrap();
        fs::write(dir.join("x1.mp3.tmp"), b"x").unwrap();

        let loaded = TemplateStore::load_from(dir.clone());
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].id, "x1");
        assert_eq!(loaded.items[0].en, "en x1");
        assert_eq!(loaded.items[0].speed, 1.0);
        assert!(dir.join("x1.mp3").exists());
        assert!(!dir.join("orphan.mp3").exists());
        assert!(!dir.join("x1.mp3.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_deletes_entry_and_file() {
        let dir = tmp_dir("remove");
        let mut store = TemplateStore::empty(dir.clone());
        let t = tpl("r1", 10);
        store.write_mp3(&t.file, b"data").unwrap();
        store.insert_and_evict(t);
        store.save().unwrap();
        assert!(store.remove("r1"));
        assert!(!store.remove("r1"));
        assert!(store.items.is_empty());
        assert!(!dir.join("r1.mp3").exists());
        let reloaded = TemplateStore::load_from(dir.clone());
        assert!(reloaded.items.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_signature_tracks_tts_settings() {
        let mut cfg = AppConfig::default();
        let base = voice_signature(&cfg);
        cfg.tts.voice = "en-US-AvaNeural".to_string();
        assert_ne!(base, voice_signature(&cfg));
        let changed = voice_signature(&cfg);
        cfg.tts.pitch_hz += 1;
        assert_ne!(changed, voice_signature(&cfg));
        let p = voice_signature(&cfg);
        cfg.tts.use_local_tts = !cfg.tts.use_local_tts;
        assert_ne!(p, voice_signature(&cfg));
    }

    #[tokio::test]
    async fn cancel_token_is_idempotent_and_never_misses_signal() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
        // Повторная отмена и ожидание после отмены завершаются сразу.
        token.cancel();
        tokio::time::timeout(std::time::Duration::from_millis(100), token.wait())
            .await
            .expect("wait после cancel должен завершиться мгновенно");
    }

    #[tokio::test]
    async fn cancellable_aborts_pending_future() {
        let token = CancelToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            t.cancel();
        });
        let res = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            cancellable(&token, std::future::pending::<()>()),
        )
        .await
        .expect("cancellable должен завершиться по отмене");
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn cancellable_returns_output_when_not_cancelled() {
        let token = CancelToken::new();
        let res = cancellable(&token, async { 42 }).await;
        assert_eq!(res, Some(42));
    }
}
