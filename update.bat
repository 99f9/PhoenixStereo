@echo off
setlocal
title Phoenix Stereo - Updater

:: Auto-elevate to Administrator if not already running elevated
net session >nul 2>&1
if %errorlevel% neq 0 (
    set "SELF=%~f0"
    powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:SELF -Verb RunAs"
    exit /b
)

cd /d "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0update.ps1" -NoPause %*
echo.
pause
