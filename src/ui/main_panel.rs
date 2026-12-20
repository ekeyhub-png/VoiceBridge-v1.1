use crate::audio::{list_audio_devices, play_test_mp3};
use crate::net::synthesize_edge_tts_with_diag;
use crate::ui::{SettingsTab, VoiceBridgeApp};
use eframe::egui;
use std::sync::atomic::Ordering;

const EDGE_VOICES: &[&str] = &[
    "en-GB-SoniaNeural",
    "en-GB-LibbyNeural",
    "en-US-AvaMultilingualNeural",
    "en-US-EmmaMultilingualNeural",
    "en-AU-NatashaNeural",
    "en-US-AvaNeural",
    "en-US-AriaNeural",
    "en-US-JennyNeural",
    "en-US-AndrewMultilingualNeural",
    "en-US-BrianMultilingualNeural",
];

const KOKORO_VOICES: &[(&str, &str)] = &[
    ("bf_emma", "bf_emma (UK женский, мягкий)"),
    ("bf_isabella", "bf_isabella (UK женский, спокойный)"),
    ("bf_alice", "bf_alice (UK женский, чёткий)"),
    ("bf_lily", "bf_lily (UK женский, лёгкий)"),
    ("af_bella", "af_bella (US женский, тёплый)"),
    ("af_heart", "af_heart (US женский, живой)"),
    ("af_nicole", "af_nicole (US женский, мягкий/низкий)"),
    ("af_sarah", "af_sarah (US женский, ровный)"),
    ("af_sky", "af_sky (US женский, светлый)"),
    ("bm_george", "bm_george (UK мужской)"),
    ("bm_lewis", "bm_lewis (UK мужской)"),
    ("am_adam", "am_adam (US мужской)"),
    ("am_michael", "am_michael (US мужской)"),
];

