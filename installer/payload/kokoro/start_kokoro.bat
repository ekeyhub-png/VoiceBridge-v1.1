@echo off
setlocal
cd /d "%~dp0"

if not exist "venv\Scripts\python.exe" (
    echo [ERROR] venv not found in "%~dp0venv"
    exit /b 1
)

call "venv\Scripts\activate.bat"

set "BUSY_PID="
for /f "tokens=5" %%A in ('netstat -ano ^| findstr /R /C:":8880 .*LISTENING"') do set "BUSY_PID=%%A"
if defined BUSY_PID (
    echo [ERROR] Port 8880 is already in use by PID %BUSY_PID%.
    echo Another Kokoro server is probably running. Stop it with:
    echo     taskkill /PID %BUSY_PID% /T /F
    pause
    exit /b 1
)

set "KOKORO_HOST=127.0.0.1"
set "KOKORO_PORT=8880"
set "PYTHONUTF8=1"
set "PYTHONIOENCODING=utf-8"

title Kokoro-82M TTS (CPU) - http://127.0.0.1:8880
echo Starting Kokoro-82M ONNX TTS server on http://127.0.0.1:8880 ...
echo Endpoint: POST http://127.0.0.1:8880/v1/audio/speech
echo Press Ctrl+C to stop.
"venv\Scripts\python.exe" server.py
set "EXITCODE=%ERRORLEVEL%"
echo.
echo Server stopped (exit code %EXITCODE%).
pause
endlocal & exit /b %EXITCODE%
