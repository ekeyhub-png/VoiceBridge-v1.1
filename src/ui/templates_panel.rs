//! Панель «Templates» в окне субтитров и окно добавления/правки заготовок.
//! Спецификация: TEMPLATES.md.

use crate::audio::play_preview_mp3;
use crate::state::{PlayItem, SharedState};
use crate::templates::{
    spawn_add_templates, spawn_edit_template, spawn_regenerate_template, voice_signature,
    CancelToken, TemplateEvent, MAX_TEMPLATES,
};
use eframe::egui;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::mpsc as tokio_mpsc;

/// Доля ширины окна субтитров, которую занимает колонка Templates (треть окна).
pub const PANEL_FRACTION: f32 = 1.0 / 3.0;
/// Минимальная ширина колонки, чтобы карточки оставались читаемыми.
pub const PANEL_MIN_WIDTH: f32 = 220.0;

/// Ширина правой колонки Templates при общей ширине окна субтитров `window_width`.
pub fn panel_width(window_width: f32) -> f32 {
    (window_width * PANEL_FRACTION).max(PANEL_MIN_WIDTH)
}
const FLASH_DURATION: Duration = Duration::from_millis(450);

const COL_TEXT: egui::Color32 = egui::Color32::from_rgb(240, 244, 250);
const COL_SUB: egui::Color32 = egui::Color32::from_rgb(170, 178, 190);
const COL_GREEN: egui::Color32 = egui::Color32::from_rgb(74, 222, 128);
const COL_YELLOW: egui::Color32 = egui::Color32::from_rgb(234, 179, 8);
const COL_RED: egui::Color32 = egui::Color32::from_rgb(248, 113, 113);
const COL_ORANGE: egui::Color32 = egui::Color32::from_rgb(180, 110, 20);
const COL_ACCENT: egui::Color32 = egui::Color32::from_rgb(34, 139, 87);

#[derive(Debug, Clone)]
pub enum TemplateDialogMode {
    Add,
    Edit { id: String },
}

pub struct TemplateDialog {
    pub mode: TemplateDialogMode,
    pub ru: String,
    pub en: String,
    /// RU на момент открытия/последней успешной генерации — чтобы понять, изменён ли он.
    pub original_ru: String,
    pub busy: bool,
    pub status: String,
    pub error: Option<String>,
    /// Токен отмены текущей фоновой генерации (есть, пока идёт генерация).
    pub cancel_token: Option<Arc<CancelToken>>,
}

pub struct TemplatesUi {
    pub edit_mode: bool,
    pub dialog: Option<TemplateDialog>,
    /// id карточки, у которой сейчас открыто подтверждение удаления.
    pub confirm_delete: Option<String>,
    /// Открыто подтверждение «Очистить все заготовки».
    pub confirm_clear: bool,
    /// id последней отправленной заготовки и время клика (для «мигания»).
    pub flash: Option<(String, Instant)>,
    pub events_tx: Sender<TemplateEvent>,
    pub events_rx: Receiver<TemplateEvent>,
}

impl TemplatesUi {
    pub fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            edit_mode: false,
            dialog: None,
            confirm_delete: None,
            confirm_clear: false,
            flash: None,
            events_tx: tx,
            events_rx: rx,
        }
    }

    /// Забирает события фоновой генерации; обновляет окно ввода.
    pub fn poll_events(&mut self, state: &SharedState) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                TemplateEvent::Progress(text) => {
                    if let Some(d) = self.dialog.as_mut() {
                        d.busy = true;
                        d.status = text;
                        d.error = None;
                    }
                }
                TemplateEvent::Done { id } => {
                    let mut close_dialog = false;
                    if let Some(d) = self.dialog.as_mut() {
                        d.cancel_token = None;
                        match &d.mode {
                            TemplateDialogMode::Edit { id: edit_id } if *edit_id == id => {
                                if let Ok(store) = state.templates.read() {
                                    if let Some(t) = store.get(edit_id) {
                                        d.ru = t.ru.clone();
                                        d.en = t.en.clone();
                                        d.original_ru = t.ru.clone();
                                    }
                                }
                                d.busy = false;
                                d.status = "Готово".to_string();
                                d.error = None;
                            }
                            _ => close_dialog = true,
                        }
                    }
                    if close_dialog {
                        self.dialog = None;
                    }
                }
                TemplateEvent::Error(msg) => {
                    if let Some(d) = self.dialog.as_mut() {
                        d.busy = false;
                        d.cancel_token = None;
                        d.status.clear();
                        d.error = Some(msg);
                    }
                }
                TemplateEvent::Cancelled => {
                    if let Some(d) = self.dialog.as_mut() {
                        d.busy = false;
                        d.cancel_token = None;
                        d.error = None;
                        d.status = "Отменено".to_string();
                    }
                }
            }
        }
    }
}