pub fn render_main_panel(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    // Закрепляем нижнюю панель с кнопками «Настройки» и «Помощь» (отступ 10 px снизу), чтобы они всегда были видны
    let bottom_frame = egui::Frame::side_top_panel(&ctx.style())
        .inner_margin(egui::Margin { left: 10.0, right: 10.0, top: 6.0, bottom: 10.0 });
    egui::TopBottomPanel::bottom("main_bottom_bar")
        .frame(bottom_frame)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("⚙ Настройки").clicked() {
                    app.show_settings = true;
                }
                if ui.button("? Помощь").clicked() {
                    app.show_settings = true;
                    app.settings_tab = SettingsTab::Help;
                }
            });
        });

    egui::CentralPanel::default().show(ctx, |ui| {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // --- ШАПКА СТАТУСА ---
            let status = app.state.status_message.read().map(|s| s.clone()).unwrap_or_default();
            let is_err = status.starts_with("STT:") || status.starts_with("LLM:") || status.starts_with("TTS:");
            ui.horizontal(|ui| {
                let lat = app.state.last_latency_sec.read().map(|v| *v).unwrap_or(0.0);
                if is_err {
                    ui.colored_label(egui::Color32::from_rgb(248, 113, 113), "● Ошибка");
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(74, 222, 128),
                        format!("● {} • {:.1} с", status, lat),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut enabled = app.state.translate_enabled.load(Ordering::Relaxed);
                    if ui.checkbox(&mut enabled, "Перевод: ВКЛ").changed() {
                        app.state.translate_enabled.store(enabled, Ordering::Relaxed);
                    }
                });
            });
            if is_err {
                ui.colored_label(egui::Color32::from_rgb(248, 113, 113), &status);
            }

            // Индикаторы уровней: сверху мой микрофон (зелёный), снизу собеседник (красный)
            // Белая риска показывает текущий порог срабатывания VAD
            let (vad_thr, loop_thr) = app
                .state
                .config
                .read()
                .map(|c| {
                    (
                        c.audio.vad_threshold.clamp(0.002, 0.2),
                        c.audio.loopback_threshold.clamp(0.002, 0.2),
                    )
                })
                .unwrap_or((0.035, 0.015));
            let pass_on = app.state.passthrough_active.load(Ordering::Relaxed);
            let tts_gen = app.state.tts_generating.load(Ordering::Relaxed);
            let translate_on = app.state.translate_enabled.load(Ordering::Relaxed);
            let lvl = app.state.mic_level.read().map(|v| *v).unwrap_or(0.0);
            let loop_lvl = app.state.loopback_level.read().map(|v| *v).unwrap_or(0.0);

            let mic_resp = ui.add(
                egui::ProgressBar::new(lvl)
                    .desired_height(6.0)
                    .fill(egui::Color32::from_rgb(34, 197, 94)),
            );
            let mic_thr_x = mic_resp.rect.min.x + mic_resp.rect.width() * (vad_thr * 5.0).clamp(0.0, 1.0);
            ui.painter().line_segment(
                [
                    egui::pos2(mic_thr_x, mic_resp.rect.min.y),
                    egui::pos2(mic_thr_x, mic_resp.rect.max.y),
                ],
                egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
            );
            ui.add_space(2.0);
            let loop_resp = ui.add(
                egui::ProgressBar::new(loop_lvl)
                    .desired_height(6.0)
                    .fill(egui::Color32::from_rgb(239, 68, 68)),
            );
            let loop_thr_x = loop_resp.rect.min.x + loop_resp.rect.width() * (loop_thr * 5.0).clamp(0.0, 1.0);
            ui.painter().line_segment(
                [
                    egui::pos2(loop_thr_x, loop_resp.rect.min.y),
                    egui::pos2(loop_thr_x, loop_resp.rect.max.y),
                ],
                egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
            );
            ui.add_space(4.0);
            let pass_btn = if tts_gen {
                egui::Button::new(
                    egui::RichText::new("● Генерация голоса...")
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(220, 38, 38))
            } else if pass_on {
                egui::Button::new(
                    egui::RichText::new("● Прямой микрофон (без перевода)")
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(22, 163, 74))
            } else if translate_on {
                egui::Button::new(
                    egui::RichText::new("● Генерация голоса (клик — прямой микр)")
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(220, 38, 38))
            } else {
                egui::Button::new(
                    egui::RichText::new("Генерация голоса (включи «Перевод: ВКЛ»)")
                        .color(egui::Color32::WHITE),
                )
                .fill(egui::Color32::from_rgb(75, 85, 99))
            };
            if ui.add_sized([ui.available_width(), 26.0], pass_btn).clicked() {
                app.state.toggle_passthrough();
            }
            let mic_st = app.state.mic_status.read().map(|s| s.clone()).unwrap_or_default();
            let mic_sent = app.state.mic_sent_count.load(Ordering::Relaxed);
            ui.label(
                egui::RichText::new(format!("Микр (отпр: {}): {}", mic_sent, mic_st))
                    .small()
                    .color(egui::Color32::from_rgb(170, 178, 190)),
            );
            ui.add_space(6.0);

            let mut cfg_changed = false;
            if let Ok(mut cfg) = app.state.config.write() {
                // --- МОДЕЛЬ И СЕТЬ ---
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(egui::RichText::new("МОДЕЛЬ И СЕТЬ").small().strong().color(egui::Color32::GRAY));
                    let current_name = cfg
                        .models
                        .get(cfg.active_model_index)
                        .map(|m| m.name.clone())
                        .unwrap_or_else(|| "Нет моделей".to_string());

                    egui::ComboBox::from_id_salt("model_select")
                        .width(ui.available_width())
                        .selected_text(current_name)
                        .show_ui(ui, |ui| {
                            let mut selected = cfg.active_model_index;
                            for (i, m) in cfg.models.iter().enumerate() {
                                if ui.selectable_value(&mut selected, i, &m.name).changed() {
                                    cfg_changed = true;
                                }
                            }
                            cfg.active_model_index = selected;
                        });

                    if ui.checkbox(&mut cfg.auto_fallback, "Авто-фоллбэк при ошибке").changed() {
                        cfg_changed = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut cfg.use_proxy, "Прокси").changed() {
                            cfg_changed = true;
                        }
                        if cfg.use_proxy {
                            ui.colored_label(egui::Color32::from_rgb(74, 222, 128), "● Вкл");
                        } else {
                            ui.colored_label(egui::Color32::GRAY, "● Выкл");
                        }
                    });
                });

                ui.add_space(6.0);

                // --- ЗВУК И ГОЛОС ---
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(egui::RichText::new("ЗВУК И ГОЛОС").small().strong().color(egui::Color32::GRAY));

                    let inputs = app.state.input_devices.read().map(|d| d.clone()).unwrap_or_default();
                    let outputs = app.state.output_devices.read().map(|d| d.clone()).unwrap_or_default();

                    ui.horizontal(|ui| {
                        let mic_label = if cfg.audio.input_device.is_empty() {
                            "Микрофон по умолчанию".to_string()
                        } else {
                            cfg.audio.input_device.clone()
                        };
                        egui::ComboBox::from_id_salt("mic_select")
                            .width(ui.available_width() - 34.0)
                            .selected_text(mic_label)
                            .show_ui(ui, |ui| {
                                for dev in &inputs {
                                    if ui.selectable_value(&mut cfg.audio.input_device, dev.clone(), dev).changed() {
                                        cfg_changed = true;
                                    }
                                }
                            });
                        if ui.button("↻").on_hover_text("Обновить список устройств").clicked() {
                            let (ins, outs) = list_audio_devices();
                            if let Ok(mut d) = app.state.input_devices.write() { *d = ins; }
                            if let Ok(mut d) = app.state.output_devices.write() { *d = outs; }
                        }
                    });

                    egui::ComboBox::from_id_salt("out_select")
                        .width(ui.available_width())
                        .selected_text(format!("Выход: {}", cfg.audio.output_device))
                        .show_ui(ui, |ui| {
                            for dev in &outputs {
                                if ui.selectable_value(&mut cfg.audio.output_device, dev.clone(), dev).changed() {
                                    cfg_changed = true;
                                }
                            }
                        });

                    if cfg.tts.use_local_tts {
                        egui::ComboBox::from_id_salt("voice_select_kokoro")
                            .width(ui.available_width())
                            .selected_text(format!("Голос (Kokoro): {}", cfg.tts.local_tts_voice))
                            .show_ui(ui, |ui| {
                                for &(id, label) in KOKORO_VOICES {
                                    if ui.selectable_value(&mut cfg.tts.local_tts_voice, id.to_string(), label).changed() {
                                        cfg_changed = true;
                                    }
                                }
                            });
                    } else {
                        egui::ComboBox::from_id_salt("voice_select")
                            .width(ui.available_width())
                            .selected_text(format!("Голос: {}", cfg.tts.voice))
                            .show_ui(ui, |ui| {
                                for &v in EDGE_VOICES {
                                    if ui.selectable_value(&mut cfg.tts.voice, v.to_string(), v).changed() {
                                        cfg_changed = true;
                                    }
                                }
                            });
                    }

                    ui.horizontal(|ui| {
                        ui.label("Pitch:");
                        if ui.add(egui::Slider::new(&mut cfg.tts.pitch_hz, -50..=50).suffix(" Hz")).changed() {
                            cfg_changed = true;
                        }
                        if ui.button("Тест").on_hover_text("Прослушать в наушниках (без VB-Cable)").clicked() {
                            let cfg_clone = cfg.clone();
                            let voice = cfg.tts.voice.clone();
                            let pitch = cfg.tts.pitch_hz;
                            let rate = cfg.tts.rate_percent;
                            let st = app.state.clone();
                            if let Ok(mut m) = st.status_message.write() {
                                *m = "Тест Edge TTS...".to_string();
                            }
                            app.rt.spawn(async move {
                                st.tts_generating.store(true, Ordering::SeqCst);
                                let test_res = synthesize_edge_tts_with_diag(
                                    &cfg_clone,
                                    "Design is where imagination takes shape into reality.",
                                    &voice,
                                    pitch,
                                    rate,
                                )
                                .await;
                                st.tts_generating.store(false, Ordering::SeqCst);
                                match test_res {
                                    Ok((mp3, None)) => {
                                        if let Ok(mut m) = st.status_message.write() {
                                            *m = if cfg_clone.tts.use_local_tts { format!("Kokoro OK ({})", cfg_clone.tts.local_tts_voice) } else { format!("Edge TTS OK ({})", voice) };
                                        }
                                        let st_err = st.clone();
                                        let _ = std::thread::spawn(move || {
                                            if let Err(e) = play_test_mp3(mp3, 1.0) {
                                                if let Ok(mut m) = st_err.status_message.write() {
                                                    *m = format!("Ошибка воспроизведения: {}", e);
                                                }
                                            }
                                        });
                                    }
                                    Ok((mp3, Some(edge_err))) => {
                                        let rate_factor = 1.0 + (rate as f32 / 100.0);
                                        let pitch_factor = 1.0 + (pitch as f32 * 0.004);
                                        let speed = (rate_factor * pitch_factor).clamp(0.6, 1.4);
                                        if let Ok(mut m) = st.status_message.write() {
                                            *m = format!("Google TTS (x{:.2}) | Edge: {}", speed, edge_err);
                                        }
                                        let st_err = st.clone();
                                        let _ = std::thread::spawn(move || {
                                            if let Err(e) = play_test_mp3(mp3, speed) {
                                                if let Ok(mut m) = st_err.status_message.write() {
                                                    *m = format!("Ошибка воспроизведения: {}", e);
                                                }
                                            }
                                        });
                                    }
                                    Err(e) => {
                                        if let Ok(mut m) = st.status_message.write() {
                                            *m = format!("TTS: {}", e);
                                        }
                                    }
                                }
                            });
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.label("Скорость:");
                        if ui.add(egui::Slider::new(&mut cfg.tts.rate_percent, -60..=40).suffix("%")).changed() {
                            cfg_changed = true;
                        }
                    });

                    ui.horizontal(|ui| {
                        if ui.selectable_label(cfg.audio.vad_mode, "Авто (VAD)").clicked() {
                            cfg.audio.vad_mode = true;
                            cfg_changed = true;
                        }
                        if ui.selectable_label(!cfg.audio.vad_mode, "Push-to-Talk").clicked() {
                            cfg.audio.vad_mode = false;
                            cfg_changed = true;
                        }
                    });
                    if cfg.audio.vad_mode {
                        ui.horizontal(|ui| {
                            ui.label("Пауза VAD:");
                            if ui
                                .add(
                                    egui::Slider::new(&mut cfg.audio.vad_pause_ms, 150..=3000)
                                        .suffix(" мс"),
                                )
                                .on_hover_text("Пауза тишины перед отправкой фразы (для длинных предложений лучше 1000–1500 мс)")
                                .changed()
                            {
                                cfg_changed = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Порог микр:");
                            if ui
                                .add(egui::Slider::new(&mut cfg.audio.vad_threshold, 0.005..=0.10))
                                .on_hover_text("Белая риска на зелёной полоске — голос должен её перепрыгивать")
                                .changed()
                            {
                                cfg_changed = true;
                            }
                        });
                    }
                });

                ui.add_space(6.0);

                // --- ПРЕСЕТЫ ---
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(egui::RichText::new("ПРЕСЕТЫ ПРОМПТОВ").small().strong().color(egui::Color32::GRAY));
                    if cfg.presets.is_empty() {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Базовый перевод").weak());
                            if ui.small_button("Добавить...").clicked() {
                                app.show_settings = true;
                                app.settings_tab = SettingsTab::Presets;
                            }
                        });
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            if ui.selectable_label(cfg.active_preset_index == -1, "Базовый").clicked() {
                                cfg.active_preset_index = -1;
                                cfg_changed = true;
                            }
                            let mut clicked_preset = None;
                            for (i, p) in cfg.presets.iter().enumerate() {
                                if ui.selectable_label(cfg.active_preset_index == i as i32, &p.name).clicked() {
                                    clicked_preset = Some(i as i32);
                                }
                            }
                            if let Some(idx) = clicked_preset {
                                cfg.active_preset_index = idx;
                                cfg_changed = true;
                            }
                        });
                    }
                });

                ui.add_space(6.0);

                // --- СОБЕСЕДНИК (СУБТИТРЫ И ЗАХВАТ СИСТЕМНОГО ЗВУКА) ---
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(egui::RichText::new("СОБЕСЕДНИК").small().strong().color(egui::Color32::GRAY));
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut cfg.subtitles.enabled, "Субтитры (EN → RU)").changed() {
                            cfg_changed = true;
                        }
                        let lock_txt = if cfg.subtitles.locked { "Разблокировать окно" } else { "Закрепить окно" };
                        if ui.button(lock_txt).clicked() {
                            cfg.subtitles.locked = !cfg.subtitles.locked;
                            cfg_changed = true;
                        }
                    });
                    ui.add_space(4.0);
                    let loop_label = if cfg.audio.loopback_device.is_empty() {
                        "Захват (системный звук): По умолчанию".to_string()
                    } else {
                        format!("Захват: {}", cfg.audio.loopback_device)
                    };
                    egui::ComboBox::from_id_salt("loopback_select")
                        .width(ui.available_width())
                        .selected_text(loop_label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(
                                    &mut cfg.audio.loopback_device,
                                    String::new(),
                                    "По умолчанию (системный звук)",
                                )
                                .changed()
                            {
                                cfg_changed = true;
                            }
                            if let Ok(outs) = app.state.output_devices.read() {
                                for dev in outs.iter() {
                                    if ui
                                        .selectable_value(
                                            &mut cfg.audio.loopback_device,
                                            dev.clone(),
                                            dev,
                                        )
                                        .changed()
                                    {
                                        cfg_changed = true;
                                    }
                                }
                            }
                        });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Задержка (пауза):");
                        if ui
                            .add(
                                egui::Slider::new(&mut cfg.audio.loopback_pause_ms, 150..=3000)
                                    .suffix(" мс"),
                            )
                            .on_hover_text("Пауза тишины после фразы собеседника перед отправкой на перевод")
                            .changed()
                        {
                            cfg_changed = true;
                        }
                    });
                    let sub_st = app.state.sub_status.read().map(|s| s.clone()).unwrap_or_default();
                    let sub_sent = app.state.loopback_sent_count.load(Ordering::Relaxed);
                    let sub_color = if sub_st.starts_with("Ошибка") || sub_st.starts_with("Не ") || sub_st.starts_with("Нет ") {
                        egui::Color32::from_rgb(248, 113, 113)
                    } else {
                        egui::Color32::from_rgb(170, 178, 190)
                    };
                    ui.label(
                        egui::RichText::new(format!("Субтитры (отпр: {}): {}", sub_sent, sub_st))
                            .small()
                            .color(sub_color),
                    );
                });

                if cfg_changed {
                    let _ = cfg.save();
                }
            }

            ui.add_space(6.0);

            // --- ПОСЛЕДНИЕ ФРАЗЫ ---
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(egui::RichText::new("ПОСЛЕДНИЕ ФРАЗЫ").small().strong().color(egui::Color32::GRAY));
                egui::ScrollArea::vertical()
                    .id_salt("recent_phrases_scroll")
                    .min_scrolled_height(130.0)
                    .max_height(240.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Ok(logs) = app.state.logs.read() {
                            if logs.is_empty() {
                                ui.label(egui::RichText::new("Пока пусто...").weak().italics());
                            } else {
                                for entry in logs.iter().rev().take(12) {
                                    ui.label(format!("RU: {} → EN: {}", entry.ru, entry.en));
                                    ui.add_space(4.0);
                                }
                            }
                        }
                    });
            });


        });
    });
}
