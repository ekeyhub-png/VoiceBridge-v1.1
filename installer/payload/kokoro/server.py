"""Локальный OpenAI-совместимый TTS-сервер на Kokoro-82M (ONNX, строго CPU).

POST /v1/audio/speech  ->  аудио (mp3 по умолчанию)
GET  /v1/audio/voices, /v1/models, /health
"""

from __future__ import annotations

import asyncio
import io
import math
import os
import re
import time
from contextlib import asynccontextmanager
from pathlib import Path
import lameenc
import numpy as np
import onnxruntime as ort
import soundfile as sf
from pedalboard import Pedalboard, PitchShift
import uvicorn
from fastapi import FastAPI
from fastapi.responses import JSONResponse, Response
from kokoro_onnx.tokenizer import Tokenizer
from kokoro_onnx.trim import trim as trim_audio
from pydantic import BaseModel, Field

if os.name == "nt":
    import ctypes

    # Если процесс запущен из оболочки/лаунчера, который игнорирует Ctrl+C,
    # этот флаг наследуется и Ctrl+C в окне сервера перестаёт работать.
    # Явно сбрасываем его, чтобы остановка через Ctrl+C работала всегда.
    ctypes.windll.kernel32.SetConsoleCtrlHandler(None, False)

ROOT = Path(__file__).resolve().parent
HOST = os.getenv("KOKORO_HOST", "127.0.0.1")
PORT = int(os.getenv("KOKORO_PORT", "8880"))


def _default_model_path() -> Path:
    """KOKORO_MODEL или первый найденный файл модели: fp32 -> fp16 -> int8."""
    env = os.getenv("KOKORO_MODEL", "").strip()
    if env:
        return Path(env)
    models = ROOT / "models"
    for name in ("kokoro-v1.0.onnx", "kokoro-v1.0.fp16.onnx", "kokoro-v1.0.int8.onnx"):
        candidate = models / name
        if candidate.is_file():
            return candidate
    return models / "kokoro-v1.0.onnx"


MODEL_PATH = _default_model_path()
VOICES_PATH = Path(os.getenv("KOKORO_VOICES", ROOT / "models" / "voices-v1.0.bin"))
# FP32-модель на CPU в 6-8 раз быстрее int8 (MatMulInteger без AVX-512 тормозит).
# На i7-14650HX оптимум — 16 потоков (логические P-ядра: 8 P-cores x HT);
# 24 потока медленнее из-за E-ядер, 4-8 недогружают P-ядра. На других CPU
# ограничиваемся числом логических ядер (переопределяется KOKORO_THREADS).
NUM_THREADS = int(os.getenv("KOKORO_THREADS", str(max(1, min(16, os.cpu_count() or 4)))))

SAMPLE_RATE = 24000
MAX_PHONEMES = 508
SPEED_MIN, SPEED_MAX = 0.5, 2.0
PITCH_HZ_PER_SEMITONE = 8.0
PITCH_MAX_SEMITONES = 6.0
SILENCE_BETWEEN_CHUNKS = np.zeros(int(SAMPLE_RATE * 0.08), dtype=np.float32)

state: dict = {}


def pitch_hz_to_semitones(pitch_hz: float) -> float:
    semis = float(pitch_hz) / PITCH_HZ_PER_SEMITONE
    return max(-PITCH_MAX_SEMITONES, min(PITCH_MAX_SEMITONES, semis))


def apply_pitch_shift(audio: np.ndarray, semitones: float) -> np.ndarray:
    """Сдвиг высоты тона без изменения длительности/скорости (Rubber Band через pedalboard)."""
    board = Pedalboard([PitchShift(semitones=float(semitones))])
    src = np.ascontiguousarray(audio, dtype=np.float32)
    out = np.asarray(board(src, SAMPLE_RATE, reset=True), dtype=np.float32).reshape(-1)
    # Сохраняем длительность ровно как у исходника.
    if len(out) < len(src):
        out = np.pad(out, (0, len(src) - len(out)))
    elif len(out) > len(src):
        out = out[: len(src)]
    return out


def voice_lang(voice: str) -> str:
    """Язык фонемизации по префиксу голоса Kokoro: bf_/bm_ -> en-gb, af_/am_ -> en-us."""
    if voice.startswith(("bf_", "bm_")):
        return "en-gb"
    return "en-us"


