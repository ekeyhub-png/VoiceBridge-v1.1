@echo off
setlocal
set "BUSY_PID="
for /f "tokens=5" %%A in ('netstat -ano ^| findstr /R /C:":8880 .*LISTENING"') do set "BUSY_PID=%%A"
if not defined BUSY_PID (
    echo Kokoro server is not running on port 8880.
    exit /b 0
)
echo Stopping Kokoro server ^(PID %BUSY_PID%^) ...
taskkill /PID %BUSY_PID% /T /F >nul
if errorlevel 1 (
    echo [ERROR] Failed to stop PID %BUSY_PID%. Try running as administrator.
    exit /b 1
)
echo Stopped.
endlocal