enum CardAction {
    Send(String),
    Preview(String),
    Regenerate(String),
    OpenEdit(String),
    Delete(String),
}

/// Рисует линию по периметру прямоугольника, заполненную на progress (0..1) по часовой
/// стрелке начиная с левого верхнего угла.
fn paint_progress_border(
    painter: &egui::Painter,
    rect: egui::Rect,
    progress: f32,
    color: egui::Color32,
    width: f32,
) {
    let p = progress.clamp(0.0, 1.0);
    if p <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    let seg_len = [rect.width(), rect.height(), rect.width(), rect.height()];
    let total: f32 = rect.width() * 2.0 + rect.height() * 2.0;
    let mut remaining = total * p;
    let mut pts = vec![corners[0]];
    for i in 0..4 {
        if remaining <= 0.0 {
            break;
        }
        let seg = seg_len[i];
        if remaining >= seg {
            pts.push(corners[i + 1]);
            remaining -= seg;
        } else {
            let t = remaining / seg;
            pts.push(corners[i].lerp(corners[i + 1], t));
            remaining = 0.0;
        }
    }
    if pts.len() >= 2 {
        painter.add(egui::Shape::line(pts, egui::Stroke::new(width, color)));
    }
}

fn dec_counter(c: &AtomicUsize) {
    let _ = c.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
        Some(v.saturating_sub(1))
    });
}

fn set_status(state: &SharedState, msg: String) {
    if let Ok(mut m) = state.status_message.write() {
        *m = msg;
    }
}

fn template_mp3_and_speed(state: &SharedState, id: &str) -> Option<(std::path::PathBuf, f32)> {
    let store = state.templates.read().ok()?;
    let tpl = store.get(id)?;
    Some((store.mp3_path(tpl), tpl.speed))
}

fn report_file_error(state: &SharedState, id: &str, err: &std::io::Error) {
    let msg = format!("Файл озвучки недоступен: {}", err);
    if let Ok(mut store) = state.templates.write() {
        store.errors.insert(id.to_string(), msg.clone());
    }
    set_status(state, format!("Templates: {}", msg));
}

/// Отправка заготовки собеседнику: читает готовый mp3 и ставит в общую FIFO-очередь плеера.
fn send_template(
    state: &Arc<SharedState>,
    play_tx: &tokio_mpsc::UnboundedSender<PlayItem>,
    id: &str,
) {
    let Some((path, speed)) = template_mp3_and_speed(state, id) else {
        return;
    };
    match fs::read(&path) {
        Ok(mp3) => {
            let cancel_epoch = state.template_epoch();
            state.template_queue_count.fetch_add(1, Ordering::SeqCst);
            state.queue_count.fetch_add(1, Ordering::SeqCst);
            // «Сброс»/мьют успели проскочить между захватом epoch и постановкой в очередь.
            if !state.is_template_current(cancel_epoch) {
                dec_counter(&state.template_queue_count);
                dec_counter(&state.queue_count);
                return;
            }
            let item = PlayItem::Template {
                cancel_epoch,
                id: id.to_string(),
                mp3,
                speed,
            };
            if play_tx.send(item).is_err() {
                dec_counter(&state.template_queue_count);
                dec_counter(&state.queue_count);
                set_status(state, "Templates: плеер недоступен".to_string());
            }
        }
        Err(e) => report_file_error(state, id, &e),
    }
}

