use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{self as gtk};

use crate::model::ProjectConfig;
use crate::pty_manager::{ProcessManager, ServiceKey, ServiceStatus};

const MAX_RENDERED_LINES: i32 = 3_000;

struct RenderState {
    key: Option<ServiceKey>,
    revision: u64,
    reset_version: u64,
    committed_lines: u64,
    has_content: bool,
    had_pending: bool,
    last_pty_applied: Option<(ServiceKey, Option<u32>, u16, u16)>,
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            key: None,
            revision: u64::MAX,
            reset_version: u64::MAX,
            committed_lines: 0,
            has_content: false,
            had_pending: false,
            last_pty_applied: None,
        }
    }
}

#[derive(Clone)]
pub struct ConsolePanel {
    pub root: gtk::Box,
    tabs_box: gtk::Box,
    ctrl_c_btn: gtk::Button,
    auto_scroll_btn: gtk::ToggleButton,
    text_view: gtk::TextView,
    buffer: gtk::TextBuffer,
    end_mark: gtk::TextMark,
    input_entry: gtk::Entry,
    send_btn: gtk::Button,
    mask_btn: gtk::ToggleButton,
    active_key: Rc<RefCell<Option<ServiceKey>>>,
    render_state: Rc<RefCell<RenderState>>,
    on_select_service: Rc<dyn Fn(String)>,
}

