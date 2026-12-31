use gtk4::gdk;
use libadwaita as adw;

const CODEPLOY_CSS: &str = r#"
.codeploy-terminal {
    background-color: #101216;
    color: #f1f5f9;
    font-family: "Adwaita Mono", "JetBrains Mono", "Fira Code", "Source Code Pro", "DejaVu Sans Mono", monospace;
    font-size: 12.5px;
}

.codeploy-terminal text {
    background-color: #101216;
    color: #f1f5f9;
}

.codeploy-terminal-frame {
    background-color: #101216;
    border-radius: 12px;
    border: 1px solid alpha(white, 0.08);
}

.codeploy-console-surface {
    background-color: @headerbar_bg_color;
    border-top: 1px solid alpha(white, 0.08);
}

.status-dot {
    min-width: 9px;
    min-height: 9px;
    border-radius: 999px;
}

.status-dot-running {
    background-color: #57e389;
    box-shadow: 0 0 0 3px alpha(#57e389, 0.22);
}

.status-dot-starting {
    background-color: #f8e45c;
    box-shadow: 0 0 0 3px alpha(#f8e45c, 0.22);
}

.status-dot-exited {
    background-color: #62a0ea;
}

.status-dot-error {
    background-color: #f66151;
    box-shadow: 0 0 0 3px alpha(#f66151, 0.22);
}

.status-dot-idle {
    background-color: alpha(white, 0.28);
}

.status-pill {
    padding: 2px 9px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 700;
}

.status-pill-running {
    background-color: alpha(#57e389, 0.16);
    color: #8ff0a4;
}

.status-pill-starting {
    background-color: alpha(#f8e45c, 0.16);
    color: #f9f06b;
}

.status-pill-exited {
    background-color: alpha(#62a0ea, 0.16);
    color: #99c1f1;
}

.status-pill-error {
    background-color: alpha(#f66151, 0.18);
    color: #ff7b63;
}

.status-pill-idle {
    background-color: alpha(white, 0.07);
    color: alpha(white, 0.65);
}

.meta-pill {
    padding: 2px 7px;
    border-radius: 6px;
    font-family: "Adwaita Mono", "JetBrains Mono", "Fira Code", "Source Code Pro", "DejaVu Sans Mono", monospace;
    font-size: 11px;
    background-color: alpha(white, 0.07);
    color: alpha(white, 0.72);
}

.meta-pill-accent {
    background-color: alpha(@accent_bg_color, 0.2);
    color: @accent_color;
}

.sidebar-counter {
    padding: 2px 8px;
    border-radius: 999px;
    font-family: "Adwaita Mono", "JetBrains Mono", "Fira Code", "Source Code Pro", "DejaVu Sans Mono", monospace;
    font-size: 11px;
    font-weight: 700;
    background-color: alpha(white, 0.08);
    color: alpha(white, 0.7);
}

.sidebar-counter-active {
    background-color: alpha(#57e389, 0.18);
    color: #8ff0a4;
}

.cmd-chip {
    padding: 5px 10px;
    border-radius: 8px;
    background-color: alpha(black, 0.3);
    border: 1px solid alpha(white, 0.06);
    font-family: "Adwaita Mono", "JetBrains Mono", "Fira Code", "Source Code Pro", "DejaVu Sans Mono", monospace;
    font-size: 12px;
}

.console-tab {
    padding: 4px 12px;
    border-radius: 999px;
    min-height: 28px;
}

.console-tab:checked {
    background-color: alpha(@accent_bg_color, 0.24);
    color: @accent_color;
}

.env-textview {
    font-family: "Adwaita Mono", "JetBrains Mono", "Fira Code", "Source Code Pro", "DejaVu Sans Mono", monospace;
    font-size: 12px;
    padding: 8px;
}

.agent-resume-pill {
    font-family: inherit;
    font-weight: 600;
}

.codeploy-switcher-bar {
    background-color: @headerbar_bg_color;
    border-bottom: 1px solid alpha(white, 0.08);
    padding: 4px 12px;
}

.agent-toolbar-surface {
    background-color: alpha(white, 0.03);
    border-bottom: 1px solid alpha(white, 0.08);
}
"#;

/// Activa el esquema oscuro oficial de Libadwaita (Adwaita Dark) y carga estilos sutiles
/// adaptados a GNOME para la consola, chips de comandos e indicadores de estado.
pub fn init_gnome_dark_theme() {
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);

    let provider = gtk4::CssProvider::new();
    provider.load_from_string(CODEPLOY_CSS);

    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Acorta `/home/usuario/...` a `~/...` para mostrar rutas limpias en filas de GNOME.
pub fn shorten_home_path(path: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        return shorten_path_with_home(path, &home);
    }
    path.to_string()
}

fn shorten_path_with_home(path: &str, home: &str) -> String {
    if !home.is_empty()
        && let Some(rest) = path.strip_prefix(home)
    {
        if rest.is_empty() {
            return "~".to_string();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_home_prefix_without_matching_sibling_directories() {
        assert_eq!(shorten_path_with_home("/home/dev", "/home/dev"), "~");
        assert_eq!(
            shorten_path_with_home("/home/dev/Proyectos/CoDeploy", "/home/dev"),
            "~/Proyectos/CoDeploy"
        );
        assert_eq!(
            shorten_path_with_home("/home/dev2/app", "/home/dev"),
            "/home/dev2/app"
        );
        assert_eq!(shorten_path_with_home("/var/log", "/home/dev"), "/var/log");
    }
}
