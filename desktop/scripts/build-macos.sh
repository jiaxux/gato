#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

echo "==> Building Gato Desktop for macOS (.app)"
cd "${DESKTOP_DIR}"

if [ ! -d "node_modules" ]; then
  echo "==> Installing frontend dependencies..."
  npm install
fi

echo "==> Building frontend + Tauri macOS .app bundle..."
npx tauri build --bundles app

APP_BUNDLE="${DESKTOP_DIR}/src-tauri/target/release/bundle/macos/Gato.app"
if [ -d "${APP_BUNDLE}" ]; then
  echo "==> Ad-hoc signing ${APP_BUNDLE}..."
  codesign --force --deep --sign - "${APP_BUNDLE}"
  echo "==> Done! Launch with:"
  echo "    open \"${APP_BUNDLE}\""
else
  echo "ERROR: Expected bundle not found at ${APP_BUNDLE}" >&2
  exit 1
fi
