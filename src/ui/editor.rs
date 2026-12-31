use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk4::{self as gtk, gio};
use libadwaita as adw;

use crate::model::{ProjectConfig, ServiceConfig, is_allowed_web_url};

type RebuildSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type WeakRebuildSlot = Weak<RefCell<Option<Rc<dyn Fn()>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorMode {
    New,
    Edit(String),
}

#[derive(Debug, Clone)]
pub struct ServiceDraft {
    pub id: String,
    pub name: String,
    pub cwd: String,
    pub command: String,
    pub delay_ms_text: String,
    pub wait_for_port_text: String,
    pub auto_start: bool,
    pub url: String,
    pub env_text: String,
}

impl ServiceDraft {
    pub fn empty(default_cwd: String) -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            cwd: default_cwd,
            command: String::new(),
            delay_ms_text: "0".into(),
            wait_for_port_text: String::new(),
            auto_start: true,
            url: String::new(),
            env_text: String::new(),
        }
    }

    pub fn from_config(svc: &ServiceConfig) -> Self {
        let env_text = svc
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");

        Self {
            id: svc.id.clone(),
            name: svc.name.clone(),
            cwd: svc.cwd.clone(),
            command: svc.command.clone(),
            delay_ms_text: svc.delay_ms.to_string(),
            wait_for_port_text: svc.wait_for_port.map(|p| p.to_string()).unwrap_or_default(),
            auto_start: svc.auto_start,
            url: svc.url.clone().unwrap_or_default(),
            env_text,
        }
    }

    pub fn to_config(&self, idx: usize) -> Result<ServiceConfig, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(format!("La terminal #{} necesita un nombre.", idx + 1));
        }

        let cwd = self.cwd.trim();
        if cwd.is_empty() {
            return Err(format!(
                "La terminal '{}' necesita una carpeta de trabajo.",
                name
            ));
        }

        let command = self.command.trim();
        if command.is_empty() {
            return Err(format!(
                "La terminal '{}' necesita un comando a ejecutar.",
                name
            ));
        }

        let delay_str = self.delay_ms_text.trim();
        let delay_ms = if delay_str.is_empty() {
            0
        } else {
            delay_str.parse::<u64>().map_err(|_| {
                format!(
                    "El delay de '{}' debe ser un número entero en milisegundos.",
                    name
                )
            })?
        };

        let wait_str = self.wait_for_port_text.trim();
        let wait_for_port = if wait_str.is_empty() {
            None
        } else {
            let port = wait_str.parse::<u16>().map_err(|_| {
                format!(
                    "El puerto a esperar en '{}' debe estar entre 1 y 65535.",
                    name
                )
            })?;
            if port == 0 {
                return Err(format!(
                    "El puerto a esperar en '{}' debe ser mayor que 0.",
                    name
                ));
            }
            Some(port)
        };

        let url = {
            let trimmed = self.url.trim();
            if trimmed.is_empty() {
                None
            } else if !is_allowed_web_url(trimmed) {
                return Err(format!(
                    "La URL de '{}' debe comenzar con http:// o https:// y ser válida.",
                    name
                ));
            } else {
                Some(trimmed.to_string())
            }
        };

        let env = parse_env_block(&self.env_text, name)?;

        Ok(ServiceConfig {
            id: self.id.clone(),
            name: name.to_string(),
            cwd: cwd.to_string(),
            command: command.to_string(),
            delay_ms,
            wait_for_port,
            auto_start: self.auto_start,
            url,
            env,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ProjectDraft {
    pub project_id: String,
    pub name: String,
    pub description: String,
    pub cwd: String,
    pub services: Vec<ServiceDraft>,
}

impl ProjectDraft {
    pub fn new_project() -> Self {
        let default_dir = std::env::var("HOME").unwrap_or_else(|_| "/home".into());
        Self {
            project_id: String::new(),
            name: String::new(),
            description: String::new(),
            cwd: String::new(),
            services: vec![ServiceDraft::empty(default_dir)],
        }
    }

    pub fn from_config(project: &ProjectConfig) -> Self {
        Self {
            project_id: project.id.clone(),
            name: project.name.clone(),
            description: project.description.clone(),
            cwd: project.cwd.clone().unwrap_or_default(),
            services: project
                .services
                .iter()
                .map(ServiceDraft::from_config)
                .collect(),
        }
    }

    pub fn build_project(&self) -> Result<ProjectConfig, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("El proyecto necesita un nombre.".into());
        }
        if self.services.is_empty() {
            return Err("Agrega al menos una terminal/servicio al proyecto.".into());
        }

        let mut services = Vec::with_capacity(self.services.len());
        for (idx, draft) in self.services.iter().enumerate() {
            services.push(draft.to_config(idx)?);
        }

        let cwd = {
            let trimmed = self.cwd.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };

        Ok(ProjectConfig {
            id: self.project_id.clone(),
            name: name.to_string(),
            description: self.description.trim().to_string(),
            cwd,
            services,
        })
    }
}