impl ConsolePanel {
    pub fn new(
        manager: Rc<RefCell<ProcessManager>>,
        on_notify: Rc<dyn Fn(&str)>,
        on_select_service: Rc<dyn Fn(String)>,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("codeploy-console-surface");
        root.set_margin_top(0);
        root.set_margin_bottom(0);

        let inner = gtk::Box::new(gtk::Orientation::Vertical, 8);
        inner.set_margin_top(10);
        inner.set_margin_bottom(10);
        inner.set_margin_start(14);
        inner.set_margin_end(14);
        inner.set_vexpand(true);
        root.append(&inner);

        // Barra superior: pestañas de servicios + botones nativos GNOME.
        let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let tabs_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .build();
        let tabs_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tabs_scroll.set_child(Some(&tabs_box));
        top_bar.append(&tabs_scroll);

        let auto_scroll_btn = gtk::ToggleButton::builder()
            .icon_name("go-bottom-symbolic")
            .tooltip_text("Auto-scroll al final")
            .active(true)
            .css_classes(["flat"])
            .build();

        let copy_btn = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copiar logs")
            .css_classes(["flat"])
            .build();

        let clear_btn = gtk::Button::builder()
            .icon_name("edit-clear-all-symbolic")
            .tooltip_text("Limpiar consola")
            .css_classes(["flat"])
            .build();

        let ctrl_c_btn = gtk::Button::builder()
            .label("Ctrl+C")
            .tooltip_text("Enviar señal de interrupción (Ctrl+C)")
            .css_classes(["flat"])
            .visible(false)
            .build();

        top_bar.append(&ctrl_c_btn);
        top_bar.append(&auto_scroll_btn);
        top_bar.append(&copy_btn);
        top_bar.append(&clear_btn);
        inner.append(&top_bar);

        // TextView oscuro con tabla de etiquetas ANSI.
        let tag_table = build_ansi_tag_table();
        let buffer = gtk::TextBuffer::new(Some(&tag_table));
        let end_iter = buffer.end_iter();
        let end_mark = buffer.create_mark(Some("console_end"), &end_iter, false);

        let text_view = gtk::TextView::builder()
            .buffer(&buffer)
            .editable(false)
            .cursor_visible(false)
            .monospace(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .left_margin(12)
            .right_margin(12)
            .top_margin(10)
            .bottom_margin(10)
            .css_classes(["codeploy-terminal"])
            .build();

        let console_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .min_content_height(130)
            .css_classes(["codeploy-terminal-frame"])
            .child(&text_view)
            .build();
        inner.append(&console_scroll);

        // Barra inferior de entrada interactiva PTY (con modo contraseña SSH).
        let input_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        let input_entry = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text("Inicia el servicio para enviar entrada interactiva...")
            .sensitive(false)
            .build();

        let mask_btn = gtk::ToggleButton::builder()
            .icon_name("channel-secure-symbolic")
            .tooltip_text("Ocultar texto (ideal para contraseñas SSH)")
            .css_classes(["flat"])
            .build();

        let send_btn = gtk::Button::builder()
            .label("Enviar")
            .css_classes(["suggested-action"])
            .sensitive(false)
            .build();

        input_bar.append(&input_entry);
        input_bar.append(&mask_btn);
        input_bar.append(&send_btn);
        inner.append(&input_bar);

        let active_key: Rc<RefCell<Option<ServiceKey>>> = Rc::new(RefCell::new(None));
        let render_state = Rc::new(RefCell::new(RenderState::default()));

        // Conectar modo contraseña SSH.
        {
            let entry = input_entry.clone();
            mask_btn.connect_toggled(move |btn| {
                entry.set_visibility(!btn.is_active());
            });
        }

        // Enviar texto al PTY (botón o tecla Enter).
        let send_payload = {
            let manager = manager.clone();
            let active_key = active_key.clone();
            let entry = input_entry.clone();
            let notify = on_notify.clone();
            Rc::new(move || {
                let Some(key) = active_key.borrow().clone() else {
                    return;
                };
                let text = entry.text();
                let payload = format!("{text}\n");
                match manager.borrow().send_input(&key, &payload) {
                    Ok(()) => entry.set_text(""),
                    Err(err) => notify(&err),
                }
            })
        };

        {
            let send = send_payload.clone();
            send_btn.connect_clicked(move |_| send());
        }
        {
            let send = send_payload.clone();
            input_entry.connect_activate(move |_| send());
        }

        // Ctrl+C
        {
            let manager = manager.clone();
            let active_key = active_key.clone();
            let notify = on_notify.clone();
            ctrl_c_btn.connect_clicked(move |_| {
                if let Some(key) = active_key.borrow().clone()
                    && let Err(err) = manager.borrow().send_ctrl_c(&key)
                {
                    notify(&err);
                }
            });
        }

        // Limpiar consola
        {
            let manager = manager.clone();
            let active_key = active_key.clone();
            let rstate = render_state.clone();
            let buf = buffer.clone();
            clear_btn.connect_clicked(move |_| {
                if let Some(key) = active_key.borrow().clone() {
                    manager.borrow_mut().clear_logs(&key);
                    let mut rs = rstate.borrow_mut();
                    rs.revision = u64::MAX;
                    rs.has_content = false;
                    rs.had_pending = false;
                    buf.set_text("");
                }
            });
        }

        // Copiar logs limpios al portapapeles
        {
            let manager = manager.clone();
            let active_key = active_key.clone();
            let notify = on_notify.clone();
            let tv = text_view.clone();
            copy_btn.connect_clicked(move |_| {
                if let Some(key) = active_key.borrow().clone()
                    && let Some(rt) = manager.borrow().runtime(&key)
                {
                    let plain: String = rt
                        .visible_lines()
                        .map(strip_ansi_codes)
                        .collect::<Vec<_>>()
                        .join("\n");
                    tv.clipboard().set_text(&plain);
                    notify("Logs copiados al portapapeles.");
                }
            });
        }

        Self {
            root,
            tabs_box,
            ctrl_c_btn,
            auto_scroll_btn,
            text_view,
            buffer,
            end_mark,
            input_entry,
            send_btn,
            mask_btn,
            active_key,
            render_state,
            on_select_service,
        }
    }

    /// Reconstruye las pestañas de servicios del proyecto seleccionado y sincroniza el estado.
    pub fn refresh_tabs_and_controls(
        &self,
        project: Option<&ProjectConfig>,
        selected_service_id: Option<&str>,
        manager: &ProcessManager,
    ) {
        while let Some(child) = self.tabs_box.first_child() {
            self.tabs_box.remove(&child);
        }

        let Some(project) = project else {
            if self.active_key.borrow().is_some() {
                self.input_entry.set_text("");
            }
            *self.active_key.borrow_mut() = None;
            self.ctrl_c_btn.set_visible(false);
            self.input_entry.set_sensitive(false);
            self.send_btn.set_sensitive(false);
            self.render_logs(manager);
            return;
        };

        let resolved_service_id = selected_service_id
            .filter(|id| project.services.iter().any(|s| s.id == *id))
            .map(str::to_string)
            .or_else(|| project.services.first().map(|s| s.id.clone()));

        let active_key = resolved_service_id
            .as_ref()
            .map(|sid| ServiceKey::new(&project.id, sid));
        let key_changed = *self.active_key.borrow() != active_key;
        *self.active_key.borrow_mut() = active_key.clone();
        if key_changed {
            self.input_entry.set_text("");
        }

        for service in &project.services {
            let key = ServiceKey::new(&project.id, &service.id);
            let status = manager.status(&key);
            let is_selected = resolved_service_id.as_deref() == Some(service.id.as_str());

            let tab_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.set_valign(gtk::Align::Center);
            dot.add_css_class("status-dot");
            dot.add_css_class(status_dot_css_class(&status));

            let label = gtk::Label::new(Some(&service.name));
            tab_content.append(&dot);
            tab_content.append(&label);

            let btn = gtk::ToggleButton::builder()
                .active(is_selected)
                .child(&tab_content)
                .css_classes(["flat", "console-tab"])
                .build();

            let sid = service.id.clone();
            let on_sel = self.on_select_service.clone();
            btn.connect_clicked(move |b| {
                if b.is_active() {
                    on_sel(sid.clone());
                } else {
                    b.set_active(true);
                }
            });

            self.tabs_box.append(&btn);
        }

        let active_status = active_key
            .as_ref()
            .map(|k| manager.status(k))
            .unwrap_or(ServiceStatus::Stopped);

        let is_running = matches!(active_status, ServiceStatus::Running { .. });
        self.ctrl_c_btn.set_visible(is_running);
        self.input_entry.set_sensitive(is_running);
        self.send_btn.set_sensitive(is_running);
        self.input_entry.set_placeholder_text(Some(if is_running {
            "Escribir en la terminal (o contraseña SSH si activas el candado) y pulsar Enter..."
        } else {
            "Inicia el servicio para habilitar la entrada interactiva..."
        }));
        self.input_entry.set_visibility(!self.mask_btn.is_active());

        self.render_logs(manager);
    }

    /// Sincroniza el tamaño del PTY activo con las dimensiones actuales del `TextView`
    /// utilizando las métricas reales de la fuente Pango (respetando escalado de texto GNOME).
    pub fn sync_pty_size(&self, manager: &ProcessManager) {
        let Some(key) = self.active_key.borrow().clone() else {
            return;
        };
        let ServiceStatus::Running { pid } = manager.status(&key) else {
            return;
        };
        let width = self.text_view.width();
        let height = self.text_view.height();
        if width <= 40 || height <= 40 {
            return;
        }

        let metrics = self.text_view.pango_context().metrics(None, None);
        let pango_scale = gtk::pango::SCALE as f64;
        let char_w = (metrics.approximate_char_width() as f64 / pango_scale).max(4.0);
        let line_h = ((metrics.ascent() + metrics.descent()) as f64 / pango_scale).max(10.0);
        let cell_w = if char_w.is_finite() { char_w } else { 7.8 };
        let cell_h = if line_h.is_finite() { line_h } else { 18.0 };

        let inner_w =
            (width - self.text_view.left_margin() - self.text_view.right_margin()).max(80);
        let inner_h =
            (height - self.text_view.top_margin() - self.text_view.bottom_margin()).max(60);
        let cols = (((inner_w as f64) / cell_w).floor() as u16).max(20);
        let rows = (((inner_h as f64) / cell_h).floor() as u16).max(5);
        let target = (key.clone(), pid, cols, rows);

        if self.render_state.borrow().last_pty_applied.as_ref() != Some(&target)
            && manager.resize_pty(&key, cols, rows)
        {
            self.render_state.borrow_mut().last_pty_applied = Some(target);
        }
    }

    /// Actualiza el contenido del `TextBuffer` de forma incremental cuando solo llegan nuevas
    /// líneas para la misma pestaña, preservando la selección de texto del usuario.
    pub fn render_logs(&self, manager: &ProcessManager) {
        self.sync_pty_size(manager);

        let current_key = self.active_key.borrow().clone();
        let runtime = current_key.as_ref().and_then(|k| manager.runtime(k));
        let current_rev = runtime.map(|rt| rt.log_revision).unwrap_or(0);

        {
            let rs = self.render_state.borrow();
            if rs.key == current_key && rs.revision == current_rev {
                return;
            }
        }

        let Some(key) = current_key else {
            self.buffer.set_text("");
            let mut end = self.buffer.end_iter();
            self.buffer.insert_with_tags_by_name(
                &mut end,
                "Selecciona un proyecto para ver la salida de sus terminales.",
                &["ansi_dim"],
            );
            let mut rs = self.render_state.borrow_mut();
            rs.key = None;
            rs.revision = 0;
            rs.has_content = false;
            rs.had_pending = false;
            return;
        };

        let Some(rt) = runtime else {
            self.buffer.set_text("");
            let mut end = self.buffer.end_iter();
            self.buffer.insert_with_tags_by_name(
                &mut end,
                "❯ Terminal detenida. Pulsa ▶ Iniciar para lanzar el proceso y ver los logs en vivo.",
                &["ansi_dim"],
            );
            let mut rs = self.render_state.borrow_mut();
            rs.key = Some(key);
            rs.revision = 0;
            rs.has_content = false;
            rs.had_pending = false;
            return;
        };

        let mut rs = self.render_state.borrow_mut();
        let same_key = rs.key.as_ref() == Some(&key);
        let delta_committed = rt.total_committed_lines.saturating_sub(rs.committed_lines);
        let can_incremental = same_key
            && rs.reset_version == rt.reset_version
            && rs.has_content
            && rt.total_committed_lines >= rs.committed_lines
            && (delta_committed as usize) <= rt.logs.len();

        if can_incremental {
            // Si había una línea parcial previa (ej. prompt o spinner `\r`), la reemplazamos en sitio.
            if rs.had_pending {
                let total_lines = self.buffer.line_count();
                if total_lines <= 1 {
                    self.buffer.set_text("");
                    rs.has_content = false;
                } else if let Some(mut line_start) = self.buffer.iter_at_line(total_lines - 1) {
                    line_start.backward_char(); // incluye el '\n' que precedía a la línea parcial
                    let mut end = self.buffer.end_iter();
                    self.buffer.delete(&mut line_start, &mut end);
                }
            }

            let mut iter = self.buffer.end_iter();
            let skip = rt.logs.len().saturating_sub(delta_committed as usize);
            for line in rt.logs.iter().skip(skip) {
                if rs.has_content {
                    self.buffer.insert(&mut iter, "\n");
                }
                rs.has_content = true;
                insert_ansi_line(&self.buffer, &mut iter, line);
            }

            let pending = rt.pending_line();
            if !pending.is_empty() {
                if rs.has_content {
                    self.buffer.insert(&mut iter, "\n");
                }
                rs.has_content = true;
                insert_ansi_line(&self.buffer, &mut iter, pending);
                rs.had_pending = true;
            } else {
                rs.had_pending = false;
            }

            // Recortar líneas sobrantes por arriba para mantener el buffer acotado.
            let line_count = self.buffer.line_count();
            if line_count > MAX_RENDERED_LINES {
                let excess = line_count - MAX_RENDERED_LINES;
                if let Some(mut cut) = self.buffer.iter_at_line(excess) {
                    let mut start = self.buffer.start_iter();
                    self.buffer.delete(&mut start, &mut cut);
                }
            }
        } else {
            self.buffer.set_text("");
            let mut had_any = false;
            let mut iter = self.buffer.end_iter();
            for line in rt.visible_lines() {
                if had_any {
                    self.buffer.insert(&mut iter, "\n");
                }
                had_any = true;
                insert_ansi_line(&self.buffer, &mut iter, line);
            }

            if !had_any {
                self.buffer.insert_with_tags_by_name(
                    &mut iter,
                    "❯ Sin salida todavía...",
                    &["ansi_dim"],
                );
            }

            rs.has_content = had_any;
            rs.had_pending = !rt.pending_line().is_empty();
            if !same_key {
                rs.last_pty_applied = None;
            }
        }

        rs.key = Some(key);
        rs.revision = current_rev;
        rs.reset_version = rt.reset_version;
        rs.committed_lines = rt.total_committed_lines;
        drop(rs);

        if self.auto_scroll_btn.is_active() {
            let end = self.buffer.end_iter();
            self.buffer.move_mark(&self.end_mark, &end);
            self.text_view
                .scroll_to_mark(&self.end_mark, 0.0, false, 0.0, 1.0);
        }
    }
}

pub fn status_dot_css_class(status: &ServiceStatus) -> &'static str {
    match status {
        ServiceStatus::Stopped => "status-dot-idle",
        ServiceStatus::Starting => "status-dot-starting",
        ServiceStatus::Running { .. } => "status-dot-running",
        ServiceStatus::Exited { code: 0 } => "status-dot-exited",
        ServiceStatus::Exited { .. } | ServiceStatus::Failed(_) => "status-dot-error",
    }
}

