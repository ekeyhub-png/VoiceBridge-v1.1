@echo off
setlocal
chcp 65001 >nul
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-VoiceBridge.ps1" %*
set "RC=%ERRORLEVEL%"
exit /b %RC%
