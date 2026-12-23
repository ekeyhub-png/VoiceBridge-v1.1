use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const CONFIG_PATH: &str = "config.toml";

/// Путь к config.toml рядом с исполняемым файлом: не зависит от рабочей директории
/// (при запуске из ярлыка / Пуска / автозагрузки CWD может быть другим).
pub fn config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(CONFIG_PATH)))
        .unwrap_or_else(|| PathBuf::from(CONFIG_PATH))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Gemini,
    OpenaiCompat,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerGender {
    Auto,
    Male,
    Female,
}

impl Default for SpeakerGender {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub name: String,
    pub provider: ProviderKind,
    pub base_url: String,
    pub model_id: String,
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptPreset {
    pub name: String,
    pub prompt: String,
}

fn default_loopback_pause_ms() -> u32 {
    700
}

fn default_loopback_threshold() -> f32 {
    0.015
}

fn default_loopback_max_sec() -> u32 {
    10
}

fn default_subtitle_max_lines() -> usize {
    5
}

fn default_subtitle_tts_voice() -> String {
    "dima".to_string()
}

fn default_subtitle_tts_speed() -> f32 {
    1.0
}

fn default_subtitle_tts_pitch_st() -> f32 {
    0.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfig {
    pub input_device: String,
    pub output_device: String,
    #[serde(default)]
    pub loopback_device: String,
    #[serde(default = "default_loopback_pause_ms")]
    pub loopback_pause_ms: u32,
    #[serde(default = "default_loopback_threshold")]
    pub loopback_threshold: f32,
    #[serde(default = "default_loopback_max_sec")]
    pub loopback_max_sec: u32,
    pub vad_mode: bool,
    pub vad_pause_ms: u32,
    pub vad_threshold: f32,
    pub queue_limit: usize,
}

fn default_local_tts_url() -> String {
    "http://127.0.0.1:8880/v1/audio/speech".to_string()
}

fn default_local_tts_voice() -> String {
    "bf_emma".to_string()
}

fn default_autostart_local_tts() -> bool {
    true
}

fn default_local_tts_workdir() -> String {
    r"C:\Tools\kokoro-tts".to_string()
}

fn default_local_tts_args() -> String {
    "server.py".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsConfig {
    pub voice: String,
    pub pitch_hz: i32,
    pub rate_percent: i32,
    #[serde(default)]
    pub use_local_tts: bool,
    #[serde(default = "default_local_tts_url")]
    pub local_tts_url: String,
    #[serde(default = "default_local_tts_voice")]
    pub local_tts_voice: String,
    /// Запускать Kokoro-сервер при старте VoiceBridge и останавливать при выходе/крахе.
    #[serde(default = "default_autostart_local_tts")]
    pub autostart_local_tts: bool,
    /// Папка Kokoro-сервера (там лежат server.py, venv, models).
    #[serde(default = "default_local_tts_workdir")]
    pub local_tts_workdir: String,
    /// Путь к python.exe из venv. Пусто — `<local_tts_workdir>\venv\Scripts\python.exe`.
    #[serde(default)]
    pub local_tts_python: String,
    /// Аргументы запуска python (по умолчанию `server.py`).
    #[serde(default = "default_local_tts_args")]
    pub local_tts_args: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleConfig {
    pub enabled: bool,
    pub font_size: f32,
    pub bg_opacity: f32,
    #[serde(default = "default_subtitle_max_lines")]
    pub max_lines: usize,
    pub pos: [f32; 2],
    pub size: [f32; 2],
    /// Открыта ли правая колонка Templates в окне субтитров.
    #[serde(default)]
    pub templates_open: bool,
    /// Голос kokoro-ru для озвучки субтитров (кнопка «Озвучка» в окне субтитров).
    #[serde(default = "default_subtitle_tts_voice")]
    pub tts_voice: String,
    /// Скорость озвучки субтитров (1.0 — обычная).
    #[serde(default = "default_subtitle_tts_speed")]
    pub tts_speed: f32,
    /// Тон (высота) голоса озвучки субтитров в полутонах: -6 (ниже) .. +6 (выше).
    #[serde(default = "default_subtitle_tts_pitch_st")]
    pub tts_pitch_st: f32,
}

fn default_passthrough_hotkey() -> String {
    "F7".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeysConfig {
    pub toggle_translate: String,
    pub push_to_talk: String,
    pub reset_queue: String,
    pub toggle_subtitles: String,
    #[serde(default = "default_passthrough_hotkey")]
    pub passthrough: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub proxy: String,
    pub use_proxy: bool,
    pub auto_fallback: bool,
    pub active_model_index: usize,
    pub active_preset_index: i32,
    #[serde(default)]
    pub speaker_gender: SpeakerGender,
    pub groq_api_key: String,
    #[serde(default)]
    pub incoming_api_key: String,
    #[serde(default = "AppConfig::default_incoming_prompt")]
    pub incoming_prompt: String,
    pub audio: AudioConfig,
    pub tts: TtsConfig,
    pub subtitles: SubtitleConfig,
    pub hotkeys: HotkeysConfig,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
    #[serde(default)]
    pub presets: Vec<PromptPreset>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            proxy: "socks5://127.0.0.1:1080".to_string(),
            use_proxy: false,
            auto_fallback: true,
            active_model_index: 0,
            active_preset_index: -1,
            speaker_gender: SpeakerGender::Auto,
            groq_api_key: String::new(),
            incoming_api_key: String::new(),
            incoming_prompt: Self::default_incoming_prompt(),
            audio: AudioConfig {
                input_device: String::new(),
                output_device: String::new(),
                loopback_device: String::new(),
                loopback_pause_ms: default_loopback_pause_ms(),
                loopback_threshold: default_loopback_threshold(),
                loopback_max_sec: default_loopback_max_sec(),
                vad_mode: true,
                vad_pause_ms: 2000,
                vad_threshold: 0.035,
                queue_limit: 3,
            },
            tts: TtsConfig {
                voice: "en-GB-SoniaNeural".to_string(),
                pitch_hz: -8,
                rate_percent: -15,
                use_local_tts: false,
                local_tts_url: default_local_tts_url(),
                local_tts_voice: default_local_tts_voice(),
                autostart_local_tts: default_autostart_local_tts(),
                local_tts_workdir: default_local_tts_workdir(),
                local_tts_python: String::new(),
                local_tts_args: default_local_tts_args(),
            },
            subtitles: SubtitleConfig {
                enabled: true,
                font_size: 24.0,
                bg_opacity: 0.45,
                max_lines: default_subtitle_max_lines(),
                pos: [420.0, 780.0],
                size: [680.0, 220.0],
                templates_open: false,
                tts_voice: default_subtitle_tts_voice(),
                tts_speed: default_subtitle_tts_speed(),
                tts_pitch_st: default_subtitle_tts_pitch_st(),
            },
            hotkeys: HotkeysConfig {
                toggle_translate: "F8".to_string(),
                push_to_talk: "Alt".to_string(),
                reset_queue: "F9".to_string(),
                toggle_subtitles: "F10".to_string(),
                passthrough: "F7".to_string(),
            },
            models: vec![
                ModelConfig {
                    name: "Gemma 4 31B (AI Studio)".to_string(),
                    provider: ProviderKind::Gemini,
                    base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
                    model_id: "gemma-4-31b-it".to_string(),
                    api_key: String::new(),
                },
                ModelConfig {
                    name: "Groq Llama 3.3 70B".to_string(),
                    provider: ProviderKind::OpenaiCompat,
                    base_url: "https://api.groq.com/openai/v1".to_string(),
                    model_id: "llama-3.3-70b-versatile".to_string(),
                    api_key: String::new(),
                },
            ],
            presets: vec![],
        }
    }
}

impl AppConfig {
    pub fn load_with_warning() -> (Self, Option<String>) {
        let path = config_path();
        // Миграция: конфига рядом с exe ещё нет, но он лежит в текущей рабочей директории — забрать его.
        if !path.exists() {
            if let Ok(cwd) = std::env::current_dir() {
                let legacy = cwd.join(CONFIG_PATH);
                if legacy != path && legacy.exists() {
                    let _ = fs::copy(&legacy, &path);
                }
            }
        }
        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(text) => match toml::from_str::<AppConfig>(&text) {
                    Ok(cfg) => return (cfg, None),
                    Err(e) => {
                        let backup = path.with_extension("toml.bak");
                        let _ = fs::copy(&path, &backup);
                        return (
                            Self::default(),
                            Some(format!(
                                "config.toml не прочитан ({}) — копия сохранена в {}",
                                e,
                                backup.display()
                            )),
                        );
                    }
                },
                Err(e) => {
                    return (
                        Self::default(),
                        Some(format!("Не удалось прочитать {}: {}", path.display(), e)),
                    );
                }
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        (cfg, None)
    }

    pub fn load() -> Self {
        Self::load_with_warning().0
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_path();
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        // Атомарная запись: сначала во временный файл, затем подмена.
        fs::write(&tmp, &text)?;
        if fs::rename(&tmp, &path).is_err() {
            // Если подмена не удалась (файл занят и т.п.) — прямая запись, временный файл убрать.
            let _ = fs::remove_file(&tmp);
            fs::write(&path, &text)?;
        }
        Ok(())
    }

    pub fn build_system_prompt(&self) -> String {
        let base = if self.active_preset_index >= 0 {
            self.presets
                .get(self.active_preset_index as usize)
                .map(|p| p.prompt.clone())
                .unwrap_or_else(Self::default_base_prompt)
        } else {
            Self::default_base_prompt()
        };

        let gender_suffix = match self.speaker_gender {
            SpeakerGender::Auto => "",
            SpeakerGender::Male => "\nAlways translate and phrase the speech strictly from a male persona/perspective.",
            SpeakerGender::Female => "\nAlways translate and phrase the speech strictly from a female persona/perspective.",
        };

        format!("{}{}", base.trim(), gender_suffix)
    }

    pub fn default_base_prompt() -> String {
        "You are a real-time spoken Russian-to-English translator for live voice chat.\n\
         Translate the user's speech into natural, casual, everyday spoken English.\n\
         Keep the exact tone, emotion, and slang without censoring.\n\
         Output ONLY the translated English text ready for TTS. No quotes, no notes."
            .to_string()
    }

    pub fn default_incoming_prompt() -> String {
        "You are a real-time voice call translator for live subtitles.\n\
         Listen to the interlocutor's audio (primarily in English) and translate what they say into natural, spoken Russian.\n\
         Strict rules:\n\
         1. Output ONLY the Russian translation. No explanations, no quotes, no markdown, no prefixes.\n\
         2. Preserve the exact tone, slang, emotions, and explicit/informal language if present — never censor or soften.\n\
         3. Output complete, natural Russian sentences so they read smoothly as live subtitles. No bullet lists, numbering, or extra blank lines.\n\
         4. Do not force a specific grammatical gender; follow only what is clear from the speaker's words.\n\
         5. If the audio contains only silence, background noise, breathing, laughter, clicks, or no actual speech, output strictly: [NO_SPEECH]"
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses_and_has_local_tts_defaults() {
        let cfg: AppConfig =
            toml::from_str(include_str!("../config.example.toml")).expect("config.example.toml должен парситься");
        assert_eq!(cfg.tts.local_tts_url, "http://127.0.0.1:8880/v1/audio/speech");
        assert_eq!(cfg.tts.local_tts_voice, "bf_emma");
        assert!(cfg.tts.autostart_local_tts);
        assert_eq!(cfg.tts.local_tts_workdir, r"C:\Tools\kokoro-tts");
        assert_eq!(cfg.tts.local_tts_args, "server.py");
        assert_eq!(cfg.subtitles.tts_voice, "dima");
        assert_eq!(cfg.subtitles.tts_speed, 1.0);
        assert_eq!(cfg.subtitles.tts_pitch_st, 0.0);
    }

    #[test]
    fn old_config_without_new_tts_fields_still_parses() {
        let old = include_str!("../config.example.toml")
            .lines()
            .filter(|l| !l.starts_with("autostart_local_tts")
                && !l.starts_with("local_tts_workdir")
                && !l.starts_with("local_tts_python")
                && !l.starts_with("local_tts_args")
                && !l.starts_with("tts_voice")
                && !l.starts_with("tts_speed")
                && !l.starts_with("tts_pitch_st"))
            .collect::<Vec<_>>()
            .join("\n");
        let cfg: AppConfig = toml::from_str(&old).expect("старый конфиг без новых полей должен парситься");
        assert!(cfg.tts.autostart_local_tts);
        assert_eq!(cfg.tts.local_tts_workdir, r"C:\Tools\kokoro-tts");
        assert!(cfg.tts.local_tts_python.is_empty());
        assert_eq!(cfg.tts.local_tts_args, "server.py");
        assert_eq!(cfg.subtitles.tts_voice, "dima");
        assert_eq!(cfg.subtitles.tts_speed, 1.0);
        assert_eq!(cfg.subtitles.tts_pitch_st, 0.0);
    }
}
