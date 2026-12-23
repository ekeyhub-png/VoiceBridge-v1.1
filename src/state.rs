use crate::config::AppConfig;
use crate::templates::TemplateStore;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    Arc, RwLock,
};

/// Элемент очереди воспроизведения (общий FIFO для фраз и заготовок).
#[derive(Debug, Clone)]
pub enum PlayItem {
    /// Обычная фраза: глохнет при «Прямом микрофоне» и отменяется при смене epoch.
    Speech {
        epoch: u64,
        mp3: Vec<u8>,
        speed: f32,
    },
    /// Заготовка: играет независимо от «Прямого микрофона», отменяется только
    /// «Сбросом» и мьютом (template_epoch).
    Template {
        cancel_epoch: u64,
        id: String,
        mp3: Vec<u8>,
        speed: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageStatus {
    Idle,   // Жёлтый
    Active, // Красный
    Done,   // Зелёный
}

#[derive(Debug, Clone)]
pub struct RoutingState {
    pub translate: StageStatus,
    pub tts: StageStatus,
    pub send: StageStatus,
}

impl Default for RoutingState {
    fn default() -> Self {
        Self {
            translate: StageStatus::Idle,
            tts: StageStatus::Idle,
            send: StageStatus::Idle,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhraseLog {
    pub ru: String,
    pub en: String,
}

pub struct SharedState {
    pub config: RwLock<AppConfig>,
    pub translate_enabled: AtomicBool,
    pub passthrough_active: AtomicBool,
    pub muted: AtomicBool,
    pub tts_generating: AtomicBool,
    pub mic_level: RwLock<f32>,
    pub loopback_level: RwLock<f32>,
    pub mic_sent_count: AtomicUsize,
    pub loopback_sent_count: AtomicUsize,
    pub mic_status: RwLock<String>,
    pub sub_status: RwLock<String>,
    pub last_latency_sec: RwLock<f32>,
    pub routing: RwLock<RoutingState>,
    pub queue_count: AtomicUsize,
    /// Поколение очереди: инкрементируется при «Сбросе», мьюте и переключении
    /// «Прямого микрофона». Фразы/задачи с устаревшим epoch отбрасываются.
    pub epoch: AtomicU64,
    /// Поколение заготовок: инкрементируется только при «Сбросе» и мьюте
    /// («Прямой микрофон» заготовки не отменяет).
    pub template_epoch: AtomicU64,
    /// Сколько заготовок стоит в очереди плеера (включая играющую).
    pub template_queue_count: AtomicUsize,
    /// id заготовки, которая сейчас играет в выход (для индикации в UI).
    pub template_playing: RwLock<Option<String>>,
    /// Позиция и полная длительность текущей заготовки (мс) для полосы прогресса.
    pub template_play_pos_ms: AtomicU32,
    pub template_play_total_ms: AtomicU32,
    /// Хранилище заготовок (Templates/templates.json + mp3).
    pub templates: RwLock<TemplateStore>,
    pub subtitle_text: RwLock<String>,
    pub subtitle_lines: RwLock<VecDeque<String>>,
    /// id строк субтитров, параллельно `subtitle_lines` (0 — стартовая заглушка).
    pub subtitle_ids: RwLock<VecDeque<u64>>,
    /// Счётчик id строк субтитров (монотонный, начинается с 1).
    pub subtitle_seq: AtomicU64,
    /// Включена ли озвучка субтитров (кнопка «Озвучка» в окне субтитров).
    pub subtitle_tts_active: AtomicBool,
    /// Открыта ли панель настроек тона/скорости озвучки субтитров.
    pub subtitle_tts_settings_open: AtomicBool,
    pub logs: RwLock<VecDeque<PhraseLog>>,
    pub status_message: RwLock<String>,
    pub input_devices: RwLock<Vec<String>>,
    pub output_devices: RwLock<Vec<String>>,
}

impl SharedState {
    pub fn new(config: AppConfig) -> Arc<Self> {
        Self::new_with_store(config, TemplateStore::load())
    }

    pub fn new_with_store(config: AppConfig, store: TemplateStore) -> Arc<Self> {
        Arc::new(Self {
            config: RwLock::new(config),
            translate_enabled: AtomicBool::new(false),
            passthrough_active: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            tts_generating: AtomicBool::new(false),
            mic_level: RwLock::new(0.0),
            loopback_level: RwLock::new(0.0),
            mic_sent_count: AtomicUsize::new(0),
            loopback_sent_count: AtomicUsize::new(0),
            mic_status: RwLock::new("Ожидание".to_string()),
            sub_status: RwLock::new("Ожидание".to_string()),
            last_latency_sec: RwLock::new(0.0),
            routing: RwLock::new(RoutingState::default()),
            queue_count: AtomicUsize::new(0),
            epoch: AtomicU64::new(0),
            template_epoch: AtomicU64::new(0),
            template_queue_count: AtomicUsize::new(0),
            template_playing: RwLock::new(None),
            template_play_pos_ms: AtomicU32::new(0),
            template_play_total_ms: AtomicU32::new(0),
            templates: RwLock::new(store),
            subtitle_text: RwLock::new("VoiceBridge готов к работе.".to_string()),
            subtitle_lines: RwLock::new(VecDeque::from(["VoiceBridge готов к работе.".to_string()])),
            subtitle_ids: RwLock::new(VecDeque::from([0u64])),
            subtitle_seq: AtomicU64::new(0),
            subtitle_tts_active: AtomicBool::new(false),
            subtitle_tts_settings_open: AtomicBool::new(false),
            logs: RwLock::new(VecDeque::with_capacity(10)),
            status_message: RwLock::new("Готов".to_string()),
            input_devices: RwLock::new(Vec::new()),
            output_devices: RwLock::new(Vec::new()),
        })
    }

    /// Текущее поколение очереди.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Актуальна ли задача/фраза, захватившая указанное поколение.
    pub fn is_current(&self, epoch: u64) -> bool {
        self.epoch.load(Ordering::SeqCst) == epoch
    }

    /// Текущее поколение заготовок (отменяется только «Сбросом» и мьютом).
    pub fn template_epoch(&self) -> u64 {
        self.template_epoch.load(Ordering::SeqCst)
    }

    pub fn is_template_current(&self, epoch: u64) -> bool {
        self.template_epoch.load(Ordering::SeqCst) == epoch
    }

    /// Полный сброс очереди: и фразы, и заготовки («Сброс», включение мьюта).
    fn bump_epoch_and_clear(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.template_epoch.fetch_add(1, Ordering::SeqCst);
        self.tts_generating.store(false, Ordering::SeqCst);
        self.queue_count.store(0, Ordering::SeqCst);
        self.template_queue_count.store(0, Ordering::SeqCst);
        self.template_play_pos_ms.store(0, Ordering::SeqCst);
        self.template_play_total_ms.store(0, Ordering::SeqCst);
        if let Ok(mut p) = self.template_playing.write() {
            *p = None;
        }
        if let Ok(mut r) = self.routing.write() {
            *r = RoutingState::default();
        }
    }

    /// Сброс только речевой цепочки («Прямой микрофон»): заготовки в очереди
    /// остаются играть, поэтому их счётчик сохраняется в queue_count.
    fn bump_speech_epoch_only(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.tts_generating.store(false, Ordering::SeqCst);
        let tq = self.template_queue_count.load(Ordering::SeqCst);
        self.queue_count.store(tq, Ordering::SeqCst);
        if let Ok(mut r) = self.routing.write() {
            r.translate = StageStatus::Idle;
            r.tts = StageStatus::Idle;
            if tq == 0 {
                r.send = StageStatus::Idle;
            }
        }
    }

    pub fn trigger_reset(&self) {
        self.bump_epoch_and_clear();
        if let Ok(mut msg) = self.status_message.write() {
            *msg = "Очередь сброшена".to_string();
        }
    }

    pub fn toggle_passthrough(&self) -> bool {
        let was_active = self.passthrough_active.fetch_xor(true, Ordering::SeqCst);
        let now_active = !was_active;
        self.bump_speech_epoch_only();
        if !now_active {
            self.translate_enabled.store(true, Ordering::SeqCst);
        }
        if let Ok(mut msg) = self.status_message.write() {
            *msg = if now_active {
                "Прямой микрофон".to_string()
            } else {
                "Генерация голоса".to_string()
            };
        }
        now_active
    }

    pub fn toggle_mute(&self) -> bool {
        let was_muted = self.muted.fetch_xor(true, Ordering::SeqCst);
        let now_muted = !was_muted;
        if now_muted {
            self.bump_epoch_and_clear();
            if let Ok(mut msg) = self.status_message.write() {
                *msg = "Мьют (микрофон выкл)".to_string();
            }
        } else if let Ok(mut msg) = self.status_message.write() {
            *msg = "Готов".to_string();
        }
        now_muted
    }

    /// Снять один элемент очереди (ошибка/отбраковка актуальной фразы).
    pub fn finish_failed_item(&self) {
        let res = self.queue_count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
            Some(v.saturating_sub(1))
        });
        if let Ok(prev) = res {
            if prev <= 1 {
                if let Ok(mut r) = self.routing.write() {
                    *r = RoutingState::default();
                }
            }
        }
    }

    pub fn push_log(&self, ru: String, en: String) {
        if let Ok(mut logs) = self.logs.write() {
            if logs.len() >= 6 {
                logs.pop_front();
            }
            logs.push_back(PhraseLog { ru, en });
        }
    }

    pub fn push_subtitle(&self, raw_text: String) {
        let sentences = split_into_sentences(&raw_text);
        if sentences.is_empty() {
            return;
        }
        let max_lines = self
            .config
            .read()
            .map(|c| c.subtitles.max_lines.clamp(1, 10))
            .unwrap_or(5);

        if let Ok(mut lines) = self.subtitle_lines.write() {
            if lines.len() == 1
                && lines.front().map(|s| s.as_str()) == Some("VoiceBridge готов к работе.")
            {
                lines.clear();
                if let Ok(mut ids) = self.subtitle_ids.write() {
                    ids.clear();
                }
            }
            let mut ids_guard = self.subtitle_ids.write().ok();
            for sentence in sentences {
                let id = self.subtitle_seq.fetch_add(1, Ordering::SeqCst) + 1;
                lines.push_back(sentence);
                if let Some(ids) = ids_guard.as_mut() {
                    ids.push_back(id);
                }
            }
            while lines.len() > max_lines {
                lines.pop_front();
                if let Some(ids) = ids_guard.as_mut() {
                    if !ids.is_empty() {
                        ids.pop_front();
                    }
                }
            }
            drop(ids_guard);
            if let Ok(mut sub) = self.subtitle_text.write() {
                *sub = lines.iter().cloned().collect::<Vec<_>>().join("\n");
            }
        }
    }


    pub fn set_mic_status(&self, msg: &str) {
        set_rw_string_if_changed(&self.mic_status, msg);
    }

    pub fn set_sub_status(&self, msg: &str) {
        set_rw_string_if_changed(&self.sub_status, msg);
    }

    pub fn clear_subtitles(&self) {
        if let Ok(mut lines) = self.subtitle_lines.write() {
            lines.clear();
        }
        if let Ok(mut ids) = self.subtitle_ids.write() {
            ids.clear();
        }
        if let Ok(mut sub) = self.subtitle_text.write() {
            sub.clear();
        }
    }
}

fn is_sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…')
}

pub fn split_into_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut current = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            current.push(c);
            if is_sentence_end(c) {
                let mut only_dots = c == '.';
                let mut dot_count = if c == '.' { 1usize } else { 0usize };
                while let Some(&next) = chars.peek() {
                    if is_sentence_end(next) {
                        if next == '.' {
                            dot_count += 1;
                        } else {
                            only_dots = false;
                        }
                        current.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                while let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '»' | '”' | '\'' | ')') {
                        current.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                let is_ellipsis = (only_dots && dot_count >= 2) || c == '…';
                if let Some(&after_punct) = chars.peek() {
                    if after_punct.is_whitespace() {
                        let mut lookahead = chars.clone();
                        let next_non_ws = lookahead.find(|ch| !ch.is_whitespace());
                        let should_split = match next_non_ws {
                            None => true,
                            Some(nc) if is_ellipsis || (only_dots && dot_count == 1) => {
                                !nc.is_lowercase()
                            }
                            Some(_) => true,
                        };
                        if should_split {
                            let s = current.trim().to_string();
                            if !s.is_empty() {
                                out.push(s);
                            }
                            current.clear();
                            while let Some(&ws) = chars.peek() {
                                if ws.is_whitespace() {
                                    chars.next();
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let tail = current.trim().to_string();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

fn set_rw_string_if_changed(lock: &RwLock<String>, new_val: &str) {
    if let Ok(cur) = lock.read() {
        if cur.as_str() == new_val {
            return;
        }
    }
    if let Ok(mut cur) = lock.write() {
        *cur = new_val.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::TemplateStore;
    use std::path::PathBuf;

    fn test_state() -> Arc<SharedState> {
        // Хранилище в несуществующей папке: диск не трогаем.
        let dir = std::env::temp_dir().join("vb_state_test_no_store");
        SharedState::new_with_store(AppConfig::default(), TemplateStore::empty(PathBuf::from(dir)))
    }

    #[test]
    fn passthrough_cancels_speech_but_not_templates() {
        let st = test_state();
        let speech_epoch = st.epoch();
        let tpl_epoch = st.template_epoch();
        st.queue_count.store(2, Ordering::SeqCst);
        st.template_queue_count.store(1, Ordering::SeqCst);

        st.toggle_passthrough();

        assert!(!st.is_current(speech_epoch));
        assert!(st.is_template_current(tpl_epoch));
        // В очереди осталась только заготовка.
        assert_eq!(st.queue_count.load(Ordering::SeqCst), 1);
        assert_eq!(st.template_queue_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn push_subtitle_assigns_ids_and_trims_together() {
        let st = test_state();
        assert_eq!(
            st.subtitle_ids.read().unwrap().iter().cloned().collect::<Vec<_>>(),
            vec![0]
        );

        st.push_subtitle("Первая фраза.".to_string());
        assert_eq!(
            st.subtitle_lines.read().unwrap().iter().cloned().collect::<Vec<_>>(),
            vec!["Первая фраза.".to_string()]
        );
        assert_eq!(
            st.subtitle_ids.read().unwrap().iter().cloned().collect::<Vec<_>>(),
            vec![1]
        );

        // Больше max_lines (5) — старые строки и их id вытесняются синхронно.
        st.push_subtitle("2. 3. 4. 5. 6. 7.".to_string());
        let lines: Vec<String> = st.subtitle_lines.read().unwrap().iter().cloned().collect();
        let ids: Vec<u64> = st.subtitle_ids.read().unwrap().iter().cloned().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(ids.len(), 5);
        assert_eq!(lines.last().map(String::as_str), Some("7."));
        assert_eq!(ids.last().copied(), Some(7));
        assert!(ids.windows(2).all(|w| w[0] < w[1]));

        st.clear_subtitles();
        assert!(st.subtitle_lines.read().unwrap().is_empty());
        assert!(st.subtitle_ids.read().unwrap().is_empty());
    }

    #[test]
    fn mute_and_reset_cancel_templates() {
        let st = test_state();
        let tpl_epoch = st.template_epoch();
        st.queue_count.store(1, Ordering::SeqCst);
        st.template_queue_count.store(1, Ordering::SeqCst);
        if let Ok(mut p) = st.template_playing.write() {
            *p = Some("id".to_string());
        }

        st.trigger_reset();
        assert!(!st.is_template_current(tpl_epoch));
        assert_eq!(st.queue_count.load(Ordering::SeqCst), 0);
        assert_eq!(st.template_queue_count.load(Ordering::SeqCst), 0);
        assert!(st.template_playing.read().unwrap().is_none());

        let tpl_epoch2 = st.template_epoch();
        st.template_queue_count.store(1, Ordering::SeqCst);
        st.toggle_mute(); // включаем мьют
        assert!(!st.is_template_current(tpl_epoch2));
        // Снятие мьюта не начинает новое поколение.
        let tpl_epoch3 = st.template_epoch();
        st.toggle_mute();
        assert!(st.is_template_current(tpl_epoch3));
    }
}
