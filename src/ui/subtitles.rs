use crate::state::{SharedState, StageStatus};
use crate::ui::templates_panel::{self, PANEL_WIDTH};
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
    // окно откроется в том же виде, а колонка добавит свою ширину сама.
    let (saved_size, changed) = match state.config.read() {
        Ok(cfg) => {
            let saved_size = if cfg.subtitles.templates_open {
                [(size[0] - PANEL_WIDTH).max(200.0), size[1]]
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
    let mut builder = egui::ViewportBuilder::default()
        .with_title("VoiceBridge Subtitles")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(true)
        .with_min_inner_size(if tpl_open { [680.0, 120.0] } else { [360.0, 90.0] });
    if first_frame {
        let w = size[0] + if tpl_open { PANEL_WIDTH } else { 0.0 };
        builder = builder
            .with_position(pos)
            .with_inner_size([w, size[1]]);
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
                    // на цветные точки с подсказками, чтобы шапка не переполнялась.
                    let wide_header = ui.available_width() >= 880.0;
                    ui.colored_label(
                        status_color(routing.translate),
                        if wide_header { "● Перевод" } else { "●" },
                    )
                    .on_hover_text("Перевод");
                    ui.label("→");
                    ui.colored_label(
                        status_color(routing.tts),
                        if wide_header { "● Озвучка" } else { "●" },
                    )
                    .on_hover_text("Озвучка");
                    ui.label("→");
                    ui.colored_label(
                        status_color(routing.send),
                        if wide_header { "● Отправка" } else { "●" },
                    )
                    .on_hover_text("Отправка");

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

                    ui.add_space(6.0);
                    let is_muted = state.muted.load(Ordering::Relaxed);
                    let mute_btn = if is_muted {
                        egui::Button::new(
                            egui::RichText::new("Мьют")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 38))
                    } else {
                        egui::Button::new(
                            egui::RichText::new("Мьют")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(66, 72, 84))
                    };
                    let mute_resp = ui
                        .add(mute_btn)
                        .on_hover_text("Выключить микрофон (мьют)");
                    mark_left_button(&mute_resp, &mut left_buttons_span);
                    if mute_resp.clicked() {
                        state.toggle_mute();
                    }

                    let pass_on = state.passthrough_active.load(Ordering::Relaxed);
                    let tts_gen = state.tts_generating.load(Ordering::Relaxed);
                    let mode_btn = if tts_gen {
                        egui::Button::new(
                            egui::RichText::new("Генерация...")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 38))
                    } else if pass_on {
                        egui::Button::new(
                            egui::RichText::new("Перехват")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(22, 163, 74))
                    } else {
                        egui::Button::new(
                            egui::RichText::new("Генерация")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 38))
                    };
                    let mode_resp = ui
                        .add(mode_btn)
                        .on_hover_text("Зелёный: живой микрофон напрямую | Красный: перевод и генерация голоса");
                    mark_left_button(&mode_resp, &mut left_buttons_span);
                    if mode_resp.clicked() {
                        state.toggle_passthrough();
                    }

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

                    let rtl_resp = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        // Обычные кнопки темы (с видимой заливкой и подсветкой при наведении),
                        // просто чуть крупнее прежних.
                        let btn = |ui: &mut egui::Ui, text: &str, w: f32| {
                            ui.add_sized(
                                [w, 30.0],
                                egui::Button::new(
                                    egui::RichText::new(text)
                                        .size(16.0)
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
                        let tpl_btn = if tpl_open {
                            egui::Button::new(
                                egui::RichText::new("Templates")
                                    .size(15.0)
                                    .color(egui::Color32::WHITE)
                                    .strong(),
                            )
                            .fill(egui::Color32::from_rgb(34, 139, 87))
                        } else {
                            egui::Button::new(
                                egui::RichText::new("Templates")
                                    .size(15.0)
                                    .color(egui::Color32::from_rgb(232, 236, 242)),
                            )
                        };
                        if ui
                            .add_sized([96.0, 30.0], tpl_btn)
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
                            let cur = ctx
                                .input(|i| i.viewport().inner_rect)
                                .map(|r| r.size())
                                .unwrap_or(egui::vec2(680.0, 220.0));
                            let (new_w, min_w, min_h) = if now_open {
                                ((cur.x + PANEL_WIDTH).max(680.0), 680.0, 120.0)
                            } else {
                                ((cur.x - PANEL_WIDTH).max(360.0), 360.0, 90.0)
                            };
                            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                                min_w, min_h,
                            )));
                            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                                new_w, cur.y,
                            )));
                            if let Ok(mut until) = GEOM_SUSPEND_UNTIL.lock() {
                                *until = Some(Instant::now() + Duration::from_millis(800));
                            }
                        }
                    });
                    right_buttons_left_x = rtl_resp.response.rect.min.x;
                        })
                    });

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
                    // Две колонки: слева живые субтитры, справа панель Templates.
                    let total_w = ui.available_width();
                    let col_h = ui.available_height();
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let left_w = (total_w - PANEL_WIDTH - 6.0).max(120.0);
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
                                        PANEL_WIDTH - 16.0,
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

                let rect = ctx.screen_rect();
                let grip_size = 18.0_f32;
                let grip_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.max.x - grip_size, rect.max.y - grip_size),
                    rect.max,
                );
                let grip_resp = ui.interact(
                    grip_rect,
                    egui::Id::new("subtitle_resize_grip"),
                    egui::Sense::click_and_drag(),
                );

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

                if grip_resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                }
                if grip_resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                        egui::ResizeDirection::SouthEast,
                    ));
                }
            });

            // Сохраняем фактическую геометрию окна (перетаскивание/изменение размера).
            // На первом кадре пропускаем: ViewportInfo мог ещё не отразить применённую позицию.
            if !first_frame {
                let (outer, inner) = ctx.input(|i| {
                    let vp = i.viewport();
                    (vp.outer_rect, vp.inner_rect)
                });
                if let Some(inner) = inner {
                    let pos = outer
                        .map(|r| [r.min.x, r.min.y])
                        .unwrap_or([inner.min.x, inner.min.y]);
                    let size = [inner.width(), inner.height()];
                    save_geometry_if_changed(&state, pos, size);
                }
            }
        },
    );

    app.subtitles_viewport_ready = true;
}