def split_phonemes(phonemes: str, limit: int = MAX_PHONEMES) -> list[str]:
    """Режем длинную цепочку фонем на куски <= limit по знакам препинания/пробелам."""
    chunks: list[str] = []
    rest = phonemes.strip()
    while len(rest) > limit:
        window = rest[:limit]
        cut = max(window.rfind(p) for p in ".,!?;: ")
        if cut < limit // 3:
            cut = window.rfind(" ")
        if cut <= 0:
            cut = limit
        part = rest[:cut].strip() if cut < limit else window.strip()
        if part:
            chunks.append(part)
        rest = rest[cut + 1 :].strip() if cut < limit else rest[limit:].strip()
    if rest:
        chunks.append(rest)
    return chunks


def synthesize(text: str, voice: str, speed: float, lang: str) -> np.ndarray:
    sess: ort.InferenceSession = state["session"]
    voices = state["voices"]
    tokenizer: Tokenizer = state["tokenizer"]

    if voice not in voices:
        raise ValueError(f"Unknown voice '{voice}'")
    if not text.strip():
        raise ValueError("Input text is empty")

    phonemes = tokenizer.phonemize(text, lang)
    if not phonemes:
        raise ValueError("Text produced no phonemes (unsupported characters?)")

    style_all = voices[voice]
    parts: list[np.ndarray] = []
    for chunk in split_phonemes(phonemes):
        token_ids = np.array(tokenizer.tokenize(chunk), dtype=np.int64)
        if len(token_ids) == 0:
            continue
        style = np.asarray(style_all[len(token_ids)], dtype=np.float32)
        if style.ndim == 2:
            style = style.reshape(1, -1)
        inputs = {
            "input_ids": np.array([[0, *token_ids, 0]], dtype=np.int64),
            "style": style,
            "speed": np.array([speed], dtype=np.float32),
        }
        audio = sess.run(None, inputs)[0]
        audio, _ = trim_audio(np.asarray(audio, dtype=np.float32))
        if len(audio) > 0:
            parts.append(audio)

    if not parts:
        raise ValueError("Synthesis produced no audio")
    if len(parts) == 1:
        return parts[0]
    out: list[np.ndarray] = []
    for i, p in enumerate(parts):
        if i:
            out.append(SILENCE_BETWEEN_CHUNKS)
        out.append(p)
    return np.concatenate(out)


def _to_pcm16(audio: np.ndarray) -> np.ndarray:
    return (np.clip(audio, -1.0, 1.0) * 32767.0).astype(np.int16)


def encode_audio(audio: np.ndarray, fmt: str) -> tuple[bytes, str]:
    pcm = _to_pcm16(audio)
    if fmt == "mp3":
        enc = lameenc.Encoder()
        enc.set_bit_rate(128)
        enc.set_in_sample_rate(SAMPLE_RATE)
        enc.set_channels(1)
        enc.set_quality(2)
        data = bytes(enc.encode(pcm.tobytes()) + enc.flush())
        return data, "audio/mpeg"
    if fmt == "pcm":
        return pcm.tobytes(), "audio/pcm"
    sub = {"wav": "PCM_16", "flac": "PCM_16", "ogg": "VORBIS"}
    if fmt not in sub:
        raise ValueError(f"Unsupported response_format '{fmt}' (mp3, wav, flac, ogg, pcm)")
    buf = io.BytesIO()
    sf.write(buf, audio, SAMPLE_RATE, format=fmt.upper(), subtype=sub[fmt])
    mime = {"wav": "audio/wav", "flac": "audio/flac", "ogg": "audio/ogg"}[fmt]
    return buf.getvalue(), mime


@asynccontextmanager
async def lifespan(app: FastAPI):
    for p in (MODEL_PATH, VOICES_PATH):
        if not p.is_file():
            raise FileNotFoundError(f"Не найден файл: {p}")

    t0 = time.time()
    so = ort.SessionOptions()
    so.intra_op_num_threads = NUM_THREADS
    so.inter_op_num_threads = 1
    so.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    so.log_severity_level = 3
    sess = ort.InferenceSession(
        str(MODEL_PATH),
        sess_options=so,
        providers=["CPUExecutionProvider"],
    )
    state["session"] = sess
    state["voices"] = np.load(str(VOICES_PATH))
    state["tokenizer"] = Tokenizer()
    state["lock"] = asyncio.Lock()
    state["sample_text"] = "Hello."

    # Прогрев, чтобы первый реальный запрос не ждал инициализации графа.
    t1 = time.time()
    synthesize("Hello.", "af_heart", 1.0, "en-us")
    print(
        f"[kokoro] model={MODEL_PATH.name} loaded in {t1 - t0:.2f}s, warmup {time.time() - t1:.2f}s, "
        f"threads={NUM_THREADS}, inter_op=1, providers={sess.get_providers()}, "
        f"voices={len(state['voices'].files)}"
    )
    yield
    state.clear()