/// Предпрослушивание заготовки в наушники (устройство по умолчанию, не в VB-Cable).
fn preview_template(state: &Arc<SharedState>, id: &str) {
    let Some((path, speed)) = template_mp3_and_speed(state, id) else {
        return;
    };
    match fs::read(&path) {
        Ok(bytes) => play_preview_mp3(state.clone(), bytes, speed),
        Err(e) => report_file_error(state, id, &e),
    }
}

/// Правая колонка Templates внутри окна субтитров.
pub fn render_panel(
    ui: &mut egui::Ui,
    state: &Arc<SharedState>,
    rt: &Handle,
    play_tx: &tokio_mpsc::UnboundedSender<PlayItem>,
    tui: &mut TemplatesUi,
) {
    let cur_sig = state
        .config
        .read()
        .map(|c| voice_signature(&c))
        .unwrap_or_default();
    let (items, busy, errors) = match state.templates.read() {
        Ok(s) => (s.items.clone(), s.busy.clone(), s.errors.clone()),
        Err(_) => (Vec::new(), Default::default(), Default::default()),
    };
    let dialog_busy = tui.dialog.as_ref().map(|d| d.busy).unwrap_or(false);
    let any_busy = !busy.is_empty() || dialog_busy;
    let mut clear_ui_clicked = false;

    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("Templates ({}/{})", items.len(), MAX_TEMPLATES))
                .size(16.5)
                .strong()
                .color(COL_TEXT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let edit_fill = if tui.edit_mode {
                COL_ACCENT
            } else {
                egui::Color32::from_rgb(66, 72, 84)
            };
            let edit_resp = ui
                .add_enabled(
                    !dialog_busy,
                    egui::Button::new(
                        egui::RichText::new("Правка")
                            .size(14.5)
                            .color(egui::Color32::WHITE),
                    )
                    .fill(edit_fill),
                )
                .on_hover_text("Режим правки: изменить / удалить / переозвучить");
            if edit_resp.clicked() {
                tui.edit_mode = !tui.edit_mode;
                tui.confirm_delete = None;
                tui.confirm_clear = false;
            }
        });
    });
    ui.add_space(4.0);
    // Вторая строка: «Добавить» и «Очистить» — в узкой колонке (треть окна)
    // все три кнопки в одну строку с заголовком не помещаются.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let add_resp = ui
            .add_enabled(
                !dialog_busy,
                egui::Button::new(
                    egui::RichText::new("+ Добавить")
                        .size(14.5)
                        .color(egui::Color32::WHITE),
                )
                .fill(COL_ACCENT),
            )
            .on_hover_text("Добавить заготовку: RU → перевод EN → озвучка текущим голосом");
        if add_resp.clicked() {
            tui.confirm_delete = None;
            tui.confirm_clear = false;
            tui.dialog = Some(TemplateDialog {
                mode: TemplateDialogMode::Add,
                ru: String::new(),
                en: String::new(),
                original_ru: String::new(),
                busy: false,
                status: String::new(),
                error: None,
                cancel_token: None,
            });
        }
        if tui.confirm_clear {
            let can_clear = !items.is_empty() && !any_busy;
            let do_clear = ui
                .add_enabled(
                    can_clear,
                    egui::Button::new(
                        egui::RichText::new("Точно очистить?")
                            .size(14.0)
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(220, 38, 38)),
                )
                .clicked();
            let cancel = ui.small_button("Отмена").clicked();
            if do_clear {
                clear_ui_clicked = true;
                if let Ok(mut store) = state.templates.write() {
                    store.clear();
                }
                tui.flash = None;
                tui.confirm_delete = None;
                tui.confirm_clear = false;
            } else if cancel {
                clear_ui_clicked = true;
                tui.confirm_clear = false;
            }
        } else {
            let can_clear = !items.is_empty() && !any_busy;
            let clear_resp = ui
                .add_enabled(
                    can_clear,
                    egui::Button::new(
                        egui::RichText::new("Очистить")
                            .size(14.0)
                            .color(COL_RED),
                    )
                    .fill(egui::Color32::from_rgb(72, 42, 46)),
                )
                .on_hover_text("Удалить все заготовки и их озвучку")
                .on_disabled_hover_text("Нет заготовок для удаления или идёт генерация");
            if clear_resp.clicked() {
                tui.confirm_clear = true;
                tui.confirm_delete = None;
                clear_ui_clicked = true;
            }
        }
    });
    ui.add_space(6.0);

    let now = Instant::now();
    let anim_time = ui.input(|i| i.time) as f32;
    let now_playing = state
        .template_playing
        .read()
        .ok()
        .and_then(|p| p.clone());
    // Прогресс отдачи текущей заготовки собеседнику (0..1).
    let play_progress = if now_playing.is_some() {
        let total = state.template_play_total_ms.load(Ordering::Relaxed);
        let pos = state.template_play_pos_ms.load(Ordering::Relaxed);
        if total > 0 {
            (pos as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let flash_id = tui.flash.as_ref().and_then(|(id, t)| {
        if now.duration_since(*t) < FLASH_DURATION {
            Some(id.clone())
        } else {
            None
        }
    });
    let edit_mode = tui.edit_mode;
    let confirm_delete = tui.confirm_delete.clone();

    let mut actions: Vec<CardAction> = Vec::new();
    let mut new_confirm: Option<Option<String>> = None;

    egui::ScrollArea::vertical()
        .id_salt("templates_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if items.is_empty() {
                ui.add_space(10.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Заготовок пока нет. Нажми «+ Добавить»: фраза переведётся и озвучится заранее, а в звонке будет отправляться одним кликом.",
                        )
                        .size(13.0)
                        .color(COL_SUB),
                    )
                    .wrap(),
                );
                return;
            }

            for item in &items {
                let is_playing = now_playing.as_deref() == Some(item.id.as_str());
                let is_stale = item.voice_sig != cur_sig;
                let is_flash = flash_id.as_deref() == Some(item.id.as_str());
                let item_busy = busy.contains_key(&item.id);

                let mut frame = egui::Frame::group(ui.style())
                    .inner_margin(egui::Margin::same(8.0))
                    .fill(egui::Color32::from_rgb(38, 42, 50));
                if is_playing {
                    frame = frame
                        .stroke(egui::Stroke::new(
                            1.5_f32,
                            egui::Color32::from_rgb(34, 110, 70),
                        ))
                        .fill(egui::Color32::from_rgb(28, 48, 36));
                } else if is_flash {
                    frame = frame.fill(egui::Color32::from_rgb(48, 68, 58));
                } else if is_stale {
                    frame = frame.stroke(egui::Stroke::new(1.0_f32, COL_ORANGE));
                }

                let card_resp = frame.show(ui, |ui| {
                    let card_w = ui.available_width();
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let text_w = (card_w - 44.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(text_w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_width(text_w);
                                // EN — крупный кликабельный текст: клик отправляет собеседнику.
                                if edit_mode {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&item.en)
                                                .size(15.5)
                                                .strong()
                                                .color(COL_TEXT),
                                        )
                                        .wrap(),
                                    );
                                } else {
                                    let en_color = if is_playing { COL_GREEN } else { COL_TEXT };
                                    let resp = ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(&item.en)
                                                    .size(15.5)
                                                    .strong()
                                                    .color(en_color),
                                            )
                                            .sense(egui::Sense::click())
                                            .wrap(),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("Отправить собеседнику (клик)");
                                    if resp.clicked() {
                                        actions.push(CardAction::Send(item.id.clone()));
                                    }
                                }
                                // RU — мелкая подпись.
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&item.ru).size(12.5).color(COL_SUB),
                                    )
                                    .wrap(),
                                );

                                // Статусы: устарело / генерация / играет.
                                if is_stale || item_busy || is_playing {
                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        if is_stale {
                                            let badge = ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("устарело")
                                                            .size(11.5)
                                                            .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(COL_ORANGE),
                                                )
                                                .on_hover_text(
                                                    "Голос или настройки TTS изменились — клик, чтобы переозвучить",
                                                );
                                            if badge.clicked() {
                                                actions.push(CardAction::Regenerate(item.id.clone()));
                                            }
                                        }
                                        if let Some(st) = busy.get(&item.id) {
                                            ui.spinner();
                                            ui.label(
                                                egui::RichText::new(st).size(12.0).color(COL_YELLOW),
                                            );
                                        }
                                        if is_playing {
                                            for k in 0..3 {
                                                let phase = anim_time * 6.0 - k as f32 * 0.9;
                                                let a = 0.25 + 0.75 * (0.5 + 0.5 * phase.sin());
                                                ui.label(
                                                    egui::RichText::new("●")
                                                        .size(12.0)
                                                        .color(egui::Color32::from_rgba_unmultiplied(
                                                            74,
                                                            222,
                                                            128,
                                                            (a * 255.0) as u8,
                                                        )),
                                                );
                                            }
                                            ui.label(
                                                egui::RichText::new("играет…")
                                                    .size(12.0)
                                                    .color(COL_GREEN),
                                            );
                                        }
                                    });
                                }

                                if let Some(err) = errors.get(&item.id) {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(err).size(12.0).color(COL_RED),
                                        )
                                        .wrap(),
                                    );
                                }

                                if edit_mode
                                    || confirm_delete.as_deref() == Some(item.id.as_str())
                                {
                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        if edit_mode {
                                            ui.add_enabled_ui(!item_busy, |ui| {
                                                if ui.small_button("Изменить").clicked() {
                                                    actions.push(CardAction::OpenEdit(
                                                        item.id.clone(),
                                                    ));
                                                }
                                            });
                                        }
                                        if confirm_delete.as_deref() == Some(item.id.as_str()) {
                                            let yes = ui.add(
                                                egui::Button::new(
                                                    egui::RichText::new("Точно удалить?")
                                                        .size(13.0)
                                                        .strong()
                                                        .color(egui::Color32::WHITE),
                                                )
                                                .fill(egui::Color32::from_rgb(220, 38, 38)),
                                            );
                                            if yes.clicked() {
                                                actions.push(CardAction::Delete(item.id.clone()));
                                            }
                                            if ui.small_button("Отмена").clicked() {
                                                new_confirm = Some(None);
                                            }
                                        }
                                    });
                                }
                            },
                        );

                        // ▶ — предпрослушивание в наушники (собеседник не слышит);
                        // ✕ — удалить заготовку (с подтверждением в карточке).
                        ui.vertical(|ui| {
                            let play_btn = ui.add_sized(
                                [32.0, 32.0],
                                egui::Button::new(
                                    egui::RichText::new("▶")
                                        .size(15.0)
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(egui::Color32::from_rgb(66, 72, 84)),
                            );
                            if play_btn
                                .on_hover_text("Прослушать в наушники (собеседник не слышит)")
                                .clicked()
                            {
                                actions.push(CardAction::Preview(item.id.clone()));
                            }
                            ui.add_space(4.0);
                            let del_btn = ui
                                .add_enabled(
                                    !item_busy,
                                    egui::Button::new(
                                        egui::RichText::new("✕")
                                            .size(13.0)
                                            .color(COL_RED),
                                    )
                                    .fill(egui::Color32::from_rgb(72, 42, 46)),
                                )
                                .on_hover_text("Удалить заготовку");
                            if del_btn.clicked() {
                                new_confirm = Some(Some(item.id.clone()));
                                tui.confirm_clear = false;
                            }
                        });
                    });
                });

                // Тонкая полоса по периметру карточки: заполняется по мере отдачи
                // звука собеседнику (пока идёт воспроизведение, его не прерывает
                // «Прямой микрофон» и прочая активность программы).
                if is_playing {
                    paint_progress_border(
                        ui.painter(),
                        card_resp.response.rect.expand(1.0),
                        play_progress,
                        COL_GREEN,
                        2.5,
                    );
                }
            }
        });

    let clicked_anywhere = ui.input(|i| i.pointer.any_click());
    for action in actions {
        match action {
            CardAction::Send(id) => {
                tui.flash = Some((id.clone(), Instant::now()));
                tui.confirm_delete = None;
                send_template(state, play_tx, &id);
            }
            CardAction::Preview(id) => preview_template(state, &id),
            CardAction::Regenerate(id) => {
                tui.confirm_delete = None;
                spawn_regenerate_template(state.clone(), rt, id);
            }
            CardAction::OpenEdit(id) => {
                let tpl = state
                    .templates
                    .read()
                    .ok()
                    .and_then(|s| s.get(&id).cloned());
                if let Some(tpl) = tpl {
                    tui.dialog = Some(TemplateDialog {
                        mode: TemplateDialogMode::Edit {
                            id: tpl.id.clone(),
                        },
                        ru: tpl.ru.clone(),
                        en: tpl.en.clone(),
                        original_ru: tpl.ru,
                        busy: false,
                        status: String::new(),
                        error: None,
                        cancel_token: None,
                    });
                }
            }
            CardAction::Delete(id) => {
                if let Ok(mut store) = state.templates.write() {
                    store.remove(&id);
                }
                tui.confirm_delete = None;
                tui.confirm_clear = false;
                if tui
                    .flash
                    .as_ref()
                    .map(|(fid, _)| fid == &id)
                    .unwrap_or(false)
                {
                    tui.flash = None;
                }
            }
        }
    }

    match new_confirm {
        Some(v) => tui.confirm_delete = v,
        None => {
            // Подтверждение удаления сбрасывается при клике в любое другое место.
            if tui.confirm_delete.is_some() && clicked_anywhere {
                tui.confirm_delete = None;
            }
        }
    }
    // Подтверждение «Очистить» тоже сбрасывается при клике мимо его кнопок.
    if tui.confirm_clear && clicked_anywhere && !clear_ui_clicked {
        tui.confirm_clear = false;
    }

    // Затухание «мигания»: убираем устаревшую метку.
    if let Some((_, t)) = &tui.flash {
        if now.duration_since(*t) >= FLASH_DURATION {
            tui.flash = None;
        }
    }
}