pub fn status_pill_info(status: &ServiceStatus) -> (&'static str, String) {
    match status {
        ServiceStatus::Stopped => ("status-pill-idle", "Detenido".into()),
        ServiceStatus::Starting => ("status-pill-starting", "Iniciando...".into()),
        ServiceStatus::Running { pid: Some(pid) } => {
            ("status-pill-running", format!("Activo · PID {pid}"))
        }
        ServiceStatus::Running { pid: None } => ("status-pill-running", "Activo".into()),
        ServiceStatus::Exited { code: 0 } => ("status-pill-exited", "Finalizado (0)".into()),
        ServiceStatus::Exited { code } => ("status-pill-error", format!("Salida ({code})")),
        ServiceStatus::Failed(_) => ("status-pill-error", "Error".into()),
    }
}

fn build_ansi_tag_table() -> gtk::TextTagTable {
    let table = gtk::TextTagTable::new();
    let palette = [
        ("ansi_default", "#f1f5f9"),
        ("ansi_dim", "#77767b"),
        ("ansi_sys", "#dc8add"),
        ("ansi_err", "#ff7b63"),
        ("ansi_30", "#77767b"),
        ("ansi_31", "#f66151"),
        ("ansi_32", "#57e389"),
        ("ansi_33", "#f8e45c"),
        ("ansi_34", "#62a0ea"),
        ("ansi_35", "#dc8add"),
        ("ansi_36", "#93ddc2"),
        ("ansi_37", "#f1f5f9"),
        ("ansi_90", "#9a9996"),
        ("ansi_91", "#ff7b63"),
        ("ansi_92", "#8ff0a4"),
        ("ansi_93", "#f9f06b"),
        ("ansi_94", "#99c1f1"),
        ("ansi_95", "#e2a4e3"),
        ("ansi_96", "#a8e6cf"),
        ("ansi_97", "#ffffff"),
    ];

    for (name, hex) in palette {
        let tag = gtk::TextTag::builder().name(name).foreground(hex).build();
        table.add(&tag);
    }
    table
}

