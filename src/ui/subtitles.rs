use crate::state::{SharedState, StageStatus};
use crate::ui::templates_panel::{self, panel_width};
use crate::ui::VoiceBridgeApp;
use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LAST_GEOM_SAVE: Mutex<Option<Instant>> = Mutex::new(None);
/// После переключения колонки Templates окно меняет ширину не мгновенно —
/// на это время не сохраняем промежуточную геометрию.
static GEOM_SUSPEND_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

const GEOM_EPS: f32 = 0.5;
const GEOM_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

fn status_color(s: StageStatus) -> egui::Color32 {
    match s {
        StageStatus::Idle => egui::Color32::from_rgb(234, 179, 8),
        StageStatus::Active => egui::Color32::from_rgb(239, 68, 68),
        StageStatus::Done => egui::Color32::from_rgb(34, 197, 94),
    }
}

fn same_f32(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= GEOM_EPS && (a[1] - b[1]).abs() <= GEOM_EPS
}

/// Рабочая область монитора (без панели задач), в egui-точках, для монитора,
/// ближайшего к точке `point`.
fn monitor_work_area(ctx: &egui::Context, point: egui::Pos2) -> Option<egui::Rect> {
    let scale = ctx
        .input(|i| i.viewport().native_pixels_per_point)
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    #[cfg(windows)]
    if let Some([l, t, r, b]) = win_work_area_px(point.x * scale, point.y * scale) {
        return Some(egui::Rect::from_min_max(
            egui::pos2(l / scale, t / scale),
            egui::pos2(r / scale, b / scale),
        ));
    }
    #[cfg(not(windows))]
    let _ = point;
    // Фоллбэк: размер монитора от начала координат.
    let _ = scale;
    let size = ctx.input(|i| i.viewport().monitor_size)?;
    Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size))
}

#[cfg(windows)]
fn win_work_area_px(x: f32, y: f32) -> Option<[f32; 4]> {
    #[repr(C)]
    struct WinPoint {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: WinRect,
        rc_work: WinRect,
        dw_flags: u32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromPoint(pt: WinPoint, dw_flags: u32) -> *mut core::ffi::c_void;
        fn GetMonitorInfoW(hmonitor: *mut core::ffi::c_void, lpmi: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    unsafe {
        let mon = MonitorFromPoint(
            WinPoint {
                x: x.round() as i32,
                y: y.round() as i32,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if mon.is_null() {
            return None;
        }
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: WinRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rc_work: WinRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dw_flags: 0,
        };
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        Some([
            mi.rc_work.left as f32,
            mi.rc_work.top as f32,
            mi.rc_work.right as f32,
            mi.rc_work.bottom as f32,
        ])
    }
}

/// Вписывает окно в рабочую область: уменьшает размер, если не влезает,
/// и сдвигает позицию, чтобы окно не выходило за края экрана.
fn clamp_rect_to(work: egui::Rect, pos: egui::Pos2, size: egui::Vec2) -> (egui::Pos2, egui::Vec2) {
    let size = egui::vec2(size.x.min(work.width()), size.y.min(work.height()));
    let x = pos
        .x
        .clamp(work.min.x, (work.max.x - size.x).max(work.min.x));
    let y = pos
        .y
        .clamp(work.min.y, (work.max.y - size.y).max(work.min.y));
    (egui::pos2(x, y), size)
}

fn clamp_window_rect(
    ctx: &egui::Context,
    pos: egui::Pos2,
    size: egui::Vec2,
) -> (egui::Pos2, egui::Vec2) {
    let Some(work) = monitor_work_area(ctx, pos + size * 0.5) else {
        return (pos, size);
    };
    clamp_rect_to(work, pos, size)
}

/// Сохраняет фактическую позицию/размер окна субтитров в config.toml.
/// Вызывается с дебаунсом, чтобы не писать на диск на каждый кадр перетаскивания.
fn save_geometry_if_changed(state: &SharedState, pos: [f32; 2], size: [f32; 2]) {
    // Свёрнутое/минимизированное окно может отдавать нулевой размер — не затираем сохранённый.
    if size[0] < 50.0 || size[1] < 30.0 {
        return;
    }
    if let Ok(until) = GEOM_SUSPEND_UNTIL.lock() {
        if until.map(|t| Instant::now() < t).unwrap_or(false) {
            return;
        }
    }
    // Ширину раскрытой колонки Templates не сохраняем: при следующем запуске
    // окно откроется в том же виде, а колонка добавит свою треть сама.
    let (saved_size, changed) = match state.config.read() {
        Ok(cfg) => {
            let saved_size = if cfg.subtitles.templates_open {
                // Открытое окно = закрытое * 1.5 (колонка = треть окна).
                [(size[0] * 2.0 / 3.0).max(200.0), size[1]]
            } else {
                size
            };
            let changed = !same_f32(cfg.subtitles.pos, pos)
                || !same_f32(cfg.subtitles.size, saved_size);
            (saved_size, changed)
        }
        Err(_) => return,
    };
    if !changed {
        return;
    }
    let Ok(mut last) = LAST_GEOM_SAVE.lock() else {
        return;
    };
    let now = Instant::now();
    if let Some(t) = *last {
        if now.duration_since(t) < GEOM_SAVE_DEBOUNCE {
            return;
        }
    }
    *last = Some(now);
    drop(last);

    let snapshot = {
        let Ok(mut cfg) = state.config.write() else {
            return;
        };
        if same_f32(cfg.subtitles.pos, pos) && same_f32(cfg.subtitles.size, saved_size) {
            return;
        }
        cfg.subtitles.pos = pos;
        cfg.subtitles.size = saved_size;
        cfg.clone()
    };
    let _ = snapshot.save();
}

/// Текстовая область субтитров (слева; при открытой панели Templates — левая колонка).
fn render_subtitle_text(
    ui: &mut egui::Ui,
    lines: &[String],
    text_bg: egui::Color32,
    font_size: f32,
) {
    egui::Frame::none()
        .fill(text_bg)
        .inner_margin(egui::Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("subtitle_lines_scroll")
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let total = lines.len();
                    for (idx, line) in lines.iter().enumerate() {
                        let is_latest = idx + 1 == total;
                        let color = if is_latest {
                            egui::Color32::WHITE
                        } else {
                            egui::Color32::from_rgb(205, 210, 220)
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(line).size(font_size).color(color),
                            )
                            .wrap(),
                        );
                        if !is_latest {
                            ui.add_space(4.0);
                        }
                    }
                });
        });
}

