use crate::config::{PromptPreset, SpeakerGender};
use crate::ui::{SettingsTab, VoiceBridgeApp};
use eframe::egui;

pub fn render_settings_window(app: &mut VoiceBridgeApp, ctx: &egui::Context) {
    // Открываем окно настроек/помощи справа от главного окна, с высотой, чтобы нижняя кнопка была видна + 10 px отступ
    let spawn_pos = ctx.input(|i| {
        if let Some(rect) = i.viewport().outer_rect {
            [rect.max.x + 12.0, rect.min.y]
        } else {
            [420.0, 80.0]
        }
    });

    let app_icon = std::sync::Arc::new(egui::IconData {
        rgba: include_bytes!("../../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    });

    let builder = egui::ViewportBuilder::default()
        .with_title("Настройки — VoiceBridge")
        .with_icon(app_icon)
        .with_position(spawn_pos)
        .with_inner_size([580.0, 650.0])
        .with_min_inner_size([420.0, 460.0])
        .with_resizable(true);

    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("voicebridge_settings"),
        builder,
        |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                app.show_settings = false;
            }
            let panel_frame = egui::Frame::central_panel(&ctx.style())
                .inner_margin(egui::Margin { left: 10.0, right: 10.0, top: 8.0, bottom: 10.0 });
            egui::CentralPanel::default().frame(panel_frame).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut app.settings_tab, SettingsTab::ModelsAndNet, "Модели и сеть");
                    ui.selectable_value(&mut app.settings_tab, SettingsTab::Presets, "Пресеты промптов");
                    ui.selectable_value(&mut app.settings_tab, SettingsTab::AudioAndKeys, "Звук и клавиши");
                    ui.selectable_value(&mut app.settings_tab, SettingsTab::Help, "Помощь");
                });
                ui.separator();

                egui::ScrollArea::vertical().show(ui, |ui| match app.settings_tab {
                    SettingsTab::ModelsAndNet => render_models_tab(app, ui),
                    SettingsTab::Presets => render_presets_tab(app, ui),
                    SettingsTab::AudioAndKeys => render_audio_keys_tab(app, ui),
                    SettingsTab::Help => render_help_tab(app, ui),
                });
            });
        },
    );
}

fn render_models_tab(app: &mut VoiceBridgeApp, ui: &mut egui::Ui) {
    if let Ok(mut cfg) = app.state.config.write() {
        ui.label(egui::RichText::new("Groq API Key (опционально — если пусто, речь распознаёт Google AI Studio):").strong());
        ui.add(egui::TextEdit::singleline(&mut cfg.groq_api_key).password(true).desired_width(f32::INFINITY));
        ui.add_space(6.0);

        ui.label(egui::RichText::new("Прокси (SOCKS5 / HTTP):").strong());
        ui.add(egui::TextEdit::singleline(&mut cfg.proxy).desired_width(f32::INFINITY));
        ui.add_space(10.0);

        ui.label(egui::RichText::new("API-ключи моделей перевода:").strong());
        for m in &mut cfg.models {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(format!("{} ({})", m.name, m.model_id));
                ui.add(egui::TextEdit::singleline(&mut m.api_key).password(true).hint_text("Вставьте API-ключ").desired_width(f32::INFINITY));
            });
        }

        ui.add_space(8.0);
        ui.label(egui::RichText::new("Второй Google AI Studio API Key (опционально — для субтитров собеседника EN → RU):").strong());
        ui.add(egui::TextEdit::singleline(&mut cfg.incoming_api_key).password(true).hint_text("Если пусто — используется основной ключ").desired_width(f32::INFINITY));

        ui.add_space(10.0);
        ui.separator();
        ui.label(egui::RichText::new("Локальный TTS (Kokoro-82M / OpenAI-совместимый):").strong());
        ui.checkbox(&mut cfg.tts.use_local_tts, "Использовать локальный TTS вместо облачного");
        ui.checkbox(
            &mut cfg.tts.autostart_local_tts,
            "Запускать Kokoro при старте VoiceBridge и останавливать при выходе",
        );
        ui.horizontal(|ui| {
            ui.label("URL:");
            ui.add(egui::TextEdit::singleline(&mut cfg.tts.local_tts_url).desired_width(f32::INFINITY));
        });
        ui.horizontal(|ui| {
            ui.label("Голос:");
            ui.add(
                egui::TextEdit::singleline(&mut cfg.tts.local_tts_voice)
                    .hint_text("bf_emma, bf_isabella, af_bella...")
                    .desired_width(f32::INFINITY),
            );
        });

        ui.add_space(8.0);
        if ui.button("💾 Сохранить настройки").clicked() {
            let _ = cfg.save();
        }
    }
}

