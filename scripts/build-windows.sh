#!/bin/bash
# Builds the Windows app, installer and command line tool from Linux into dist/.
# On Windows, `npx --prefix ui tauri build` does the same natively.
set -e
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR=$PWD/target/win
T=x86_64-pc-windows-gnu
[ -d ui/node_modules ] || npm --prefix ui ci
ui/node_modules/.bin/tauri build --target $T --bundles nsis
cargo build --release -p revive-cli --target $T
R=$CARGO_TARGET_DIR/$T/release
mkdir -p dist
cp "$R"/bundle/nsis/REVIVE_*_x64-setup.exe dist/
cp "$R"/revive.exe "$R"/revive-cli.exe dist/
# The GNU toolchain links this small loader dynamically; it must sit beside revive.exe.
cp "$R"/WebView2Loader.dll dist/ 2>/dev/null || true
(cd dist && rm -f SHA256SUMS && sha256sum * > ../SHA256SUMS.tmp && mv ../SHA256SUMS.tmp SHA256SUMS)
ls -la dist
