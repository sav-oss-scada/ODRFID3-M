@echo off
chcp 65001 >nul
rem Вписать подтверждение пропуском в проект Monitor из monitor.toml ([monitor] project).
rem Перед этим остановите EasyServer и закройте Monitor. Рядом с проектом
rem останется копия .bak-дата. Можно указать другой проект: confirm-install.bat D:\...\проект.mpr
cd /d "%~dp0"
rfid-monitor.exe monitor.toml --confirm-install %* || (pause & exit /b 1)
pause
