pub mod agent_panel;
pub mod console;
pub mod editor;
pub mod service_row;
pub mod sidebar;
pub mod theme;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk4::{self as gtk, gio, glib};
use libadwaita as adw;

use crate::config;
use crate::model::{AppConfig, ProjectConfig};
use crate::pty_manager::{ProcessManager, ServiceKey, WakeupCallback};
use crate::terminal_launcher;
use crate::ui::agent_panel::{AgentPanelController, build_agent_view};
use crate::ui::console::ConsolePanel;
use crate::ui::editor::{EditorMode, ProjectDraft, present_project_editor};
use crate::ui::service_row::{ServiceRowCallbacks, build_service_row};
use crate::ui::sidebar::{build_sidebar_row, count_active_services};

const APP_ID: &str = "dev.codeploy.CoDeploy";

type RefreshSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type WeakRefreshSlot = Weak<RefCell<Option<Rc<dyn Fn()>>>>;

struct AppState {
    config_path: PathBuf,
    config: AppConfig,
    config_load_error: Option<String>,
    selected_project_id: Option<String>,
    selected_service_id: Option<String>,
    filter_query: String,
    suppress_sidebar_signal: bool,
}

impl AppState {
    fn selected_project(&self) -> Option<&ProjectConfig> {
        if let Some(id) = self.selected_project_id.as_deref()
            && let Some(project) = self.config.projects.iter().find(|p| p.id == id)
        {
            return Some(project);
        }
        self.config.projects.first()
    }
}

#[derive(Clone)]
struct UiHandles {
    sidebar_list: gtk::ListBox,
    sidebar_project_ids: Rc<RefCell<Vec<String>>>,
    add_project_btn: gtk::Button,
    empty_create_btn: gtk::Button,
    config_error_banner: adw::Banner,
    content_title: adw::WindowTitle,
    start_all_btn: gtk::Button,
    stop_all_btn: gtk::Button,
    edit_btn: gtk::Button,
    delete_btn: gtk::Button,
    switcher_bar: gtk::Box,
    project_view_stack: adw::ViewStack,
    main_stack: gtk::Stack,
    services_box: gtk::Box,
    service_console_buttons: Rc<RefCell<Vec<(String, gtk::Button)>>>,
    agent_container: gtk::Box,
    console: ConsolePanel,
}