/// Presenta el diálogo nativo de Libadwaita (`adw::Dialog`) para crear o editar un proyecto.
pub fn present_project_editor(
    parent: &adw::ApplicationWindow,
    mode: EditorMode,
    initial: ProjectDraft,
    on_save: Rc<dyn Fn(EditorMode, ProjectConfig)>,
) {
    let title = match mode {
        EditorMode::New => "Nuevo proyecto",
        EditorMode::Edit(_) => "Editar proyecto",
    };

    let draft = Rc::new(RefCell::new(initial));

    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(700)
        .content_height(620)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();

    let cancel_btn = gtk::Button::with_label("Cancelar");
    let save_btn = gtk::Button::builder()
        .label("Guardar")
        .css_classes(["suggested-action"])
        .build();

    header.pack_start(&cancel_btn);
    header.pack_end(&save_btn);
    toolbar.add_top_bar(&header);

    let error_banner = adw::Banner::new("");
    error_banner.set_revealed(false);
    toolbar.add_top_bar(&error_banner);

    let content_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content_box.set_margin_top(18);
    content_box.set_margin_bottom(24);
    content_box.set_margin_start(18);
    content_box.set_margin_end(18);

    // Grupo 1: Metadatos del proyecto con filas nativas Adwaita EntryRow.
    let meta_group = adw::PreferencesGroup::builder().title("Proyecto").build();

    let name_row = adw::EntryRow::builder()
        .title("Nombre")
        .text(&draft.borrow().name)
        .build();
    let desc_row = adw::EntryRow::builder()
        .title("Descripción (opcional)")
        .text(&draft.borrow().description)
        .build();
    let project_cwd_row = adw::EntryRow::builder()
        .title("Carpeta raíz del proyecto (opcional, usada por agentes CLI)")
        .text(&draft.borrow().cwd)
        .build();
    let pick_project_cwd_btn = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Elegir carpeta raíz del proyecto")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    {
        let row_ref = project_cwd_row.clone();
        let win = parent.clone();
        pick_project_cwd_btn.connect_clicked(move |_| {
            let file_dialog = gtk::FileDialog::builder()
                .title("Seleccionar carpeta raíz del proyecto")
                .modal(true)
                .build();
            let current = row_ref.text().to_string();
            if Path::new(&current).is_dir() {
                file_dialog.set_initial_folder(Some(&gio::File::for_path(&current)));
            }
            let row_for_cb = row_ref.clone();
            file_dialog.select_folder(Some(&win), None::<&gio::Cancellable>, move |result| {
                if let Ok(folder) = result
                    && let Some(path) = folder.path()
                {
                    row_for_cb.set_text(&path.display().to_string());
                }
            });
        });
    }
    project_cwd_row.add_suffix(&pick_project_cwd_btn);

    {
        let d = draft.clone();
        name_row.connect_changed(move |row| {
            d.borrow_mut().name = row.text().to_string();
        });
    }
    {
        let d = draft.clone();
        desc_row.connect_changed(move |row| {
            d.borrow_mut().description = row.text().to_string();
        });
    }
    {
        let d = draft.clone();
        project_cwd_row.connect_changed(move |row| {
            d.borrow_mut().cwd = row.text().to_string();
        });
    }

    meta_group.add(&name_row);
    meta_group.add(&desc_row);
    meta_group.add(&project_cwd_row);
    content_box.append(&meta_group);

    // Encabezado de terminales con botón + Agregar terminal.
    let services_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let services_title = gtk::Label::builder()
        .label("Terminales / Servicios")
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["heading"])
        .build();
    let add_service_btn = gtk::Button::builder()
        .label("+ Agregar terminal")
        .css_classes(["pill"])
        .build();
    services_header.append(&services_title);
    services_header.append(&add_service_btn);
    content_box.append(&services_header);

    let services_container = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content_box.append(&services_container);

    let clamp = adw::Clamp::builder()
        .maximum_size(680)
        .child(&content_box)
        .build();

    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    toolbar.set_content(Some(&scroll));
    dialog.set_child(Some(&toolbar));

    // Función recursiva para reconstruir las tarjetas de terminales al agregar/quitar/reordenar.
    // Usa referencia `Weak` para evitar ciclos de memoria `Rc` al cerrar el diálogo.
    let rebuild_slot: RebuildSlot = Rc::new(RefCell::new(None));
    let rebuild_fn: Rc<dyn Fn()> = {
        let container = services_container.clone();
        let draft = draft.clone();
        let parent_win = parent.clone();
        let rebuild_slot_weak: WeakRebuildSlot = Rc::downgrade(&rebuild_slot);

        Rc::new(move || {
            while let Some(child) = container.first_child() {
                container.remove(&child);
            }

            let count = draft.borrow().services.len();
            for idx in 0..count {
                let svc = draft.borrow().services[idx].clone();
                let group = adw::PreferencesGroup::builder()
                    .title(format!("Terminal #{}", idx + 1))
                    .build();

                // Botones de orden y eliminar en la cabecera del PreferencesGroup.
                let actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                if idx > 0 {
                    let up_btn = gtk::Button::builder()
                        .icon_name("go-up-symbolic")
                        .tooltip_text("Subir")
                        .css_classes(["flat"])
                        .build();
                    let d = draft.clone();
                    let rs = rebuild_slot_weak.clone();
                    up_btn.connect_clicked(move |_| {
                        d.borrow_mut().services.swap(idx, idx - 1);
                        if let Some(slot) = rs.upgrade()
                            && let Some(f) = slot.borrow().as_ref().cloned()
                        {
                            f();
                        }
                    });
                    actions.append(&up_btn);
                }
                if idx + 1 < count {
                    let down_btn = gtk::Button::builder()
                        .icon_name("go-down-symbolic")
                        .tooltip_text("Bajar")
                        .css_classes(["flat"])
                        .build();
                    let d = draft.clone();
                    let rs = rebuild_slot_weak.clone();
                    down_btn.connect_clicked(move |_| {
                        d.borrow_mut().services.swap(idx, idx + 1);
                        if let Some(slot) = rs.upgrade()
                            && let Some(f) = slot.borrow().as_ref().cloned()
                        {
                            f();
                        }
                    });
                    actions.append(&down_btn);
                }
                if count > 1 {
                    let rm_btn = gtk::Button::builder()
                        .icon_name("user-trash-symbolic")
                        .tooltip_text("Quitar terminal")
                        .css_classes(["flat", "destructive-action"])
                        .build();
                    let d = draft.clone();
                    let rs = rebuild_slot_weak.clone();
                    rm_btn.connect_clicked(move |_| {
                        d.borrow_mut().services.remove(idx);
                        if let Some(slot) = rs.upgrade()
                            && let Some(f) = slot.borrow().as_ref().cloned()
                        {
                            f();
                        }
                    });
                    actions.append(&rm_btn);
                }
                group.set_header_suffix(Some(&actions));

                // Nombre de terminal
                let s_name = adw::EntryRow::builder()
                    .title("Nombre (ej. Túnel SSH / Backend)")
                    .text(&svc.name)
                    .build();
                {
                    let d = draft.clone();
                    s_name.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.name = row.text().to_string();
                        }
                    });
                }
                group.add(&s_name);

                // Carpeta de trabajo + Selector nativo gtk::FileDialog
                let s_cwd = adw::EntryRow::builder()
                    .title("Carpeta de trabajo")
                    .text(&svc.cwd)
                    .build();
                let pick_btn = gtk::Button::builder()
                    .icon_name("folder-open-symbolic")
                    .tooltip_text("Elegir carpeta")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                {
                    let row_ref = s_cwd.clone();
                    let win = parent_win.clone();
                    pick_btn.connect_clicked(move |_| {
                        let file_dialog = gtk::FileDialog::builder()
                            .title("Seleccionar carpeta del servicio")
                            .modal(true)
                            .build();
                        let current = row_ref.text().to_string();
                        if Path::new(&current).is_dir() {
                            file_dialog.set_initial_folder(Some(&gio::File::for_path(&current)));
                        }
                        let row_for_cb = row_ref.clone();
                        file_dialog.select_folder(
                            Some(&win),
                            None::<&gio::Cancellable>,
                            move |result| {
                                if let Ok(folder) = result
                                    && let Some(path) = folder.path()
                                {
                                    row_for_cb.set_text(&path.display().to_string());
                                }
                            },
                        );
                    });
                }
                s_cwd.add_suffix(&pick_btn);
                {
                    let d = draft.clone();
                    s_cwd.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.cwd = row.text().to_string();
                        }
                    });
                }
                group.add(&s_cwd);

                // Comando
                let s_cmd = adw::EntryRow::builder()
                    .title("Comando (ej. ssh -N -L ... ó npm run dev)")
                    .text(&svc.command)
                    .build();
                {
                    let d = draft.clone();
                    s_cmd.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.command = row.text().to_string();
                        }
                    });
                }
                group.add(&s_cmd);

                // Delay (ms)
                let s_delay = adw::EntryRow::builder()
                    .title("Espera fija antes de iniciar (ms)")
                    .text(&svc.delay_ms_text)
                    .build();
                {
                    let d = draft.clone();
                    s_delay.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.delay_ms_text = row.text().to_string();
                        }
                    });
                }
                group.add(&s_delay);

                // Espera inteligente por puerto TCP local (ideal para túnel SSH -> backend)
                let s_wait_port = adw::EntryRow::builder()
                    .title("Esperar puerto TCP local (opcional, ej. 5433)")
                    .text(&svc.wait_for_port_text)
                    .build();
                {
                    let d = draft.clone();
                    s_wait_port.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.wait_for_port_text = row.text().to_string();
                        }
                    });
                }
                group.add(&s_wait_port);

                // Auto-start switch nativo de GNOME
                let s_auto = adw::SwitchRow::builder()
                    .title("Arrancar con el proyecto")
                    .subtitle("Se inicia automáticamente al pulsar 'Iniciar todo'")
                    .active(svc.auto_start)
                    .build();
                {
                    let d = draft.clone();
                    s_auto.connect_active_notify(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.auto_start = row.is_active();
                        }
                    });
                }
                group.add(&s_auto);

                // URL opcional
                let s_url = adw::EntryRow::builder()
                    .title("URL local opcional (ej. http://localhost:5173)")
                    .text(&svc.url)
                    .build();
                {
                    let d = draft.clone();
                    s_url.connect_changed(move |row| {
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.url = row.text().to_string();
                        }
                    });
                }
                group.add(&s_url);

                // Variables de entorno desplegables
                let env_expander = adw::ExpanderRow::builder()
                    .title("Variables de entorno")
                    .subtitle("Una por línea: CLAVE=VALOR")
                    .expanded(!svc.env_text.trim().is_empty())
                    .build();
                let env_buf = gtk::TextBuffer::new(None);
                env_buf.set_text(&svc.env_text);
                {
                    let d = draft.clone();
                    env_buf.connect_changed(move |buf| {
                        let text = buf
                            .text(&buf.start_iter(), &buf.end_iter(), false)
                            .to_string();
                        if let Some(item) = d.borrow_mut().services.get_mut(idx) {
                            item.env_text = text;
                        }
                    });
                }
                let env_view = gtk::TextView::builder()
                    .buffer(&env_buf)
                    .monospace(true)
                    .height_request(76)
                    .css_classes(["env-textview"])
                    .build();
                let env_scroll = gtk::ScrolledWindow::builder()
                    .height_request(82)
                    .child(&env_view)
                    .build();
                env_expander.add_row(&env_scroll);
                group.add(&env_expander);

                container.append(&group);
            }
        })
    };

    *rebuild_slot.borrow_mut() = Some(rebuild_fn.clone());
    rebuild_fn();

    // Agregar terminal heredando la última carpeta.
    {
        let d = draft.clone();
        let rebuild = rebuild_fn.clone();
        add_service_btn.connect_clicked(move |_| {
            let inherited = d
                .borrow()
                .services
                .last()
                .map(|s| s.cwd.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| std::env::var("HOME").unwrap_or_else(|_| "/home".into()));
            d.borrow_mut().services.push(ServiceDraft::empty(inherited));
            rebuild();
        });
    }

    // Cancelar
    {
        let dlg = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg.close();
        });
    }

    // Guardar con validación
    {
        let d = draft.clone();
        let dlg = dialog.clone();
        let banner = error_banner.clone();
        let mode_clone = mode.clone();
        save_btn.connect_clicked(move |_| match d.borrow().build_project() {
            Ok(project) => {
                banner.set_revealed(false);
                on_save(mode_clone.clone(), project);
                dlg.close();
            }
            Err(err) => {
                banner.set_title(&err);
                banner.set_revealed(true);
            }
        });
    }

    // Limpiar el slot al cerrarse el diálogo para liberar recursos inmediatamente.
    {
        let slot = rebuild_slot.clone();
        dialog.connect_closed(move |_| {
            *slot.borrow_mut() = None;
        });
    }

    dialog.present(Some(parent));
}

