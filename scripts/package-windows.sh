#!/usr/bin/env bash
# Сборка архива для Windows: dist/rfid-valve-panel-windows-x64.zip
# Нужен MinGW: sudo pacman -S --needed mingw-w64-gcc
#              rustup target add x86_64-pc-windows-gnu
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=x86_64-pc-windows-gnu
OUT=dist/rfid-valve-panel
ZIP=dist/rfid-valve-panel-windows-x64.zip

command -v x86_64-w64-mingw32-gcc >/dev/null \
  || { echo "Нет MinGW: sudo pacman -S --needed mingw-w64-gcc" >&2; exit 1; }

(cd web && npm ci --silent && npm run build --silent)
nice cargo build --release -j 6 --workspace --target "$TARGET"

rm -rf "$OUT" "$ZIP"
mkdir -p "$OUT/web"
cp "target/$TARGET/release/rfid-valve-panel.exe" "target/$TARGET/release/rfid-service.exe" \
   "target/$TARGET/release/rfid-monitor.exe" "target/$TARGET/release/rfid-confirm.exe" "$OUT/"
cp -r web/dist "$OUT/web/dist"
sed 's/$/\r/' config.toml > "$OUT/config.toml"
sed 's/$/\r/' service.toml > "$OUT/service.toml"
sed 's/$/\r/' monitor.toml > "$OUT/monitor.toml"
cp packaging/windows/start.bat packaging/windows/start-sim.bat packaging/windows/README-Windows.txt \
   packaging/windows/monitor.bat packaging/windows/monitor-sim.bat packaging/windows/monitor-journal.bat \
   packaging/windows/confirm-install.bat packaging/windows/confirm-remove.bat \
   packaging/windows/password.bat packaging/windows/sign-in.bat "$OUT/"
mkdir -p "$OUT/easyserver"
cp packaging/windows/easyserver/Rules.xml "$OUT/easyserver/"

(cd dist && 7z a -tzip -bso0 -bsp0 "$(basename "$ZIP")" "$(basename "$OUT")")
echo "Готово: $ZIP"