fn skip_unknown_escape(input: &str, esc_idx: usize) -> usize {
    let next_idx = esc_idx + 1;
    let next_len = input[next_idx..].chars().next().map_or(0, char::len_utf8);
    next_idx + next_len
}

fn parse_ansi_segments(line: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut current_tag = "ansi_default";
    let mut segment = String::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            if !segment.is_empty() {
                out.push((current_tag, std::mem::take(&mut segment)));
            }

            match bytes[i + 1] {
                b'[' => {
                    let start = i + 2;
                    let mut end = start;
                    while end < bytes.len() && !(0x40..=0x7E).contains(&bytes[end]) {
                        end += 1;
                    }
                    if end < bytes.len() {
                        if bytes[end] == b'm' {
                            current_tag = apply_sgr_tag(&line[start..end], current_tag);
                        }
                        i = end + 1;
                    } else {
                        // Secuencia CSI incompleta al final de línea: descartar limpiamente.
                        i = bytes.len();
                    }
                    continue;
                }
                b']' => {
                    let mut end = i + 2;
                    while end < bytes.len() {
                        if bytes[end] == 0x07 {
                            end += 1;
                            break;
                        }
                        if bytes[end] == 0x1b && end + 1 < bytes.len() && bytes[end + 1] == b'\\' {
                            end += 2;
                            break;
                        }
                        end += 1;
                    }
                    i = end;
                    continue;
                }
                _ => {
                    i = skip_unknown_escape(line, i);
                    continue;
                }
            }
        }

        if let Some(ch) = line[i..].chars().next() {
            segment.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    if !segment.is_empty() {
        out.push((current_tag, segment));
    }
    out
}

