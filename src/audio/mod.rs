use crate::state::SharedState;
use anyhow::Result;
use rodio::buffer::SamplesBuffer;
use rodio::cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::io::Cursor;
use std::sync::atomic::Ordering;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use tokio::sync::mpsc;

pub fn list_audio_devices() -> (Vec<String>, Vec<String>) {
    let host = rodio::cpal::default_host();
    let inputs = host
        .input_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default();
    let outputs = host
        .output_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default();
    (inputs, outputs)
}

fn find_output_device(target_device_name: Option<&str>) -> Result<rodio::cpal::Device> {
    let host = rodio::cpal::default_host();
    let device = if let Some(name) = target_device_name {
        if name.is_empty() {
            host.default_output_device()
        } else {
            host.output_devices()?
                .find(|d| d.name().map(|n| n.contains(name)).unwrap_or(false))
                .or_else(|| host.default_output_device())
        }
    } else {
        host.default_output_device()
    }
    .ok_or_else(|| anyhow::anyhow!("Не найдено устройство вывода звука"))?;
    Ok(device)
}

/// Проигрывание MP3-байтов в указанное устройство вывода (или дефолтное, если имя пустое)
/// playback_speed: 1.0 = нормально, 0.85 = на 15% медленнее и чуть ниже по тону
pub fn play_mp3_to_device(
    mp3_bytes: Vec<u8>,
    target_device_name: Option<&str>,
    state: Arc<SharedState>,
    playback_speed: f32,
) -> Result<()> {
    let device = find_output_device(target_device_name)?;
    let (_stream, stream_handle) = rodio::OutputStream::try_from_device(&device)?;
    let sink = rodio::Sink::try_new(&stream_handle)?;
    sink.set_speed(playback_speed.clamp(0.5, 1.5));
    let source = rodio::Decoder::new(Cursor::new(mp3_bytes))?;
    sink.append(source);

    while !sink.empty() {
        if state.reset_signal.load(Ordering::SeqCst)
            || state.passthrough_active.load(Ordering::SeqCst)
        {
            sink.stop();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Ok(())
}

/// Поток прямого проброса микрофона в CABLE Input (режим «Перехват»)
pub fn spawn_passthrough_output(
    state: Arc<SharedState>,
    rx: std_mpsc::Receiver<(u32, Vec<f32>)>,
) {
    std::thread::spawn(move || {
        let mut active_out: Option<(rodio::OutputStream, rodio::Sink, String)> = None;

        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(80)) {
                Ok((sample_rate, chunk)) => {
                    if !state.passthrough_active.load(Ordering::Relaxed) {
                        active_out = None;
                        continue;
                    }

                    let target_name = state
                        .config
                        .read()
                        .map(|c| c.audio.output_device.clone())
                        .unwrap_or_default();

                    let need_reopen = match &active_out {
                        Some((_, _, dev_name)) => dev_name != &target_name,
                        None => true,
                    };

                    if need_reopen {
                        active_out = None;
                        if let Ok(device) = find_output_device(Some(&target_name)) {
                            if let Ok((stream, handle)) =
                                rodio::OutputStream::try_from_device(&device)
                            {
                                if let Ok(sink) = rodio::Sink::try_new(&handle) {
                                    active_out = Some((stream, sink, target_name));
                                }
                            }
                        }
                    }

                    if let Some((_, sink, _)) = &active_out {
                        // Защита от накопления задержки буфера
                        if sink.len() < 8 {
                            sink.append(SamplesBuffer::new(1, sample_rate, chunk));
                        }
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    if !state.passthrough_active.load(Ordering::Relaxed) && active_out.is_some() {
                        active_out = None;
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

/// Кодирование сэмплов f32 (mono) в OGG Vorbis для отправки в Gemini / Groq Whisper
pub fn encode_ogg_vorbis(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    use std::num::{NonZeroU32, NonZeroU8};
    use vorbis_rs::VorbisEncoderBuilder;

    let sr = NonZeroU32::new(sample_rate)
        .ok_or_else(|| anyhow::anyhow!("Некорректная частота дискретизации"))?;
    let ch = NonZeroU8::new(1).unwrap();

    let mut ogg_buf = Vec::new();
    let mut encoder = VorbisEncoderBuilder::new(sr, ch, &mut ogg_buf)?.build()?;
    encoder.encode_audio_block(&[samples])?;
    encoder.finish()?;
    Ok(ogg_buf)
}

/// Фоновый поток захвата микрофона:
/// - в режиме «Перехват» шлёт сырой звук напрямую в VB-Cable (минуя STT/LLM/TTS)
/// - в обычном режиме работает VAD (нарезка фраз по паузе тишины)
pub fn spawn_mic_listener(
    state: Arc<SharedState>,
    phrase_tx: mpsc::Sender<Vec<u8>>,
    passthrough_tx: std_mpsc::SyncSender<(u32, Vec<f32>)>,
) {
    std::thread::spawn(move || loop {
        let selected_mic = state
            .config
            .read()
            .map(|c| c.audio.input_device.clone())
            .unwrap_or_default();

        let host = rodio::cpal::default_host();
        let device = if selected_mic.is_empty() {
            host.default_input_device()
        } else {
            host.input_devices()
                .ok()
                .and_then(|mut devs| {
                    devs.find(|d| d.name().map(|n| n == selected_mic).unwrap_or(false))
                })
                .or_else(|| host.default_input_device())
        };

        let Some(device) = device else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let Ok(config) = device.default_input_config() else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let state_cb = state.clone();
        let tx_cb = phrase_tx.clone();
        let pass_cb = passthrough_tx.clone();

        let mut buffer: Vec<f32> = Vec::new();
        let mut speaking = false;
        let mut silence_frames: usize = 0;
        let mut voiced_frames: usize = 0;

        let stream = device.build_input_stream(
            &config.into(),
            move |data: &[f32], _| {
                let mut sum_sq = 0.0f32;
                let mut mono_chunk = Vec::with_capacity(data.len() / channels.max(1));
                for frame in data.chunks(channels.max(1)) {
                    let s = frame[0];
                    sum_sq += s * s;
                    mono_chunk.push(s);
                }
                let rms = (sum_sq / mono_chunk.len().max(1) as f32).sqrt();
                if let Ok(mut lvl) = state_cb.mic_level.write() {
                    *lvl = (rms * 5.0).min(1.0);
                }

                // Режим «Мьют»: полностью глушим микрофон
                if state_cb.muted.load(Ordering::Relaxed) {
                    buffer.clear();
                    speaking = false;
                    silence_frames = 0;
                    voiced_frames = 0;
                    if let Ok(mut lvl) = state_cb.mic_level.write() {
                        *lvl = 0.0;
                    }
                    return;
                }

                // Режим «Перехват»: напрямую гоним сырой звук в VB-Cable без перевода
                if state_cb.passthrough_active.load(Ordering::Relaxed) {
                    buffer.clear();
                    speaking = false;
                    silence_frames = 0;
                    voiced_frames = 0;
                    let _ = pass_cb.try_send((sample_rate, mono_chunk));
                    return;
                }

                if !state_cb.translate_enabled.load(Ordering::Relaxed) {
                    buffer.clear();
                    speaking = false;
                    silence_frames = 0;
                    voiced_frames = 0;
                    return;
                }

                let (threshold, pause_ms, queue_limit) = state_cb
                    .config
                    .read()
                    .map(|c| (c.audio.vad_threshold, c.audio.vad_pause_ms, c.audio.queue_limit))
                    .unwrap_or((0.035, 350, 3));

                let pause_samples = (sample_rate as usize * pause_ms as usize) / 1000;
                // Минимум 220 мс реального голоса выше порога — отсекает одиночные клики клавиатуры и мыши
                let min_voiced_samples = (sample_rate as usize * 250) / 1000;

                if rms >= threshold {
                    speaking = true;
                    silence_frames = 0;
                    voiced_frames += mono_chunk.len();
                    buffer.extend_from_slice(&mono_chunk);
                } else if speaking {
                    buffer.extend_from_slice(&mono_chunk);
                    silence_frames += mono_chunk.len();
                    if silence_frames >= pause_samples {
                        speaking = false;
                        silence_frames = 0;
                        if voiced_frames >= min_voiced_samples {
                            let current_q = state_cb.queue_count.load(Ordering::SeqCst);
                            if current_q < queue_limit {
                                if let Ok(ogg) = encode_ogg_vorbis(&buffer, sample_rate) {
                                    let _ = tx_cb.try_send(ogg);
                                }
                            }
                        }
                        voiced_frames = 0;
                        buffer.clear();
                    }
                }
            },
            |err| tracing::error!("Audio input error: {}", err),
            None,
        );

        if let Ok(stream) = stream {
            let _ = stream.play();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let current_mic = state
                    .config
                    .read()
                    .map(|c| c.audio.input_device.clone())
                    .unwrap_or_default();
                if current_mic != selected_mic {
                    break;
                }
            }
        } else {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

/// Фоновый поток перехвата звука собеседника (WASAPI Loopback с выбранного устройства вывода — наушники/колонки).
/// Работает только когда включены субтитры (cfg.subtitles.enabled == true).
pub fn spawn_loopback_listener(
    state: Arc<SharedState>,
    incoming_tx: mpsc::Sender<Vec<u8>>,
) {
    std::thread::spawn(move || loop {
        let selected_dev = state
            .config
            .read()
            .map(|c| c.audio.loopback_device.clone())
            .unwrap_or_default();

        let host = rodio::cpal::default_host();
        let device = if selected_dev.is_empty() {
            host.default_output_device()
        } else {
            host.output_devices()
                .ok()
                .and_then(|mut devs| {
                    devs.find(|d| d.name().map(|n| n == selected_dev).unwrap_or(false))
                })
                .or_else(|| host.default_output_device())
        };

        let Some(device) = device else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let Ok(config) = device.default_output_config() else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let state_cb = state.clone();
        let tx_cb = incoming_tx.clone();

        let mut buffer: Vec<f32> = Vec::new();
        let mut speaking = false;
        let mut silence_frames: usize = 0;
        let mut voiced_frames: usize = 0;

        // На Windows WASAPI вызов build_input_stream на output-устройстве открывает Loopback-захват
        let stream = device.build_input_stream(
            &config.into(),
            move |data: &[f32], _| {
                let (subs_enabled, threshold, pause_ms, max_sec) = state_cb
                    .config
                    .read()
                    .map(|c| {
                        (
                            c.subtitles.enabled,
                            c.audio.loopback_threshold.clamp(0.002, 0.2),
                            c.audio.loopback_pause_ms.clamp(150, 3000),
                            c.audio.loopback_max_sec.clamp(3, 20),
                        )
                    })
                    .unwrap_or((false, 0.015, 700, 10));

                if !subs_enabled {
                    buffer.clear();
                    speaking = false;
                    silence_frames = 0;
                    voiced_frames = 0;
                    if let Ok(mut lvl) = state_cb.loopback_level.write() {
                        *lvl = 0.0;
                    }
                    return;
                }

                let ch = channels.max(1);
                let mut sum_sq = 0.0f32;
                let mut mono_chunk = Vec::with_capacity(data.len() / ch);
                for frame in data.chunks(ch) {
                    let s: f32 = frame.iter().copied().sum::<f32>() / ch as f32;
                    sum_sq += s * s;
                    mono_chunk.push(s);
                }
                let rms = (sum_sq / mono_chunk.len().max(1) as f32).sqrt();
                if let Ok(mut lvl) = state_cb.loopback_level.write() {
                    *lvl = (rms * 5.0).min(1.0);
                }

                let pause_samples = (sample_rate as usize * pause_ms as usize) / 1000;
                let min_voiced_samples = (sample_rate as usize * 200) / 1000;
                let max_phrase_samples = sample_rate as usize * max_sec as usize;

                if rms >= threshold {
                    speaking = true;
                    silence_frames = 0;
                    voiced_frames += mono_chunk.len();
                    buffer.extend_from_slice(&mono_chunk);
                    if buffer.len() >= max_phrase_samples {
                        if voiced_frames >= min_voiced_samples {
                            if let Ok(ogg) = encode_ogg_vorbis(&buffer, sample_rate) {
                                let _ = tx_cb.try_send(ogg);
                            }
                        }
                        buffer.clear();
                        voiced_frames = 0;
                        silence_frames = 0;
                        speaking = false;
                    }
                } else if speaking {
                    buffer.extend_from_slice(&mono_chunk);
                    silence_frames += mono_chunk.len();
                    if silence_frames >= pause_samples {
                        speaking = false;
                        silence_frames = 0;
                        if voiced_frames >= min_voiced_samples {
                            if let Ok(ogg) = encode_ogg_vorbis(&buffer, sample_rate) {
                                let _ = tx_cb.try_send(ogg);
                            }
                        }
                        voiced_frames = 0;
                        buffer.clear();
                    }
                }
            },
            |err| tracing::error!("Loopback audio error: {}", err),
            None,
        );

        if let Ok(stream) = stream {
            let _ = stream.play();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let current_dev = state
                    .config
                    .read()
                    .map(|c| c.audio.loopback_device.clone())
                    .unwrap_or_default();
                if current_dev != selected_dev {
                    break;
                }
            }
        } else {
            if let Ok(mut lvl) = state.loopback_level.write() {
                *lvl = 0.0;
            }
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
    });
}