fn parse_env_block(raw: &str, service_name: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (line_no, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            return Err(format!(
                "Variable de entorno inválida en '{}' (línea {}): usa el formato CLAVE=VALOR.",
                service_name,
                line_no + 1
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!(
                "Nombre de variable vacío en '{}' (línea {}).",
                service_name,
                line_no + 1
            ));
        }
        if key.chars().any(|c| c.is_whitespace() || c == '\0') {
            return Err(format!(
                "Nombre de variable inválido '{}' en '{}' (línea {}): no puede contener espacios ni caracteres nulos.",
                key,
                service_name,
                line_no + 1
            ));
        }
        map.insert(key.to_string(), val.trim().to_string());
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_draft_with_env_vars_delay_and_wait_port_cleanly() {
        let mut editor = ProjectDraft::new_project();
        editor.name = "Proyecto Demo".into();
        editor.description = "Backend + SSH".into();
        editor.services[0].name = "Túnel SSH".into();
        editor.services[0].cwd = "/tmp".into();
        editor.services[0].command = "ssh -N -L 5433:localhost:5432 user@host".into();
        editor.services[0].delay_ms_text = "0".into();

        let mut backend = ServiceDraft::empty("/tmp".into());
        backend.name = "API".into();
        backend.command = "npm run dev".into();
        backend.delay_ms_text = "500".into();
        backend.wait_for_port_text = "5433".into();
        backend.url = "http://localhost:8000".into();
        backend.env_text = "PORT=8000\n# comentario\nMODE=dev".into();
        editor.services.push(backend);

        let built = editor.build_project().expect("draft should validate");
        assert_eq!(built.name, "Proyecto Demo");
        assert_eq!(built.services.len(), 2);
        assert_eq!(built.services[1].delay_ms, 500);
        assert_eq!(built.services[1].wait_for_port, Some(5433));
        assert_eq!(
            built.services[1].url.as_deref(),
            Some("http://localhost:8000")
        );
        assert_eq!(
            built.services[1].env.get("PORT").map(String::as_str),
            Some("8000")
        );
        assert_eq!(
            built.services[1].env.get("MODE").map(String::as_str),
            Some("dev")
        );
    }

    #[test]
    fn rejects_invalid_delay_port_and_malformed_env() {
        let mut editor = ProjectDraft::new_project();
        editor.name = "Demo".into();
        editor.services[0].name = "Web".into();
        editor.services[0].cwd = "/tmp".into();
        editor.services[0].command = "npm run dev".into();
        editor.services[0].delay_ms_text = "abc".into();

        assert!(editor.build_project().is_err());

        editor.services[0].delay_ms_text = "200".into();
        editor.services[0].wait_for_port_text = "0".into();
        assert!(editor.build_project().is_err());

        editor.services[0].wait_for_port_text = "99999".into();
        assert!(editor.build_project().is_err());

        editor.services[0].wait_for_port_text = "5433".into();
        editor.services[0].env_text = "SIN_IGUAL".into();
        assert!(editor.build_project().is_err());

        editor.services[0].env_text = "BAD KEY=123".into();
        assert!(editor.build_project().is_err());

        editor.services[0].env_text.clear();
        editor.services[0].url = "file:///etc/passwd".into();
        assert!(editor.build_project().is_err());

        editor.services[0].url = "javascript:alert(1)".into();
        assert!(editor.build_project().is_err());

        editor.services[0].url = "https://localhost:5173/app".into();
        assert!(editor.build_project().is_ok());
    }
}
