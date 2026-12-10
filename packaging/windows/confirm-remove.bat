@echo off
chcp 65001 >nul
rem Убрать подтверждение пропуском из проекта Monitor из monitor.toml ([monitor] project).
rem Перед этим остановите EasyServer и закройте Monitor. Рядом с проектом
rem останется копия .bak-дата.
cd /d "%~dp0"
rfid-monitor.exe monitor.toml --confirm-remove %* || (pause & exit /b 1)
pause
