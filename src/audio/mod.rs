use crate::state::{PlayItem, RoutingState, SharedState, StageStatus};
use anyhow::Result;
use rodio::buffer::SamplesBuffer;
use rodio::cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rodio::Source;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use tokio::sync::mpsc;
use voice_activity_detector::VoiceActivityDetector;

/// Токен последнего запроса предпрослушивания (новый preview отменяет предыдущий).
static PREVIEW_TOKEN: AtomicU64 = AtomicU64::new(0);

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

/// Фоновый поток воспроизведения очереди фраз и заготовок в выбранное устройство вывода (VB-Cable).
/// Аудиовыход (`OutputStream`) открывается один раз и переоткрывается только при смене устройства,
/// а не на каждую фразу — без лишних щелчков и задержки на инициализацию.
pub fn spawn_player(state: Arc<SharedState>, mut rx: mpsc::UnboundedReceiver<PlayItem>) {
    std::thread::spawn(move || {
        enum Active {
            Speech(u64),
            Template(u64, String),
        }

        let is_valid = |active: &Active, st: &SharedState| -> bool {
            match active {
                Active::Speech(e) => {
                    st.is_current(*e) && !st.passthrough_active.load(Ordering::SeqCst)
                }
                // «Прямой микрофон» заготовки не глушит.
                Active::Template(e, _) => st.is_template_current(*e),
            }
        };

        let mut output: Option<(rodio::OutputStream, rodio::OutputStreamHandle, String)> = None;

        while let Some(item) = rx.blocking_recv() {
            let (active, mp3_bytes, speed) = match item {
                PlayItem::Speech { epoch, mp3, speed } => {
                    if !state.is_current(epoch) {
                        continue;
                    }
                    (Active::Speech(epoch), mp3, speed)
                }
                PlayItem::Template {
                    cancel_epoch,
                    id,
                    mp3,
                    speed,
                } => {
                    if !state.is_template_current(cancel_epoch) {
                        continue;
                    }
                    if let Ok(mut p) = state.template_playing.write() {
                        *p = Some(id.clone());
                    }
                    state.template_play_pos_ms.store(0, Ordering::Relaxed);
                    state.template_play_total_ms.store(0, Ordering::Relaxed);
                    (Active::Template(cancel_epoch, id), mp3, speed)
                }
            };

            if let Ok(mut r) = state.routing.write() {
                r.send = StageStatus::Active;
            }

            let out_dev = state
                .config
                .read()
                .map(|c| c.audio.output_device.clone())
                .unwrap_or_default();

            let need_reopen = match &output {
                Some((_, _, dev_name)) => dev_name != &out_dev,
                None => true,
            };
            if need_reopen {
                output = None;
                match find_output_device(Some(&out_dev))
                    .and_then(|dev| Ok(rodio::OutputStream::try_from_device(&dev)?))
                {
                    Ok((stream, handle)) => output = Some((stream, handle, out_dev)),
                    Err(e) => tracing::error!("Не открылось устройство вывода '{}': {}", out_dev, e),
                }
            }

            if let Some((_, handle, _)) = &output {
                match rodio::Decoder::new(Cursor::new(mp3_bytes)) {
                    Ok(source) => {
                        let is_tpl = matches!(active, Active::Template(..));
                        if is_tpl {
                            if let Some(d) = source.total_duration() {
                                state.template_play_total_ms.store(
                                    d.as_millis().min(u32::MAX as u128) as u32,
                                    Ordering::Relaxed,
                                );
                            }
                        }
                        match rodio::Sink::try_new(handle) {
                            Ok(sink) => {
                                sink.set_speed(speed.clamp(0.5, 1.5));
                                sink.append(source);
                                while !sink.empty() {
                                    if is_tpl {
                                        state.template_play_pos_ms.store(
                                            sink.get_pos().as_millis().min(u32::MAX as u128)
                                                as u32,
                                            Ordering::Relaxed,
                                        );
                                    }
                                    if !is_valid(&active, &state) {
                                        sink.stop();
                                        break;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(25));
                                }
                            }
                            Err(e) => tracing::error!("Ошибка воспроизведения: {}", e),
                        }
                    }
                    Err(e) => tracing::error!("Ошибка декодирования MP3: {}", e),
                }
            }

            // Если поколение сменилось во время воспроизведения, состояние уже сброшено
            // (trigger_reset/мьют/passthrough), счётчики обнулены/пересчитаны — не трогаем их.
            if is_valid(&active, &state) {
                if let Ok(mut r) = state.routing.write() {
                    r.send = StageStatus::Done;
                }
                let _ = state.queue_count.fetch_update(
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                    |v| Some(v.saturating_sub(1)),
                );
                if let Active::Template(_, id) = &active {
                    let _ = state.template_queue_count.fetch_update(
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                        |v| Some(v.saturating_sub(1)),
                    );
                    if let Ok(mut p) = state.template_playing.write() {
                        if p.as_deref() == Some(id.as_str()) {
                            *p = None;
                        }
                    }
                    state.template_play_pos_ms.store(0, Ordering::Relaxed);
                    state.template_play_total_ms.store(0, Ordering::Relaxed);
                }

                // Через 1.5 сек возвращаем статусы в жёлтый (если очередь пуста)
                let st_idle = state.clone();
                let active_owned = match &active {
                    Active::Speech(e) => Active::Speech(*e),
                    Active::Template(e, id) => Active::Template(*e, id.clone()),
                };
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    if st_idle.queue_count.load(Ordering::SeqCst) == 0
                        && is_valid(&active_owned, &st_idle)
                    {
                        if let Ok(mut r) = st_idle.routing.write() {
                            *r = RoutingState::default();
                        }
                    }
                });
            } else if let Active::Template(_, id) = &active {
                // Заготовку отменили во время воспроизведения (сброс/мьют) — снять индикацию.
                if let Ok(mut p) = state.template_playing.write() {
                    if p.as_deref() == Some(id.as_str()) {
                        *p = None;
                    }
                }
                state.template_play_pos_ms.store(0, Ordering::Relaxed);
                state.template_play_total_ms.store(0, Ordering::Relaxed);
            }
        }
    });
}