app = FastAPI(title="Kokoro-82M ONNX TTS (CPU)", version="1.0.0", lifespan=lifespan)

SUPPORTED_FORMATS = ("mp3", "wav", "flac", "ogg", "pcm")


class SpeechRequest(BaseModel):
    model: str = "kokoro"
    input: str = Field(..., description="Текст для озвучки")
    voice: str = "af_heart"
    response_format: str = "mp3"
    speed: float = 1.0
    pitch_hz: float = 0.0
    lang: str | None = None


def _openai_error(status: int, message: str, param: str | None = None) -> JSONResponse:
    return JSONResponse(
        status_code=status,
        content={
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "param": param,
                "code": None,
            }
        },
    )


@app.get("/health")
async def health():
    return {
        "status": "ok",
        "model": MODEL_PATH.name,
        "device": "cpu",
        "threads": NUM_THREADS,
        "port": PORT,
    }


@app.get("/v1/models")
async def models():
    return {
        "object": "list",
        "data": [{"id": "kokoro", "object": "model", "owned_by": "local"}],
    }


@app.get("/v1/audio/voices")
async def voices():
    return {"voices": sorted(state["voices"].files)}


@app.post("/v1/audio/speech")
async def speech(req: SpeechRequest):
    fmt = req.response_format.lower()
    if fmt not in SUPPORTED_FORMATS:
        return _openai_error(400, f"Unsupported response_format: {req.response_format}", "response_format")
    if not req.input or not req.input.strip():
        return _openai_error(400, "Field 'input' must be a non-empty string", "input")
    if len(req.input) > 20000:
        return _openai_error(400, "Field 'input' is too long (max 20000 chars)", "input")
    if not math.isfinite(req.pitch_hz):
        return _openai_error(400, "Field 'pitch_hz' must be a finite number", "pitch_hz")

    voice = req.voice.split("(")[0].strip()
    if voice not in state["voices"]:
        return _openai_error(
            400,
            f"Voice '{req.voice}' not found. Available: {len(state['voices'].files)} voices, "
            "e.g. bf_emma, bf_isabella, bf_alice, af_bella, af_heart",
            "voice",
        )

    speed = min(max(float(req.speed), SPEED_MIN), SPEED_MAX)
    lang = req.lang or voice_lang(voice)
    semitones = pitch_hz_to_semitones(req.pitch_hz) if req.pitch_hz != 0 else 0.0

    pitch_ms = 0.0
    async with state["lock"]:
        t0 = time.time()
        try:
            audio = await asyncio.to_thread(synthesize, req.input, voice, speed, lang)
        except ValueError as e:
            return _openai_error(400, str(e), "input")
        except Exception as e:  # noqa: BLE001
            return _openai_error(500, f"Synthesis failed: {e}")
        synth_s = time.time() - t0

        if req.pitch_hz != 0:
            t1 = time.time()
            try:
                audio = await asyncio.to_thread(apply_pitch_shift, audio, semitones)
            except Exception as e:  # noqa: BLE001
                return _openai_error(500, f"Pitch shift failed: {e}")
            pitch_ms = (time.time() - t1) * 1000.0

    data, mime = encode_audio(audio, fmt)
    dur = len(audio) / SAMPLE_RATE
    pitch_info = f" pitch={semitones:+.2f}st/{pitch_ms:.0f}ms" if req.pitch_hz != 0 else ""
    print(
        f"[kokoro] voice={voice} fmt={fmt} speed={speed} chars={len(req.input)} "
        f"audio={dur:.2f}s synth={synth_s:.2f}s{pitch_info} bytes={len(data)}"
    )
    headers = {
        "Content-Disposition": f'inline; filename="speech.{fmt}"',
        "X-Audio-Duration": f"{dur:.3f}",
        "X-Kokoro-Voice": voice,
    }
    if req.pitch_hz != 0:
        headers["X-Pitch-Hz"] = f"{req.pitch_hz:g}"
        headers["X-Pitch-Semitones"] = f"{semitones:+.3f}"
    return Response(content=data, media_type=mime, headers=headers)


if __name__ == "__main__":
    print(f"[kokoro] starting on http://{HOST}:{PORT}")
    uvicorn.run(app, host=HOST, port=PORT, log_level="info", access_log=True)
