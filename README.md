# ⚡ CoDeploy

Gestor ultraligero de escritorio estilo XAMPP construido 100% en **Rust** con interfaz oscura nativa (**GTK4 + Libadwaita Dark**) y motor de terminales reales (`portable-pty`) para desplegar y supervisar tus proyectos locales en **Linux** sin abrir múltiples terminales manualmente.

## Compatibilidad Linux

Compatible con cualquier entorno de escritorio (**GNOME, KDE Plasma, XFCE, Cinnamon, Hyprland, Sway, i3**, Wayland y X11) y las principales distribuciones:

- **Arch Linux** (y derivadas: EndeavourOS, CachyOS, Manjaro)
- **Fedora** (Workstation, KDE Spin, Sway Spin, etc.)
- **Debian 13+ / Ubuntu 24.04 LTS+** (y derivadas: Pop!_OS, Linux Mint)

> Usa GTK4 (`>= 4.12`), Libadwaita (`>= 1.5`), rutas estándar XDG (`~/.config`, `~/.local/bin`, `hicolor` icons) y el selector de carpetas nativo vía `gtk::FileDialog` / `xdg-desktop-portal`.

## Características

- **Interfaz oscura moderna y nativa (Adwaita Dark):** panel dividido con buscador, tarjetas de servicios limpias, diálogos nativos, notificaciones *toast* y un binario optimizado de apenas **~1.1 MB**.
- **Proyectos con múltiples terminales (servicios):** agrupa varios comandos dentro de un mismo proyecto (por ejemplo, túnel SSH + backend) y arráncalos con un clic.
- **Espera inteligente por puerto TCP (`wait_for_port`) y retardo (`delay_ms`):** haz que tu backend espere automáticamente a que el túnel SSH abra un puerto local (ej. `5433`) antes de iniciar.
- **Consola PTY integrada en vivo:** colores ANSI reales, pestañas por servicio, auto-scroll, `Ctrl+C`, copiar logs y entrada interactiva con modo **candado (SSH)** para ocultar contraseñas.
- **Editor visual + `projects.toml`:** crea, edita, reordena y elimina proyectos y terminales desde la app o editando `~/.config/codeploy/projects.toml` directamente.
- **Apagado limpio:** termina el grupo completo de procesos (`PGID`) al detener un servicio o cerrar la ventana para evitar puertos ocupados o túneles huérfanos.

## Requisitos de compilación

- Rust (`rustup` / `cargo`, edición 2024) y compilador C (`gcc`).
- Librerías de desarrollo **GTK4 (>= 4.12)** y **Libadwaita (>= 1.5)**:
  - **Arch Linux:** `sudo pacman -S --needed base-devel pkgconf gtk4 libadwaita`
  - **Fedora:** `sudo dnf install -y gcc pkgconf-pkg-config gtk4-devel libadwaita-devel`
  - **Debian / Ubuntu:** `sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev`

## Instalación rápida (cualquier escritorio Linux)

```bash
git clone <URL_DEL_REPOSITORIO>
cd CoDeploy
./install.sh
```

`install.sh` compila el binario `--release` e instala automáticamente:
- `~/.local/bin/codeploy`
- `~/.local/share/icons/hicolor/scalable/apps/dev.codeploy.CoDeploy.svg`
- `~/.local/share/applications/dev.codeploy.CoDeploy.desktop`

Para desinstalar (conservando tu `projects.toml`):

```bash
./uninstall.sh
```

## Desarrollo y pruebas

```bash
# Ejecutar en modo desarrollo
cargo run

# Correr pruebas unitarias
cargo test

# Linter estricto
cargo clippy --all-targets -- -D warnings
```

## Ejemplo de configuración (`~/.config/codeploy/projects.toml`)

```toml
[[projects]]
id = "mi-backend"
name = "Mi Backend"
description = "Túnel SSH + API local"

[[projects.services]]
id = "ssh-tunnel"
name = "Túnel SSH"
cwd = "/home/usuario/proyectos/mi-backend"
command = "ssh -N -L 5433:localhost:5432 usuario@servidor"
delay_ms = 0
auto_start = true

[[projects.services]]
id = "api"
name = "API Backend"
cwd = "/home/usuario/proyectos/mi-backend"
command = "npm run dev"
delay_ms = 0
wait_for_port = 5433
auto_start = true
url = "http://localhost:8000"
```

## Arquitectura

- `src/model.rs` — Modelo de datos (`AppConfig`, `ProjectConfig`, `ServiceConfig`) y normalización de IDs.
- `src/config.rs` — Carga y guardado de `~/.config/codeploy/projects.toml`.
- `src/pty_manager.rs` — Motor de procesos con `portable-pty`, espera TCP (`wait_for_port`), lectura por canales y apagado `PGID`.
- `src/ui/theme.rs` — Activación de Adwaita Dark y CSS multi-distro para consola, chips y puntos de estado.
- `src/ui/console.rs` — Consola integrada con `gtk::TextView`, colores ANSI, pestañas y entrada interactiva PTY.
- `src/ui/editor.rs` — Diálogo `adw::Dialog` para crear/editar proyectos y terminales con `gtk::FileDialog`.
- `src/ui/mod.rs` — Ventana principal `adw::ApplicationWindow` + `adw::NavigationSplitView`.

## Licencia

Distribuido bajo la licencia [MIT](LICENSE).