fn render_presets_tab(app: &mut VoiceBridgeApp, ui: &mut egui::Ui) {
    if let Ok(mut cfg) = app.state.config.write() {
        // Общий переключатель рода перевода
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Род перевода (общий):").strong());
            ui.selectable_value(&mut cfg.speaker_gender, SpeakerGender::Auto, "Авто");
            ui.selectable_value(&mut cfg.speaker_gender, SpeakerGender::Male, "Мужской");
            ui.selectable_value(&mut cfg.speaker_gender, SpeakerGender::Female, "Женский");
        });
        ui.separator();

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("Пресеты промптов ({} / 3)", cfg.presets.len())).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_add = cfg.presets.len() < 3;
                if ui.add_enabled(can_add, egui::Button::new("+ Добавить пресет")).clicked() {
                    let next_num = cfg.presets.len() + 1;
                    cfg.presets.push(PromptPreset {
                        name: format!("Пресет {}", next_num),
                        prompt: String::new(),
                    });
                    let idx = cfg.presets.len() - 1;
                    app.editing_preset_idx = Some(idx);
                    app.draft_preset_name = cfg.presets[idx].name.clone();
                    app.draft_preset_prompt = cfg.presets[idx].prompt.clone();
                    let _ = cfg.save();
                }
            });
        });

        let mut delete_idx = None;
        for (i, p) in cfg.presets.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(&p.name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("🗑").clicked() {
                        delete_idx = Some(i);
                    }
                    if ui.button("Редактировать").clicked() {
                        app.editing_preset_idx = Some(i);
                        app.draft_preset_name = p.name.clone();
                        app.draft_preset_prompt = p.prompt.clone();
                    }
                });
            });
        }

        if let Some(i) = delete_idx {
            cfg.presets.remove(i);
            if cfg.active_preset_index == i as i32 {
                cfg.active_preset_index = -1;
            }
            app.editing_preset_idx = None;
            let _ = cfg.save();
        }

        if let Some(idx) = app.editing_preset_idx {
            if idx < cfg.presets.len() {
                ui.separator();
                ui.label(egui::RichText::new("Редактирование пресета").strong());
                ui.label("Название (макс. 15 симв.):");
                ui.add(egui::TextEdit::singleline(&mut app.draft_preset_name).char_limit(15).desired_width(f32::INFINITY));

                let word_count = app.draft_preset_prompt.split_whitespace().count();
                ui.label(format!("Промпт ({} / 500 слов):", word_count));
                ui.add(
                    egui::TextEdit::multiline(&mut app.draft_preset_prompt)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );

                if ui.add_enabled(word_count <= 500, egui::Button::new("Сохранить пресет")).clicked() {
                    cfg.presets[idx].name = app.draft_preset_name.trim().to_string();
                    cfg.presets[idx].prompt = app.draft_preset_prompt.trim().to_string();
                    let _ = cfg.save();
                }
            }
        }
    
        ui.add_space(10.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Промпт субтитров собеседника (EN → RU):").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Сбросить").clicked() {
                    cfg.incoming_prompt = crate::config::AppConfig::default_incoming_prompt();
                    let _ = cfg.save();
                }
            });
        });
        ui.add(
            egui::TextEdit::multiline(&mut cfg.incoming_prompt)
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        if ui.button("💾 Сохранить промпт субтитров").clicked() {
            let _ = cfg.save();
        }
}
}

