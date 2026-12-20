#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod net;
mod state;
mod ui;

use crate::audio::{encode_ogg_vorbis_normalized, list_audio_devices, play_mp3_to_device, spawn_loopback_listener, spawn_mic_listener, spawn_passthrough_output};
use crate::config::AppConfig;
use crate::net::{synthesize_edge_tts_with_diag, transcribe_audio, translate_audio_gemini_direct, translate_incoming_audio_gemini, translate_with_router};
use crate::state::{RoutingState, SharedState, StageStatus};
use crate::ui::VoiceBridgeApp;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio::sync::mpsc;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt::init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");

    let (cfg, cfg_warn) = AppConfig::load_with_warning();
    let state = SharedState::new(cfg);
    if let Some(w) = cfg_warn {
        if let Ok(mut m) = state.status_message.write() {
            *m = format!("LLM: {}", w);
        }
    }

    // Первичное сканирование аудиоустройств
    let (ins, outs) = list_audio_devices();
    if let Ok(mut d) = state.input_devices.write() {
        *d = ins;
    }
    if let Ok(mut d) = state.output_devices.write() {
        *d = outs;
    }

    // Канал захвата фраз с микрофона -> конвейер обработки -> строгая FIFO очередь вывода
    let (phrase_tx, mut phrase_rx) = mpsc::channel::<(u32, Vec<f32>)>(8);
    let (play_tx, mut play_rx) = mpsc::channel::<(Vec<u8>, f32)>(8);

    let (pass_tx, pass_rx) = std::sync::mpsc::sync_channel::<(u32, Vec<f32>)>(16);
    spawn_passthrough_output(state.clone(), pass_rx);
    spawn_mic_listener(state.clone(), phrase_tx, pass_tx);

    // Канал входящего звука собеседника (WASAPI Loopback + Silero VAD -> EN->RU субтитры)
    let (incoming_tx, mut incoming_rx) = mpsc::channel::<(u32, Vec<f32>)>(4);
    spawn_loopback_listener(state.clone(), incoming_tx);

    let state_in = state.clone();
    rt.spawn(async move {
        while let Some((sample_rate, raw_samples)) = incoming_rx.recv().await {
            let cfg = match state_in.config.read() {
                Ok(c) => c.clone(),
                Err(_) => continue,
            };
            if !cfg.subtitles.enabled {
                continue;
            }
            let ogg_bytes = match tokio::task::spawn_blocking(move || {
                encode_ogg_vorbis_normalized(&raw_samples, sample_rate)
            })
            .await
            {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(e)) => {
                    state_in.set_sub_status(&format!("Ошибка OGG: {}", e));
                    continue;
                }
                Err(e) => {
                    state_in.set_sub_status(&format!("Ошибка потока OGG: {}", e));
                    continue;
                }
            };
            match translate_incoming_audio_gemini(&cfg, ogg_bytes).await {
                Ok(ru_sub) => {
                    if !ru_sub.is_empty() {
                        state_in.push_subtitle(ru_sub);
                        state_in.set_sub_status("API OK");
                    } else {
                        state_in.set_sub_status("API OK (не речь / шум)");
                    }
                }
                Err(e) => {
                    let msg = format!("Ошибка API: {}", e);
                    state_in.set_sub_status(&msg);
                }
            }
        }
    });

    // Воркер воспроизведения (строгая FIFO-очередь в VB-Cable)
    let state_play = state.clone();
    rt.spawn(async move {
        while let Some((mp3_bytes, speed)) = play_rx.recv().await {
            if state_play.reset_signal.load(Ordering::SeqCst) {
                state_play.finish_failed_item();
                continue;
            }
            if let Ok(mut r) = state_play.routing.write() {
                r.send = StageStatus::Active;
            }
            let out_dev = state_play
                .config
                .read()
                .map(|c| c.audio.output_device.clone())
                .unwrap_or_default();
            let st_clone = state_play.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = play_mp3_to_device(mp3_bytes, Some(&out_dev), st_clone, speed);
            })
            .await;

            if let Ok(mut r) = state_play.routing.write() {
                r.send = StageStatus::Done;
            }
            let prev = state_play.queue_count.load(Ordering::SeqCst);
            if prev > 0 {
                state_play.queue_count.fetch_sub(1, Ordering::SeqCst);
            }

            // Через 1.5 сек возвращаем статусы в жёлтый (если очередь пуста)
            let st_idle = state_play.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                if st_idle.queue_count.load(Ordering::SeqCst) == 0 {
                    if let Ok(mut r) = st_idle.routing.write() {
                        *r = RoutingState::default();
                    }
                }
            });
        }
    });

    // Воркер сетевого конвейера (STT -> LLM -> Edge TTS)
    let state_net = state.clone();
    rt.spawn(async move {
        while let Some((sample_rate, raw_samples)) = phrase_rx.recv().await {
            state_net.reset_signal.store(false, Ordering::SeqCst);
            state_net.queue_count.fetch_add(1, Ordering::SeqCst);
            let started = Instant::now();

            let wav_bytes = match tokio::task::spawn_blocking(move || {
                encode_ogg_vorbis_normalized(&raw_samples, sample_rate)
            })
            .await
            {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(e)) => {
                    state_net.set_mic_status(&format!("Ошибка OGG: {}", e));
                    state_net.finish_failed_item();
                    continue;
                }
                Err(e) => {
                    state_net.set_mic_status(&format!("Ошибка потока OGG: {}", e));
                    state_net.finish_failed_item();
                    continue;
                }
            };

            let cfg = match state_net.config.read() {
                Ok(c) => c.clone(),
                Err(_) => continue,
            };

            if let Ok(mut r) = state_net.routing.write() {
                r.translate = StageStatus::Active;
                r.tts = StageStatus::Idle;
                r.send = StageStatus::Idle;
            }

            // 1 & 2. Распознавание + Перевод
            let (ru_text, en_text) = if cfg.groq_api_key.trim().is_empty() {
                match translate_audio_gemini_direct(&cfg, wav_bytes).await {
                    Ok((ru, en)) if !en.is_empty() => (ru, en),
                    Ok(_) => {
                        state_net.finish_failed_item();
                        continue;
                    }
                    Err(e) => {
                        let err_msg = format!("LLM: {}", e);
                        if let Ok(mut m) = state_net.status_message.write() {
                            *m = err_msg.clone();
                        }

                        state_net.finish_failed_item();
                        continue;
                    }
                }
            } else {
                let ru = match transcribe_audio(&cfg, wav_bytes, "ru").await {
                    Ok(t) if !t.is_empty() => t,
                    Ok(_) => {
                        state_net.finish_failed_item();
                        continue;
                    }
                    Err(e) => {
                        let err_msg = format!("STT: {}", e);
                        if let Ok(mut m) = state_net.status_message.write() {
                            *m = err_msg.clone();
                        }

                        state_net.finish_failed_item();
                        continue;
                    }
                };
                let en = match translate_with_router(&cfg, &ru).await {
                    Ok(t) => t,
                    Err(e) => {
                        let err_msg = format!("LLM: {}", e);
                        if let Ok(mut m) = state_net.status_message.write() {
                            *m = err_msg.clone();
                        }

                        state_net.finish_failed_item();
                        continue;
                    }
                };
                (ru, en)
            };

            state_net.push_log(ru_text, en_text.clone());

            if let Ok(mut r) = state_net.routing.write() {
                r.translate = StageStatus::Done;
                r.tts = StageStatus::Active;
            }

            // 3. TTS (локальный Kokoro или Edge TTS с фоллбэком на Google TTS)
            state_net.tts_generating.store(true, Ordering::SeqCst);
            let tts_res = synthesize_edge_tts_with_diag(
                &cfg,
                &en_text,
                &cfg.tts.voice,
                cfg.tts.pitch_hz,
                cfg.tts.rate_percent,
            )
            .await;
            state_net.tts_generating.store(false, Ordering::SeqCst);
            match tts_res {
                Ok((mp3, fallback_err)) => {
                    // Если сработал Google TTS, применяем скорость и pitch локально через rodio::Sink::set_speed
                    let speed = if fallback_err.is_some() {
                        let rate_factor = 1.0 + (cfg.tts.rate_percent as f32 / 100.0);
                        let pitch_factor = 1.0 + (cfg.tts.pitch_hz as f32 * 0.004);
                        (rate_factor * pitch_factor).clamp(0.6, 1.4)
                    } else {
                        1.0
                    };
                    if let Ok(mut r) = state_net.routing.write() {
                        r.tts = StageStatus::Done;
                    }
                    if let Ok(mut lat) = state_net.last_latency_sec.write() {
                        *lat = started.elapsed().as_secs_f32();
                    }
                    if let Ok(mut m) = state_net.status_message.write() {
                        *m = "Готов".to_string();
                    }
                    let _ = play_tx.send((mp3, speed)).await;
                }
                Err(e) => {
                    let err_msg = format!("TTS: {}", e);
                    if let Ok(mut m) = state_net.status_message.write() {
                        *m = err_msg.clone();
                    }

                    state_net.finish_failed_item();
                }
            }
        }
    });

    let app_icon = std::sync::Arc::new(egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VoiceBridge v1.34")
            .with_icon(app_icon)
            .with_transparent(true)
            .with_inner_size([430.0, 820.0])
            .with_min_inner_size([380.0, 640.0]),
        ..Default::default()
    };

    let rt_handle = rt.handle().clone();
    eframe::run_native(
        "VoiceBridge v1.0",
        options,
        Box::new(move |cc| Ok(Box::new(VoiceBridgeApp::new(cc, state, rt_handle)))),
    )
}
