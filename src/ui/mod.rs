pub mod console;
pub mod editor;
pub mod theme;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk4::{self as gtk, gio, glib};
use libadwaita as adw;

use crate::config;
use crate::model::{AppConfig, ProjectConfig, ServiceConfig};
use crate::pty_manager::{ProcessManager, ServiceKey};
use crate::ui::console::{ConsolePanel, status_dot_css_class, status_pill_info};
use crate::ui::editor::{EditorMode, ProjectDraft, present_project_editor};

const APP_ID: &str = "dev.codeploy.CoDeploy";

type RefreshSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

struct AppState {
    config_path: PathBuf,
    config: AppConfig,
    selected_project_idx: usize,
    selected_service_id: Option<String>,
    filter_query: String,
    suppress_sidebar_signal: bool,
}

#[derive(Clone)]
struct UiHandles {
    sidebar_list: gtk::ListBox,
    content_title: adw::WindowTitle,
    start_all_btn: gtk::Button,
    stop_all_btn: gtk::Button,
    edit_btn: gtk::Button,
    delete_btn: gtk::Button,
    services_stack: gtk::Stack,
    services_box: gtk::Box,
    console: ConsolePanel,
}

pub fn run(config_path: PathBuf) -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();

    let cfg_path = config_path;
    app.connect_activate(move |app| {
        gtk::Window::set_default_icon_name(APP_ID);
        theme::init_gnome_dark_theme();
        build_main_window(app, cfg_path.clone());
    });

    // Pasamos argumentos vacíos para que un path opcional no sea rechazado por GApplication.
    app.run_with_args::<&str>(&[])
}

