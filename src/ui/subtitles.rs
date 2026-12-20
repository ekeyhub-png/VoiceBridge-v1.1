use crate::state::{SharedState, StageStatus};
use crate::ui::VoiceBridgeApp;
use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LAST_GEOM_SAVE: Mutex<Option<Instant>> = Mutex::new(None);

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
    let changed = state
        .config
        .read()
        .map(|c| !same_f32(c.subtitles.pos, pos) || !same_f32(c.subtitles.size, size))
        .unwrap_or(false);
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
        if same_f32(cfg.subtitles.pos, pos) && same_f32(cfg.subtitles.size, size) {
            return;
        }
        cfg.subtitles.pos = pos;
        cfg.subtitles.size = size;
        cfg.clone()
    };
    let _ = snapshot.save();
}

pub fn render_subtitles_viewport(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    let (pos, size, locked, opacity, font_size, max_lines) = app
        .state
        .config
        .read()
        .map(|c| {
            (
                c.subtitles.pos,
                c.subtitles.size,
                c.subtitles.locked,
                c.subtitles.bg_opacity,
                c.subtitles.font_size,
                c.subtitles.max_lines.clamp(1, 10),
            )
        })
        .unwrap_or(([420.0, 780.0], [680.0, 220.0], false, 0.45, 24.0, 5));

    // Позицию/размер из конфига применяем только при создании окна,
    // дальше окно остаётся там, куда его перетащил/растянул пользователь.
    let first_frame = !app.subtitles_viewport_ready;
    let mut builder = egui::ViewportBuilder::default()
        .with_title("VoiceBridge Subtitles")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(!locked)
        .with_mouse_passthrough(locked)
        .with_min_inner_size([360.0, 90.0]);
    if first_frame {
        builder = builder.with_position(pos).with_inner_size(size);
    }

    let state = app.state.clone();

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
                let header_resp = egui::Frame::none()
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

                    ui.colored_label(status_color(routing.translate), "● Перевод");
                    ui.label("→");
                    ui.colored_label(status_color(routing.tts), "● Озвучка");
                    ui.label("→");
                    ui.colored_label(status_color(routing.send), "● Отправка");

                    if q_count > 0 {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("Очередь: {}", q_count))
                                .color(egui::Color32::from_rgb(74, 222, 128))
                                .strong(),
                        );
                        if ui
                            .button(
                                egui::RichText::new("■ Сброс")
                                    .color(egui::Color32::from_rgb(248, 113, 113)),
                            )
                            .clicked()
                        {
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
                        .fill(egui::Color32::from_rgb(55, 65, 81))
                    };
                    if ui
                        .add(mute_btn)
                        .on_hover_text("Выключить микрофон (мьют)")
                        .clicked()
                    {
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
                    if ui
                        .add(mode_btn)
                        .on_hover_text("Зелёный: живой микрофон напрямую | Красный: перевод и генерация голоса")
                        .clicked()
                    {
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

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Скрыть субтитры").clicked() {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.enabled = false;
                                let _ = cfg.save();
                            }
                        }
                        let lock_icon = if locked { "🔒" } else { "🔓" };
                        if ui
                            .small_button(lock_icon)
                            .on_hover_text("Закрепить (клики сквозь окно)")
                            .clicked()
                        {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.locked = !cfg.subtitles.locked;
                                let _ = cfg.save();
                            }
                        }
                        if ui.small_button("—").on_hover_text("Свернуть").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                        if ui.small_button("A+").clicked() {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.font_size =
                                    (cfg.subtitles.font_size + 2.0).min(48.0);
                                let _ = cfg.save();
                            }
                        }
                        if ui.small_button("A−").clicked() {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.font_size =
                                    (cfg.subtitles.font_size - 2.0).max(14.0);
                                let _ = cfg.save();
                            }
                        }

                        let (trash_rect, trash_resp) =
                            ui.allocate_exact_size(egui::vec2(22.0, 18.0), egui::Sense::click());
                        let trash_resp =
                            trash_resp.on_hover_text("Очистить окно субтитров и статус");
                        if trash_resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if trash_resp.clicked() {
                            state.clear_subtitles();
                            if let Ok(mut st_msg) = state.status_message.write() {
                                if st_msg.starts_with("STT:")
                                    || st_msg.starts_with("LLM:")
                                    || st_msg.starts_with("TTS:")
                                {
                                    *st_msg = "Готов".to_string();
                                }
                            }
                        }
                        let painter = ui.painter();
                        if trash_resp.hovered() {
                            painter.rect_filled(
                                trash_rect.expand(1.0_f32),
                                3.0,
                                egui::Color32::from_rgb(55, 60, 70),
                            );
                        }
                        let stroke = egui::Stroke::new(
                            1.35_f32,
                            if trash_resp.hovered() {
                                egui::Color32::from_rgb(248, 113, 113)
                            } else {
                                egui::Color32::from_rgb(220, 224, 230)
                            },
                        );
                        let cx = trash_rect.center().x;
                        let cy = trash_rect.center().y + 0.5_f32;
                        painter.line_segment(
                            [
                                egui::pos2(cx - 5.0_f32, cy - 4.0_f32),
                                egui::pos2(cx + 5.0_f32, cy - 4.0_f32),
                            ],
                            stroke,
                        );
                        painter.line_segment(
                            [
                                egui::pos2(cx - 2.0_f32, cy - 6.0_f32),
                                egui::pos2(cx + 2.0_f32, cy - 6.0_f32),
                            ],
                            stroke,
                        );
                        let bucket = egui::Rect::from_min_max(
                            egui::pos2(cx - 3.8_f32, cy - 3.0_f32),
                            egui::pos2(cx + 3.8_f32, cy + 5.5_f32),
                        );
                        painter.rect_stroke(bucket, 1.0, stroke);
                        painter.line_segment(
                            [
                                egui::pos2(cx - 1.3_f32, cy - 1.5_f32),
                                egui::pos2(cx - 1.3_f32, cy + 4.0_f32),
                            ],
                            stroke,
                        );
                        painter.line_segment(
                            [
                                egui::pos2(cx + 1.3_f32, cy - 1.5_f32),
                                egui::pos2(cx + 1.3_f32, cy + 4.0_f32),
                            ],
                            stroke,
                        );
                    });
                        })
                    })
                    .inner;

                if !locked && header_resp.response.interact(egui::Sense::drag()).dragged() {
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

                egui::Frame::none()
                    .fill(text_bg)
                    .inner_margin(egui::Margin::same(10.0))
                    .show(ui, |ui| {
                        ui.set_min_height(ui.available_height());
                        egui::ScrollArea::vertical()
                            .id_salt("subtitle_lines_scroll")
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                            )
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
                                            egui::RichText::new(line)
                                                .size(font_size)
                                                .color(color),
                                        )
                                        .wrap(),
                                    );
                                    if !is_latest {
                                        ui.add_space(4.0);
                                    }
                                }
                            });
                    });

                if !locked {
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