pub fn run(config_path: PathBuf, is_custom_config: bool) -> glib::ExitCode {
    let mut builder = adw::Application::builder().application_id(APP_ID);
    if is_custom_config {
        builder = builder.flags(gio::ApplicationFlags::NON_UNIQUE);
    }
    let app = builder.build();

    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name(APP_ID);
        theme::init_gnome_dark_theme();
    });

    let cfg_path = config_path;
    app.connect_activate(move |app| {
        if let Some(existing) = app.active_window() {
            existing.present();
            return;
        }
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

    let first_project_id = initial_config.projects.first().map(|p| p.id.clone());
    let first_service_id = initial_config
        .projects
        .first()
        .and_then(|p| p.services.first())
        .map(|s| s.id.clone());

    let state = Rc::new(RefCell::new(AppState {
        config_path: config_path.clone(),
        config: initial_config,
        config_load_error: initial_error.clone(),
        selected_project_id: first_project_id,
        selected_service_id: first_service_id,
        filter_query: String::new(),
        suppress_sidebar_signal: false,
    }));

    let manager = Rc::new(RefCell::new(ProcessManager::new()));
    let agent_controller = Rc::new(RefCell::new(AgentPanelController::new()));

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

    let config_error_banner = adw::Banner::builder()
        .button_label("Recargar")
        .action_name("win.reload-config")
        .revealed(false)
        .build();
    content_toolbar.add_top_bar(&config_error_banner);

    // Pestañas nativas Libadwaita para alternar sin scroll entre Servicios y Agente IA.
    let project_view_stack = adw::ViewStack::new();
    let view_switcher = adw::ViewSwitcher::builder()
        .stack(&project_view_stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .halign(gtk::Align::Center)
        .build();

    let switcher_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    switcher_bar.set_halign(gtk::Align::Fill);
    switcher_bar.add_css_class("codeploy-switcher-bar");
    view_switcher.set_hexpand(true);
    switcher_bar.append(&view_switcher);
    content_toolbar.add_top_bar(&switcher_bar);

    // Stack raíz del área de contenido: estado vacío vs proyecto activo con pestañas.
    let main_stack = gtk::Stack::new();
    main_stack.set_transition_type(gtk::StackTransitionType::Crossfade);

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
    main_stack.add_named(&empty_status, Some("empty"));

    // Pestaña 1: Servicios + Consola PTY integrada.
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

    // Panel inferior: consola PTY integrada.
    let console_select_slot: RefreshSlot = Rc::new(RefCell::new(None));
    let runtime_refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));
    let on_select_service: Rc<dyn Fn(String)> = {
        let st = state.clone();
        let cs: WeakRefreshSlot = Rc::downgrade(&console_select_slot);
        Rc::new(move |service_id: String| {
            {
                let mut s = st.borrow_mut();
                if s.selected_service_id.as_deref() == Some(service_id.as_str()) {
                    return;
                }
                s.selected_service_id = Some(service_id);
            }
            if let Some(slot) = cs.upgrade()
                && let Some(f) = slot.borrow().as_ref().cloned()
            {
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
        .start_child(&services_scroll)
        .end_child(&console.root)
        .build();

    project_view_stack.add_titled_with_icon(
        &paned,
        Some("services"),
        "Servicios",
        "utilities-terminal-symbolic",
    );

    // Pestaña 2: Agente IA (altura completa dedicada, sin scroll para acciones).
    let agent_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    agent_container.set_vexpand(true);
    project_view_stack.add_titled_with_icon(
        &agent_container,
        Some("agent"),
        "Agente IA",
        "chat-message-new-symbolic",
    );

    main_stack.add_named(&project_view_stack, Some("project"));
    content_toolbar.set_content(Some(&main_stack));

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
        sidebar_project_ids: Rc::new(RefCell::new(Vec::new())),
        add_project_btn: add_project_btn.clone(),
        empty_create_btn: empty_create_btn.clone(),
        config_error_banner,
        content_title,
        start_all_btn: start_all_btn.clone(),
        stop_all_btn: stop_all_btn.clone(),
        edit_btn: edit_btn.clone(),
        delete_btn: delete_btn.clone(),
        switcher_bar,
        project_view_stack: project_view_stack.clone(),
        main_stack,
        services_box,
        service_console_buttons: Rc::new(RefCell::new(Vec::new())),
        agent_container,
        console: console.clone(),
    };

    // 1. Refresco selectivo del sidebar (buscador, cambios de estado o CRUD de proyectos).
    let refresh_sidebar: Rc<dyn Fn()> = {
        let state = state.clone();
        let manager = manager.clone();
        let handles = handles.clone();

        Rc::new(move || {
            let (projects, selected_id, filter) = {
                let st = state.borrow();
                (
                    st.config.projects.clone(),
                    st.selected_project().map(|p| p.id.clone()),
                    st.filter_query.trim().to_lowercase(),
                )
            };

            state.borrow_mut().suppress_sidebar_signal = true;
            while let Some(child) = handles.sidebar_list.first_child() {
                handles.sidebar_list.remove(&child);
            }
            handles.sidebar_project_ids.borrow_mut().clear();

            let mut row_to_select: Option<gtk::ListBoxRow> = None;
            {
                let mgr = manager.borrow();
                for project in &projects {
                    if !filter.is_empty()
                        && !project.name.to_lowercase().contains(&filter)
                        && !project.description.to_lowercase().contains(&filter)
                    {
                        continue;
                    }

                    let active_count = count_active_services(&mgr, project);
                    let total_count = project.services.len();
                    let row = build_sidebar_row(project, active_count, total_count);
                    if selected_id.as_deref() == Some(project.id.as_str()) {
                        row_to_select = Some(row.clone());
                    }
                    handles
                        .sidebar_project_ids
                        .borrow_mut()
                        .push(project.id.clone());
                    handles.sidebar_list.append(&row);
                }
            }
            if let Some(row) = row_to_select {
                handles.sidebar_list.select_row(Some(&row));
            }
            state.borrow_mut().suppress_sidebar_signal = false;
        })
    };

    // 2. Refresco selectivo del panel de Agente IA (sin reconstruir sidebar, servicios ni consola).
    let agent_refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));
    let refresh_agent_panel: Rc<dyn Fn()> = {
        let state = state.clone();
        let agent_controller = agent_controller.clone();
        let handles = handles.clone();
        let show_toast = show_toast.clone();
        let agent_slot_weak: WeakRefreshSlot = Rc::downgrade(&agent_refresh_slot);

        Rc::new(move || {
            let trigger_agent_refresh: Rc<dyn Fn()> = {
                let slot_weak = agent_slot_weak.clone();
                Rc::new(move || {
                    if let Some(slot) = slot_weak.upgrade()
                        && let Some(f) = slot.borrow().as_ref().cloned()
                    {
                        f();
                    }
                })
            };

            let selected_project = {
                let st = state.borrow();
                st.selected_project().cloned()
            };

            while let Some(child) = handles.agent_container.first_child() {
                handles.agent_container.remove(&child);
            }

            if let Some(project) = selected_project.as_ref() {
                let agent_tab_visible = handles
                    .project_view_stack
                    .visible_child_name()
                    .is_some_and(|name| name == "agent");
                let agent_view = build_agent_view(
                    project,
                    agent_controller.clone(),
                    agent_tab_visible,
                    trigger_agent_refresh,
                    show_toast.clone(),
                );
                handles.agent_container.append(&agent_view);
            }
        })
    };
    *agent_refresh_slot.borrow_mut() = Some(refresh_agent_panel.clone());

    // 3. Refresco de servicios, cabecera y pestañas de consola (sin tocar Agente IA).
    let refresh_services_and_console: Rc<dyn Fn()> = {
        let state = state.clone();
        let manager = manager.clone();
        let handles = handles.clone();
        let show_toast = show_toast.clone();
        let on_select_service = on_select_service.clone();
        let runtime_slot_weak: WeakRefreshSlot = Rc::downgrade(&runtime_refresh_slot);

        Rc::new(move || {
            let trigger_runtime_refresh: Rc<dyn Fn()> = {
                let rs = runtime_slot_weak.clone();
                Rc::new(move || {
                    if let Some(slot) = rs.upgrade()
                        && let Some(f) = slot.borrow().as_ref().cloned()
                    {
                        f();
                    }
                })
            };
            let on_select_and_refresh: Rc<dyn Fn(String)> = {
                let st = state.clone();
                let trigger = trigger_runtime_refresh.clone();
                Rc::new(move |service_id: String| {
                    st.borrow_mut().selected_service_id = Some(service_id);
                    trigger();
                })
            };

            let (selected_project, selected_sid, config_load_error) = {
                let st = state.borrow();
                (
                    st.selected_project().cloned(),
                    st.selected_service_id.clone(),
                    st.config_load_error.clone(),
                )
            };

            let config_writable = config_load_error.is_none();
            handles.add_project_btn.set_sensitive(config_writable);
            handles.empty_create_btn.set_sensitive(config_writable);
            handles.edit_btn.set_sensitive(config_writable);
            handles.delete_btn.set_sensitive(config_writable);
            if let Some(err) = config_load_error.as_deref() {
                handles.config_error_banner.set_title(&format!(
                    "Error en projects.toml (edición deshabilitada para evitar sobrescritura): {err}"
                ));
                handles.config_error_banner.set_revealed(true);
            } else {
                handles.config_error_banner.set_revealed(false);
            }

            while let Some(child) = handles.services_box.first_child() {
                handles.services_box.remove(&child);
            }
            handles.service_console_buttons.borrow_mut().clear();

            if let Some(project) = selected_project.as_ref() {
                handles.main_stack.set_visible_child_name("project");
                handles.switcher_bar.set_visible(true);
                handles.content_title.set_title(&project.name);
                handles.content_title.set_subtitle(&project.description);

                let active_count = count_active_services(&manager.borrow(), project);
                let total_count = project.services.len();
                let has_inactive_auto_start = {
                    let mgr = manager.borrow();
                    project.services.iter().any(|svc| {
                        svc.auto_start
                            && !mgr
                                .status(&ServiceKey::new(&project.id, &svc.id))
                                .is_active()
                    })
                };

                handles.start_all_btn.set_visible(has_inactive_auto_start);
                handles.stop_all_btn.set_visible(active_count > 0);
                handles.edit_btn.set_visible(true);
                handles.delete_btn.set_visible(true);

                let group = adw::PreferencesGroup::builder()
                    .title("Terminales y servicios")
                    .description(format!(
                        "{active_count} de {total_count} activas en este proyecto"
                    ))
                    .build();

                let row_callbacks = ServiceRowCallbacks {
                    on_select_service: on_select_service.clone(),
                    on_select_and_refresh: on_select_and_refresh.clone(),
                    on_refresh: trigger_runtime_refresh.clone(),
                    on_notify: show_toast.clone(),
                };
                for service in &project.services {
                    let (row, console_btn) = build_service_row(
                        &project.id,
                        service,
                        selected_sid.as_deref(),
                        manager.clone(),
                        row_callbacks.clone(),
                    );
                    handles
                        .service_console_buttons
                        .borrow_mut()
                        .push((service.id.clone(), console_btn));
                    group.add(&row);
                }
                handles.services_box.append(&group);
            } else {
                handles.main_stack.set_visible_child_name("empty");
                handles.switcher_bar.set_visible(false);
                handles.content_title.set_title("CoDeploy");
                handles.content_title.set_subtitle("");
                handles.start_all_btn.set_visible(false);
                handles.stop_all_btn.set_visible(false);
                handles.edit_btn.set_visible(false);
                handles.delete_btn.set_visible(false);
            }

            handles.console.refresh_tabs_and_controls(
                selected_project.as_ref(),
                selected_sid.as_deref(),
                &manager.borrow(),
            );
        })
    };

    // 3b. Cambio rápido de pestaña de consola sin reconstruir las tarjetas de servicios.
    let refresh_console_selection: Rc<dyn Fn()> = {
        let state = state.clone();
        let manager = manager.clone();
        let handles = handles.clone();
        Rc::new(move || {
            let (selected_project, selected_sid) = {
                let st = state.borrow();
                (
                    st.selected_project().cloned(),
                    st.selected_service_id.clone(),
                )
            };
            for (sid, btn) in handles.service_console_buttons.borrow().iter() {
                if selected_sid.as_deref() == Some(sid.as_str()) {
                    btn.remove_css_class("flat");
                } else {
                    btn.add_css_class("flat");
                }
            }
            handles.console.refresh_tabs_and_controls(
                selected_project.as_ref(),
                selected_sid.as_deref(),
                &manager.borrow(),
            );
        })
    };

    // 4. Refresco de estado de ejecución (sidebar + servicios/consola, sin tocar Agente IA).
    let refresh_runtime: Rc<dyn Fn()> = {
        let sidebar = refresh_sidebar.clone();
        let services = refresh_services_and_console.clone();
        Rc::new(move || {
            sidebar();
            services();
        })
    };

    // 5. Refresco completo (cambio de proyecto, CRUD o recarga de configuración).
    let refresh_ui: Rc<dyn Fn()> = {
        let runtime = refresh_runtime.clone();
        let agent = refresh_agent_panel.clone();
        Rc::new(move || {
            runtime();
            agent();
        })
    };

    *console_select_slot.borrow_mut() = Some(refresh_console_selection);
    *runtime_refresh_slot.borrow_mut() = Some(refresh_runtime.clone());

    // Cargar sesiones de agente bajo demanda al cambiar a la pestaña "Agente IA" (sin tocar servicios).
    {
        let refresh_agent = refresh_agent_panel.clone();
        project_view_stack.connect_visible_child_name_notify(move |stack| {
            if stack
                .visible_child_name()
                .is_some_and(|name| name == "agent")
            {
                refresh_agent();
            }
        });
    }

    // Callback al guardar desde el diálogo editor.
    let on_editor_save: Rc<dyn Fn(EditorMode, ProjectConfig)> = {
        let st = state.clone();
        let mgr = manager.clone();
        let agent_ctrl = agent_controller.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();

        Rc::new(move |mode: EditorMode, project: ProjectConfig| {
            let (config_path, next_config, next_selection, msg) = {
                let s = st.borrow();
                if s.config_load_error.is_some() {
                    toast("Corrige y recarga projects.toml antes de guardar cambios.");
                    return;
                }

                let mut candidate = s.config.clone();
                match mode {
                    EditorMode::New => {
                        candidate.projects.push(project);
                        candidate.normalize_ids();
                        let selection = candidate.projects.last().map(|created| {
                            (
                                Some(created.id.clone()),
                                created.services.first().map(|svc| svc.id.clone()),
                            )
                        });
                        (
                            s.config_path.clone(),
                            candidate,
                            selection,
                            "Proyecto creado y guardado.",
                        )
                    }
                    EditorMode::Edit(target_project_id) => {
                        let selection = if let Some(idx) = candidate
                            .projects
                            .iter()
                            .position(|p| p.id == target_project_id)
                        {
                            candidate.projects[idx] = project;
                            candidate.normalize_ids();
                            let pid = Some(candidate.projects[idx].id.clone());
                            let sid = if s.selected_service_id.as_deref().is_some_and(|id| {
                                candidate.projects[idx]
                                    .services
                                    .iter()
                                    .any(|svc| svc.id == id)
                            }) {
                                s.selected_service_id.clone()
                            } else {
                                candidate.projects[idx]
                                    .services
                                    .first()
                                    .map(|svc| svc.id.clone())
                            };
                            Some((pid, sid))
                        } else {
                            toast("El proyecto ya no existe en projects.toml.");
                            return;
                        };
                        (
                            s.config_path.clone(),
                            candidate,
                            selection,
                            "Cambios guardados en projects.toml.",
                        )
                    }
                }
            };

            if let Err(err) = config::save(&config_path, &next_config) {
                toast(&err.to_string());
                return;
            }

            {
                let mut s = st.borrow_mut();
                s.config = next_config;
                mgr.borrow_mut().prune_missing(&s.config);
                if let Some((pid, sid)) = next_selection {
                    s.selected_project_id = pid;
                    s.selected_service_id = sid;
                }
            }
            toast(msg);
            agent_ctrl.borrow_mut().invalidate();
            refresh();
        })
    };

    // Botón + Nuevo proyecto (HeaderBar + StatusPage vacío).
    let open_new_project = {
        let st = state.clone();
        let win = window.clone();
        let save_cb = on_editor_save.clone();
        let toast = show_toast.clone();
        Rc::new(move || {
            if st.borrow().config_load_error.is_some() {
                toast("Corrige y recarga projects.toml antes de crear un proyecto.");
                return;
            }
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
            let project = {
                let s = st.borrow();
                s.selected_project().cloned()
            };
            if let Some(project) = project {
                present_project_editor(
                    &win,
                    EditorMode::Edit(project.id.clone()),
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
        let agent_ctrl = agent_controller.clone();
        let win = window.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();

        delete_btn.connect_clicked(move |_| {
            let project = {
                let s = st.borrow();
                s.selected_project().cloned()
            };
            let Some(project) = project else {
                return;
            };
            let target_project_id = project.id.clone();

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
            let agent_cb = agent_ctrl.clone();
            let refresh_cb = refresh.clone();
            let toast_cb = toast.clone();
            alert.choose(&win, None::<&gio::Cancellable>, move |response| {
                if response == "delete" {
                    let prepared = {
                        let s = st_cb.borrow();
                        if s.config_load_error.is_some() {
                            toast_cb("Corrige y recarga projects.toml antes de eliminar.");
                            return;
                        }
                        let mut candidate = s.config.clone();
                        if let Some(pos) = candidate
                            .projects
                            .iter()
                            .position(|p| p.id == target_project_id)
                        {
                            let proj = candidate.projects.remove(pos);
                            let next_idx = pos.min(candidate.projects.len().saturating_sub(1));
                            let (next_pid, next_sid) = candidate
                                .projects
                                .get(next_idx)
                                .map(|p| {
                                    (
                                        Some(p.id.clone()),
                                        p.services.first().map(|svc| svc.id.clone()),
                                    )
                                })
                                .unwrap_or((None, None));
                            Some((
                                s.config_path.clone(),
                                candidate,
                                proj.id,
                                proj.name,
                                next_pid,
                                next_sid,
                            ))
                        } else {
                            None
                        }
                    };
                    if let Some((path, next_config, removed_id, name, next_pid, next_sid)) =
                        prepared
                    {
                        if let Err(err) = config::save(&path, &next_config) {
                            toast_cb(&err.to_string());
                            return;
                        }
                        {
                            let mut s = st_cb.borrow_mut();
                            s.config = next_config;
                            s.selected_project_id = next_pid;
                            s.selected_service_id = next_sid;
                        }
                        mgr_cb.borrow_mut().remove_project_runtimes(&removed_id);
                        toast_cb(&format!("Proyecto '{name}' eliminado."));
                        agent_cb.borrow_mut().invalidate();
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
        let refresh = refresh_runtime.clone();
        start_all_btn.connect_clicked(move |_| {
            let project = {
                let s = st.borrow();
                s.selected_project().cloned()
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
        let refresh = refresh_runtime.clone();
        stop_all_btn.connect_clicked(move |_| {
            let project = {
                let s = st.borrow();
                s.selected_project().cloned()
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
        let sidebar_ids = handles.sidebar_project_ids.clone();
        let refresh = refresh_ui.clone();
        sidebar_list.connect_row_selected(move |_, row| {
            if st.borrow().suppress_sidebar_signal {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let proj_id = usize::try_from(row.index())
                .ok()
                .and_then(|idx| sidebar_ids.borrow().get(idx).cloned());
            if let Some(proj_id) = proj_id {
                let changed = {
                    let mut s = st.borrow_mut();
                    if s.selected_project_id.as_deref() == Some(proj_id.as_str()) {
                        false
                    } else if let Some(proj) = s.config.projects.iter().find(|p| p.id == proj_id) {
                        let first_sid = proj.services.first().map(|svc| svc.id.clone());
                        s.selected_project_id = Some(proj_id);
                        s.selected_service_id = first_sid;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    refresh();
                }
            }
        });
    }

    // Buscador del sidebar (solo reconstruye la lista del sidebar).
    {
        let st = state.clone();
        let refresh = refresh_sidebar.clone();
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
            if let Err(err) = open::that_detached(&path) {
                toast(&format!("No se pudo abrir projects.toml: {err}"));
            }
        });
        window.add_action(&open_action);

        let reload_action = gio::SimpleAction::new("reload-config", None);
        let st = state.clone();
        let mgr = manager.clone();
        let agent_ctrl = agent_controller.clone();
        let refresh = refresh_ui.clone();
        let toast = show_toast.clone();
        reload_action.connect_activate(move |_, _| {
            let path = st.borrow().config_path.clone();
            match config::load_or_create(&path) {
                Ok(cfg) => {
                    {
                        let mut s = st.borrow_mut();
                        s.config = cfg;
                        s.config_load_error = None;
                        mgr.borrow_mut().prune_missing(&s.config);
                        let active_project_id = s.selected_project().map(|p| p.id.clone());
                        s.selected_project_id = active_project_id;
                        let sid_valid = s.selected_project().is_some_and(|p| {
                            s.selected_service_id
                                .as_deref()
                                .is_some_and(|id| p.services.iter().any(|svc| svc.id == id))
                        });
                        if !sid_valid {
                            s.selected_service_id = s
                                .selected_project()
                                .and_then(|p| p.services.first())
                                .map(|svc| svc.id.clone());
                        }
                    }
                    agent_ctrl.borrow_mut().invalidate();
                    toast("Configuración recargada.");
                    refresh();
                }
                Err(err) => {
                    let msg = err.to_string();
                    st.borrow_mut().config_load_error = Some(msg.clone());
                    toast(&msg);
                    refresh();
                }
            }
        });
        window.add_action(&reload_action);

        let stop_everything_action = gio::SimpleAction::new("stop-everything", None);
        let mgr = manager.clone();
        let refresh = refresh_runtime.clone();
        let toast = show_toast.clone();
        stop_everything_action.connect_activate(move |_, _| {
            mgr.borrow_mut().stop_all();
            toast("Todos los servicios han sido detenidos.");
            refresh();
        });
        window.add_action(&stop_everything_action);

        // Atajos de teclado estándar de GNOME.
        let new_project_action = gio::SimpleAction::new("new-project", None);
        {
            let open_new = open_new_project.clone();
            new_project_action.connect_activate(move |_, _| open_new());
        }
        window.add_action(&new_project_action);

        let focus_search_action = gio::SimpleAction::new("focus-search", None);
        {
            let entry = search_entry.clone();
            focus_search_action.connect_activate(move |_, _| {
                entry.grab_focus();
            });
        }
        window.add_action(&focus_search_action);

        let quit_action = gio::SimpleAction::new("quit-app", None);
        {
            let win = window.clone();
            quit_action.connect_activate(move |_, _| {
                win.close();
            });
        }
        window.add_action(&quit_action);

        app.set_accels_for_action("win.new-project", &["<Control>n"]);
        app.set_accels_for_action("win.focus-search", &["<Control>f"]);
        app.set_accels_for_action("win.reload-config", &["<Control>r"]);
        app.set_accels_for_action("win.quit-app", &["<Control>q"]);
    }

    // Detener limpiamente todos los procesos PTY al cerrar la ventana y liberar ciclos.
    let window_closed = Rc::new(Cell::new(false));
    {
        let mgr = manager.clone();
        let console_slot = console_select_slot.clone();
        let runtime_slot = runtime_refresh_slot.clone();
        let agent_slot = agent_refresh_slot.clone();
        let closed = window_closed.clone();
        let app_ref = app.clone();
        window.connect_close_request(move |_| {
            closed.set(true);
            *console_slot.borrow_mut() = None;
            *runtime_slot.borrow_mut() = None;
            *agent_slot.borrow_mut() = None;
            app_ref.remove_action("poll-events");
            mgr.borrow_mut().stop_all_blocking();
            let _ = terminal_launcher::reap_spawned_terminals();
            glib::Propagation::Proceed
        });
    }

    // Despertar reactivo sin polling: los hilos de fondo (PTY y Agentes CLI) coalescen
    // notificaciones en una sola activación de `app.poll-events` en el hilo principal de GTK.
    let wakeup_pending = Arc::new(AtomicBool::new(false));
    {
        let poll_action = gio::SimpleAction::new("poll-events", None);
        let mgr = manager.clone();
        let agent_ctrl = agent_controller.clone();
        let refresh_sb = refresh_sidebar.clone();
        let refresh_svc = refresh_services_and_console.clone();
        let refresh_ag = refresh_agent_panel.clone();
        let console_ref = console.clone();
        let closed = window_closed.clone();
        let pending = Arc::clone(&wakeup_pending);

        poll_action.connect_activate(move |_, _| {
            pending.store(false, Ordering::Release);
            if closed.get() {
                return;
            }
            let (status_changed, logs_changed, has_more) = mgr.borrow_mut().poll_events_detailed();
            let agent_changed = agent_ctrl.borrow_mut().poll();
            let _ = terminal_launcher::reap_spawned_terminals();

            if status_changed {
                refresh_sb();
                refresh_svc();
            } else if logs_changed {
                console_ref.render_logs(&mgr.borrow());
            }

            if agent_changed {
                refresh_ag();
            }

            if has_more && !pending.swap(true, Ordering::AcqRel) {
                glib::MainContext::default().invoke(move || {
                    if let Some(app) = gio::Application::default() {
                        app.activate_action("poll-events", None);
                    }
                });
            }
        });
        app.add_action(&poll_action);
    }

    let wakeup_cb: WakeupCallback = {
        let pending = Arc::clone(&wakeup_pending);
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                glib::MainContext::default().invoke(move || {
                    if let Some(app) = gio::Application::default() {
                        app.activate_action("poll-events", None);
                    }
                });
            }
        })
    };
    manager.borrow_mut().set_wakeup_callback(wakeup_cb.clone());
    agent_controller.borrow_mut().set_wakeup_callback(wakeup_cb);

    // Sincronizar dimensiones del PTY al cambiar el divisor o el tamaño de la ventana.
    let schedule_pty_resize: Rc<dyn Fn()> = {
        let console_ref = console.clone();
        let mgr = manager.clone();
        let closed = window_closed.clone();
        Rc::new(move || {
            let console_idle = console_ref.clone();
            let mgr_idle = mgr.clone();
            let closed_idle = closed.clone();
            glib::idle_add_local_once(move || {
                if !closed_idle.get() {
                    console_idle.sync_pty_size(&mgr_idle.borrow());
                }
            });
        })
    };
    {
        let cb = schedule_pty_resize.clone();
        paned.connect_position_notify(move |_| cb());
    }
    {
        let cb = schedule_pty_resize.clone();
        window.connect_default_width_notify(move |_| cb());
    }
    {
        let cb = schedule_pty_resize.clone();
        window.connect_default_height_notify(move |_| cb());
    }
    {
        let cb = schedule_pty_resize.clone();
        window.connect_maximized_notify(move |_| cb());
    }
    {
        let cb = schedule_pty_resize;
        window.connect_fullscreened_notify(move |_| cb());
    }

    refresh_ui();
    if let Some(err) = initial_error {
        show_toast(&err);
    }

    window.present();
}