fn render_audio_keys_tab(app: &mut VoiceBridgeApp, ui: &mut egui::Ui) {
    if let Ok(mut cfg) = app.state.config.write() {
        ui.add(egui::Slider::new(&mut cfg.audio.queue_limit, 1..=8).text("Лимит очереди (1–8)"));
        ui.add(egui::Slider::new(&mut cfg.audio.vad_pause_ms, 150..=3000).text("Пауза тишины (VAD, мс)"));
        ui.add(egui::Slider::new(&mut cfg.audio.vad_threshold, 0.005..=0.15).text("Порог микрофона (VAD)"));
        ui.add(
            egui::Slider::new(&mut cfg.subtitles.bg_opacity, 0.15..=1.0)
                .text("Непрозрачность фона субтитров (0.15 — почти прозрачный, 1.0 — сплошной)"),
        );
        ui.label(
            egui::RichText::new("Шапка окна субтитров с кнопками всегда непрозрачная")
                .small()
                .color(egui::Color32::from_rgb(170, 178, 190)),
        );

        ui.separator();
        ui.label(egui::RichText::new("Субтитры собеседника (Loopback)").strong());
        ui.add(
            egui::Slider::new(&mut cfg.audio.loopback_pause_ms, 150..=3000)
                .text("Задержка / пауза тишины (мс)"),
        );
        ui.add(
            egui::Slider::new(&mut cfg.audio.loopback_threshold, 0.002..=0.10)
                .text("Порог звука собеседника"),
        );
        ui.add(
            egui::Slider::new(&mut cfg.audio.loopback_max_sec, 3..=20)
                .text("Макс. длина фразы (с)"),
        );
        ui.add(
            egui::Slider::new(&mut cfg.subtitles.max_lines, 1..=10)
                .text("Макс. строк (предложений) на экране"),
        );

        ui.separator();
        ui.label(egui::RichText::new("Горячие клавиши").strong());
        egui::Grid::new("hotkeys_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Вкл/Выкл перевод:");
            ui.text_edit_singleline(&mut cfg.hotkeys.toggle_translate);
            ui.end_row();
            ui.label("Push-to-Talk:");
            ui.text_edit_singleline(&mut cfg.hotkeys.push_to_talk);
            ui.end_row();
            ui.label("Сброс очереди:");
            ui.text_edit_singleline(&mut cfg.hotkeys.reset_queue);
            ui.end_row();
            ui.label("Скрыть субтитры:");
            ui.text_edit_singleline(&mut cfg.hotkeys.toggle_subtitles);
            ui.end_row();
            ui.label("Перехват (живой микр):");
            ui.text_edit_singleline(&mut cfg.hotkeys.passthrough);
            ui.end_row();
        });

        ui.add_space(8.0);
        if ui.button("💾 Сохранить").clicked() {
            let _ = cfg.save();
        }
    }
}

fn render_help_tab(app: &mut VoiceBridgeApp, ui: &mut egui::Ui) {
    if ui
        .button("📖 Открыть полное руководство (HELP.md)")
        .on_hover_text("Подробная инструкция лежит рядом с VoiceBridge.exe")
        .clicked()
    {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));
        if let Some(dir) = dir {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", "HELP.md"])
                .current_dir(dir)
                .spawn();
        }
    }
    ui.add_space(6.0);

    egui::CollapsingHeader::new("1. Настройка звука (VB-Cable)")
        .default_open(true)
        .show(ui, |ui| {
            ui.label("• Установите VB-Audio Virtual Cable.");
            ui.label("• В VoiceBridge выберите свой микрофон и выход «CABLE Input».");
            ui.label("• В Discord / Telegram / игре выберите микрофоном «CABLE Output».");
            ui.label("• Кнопка «Тест» играет звук только в ваши наушники — собеседник его не слышит.");
        });

    egui::CollapsingHeader::new("2. API-ключи (Groq и Gemma 4)").show(ui, |ui| {
        ui.label("• Распознавание речи (Whisper): получите бесплатный ключ на console.groq.com");
        ui.label("• Перевод (Gemma 4 31B): получите бесплатный ключ в Google AI Studio (aistudio.google.com)");
        ui.label("• Вставьте ключи на вкладке «Модели и сеть» и нажмите «Сохранить».");
    });

    egui::CollapsingHeader::new("3. Прокси").show(ui, |ui| {
        ui.label("Формат адреса:");
        ui.monospace("socks5://127.0.0.1:1080");
        ui.monospace("http://user:pass@host:port");
    });

    egui::CollapsingHeader::new("4. Шпаргалка по статусам и клавишам").show(ui, |ui| {
        ui.label("• Жёлтый — ожидание | Красный — этап выполняется | Зелёный — готово.");
        ui.label("• Очередь позволяет говорить следующую фразу, не дожидаясь окончания предыдущей.");
        if let Ok(cfg) = app.state.config.read() {
            ui.separator();
            ui.label(format!("Вкл/Выкл перевод: {}", cfg.hotkeys.toggle_translate));
            ui.label(format!("Push-to-Talk: {}", cfg.hotkeys.push_to_talk));
            ui.label(format!("Сброс очереди: {}", cfg.hotkeys.reset_queue));
            ui.label(format!("Скрыть субтитры: {}", cfg.hotkeys.toggle_subtitles));
            ui.label(format!("Перехват (живой микр): {}", cfg.hotkeys.passthrough));
        }
    });
}
