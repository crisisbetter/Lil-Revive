#!/bin/bash
# Runs a Windows .exe under Wine with a clean environment and virtual display.
# Used as the cargo runner so Windows tests execute the real binary.
: "${WINEPREFIX:=$HOME/.wine-revive}"
if ! pgrep -f 'Xvfb :99' >/dev/null 2>&1; then
  Xvfb :99 -screen 0 1280x900x24 >/dev/null 2>&1 &
  sleep 1
fi
# Wine's background services inherit stdout. A pipe would then stay open after the
# program ends, so its output goes through a file.
out=$(mktemp)
tail -n +1 -f "$out" 2>/dev/null | grep --line-buffered -vE 'wine32 is missing|multiarch needs|^execute "dpkg|apt-get install wine32' &
reader=$!
env -i HOME="$HOME" PATH="$PATH" DISPLAY=:99 WINEPREFIX="$WINEPREFIX" WINEDEBUG=-all \
  RUST_BACKTRACE="$RUST_BACKTRACE" CARGO_MANIFEST_DIR="$CARGO_MANIFEST_DIR" REVIVE_DATA="$REVIVE_DATA" \
  wine "$@" >"$out" 2>&1
code=$?
sleep 0.3
pkill -P $$ tail
wait $reader 2>/dev/null
exit $code
