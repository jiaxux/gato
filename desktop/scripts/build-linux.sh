#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

echo "==> Building Gato Desktop for Linux (.AppImage / .deb)"

if [ "$(uname -s)" != "Linux" ]; then
  cat <<'EOF'
NOTE: Cross-compiling Tauri Linux bundles from macOS requires a Linux host or container.
On Ubuntu/Debian Linux, install prerequisites first:
  sudo apt-get update && sudo apt-get install -y \
    build-essential curl wget file libssl-dev pkg-config \
    libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
    librsvg2-dev patchelf

On Fedora:
  sudo dnf install -y webkit2gtk4.1-devel openssl-devel curl wget file \
    libappindicator-gtk3-devel librsvg2-devel

On Arch:
  sudo pacman -S --needed webkit2gtk-4.1 base-devel curl wget file \
    openssl appmenu-gtk-module libappindicator-gtk3 librsvg

Then run this script on Linux:
  ./desktop/scripts/build-linux.sh
EOF
  exit 1
fi

# Verify critical Linux WebKitGTK / AppIndicator prerequisites via pkg-config
if command -v pkg-config >/dev/null 2>&1; then
  MISSING=()
  pkg-config --exists webkit2gtk-4.1 || MISSING+=("libwebkit2gtk-4.1-dev")
  pkg-config --exists gtk+-3.0 || MISSING+=("libgtk-3-dev")
  if [ ${#MISSING[@]} -gt 0 ]; then
    echo "ERROR: Missing Linux system libraries: ${MISSING[*]}" >&2
    echo "Install them (e.g. sudo apt-get install -y ${MISSING[*]} libayatana-appindicator3-dev librsvg2-dev)" >&2
    exit 1
  fi
fi

cd "${DESKTOP_DIR}"

if [ ! -d "node_modules" ]; then
  echo "==> Installing frontend dependencies..."
  npm install
fi

echo "==> Building frontend + Tauri Linux bundles (deb, appimage)..."
npx tauri build --bundles deb,appimage

echo "==> Build complete! Outputs in:"
ls -lh "${DESKTOP_DIR}/src-tauri/target/release/bundle/deb/"* \
       "${DESKTOP_DIR}/src-tauri/target/release/bundle/appimage/"* 2>/dev/null || true