fn build_main_window(app: &adw::Application, config_path: PathBuf) {
    let (initial_config, initial_error) = match config::load_or_create(&config_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (AppConfig::default(), Some(err.to_string())),
    };

    let first_service_id = initial_config
        .projects
        .first()
        .and_then(|p| p.services.first())
        .map(|s| s.id.clone());

    let state = Rc::new(RefCell::new(AppState {
        config_path: config_path.clone(),
        config: initial_config,
        selected_project_idx: 0,
        selected_service_id: first_service_id,
        filter_query: String::new(),
        suppress_sidebar_signal: false,
    }));

    let manager = Rc::new(RefCell::new(ProcessManager::new()));

    let toast_overlay = adw::ToastOverlay::new();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("CoDeploy")
        .default_width(1160)
        .default_height(760)
        .content(&toast_overlay)
        .build();

    let show_toast: Rc<dyn Fn(&str)> = {
        let overlay = toast_overlay.clone();
        Rc::new(move |msg: &str| {
            overlay.add_toast(adw::Toast::new(msg));
        })
    };

    // --- SIDEBAR NATIVO DE GNOME ---
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();
    sidebar_header.set_title_widget(Some(&adw::WindowTitle::new("CoDeploy", "")));

    let add_project_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Nuevo proyecto")
        .build();
    sidebar_header.pack_start(&add_project_btn);

    // Menú hamburguesa estándar de GNOME.
    let menu = gio::Menu::new();
    menu.append(Some("Abrir projects.toml"), Some("win.open-config"));
    menu.append(Some("Recargar configuración"), Some("win.reload-config"));
    menu.append(
        Some("Detener todos los servicios"),
        Some("win.stop-everything"),
    );

    let menu_btn = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Menú principal")
        .menu_model(&menu)
        .build();
    sidebar_header.pack_end(&menu_btn);
    sidebar_toolbar.add_top_bar(&sidebar_header);

    let sidebar_body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    sidebar_body.set_margin_top(6);
    sidebar_body.set_margin_bottom(8);
    sidebar_body.set_margin_start(8);
    sidebar_body.set_margin_end(8);

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Buscar proyecto...")
        .build();
    sidebar_body.append(&search_entry);

    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .build();

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&sidebar_list)
        .build();
    sidebar_body.append(&sidebar_scroll);

    let cfg_hint = gtk::Label::builder()
        .label(theme::shorten_home_path(&config_path.display().to_string()))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .css_classes(["dim-label", "caption", "monospace"])
        .margin_start(6)
        .margin_end(6)
        .build();
    sidebar_body.append(&cfg_hint);

    sidebar_toolbar.set_content(Some(&sidebar_body));

    let sidebar_page = adw::NavigationPage::builder()
        .title("CoDeploy")
        .child(&sidebar_toolbar)
        .build();

    // --- PANEL DE CONTENIDO PRINCIPAL ---
    let content_toolbar = adw::ToolbarView::new();
    let content_header = adw::HeaderBar::new();
    let content_title = adw::WindowTitle::new("CoDeploy", "");
    content_header.set_title_widget(Some(&content_title));

    let start_all_btn = gtk::Button::builder()
        .label("Iniciar todo")
        .tooltip_text("Iniciar todas las terminales auto-start del proyecto")
        .css_classes(["suggested-action"])
        .build();

    let stop_all_btn = gtk::Button::builder()
        .label("Detener todo")
        .tooltip_text("Detener todas las terminales activas del proyecto")
        .css_classes(["destructive-action"])
        .visible(false)
        .build();

    let edit_btn = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Editar proyecto")
        .build();

    let delete_btn = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Eliminar proyecto")
        .build();

    content_header.pack_start(&start_all_btn);
    content_header.pack_start(&stop_all_btn);
    content_header.pack_end(&delete_btn);
    content_header.pack_end(&edit_btn);
    content_toolbar.add_top_bar(&content_header);

    // Panel superior: lista de servicios o StatusPage vacío.
    let services_stack = gtk::Stack::new();
    services_stack.set_transition_type(gtk::StackTransitionType::Crossfade);

    let empty_status = adw::StatusPage::builder()
        .icon_name("utilities-terminal-symbolic")
        .title("Sin proyectos configurados")
        .description(
            "Agrega tus proyectos de desarrollo para iniciar múltiples terminales con un clic.",
        )
        .build();
    let empty_create_btn = gtk::Button::builder()
        .label("Crear primer proyecto")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    empty_status.set_child(Some(&empty_create_btn));
    services_stack.add_named(&empty_status, Some("empty"));

    let services_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
    services_box.set_margin_top(18);
    services_box.set_margin_bottom(18);
    services_box.set_margin_start(20);
    services_box.set_margin_end(20);

    let services_clamp = adw::Clamp::builder()
        .maximum_size(920)
        .child(&services_box)
        .build();

    let services_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&services_clamp)
        .build();
    services_stack.add_named(&services_scroll, Some("services"));

    // Panel inferior: consola PTY integrada.
    let refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));
    let on_select_service: Rc<dyn Fn(String)> = {
        let st = state.clone();
        let rs = refresh_slot.clone();
        Rc::new(move |service_id: String| {
            st.borrow_mut().selected_service_id = Some(service_id);
            if let Some(f) = rs.borrow().as_ref() {
                f();
            }
        })
    };

    let console = ConsolePanel::new(
        manager.clone(),
        show_toast.clone(),
        on_select_service.clone(),
    );

    let paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Vertical)
        .wide_handle(true)
        .position(390)
        .resize_start_child(true)
        .resize_end_child(true)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .start_child(&services_stack)
        .end_child(&console.root)
        .build();

    content_toolbar.set_content(Some(&paned));

    let content_page = adw::NavigationPage::builder()
        .title("Proyecto")
        .child(&content_toolbar)
        .build();

    let split_view = adw::NavigationSplitView::builder()
        .sidebar(&sidebar_page)
        .content(&content_page)
        .min_sidebar_width(245.0)
        .max_sidebar_width(330.0)
        .sidebar_width_fraction(0.26)
        .build();

    toast_overlay.set_child(Some(&split_view));

    let handles = UiHandles {
        sidebar_list: sidebar_list.clone(),
        content_title,
        start_all_btn: start_all_btn.clone(),
        stop_all_btn: stop_all_btn.clone(),
        edit_btn: edit_btn.clone(),
        delete_btn: delete_btn.clone(),
        services_stack,
        services_box,
        console: console.clone(),
    };

    // Función central que sincroniza sidebar, panel de servicios y pestañas de consola.
    let refresh_ui: Rc<dyn Fn()> = {
        let state = state.clone();
        let manager = manager.clone();
        let handles = handles.clone();
        let show_toast = show_toast.clone();
        let on_select_service = on_select_service.clone();
        let refresh_slot_inner = refresh_slot.clone();

        Rc::new(move || {
            let trigger_refresh: Rc<dyn Fn()> = {
                let rs = refresh_slot_inner.clone();
                Rc::new(move || {
                    if let Some(f) = rs.borrow().as_ref() {
                        f();
                    }
                })
            };

            let (projects, selected_idx, selected_sid, filter) = {
                let st = state.borrow();
                (
                    st.config.projects.clone(),
                    st.selected_project_idx,
                    st.selected_service_id.clone(),
                    st.filter_query.trim().to_lowercase(),
                )
            };

            // 1. Reconstruir lista del sidebar nativo.
            state.borrow_mut().suppress_sidebar_signal = true;
            while let Some(child) = handles.sidebar_list.first_child() {
                handles.sidebar_list.remove(&child);
            }

            let mut row_to_select: Option<gtk::ListBoxRow> = None;
            {
                let mgr = manager.borrow();
                for (idx, project) in projects.iter().enumerate() {
                    if !filter.is_empty()
                        && !project.name.to_lowercase().contains(&filter)
                        && !project.description.to_lowercase().contains(&filter)
                    {
                        continue;
                    }

                    let active_count = count_active_services(&mgr, project);
                    let total_count = project.services.len();
                    let row = build_sidebar_row(idx, project, active_count, total_count);
                    if idx == selected_idx {
                        row_to_select = Some(row.clone());
                    }
                    handles.sidebar_list.append(&row);
                }
            }
            if let Some(row) = row_to_select {
                handles.sidebar_list.select_row(Some(&row));
            }
            state.borrow_mut().suppress_sidebar_signal = false;

            // 2. Actualizar cabecera + tarjetas de servicios del proyecto seleccionado.
            let selected_project = projects.get(selected_idx);

            while let Some(child) = handles.services_box.first_child() {
                handles.services_box.remove(&child);
            }

            if let Some(project) = selected_project {
                handles.services_stack.set_visible_child_name("services");
                handles.content_title.set_title(&project.name);
                handles.content_title.set_subtitle(&project.description);

                let active_count = count_active_services(&manager.borrow(), project);
                let total_count = project.services.len();

                handles
                    .start_all_btn
                    .set_visible(active_count < total_count);
                handles.stop_all_btn.set_visible(active_count > 0);
                handles.edit_btn.set_visible(true);
                handles.delete_btn.set_visible(true);

                let group = adw::PreferencesGroup::builder()
                    .title("Terminales y servicios")
                    .description(format!(
                        "{active_count} de {total_count} activas en este proyecto"
                    ))
                    .build();

                for service in &project.services {
                    let row = build_service_row(
                        &project.id,
                        service,
                        selected_sid.as_deref(),
                        manager.clone(),
                        on_select_service.clone(),
                        trigger_refresh.clone(),
                        show_toast.clone(),
                    );
                    group.add(&row);
                }
                handles.services_box.append(&group);
            } else {
                handles.services_stack.set_visible_child_name("empty");
                handles.content_title.set_title("CoDeploy");
                handles.content_title.set_subtitle("");
                handles.start_all_btn.set_visible(false);
                handles.stop_all_btn.set_visible(false);
                handles.edit_btn.set_visible(false);
                handles.delete_btn.set_visible(false);
            }

            // 3. Sincronizar pestañas y logs de consola.
            handles.console.refresh_tabs_and_controls(
                selected_project,
                selected_sid.as_deref(),
                &manager.borrow(),
                on_select_service.clone(),
            );
        })
    };

    *refresh_slot.borrow_mut() = Some(refresh_ui.clone());

    // Callback al guardar desde el diálogo editor.
    let on_editor_save: Rc<dyn Fn(EditorMode, ProjectConfig)> = {
        let st = state.clone();
        let mgr = manager.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();

        Rc::new(move |mode: EditorMode, project: ProjectConfig| {
            let msg = {
                let mut s = st.borrow_mut();
                match mode {
                    EditorMode::New => {
                        s.config.projects.push(project);
                        s.config.normalize_ids();
                        let new_idx = s.config.projects.len().saturating_sub(1);
                        s.selected_project_idx = new_idx;
                        s.selected_service_id = s.config.projects[new_idx]
                            .services
                            .first()
                            .map(|svc| svc.id.clone());
                        "Proyecto creado y guardado."
                    }
                    EditorMode::Edit(idx) => {
                        if let Some(existing) = s.config.projects.get(idx).cloned() {
                            for old_svc in &existing.services {
                                let still_exists =
                                    project.services.iter().any(|svc| svc.id == old_svc.id);
                                if !still_exists {
                                    mgr.borrow_mut()
                                        .stop_service(&ServiceKey::new(&existing.id, &old_svc.id));
                                }
                            }
                            s.config.projects[idx] = project;
                            s.config.normalize_ids();
                            s.selected_project_idx = idx;
                            let sid_ok = s.selected_service_id.as_deref().is_some_and(|id| {
                                s.config.projects[idx]
                                    .services
                                    .iter()
                                    .any(|svc| svc.id == id)
                            });
                            if !sid_ok {
                                s.selected_service_id = s.config.projects[idx]
                                    .services
                                    .first()
                                    .map(|svc| svc.id.clone());
                            }
                        }
                        "Cambios guardados en projects.toml."
                    }
                }
            };

            let save_res = {
                let s = st.borrow();
                config::save(&s.config_path, &s.config)
            };
            match save_res {
                Ok(()) => toast(msg),
                Err(err) => toast(&err.to_string()),
            }
            refresh();
        })
    };

    // Botón + Nuevo proyecto (HeaderBar + StatusPage vacío).
    let open_new_project = {
        let win = window.clone();
        let save_cb = on_editor_save.clone();
        Rc::new(move || {
            present_project_editor(
                &win,
                EditorMode::New,
                ProjectDraft::new_project(),
                save_cb.clone(),
            );
        })
    };
    {
        let open_new = open_new_project.clone();
        add_project_btn.connect_clicked(move |_| open_new());
    }
    {
        let open_new = open_new_project.clone();
        empty_create_btn.connect_clicked(move |_| open_new());
    }

    // Botón Editar proyecto.
    {
        let st = state.clone();
        let win = window.clone();
        let save_cb = on_editor_save.clone();
        edit_btn.connect_clicked(move |_| {
            let (idx, project) = {
                let s = st.borrow();
                (
                    s.selected_project_idx,
                    s.config.projects.get(s.selected_project_idx).cloned(),
                )
            };
            if let Some(project) = project {
                present_project_editor(
                    &win,
                    EditorMode::Edit(idx),
                    ProjectDraft::from_config(&project),
                    save_cb.clone(),
                );
            }
        });
    }

    // Botón Eliminar proyecto con `adw::AlertDialog` nativo de GNOME.
    {
        let st = state.clone();
        let mgr = manager.clone();
        let win = window.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();

        delete_btn.connect_clicked(move |_| {
            let (idx, project) = {
                let s = st.borrow();
                (
                    s.selected_project_idx,
                    s.config.projects.get(s.selected_project_idx).cloned(),
                )
            };
            let Some(project) = project else {
                return;
            };

            let alert = adw::AlertDialog::new(
                Some("¿Eliminar proyecto?"),
                Some(&format!(
                    "Se detendrán las terminales activas de '{}' y se quitará de projects.toml.",
                    project.name
                )),
            );
            alert.add_responses(&[("cancel", "Cancelar"), ("delete", "Eliminar")]);
            alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");

            let st_cb = st.clone();
            let mgr_cb = mgr.clone();
            let refresh_cb = refresh.clone();
            let toast_cb = toast.clone();
            alert.choose(&win, None::<&gio::Cancellable>, move |response| {
                if response == "delete" {
                    let removed_name = {
                        let mut s = st_cb.borrow_mut();
                        if let Some(proj) = s.config.projects.get(idx).cloned() {
                            mgr_cb.borrow_mut().stop_project(&proj);
                            s.config.projects.remove(idx);
                            if s.selected_project_idx >= s.config.projects.len() {
                                s.selected_project_idx = s.config.projects.len().saturating_sub(1);
                            }
                            s.selected_service_id = s
                                .config
                                .projects
                                .get(s.selected_project_idx)
                                .and_then(|p| p.services.first())
                                .map(|svc| svc.id.clone());
                            Some(proj.name)
                        } else {
                            None
                        }
                    };
                    if let Some(name) = removed_name {
                        let save_res = {
                            let s = st_cb.borrow();
                            config::save(&s.config_path, &s.config)
                        };
                        match save_res {
                            Ok(()) => toast_cb(&format!("Proyecto '{name}' eliminado.")),
                            Err(err) => toast_cb(&err.to_string()),
                        }
                        refresh_cb();
                    }
                }
            });
        });
    }

    // Botones Iniciar todo / Detener todo del proyecto seleccionado.
    {
        let st = state.clone();
        let mgr = manager.clone();
        let refresh = refresh_ui.clone();
        start_all_btn.connect_clicked(move |_| {
            let project = {
                let s = st.borrow();
                s.config.projects.get(s.selected_project_idx).cloned()
            };
            if let Some(project) = project {
                mgr.borrow_mut().start_project(&project);
                refresh();
            }
        });
    }
    {
        let st = state.clone();
        let mgr = manager.clone();
        let refresh = refresh_ui.clone();
        stop_all_btn.connect_clicked(move |_| {
            let project = {
                let s = st.borrow();
                s.config.projects.get(s.selected_project_idx).cloned()
            };
            if let Some(project) = project {
                mgr.borrow_mut().stop_project(&project);
                refresh();
            }
        });
    }

    // Selección en el sidebar nativo.
    {
        let st = state.clone();
        let refresh = refresh_ui.clone();
        sidebar_list.connect_row_selected(move |_, row| {
            if st.borrow().suppress_sidebar_signal {
                return;
            }
            let Some(row) = row else {
                return;
            };
            if let Ok(idx) = row.widget_name().parse::<usize>() {
                {
                    let mut s = st.borrow_mut();
                    s.selected_project_idx = idx;
                    s.selected_service_id = s
                        .config
                        .projects
                        .get(idx)
                        .and_then(|p| p.services.first())
                        .map(|svc| svc.id.clone());
                }
                refresh();
            }
        });
    }

    // Buscador del sidebar.
    {
        let st = state.clone();
        let refresh = refresh_ui.clone();
        search_entry.connect_search_changed(move |entry| {
            st.borrow_mut().filter_query = entry.text().to_string();
            refresh();
        });
    }

    // Acciones del menú hamburguesa de GNOME.
    {
        let open_action = gio::SimpleAction::new("open-config", None);
        let st = state.clone();
        let toast = show_toast.clone();
        open_action.connect_activate(move |_, _| {
            let path = st.borrow().config_path.clone();
            if let Err(err) = open::that(&path) {
                toast(&format!("No se pudo abrir projects.toml: {err}"));
            }
        });
        window.add_action(&open_action);

        let reload_action = gio::SimpleAction::new("reload-config", None);
        let st = state.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();
        reload_action.connect_activate(move |_, _| {
            let path = st.borrow().config_path.clone();
            match config::load_or_create(&path) {
                Ok(cfg) => {
                    {
                        let mut s = st.borrow_mut();
                        s.config = cfg;
                        if s.selected_project_idx >= s.config.projects.len() {
                            s.selected_project_idx = 0;
                        }
                    }
                    toast("Configuración recargada.");
                    refresh();
                }
                Err(err) => toast(&err.to_string()),
            }
        });
        window.add_action(&reload_action);

        let stop_everything_action = gio::SimpleAction::new("stop-everything", None);
        let mgr = manager.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();
        stop_everything_action.connect_activate(move |_, _| {
            mgr.borrow_mut().stop_all();
            toast("Todos los servicios han sido detenidos.");
            refresh();
        });
        window.add_action(&stop_everything_action);
    }

    // Detener limpiamente todos los procesos PTY al cerrar la ventana.
    {
        let mgr = manager.clone();
        window.connect_close_request(move |_| {
            mgr.borrow_mut().stop_all();
            glib::Propagation::Proceed
        });
    }

    // Sondeo ligero (50ms) del canal de eventos PTY -> actualiza solo cuando hay cambios reales.
    {
        let mgr = manager.clone();
        let refresh = refresh_ui.clone();
        let console_ref = console.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let (status_changed, logs_changed) = mgr.borrow_mut().poll_events_detailed();
            if status_changed {
                refresh();
            } else if logs_changed {
                console_ref.render_logs(&mgr.borrow());
            }
            glib::ControlFlow::Continue
        });
    }

    refresh_ui();
    if let Some(err) = initial_error {
        show_toast(&err);
    }

    window.present();
}

