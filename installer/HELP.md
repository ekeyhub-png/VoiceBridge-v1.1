# VoiceBridge — руководство пользователя

VoiceBridge — утилита для голосового перевода в реальном времени (RU → EN) с озвучкой в виртуальный кабель и полупрозрачными субтитрами (EN → RU). Это руководство описывает установку, состав компонентов, настройку под конкретный компьютер и решение типовых проблем.

---

## 1. Из чего состоит VoiceBridge

| Компонент | Назначение | Где лежит | Нужен ли интернет |
|---|---|---|---|
| **VoiceBridge.exe** (+ DLL) | Само приложение: захват микрофона, VAD Silero, STT, перевод, TTS, субтитры | `C:\Tools\VoiceBridge` | Для STT/перевода/облачного TTS |
| **VB-Audio Virtual Cable** | Виртуальный аудиокабель: VoiceBridge выводит перевод в `CABLE Input`, а Discord/Telegram/игра видят `CABLE Output` как микрофон | Драйвер в системе | Только для скачивания и установки |
| **Kokoro TTS (локальный сервер)** | Локальная озвучка перевода голосами Kokoro (OpenAI-совместимый API на `127.0.0.1:8880`) | `C:\Tools\kokoro-tts` | Только для установки (pip и модели); при работе — нет |
| **API-ключи и прокси** | Groq (Whisper STT), Google AI Studio (перевод), DeepSeek (альтернативная модель), фоллбэк Edge/Google TTS | `config.toml` рядом с `VoiceBridge.exe` | Да |
| **Templates/** | Заранее сгенерированные фразы (перевод + озвучка) для быстрых ответов | Рядом с `VoiceBridge.exe` | Нет |

Без локального Kokoro VoiceBridge умеет озвучивать перевод через Microsoft Edge TTS, а при его недоступности — через Google TTS (голос и скорость тогда отличаются). STT и перевод всегда требуют интернет и API-ключи.

---

## 2. Установка

### 2.1. Что нужно до запуска установщика

- Windows 10/11 **x64**.
- **Python 3.11+** (рекомендуется **3.14 x64** с [python.org](https://www.python.org/downloads/), галочка «Add python.exe to PATH») — установщик не ставит Python сам, а требует его наличия.
- Интернет (скачиваются VB-Cable ~1,3 МБ, pip-пакеты ~250 МБ, модели Kokoro 120–350 МБ).
- ~1,5 ГБ свободного места на диске.
- Права администратора понадобятся **только** для установки драйвера VB-Cable — установщик запросит UAC отдельно на этом шаге.

### 2.2. Запуск

Распакуйте папку `installer` целиком (в ней должны быть `Install-VoiceBridge.cmd`, `Install-VoiceBridge.ps1`, `HELP.md` и папка `payload`) и запустите:

```bat
Install-VoiceBridge.cmd
```

или из PowerShell:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Install-VoiceBridge.ps1
```

Установщик выполнит шаги:

1. **Проверка окружения** — Windows x64, Python 3.11+, свободное место, занят ли порт 8880.
2. **VoiceBridge** — копирует `VoiceBridge.exe`, DLL и `HELP.md` в `C:\Tools\VoiceBridge` (папка настраивается параметром `-InstallDir`).
3. **VB-Cable** — если `CABLE Input` и `CABLE Output` уже есть, ничего не делает; если нет — скачивает официальный драйвер с `download.vb-audio.com`, просит UAC и запускает установку. После установки драйвера может понадобиться перезагрузка Windows.
4. **Kokoro** — раскладывает `server.py`, `requirements.txt`, `start_kokoro.bat`, `stop_kokoro.bat` в `C:\Tools\kokoro-tts` (параметр `-KokoroDir`), создаёт `venv`, ставит зафиксированные зависимости из `requirements.txt`, спрашивает, какие модели скачать (см. ниже), скачивает их и запускает smoke-тест (health-check + синтез тестовой фразы).
5. **Настройка config.toml** (интерактивно) — выбор аудиоустройств, проверка доступности сети, прокси, API-ключи, включение Kokoro.
6. Создаёт ярлык **VoiceBridge** в меню «Пуск».

### 2.3. Модели Kokoro — что выбрать

| Файл | Размер | Что это / когда выбирать |
|---|---|---|
| `kokoro-v1.0.onnx` | ~310 МБ | **FP32 — рекомендуется.** Лучшее качество и самая высокая скорость на CPU (на i7-14650HX ~0,9–1,0 с на фразу). |
| `kokoro-v1.0.fp16.onnx` | ~169 МБ | **FP16.** Меньше размер и потребление RAM, синтез чуть медленнее (~1,3–1,6 с на фразу). Хороший выбор для слабых ПК / экономии места. |
| `kokoro-v1.0.int8.onnx` | ~88 МБ | **INT8.** Самый компактный, но на CPU работает медленно (7–12 с на фразу) — не рекомендуется. |
| `voices-v1.0.bin` | ~27 МБ | **54 голоса Kokoro — обязателен** для любой модели, скачивается всегда. |

Установщик спрашивает: `[1]` FP32, `[2]` FP16, `[3]` INT8, `[4]` все три (Enter = FP32). `server.py` сам выбирает первую найденную модель в порядке FP32 → FP16 → INT8; можно переопределить переменной окружения `KOKORO_MODEL`. Уже скачанные файлы с правильным размером повторно не качаются.

### 2.4. Параметры установщика

| Параметр | Назначение |
|---|---|
| `-InstallDir <путь>` | Куда ставить VoiceBridge (по умолчанию `C:\Tools\VoiceBridge`). |
| `-KokoroDir <путь>` | Куда ставить Kokoro (по умолчанию `C:\Tools\kokoro-tts`). |
| `-SkipDriver` | Не проверять и не устанавливать VB-Cable. |
| `-SkipKokoro` | Не устанавливать Kokoro (только VoiceBridge + конфиг). |
| `-SkipConfig` | Не запускать интерактивную настройку (создастся базовый `config.toml` из шаблона). |
| `-DryRun` | **Проверка без изменений**: проверить payload, Python, сеть/порты и показать план действий. |
| `-NoPause` | Не ждать Enter в конце (для автоматизации). |

Лог установки пишется в `%LOCALAPPDATA%\VoiceBridge-install.log`.

### 2.5. Как проверить скрипт без запуска установки

```powershell
# 1. Проверка синтаксиса PowerShell (ничего не выполняет)
$t=$null; $e=$null
[System.Management.Automation.Language.Parser]::ParseFile(
  (Resolve-Path .\Install-VoiceBridge.ps1), [ref]$t, [ref]$e) | Out-Null
$e.Count   # должно быть 0

# 2. Проверка окружения и плана без изменений
powershell -NoProfile -ExecutionPolicy Bypass -File .\Install-VoiceBridge.ps1 -DryRun
```

---

## 3. Первый запуск и настройка звука

1. Запустите `VoiceBridge.exe` (или ярлык из меню «Пуск»).
2. В главном окне выберите:
   - **Микрофон** — ваш реальный микрофон (или системный по умолчанию);
   - **Выход** — `CABLE Input (VB-Audio Virtual Cable)`;
   - в окне субтитров при необходимости — **loopback-устройство** (наушники/динамики), с которого слушается собеседник.
3. В Discord / Telegram / игре / Zoom выберите **микрофоном** `CABLE Output (VB-Audio Virtual Cable)`.
4. В «Настройки → Модели и сеть» при необходимости вставьте ключи и нажмите **«Сохранить настройки»**.
5. Кнопка **«Тест»** рядом с настройками TTS проигрывает фразу только в ваши наушники — собеседник её не слышит. Это удобно для проверки Kokoro/Edge TTS.

### Важно про VB-Cable

- `CABLE Input` — это **выход** (в него пишет VoiceBridge), `CABLE Output` — **вход/микрофон** (его выбирают приложения).
- Если в системе несколько записей `CABLE Output` (например, после переустановок драйвера), выбирайте именно `CABLE Input (VB-Audio Virtual Cable)` в VoiceBridge и `CABLE Output (VB-Audio Virtual Cable)` в мессенджере.
- Установка/обновление VB-Cable может потребовать перезагрузки Windows.
- Если драйвер не скачался, установите вручную с официального сайта: <https://vb-audio.com/Cable/> (архив `VBCABLE_Driver_Pack45.zip`, запуск `VBCABLE_Setup_x64.exe` от имени администратора).

---

## 4. Локальный Kokoro TTS: запуск, остановка, проверка

### Как это работает

- VoiceBridge запускает `C:\Tools\kokoro-tts\venv\Scripts\python.exe server.py` **автоматически при своём старте**, если в `config.toml` включены:
  - `use_local_tts = true` и `autostart_local_tts = true` (галочка в «Настройки → Модели и сеть»).
- Перед запуском проверяется порт `127.0.0.1:8880`:
  - **порт свободен** → запускается свой процесс Kokoro (без окна консоли). Он привязывается к Job Object Windows с флагом «kill on close»: как только VoiceBridge закрывается штатно, завершается через `taskkill` или **падает с ошибкой**, Windows автоматически завершает и Kokoro.
  - **порт уже занят** (сервер запущен вручную через `start_kokoro.bat`) → VoiceBridge ничего не запускает и **не останавливает** чужой сервер при выходе.
- Если Kokoro не запустился или отвечает ошибкой, VoiceBridge автоматически озвучивает перевод через Edge TTS (а при недоступности — через Google TTS). Распознавание и перевод при этом не страдают.
- Kokoro полностью локальный: в интернет не ходит, слушает только `127.0.0.1:8880`.

### Ручные команды и диагностика

```bat
:: запустить сервер вручную (откроется окно с логом, Ctrl+C — остановка)
C:\Tools\kokoro-tts\start_kokoro.bat

:: принудительно остановить процесс на порту 8880
C:\Tools\kokoro-tts\stop_kokoro.bat

:: проверить, что сервер жив
curl.exe http://127.0.0.1:8880/health

:: проверить синтез (файл test.mp3 появится в текущей папке)
curl.exe -s -X POST http://127.0.0.1:8880/v1/audio/speech -H "Content-Type: application/json" -d "{\"model\":\"kokoro\",\"input\":\"Hello from Kokoro\",\"voice\":\"bf_emma\",\"response_format\":\"mp3\",\"speed\":0.9}" -o test.mp3

:: полный smoke-тест (5 голосов, wav, ошибки, длинный текст)
C:\Tools\kokoro-tts\venv\Scripts\python.exe C:\Tools\kokoro-tts\tests\smoke_test.py
```

### Голоса и ресурсы

- Популярные голоса: `bf_emma`, `bf_isabella`, `bf_alice` (британские женские), `bm_george`, `bm_lewis`, `bm_daniel` (британские мужские), `af_heart`, `af_bella`, `af_nicole`, `am_michael`, `am_adam` (американские). Полный список: `GET http://127.0.0.1:8880/v1/audio/voices` или в логе запуска.
- Голос выбирается в главном окне VoiceBridge (комбобокс «Голос (Kokoro)») или полем `tts.local_tts_voice`.
- Потребление: ~300–700 МБ RAM на FP32-модель, CPU — 16 потоков по умолчанию на i7-14650HX; на других CPU `server.py` берёт `min(16, число логических ядер)`. Переопределяется переменной `KOKORO_THREADS` (например `set KOKORO_THREADS=8` перед запуском).
- Переменные окружения сервера: `KOKORO_HOST` (по умолчанию `127.0.0.1`), `KOKORO_PORT` (`8880`), `KOKORO_MODEL`, `KOKORO_VOICES`, `KOKORO_THREADS`.
- Параметр `pitch_hz` в запросе синтеза сдвигает тон без изменения длительности (Rubber Band через `pedalboard`, добавляет ~50–90 мс).

### Если нужно пересоздать окружение Kokoro

```powershell
cd C:\Tools\kokoro-tts
Remove-Item venv -Recurse -Force
& (Get-Command python).Source -m venv venv
.\venv\Scripts\python.exe -m pip install -r requirements.txt
```

Модели лежат отдельно в `C:\Tools\kokoro-tts\models` — их пересоздавать не нужно.

---

## 5. API-ключи и модели

Ключи хранятся в `config.toml` рядом с `VoiceBridge.exe` **в открытом виде** — не передавайте этот файл третьим лицам и не выкладывайте в интернет. Настройка также доступна в приложении: **Настройки → Модели и сеть**.

| Ключ | Для чего | Где получить |
|---|---|---|
| **Groq API key** (`groq_api_key`) | Распознавание речи Whisper (`whisper-large-v3-turbo` и др.); при желании — модель перевода Groq Llama | <https://console.groq.com> → API Keys |
| **Google AI Studio API key** (`api_key` у модели Gemini) | Перевод Gemma 4 31B / Gemini | <https://aistudio.google.com> → Get API key |
| **incoming_api_key** (опционально) | Второй ключ Google для субтитров собеседника (EN → RU); если пусто — используется основной | Google AI Studio |
| **DeepSeek API key** (опционально) | Альтернативная модель перевода `deepseek-chat` | <https://platform.deepseek.com> |

Если при установке ключи не вводить (просто нажать Enter), установка продолжится, а ключи можно добавить позже в интерфейсе. Пустые ключи не ломают программу: она использует доступные модели и фоллбэки (`auto_fallback = true`).

---

## 6. Сеть, прокси и диагностика доступности

VoiceBridge обращается к:

- `api.groq.com` — STT (Whisper);
- `generativelanguage.googleapis.com` — перевод (Gemini/Gemma);
- `api.deepseek.com` — опциональная модель;
- `speech.platform.bing.com` — Edge TTS (озвучка, WebSocket);
- `translate.google.com` — Google TTS (фоллбэк, GET).

Установщик проверяет эти адреса напрямую и показывает `[OK]`/`[FAIL]`, а также находит системный прокси Windows и типовые локальные прокси-порты (`10809`, `10808`, `1080`, `7890`, `7891`, `2080`, `8889`).

### Включение прокси

В `config.toml`:

```toml
use_proxy = true
proxy = "http://127.0.0.1:10809"
```

Поддерживаемые форматы: `http://host:port`, `http://user:pass@host:port`, `socks5://127.0.0.1:1080`.

**Важное ограничение:** для обычных HTTP-запросов (STT, перевод, Google TTS) поддерживаются и `http://`, и `socks5://`, но для **Edge TTS (WebSocket)** в текущей версии работает только HTTP-прокси (`http://`). Поэтому при блокировках рекомендуется указывать HTTP-прокси (например, локальный HTTP-порт Happ/Clash или системный прокси), а не `socks5://`. Если прокси не настроен, при недоступности Edge TTS сработает фоллбэк на Google TTS (он тоже может быть недоступен без прокси).

Локальный Kokoro и локальный TTS (`127.0.0.1`) всегда ходят напрямую, без прокси.

---

## 7. Файл настроек `config.toml`

Лежит рядом с `VoiceBridge.exe` (при запуске из ярлыка путь определяется по расположению exe). Меняется в интерфейсе («Настройки» → «Сохранить настройки») или вручную. Резервная копия при установке/обновлении сохраняется как `config.toml.bak-ГГГГММДД-ЧЧММСС`.

```toml
proxy = "socks5://127.0.0.1:1080"   # адрес прокси
use_proxy = false                   # использовать ли прокси
auto_fallback = true                # авто-переключение моделей/фоллбэки TTS
active_model_index = 0              # индекс активной модели из [[models]]
active_preset_index = -1            # -1 = базовый промпт перевода
speaker_gender = "auto"             # "auto" | "male" | "female"
groq_api_key = ""                   # ключ Groq (Whisper STT)
incoming_api_key = ""               # второй ключ Google для субтитров (опционально)
incoming_prompt = "..."             # промпт перевода входящей речи для субтитров

[audio]
input_device = ""                   # микрофон; пусто = системный по умолчанию
output_device = "CABLE Input (VB-Audio Virtual Cable)"  # куда выводить перевод
loopback_device = ""                # что слушать для субтитров (наушники/динамики); пусто = системный вывод
loopback_pause_ms = 700             # пауза в loopback-потоке
loopback_threshold = 0.015          # порог VAD для входящей речи
loopback_max_sec = 10               # макс. длина фразы входящей речи
vad_mode = true                     # true = Авто (VAD), false = Push-to-Talk
vad_pause_ms = 1200                 # пауза, завершающая фразу
vad_threshold = 0.025               # порог VAD для микрофона
queue_limit = 3                     # размер очереди озвучки (1..8)

[tts]
voice = "en-US-AvaNeural"           # голос Edge TTS
pitch_hz = -10                      # сдвиг тона (Edge TTS и Kokoro)
rate_percent = -5                   # скорость речи, %
use_local_tts = false               # true = Kokoro вместо Edge TTS
local_tts_url = "http://127.0.0.1:8880/v1/audio/speech"
local_tts_voice = "bf_emma"         # голос Kokoro
autostart_local_tts = true          # запускать Kokoro при старте VoiceBridge и гасить при выходе/крахе
local_tts_workdir = 'C:\Tools\kokoro-tts'  # папка Kokoro (server.py, venv, models)
local_tts_python = ""               # путь к python.exe; пусто = <workdir>\venv\Scripts\python.exe
local_tts_args = "server.py"        # аргументы запуска python

[subtitles]
enabled = true
font_size = 24.0
bg_opacity = 0.45
max_lines = 5
pos = [420.0, 780.0]
size = [680.0, 220.0]
templates_open = false

[hotkeys]
toggle_translate = "F8"
push_to_talk = "Alt"
reset_queue = "F9"
toggle_subtitles = "F10"
passthrough = "F7"

[[models]]
name = "Gemma 4 31B (AI Studio)"
provider = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
model_id = "gemma-4-31b-it"
api_key = ""

# аналогично [[models]] для Groq Llama 3.3 70B и DeepSeek Chat
```

### Про горячие клавиши

Поля `[hotkeys]` редактируются в настройках и отображаются в «Помощи», но в текущей сборке глобальный перехват клавиш не реализован (см. `ANALYSIS.md`), а режим Push-to-Talk (`vad_mode = false`) фактически работает как Авто (VAD). Используйте кнопки в главном окне: «Сброс», «Прямой микрофон»/«Перехват», «Мьют», «Субтитры».

---

## 8. Заготовки (Templates)

- В окне субтитров нажмите **Templates → «+ Добавить»**, введите русские фразы (каждая строка — отдельная заготовка) → **«Сгенерировать»**.
- Готовые переводы и mp3 лежат в папке `Templates/` рядом с `VoiceBridge.exe` (`templates.json` + `<id>.mp3`).
- Клик по английскому тексту карточки отправляет собеседнику готовый голос (работает и в режиме «Прямой микрофон»); **▶** — прослушать в наушники; **✕** — удалить; **«Очистить»** — удалить все; **«Правка»** — изменить/переозвучить.
- При смене голоса или настроек TTS карточки помечаются «устарело» — клик по бейджу переозвучивает.
- Для переноса на другой ПК скопируйте папку `Templates/` рядом с exe (голоса/ключи при этом всё равно нужны на новом ПК).

---

## 9. Устранение неполадок

| Проблема | Что проверить / сделать |
|---|---|
| `VoiceBridge.exe` не запускается / ругается антивирус | Убедитесь, что рядом лежат все DLL (`onnxruntime.dll`, `onnxruntime_providers_shared.dll`, `libgcc_s_seh-1.dll`, `libwinpthread-1.dll`). При необходимости «Разблокировать» файлы в свойствах или добавьте папку в исключения Defender. |
| Нет звука у собеседника | В VoiceBridge выбран ли выход `CABLE Input`; в Discord/Telegram/игре выбран ли микрофон `CABLE Output`; не нажат ли «Мьют». Проверьте кнопкой «Тест». |
| Собеседник не слышит, но субтитры идут | Проверьте настройки устройства ввода в самом мессенджере (иногда он выбирает «Авто» вместо CABLE Output). |
| Kokoro не отвечает / статус TTS с ошибкой | Проверьте `curl http://127.0.0.1:8880/health`; запустите `start_kokoro.bat` и посмотрите текст ошибки. Частые причины: не скачаны модель/голоса (`models\`), сломан venv, порт 8880 занят другим процессом (`stop_kokoro.bat` или `netstat -ano | findstr :8880`). |
| Порт 8880 занят | `stop_kokoro.bat` остановит процесс на порту; либо укажите другой `KOKORO_PORT` и `local_tts_url`. |
| Kokoro синтезирует медленно (7–12 с) | Используется INT8-модель. Скачайте FP32 (`kokoro-v1.0.onnx`) или FP16 — `server.py` подхватит их автоматически. Проверьте `KOKORO_THREADS` (на i7-14650HX = 16). |
| Голос Kokoro не изменился | Голос выбирается в главном окне (комбобокс «Голос (Kokoro)») или `tts.local_tts_voice`; после смены нажмите «Сохранить настройки». Для Edge TTS голос задаётся отдельно (`tts.voice`). |
| Ошибки 401/403 от API | Проверьте ключи в «Модели и сеть»; ключ Groq — для Whisper/модели Groq, ключ Google AI Studio — для модели Gemini/Gemma. Ключи не должны содержать пробелов/кавычек. |
| Ошибки 429 / лимиты | Исчерпан лимит бесплатного тарифа Groq/Google — подождите или переключитесь на другую модель (`active_model_index`) / DeepSeek. |
| Edge TTS таймаутит, Kokoro выключен | Включите локальный Kokoro (`use_local_tts = true`) или настройте HTTP-прокси (`use_proxy = true`, `proxy = "http://..."`); фоллбэк — Google TTS. |
| Не проходят запросы напрямую | Запустите установщик с `-DryRun` — он покажет, какие адреса недоступны; настройте прокси в `config.toml`. |
| Не видно CABLE Input/Output | Драйвер VB-Cable не установлен или нужна перезагрузка; перезапустите установщик — он проверит устройства. |
| config.toml не читается | При ошибке TOML приложение создаст `config.toml.bak` и стартует с настройками по умолчанию. Восстановите нужные значения из бэкапа или шаблона. |
| Звук прерывается / щёлкает | Убедитесь, что в Windows выбраны корректные устройства по умолчанию; закройте лишние программы, захватывающие микрофон; проверьте `queue_limit` и `vad_pause_ms`. |

---

## 10. Обновление, перенос и удаление

### Обновление

Запустите новый `Install-VoiceBridge.cmd` поверх установки: файлы программы и Kokoro-скрипты обновятся, `config.toml` сохранится (будет сделан бэкап), venv и модели не перекачиваются, если уже на месте.

### Перенос на другой ПК

Скопируйте папку `installer` (или `Install-VoiceBridge.cmd`, `.ps1`, `payload`, `HELP.md`) и запустите установку на новом ПК. Понадобятся установленный Python 3.11+, интернет и свежие API-ключи/настройки прокси (их можно ввести при установке или перенести свой `config.toml`, кроме машинно-зависимых полей аудиоустройств).

### Удаление

1. Удалите папку `C:\Tools\VoiceBridge` (или выбранный `InstallDir`) и ярлык из меню «Пуск».
2. Если Kokoro больше не нужен — удалите `C:\Tools\kokoro-tts`.
3. VB-Cable при необходимости удаляется через «Параметры → Приложения» / «Установка и удаление программ» → VB-Audio Virtual Cable (может потребоваться перезагрузка).
4. Лог установщика: `%LOCALAPPDATA%\VoiceBridge-install.log`.

---

## 11. Для разработчика (кратко)

- Исходники: `src/` (Rust, `eframe/egui 0.29`, `tokio`, Silero VAD, cpal/rodio).
- Сборка Windows x64: GitHub Actions workflow `.github/workflows/build-windows.yml` (или локально `cargo build --release` с `ORT_LIB_LOCATION`, `ORT_SKIP_DOWNLOAD=1`, `ORT_PREFER_DYNAMIC_LINK=1`).
- Установщик: `installer/Install-VoiceBridge.ps1` + `payload/` (VoiceBridge, `server.py`, `requirements.txt`, батники, шаблон конфига).
- После правок конфига проверьте `cargo test`: тесты валидируют парсинг `config.example.toml` и обратную совместимость старых конфигов (новые поля `[tts]` имеют значения по умолчанию).
