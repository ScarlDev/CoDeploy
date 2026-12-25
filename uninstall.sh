#!/usr/bin/env bash
set -euo pipefail

APP_ID="dev.codeploy.CoDeploy"
BIN_NAME="codeploy"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
APPS_DIR="$PREFIX/share/applications"
ICONS_DIR="$PREFIX/share/icons/hicolor/scalable/apps"

rm -f "$BIN_DIR/$BIN_NAME"
rm -f "$APPS_DIR/$APP_ID.desktop"
rm -f "$ICONS_DIR/$APP_ID.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "✔ CoDeploy desinstalado de $PREFIX."
echo "  Tu configuración en ~/.config/codeploy/projects.toml se ha conservado."
