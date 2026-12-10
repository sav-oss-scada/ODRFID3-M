@echo off
chcp 65001 >nul
rem Пульт клапанов с имитатором считывателя: пропуска кладутся кнопками на экране.
rem Имитатор работает в сервисе (rfid-service --sim).
cd /d "%~dp0"
if exist "rfid-valve-panel.exe" if exist "rfid-service.exe" goto run
echo.
echo Рядом с этим файлом нет rfid-valve-panel.exe или rfid-service.exe.
echo.
echo Скорее всего, start.bat запущен прямо из zip-архива. Windows достаёт из
echo архива только сам .bat, без программы. Распакуйте архив: правой кнопкой
echo по нему - "Извлечь все", и запускайте start.bat из распакованной папки.
echo.
echo Если после распаковки программа пропала, её мог убрать
echo антивирус: Безопасность Windows - Защита от вирусов и угроз - Журнал защиты.
echo.
echo Сейчас запуск из папки: %~dp0
echo.
pause
exit /b 1

:run
rem Сервис считывателя открывается в своём окне - это окно событий.
start "" rfid-service.exe service.toml --sim
start "" cmd /c "timeout /t 2 >nul & start http://127.0.0.1:8080"
rfid-valve-panel.exe config.toml %*
pause
