@echo off
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-menu.ps1"
exit /b %errorlevel%
