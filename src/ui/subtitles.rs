use crate::state::StageStatus;
use crate::ui::VoiceBridgeApp;
use eframe::egui;
use std::sync::atomic::Ordering;

fn status_color(s: StageStatus) -> egui::Color32 {
    match s {
        StageStatus::Idle => egui::Color32::from_rgb(234, 179, 8),   // Жёлтый
        StageStatus::Active => egui::Color32::from_rgb(239, 68, 68), // Красный
        StageStatus::Done => egui::Color32::from_rgb(34, 197, 94),   // Зелёный
    }
}

pub fn render_subtitles_viewport(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    let (pos, size, locked, opacity, font_size) = app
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
            )
        })
        .unwrap_or(([420.0, 780.0], [680.0, 140.0], false, 0.45, 24.0));

    let builder = egui::ViewportBuilder::default()
        .with_title("VoiceBridge Subtitles")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(!locked)
        .with_mouse_passthrough(locked)
        .with_position(pos)
        .with_inner_size(size);

    let state = app.state.clone();

    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("voicebridge_subtitles"),
        builder,
        move |ctx, _class| {
            let alpha = (opacity.clamp(0.2, 0.9) * 255.0) as u8;
            let bg = egui::Color32::from_rgba_unmultiplied(110, 110, 110, alpha);

            let frame = egui::Frame::none()
                .fill(bg)
                .rounding(10.0)
                .inner_margin(10.0)
                .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 45)));

            egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
                // --- ВЕРХНЯЯ ПАНЕЛЬ МАРШРУТИЗАЦИИ И КНОПОК ---
                let header_resp = ui.horizontal(|ui| {
                    let routing = state.routing.read().map(|r| r.clone()).unwrap_or_default();
                    let q_count = state.queue_count.load(Ordering::SeqCst);

                    ui.colored_label(status_color(routing.translate), "● Перевод");
                    ui.label("→");
                    ui.colored_label(status_color(routing.tts), "● Озвучка");
                    ui.label("→");
                    ui.colored_label(status_color(routing.send), "● Отправка");

                    if q_count > 0 {
                        ui.add_space(6.0);
                        ui.colored_label(
                            egui::Color32::from_rgb(250, 204, 21),
                            format!("Очередь: {}", q_count),
                        );
                        if ui
                            .button(egui::RichText::new("■ Сброс").color(egui::Color32::from_rgb(248, 113, 113)))
                            .clicked()
                        {
                            state.trigger_reset();
                        }
                    }

                    ui.add_space(6.0);
                    let pass_on = state.passthrough_active.load(Ordering::Relaxed);
                    let pass_btn = if pass_on {
                        egui::Button::new(
                            egui::RichText::new("🎙 Перехват: ВКЛ")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 38))
                    } else {
                        egui::Button::new(
                            egui::RichText::new("🎙 Перехват").color(egui::Color32::LIGHT_GRAY),
                        )
                    };
                    if ui
                        .add(pass_btn)
                        .on_hover_text("Прямая передача вашего голоса в VB-Cable без перевода")
                        .clicked()
                    {
                        state.toggle_passthrough();
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Скрыть субтитры").clicked() {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.enabled = false;
                                let _ = cfg.save();
                            }
                        }
                        let lock_icon = if locked { "🔒" } else { "🔓" };
                        if ui.small_button(lock_icon).on_hover_text("Закрепить (клики сквозь окно)").clicked() {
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
                                cfg.subtitles.font_size = (cfg.subtitles.font_size + 2.0).min(48.0);
                                let _ = cfg.save();
                            }
                        }
                        if ui.small_button("A−").clicked() {
                            if let Ok(mut cfg) = state.config.write() {
                                cfg.subtitles.font_size = (cfg.subtitles.font_size - 2.0).max(14.0);
                                let _ = cfg.save();
                            }
                        }
                    });
                });

                // Перетаскивание окна за верхнюю область, если не закреплено
                if !locked && header_resp.response.interact(egui::Sense::drag()).dragged() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                ui.add_space(6.0);

                // --- ТЕКСТ СУБТИТРОВ (БЕЛЫЙ, CALIBRI) ---
                let text = state
                    .subtitle_text
                    .read()
                    .map(|s| s.clone())
                    .unwrap_or_default();

                ui.centered_and_justified(|ui| {
                    ui.label(
                        egui::RichText::new(text)
                            .size(font_size)
                            .color(egui::Color32::WHITE),
                    );
                });
            });
        },
    );
}