/// Озвучка субтитров (кнопка «Озвучка» в окне субтитров): русские титры читаются
/// локальным Kokoro (kokoro-ru, голос dima) в устройство вывода по умолчанию
/// (наушники, не VB-Cable). При включении читает с последнего титра и далее все
/// новые по порядку; повторный клик — пауза, возобновление продолжает с того же
/// места. Если на паузе окно очищено — молчит до новых титров.
pub fn spawn_subtitle_tts(state: Arc<SharedState>, rt: tokio::runtime::Handle) {
    use std::collections::{HashSet, VecDeque};

    #[derive(Clone)]
    struct Line {
        id: u64,
        text: String,
    }

    std::thread::spawn(move || {
        const POLL: std::time::Duration = std::time::Duration::from_millis(30);

        fn snapshot(st: &SharedState) -> Vec<Line> {
            let Ok(lines) = st.subtitle_lines.read() else {
                return Vec::new();
            };
            let ids = st.subtitle_ids.read().ok();
            match ids {
                Some(ids) if ids.len() == lines.len() => lines
                    .iter()
                    .zip(ids.iter())
                    .map(|(t, id)| Line {
                        id: *id,
                        text: t.clone(),
                    })
                    .collect(),
                _ => lines
                    .iter()
                    .enumerate()
                    .map(|(n, t)| Line {
                        id: n as u64,
                        text: t.clone(),
                    })
                    .collect(),
            }
        }

        fn report_error(state: &SharedState, msg: String) {
            state.set_sub_status(&msg);
        }

        let mut active_prev = false;
        let mut started = false;
        let mut cursor: u64 = 0;
        let mut pending: VecDeque<Line> = VecDeque::new();
        let mut current: Option<Line> = None;
        let mut sink: Option<rodio::Sink> = None;
        let mut output: Option<(rodio::OutputStream, rodio::OutputStreamHandle)> = None;

        loop {
            std::thread::sleep(POLL);
            let active = state.subtitle_tts_active.load(Ordering::SeqCst);
            let entries = snapshot(&state);
            let seq_now = state.subtitle_seq.load(Ordering::SeqCst);
            let window_empty = entries.is_empty();

            // 1. Переход состояний кнопки.
            if active && !active_prev {
                if !started {
                    // Свежий старт: с последнего титра (заглушку id=0 пропускаем).
                    pending.clear();
                    current = None;
                    sink = None;
                    cursor = seq_now;
                    if let Some(last) = entries.last() {
                        if last.id > 0 && !last.text.trim().is_empty() {
                            cursor = cursor.max(last.id);
                            pending.push_back(last.clone());
                        }
                    }
                    started = true;
                } else if window_empty {
                    // Окно очищено на паузе — молчим до новых титров.
                    pending.clear();
                    current = None;
                    sink = None;
                    cursor = seq_now;
                } else {
                    // Продолжаем с места паузы: текущая строка остаётся в sink.
                    let visible: HashSet<u64> = entries.iter().map(|e| e.id).collect();
                    if current
                        .as_ref()
                        .map(|c| !visible.contains(&c.id))
                        .unwrap_or(false)
                    {
                        current = None;
                        sink = None;
                    }
                    pending.retain(|l| visible.contains(&l.id));
                    for e in &entries {
                        if e.id > cursor {
                            cursor = e.id;
                            if !e.text.trim().is_empty() {
                                pending.push_back(e.clone());
                            }
                        }
                    }
                }
                active_prev = true;
            } else if !active && active_prev {
                if let Some(s) = &sink {
                    s.pause();
                }
                active_prev = false;
            } else {
                active_prev = active;
            }

            // Окно очистили во время активной озвучки — прекращаем читать старое.
            if active && started && window_empty && (current.is_some() || !pending.is_empty()) {
                pending.clear();
                current = None;
                sink = None;
                cursor = seq_now;
            }

            if !active {
                if let Some(s) = &sink {
                    s.pause();
                }
                continue;
            }

            // 2. Новые строки, пришедшие после старта/возобновления.
            for e in &entries {
                if e.id > cursor {
                    cursor = e.id;
                    if e.id > 0 && !e.text.trim().is_empty() {
                        pending.push_back(e.clone());
                    }
                }
            }

            // 3. Нет текущей строки — берём следующую, синтезируем и запускаем.
            if current.is_none() && sink.is_none() {
                let Some(line) = pending.pop_front() else {
                    continue;
                };
                if line.text.trim().is_empty() {
                    continue;
                }
                let cfg = match state.config.read() {
                    Ok(c) => c.clone(),
                    Err(_) => continue,
                };
                // Сервер мог только что стартовать вместе с приложением — одна повторная попытка.
                let mut res = rt.block_on(crate::net::synthesize_subtitle_tts(&cfg, &line.text));
                if res.is_err() && state.subtitle_tts_active.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    res = rt.block_on(crate::net::synthesize_subtitle_tts(&cfg, &line.text));
                }

                // Пока шёл синтез, могли поставить на паузу или очистить окно.
                let still_active = state.subtitle_tts_active.load(Ordering::SeqCst);
                let cleared = snapshot(&state).is_empty();
                if cleared {
                    pending.clear();
                    cursor = state.subtitle_seq.load(Ordering::SeqCst);
                    continue;
                }
                if !still_active {
                    if !pending.iter().any(|l| l.id == line.id) {
                        pending.push_front(line);
                    }
                    continue;
                }

                match res {
                    Ok(mp3) => {
                        if output.is_none() {
                            match find_output_device(None)
                                .and_then(|dev| Ok(rodio::OutputStream::try_from_device(&dev)?))
                            {
                                Ok(pair) => output = Some(pair),
                                Err(e) => {
                                    report_error(&state, format!("Озвучка титров: {}", e));
                                    continue;
                                }
                            }
                        }
                        let handle = output.as_ref().map(|(_, h)| h);
                        let Some(handle) = handle else { continue };
                        match rodio::Decoder::new(Cursor::new(mp3)) {
                            Ok(source) => match rodio::Sink::try_new(handle) {
                                Ok(s) => {
                                    s.append(source);
                                    sink = Some(s);
                                    current = Some(line);
                                }
                                Err(e) => {
                                    report_error(&state, format!("Озвучка титров: {}", e));
                                }
                            },
                            Err(e) => {
                                report_error(&state, format!("Озвучка титров: MP3: {}", e));
                            }
                        }
                    }
                    Err(e) => {
                        report_error(&state, format!("Озвучка титров: {}", e));
                    }
                }
                continue;
            }

            // 4. Воспроизведение текущей строки с паузой и остановкой при очистке.
            if let Some(s) = sink.as_ref() {
                if snapshot(&state).is_empty() {
                    s.stop();
                    sink = None;
                    current = None;
                    pending.clear();
                    cursor = state.subtitle_seq.load(Ordering::SeqCst);
                    continue;
                }
                if s.is_paused() {
                    s.play();
                }
                if s.empty() {
                    sink = None;
                    current = None;
                }
            }
        }
    });
}

