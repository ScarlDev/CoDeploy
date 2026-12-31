#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

APP_ID="dev.codeploy.CoDeploy"
BIN_NAME="codeploy"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
APPS_DIR="$PREFIX/share/applications"
ICONS_DIR="$PREFIX/share/icons/hicolor/scalable/apps"

SKIP_BUILD=false
if [[ "${1:-}" == "--skip-build" ]]; then
    SKIP_BUILD=true
fi

print_missing_deps_help() {
    echo ""
    echo "Instala las dependencias según tu distribución:"
    echo "  • Arch Linux:     sudo pacman -S --needed base-devel pkgconf gtk4 libadwaita"
    echo "  • Fedora:         sudo dnf install -y gcc pkgconf-pkg-config gtk4-devel libadwaita-devel"
    echo "  • Debian/Ubuntu:  sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev"
    echo ""
}

if [[ "$SKIP_BUILD" == false ]]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "Error: no se encontró 'cargo'. Instala Rust desde https://rustup.rs" >&2
        exit 1
    fi

    if ! command -v pkg-config >/dev/null 2>&1 || ! pkg-config --exists "gtk4 >= 4.12" "libadwaita-1 >= 1.5"; then
        echo "Error: faltan las cabeceras de desarrollo de GTK4 (>= 4.12) o Libadwaita (>= 1.5)." >&2
        print_missing_deps_help >&2
        exit 1
    fi

    echo "==> Compilando CoDeploy en modo optimizado (--release)..."
    cargo build --release
fi

if [[ ! -x "target/release/$BIN_NAME" ]]; then
    echo "Error: no existe target/release/$BIN_NAME. Ejecuta ./install.sh sin --skip-build." >&2
    exit 1
fi

echo "==> Instalando binario, ícono y lanzador XDG en $PREFIX..."
mkdir -p "$BIN_DIR" "$APPS_DIR" "$ICONS_DIR"

install -m 755 "target/release/$BIN_NAME" "$BIN_DIR/$BIN_NAME"

if [[ -f "assets/$APP_ID.svg" ]]; then
    install -m 644 "assets/$APP_ID.svg" "$ICONS_DIR/$APP_ID.svg"
fi

cat > "$APPS_DIR/$APP_ID.desktop" <<EOF
[Desktop Entry]
Name=CoDeploy
GenericName=Local Project Launcher
Comment=Gestor ultraligero de proyectos locales y múltiples terminales
Exec="$BIN_DIR/$BIN_NAME"
Icon=$APP_ID
Terminal=false
Type=Application
Categories=Development;Utility;
Keywords=dev;terminal;ssh;projects;launcher;xampp;
StartupNotify=true
StartupWMClass=$APP_ID
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo ""
echo "✔ CoDeploy instalado correctamente:"
echo "  • Binario:  $BIN_DIR/$BIN_NAME"
echo "  • Ícono:    $ICONS_DIR/$APP_ID.svg"
echo "  • Lanzador: $APPS_DIR/$APP_ID.desktop"
echo ""
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
    echo "Nota: añade '$BIN_DIR' a tu PATH para poder ejecutar 'codeploy' desde cualquier terminal."
fi
