use crate::config::AppConfig;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, RwLock,
};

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
    pub subtitle_text: RwLock<String>,
    pub subtitle_lines: RwLock<VecDeque<String>>,
    pub logs: RwLock<VecDeque<PhraseLog>>,
    pub status_message: RwLock<String>,
    pub input_devices: RwLock<Vec<String>>,
    pub output_devices: RwLock<Vec<String>>,
}

impl SharedState {
    pub fn new(config: AppConfig) -> Arc<Self> {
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
            subtitle_text: RwLock::new("VoiceBridge готов к работе.".to_string()),
            subtitle_lines: RwLock::new(VecDeque::from(["VoiceBridge готов к работе.".to_string()])),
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

    /// Начать новое поколение и сбросить состояние очереди (текущее воспроизведение,
    /// фразы в каналах и в обработке отбрасываются, т.к. их epoch устарел).
    fn bump_epoch_and_clear(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.tts_generating.store(false, Ordering::SeqCst);
        self.queue_count.store(0, Ordering::SeqCst);
        if let Ok(mut r) = self.routing.write() {
            *r = RoutingState::default();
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
        self.bump_epoch_and_clear();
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
            }
            for sentence in sentences {
                lines.push_back(sentence);
            }
            while lines.len() > max_lines {
                lines.pop_front();
            }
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