fn count_active_services(manager: &ProcessManager, project: &ProjectConfig) -> usize {
    project
        .services
        .iter()
        .filter(|svc| {
            manager
                .status(&ServiceKey::new(&project.id, &svc.id))
                .is_active()
        })
        .count()
}

fn build_sidebar_row(
    idx: usize,
    project: &ProjectConfig,
    active_count: usize,
    total_count: usize,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_widget_name(&idx.to_string());

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    hbox.set_margin_top(8);
    hbox.set_margin_bottom(8);
    hbox.set_margin_start(6);
    hbox.set_margin_end(6);

    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.set_valign(gtk::Align::Center);
    dot.add_css_class("status-dot");
    dot.add_css_class(if active_count > 0 {
        "status-dot-running"
    } else {
        "status-dot-idle"
    });
    hbox.append(&dot);

    let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_col.set_hexpand(true);

    let title = gtk::Label::builder()
        .label(&project.name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["heading"])
        .build();
    text_col.append(&title);

    if !project.description.is_empty() {
        let sub = gtk::Label::builder()
            .label(&project.description)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build();
        text_col.append(&sub);
    }
    hbox.append(&text_col);

    let badge = gtk::Label::builder()
        .label(format!("{active_count}/{total_count}"))
        .valign(gtk::Align::Center)
        .css_classes(if active_count > 0 {
            vec!["sidebar-counter", "sidebar-counter-active"]
        } else {
            vec!["sidebar-counter"]
        })
        .build();
    hbox.append(&badge);

    row.set_child(Some(&hbox));
    row
}

fn build_service_row(
    project_id: &str,
    service: &ServiceConfig,
    selected_service_id: Option<&str>,
    manager: Rc<RefCell<ProcessManager>>,
    on_select_service: Rc<dyn Fn(String)>,
    on_refresh: Rc<dyn Fn()>,
    on_notify: Rc<dyn Fn(&str)>,
) -> gtk::ListBoxRow {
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
            let sel = on_select_service.clone();
            let refresh = on_refresh.clone();
            restart_btn.connect_clicked(move |_| {
                mgr.borrow_mut().restart_service(&pid, &svc);
                sel(svc.id.clone());
                refresh();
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
            let sel = on_select_service.clone();
            let refresh = on_refresh.clone();
            start_btn.connect_clicked(move |_| {
                mgr.borrow_mut().start_service(&pid, &svc);
                sel(svc.id.clone());
                refresh();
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
            if let Err(err) = open::that(&url_clone) {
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
    row
}
