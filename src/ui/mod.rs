pub mod main_panel;
pub mod settings;
pub mod subtitles;
pub mod templates_panel;

use crate::state::{PlayItem, SharedState};
use crate::ui::templates_panel::TemplatesUi;
use eframe::egui;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::mpsc as tokio_mpsc;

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
    /// Отправитель в очередь плеера (для заготовок из окна субтитров).
    pub play_tx: tokio_mpsc::UnboundedSender<PlayItem>,
    pub show_settings: bool,
    pub settings_tab: SettingsTab,
    pub editing_preset_idx: Option<usize>,
    pub draft_preset_name: String,
    pub draft_preset_prompt: String,
    /// Позиция/размер окна субтитров применены из конфига только на первом кадре
    pub subtitles_viewport_ready: bool,
    pub templates_ui: TemplatesUi,
}

impl VoiceBridgeApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: Arc<SharedState>,
        rt: Handle,
        play_tx: tokio_mpsc::UnboundedSender<PlayItem>,
    ) -> Self {
        setup_calibri_font(&cc.egui_ctx);
        apply_dark_theme(&cc.egui_ctx);
        Self {
            state,
            rt,
            play_tx,
            show_settings: false,
            settings_tab: SettingsTab::ModelsAndNet,
            editing_preset_idx: None,
            draft_preset_name: String::new(),
            draft_preset_prompt: String::new(),
            subtitles_viewport_ready: false,
            templates_ui: TemplatesUi::new(),
        }
    }
}

impl eframe::App for VoiceBridgeApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // События фоновой генерации заготовок (прогресс/готово/ошибка)
        self.templates_ui.poll_events(&self.state);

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
    // Всегда тёмная тема, независимо от темы Windows: иначе при светлой системной
    // теме стили попадали только в dark_style, а рисовалась светлая (кнопки с белым
    // текстом на белом фоне становились невидимыми).
    ctx.set_theme(egui::ThemePreference::Dark);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui::Color32::from_rgb(24, 26, 30);
    visuals.panel_fill = egui::Color32::from_rgb(24, 26, 30);
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(33, 36, 42);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(66, 72, 84);
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(66, 72, 84);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(104, 112, 126));
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(84, 92, 106);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(84, 92, 106);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 148, 164));
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(98, 108, 124);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(98, 108, 124);
    visuals.selection.bg_fill = egui::Color32::from_rgb(34, 139, 87);

    // Применяем и к тёмной, и к светлой теме: egui хранит их раздельно, а активная
    // тема может определиться системной уже после создания приложения.
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    // Крупные размеры шрифта интерфейса. Текста субтитров не касается —
    // там размер задаётся отдельно в subtitles.font_size.
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::new(12.5, egui::FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::new(16.0, egui::FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::new(15.5, egui::FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::new(19.0, egui::FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::new(14.5, egui::FontFamily::Monospace),
        );
    });
}
