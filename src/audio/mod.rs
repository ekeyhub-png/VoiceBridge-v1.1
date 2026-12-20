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

    if samples.is_empty() {
        return Err(anyhow::anyhow!("Пустой аудиобуфер"));
    }
    let sr = NonZeroU32::new(sample_rate)
        .ok_or_else(|| anyhow::anyhow!("Некорректная частота дискретизации"))?;
    let ch = NonZeroU8::new(1).unwrap();

    let clean: Vec<f32> = samples
        .iter()
        .map(|&s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 })
        .collect();

    let mut ogg_buf = Vec::new();
    let mut encoder = VorbisEncoderBuilder::new(sr, ch, &mut ogg_buf)?.build()?;
    for chunk in clean.chunks(4096) {
        encoder.encode_audio_block(&[chunk])?;
    }
    encoder.finish()?;
    Ok(ogg_buf)
}

fn calc_rms(mono: &[f32]) -> f32 {
    if mono.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = mono.iter().map(|&s| s * s).sum();
    (sum_sq / mono.len() as f32).sqrt()
}

/// Фоновый поток захвата микрофона:
/// - в режиме «Перехват / Прямой микрофон» шлёт сырой звук напрямую в VB-Cable (минуя STT/LLM/TTS)
/// - в режиме «Генерация» работает VAD (нарезка фраз по паузе тишины, не дольше 12 с подряд)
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
            state.set_mic_status("Нет микрофона");
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let supported = match device.default_input_config() {
            Ok(c) => c,
            Err(e) => {
                state.set_mic_status(&format!("Ошибка формата микр: {}", e));
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
        };

        let sample_format = supported.sample_format();
        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels() as usize;
        let stream_cfg: rodio::cpal::StreamConfig = supported.into();

        struct MicVad {
            state: Arc<SharedState>,
            tx: mpsc::Sender<Vec<u8>>,
            pass_tx: std_mpsc::SyncSender<(u32, Vec<f32>)>,
            sample_rate: u32,
            buffer: Vec<f32>,
            speaking: bool,
            silence_frames: usize,
            voiced_frames: usize,
        }

        impl MicVad {
            fn reset(&mut self) {
                self.buffer.clear();
                self.speaking = false;
                self.silence_frames = 0;
                self.voiced_frames = 0;
            }

            fn send_phrase(&mut self, queue_limit: usize) {
                let current_q = self.state.queue_count.load(Ordering::SeqCst);
                if current_q >= queue_limit {
                    self.state.set_mic_status(&format!(
                        "Очередь заполнена ({}/{})",
                        current_q, queue_limit
                    ));
                    return;
                }
                match encode_ogg_vorbis(&self.buffer, self.sample_rate) {
                    Ok(ogg) => match self.tx.try_send(ogg) {
                        Ok(()) => {
                            let n = self.state.mic_sent_count.fetch_add(1, Ordering::Relaxed) + 1;
                            self.state.set_mic_status(&format!("Отправлен запрос #{}", n));
                        }
                        Err(e) => {
                            self.state.set_mic_status(&format!("Канал занят: {}", e));
                        }
                    },
                    Err(e) => {
                        self.state.set_mic_status(&format!("Ошибка OGG: {}", e));
                    }
                }
            }

            fn process(&mut self, mono_chunk: Vec<f32>) {
                let rms = calc_rms(&mono_chunk);
                if let Ok(mut lvl) = self.state.mic_level.write() {
                    *lvl = (rms * 5.0).min(1.0);
                }

                if self.state.muted.load(Ordering::Relaxed) {
                    self.reset();
                    if let Ok(mut lvl) = self.state.mic_level.write() {
                        *lvl = 0.0;
                    }
                    self.state.set_mic_status("Мьют");
                    return;
                }

                if self.state.passthrough_active.load(Ordering::Relaxed) {
                    self.reset();
                    self.state.set_mic_status("Прямой микрофон (без API)");
                    let _ = self.pass_tx.try_send((self.sample_rate, mono_chunk));
                    return;
                }

                if !self.state.translate_enabled.load(Ordering::Relaxed) {
                    self.reset();
                    self.state
                        .set_mic_status("Выкл — включите «Перевод: ВКЛ»");
                    return;
                }

                let (threshold, pause_ms, queue_limit) = self
                    .state
                    .config
                    .read()
                    .map(|c| {
                        (
                            c.audio.vad_threshold.clamp(0.002, 0.2),
                            c.audio.vad_pause_ms.clamp(150, 3000),
                            c.audio.queue_limit.clamp(1, 8),
                        )
                    })
                    .unwrap_or((0.035, 700, 3));

                let pause_samples = (self.sample_rate as usize * pause_ms as usize) / 1000;
                let min_voiced_samples = (self.sample_rate as usize * 250) / 1000;
                let max_phrase_samples = self.sample_rate as usize * 12;

                if rms >= threshold {
                    self.speaking = true;
                    self.silence_frames = 0;
                    self.voiced_frames += mono_chunk.len();
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.state.set_mic_status("Запись речи...");
                    if self.buffer.len() >= max_phrase_samples {
                        if self.voiced_frames >= min_voiced_samples {
                            self.send_phrase(queue_limit);
                        }
                        self.reset();
                    }
                } else if self.speaking {
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.silence_frames += mono_chunk.len();
                    if self.silence_frames >= pause_samples {
                        if self.voiced_frames >= min_voiced_samples {
                            self.send_phrase(queue_limit);
                        } else {
                            self.state.set_mic_status("Короткий шум отброшен");
                        }
                        self.reset();
                    } else {
                        self.state.set_mic_status("Пауза перед отправкой...");
                    }
                } else {
                    self.state
                        .set_mic_status(&format!("Тише порога ({:.3})", threshold));
                }
            }
        }

        let mut vad = MicVad {
            state: state.clone(),
            tx: phrase_tx.clone(),
            pass_tx: passthrough_tx.clone(),
            sample_rate,
            buffer: Vec::new(),
            speaking: false,
            silence_frames: 0,
            voiced_frames: 0,
        };
        let err_state = state.clone();
        let err_cb = move |err: rodio::cpal::StreamError| {
            err_state.set_mic_status(&format!("Ошибка микр: {}", err));
            tracing::error!("Audio input error: {}", err);
        };

        let ch = channels.max(1);
        let stream_res = match sample_format {
            rodio::cpal::SampleFormat::F32 => device.build_input_stream(
                &stream_cfg,
                move |data: &[f32], _| {
                    let mono: Vec<f32> = data.chunks(ch).map(|f| f[0]).collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[i16], _| {
                    let mono: Vec<f32> = data
                        .chunks(ch)
                        .map(|f| f[0] as f32 / i16::MAX as f32)
                        .collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[u16], _| {
                    let mono: Vec<f32> = data
                        .chunks(ch)
                        .map(|f| (f[0] as f32 - 32768.0) / 32768.0)
                        .collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            other => {
                state.set_mic_status(&format!("Формат не поддерживается: {:?}", other));
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
        };

        match stream_res {
            Ok(stream) => {
                if let Err(e) = stream.play() {
                    state.set_mic_status(&format!("Не запустился микр: {}", e));
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    continue;
                }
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
            }
            Err(e) => {
                state.set_mic_status(&format!("Не открылся микр: {}", e));
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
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
            state.set_sub_status("Нет устройства вывода");
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };

        let supported = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                state.set_sub_status(&format!("Ошибка формата вывода: {}", e));
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
        };

        let sample_format = supported.sample_format();
        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels() as usize;
        let stream_cfg: rodio::cpal::StreamConfig = supported.into();

        struct LoopbackVad {
            state: Arc<SharedState>,
            tx: mpsc::Sender<Vec<u8>>,
            sample_rate: u32,
            buffer: Vec<f32>,
            speaking: bool,
            silence_frames: usize,
            voiced_frames: usize,
        }

        impl LoopbackVad {
            fn reset(&mut self) {
                self.buffer.clear();
                self.speaking = false;
                self.silence_frames = 0;
                self.voiced_frames = 0;
            }

            fn send_phrase(&mut self) {
                match encode_ogg_vorbis(&self.buffer, self.sample_rate) {
                    Ok(ogg) => match self.tx.try_send(ogg) {
                        Ok(()) => {
                            let n = self
                                .state
                                .loopback_sent_count
                                .fetch_add(1, Ordering::Relaxed)
                                + 1;
                            self.state
                                .set_sub_status(&format!("В очереди/API #{}", n));
                        }
                        Err(e) => {
                            self.state.set_sub_status(&format!("Канал занят: {}", e));
                        }
                    },
                    Err(e) => {
                        self.state.set_sub_status(&format!("Ошибка OGG: {}", e));
                    }
                }
            }

            fn process(&mut self, mono_chunk: Vec<f32>) {
                let (subs_enabled, threshold, pause_ms, max_sec) = self
                    .state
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
                    self.reset();
                    if let Ok(mut lvl) = self.state.loopback_level.write() {
                        *lvl = 0.0;
                    }
                    self.state.set_sub_status("Субтитры выкл");
                    return;
                }

                let rms = calc_rms(&mono_chunk);
                if let Ok(mut lvl) = self.state.loopback_level.write() {
                    *lvl = (rms * 5.0).min(1.0);
                }

                let pause_samples = (self.sample_rate as usize * pause_ms as usize) / 1000;
                let min_voiced_samples = (self.sample_rate as usize * 200) / 1000;
                let max_phrase_samples = self.sample_rate as usize * max_sec as usize;

                if rms >= threshold {
                    self.speaking = true;
                    self.silence_frames = 0;
                    self.voiced_frames += mono_chunk.len();
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.state.set_sub_status("Запись собеседника...");
                    if self.buffer.len() >= max_phrase_samples {
                        if self.voiced_frames >= min_voiced_samples {
                            self.send_phrase();
                        }
                        self.reset();
                    }
                } else if self.speaking {
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.silence_frames += mono_chunk.len();
                    if self.silence_frames >= pause_samples {
                        if self.voiced_frames >= min_voiced_samples {
                            self.send_phrase();
                        } else {
                            self.state.set_sub_status("Короткий звук отброшен");
                        }
                        self.reset();
                    } else {
                        self.state.set_sub_status("Пауза перед отправкой...");
                    }
                } else {
                    self.state
                        .set_sub_status(&format!("Тише порога ({:.3})", threshold));
                }
            }
        }

        let mut vad = LoopbackVad {
            state: state.clone(),
            tx: incoming_tx.clone(),
            sample_rate,
            buffer: Vec::new(),
            speaking: false,
            silence_frames: 0,
            voiced_frames: 0,
        };
        let err_state = state.clone();
        let err_cb = move |err: rodio::cpal::StreamError| {
            err_state.set_sub_status(&format!("Ошибка Loopback: {}", err));
            tracing::error!("Loopback audio error: {}", err);
        };

        let ch = channels.max(1);
        let stream_res = match sample_format {
            rodio::cpal::SampleFormat::F32 => device.build_input_stream(
                &stream_cfg,
                move |data: &[f32], _| {
                    let mono: Vec<f32> = data
                        .chunks(ch)
                        .map(|f| f.iter().copied().sum::<f32>() / ch as f32)
                        .collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[i16], _| {
                    let mono: Vec<f32> = data
                        .chunks(ch)
                        .map(|f| {
                            let s: f32 = f.iter().map(|&v| v as f32 / i16::MAX as f32).sum();
                            s / ch as f32
                        })
                        .collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[u16], _| {
                    let mono: Vec<f32> = data
                        .chunks(ch)
                        .map(|f| {
                            let s: f32 = f
                                .iter()
                                .map(|&v| (v as f32 - 32768.0) / 32768.0)
                                .sum();
                            s / ch as f32
                        })
                        .collect();
                    vad.process(mono);
                },
                err_cb,
                None,
            ),
            other => {
                state.set_sub_status(&format!("Формат не поддерживается: {:?}", other));
                std::thread::sleep(std::time::Duration::from_secs(3));
                continue;
            }
        };

        match stream_res {
            Ok(stream) => {
                if let Err(e) = stream.play() {
                    state.set_sub_status(&format!("Не запустился Loopback: {}", e));
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    continue;
                }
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
            }
            Err(e) => {
                if let Ok(mut lvl) = state.loopback_level.write() {
                    *lvl = 0.0;
                }
                state.set_sub_status(&format!("Не открылся Loopback: {}", e));
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        }
    });
}
