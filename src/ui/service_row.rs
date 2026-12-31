use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{self as gtk};

use crate::model::{ServiceConfig, is_allowed_web_url};
use crate::pty_manager::{ProcessManager, ServiceKey};
use crate::ui::console::{status_dot_css_class, status_pill_info};
use crate::ui::theme;

#[derive(Clone)]
pub struct ServiceRowCallbacks {
    pub on_select_service: Rc<dyn Fn(String)>,
    pub on_select_and_refresh: Rc<dyn Fn(String)>,
    pub on_refresh: Rc<dyn Fn()>,
    pub on_notify: Rc<dyn Fn(&str)>,
}

pub fn build_service_row(
    project_id: &str,
    service: &ServiceConfig,
    selected_service_id: Option<&str>,
    manager: Rc<RefCell<ProcessManager>>,
    callbacks: ServiceRowCallbacks,
) -> (gtk::ListBoxRow, gtk::Button) {
    let ServiceRowCallbacks {
        on_select_service,
        on_select_and_refresh,
        on_refresh,
        on_notify,
    } = callbacks;
    let key = ServiceKey::new(project_id, &service.id);
    let status = manager.borrow().status(&key);
    let is_active = status.is_active();
    let (pill_css, pill_text) = status_pill_info(&status);
    let is_selected_console = selected_service_id == Some(service.id.as_str());

    let row = gtk::ListBoxRow::builder().activatable(false).build();

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    outer.set_margin_start(14);
    outer.set_margin_end(14);

    // Fila superior: punto de estado + nombre + píldoras + botones nativos.
    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);

    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.set_valign(gtk::Align::Center);
    dot.add_css_class("status-dot");
    dot.add_css_class(status_dot_css_class(&status));
    top_row.append(&dot);

    let title_label = gtk::Label::builder()
        .label(&service.name)
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    top_row.append(&title_label);

    let status_pill = gtk::Label::builder()
        .label(&pill_text)
        .valign(gtk::Align::Center)
        .css_classes(["status-pill", pill_css])
        .build();
    top_row.append(&status_pill);

    if service.delay_ms > 0 {
        let delay_pill = gtk::Label::builder()
            .label(format!("+{}ms", service.delay_ms))
            .valign(gtk::Align::Center)
            .css_classes(["meta-pill", "meta-pill-accent"])
            .build();
        top_row.append(&delay_pill);
    }

    if let Some(port) = service.wait_for_port {
        let port_pill = gtk::Label::builder()
            .label(format!("espera :{port}"))
            .tooltip_text(format!(
                "Al iniciar el proyecto completo, espera a que el puerto local {port} esté abierto"
            ))
            .valign(gtk::Align::Center)
            .css_classes(["meta-pill", "meta-pill-accent"])
            .build();
        top_row.append(&port_pill);
    }

    if !service.env.is_empty() {
        let env_pill = gtk::Label::builder()
            .label(format!("ENV {}", service.env.len()))
            .valign(gtk::Align::Center)
            .css_classes(["meta-pill"])
            .build();
        top_row.append(&env_pill);
    }

    if !service.auto_start {
        let manual_pill = gtk::Label::builder()
            .label("manual")
            .valign(gtk::Align::Center)
            .css_classes(["meta-pill"])
            .build();
        top_row.append(&manual_pill);
    }

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    top_row.append(&spacer);

    // Acciones del servicio (con íconos simbólicos nativos de GNOME).
    if is_active {
        let stop_btn = gtk::Button::builder()
            .icon_name("media-playback-stop-symbolic")
            .tooltip_text("Detener servicio")
            .css_classes(["destructive-action", "circular"])
            .build();
        {
            let mgr = manager.clone();
            let k = key.clone();
            let refresh = on_refresh.clone();
            stop_btn.connect_clicked(move |_| {
                mgr.borrow_mut().stop_service(&k);
                refresh();
            });
        }

        let restart_btn = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Reiniciar servicio")
            .css_classes(["circular"])
            .build();
        {
            let mgr = manager.clone();
            let pid = project_id.to_string();
            let svc = service.clone();
            let sel_refresh = on_select_and_refresh.clone();
            restart_btn.connect_clicked(move |_| {
                mgr.borrow_mut().restart_service(&pid, &svc);
                sel_refresh(svc.id.clone());
            });
        }

        top_row.append(&stop_btn);
        top_row.append(&restart_btn);
    } else {
        let start_btn = gtk::Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text("Iniciar servicio")
            .css_classes(["suggested-action", "circular"])
            .build();
        {
            let mgr = manager.clone();
            let pid = project_id.to_string();
            let svc = service.clone();
            let sel_refresh = on_select_and_refresh.clone();
            start_btn.connect_clicked(move |_| {
                mgr.borrow_mut().start_service(&pid, &svc);
                sel_refresh(svc.id.clone());
            });
        }
        top_row.append(&start_btn);
    }

    if let Some(url) = &service.url
        && !url.trim().is_empty()
    {
        let open_btn = gtk::Button::builder()
            .icon_name("external-link-symbolic")
            .tooltip_text(format!("Abrir {url}"))
            .css_classes(["flat", "circular"])
            .build();
        let url_clone = url.clone();
        let notify = on_notify.clone();
        open_btn.connect_clicked(move |_| {
            if !is_allowed_web_url(&url_clone) {
                notify("URL bloqueada: solo se permiten enlaces http:// o https://.");
                return;
            }
            if let Err(err) = open::that_detached(&url_clone) {
                notify(&format!("No se pudo abrir {url_clone}: {err}"));
            }
        });
        top_row.append(&open_btn);
    }

    let console_btn = gtk::Button::builder()
        .icon_name("utilities-terminal-symbolic")
        .tooltip_text("Ver consola de esta terminal")
        .css_classes(if is_selected_console {
            vec!["circular"]
        } else {
            vec!["flat", "circular"]
        })
        .build();
    {
        let sid = service.id.clone();
        let sel = on_select_service.clone();
        console_btn.connect_clicked(move |_| sel(sid.clone()));
    }
    top_row.append(&console_btn);

    outer.append(&top_row);

    // Chip de comando estilo terminal + botón rápido de copia.
    let cmd_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    cmd_box.add_css_class("cmd-chip");

    let prompt_lbl = gtk::Label::builder()
        .label("$")
        .css_classes(["accent", "monospace"])
        .build();
    let cmd_lbl = gtk::Label::builder()
        .label(&service.command)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .selectable(true)
        .build();
    let copy_cmd_btn = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copiar comando")
        .css_classes(["flat"])
        .build();
    {
        let cmd_text = service.command.clone();
        let notify = on_notify.clone();
        copy_cmd_btn.connect_clicked(move |btn| {
            btn.clipboard().set_text(&cmd_text);
            notify("Comando copiado.");
        });
    }
    cmd_box.append(&prompt_lbl);
    cmd_box.append(&cmd_lbl);
    cmd_box.append(&copy_cmd_btn);
    outer.append(&cmd_box);

    // Ruta acortada + URL opcional.
    let meta_line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let cwd_lbl = gtk::Label::builder()
        .label(theme::shorten_home_path(&service.cwd))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .css_classes(["dim-label", "caption", "monospace"])
        .build();
    meta_line.append(&cwd_lbl);

    if let Some(url) = &service.url
        && !url.trim().is_empty()
    {
        let url_lbl = gtk::Label::builder()
            .label(url)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["accent", "caption", "monospace"])
            .build();
        meta_line.append(&url_lbl);
    }
    outer.append(&meta_line);

    row.set_child(Some(&outer));
    (row, console_btn)
}
