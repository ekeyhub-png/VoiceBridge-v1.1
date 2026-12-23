<div align="center">

# 🎙️ VoiceBridge

**Голосовой переводчик в реальном времени RU → EN с озвучкой в виртуальный микрофон и живыми субтитрами EN → RU**

![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6?logo=windows&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-1.100%2B-DEA584?logo=rust&logoColor=white)
![UI](https://img.shields.io/badge/UI-egui%200.29-1f6feb)
![TTS](https://img.shields.io/badge/TTS-Kokoro--82M%20%7C%20Edge%20TTS-8A2BE2)
![STT](https://img.shields.io/badge/STT-Groq%20Whisper-FF4F00)
![Version](https://img.shields.io/badge/version-1.35-brightgreen)

[📥 Скачать установщик](https://github.com/ekeyhub-png/VoiceBridge-v1.1/releases/latest) · [📖 Руководство пользователя](HELP.md) · [🧩 Заготовки](TEMPLATES.md) · [🛠 Аудит и план работ](ANALYSIS.md) · [⚙ config.example.toml](config.example.toml)

</div>

![VoiceBridge — окно субтитров и Templates](assets/screenshot.webp)

---

## ✨ Что умеет

- **Перевод речи в реальном времени (RU → EN)** — говоришь в микрофон, собеседник в Discord / Telegram / игре слышит английскую озвучку.
- **Живые субтитры (EN → RU)** — захват звука собеседника (WASAPI loopback) и полупрозрачное окно субтитров поверх экрана.
- **Озвучка субтитров** — кнопка «Озвучка» в окне субтитров читает русские титры вслух (Kokoro-RU, мужской голос `dima`) в наушники, начиная с последнего титра; повторный клик — пауза (после неё чтение снова стартует с самого свежего титра); настройка тона (±6 полутонов) и скорости в панели ⚙.
- **Локальный TTS Kokoro-82M** — озвучка без интернета и без лимитов: 54 голоса, выбор голоса и тона (`pitch_hz`), быстрый CPU-инференс (ONNX).
- **Автозапуск Kokoro** — VoiceBridge сам поднимает локальный TTS-сервер при старте и гарантированно останавливает его при выходе или крахе (Job Object Windows). Сервер, запущенный вручную, не трогается.
- **Облачные фоллбэки** — Edge TTS (с поддержкой pitch), при недоступности — Google TTS; распознавание Whisper на Groq; перевод на Gemini / Gemma 4 / Groq Llama / DeepSeek с авто-переключением моделей.
- **Заготовки (Templates)** — заранее переведённые и озвученные фразы: клик по карточке отправляет готовый голос собеседнику.
- **VAD Silero** — автоматическое определение фразы без кнопок; очередь озвучки, сброс, мьют, «Прямой микрофон» (обход цепочки).
- **Гибкая сеть** — HTTP/SOCKS5-прокси для API, отдельный локальный URL TTS, настраиваемые модели и промпты.
- **Установщик в один клик** — `Install-VoiceBridge.cmd`: VoiceBridge + VB-Cable + Kokoro (venv, зависимости, выбранные модели) + интерактивная настройка под конкретный ПК с проверкой доступности сети.

---

## 📥 Быстрая установка (Windows 10/11 x64)

1. Скачай **`VoiceBridge-installer.zip`** со страницы [Releases](https://github.com/ekeyhub-png/VoiceBridge-v1.1/releases/latest).
2. Распакуй архив целиком и запусти **`Install-VoiceBridge.cmd`**.
3. Установщик:
   - проверит наличие **Python 3.11+** (рекомендуется 3.14 x64);
   - скопирует VoiceBridge в `C:\Tools\VoiceBridge`;
   - проверит/установит **VB-Audio Virtual Cable** (UAC запрашивается отдельно);
   - развернёт **Kokoro TTS** в `C:\Tools\kokoro-tts`: `venv`, зависимости, спросит модели (**FP32 / FP16 / INT8** с пояснениями) и голоса, прогонит smoke-тест;
   - проверит доступность API (Groq, Google AI Studio, DeepSeek, Edge TTS, Google TTS), найдёт системный/локальный прокси и спросит, использовать ли его;
   - спросит API-ключи (**можно пропустить** и ввести позже в интерфейсе) и запишет `config.toml`;
   - создаст ярлык в меню «Пуск».
4. Запусти **VoiceBridge** из меню «Пуск».
5. В главном окне выбери свой микрофон и выход **`CABLE Input (VB-Audio Virtual Cable)`**.
6. В Discord / Telegram / игре выбери микрофоном **`CABLE Output (VB-Audio Virtual Cable)`** — готово.

> 🔎 Проверить установщик без изменений в системе: `Install-VoiceBridge.ps1 -DryRun`

Подробная инструкция, параметры установщика, настройка звука, Kokoro, прокси и FAQ — в **[HELP.md](HELP.md)** (файл также лежит рядом с `VoiceBridge.exe` и открывается кнопкой «Помощь» в приложении).

### Требования

| Компонент | Требование |
|---|---|
| ОС | Windows 10 / 11 x64 |
| Python | 3.11+ (рекомендуется 3.14 x64), установщик не ставит Python сам |
| Диск | ~1,5 ГБ свободно (venv + зависимости + модель Kokoro) |
| Интернет | Нужен для установки, STT/перевода и облачного TTS; локальный Kokoro работает офлайн |
| Права | Администратор — только для установки драйвера VB-Cable |

---

## ⚙️ Как это работает

```
🎤 Микрофон ──► Silero VAD ──► Whisper STT (Groq) ──► LLM-перевод (Gemma / Gemini / Groq / DeepSeek)
                                                              │
                                                              ▼
                                          TTS: Kokoro (локально) / Edge TTS / Google TTS
                                                              │
                                                              ▼
                                   🔊 CABLE Input ═══ VB-Cable ═══► CABLE Output ──► Discord / Telegram / игра

🔊 Собеседник (loopback WASAPI) ──► VAD ──► Gemini (EN → RU) ──► 📝 Окно субтитров + Templates
```

- **STT**: Groq Whisper (`groq_api_key`) — быстрое распознавание русской речи.
- **Перевод**: модель выбирается в `config.toml` (`[[models]]`): Gemma 4 31B через Google AI Studio, Groq Llama 3.3 70B, DeepSeek Chat; при ошибке срабатывает авто-фоллбэк (`auto_fallback`).
- **TTS**: локальный Kokoro-82M (ONNX, CPU, `127.0.0.1:8880`) или Edge TTS; при недоступности — Google TTS.
- **Субтитры**: отдельный конвейер захватывает звук системы (loopback) и переводит входящую речь в русские субтитры.

### Модели Kokoro

| Файл | Размер | Назначение |
|---|---|---|
| `kokoro-v1.0.onnx` | ~310 МБ | **FP32 — рекомендуется**: лучшее качество и скорость на CPU (~0,9–1,0 с на фразу) |
| `kokoro-v1.0.fp16.onnx` | ~169 МБ | FP16: меньше размер и RAM, чуть медленнее (~1,3–1,6 с) |
| `kokoro-v1.0.int8.onnx` | ~88 МБ | INT8: компактный, но медленный на CPU (7–12 с) — не рекомендуется |
| `voices-v1.0.bin` | ~27 МБ | 54 голоса Kokoro — обязателен |

`server.py` автоматически выбирает первую доступную модель в порядке FP32 → FP16 → INT8.

---

## 🔑 API-ключи

Ключи хранятся в `config.toml` рядом с `VoiceBridge.exe` **в открытом виде** — не передавайте этот файл третьим лицам и не коммитьте его в git.

| Ключ | Для чего | Где получить |
|---|---|---|
| Groq API key | Распознавание речи Whisper (+ модель перевода Groq) | [console.groq.com](https://console.groq.com) |
| Google AI Studio API key | Перевод Gemma 4 31B / Gemini и субтитры | [aistudio.google.com](https://aistudio.google.com) |
| DeepSeek API key (опц.) | Альтернативная модель перевода | [platform.deepseek.com](https://platform.deepseek.com) |

Ключи можно ввести при установке или позже: **Настройки → Модели и сеть → Сохранить настройки**.

---

## 🧰 Состав репозитория

```text
VoiceBridge/
├── installer/                    # готовый установщик для других ПК
│   ├── Install-VoiceBridge.cmd   # запуск двойным кликом
│   ├── Install-VoiceBridge.ps1   # сценарий установки и настройки
│   ├── HELP.md                   # руководство пользователя (копия)
│   └── payload/                  # VoiceBridge.exe + DLL, server.py, requirements.txt, батники, шаблон конфига
├── src/                          # исходники Rust (egui + tokio)
│   ├── local_tts.rs              # запуск/остановка Kokoro (Job Object)
│   ├── audio/ net/ ui/ ...
├── assets/                       # иконка и скриншот для README
├── .github/workflows/            # сборка Windows x64 через GitHub Actions
├── HELP.md                       # полное руководство пользователя
├── TEMPLATES.md                  # описание заготовок (Templates)
├── ANALYSIS.md                   # аудит кода, волны изменений, бэклог
├── config.example.toml           # шаблон конфигурации (без ключей)
└── Cargo.toml / Cargo.lock
```

---

## 🛠 Сборка из исходников

Сборка `.exe` выполняется через **GitHub Actions** (`.github/workflows/build-windows.yml`):

1. Форкни/клонируй репозиторий.
2. Вкладка **Actions** → workflow **Build VoiceBridge (Windows)** → **Run workflow**.
3. Через 2–5 минут скачай артефакт **`VoiceBridge-Windows-x64`**.

Локальная сборка (Windows, Rust + ONNX Runtime 1.22.0 x64):

```powershell
$env:ORT_LIB_LOCATION = 'C:\path\to\onnxruntime-win-x64-1.22.0\lib'
$env:ORT_SKIP_DOWNLOAD = '1'
$env:ORT_PREFER_DYNAMIC_LINK = '1'
cargo build --release
```

Проверка конфигурации и обратной совместимости: `cargo test --release`.

---

## ❓ Частые вопросы

<details>
<summary><b>Почему собеседник меня не слышит?</b></summary>

Проверь, что в VoiceBridge выбран выход `CABLE Input (VB-Audio Virtual Cable)`, а в Discord/Telegram/игре микрофоном выбран `CABLE Output (VB-Audio Virtual Cable)`. Кнопка «Тест» проигрывает звук только в твои наушники.
</details>

<details>
<summary><b>Kokoro не запускается / ошибка TTS</b></summary>

Проверь `curl http://127.0.0.1:8880/health`, запусти `C:\Tools\kokoro-tts\start_kokoro.bat` и посмотри лог. Частые причины: не скачаны модели (`models\`), порт 8880 занят (`stop_kokoro.bat`), сломан venv. Без Kokoro VoiceBridge продолжит работу на Edge/Google TTS.
</details>

<details>
<summary><b>API недоступны напрямую / нужен прокси</b></summary>

Включи `use_proxy = true` и укажи `proxy = "http://127.0.0.1:10809"` (для Edge TTS WebSocket подходит только `http://`, не `socks5://`). Подробнее — в [HELP.md](HELP.md#6-сеть-прокси-и-диагностика-доступности).
</details>

<details>
<summary><b>Где лежат настройки и заготовки?</b></summary>

`config.toml` и папка `Templates/` — рядом с `VoiceBridge.exe` (`C:\Tools\VoiceBridge`). При установке/обновлении старый конфиг сохраняется в `config.toml.bak-ГГГГММДД-ЧЧММСС`.
</details>

Больше ответов и разбор всех параметров — в **[HELP.md](HELP.md)**.

---

## 📄 Лицензия и сторонние компоненты

Проект распространяется «как есть» для личного использования. Сторонние компоненты принадлежат их авторам и распространяются по своим лицензиям: VB-Audio Virtual Cable, Kokoro-82M, kokoro-onnx, ONNX Runtime, Silero VAD, Microsoft Edge TTS, Google Translate TTS, Groq, Google AI Studio, DeepSeek.

<div align="center">

Сделано с ❤️ на Rust · egui · Kokoro · Whisper

</div>
