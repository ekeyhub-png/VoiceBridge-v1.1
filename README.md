# VoiceBridge v1.0

Лёгкая утилита на Rust (`egui` + `tokio`) для голосового перевода в реальном времени (`RU → EN`) с выводом в `VB-Cable` и полупрозрачным окном субтитров (`EN → RU`).

## Как собрать `.exe` через GitHub Actions (без установки Rust на ПК)

1. Создай новый репозиторий на GitHub (можно приватный).
2. Распакуй этот архив и залей все файлы в ветку `main`.
3. Перейди во вкладку **Actions** → выбери запуск **Build VoiceBridge (Windows)**.
4. Через 2–5 минут внизу страницы появится артефакт **`VoiceBridge-Windows-x64`** — скачай его, внутри готовый `VoiceBridge.exe` и `config.toml`.

## Быстрый старт

1. Установи [VB-Audio Virtual Cable](https://vb-audio.com/Cable/).
2. Запусти `VoiceBridge.exe`.
3. Нажми **«Настройки» → «Модели и сеть»**, вставь ключи Groq (для Whisper STT) и Google AI Studio (для Gemma 4 31B), при необходимости включи прокси.
4. В главном окне выбери свой микрофон и выход **`CABLE Input`**.
5. В Discord / Telegram / игре выбери микрофоном **`CABLE Output`**.