pub fn render_subtitles_viewport(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    let (pos, size, opacity, font_size, max_lines, tpl_open) = app
        .state
        .config
        .read()
        .map(|c| {
            (
                c.subtitles.pos,
                c.subtitles.size,
                c.subtitles.bg_opacity,
                c.subtitles.font_size,
                c.subtitles.max_lines.clamp(1, 10),
                c.subtitles.templates_open,
            )
        })
        .unwrap_or(([420.0, 780.0], [680.0, 220.0], 0.45, 24.0, 5, false));

    // Позицию/размер из конфига применяем только при создании окна,
    // дальше окно остаётся там, куда его перетащил/растянул пользователь.
    let first_frame = !app.subtitles_viewport_ready;
    // Начальная геометрия: если окно с открытой колонкой Templates не влезает
    // в экран — уменьшаем ширину и сдвигаем, чтобы оно не ушло за края.
    let mut init_pos = egui::pos2(pos[0], pos[1]);
    let mut init_size = egui::vec2(
        if tpl_open { size[0] * 1.5 } else { size[0] },
        size[1],
    );
    if first_frame {
        let (p, s) = clamp_window_rect(ctx, init_pos, init_size);
        init_pos = p;
        init_size = s;
    }
    // Ширина рабочей области нужна для min_inner_size и на первом, и на следующих
    // кадрах — иначе ViewportBuilder на втором кадре поменяет MinInnerSize обратно
    // на 680 и окно на узком экране не влезет.
    let work_center = if first_frame {
        init_pos + init_size * 0.5
    } else {
        ctx.input(|i| i.viewport().outer_rect)
            .map(|r| r.center())
            .unwrap_or(init_pos + init_size * 0.5)
    };
    let work_w = monitor_work_area(ctx, work_center)
        .map(|w| w.width())
        .unwrap_or(f32::INFINITY);
    let mut builder = egui::ViewportBuilder::default()
        .with_title("VoiceBridge Subtitles")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(true)
        .with_min_inner_size(if tpl_open {
            [680.0_f32.min(work_w), 120.0]
        } else {
            [360.0, 90.0]
        });
    if first_frame {
        builder = builder
            .with_position([init_pos.x, init_pos.y])
            .with_inner_size([init_size.x, init_size.y]);
    }

    let state = app.state.clone();
    let rt = app.rt.clone();
    let play_tx = app.play_tx.clone();
    let templates_ui = &mut app.templates_ui;

    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("voicebridge_subtitles"),
        builder,
        move |ctx, _class| {
            // ВАЖНО: не отправлять MousePassthrough/Resizable через send_viewport_cmd каждый кадр —
            // это вызывает set_cursor_hittest/set_resizable у окна, Windows шлёт событие изменения,
            // immediate-viewport запрашивает перерисовку родителя => бесконечный цикл на 100% CPU.
            // Эти свойства уже заданы в ViewportBuilder ниже (with_resizable / with_mouse_passthrough),
            // а egui применяет их только при реальном изменении (diff в ViewportBuilder::patch).

            // Шапка с кнопками всегда сплошная; прозрачность (bg_opacity) применяется
            // только к фону текстовой области субтитров, сам текст непрозрачный.
            let header_bg = egui::Color32::from_rgb(56, 60, 68);
            let alpha = (opacity.clamp(0.1, 1.0) * 255.0).round() as u8;
            let text_bg = egui::Color32::from_rgba_unmultiplied(56, 60, 68, alpha);
            let border = egui::Color32::from_rgb(100, 106, 118);

            let frame = egui::Frame::none()
                .fill(egui::Color32::TRANSPARENT)
                .stroke(egui::Stroke::new(1.0_f32, border));

            egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
                // Высота шапки: кнопки 30 px + отступы 6+6 = 42 px (см. inner_margin ниже).
                let header_rect = egui::Rect::from_min_size(
                    ui.cursor().min,
                    egui::vec2(ui.available_width(), 42.0),
                );
                // Границы кнопок в шапке: drag-зоны регистрируются после отрисовки
                // и не должны перекрывать кнопки (иначе egui отдаёт перетаскивание
                // верхнему drag-виджету и клики по кнопкам теряются).
                let mut left_buttons_span: Option<(f32, f32)> = None;
                let mut right_buttons_left_x = header_rect.max.x;
                let mut mark_left_button = |resp: &egui::Response, span: &mut Option<(f32, f32)>| {
                    let r = resp.rect;
                    *span = Some(match *span {
                        Some((a, b)) => (a.min(r.min.x), b.max(r.max.x)),
                        None => (r.min.x, r.max.x),
                    });
                };

                egui::Frame::none()
                    .fill(header_bg)
                    .inner_margin(egui::Margin {
                        left: 8.0,
                        right: 8.0,
                        top: 6.0,
                        bottom: 6.0,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                    let routing = state.routing.read().map(|r| r.clone()).unwrap_or_default();
                    let q_count = state.queue_count.load(Ordering::SeqCst);

                    // В узком окне (панель Templates свёрнута) подписи статусов заменяются
                    // на цветные точки с подсказками, кнопки компактнее, а индикатор
                    // микрофона скрывается — шапка должна помещаться целиком.
                    let header_w = ui.available_width();
                    let wide_header = header_w >= 880.0;
                    let narrow = header_w < 760.0;
                    if narrow {
                        ui.spacing_mut().item_spacing.x = 4.0;
                    }
                    let dot = |ui: &mut egui::Ui, color: egui::Color32, text: &str, tip: &str| {
                        ui.label(
                            egui::RichText::new(text)
                                .color(color)
                                .size(if wide_header { 14.0 } else { 12.0 }),
                        )
                        .on_hover_text(tip);
                    };
                    dot(
                        ui,
                        status_color(routing.translate),
                        if wide_header { "● Перевод" } else { "●" },
                        "Перевод",
                    );
                    ui.label(egui::RichText::new("→").size(if wide_header { 14.0 } else { 12.0 }));
                    dot(
                        ui,
                        status_color(routing.tts),
                        if wide_header { "● Озвучка" } else { "●" },
                        "Озвучка",
                    );
                    ui.label(egui::RichText::new("→").size(if wide_header { 14.0 } else { 12.0 }));
                    dot(
                        ui,
                        status_color(routing.send),
                        if wide_header { "● Отправка" } else { "●" },
                        "Отправка",
                    );

                    if q_count > 0 {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("Очередь: {}", q_count))
                                .color(egui::Color32::from_rgb(74, 222, 128))
                                .strong(),
                        );
                        let reset_resp = ui.button(
                            egui::RichText::new("■ Сброс")
                                .color(egui::Color32::from_rgb(248, 113, 113)),
                        );
                        mark_left_button(&reset_resp, &mut left_buttons_span);
                        if reset_resp.clicked() {
                            state.trigger_reset();
                        }
                    }

                    ui.add_space(if narrow { 2.0 } else { 6.0 });
                    let is_muted = state.muted.load(Ordering::Relaxed);
                    let btn_h = 30.0;
                    let btn_font = if narrow { 14.0 } else { 15.0 };
                    let mute_btn = egui::Button::new(
                        egui::RichText::new("Мьют")
                            .size(btn_font)
                            .color(egui::Color32::WHITE)
                            .strong(),
                    )
                    .fill(if is_muted {
                        egui::Color32::from_rgb(220, 38, 38)
                    } else {
                        egui::Color32::from_rgb(66, 72, 84)
                    });
                    let mute_resp = ui
                        .add_sized([if narrow { 50.0 } else { 60.0 }, btn_h], mute_btn)
                        .on_hover_text("Выключить микрофон (мьют)");
                    mark_left_button(&mute_resp, &mut left_buttons_span);
                    if mute_resp.clicked() {
                        state.toggle_mute();
                    }

                    let pass_on = state.passthrough_active.load(Ordering::Relaxed);
                    let tts_gen = state.tts_generating.load(Ordering::Relaxed);
                    let (mode_text, mode_color) = if tts_gen {
                        ("Генерация...", egui::Color32::from_rgb(220, 38, 38))
                    } else if pass_on {
                        ("Перехват", egui::Color32::from_rgb(22, 163, 74))
                    } else {
                        ("Генерация", egui::Color32::from_rgb(220, 38, 38))
                    };
                    let mode_btn = egui::Button::new(
                        egui::RichText::new(mode_text)
                            .size(btn_font)
                            .color(egui::Color32::WHITE)
                            .strong(),
                    )
                    .fill(mode_color);
                    let mode_resp = ui
                        .add_sized([if narrow { 84.0 } else { 104.0 }, btn_h], mode_btn)
                        .on_hover_text("Зелёный: живой микрофон напрямую | Красный: перевод и генерация голоса");
                    mark_left_button(&mode_resp, &mut left_buttons_span);
                    if mode_resp.clicked() {
                        state.toggle_passthrough();
                    }

                    // Кнопка озвучки субтитров: зелёная — читает (с последнего титра),
                    // красная — выключено/пауза. После паузы включение снова начинает
                    // с самого свежего титра (недочитанная очередь сбрасывается).
                    let sub_tts_on = state.subtitle_tts_active.load(Ordering::Relaxed);
                    let sub_tts_btn = egui::Button::new(
                        egui::RichText::new("Озвучка")
                            .size(btn_font)
                            .color(egui::Color32::WHITE)
                            .strong(),
                    )
                    .fill(if sub_tts_on {
                        egui::Color32::from_rgb(22, 163, 74)
                    } else {
                        egui::Color32::from_rgb(220, 38, 38)
                    });
                    let sub_tts_resp = ui
                        .add_sized([if narrow { 72.0 } else { 88.0 }, btn_h], sub_tts_btn)
                        .on_hover_text(
                            "Озвучивать субтитры (Kokoro, голос dima) с последнего титра; повторный клик — пауза (после неё снова с самого свежего титра)",
                        );
                    mark_left_button(&sub_tts_resp, &mut left_buttons_span);
                    if sub_tts_resp.clicked() {
                        state
                            .subtitle_tts_active
                            .fetch_xor(true, Ordering::SeqCst);
                    }

                    // Панель настроек озвучки: тон (высота) голоса и скорость.
                    let sub_tts_cfg_open = state.subtitle_tts_settings_open.load(Ordering::Relaxed);
                    let gear_btn = egui::Button::new(
                        egui::RichText::new("⚙")
                            .size(if narrow { 14.0 } else { 15.0 })
                            .color(if sub_tts_cfg_open {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_rgb(232, 236, 242)
                            }),
                    )
                    .fill(if sub_tts_cfg_open {
                        egui::Color32::from_rgb(22, 163, 74)
                    } else {
                        egui::Color32::from_rgb(66, 72, 84)
                    });
                    let gear_resp = ui
                        .add_sized([if narrow { 28.0 } else { 32.0 }, btn_h], gear_btn)
                        .on_hover_text("Тон (высота) голоса и скорость озвучки субтитров");
                    mark_left_button(&gear_resp, &mut left_buttons_span);
                    if gear_resp.clicked() {
                        state
                            .subtitle_tts_settings_open
                            .fetch_xor(true, Ordering::SeqCst);
                    }

                    if !narrow {
                        let lvl = state.mic_level.read().map(|v| *v).unwrap_or(0.0);
                        let (meter_rect, _) =
                            ui.allocate_exact_size(egui::vec2(44.0, 14.0), egui::Sense::hover());
                        let mp = ui.painter();
                        mp.rect_filled(meter_rect, 3.0, egui::Color32::from_rgb(30, 34, 42));
                        let fill_w = (meter_rect.width() - 2.0_f32) * lvl.clamp(0.0, 1.0);
                        if fill_w > 1.0_f32 {
                            let fill_rect = egui::Rect::from_min_size(
                                egui::pos2(meter_rect.min.x + 1.0_f32, meter_rect.min.y + 1.0_f32),
                                egui::vec2(fill_w, meter_rect.height() - 2.0_f32),
                            );
                            let meter_color = if is_muted {
                                egui::Color32::GRAY
                            } else if pass_on {
                                egui::Color32::from_rgb(34, 197, 94)
                            } else {
                                egui::Color32::from_rgb(239, 68, 68)
                            };
                            mp.rect_filled(fill_rect, 2.0, meter_color);
                        }
                        mp.rect_stroke(
                            meter_rect,
                            3.0,
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 128, 140)),
                        );
                    }

                    let rtl_resp = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = if narrow { 3.0 } else { 5.0 };
                        // Обычные кнопки темы (с видимой заливкой и подсветкой при наведении),
                        // просто чуть крупнее прежних. В узком окне — компактнее, чтобы всё влезло.
                        let k = if narrow { 0.8 } else { 1.0 };
                        let font = if narrow { 13.0 } else { 16.0 };
                        let btn = |ui: &mut egui::Ui, text: &str, w: f32| {
                            ui.add_sized(
                                [w * k, 30.0],
                                egui::Button::new(
                                    egui::RichText::new(text)
                                        .size(font)
                                        .color(egui::Color32::from_rgb(232, 236, 242)),
                                ),
                            )
                        };
                        if btn(ui, "✖", 34.0)
                            .on_hover_text("Скрыть окно субтитров (включить снова — в главном окне)")
                            .clicked()
                        {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.enabled = false;
                                let _ = cfg.save();
                            }
                        }
                        if btn(ui, "−", 34.0)
                            .on_hover_text("Свернуть окно (в панель задач)")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                        if btn(ui, "A+", 44.0)
                            .on_hover_text("Увеличить шрифт субтитров")
                            .clicked()
                        {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.font_size =
                                    (cfg.subtitles.font_size + 2.0).min(48.0);
                                let _ = cfg.save();
                            }
                        }
                        if btn(ui, "A−", 44.0)
                            .on_hover_text("Уменьшить шрифт субтитров")
                            .clicked()
                        {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.font_size =
                                    (cfg.subtitles.font_size - 2.0).max(14.0);
                                let _ = cfg.save();
                            }
                        }
                        if btn(ui, "Очистить", 100.0)
                            .on_hover_text("Очистить окно субтитров и сбросить статус ошибки")
                            .clicked()
                        {
                            state.clear_subtitles();
                            if let Ok(mut st_msg) = state.status_message.write() {
                                if st_msg.starts_with("STT:")
                                    || st_msg.starts_with("LLM:")
                                    || st_msg.starts_with("TTS:")
                                    || st_msg.starts_with("Templates:")
                                {
                                    *st_msg = "Готов".to_string();
                                }
                            }
                        }
                        // Кнопка Templates разворачивает/сворачивает правую колонку заготовок.
                        let tpl_font = if narrow { 13.0 } else { 15.0 };
                        let tpl_btn = if tpl_open {
                            egui::Button::new(
                                egui::RichText::new("Templates")
                                    .size(tpl_font)
                                    .color(egui::Color32::WHITE)
                                    .strong(),
                            )
                            .fill(egui::Color32::from_rgb(34, 139, 87))
                        } else {
                            egui::Button::new(
                                egui::RichText::new("Templates")
                                    .size(tpl_font)
                                    .color(egui::Color32::from_rgb(232, 236, 242)),
                            )
                        };
                        if ui
                            .add_sized([96.0 * k, 30.0], tpl_btn)
                            .on_hover_text("Заготовки: готовые озвученные фразы (показать/скрыть)")
                            .clicked()
                        {
                            let now_open = match state.config.write() {
                                Ok(mut cfg) => {
                                    cfg.subtitles.templates_open = !cfg.subtitles.templates_open;
                                    let v = cfg.subtitles.templates_open;
                                    let _ = cfg.save();
                                    v
                                }
                                Err(_) => false,
                            };
                            // Расширяем/сужаем окно один раз по клику (не каждый кадр!).
                            let (cur_pos, cur_size) = ctx.input(|i| {
                                let vp = i.viewport();
                                let r = vp
                                    .inner_rect
                                    .or(vp.outer_rect)
                                    .unwrap_or(egui::Rect::from_min_size(
                                        egui::pos2(0.0, 0.0),
                                        egui::vec2(680.0, 220.0),
                                    ));
                                (r.min, r.size())
                            });
                            // Рабочая область монитора: окно с открытой колонкой не должно
                            // вылезать за экран — ужимаем ширину и сдвигаем позицию.
                            let work = monitor_work_area(ctx, cur_pos + cur_size * 0.5);
                            let work_w = work.map(|w| w.width()).unwrap_or(f32::INFINITY);
                            let work_h = work.map(|w| w.height()).unwrap_or(f32::INFINITY);
                            let (new_w, min_w, min_h) = if now_open {
                                // Колонка Templates = треть окна => окно вырастает в 1.5 раза.
                                (
                                    (cur_size.x * 1.5).max(680.0).min(work_w),
                                    680.0_f32.min(work_w),
                                    120.0_f32.min(work_h),
                                )
                            } else {
                                (
                                    (cur_size.x * 2.0 / 3.0).max(360.0).min(work_w.max(360.0)),
                                    360.0_f32.min(work_w),
                                    90.0_f32.min(work_h),
                                )
                            };
                            let new_h = cur_size.y.min(work_h);
                            let (new_pos, _) =
                                clamp_window_rect(ctx, cur_pos, egui::vec2(new_w, new_h));
                            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                                min_w, min_h,
                            )));
                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                                new_w, new_h,
                            )));
                            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(
                                egui::pos2(new_pos.x, new_pos.y),
                            ));
                            if let Ok(mut until) = GEOM_SUSPEND_UNTIL.lock() {
                                *until = Some(Instant::now() + Duration::from_millis(800));
                            }
                        }
                    });
                    right_buttons_left_x = rtl_resp.response.rect.min.x;
                        })
                    });

                // Панель настроек озвучки субтитров: высота голоса (полутоны) и скорость.
                if state.subtitle_tts_settings_open.load(Ordering::Relaxed) {
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(44, 48, 56))
                        .inner_margin(egui::Margin {
                            left: 10.0,
                            right: 10.0,
                            top: 4.0,
                            bottom: 4.0,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("Озвучка титров:")
                                        .size(14.0)
                                        .color(egui::Color32::from_rgb(205, 210, 220)),
                                );
                                let mut save_now = false;
                                if let Ok(mut cfg) = state.config.write() {
                                    ui.label(egui::RichText::new("Тон:").size(14.0));
                                    let r_pitch = ui
                                        .add(
                                            egui::DragValue::new(&mut cfg.subtitles.tts_pitch_st)
                                                .speed(0.1)
                                                .range(-6.0..=6.0)
                                                .fixed_decimals(1)
                                                .suffix(" ст"),
                                        )
                                        .on_hover_text(
                                            "Высота голоса: минус — ниже, плюс — выше (полутоны)",
                                        );
                                    ui.add_space(6.0);
                                    ui.label(egui::RichText::new("Скорость:").size(14.0));
                                    let r_speed = ui
                                        .add(
                                            egui::DragValue::new(&mut cfg.subtitles.tts_speed)
                                                .speed(0.02)
                                                .range(0.6..=1.5)
                                                .fixed_decimals(2)
                                                .suffix("×"),
                                        )
                                        .on_hover_text(
                                            "Скорость речи: применяется со следующего титра",
                                        );
                                    let dragging =
                                        r_pitch.dragged() || r_speed.dragged();
                                    if r_pitch.drag_stopped() || r_speed.drag_stopped() {
                                        save_now = true;
                                    }
                                    if (r_pitch.changed() || r_speed.changed()) && !dragging {
                                        save_now = true;
                                    }
                                    if save_now {
                                        let _ = cfg.save();
                                    }
                                }
                                if ui
                                    .small_button("Сброс")
                                    .on_hover_text("Вернуть тон 0 ст и скорость 1.00×")
                                    .clicked()
                                {
                                    if let Ok(mut cfg) = state.config.write() {
                                        cfg.subtitles.tts_pitch_st = 0.0;
                                        cfg.subtitles.tts_speed = 1.0;
                                        let _ = cfg.save();
                                    }
                                }
                            });
                        });
                }

                // Две drag-зоны в свободных местах шапки: слева от первой кнопки
                // (область статусов) и в промежутке между левыми и правыми кнопками.
                let mut header_dragged = false;
                let left_limit = left_buttons_span
                    .map(|(first, _)| first)
                    .unwrap_or(right_buttons_left_x);
                let zone_left_max_x = (left_limit - 3.0).min(header_rect.max.x);
                if zone_left_max_x - header_rect.min.x > 4.0 {
                    let rect = egui::Rect::from_min_max(
                        header_rect.min,
                        egui::pos2(zone_left_max_x, header_rect.max.y),
                    );
                    header_dragged |= ui
                        .interact(rect, egui::Id::new("subtitle_header_drag_left"), egui::Sense::drag())
                        .dragged();
                }
                let zone_mid_min_x = left_buttons_span
                    .map(|(_, last)| last + 3.0)
                    .unwrap_or(header_rect.min.x);
                let zone_mid_max_x = right_buttons_left_x - 3.0;
                if zone_mid_max_x - zone_mid_min_x > 4.0 {
                    let rect = egui::Rect::from_min_max(
                        egui::pos2(zone_mid_min_x, header_rect.min.y),
                        egui::pos2(zone_mid_max_x, header_rect.max.y),
                    );
                    header_dragged |= ui
                        .interact(rect, egui::Id::new("subtitle_header_drag_mid"), egui::Sense::drag())
                        .dragged();
                }
                if header_dragged {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                // --- ТЕКСТ СУБТИТРОВ (ДО 5 ПРЕДЛОЖЕНИЙ, ФОН С ПРОЗРАЧНОСТЬЮ bg_opacity) ---
                let lines: Vec<String> = state
                    .subtitle_lines
                    .read()
                    .map(|q| {
                        let skip = q.len().saturating_sub(max_lines);
                        q.iter().skip(skip).cloned().collect()
                    })
                    .unwrap_or_default();

                if tpl_open {
                    // Две колонки: слева живые субтитры, справа панель Templates (треть окна).
                    let total_w = ui.available_width();
                    let col_h = ui.available_height();
                    let panel_w = panel_width(total_w);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let left_w = (total_w - panel_w - 6.0).max(120.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(left_w, col_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                render_subtitle_text(ui, &lines, text_bg, font_size);
                            },
                        );
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(32, 36, 44))
                            .inner_margin(egui::Margin::same(8.0))
                            .show(ui, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(
                                        panel_w - 16.0,
                                        (col_h - 16.0).max(40.0),
                                    ),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        templates_panel::render_panel(
                                            ui,
                                            &state,
                                            &rt,
                                            &play_tx,
                                            templates_ui,
                                        );
                                    },
                                );
                            });
                    });
                } else {
                    render_subtitle_text(ui, &lines, text_bg, font_size);
                }

                // Окно добавления/правки заготовки поверх окна субтитров.
                templates_panel::render_dialog(ctx, &state, &rt, templates_ui);

                // Изменение размера за любой край/угол окна (как у окна проводника):
                // невидимые зоны захвата вдоль всех границ + видимая ручка в правом
                // нижнем углу. Углы регистрируются после краёв и перекрывают их.
                let rect = ctx.screen_rect();
                let edge = 5.0_f32;
                let corner = 12.0_f32;
                let zones = [
                    (
                        "subtitle_resize_n",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.min.x + corner, rect.min.y),
                            egui::pos2(rect.max.x - corner, rect.min.y + edge),
                        ),
                        egui::ResizeDirection::North,
                        egui::CursorIcon::ResizeVertical,
                    ),
                    (
                        "subtitle_resize_s",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.min.x + corner, rect.max.y - edge),
                            egui::pos2(rect.max.x - corner, rect.max.y),
                        ),
                        egui::ResizeDirection::South,
                        egui::CursorIcon::ResizeVertical,
                    ),
                    (
                        "subtitle_resize_w",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.min.x, rect.min.y + corner),
                            egui::pos2(rect.min.x + edge, rect.max.y - corner),
                        ),
                        egui::ResizeDirection::West,
                        egui::CursorIcon::ResizeHorizontal,
                    ),
                    (
                        "subtitle_resize_e",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.max.x - edge, rect.min.y + corner),
                            egui::pos2(rect.max.x, rect.max.y - corner),
                        ),
                        egui::ResizeDirection::East,
                        egui::CursorIcon::ResizeHorizontal,
                    ),
                    (
                        "subtitle_resize_nw",
                        egui::Rect::from_min_max(
                            rect.min,
                            egui::pos2(rect.min.x + corner, rect.min.y + corner),
                        ),
                        egui::ResizeDirection::NorthWest,
                        egui::CursorIcon::ResizeNwSe,
                    ),
                    (
                        "subtitle_resize_ne",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.max.x - corner, rect.min.y),
                            egui::pos2(rect.max.x, rect.min.y + corner),
                        ),
                        egui::ResizeDirection::NorthEast,
                        egui::CursorIcon::ResizeNeSw,
                    ),
                    (
                        "subtitle_resize_sw",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.min.x, rect.max.y - corner),
                            egui::pos2(rect.min.x + corner, rect.max.y),
                        ),
                        egui::ResizeDirection::SouthWest,
                        egui::CursorIcon::ResizeNeSw,
                    ),
                    (
                        "subtitle_resize_se",
                        egui::Rect::from_min_max(
                            egui::pos2(rect.max.x - corner, rect.max.y - corner),
                            rect.max,
                        ),
                        egui::ResizeDirection::SouthEast,
                        egui::CursorIcon::ResizeNwSe,
                    ),
                ];
                for (id, zone, dir, cursor) in zones {
                    if zone.width() <= 1.0 || zone.height() <= 1.0 {
                        continue;
                    }
                    let resp = ui.interact(
                        zone,
                        egui::Id::new(id),
                        egui::Sense::click_and_drag(),
                    );
                    if resp.hovered() || resp.dragged() {
                        ctx.set_cursor_icon(cursor);
                    }
                    if resp.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
                    }
                }

                let painter = ui.painter();
                let stroke =
                    egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(160, 168, 180));
                for i in 0..3 {
                    let offset = 4.0_f32 + (i as f32) * 4.0_f32;
                    painter.line_segment(
                        [
                            egui::pos2(rect.max.x - offset, rect.max.y - 2.0_f32),
                            egui::pos2(rect.max.x - 2.0_f32, rect.max.y - offset),
                        ],
                        stroke,
                    );
                }
            });

            // Сохраняем фактическую геометрию окна (перетаскивание/изменение размера).
            // На первом кадре пропускаем: ViewportInfo мог ещё не отразить применённую позицию.
            if !first_frame {
                let (outer, inner, minimized) = ctx.input(|i| {
                    let vp = i.viewport();
                    (vp.outer_rect, vp.inner_rect, vp.minimized)
                });
                // Свёрнутое окно отдаёт (-32000, -32000) / нулевой размер —
                // не затираем сохранённую геометрию.
                if minimized != Some(true) {
                    if let Some(inner) = inner {
                        let pos = outer
                            .map(|r| [r.min.x, r.min.y])
                            .unwrap_or([inner.min.x, inner.min.y]);
                        let size = [inner.width(), inner.height()];
                        save_geometry_if_changed(&state, pos, size);
                    }
                }
            }
        },
    );

    app.subtitles_viewport_ready = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> egui::Rect {
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1040.0))
    }

    #[test]
    fn clamp_keeps_window_that_fits() {
        let (p, s) = clamp_rect_to(work(), egui::pos2(100.0, 100.0), egui::vec2(600.0, 200.0));
        assert_eq!(p, egui::pos2(100.0, 100.0));
        assert_eq!(s, egui::vec2(600.0, 200.0));
    }

    #[test]
    fn clamp_shifts_window_back_from_right_and_bottom_edges() {
        // Окно у правого края: после раскрытия Templates вылезает вправо и вниз.
        let (p, s) = clamp_rect_to(work(), egui::pos2(1400.0, 950.0), egui::vec2(1000.0, 200.0));
        assert_eq!(s, egui::vec2(1000.0, 200.0));
        assert_eq!(p, egui::pos2(920.0, 840.0));
        assert!(p.x + s.x <= work().max.x);
        assert!(p.y + s.y <= work().max.y);
    }

    #[test]
    fn clamp_shrinks_window_wider_than_screen() {
        let (p, s) = clamp_rect_to(work(), egui::pos2(-50.0, -20.0), egui::vec2(3000.0, 500.0));
        assert_eq!(s, egui::vec2(1920.0, 500.0));
        assert_eq!(p, egui::pos2(0.0, 0.0));
    }
}
