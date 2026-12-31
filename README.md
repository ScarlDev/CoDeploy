# ⚡ CoDeploy

Gestor ultraligero de escritorio estilo XAMPP construido 100% en **Rust** con interfaz oscura nativa (**GTK4 + Libadwaita Dark**) y motor de terminales reales (`portable-pty`) para desplegar y supervisar tus proyectos locales en **Linux** sin abrir múltiples terminales manualmente.

## Compatibilidad Linux

Compatible con cualquier entorno de escritorio (**GNOME, KDE Plasma, XFCE, Cinnamon, Hyprland, Sway, i3**, Wayland y X11) y las principales distribuciones:

- **Arch Linux** (y derivadas: EndeavourOS, CachyOS, Manjaro)
- **Fedora** (Workstation, KDE Spin, Sway Spin, etc.)
- **Debian 13+ / Ubuntu 24.04 LTS+** (y derivadas: Pop!_OS, Linux Mint)

> Usa GTK4 (`>= 4.12`), Libadwaita (`>= 1.5`), rutas estándar XDG (`~/.config`, `~/.local/bin`, `hicolor` icons) y el selector de carpetas nativo vía `gtk::FileDialog` / `xdg-desktop-portal`.

## Características

- **Interfaz oscura moderna y nativa (Adwaita Dark):** panel dividido con buscador, tarjetas de servicios limpias, diálogos nativos, notificaciones *toast* y un binario optimizado de apenas **~1.3 MB**.
- **Proyectos con múltiples terminales (servicios):** agrupa varios comandos dentro de un mismo proyecto (por ejemplo, túnel SSH + backend) y arráncalos con un clic.
- **Espera inteligente por puerto TCP (`wait_for_port`) y retardo (`delay_ms`):** haz que tu backend espere automáticamente a que el túnel SSH abra un puerto local (ej. `5433`) antes de iniciar.
- **Consola PTY integrada en vivo:** colores ANSI estándar (con filtrado limpio de secuencias 256/TrueColor), pestañas por servicio, renderizado incremental que conserva la selección de texto, auto-scroll, `Ctrl+C`, copiar logs y entrada interactiva con modo **candado (SSH)** para ocultar contraseñas.
- **Integración con Agentes IA CLI:** pestaña dedicada para listar, iniciar, continuar y reanudar conversaciones de **OpenCode (`opencode`)** y **Antigravity (`agy`)** directamente en la terminal de tu sistema en la carpeta del proyecto.
- **Editor visual + `projects.toml`:** crea, edita, reordena y elimina proyectos y terminales desde la app (con guardado atómico) o editando `~/.config/codeploy/projects.toml` directamente.
- **Apagado limpio:** termina de forma síncrona el grupo completo de procesos (`PGID`) al cerrar la ventana para evitar puertos ocupados o túneles huérfanos.

## Requisitos de compilación

- Rust (`rustup` / `cargo` >= 1.85, edición 2024) y compilador C (`gcc`).
- Librerías de desarrollo **GTK4 (>= 4.12)** y **Libadwaita (>= 1.5)**:
  - **Arch Linux:** `sudo pacman -S --needed base-devel pkgconf gtk4 libadwaita`
  - **Fedora:** `sudo dnf install -y gcc pkgconf-pkg-config gtk4-devel libadwaita-devel`
  - **Debian / Ubuntu:** `sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev`

## Instalación rápida (cualquier escritorio Linux)

```bash
git clone https://github.com/ScarlDev/CoDeploy.git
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
# Ejecutar en modo desarrollo (soporta --help, --version y --config <ruta>)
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

- `src/main.rs` — Punto de entrada y parseo de argumentos CLI (`--config`, `--help`, `--version`).
- `src/model.rs` — Modelo de datos (`AppConfig`, `ProjectConfig`, `ServiceConfig`), normalización de IDs y validación de URLs.
- `src/config.rs` — Carga y guardado atómico de `~/.config/codeploy/projects.toml`.
- `src/pty_manager.rs` — Motor de procesos con `portable-pty`, espera TCP (`wait_for_port`), decodificación UTF-8 streaming y apagado limpio `PGID`.
- `src/terminal_launcher.rs` — Detección de emuladores de terminal Linux (`$TERMINAL`, `kitty`, `alacritty`, `ghostty`, `wezterm`, `gnome-terminal`, `konsole`, etc.) y lanzamiento seguro.
- `src/agents/` — Registro extensible de agentes CLI (`mod.rs`), adaptador **OpenCode** (`opencode.rs`) y adaptador **Antigravity** (`agy.rs`) con timeouts.
- `src/ui/theme.rs` — Activación de Adwaita Dark y CSS multi-distro para consola, chips y puntos de estado.
- `src/ui/console.rs` — Consola integrada con `gtk::TextView`, renderizado incremental, colores ANSI, pestañas, redimensionado PTY y entrada interactiva.
- `src/ui/sidebar.rs` — Filas de la barra lateral de proyectos con conteo de servicios activos.
- `src/ui/service_row.rs` — Tarjetas de servicios/terminales con controles de inicio/parada/reinicio, chips de comando y enlaces web validados.
- `src/ui/agent_panel.rs` — Vista dedicada de Agente IA con carga diferida y listado de sesiones en segundo plano.
- `src/ui/editor.rs` — Diálogo `adw::Dialog` para crear/editar proyectos y terminales con `gtk::FileDialog`.
- `src/ui/mod.rs` — Ventana principal `adw::ApplicationWindow` + `adw::NavigationSplitView` con instancia única `GApplication`.

## Licencia

Distribuido bajo la licencia [MIT](LICENSE).
