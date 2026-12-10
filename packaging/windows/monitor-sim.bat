@echo off
chcp 65001 >nul
rem Monitor по пропуску без считывателя: пропуск кладётся вводом номера в окне пускача.
cd /d "%~dp0"
if exist "rfid-monitor.exe" if exist "rfid-service.exe" goto run
echo.
echo Рядом с этим файлом нет rfid-monitor.exe или rfid-service.exe.
echo.
echo Скорее всего, monitor-sim.bat запущен прямо из zip-архива. Windows достаёт из
echo архива только сам .bat, без программы. Распакуйте архив: правой кнопкой
echo по нему - "Извлечь все", и запускайте monitor-sim.bat из распакованной папки.
echo.
echo Сейчас запуск из папки: %~dp0
echo.
pause
exit /b 1

:run
rem Сервис считывателя с имитатором открывается в своём окне.
start "" rfid-service.exe service.toml --sim --exit-with-clients
rfid-monitor.exe monitor.toml --sim %*
rem Пускач завершился (с общим логином - когда закрыли Monitor): это окно
rem закрывается, сервис закрывается сам через 5 с (--exit-with-clients).
rem Код 1 - ошибка, пускач уже ждал Enter; другой код - сбой, ждём здесь.
if errorlevel 2 pause
