@echo off
chcp 65001 >nul
rem Журнал пускача Monitor для Excel: data\monitor-journal.csv, затем открыть его.
cd /d "%~dp0"
rfid-monitor.exe monitor.toml --csv data\monitor-journal.csv || (pause & exit /b 1)
start "" "data\monitor-journal.csv"