/// Проигрывание тестового аудио в наушники по умолчанию (не прерывается режимом «Прямой микрофон»)
pub fn play_test_mp3(mp3_bytes: Vec<u8>, playback_speed: f32) -> Result<()> {
    let device = find_output_device(None)?;
    let (_stream, stream_handle) = rodio::OutputStream::try_from_device(&device)?;
    let sink = rodio::Sink::try_new(&stream_handle)?;
    sink.set_speed(playback_speed.clamp(0.5, 1.5));
    let source = rodio::Decoder::new(Cursor::new(mp3_bytes))?;
    sink.append(source);
    sink.sleep_until_end();
    Ok(())
}

/// Предпрослушивание заготовки в устройство вывода по умолчанию (в наушники, не собеседнику).
/// Не идёт через очередь плеера; новый вызов отменяет предыдущее прослушивание.
pub fn play_preview_mp3(state: Arc<SharedState>, mp3_bytes: Vec<u8>, playback_speed: f32) {
    let token = PREVIEW_TOKEN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let fail = |msg: String| {
            store_status_message(&state, msg);
        };
        let device = match find_output_device(None) {
            Ok(d) => d,
            Err(e) => {
                fail(format!("Templates: {}", e));
                return;
            }
        };
        let (_stream, stream_handle) = match rodio::OutputStream::try_from_device(&device) {
            Ok(s) => s,
            Err(e) => {
                fail(format!("Templates: {}", e));
                return;
            }
        };
        let sink = match rodio::Sink::try_new(&stream_handle) {
            Ok(s) => s,
            Err(e) => {
                fail(format!("Templates: {}", e));
                return;
            }
        };
        match rodio::Decoder::new(Cursor::new(mp3_bytes)) {
            Ok(source) => {
                sink.set_speed(playback_speed.clamp(0.5, 1.5));
                sink.append(source);
                while !sink.empty() {
                    if PREVIEW_TOKEN.load(Ordering::SeqCst) != token {
                        sink.stop();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
            Err(e) => fail(format!("Templates: MP3: {}", e)),
        }
    });
}

fn store_status_message(state: &SharedState, msg: String) {
    if let Ok(mut m) = state.status_message.write() {
        *m = msg;
    }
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

/// Нормализация тихой речи + кодирование f32 (mono) в OGG Vorbis (вне аудиопотока)
pub fn encode_ogg_vorbis_normalized(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    if samples.is_empty() {
        return Err(anyhow::anyhow!("Пустой аудиобуфер"));
    }
    let mut peak = 0.0_f32;
    for &s in samples {
        if s.is_finite() {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
        }
    }
    let gain = if peak > 0.005 && peak < 0.80 {
        (0.85 / peak).min(6.0)
    } else {
        1.0
    };
    let boosted: Vec<f32> = samples
        .iter()
        .map(|&s| {
            if s.is_finite() {
                (s * gain).clamp(-1.0, 1.0)
            } else {
                0.0
            }
        })
        .collect();
    encode_ogg_vorbis(&boosted, sample_rate)
}

fn calc_rms(mono: &[f32]) -> f32 {
    if mono.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = mono.iter().map(|&s| s * s).sum();
    (sum_sq / mono.len() as f32).sqrt()
}

/// Умное сведение в моно: если один канал заметно громче другого (например, одна активная петличка
/// в двухканальном ресивере), берётся громкий канал без потери громкости (-6 дБ).
fn mix_to_mono<T: Copy>(data: &[T], channels: usize, to_f32: fn(T) -> f32) -> Vec<f32> {
    let ch = channels.max(1);
    if ch == 1 {
        return data.iter().copied().map(to_f32).collect();
    }
    let frames = data.len() / ch;
    if frames == 0 {
        return Vec::new();
    }
    if ch == 2 {
        let mut sum0 = 0.0_f32;
        let mut sum1 = 0.0_f32;
        for f in data.chunks_exact(2) {
            let a = to_f32(f[0]);
            let b = to_f32(f[1]);
            sum0 += a * a;
            sum1 += b * b;
        }
        let rms0 = (sum0 / frames as f32).sqrt();
        let rms1 = (sum1 / frames as f32).sqrt();
        if rms0 > rms1 * 3.0 {
            return data.chunks_exact(2).map(|f| to_f32(f[0])).collect();
        } else if rms1 > rms0 * 3.0 {
            return data.chunks_exact(2).map(|f| to_f32(f[1])).collect();
        } else {
            return data
                .chunks_exact(2)
                .map(|f| (to_f32(f[0]) + to_f32(f[1])) * 0.5)
                .collect();
        }
    }
    data.chunks_exact(ch)
        .map(|f| f.iter().copied().map(to_f32).sum::<f32>() / ch as f32)
        .collect()
}

/// Потоковый линейный ресемплер в 16 кГц для окон Silero VAD (512 сэмплов = 32 мс)
struct Resampler16k {
    src_rate: u32,
    pos: f64,
    prev_sample: f32,
    has_prev: bool,
}

impl Resampler16k {
    fn new(src_rate: u32) -> Self {
        Self {
            src_rate: src_rate.max(1),
            pos: 1.0,
            prev_sample: 0.0,
            has_prev: false,
        }
    }

    fn reset(&mut self) {
        self.pos = 1.0;
        self.prev_sample = 0.0;
        self.has_prev = false;
    }

    fn push(&mut self, input: &[f32], out: &mut VecDeque<f32>) {
        if input.is_empty() {
            return;
        }
        if self.src_rate == 16000 {
            out.extend(input.iter().copied());
            return;
        }
        let step = self.src_rate as f64 / 16000.0;
        let mut ext = Vec::with_capacity(input.len() + 1);
        ext.push(if self.has_prev {
            self.prev_sample
        } else {
            input[0]
        });
        ext.extend_from_slice(input);

        let limit = (ext.len() - 1) as f64;
        while self.pos < limit {
            let idx = self.pos.floor() as usize;
            let frac = (self.pos - idx as f64) as f32;
            let s0 = ext[idx];
            let s1 = ext[idx + 1];
            out.push_back(s0 + (s1 - s0) * frac);
            self.pos += step;
        }

        self.prev_sample = *input.last().unwrap_or(&0.0);
        self.has_prev = true;
        self.pos -= input.len() as f64;
        if self.pos < 0.0 {
            self.pos = 0.0;
        }
    }
}

enum MicMsg {
    Audio(Vec<f32>),
    Reset,
}

struct MicVadWorker {
    state: Arc<SharedState>,
    tx: mpsc::Sender<(u64, u32, Vec<f32>)>,
    sample_rate: u32,
    silero: Option<VoiceActivityDetector>,
    resampler: Resampler16k,
    resamp_buf: VecDeque<f32>,
    pre_roll: VecDeque<f32>,
    buffer: Vec<f32>,
    speaking: bool,
    silence_windows: usize,
    voiced_windows: usize,
    silence_frames: usize,
    voiced_frames: usize,
}

impl MicVadWorker {
    fn new(
        state: Arc<SharedState>,
        tx: mpsc::Sender<(u64, u32, Vec<f32>)>,
        sample_rate: u32,
    ) -> Self {
        let silero = match VoiceActivityDetector::builder()
            .sample_rate(16000)
            .chunk_size(512usize)
            .build()
        {
            Ok(v) => {
                state.set_mic_status("Silero VAD V5 активен");
                Some(v)
            }
            Err(e) => {
                state.set_mic_status(&format!("Silero недоступен ({}), резерв RMS", e));
                None
            }
        };

        Self {
            state,
            tx,
            sample_rate,
            silero,
            resampler: Resampler16k::new(sample_rate),
            resamp_buf: VecDeque::with_capacity(2048),
            pre_roll: VecDeque::new(),
            buffer: Vec::new(),
            speaking: false,
            silence_windows: 0,
            voiced_windows: 0,
            silence_frames: 0,
            voiced_frames: 0,
        }
    }

    fn reset_all(&mut self) {
        self.pre_roll.clear();
        self.buffer.clear();
        self.resamp_buf.clear();
        self.resampler.reset();
        self.speaking = false;
        self.silence_windows = 0;
        self.voiced_windows = 0;
        self.silence_frames = 0;
        self.voiced_frames = 0;
        if let Some(vad) = self.silero.as_mut() {
            vad.reset();
        }
    }

    fn reset_phrase(&mut self) {
        self.pre_roll.clear();
        self.buffer.clear();
        self.speaking = false;
        self.silence_windows = 0;
        self.voiced_windows = 0;
        self.silence_frames = 0;
        self.voiced_frames = 0;
        if let Some(vad) = self.silero.as_mut() {
            vad.reset();
        }
    }

    fn push_pre_roll(&mut self, mono: &[f32], max_len: usize) {
        self.pre_roll.extend(mono.iter().copied());
        while self.pre_roll.len() > max_len {
            self.pre_roll.pop_front();
        }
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
        let raw = std::mem::take(&mut self.buffer);
        let dur_sec = raw.len() as f32 / self.sample_rate.max(1) as f32;
        let epoch = self.state.epoch();
        match self.tx.try_send((epoch, self.sample_rate, raw)) {
            Ok(()) => {
                let n = self.state.mic_sent_count.fetch_add(1, Ordering::Relaxed) + 1;
                self.state
                    .set_mic_status(&format!("Отправлен запрос #{} ({:.1} с)", n, dur_sec));
            }
            Err(e) => {
                self.state.set_mic_status(&format!("Канал занят: {}", e));
            }
        }
    }

    fn process_chunk(&mut self, mono_chunk: Vec<f32>) {
        let (vad_threshold, pause_ms, queue_limit) = self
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
            .unwrap_or((0.025, 1200, 3));

        // 0.7 сек pre-roll, чтобы не обрезались первые согласные
        let pre_roll_max = (self.sample_rate as usize * 700) / 1000;
        let max_phrase_samples = self.sample_rate as usize * 15;

        if self.silero.is_some() {
            if self.speaking {
                self.buffer.extend_from_slice(&mono_chunk);
            } else {
                self.push_pre_roll(&mono_chunk, pre_roll_max);
            }

            self.resampler.push(&mono_chunk, &mut self.resamp_buf);

            // Ползунок «Порог микр» (0.005..0.10) плавно задаёт порог вероятности Silero (0.38..0.85)
            let start_prob = (0.35 + vad_threshold * 5.0).clamp(0.35, 0.85);
            let keep_prob = (start_prob * 0.60).clamp(0.20, 0.60);
            let pause_windows = ((pause_ms as usize) + 31) / 32;
            let min_voiced_windows: usize = 8; // ~256 мс подтверждённой речи

            while self.resamp_buf.len() >= 512 {
                let chunk_i16: Vec<i16> = self
                    .resamp_buf
                    .drain(..512)
                    .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
                    .collect();

                let prob = match self.silero.as_mut() {
                    Some(vad) => vad.predict(chunk_i16),
                    None => break,
                };

                if !self.speaking {
                    if prob >= start_prob {
                        self.speaking = true;
                        self.silence_windows = 0;
                        self.voiced_windows = 1;
                        self.buffer.clear();
                        self.buffer.extend(self.pre_roll.drain(..));
                        self.state
                            .set_mic_status(&format!("Silero: речь ({:.2})", prob));
                    } else {
                        self.state.set_mic_status(&format!(
                            "Silero: ожидание ({:.2} / порог {:.2})",
                            prob, start_prob
                        ));
                    }
                } else {
                    if prob >= keep_prob {
                        self.silence_windows = 0;
                        self.voiced_windows += 1;
                        self.state
                            .set_mic_status(&format!("Silero: речь ({:.2})", prob));
                    } else {
                        self.silence_windows += 1;
                        self.state
                            .set_mic_status(&format!("Silero: пауза ({:.2})", prob));
                    }

                    if self.buffer.len() >= max_phrase_samples {
                        if self.voiced_windows >= min_voiced_windows {
                            self.send_phrase(queue_limit);
                        }
                        self.reset_phrase();
                    } else if self.silence_windows >= pause_windows {
                        if self.voiced_windows >= min_voiced_windows {
                            self.send_phrase(queue_limit);
                        } else {
                            self.state.set_mic_status("Silero: шум/всплеск отброшен");
                        }
                        self.reset_phrase();
                    }
                }
            }
        } else {
            // Резервный RMS-детектор с 0.7 с pre-roll и гистерезисом
            let rms = calc_rms(&mono_chunk);
            let start_threshold = vad_threshold;
            let keep_threshold = (start_threshold * 0.45).max(0.002);
            let pause_samples = (self.sample_rate as usize * pause_ms as usize) / 1000;
            let min_voiced_samples = (self.sample_rate as usize * 250) / 1000;

            if !self.speaking {
                if rms >= start_threshold {
                    self.speaking = true;
                    self.silence_frames = 0;
                    self.buffer.clear();
                    self.buffer.extend(self.pre_roll.drain(..));
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.voiced_frames = mono_chunk.len();
                    self.state.set_mic_status("RMS: запись речи...");
                } else {
                    self.push_pre_roll(&mono_chunk, pre_roll_max);
                    self.state.set_mic_status(&format!(
                        "RMS: тише порога ({:.3})",
                        start_threshold
                    ));
                }
            } else {
                self.buffer.extend_from_slice(&mono_chunk);
                if rms >= keep_threshold {
                    self.silence_frames = 0;
                    self.voiced_frames += mono_chunk.len();
                    self.state.set_mic_status("RMS: запись речи...");
                } else {
                    self.silence_frames += mono_chunk.len();
                    self.state.set_mic_status("RMS: пауза перед отправкой...");
                }

                if self.buffer.len() >= max_phrase_samples {
                    if self.voiced_frames >= min_voiced_samples {
                        self.send_phrase(queue_limit);
                    }
                    self.reset_phrase();
                } else if self.silence_frames >= pause_samples {
                    if self.voiced_frames >= min_voiced_samples {
                        self.send_phrase(queue_limit);
                    } else {
                        self.state.set_mic_status("RMS: короткий шум отброшен");
                    }
                    self.reset_phrase();
                }
            }
        }
    }
}

/// Фоновый поток захвата микрофона:
/// - в режиме «Перехват / Прямой микрофон» шлёт сырой звук напрямую в VB-Cable (минуя Silero/STT/LLM/TTS)
/// - в режиме «Генерация» передаёт поток в отдельный поток Silero VAD V5 (с pre-roll 0.7 с и гистерезисом).
pub fn spawn_mic_listener(
    state: Arc<SharedState>,
    phrase_tx: mpsc::Sender<(u64, u32, Vec<f32>)>,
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

        // Отдельный рабочий поток Silero VAD с перехватом паники (завершается автоматически при смене микрофона)
        let (worker_tx, worker_rx) = std_mpsc::sync_channel::<MicMsg>(64);
        let worker_state = state.clone();
        let worker_phrase_tx = phrase_tx.clone();
        std::thread::spawn(move || {
            let mut worker = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                MicVadWorker::new(worker_state.clone(), worker_phrase_tx.clone(), sample_rate)
            })) {
                Ok(w) => w,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                        .unwrap_or("unknown panic");
                    let short: String = msg.chars().take(60).collect();
                    worker_state.set_mic_status(&format!("Silero err ({}) -> RMS", short));
                    MicVadWorker {
                        state: worker_state.clone(),
                        tx: worker_phrase_tx,
                        sample_rate,
                        silero: None,
                        resampler: Resampler16k::new(sample_rate),
                        resamp_buf: VecDeque::with_capacity(2048),
                        pre_roll: VecDeque::new(),
                        buffer: Vec::new(),
                        speaking: false,
                        silence_windows: 0,
                        voiced_windows: 0,
                        silence_frames: 0,
                        voiced_frames: 0,
                    }
                }
            };

            while let Ok(msg) = worker_rx.recv() {
                match msg {
                    MicMsg::Reset => worker.reset_all(),
                    MicMsg::Audio(chunk) => {
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            worker.process_chunk(chunk);
                        }));
                        if res.is_err() {
                            worker.silero = None;
                            worker.reset_all();
                            worker
                                .state
                                .set_mic_status("Silero упал в работе -> резерв RMS");
                        }
                    }
                }
            }
        });

        struct MicCallback {
            state: Arc<SharedState>,
            pass_tx: std_mpsc::SyncSender<(u32, Vec<f32>)>,
            worker_tx: std_mpsc::SyncSender<MicMsg>,
            sample_rate: u32,
            was_active: bool,
        }

        impl MicCallback {
            fn handle(&mut self, mono_chunk: Vec<f32>) {
                let rms = calc_rms(&mono_chunk);
                if let Ok(mut lvl) = self.state.mic_level.write() {
                    *lvl = (rms * 5.0).min(1.0);
                }

                if self.state.muted.load(Ordering::Relaxed) {
                    if self.was_active {
                        let _ = self.worker_tx.try_send(MicMsg::Reset);
                        self.was_active = false;
                    }
                    if let Ok(mut lvl) = self.state.mic_level.write() {
                        *lvl = 0.0;
                    }
                    self.state.set_mic_status("Мьют");
                    return;
                }

                if self.state.passthrough_active.load(Ordering::Relaxed) {
                    if self.was_active {
                        let _ = self.worker_tx.try_send(MicMsg::Reset);
                        self.was_active = false;
                    }
                    self.state.set_mic_status("Прямой микрофон (без API)");
                    let _ = self.pass_tx.try_send((self.sample_rate, mono_chunk));
                    return;
                }

                if !self.state.translate_enabled.load(Ordering::Relaxed) {
                    if self.was_active {
                        let _ = self.worker_tx.try_send(MicMsg::Reset);
                        self.was_active = false;
                    }
                    self.state
                        .set_mic_status("Выкл — включите «Перевод: ВКЛ»");
                    return;
                }

                self.was_active = true;
                let _ = self.worker_tx.try_send(MicMsg::Audio(mono_chunk));
            }
        }

        let mut cb = MicCallback {
            state: state.clone(),
            pass_tx: passthrough_tx.clone(),
            worker_tx,
            sample_rate,
            was_active: false,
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
                    let mono = mix_to_mono(data, ch, |v| v);
                    cb.handle(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[i16], _| {
                    let mono = mix_to_mono(data, ch, |v| v as f32 / i16::MAX as f32);
                    cb.handle(mono);
                },
                err_cb,
                None,
            ),
            rodio::cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[u16], _| {
                    let mono = mix_to_mono(data, ch, |v| (v as f32 - 32768.0) / 32768.0);
                    cb.handle(mono);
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

enum LoopbackMsg {
    Audio(Vec<f32>),
    Reset,
}

struct LoopbackVadWorker {
    state: Arc<SharedState>,
    tx: mpsc::Sender<(u32, Vec<f32>)>,
    sample_rate: u32,
    silero: Option<VoiceActivityDetector>,
    resampler: Resampler16k,
    resamp_buf: VecDeque<f32>,
    pre_roll: VecDeque<f32>,
    buffer: Vec<f32>,
    speaking: bool,
    silence_windows: usize,
    voiced_windows: usize,
    silence_frames: usize,
    voiced_frames: usize,
}

impl LoopbackVadWorker {
    fn new(
        state: Arc<SharedState>,
        tx: mpsc::Sender<(u32, Vec<f32>)>,
        sample_rate: u32,
    ) -> Self {
        let silero = match VoiceActivityDetector::builder()
            .sample_rate(16000)
            .chunk_size(512usize)
            .build()
        {
            Ok(v) => {
                state.set_sub_status("Silero VAD V5 активен");
                Some(v)
            }
            Err(e) => {
                state.set_sub_status(&format!("Silero недоступен ({}), резерв RMS", e));
                None
            }
        };

        Self {
            state,
            tx,
            sample_rate,
            silero,
            resampler: Resampler16k::new(sample_rate),
            resamp_buf: VecDeque::with_capacity(2048),
            pre_roll: VecDeque::new(),
            buffer: Vec::new(),
            speaking: false,
            silence_windows: 0,
            voiced_windows: 0,
            silence_frames: 0,
            voiced_frames: 0,
        }
    }

    fn reset_all(&mut self) {
        self.pre_roll.clear();
        self.buffer.clear();
        self.resamp_buf.clear();
        self.resampler.reset();
        self.speaking = false;
        self.silence_windows = 0;
        self.voiced_windows = 0;
        self.silence_frames = 0;
        self.voiced_frames = 0;
        if let Some(vad) = self.silero.as_mut() {
            vad.reset();
        }
    }

    fn reset_phrase(&mut self) {
        self.pre_roll.clear();
        self.buffer.clear();
        self.speaking = false;
        self.silence_windows = 0;
        self.voiced_windows = 0;
        self.silence_frames = 0;
        self.voiced_frames = 0;
        if let Some(vad) = self.silero.as_mut() {
            vad.reset();
        }
    }

    fn push_pre_roll(&mut self, mono: &[f32], max_len: usize) {
        self.pre_roll.extend(mono.iter().copied());
        while self.pre_roll.len() > max_len {
            self.pre_roll.pop_front();
        }
    }

    fn send_phrase(&mut self) {
        let raw = std::mem::take(&mut self.buffer);
        let dur_sec = raw.len() as f32 / self.sample_rate.max(1) as f32;
        match self.tx.try_send((self.sample_rate, raw)) {
            Ok(()) => {
                let n = self
                    .state
                    .loopback_sent_count
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                self.state
                    .set_sub_status(&format!("В очереди/API #{} ({:.1} с)", n, dur_sec));
            }
            Err(e) => {
                self.state.set_sub_status(&format!("Канал занят: {}", e));
            }
        }
    }

    fn process_chunk(&mut self, mono_chunk: Vec<f32>) {
        let (threshold, pause_ms, max_sec) = self
            .state
            .config
            .read()
            .map(|c| {
                (
                    c.audio.loopback_threshold.clamp(0.002, 0.2),
                    c.audio.loopback_pause_ms.clamp(150, 3000),
                    c.audio.loopback_max_sec.clamp(3, 20),
                )
            })
            .unwrap_or((0.015, 700, 10));

        // 0.7 сек pre-roll, чтобы не съедались первые слова собеседника
        let pre_roll_max = (self.sample_rate as usize * 700) / 1000;
        let max_phrase_samples = self.sample_rate as usize * max_sec as usize;

        if self.silero.is_some() {
            if self.speaking {
                self.buffer.extend_from_slice(&mono_chunk);
            } else {
                self.push_pre_roll(&mono_chunk, pre_roll_max);
            }

            self.resampler.push(&mono_chunk, &mut self.resamp_buf);

            // Ползунок «Порог звука собеседника» плавно задаёт порог вероятности Silero (0.35..0.85)
            let start_prob = (0.35 + threshold * 5.0).clamp(0.35, 0.85);
            let keep_prob = (start_prob * 0.60).clamp(0.20, 0.60);
            let pause_windows = ((pause_ms as usize) + 31) / 32;
            let min_voiced_windows: usize = 8; // ~256 мс подтверждённой речи

            while self.resamp_buf.len() >= 512 {
                let chunk_i16: Vec<i16> = self
                    .resamp_buf
                    .drain(..512)
                    .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
                    .collect();

                let prob = match self.silero.as_mut() {
                    Some(vad) => vad.predict(chunk_i16),
                    None => break,
                };

                if !self.speaking {
                    if prob >= start_prob {
                        self.speaking = true;
                        self.silence_windows = 0;
                        self.voiced_windows = 1;
                        self.buffer.clear();
                        self.buffer.extend(self.pre_roll.drain(..));
                        self.state
                            .set_sub_status(&format!("Silero: речь ({:.2})", prob));
                    } else {
                        self.state.set_sub_status(&format!(
                            "Silero: ожидание ({:.2} / порог {:.2})",
                            prob, start_prob
                        ));
                    }
                } else {
                    if prob >= keep_prob {
                        self.silence_windows = 0;
                        self.voiced_windows += 1;
                        self.state
                            .set_sub_status(&format!("Silero: речь ({:.2})", prob));
                    } else {
                        self.silence_windows += 1;
                        self.state
                            .set_sub_status(&format!("Silero: пауза ({:.2})", prob));
                    }

                    if self.buffer.len() >= max_phrase_samples {
                        if self.voiced_windows >= min_voiced_windows {
                            self.send_phrase();
                        }
                        self.reset_phrase();
                    } else if self.silence_windows >= pause_windows {
                        if self.voiced_windows >= min_voiced_windows {
                            self.send_phrase();
                        } else {
                            self.state.set_sub_status("Silero: шум/звук отброшен");
                        }
                        self.reset_phrase();
                    }
                }
            }
        } else {
            // Резервный RMS-детектор с 0.7 с pre-roll и гистерезисом
            let rms = calc_rms(&mono_chunk);
            let start_threshold = threshold;
            let keep_threshold = (start_threshold * 0.45).max(0.002);
            let pause_samples = (self.sample_rate as usize * pause_ms as usize) / 1000;
            let min_voiced_samples = (self.sample_rate as usize * 200) / 1000;

            if !self.speaking {
                if rms >= start_threshold {
                    self.speaking = true;
                    self.silence_frames = 0;
                    self.buffer.clear();
                    self.buffer.extend(self.pre_roll.drain(..));
                    self.buffer.extend_from_slice(&mono_chunk);
                    self.voiced_frames = mono_chunk.len();
                    self.state.set_sub_status("RMS: запись собеседника...");
                } else {
                    self.push_pre_roll(&mono_chunk, pre_roll_max);
                    self.state
                        .set_sub_status(&format!("RMS: тише порога ({:.3})", start_threshold));
                }
            } else {
                self.buffer.extend_from_slice(&mono_chunk);
                if rms >= keep_threshold {
                    self.silence_frames = 0;
                    self.voiced_frames += mono_chunk.len();
                    self.state.set_sub_status("RMS: запись собеседника...");
                } else {
                    self.silence_frames += mono_chunk.len();
                    self.state.set_sub_status("RMS: пауза перед отправкой...");
                }

                if self.buffer.len() >= max_phrase_samples {
                    if self.voiced_frames >= min_voiced_samples {
                        self.send_phrase();
                    }
                    self.reset_phrase();
                } else if self.silence_frames >= pause_samples {
                    if self.voiced_frames >= min_voiced_samples {
                        self.send_phrase();
                    } else {
                        self.state.set_sub_status("RMS: короткий звук отброшен");
                    }
                    self.reset_phrase();
                }
            }
        }
    }
}

/// Фоновый поток перехвата звука собеседника (WASAPI Loopback с выбранного устройства вывода — наушники/колонки).
/// Использует отдельный поток Silero VAD V5 (с pre-roll 0.7 с и гистерезисом), чтобы не тратить API на шумы и уведомления.
pub fn spawn_loopback_listener(
    state: Arc<SharedState>,
    incoming_tx: mpsc::Sender<(u32, Vec<f32>)>,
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

        // Отдельный рабочий поток Silero VAD для собеседника с перехватом паники
        let (worker_tx, worker_rx) = std_mpsc::sync_channel::<LoopbackMsg>(64);
        let worker_state = state.clone();
        let worker_inc_tx = incoming_tx.clone();
        std::thread::spawn(move || {
            let mut worker = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                LoopbackVadWorker::new(worker_state.clone(), worker_inc_tx.clone(), sample_rate)
            })) {
                Ok(w) => w,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                        .unwrap_or("unknown panic");
                    let short: String = msg.chars().take(60).collect();
                    worker_state.set_sub_status(&format!("Silero err ({}) -> RMS", short));
                    LoopbackVadWorker {
                        state: worker_state.clone(),
                        tx: worker_inc_tx,
                        sample_rate,
                        silero: None,
                        resampler: Resampler16k::new(sample_rate),
                        resamp_buf: VecDeque::with_capacity(2048),
                        pre_roll: VecDeque::new(),
                        buffer: Vec::new(),
                        speaking: false,
                        silence_windows: 0,
                        voiced_windows: 0,
                        silence_frames: 0,
                        voiced_frames: 0,
                    }
                }
            };

            while let Ok(msg) = worker_rx.recv() {
                match msg {
                    LoopbackMsg::Reset => worker.reset_all(),
                    LoopbackMsg::Audio(chunk) => {
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            worker.process_chunk(chunk);
                        }));
                        if res.is_err() {
                            worker.silero = None;
                            worker.reset_all();
                            worker
                                .state
                                .set_sub_status("Silero упал в работе -> резерв RMS");
                        }
                    }
                }
            }
        });

        struct LoopbackCallback {
            state: Arc<SharedState>,
            worker_tx: std_mpsc::SyncSender<LoopbackMsg>,
            was_active: bool,
        }

        impl LoopbackCallback {
            fn handle(&mut self, mono_chunk: Vec<f32>) {
                let subs_enabled = self
                    .state
                    .config
                    .read()
                    .map(|c| c.subtitles.enabled)
                    .unwrap_or(false);

                if !subs_enabled {
                    if self.was_active {
                        let _ = self.worker_tx.try_send(LoopbackMsg::Reset);
                        self.was_active = false;
                    }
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

                self.was_active = true;
                let _ = self.worker_tx.try_send(LoopbackMsg::Audio(mono_chunk));
            }
        }

        let mut cb = LoopbackCallback {
            state: state.clone(),
            worker_tx,
            was_active: false,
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
                    cb.handle(mono);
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
                    cb.handle(mono);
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
                    cb.handle(mono);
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

#[cfg(test)]
mod subtitle_tts_live_tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::state::SharedState;
    use crate::templates::TemplateStore;
    use std::sync::atomic::Ordering;

    /// Живой тест: требует запущенный Kokoro-сервер (порт 8880) и аудиовыход.
    /// Проверяет: старт с последнего титра, подхват нового, паузу/продолжение, молчание после очистки.
    #[test]
    #[ignore = "живой тест: нужен Kokoro-сервер и аудиовыход"]
    fn subtitle_tts_live_speaks_latest_then_new_and_pauses() {
        let mut cfg = AppConfig::default();
        cfg.tts.use_local_tts = true;
        cfg.tts.local_tts_url = "http://127.0.0.1:8880/v1/audio/speech".to_string();
        assert_eq!(cfg.subtitles.tts_voice, "dima");
        let store = TemplateStore::empty(
            std::env::temp_dir().join("vb_sub_tts_live"),
        );
        let st = SharedState::new_with_store(cfg, store);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        spawn_subtitle_tts(st.clone(), rt.handle().clone());

        st.push_subtitle("Старая фраза, её читать не нужно.".to_string());
        st.push_subtitle("Старая фраза два, её тоже не нужно.".to_string());
        st.push_subtitle("Привет! Это последний титр.".to_string());
        st.subtitle_tts_active.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_secs(4));
        let status = st.sub_status.read().unwrap().clone();
        assert!(!status.starts_with("Озвучка титров"), "ошибка озвучки: {status}");

        st.push_subtitle("Второй титр пришёл следом.".to_string());
        std::thread::sleep(std::time::Duration::from_secs(4));
        let status = st.sub_status.read().unwrap().clone();
        assert!(!status.starts_with("Озвучка титров"), "ошибка озвучки: {status}");

        // Пауза -> продолжение.
        st.subtitle_tts_active.store(false, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(300));
        st.subtitle_tts_active.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Очистка на паузе: после возобновления молчим.
        st.clear_subtitles();
        st.subtitle_tts_active.store(false, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(200));
        st.subtitle_tts_active.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(st.subtitle_lines.read().unwrap().is_empty());
    }
}