fn insert_ansi_line(buffer: &gtk::TextBuffer, iter: &mut gtk::TextIter, line: &str) {
    if line.starts_with("[CoDeploy ERROR]") {
        buffer.insert_with_tags_by_name(iter, line, &["ansi_err"]);
        return;
    }
    if line.starts_with("[CoDeploy]") {
        buffer.insert_with_tags_by_name(iter, line, &["ansi_sys"]);
        return;
    }

    for (tag, segment) in parse_ansi_segments(line) {
        buffer.insert_with_tags_by_name(iter, &segment, &[tag]);
    }
}

fn apply_sgr_tag<'a>(params: &str, mut current: &'a str) -> &'a str {
    if params.is_empty() {
        return "ansi_default";
    }
    let parts: Vec<Option<u16>> = params
        .split(';')
        .map(|p| {
            if p.is_empty() {
                Some(0)
            } else if p.contains(':') {
                // Subparámetros SGR modernos (ej. `38:5:196`, `38:2::0:120:255`): ignorar sin resetear.
                None
            } else {
                p.parse::<u16>().ok()
            }
        })
        .collect();
    let mut idx = 0usize;
    while idx < parts.len() {
        match parts[idx] {
            // Secuencias extendidas 256-color (`38;5;N`, `48;5;N`) y TrueColor (`38;2;R;G;B`, `48;2;R;G;B`):
            // consumimos sus argumentos para no interpretarlos como códigos estándar o reset.
            Some(38 | 48) => {
                match parts.get(idx + 1).copied().flatten() {
                    Some(5) => idx += 3,
                    Some(2) => idx += 5,
                    _ => idx += 1,
                }
                continue;
            }
            Some(0 | 39) => current = "ansi_default",
            Some(30) => current = "ansi_30",
            Some(31) => current = "ansi_31",
            Some(32) => current = "ansi_32",
            Some(33) => current = "ansi_33",
            Some(34) => current = "ansi_34",
            Some(35) => current = "ansi_35",
            Some(36) => current = "ansi_36",
            Some(37) => current = "ansi_37",
            Some(90) => current = "ansi_90",
            Some(91) => current = "ansi_91",
            Some(92) => current = "ansi_92",
            Some(93) => current = "ansi_93",
            Some(94) => current = "ansi_94",
            Some(95) => current = "ansi_95",
            Some(96) => current = "ansi_96",
            Some(97) => current = "ansi_97",
            _ => {}
        }
        idx += 1;
    }
    current
}

