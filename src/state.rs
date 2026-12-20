use crate::config::AppConfig;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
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
    pub mic_level: RwLock<f32>,
    pub loopback_level: RwLock<f32>,
    pub last_latency_sec: RwLock<f32>,
    pub routing: RwLock<RoutingState>,
    pub queue_count: AtomicUsize,
    pub reset_signal: AtomicBool,
    pub subtitle_text: RwLock<String>,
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
            mic_level: RwLock::new(0.0),
            loopback_level: RwLock::new(0.0),
            last_latency_sec: RwLock::new(0.0),
            routing: RwLock::new(RoutingState::default()),
            queue_count: AtomicUsize::new(0),
            reset_signal: AtomicBool::new(false),
            subtitle_text: RwLock::new("VoiceBridge готов к работе.".to_string()),
            logs: RwLock::new(VecDeque::with_capacity(10)),
            status_message: RwLock::new("Готов".to_string()),
            input_devices: RwLock::new(Vec::new()),
            output_devices: RwLock::new(Vec::new()),
        })
    }

    pub fn trigger_reset(&self) {
        self.reset_signal.store(true, Ordering::SeqCst);
        self.queue_count.store(0, Ordering::SeqCst);
        if let Ok(mut r) = self.routing.write() {
            *r = RoutingState::default();
        }
        if let Ok(mut msg) = self.status_message.write() {
            *msg = "Очередь сброшена".to_string();
        }
    }

    pub fn toggle_passthrough(&self) -> bool {
        let was_active = self.passthrough_active.fetch_xor(true, Ordering::SeqCst);
        let now_active = !was_active;
        self.reset_signal.store(false, Ordering::SeqCst);
        self.queue_count.store(0, Ordering::SeqCst);
        if let Ok(mut r) = self.routing.write() {
            *r = RoutingState::default();
        }
        if !now_active {
            self.translate_enabled.store(true, Ordering::SeqCst);
        }
        if let Ok(mut msg) = self.status_message.write() {
            *msg = if now_active {
                "Перехват (живой микрофон)".to_string()
            } else {
                "Захват голоса (перевод)".to_string()
            };
        }
        now_active
    }

    pub fn toggle_mute(&self) -> bool {
        let was_muted = self.muted.fetch_xor(true, Ordering::SeqCst);
        let now_muted = !was_muted;
        if now_muted {
            self.reset_signal.store(true, Ordering::SeqCst);
            self.queue_count.store(0, Ordering::SeqCst);
            if let Ok(mut r) = self.routing.write() {
                *r = RoutingState::default();
            }
            if let Ok(mut msg) = self.status_message.write() {
                *msg = "Мьют (микрофон выкл)".to_string();
            }
        } else {
            self.reset_signal.store(false, Ordering::SeqCst);
            if let Ok(mut msg) = self.status_message.write() {
                *msg = "Готов".to_string();
            }
        }
        now_muted
    }

    pub fn finish_failed_item(&self) {
        let prev = self.queue_count.load(Ordering::SeqCst);
        let remaining = if prev > 0 {
            self.queue_count.fetch_sub(1, Ordering::SeqCst).saturating_sub(1)
        } else {
            0
        };
        if remaining == 0 {
            if let Ok(mut r) = self.routing.write() {
                *r = RoutingState::default();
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
}