/// Окно ввода текста (добавление / правка). Рисуется внутри viewport окна субтитров.
pub fn render_dialog(
    ctx: &egui::Context,
    state: &Arc<SharedState>,
    rt: &Handle,
    tui: &mut TemplatesUi,
) {
    if tui.dialog.is_none() {
        return;
    }
    let tx = tui.events_tx.clone();
    let mut close = false;
    let mut start_add: Option<(Vec<String>, Arc<CancelToken>)> = None;
    let mut start_edit: Option<(String, String, String, bool, Arc<CancelToken>)> = None;
    let mut preview_id: Option<String> = None;

    if let Some(dialog) = tui.dialog.as_mut() {
        let is_edit = matches!(dialog.mode, TemplateDialogMode::Edit { .. });
        let title = if is_edit {
            "Изменить заготовку"
        } else {
            "Новая заготовка"
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let input_font = egui::FontId::new(15.5, egui::FontFamily::Proportional);
                let hint = |ui: &mut egui::Ui, t: &str| {
                    ui.label(egui::RichText::new(t).size(13.0).color(COL_SUB));
                };
                match &dialog.mode {
                    TemplateDialogMode::Add => {
                        hint(
                            ui,
                            "Текст на русском (каждая строка — отдельная заготовка):",
                        );
                        ui.add_enabled_ui(!dialog.busy, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut dialog.ru)
                                    .desired_rows(4)
                                    .desired_width(f32::INFINITY)
                                    .font(input_font.clone()),
                            );
                        });
                    }
                    TemplateDialogMode::Edit { .. } => {
                        hint(ui, "Русский текст (RU):");
                        ui.add_enabled_ui(!dialog.busy, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut dialog.ru)
                                    .desired_rows(2)
                                    .desired_width(f32::INFINITY)
                                    .font(input_font.clone()),
                            );
                        });
                        ui.add_space(6.0);
                        hint(ui, "Английский текст — то, что озвучивается (EN):");
                        ui.add_enabled_ui(!dialog.busy, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut dialog.en)
                                    .desired_rows(3)
                                    .desired_width(f32::INFINITY)
                                    .font(input_font.clone()),
                            );
                        });
                        if dialog.ru.trim() != dialog.original_ru.trim() {
                            ui.label(
                                egui::RichText::new(
                                    "RU изменён — при генерации перевод EN пересчитается.",
                                )
                                .size(12.5)
                                .color(COL_YELLOW),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "RU не изменён — озвучится текст EN с учётом твоих правок.",
                                )
                                .size(12.5)
                                .color(COL_SUB),
                            );
                        }
                    }
                }

                if dialog.busy {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let st = if dialog.status.is_empty() {
                            "Генерация…"
                        } else {
                            dialog.status.as_str()
                        };
                        ui.label(egui::RichText::new(st).size(14.0).color(COL_YELLOW));
                    });
                } else if dialog.error.is_none() && !dialog.status.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&dialog.status).size(14.0).color(COL_GREEN));
                }
                if let Some(err) = &dialog.error {
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(err).size(13.5).color(COL_RED),
                        )
                        .wrap(),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let can_generate = !dialog.busy && !dialog.ru.trim().is_empty();
                    if ui
                        .add_enabled(
                            can_generate,
                            egui::Button::new(
                                egui::RichText::new("Сгенерировать").size(15.0),
                            ),
                        )
                        .clicked()
                    {
                        match &dialog.mode {
                            TemplateDialogMode::Add => {
                                let lines: Vec<String> = dialog
                                    .ru
                                    .lines()
                                    .map(|l| l.trim().to_string())
                                    .filter(|l| !l.is_empty())
                                    .collect();
                                if !lines.is_empty() {
                                    let token = CancelToken::new();
                                    dialog.cancel_token = Some(token.clone());
                                    start_add = Some((lines, token));
                                }
                            }
                            TemplateDialogMode::Edit { id } => {
                                let ru = dialog.ru.trim().to_string();
                                let ru_changed = ru != dialog.original_ru.trim();
                                let token = CancelToken::new();
                                dialog.cancel_token = Some(token.clone());
                                start_edit = Some((
                                    id.clone(),
                                    ru,
                                    dialog.en.clone(),
                                    ru_changed,
                                    token,
                                ));
                            }
                        }
                        dialog.busy = true;
                        dialog.error = None;
                        dialog.status = "Запуск…".to_string();
                    }
                    if let TemplateDialogMode::Edit { id } = &dialog.mode {
                        let p = ui
                            .add_enabled(
                                !dialog.busy,
                                egui::Button::new(
                                    egui::RichText::new("▶ Прослушать").size(15.0),
                                ),
                            )
                            .on_hover_text("Прослушать сохранённую озвучку в наушниках");
                        if p.clicked() {
                            preview_id = Some(id.clone());
                        }
                    }
                    // Во время генерации кнопка остаётся активной и прерывает её.
                    let (close_label, close_hover) = if dialog.busy {
                        ("Отмена", "Прервать генерацию")
                    } else if is_edit {
                        ("Закрыть", "Закрыть окно")
                    } else {
                        ("Отмена", "Закрыть окно")
                    };
                    if ui
                        .add(egui::Button::new(
                            egui::RichText::new(close_label).size(15.0),
                        ))
                        .on_hover_text(close_hover)
                        .clicked()
                    {
                        if dialog.busy {
                            if let Some(tok) = dialog.cancel_token.as_ref() {
                                tok.cancel();
                            }
                            dialog.status = "Отмена…".to_string();
                        } else {
                            close = true;
                        }
                    }
                });
            });
    }

    if let Some(id) = preview_id {
        preview_template(state, &id);
    }
    if let Some((lines, cancel)) = start_add {
        if !lines.is_empty() {
            spawn_add_templates(state.clone(), rt, tx.clone(), lines, cancel);
        }
    }
    if let Some((id, ru, en, ru_changed, cancel)) = start_edit {
        if let Ok(mut store) = state.templates.write() {
            store.busy.insert(
                id.clone(),
                if ru_changed {
                    "Перевод…".to_string()
                } else {
                    "Озвучка…".to_string()
                },
            );
            store.errors.remove(&id);
        }
        spawn_edit_template(state.clone(), rt, tx, id, ru, en, ru_changed, cancel);
    }
    if close {
        tui.dialog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_is_third_of_window_width() {
        assert!((panel_width(900.0) - 300.0).abs() < 0.01);
        assert!((panel_width(1906.0) - 1906.0 / 3.0).abs() < 0.01);
        assert!(panel_width(300.0) >= PANEL_MIN_WIDTH);
    }
}
