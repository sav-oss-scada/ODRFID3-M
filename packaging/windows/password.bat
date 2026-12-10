@echo off
chcp 65001 >nul
rem Пароль для входа в Monitor без пропуска. Программа спросит пароль дважды и
rem напечатает строку password = "...": её вставить в monitor.toml в раздел
rem [[cards]] нужного человека. В файле хранится не пароль, а его хеш.
cd /d "%~dp0"
rfid-monitor.exe --password
pause
