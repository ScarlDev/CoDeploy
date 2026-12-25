use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{self as gtk};

use crate::model::ProjectConfig;
use crate::pty_manager::{ProcessManager, ServiceKey, ServiceStatus};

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
    last_rendered_key: Rc<RefCell<Option<ServiceKey>>>,
    last_rendered_revision: Rc<RefCell<u64>>,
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
        let last_rendered_key: Rc<RefCell<Option<ServiceKey>>> = Rc::new(RefCell::new(None));
        let last_rendered_revision = Rc::new(RefCell::new(u64::MAX));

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
            let last_rev = last_rendered_revision.clone();
            let buf = buffer.clone();
            clear_btn.connect_clicked(move |_| {
                if let Some(key) = active_key.borrow().clone() {
                    manager.borrow_mut().clear_logs(&key);
                    *last_rev.borrow_mut() = u64::MAX;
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

        // Mantener referencia al callback para selección de pestañas (se usa en `rebuild_tabs`).
        let _ = on_select_service;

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
            last_rendered_key,
            last_rendered_revision,
        }
    }

    /// Reconstruye las pestañas de servicios del proyecto seleccionado y sincroniza el estado.
    pub fn refresh_tabs_and_controls(
        &self,
        project: Option<&ProjectConfig>,
        selected_service_id: Option<&str>,
        manager: &ProcessManager,
        on_select_service: Rc<dyn Fn(String)>,
    ) {
        while let Some(child) = self.tabs_box.first_child() {
            self.tabs_box.remove(&child);
        }

        let Some(project) = project else {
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
        *self.active_key.borrow_mut() = active_key.clone();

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
            let on_sel = on_select_service.clone();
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
        self.ctrl_c_btn.set_visible(active_status.is_active());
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

    /// Actualiza el contenido del `TextBuffer` solo si cambió la pestaña o llegaron logs nuevos.
    pub fn render_logs(&self, manager: &ProcessManager) {
        let current_key = self.active_key.borrow().clone();
        let current_rev = current_key
            .as_ref()
            .and_then(|k| manager.runtime(k))
            .map(|rt| rt.log_revision)
            .unwrap_or(0);

        let same_key = *self.last_rendered_key.borrow() == current_key;
        let same_rev = *self.last_rendered_revision.borrow() == current_rev;
        if same_key && same_rev {
            return;
        }

        *self.last_rendered_key.borrow_mut() = current_key.clone();
        *self.last_rendered_revision.borrow_mut() = current_rev;

        self.buffer.set_text("");

        let Some(key) = current_key else {
            let mut end = self.buffer.end_iter();
            self.buffer.insert_with_tags_by_name(
                &mut end,
                "Selecciona un proyecto para ver la salida de sus terminales.",
                &["ansi_dim"],
            );
            return;
        };

        let Some(rt) = manager.runtime(&key) else {
            let mut end = self.buffer.end_iter();
            self.buffer.insert_with_tags_by_name(
                &mut end,
                "❯ Terminal detenida. Pulsa ▶ Iniciar para lanzar el proceso y ver los logs en vivo.",
                &["ansi_dim"],
            );
            return;
        };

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

fn insert_ansi_line(buffer: &gtk::TextBuffer, iter: &mut gtk::TextIter, line: &str) {
    if line.starts_with("[CoDeploy ERROR]") {
        buffer.insert_with_tags_by_name(iter, line, &["ansi_err"]);
        return;
    }
    if line.starts_with("[CoDeploy]") {
        buffer.insert_with_tags_by_name(iter, line, &["ansi_sys"]);
        return;
    }

    let mut current_tag = "ansi_default";
    let mut segment = String::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            if !segment.is_empty() {
                buffer.insert_with_tags_by_name(iter, &segment, &[current_tag]);
                segment.clear();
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
                        continue;
                    }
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
                    i += 2;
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
        buffer.insert_with_tags_by_name(iter, &segment, &[current_tag]);
    }
}

fn apply_sgr_tag<'a>(params: &str, mut current: &'a str) -> &'a str {
    if params.is_empty() {
        return "ansi_default";
    }
    for part in params.split(';') {
        current = match part.parse::<u16>().unwrap_or(0) {
            0 | 39 => "ansi_default",
            30 => "ansi_30",
            31 => "ansi_31",
            32 => "ansi_32",
            33 => "ansi_33",
            34 => "ansi_34",
            35 => "ansi_35",
            36 => "ansi_36",
            37 => "ansi_37",
            90 => "ansi_90",
            91 => "ansi_91",
            92 => "ansi_92",
            93 => "ansi_93",
            94 => "ansi_94",
            95 => "ansi_95",
            96 => "ansi_96",
            97 => "ansi_97",
            _ => current,
        };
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
                    i += 2;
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
