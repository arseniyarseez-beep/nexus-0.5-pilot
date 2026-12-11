#!/usr/bin/env bash
# Build the NEXUS Windows x64 MSI with wixl (GNOME msitools), so the installer
# can be produced on Linux/macOS without a Windows host.
#
# Prerequisites:
#   - A built Windows binary at target/x86_64-pc-windows-msvc/release/nexus.exe
#     (e.g. `cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis`)
#   - wixl:  Debian/Ubuntu `sudo apt install wixl`, macOS `brew install msitools`
#
# Usage: run from the src-tauri directory:  ./installer/build-msi.sh
set -euo pipefail

cd "$(dirname "$0")/.."

EXE="target/x86_64-pc-windows-msvc/release/nexus.exe"
ICON="icons/icon.ico"
VERSION="$(python3 -c "import json; print(json.load(open('tauri.conf.json'))['version'])")"
OUT_DIR="target/x86_64-pc-windows-msvc/release/bundle/msi"
OUT="$OUT_DIR/NEXUS_${VERSION}_x64_en-US.msi"

if [[ ! -f "$EXE" ]]; then
  echo "error: $EXE not found — build the Windows binary first." >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
wixl -a x64 \
  -D ExePath="$EXE" \
  -D IconPath="$ICON" \
  -D ProductVersion="${VERSION}.0" \
  -D ProductDescription="NEXUS ${VERSION} - P2P voice, screen and chat" \
  -o "$OUT" \
  installer/nexus.wxs

echo "Built: $OUT"
