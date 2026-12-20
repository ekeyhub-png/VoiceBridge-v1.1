pub mod main_panel;
pub mod settings;
pub mod subtitles;

use crate::state::SharedState;
use eframe::egui;
use std::sync::Arc;
use tokio::runtime::Handle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    ModelsAndNet,
    Presets,
    AudioAndKeys,
    Help,
}

pub struct VoiceBridgeApp {
    pub state: Arc<SharedState>,
    pub rt: Handle,
    pub show_settings: bool,
    pub settings_tab: SettingsTab,
    pub editing_preset_idx: Option<usize>,
    pub draft_preset_name: String,
    pub draft_preset_prompt: String,
    /// Позиция/размер окна субтитров применены из конфига только на первом кадре
    pub subtitles_viewport_ready: bool,
}

impl VoiceBridgeApp {
    pub fn new(cc: &eframe::CreationContext<'_>, state: Arc<SharedState>, rt: Handle) -> Self {
        setup_calibri_font(&cc.egui_ctx);
        apply_dark_theme(&cc.egui_ctx);
        Self {
            state,
            rt,
            show_settings: false,
            settings_tab: SettingsTab::ModelsAndNet,
            editing_preset_idx: None,
            draft_preset_name: String::new(),
            draft_preset_prompt: String::new(),
            subtitles_viewport_ready: false,
        }
    }
}

impl eframe::App for VoiceBridgeApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Главная панель управления
        main_panel::render_main_panel(self, ctx);

        // 2. Полупрозрачное окно субтитров (всегда открывается, если включено)
        let show_subs = self
            .state
            .config
            .read()
            .map(|c| c.subtitles.enabled)
            .unwrap_or(true);
        if show_subs {
            subtitles::render_subtitles_viewport(self, ctx);
        } else {
            // При следующем включении субтитров заново применить сохранённые позицию/размер
            self.subtitles_viewport_ready = false;
        }

        // 3. Окно настроек (4 вкладки, включая Помощь)
        if self.show_settings {
            settings::render_settings_window(self, ctx);
        }

        // Плавное обновление индикатора микрофона и статусов
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
}

fn setup_calibri_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let calibri_paths = [
        "C:\\Windows\\Fonts\\calibri.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ];
    for path in calibri_paths {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("calibri".to_owned(), egui::FontData::from_owned(bytes));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "calibri".to_owned());
            ctx.set_fonts(fonts);
            break;
        }
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui::Color32::from_rgb(24, 26, 30);
    visuals.panel_fill = egui::Color32::from_rgb(24, 26, 30);
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(33, 36, 42);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(40, 44, 52);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(52, 58, 68);
    visuals.selection.bg_fill = egui::Color32::from_rgb(34, 139, 87);
    ctx.set_visuals(visuals);

    // Размеры шрифта интерфейса как в Word (1 pt Word ≈ 1.33 px):
    // выбран размер Word 8 pt → Body ≈ 11 px. Текста субтитров не касается —
    // там размер задаётся отдельно в subtitles.font_size.
    let mut style = (*ctx.style()).clone();
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(9.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(11.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(10.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(10.5, egui::FontFamily::Monospace),
    );
    ctx.set_style(style);
}
