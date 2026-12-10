@echo off
chcp 65001 >nul
rem Окно входа в Monitor: сменить, кто работает (пропуск или пароль), не
rem закрывая Monitor. Нужен общий логин: [monitor] login в monitor.toml.
cd /d "%~dp0"
start "" rfid-confirm.exe --sign-in --config monitor.toml