/// Elimina secuencias ANSI para copiar texto limpio al portapapeles.
pub fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    let mut end = i + 2;
                    while end < bytes.len() && !(0x40..=0x7E).contains(&bytes[end]) {
                        end += 1;
                    }
                    i = (end + 1).min(bytes.len());
                    continue;
                }
                b']' => {
                    let mut end = i + 2;
                    while end < bytes.len() {
                        if bytes[end] == 0x07 {
                            end += 1;
                            break;
                        }
                        if bytes[end] == 0x1b && end + 1 < bytes.len() && bytes[end + 1] == b'\\' {
                            end += 2;
                            break;
                        }
                        end += 1;
                    }
                    i = end;
                    continue;
                }
                _ => {
                    i = skip_unknown_escape(input, i);
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_parser_ignores_256_and_truecolor_arguments_cleanly() {
        // 38;5;31 no debe interpretarse como rojo estándar (ansi_31)
        assert_eq!(apply_sgr_tag("38;5;31", "ansi_32"), "ansi_32");
        // 38;2;0;120;255 no debe resetear por el componente R=0
        assert_eq!(apply_sgr_tag("38;2;0;120;255", "ansi_34"), "ansi_34");
        // Tras consumir el bloque extendido, un código posterior sí se aplica
        assert_eq!(
            apply_sgr_tag("38;2;0;120;255;32", "ansi_default"),
            "ansi_32"
        );
        assert_eq!(apply_sgr_tag("0", "ansi_32"), "ansi_default");
        // Subparámetros con `:` (ej. 38:5:196) no deben resetear a default
        assert_eq!(apply_sgr_tag("38:5:196", "ansi_32"), "ansi_32");
        assert_eq!(
            apply_sgr_tag("38:2::0:120:255;33", "ansi_default"),
            "ansi_33"
        );
    }

    #[test]
    fn strip_ansi_removes_csi_and_osc_sequences() {
        let raw = "\x1b[32mOK\x1b[0m \x1b]0;titulo\x07listo";
        assert_eq!(strip_ansi_codes(raw), "OK listo");
    }

    #[test]
    fn ansi_parsers_handle_escape_followed_by_multibyte_utf8_without_panicking() {
        let raw = "inicio\x1bñfin\x1b⚡ok";
        assert_eq!(strip_ansi_codes(raw), "iniciofinok");
        let segments = parse_ansi_segments(raw);
        let text: String = segments.into_iter().map(|(_, s)| s).collect();
        assert_eq!(text, "iniciofinok");
    }
}
