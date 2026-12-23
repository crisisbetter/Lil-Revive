#!/bin/bash
# Runs the Windows test binaries under Wine. Every e2e test gets its own process
# and time limit, several at a time, so one hang cannot hide the other results.
# Usage: scripts/test-windows.sh [e2e name filter]
cd "$(dirname "$0")/.." || exit 1
export CARGO_TARGET_DIR=$PWD/target/win
T=x86_64-pc-windows-gnu
cargo build -q -p revive-testgame --target $T || exit 1
log=$(cargo test -p revive-core --target $T --no-run 2>&1) || { echo "$log" | grep -A9 '^error'; exit 1; }
unit=$(echo "$log" | sed -n 's/.*unittests.*(\(.*\.exe\)).*/\1/p')
E2E=$(echo "$log" | sed -n 's/.*e2e_windows.*(\(.*\.exe\)).*/\1/p')
OUT=$(mktemp -d); export E2E OUT
one() {
  timeout "${LIMIT:-100}" scripts/wine-run.sh "$E2E" --exact "$1" --nocapture >"$OUT/$1" 2>&1
  code=$?
  echo "$([ $code = 0 ] && echo ok || echo "FAILED($code)") $1 $(sed -n 's/.*finished in //p' "$OUT/$1")"
}
export -f one
[ -z "$1" ] && scripts/wine-run.sh "$unit" 2>&1 | grep -E 'FAILED|panicked|test result' | tee "$OUT/_unit"
sed -n '/^#\[test\]/{n;s/fn \([a-z_]*\).*/\1/p}' crates/revive-core/tests/e2e_windows.rs | grep -E "${1:-.}" |
  xargs -P "${JOBS:-6}" -I{} bash -c 'one {}' | tee "$OUT/_e2e"
echo "logs: $OUT"
! grep -qE 'FAILED|panicked' "$OUT/_e2e" "$OUT/_unit" 2>/dev/null
