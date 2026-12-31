use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use adw::prelude::*;
use gtk4::{self as gtk, glib};
use libadwaita as adw;

use crate::agents::{AgentAction, AgentError, AgentRegistry, AgentSession};
use crate::model::ProjectConfig;
use crate::pty_manager::WakeupCallback;
use crate::terminal_launcher;
use crate::ui::theme;

const MAX_SESSIONS_TO_LIST: usize = 10;
static REAP_TIMER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Estado de carga en segundo plano de las sesiones del agente CLI para el proyecto activo.
#[derive(Debug, Clone)]
pub enum SessionsLoadState {
    Idle,
    Loading,
    Loaded(Vec<AgentSession>),
    Error(AgentError),
}

struct SessionsResponse {
    request_id: u64,
    result: Result<Vec<AgentSession>, AgentError>,
}

/// Controlador no bloqueante que consulta sesiones del agente en un hilo secundario
/// y coordina el lanzamiento en la terminal del sistema.
pub struct AgentPanelController {
    registry: AgentRegistry,
    selected_agent_id: String,
    loaded_key: Option<(String, String, String)>,
    state: SessionsLoadState,
    request_id: u64,
    tx: Sender<SessionsResponse>,
    rx: Receiver<SessionsResponse>,
    wakeup: Option<WakeupCallback>,
}

impl Default for AgentPanelController {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentPanelController {
    pub fn new() -> Self {
        let registry = AgentRegistry::new();
        let selected_agent_id = registry.default_agent().id().to_string();
        let (tx, rx) = mpsc::channel();
        Self {
            registry,
            selected_agent_id,
            loaded_key: None,
            state: SessionsLoadState::Idle,
            request_id: 0,
            tx,
            rx,
            wakeup: None,
        }
    }

    /// Registra un callback thread-safe para despertar a la UI al recibir sesiones del agente.
    pub fn set_wakeup_callback(&mut self, wakeup: WakeupCallback) {
        self.wakeup = Some(wakeup);
    }

    pub fn active_agent_name(&self) -> &'static str {
        self.registry
            .get(&self.selected_agent_id)
            .unwrap_or_else(|| self.registry.default_agent())
            .display_name()
    }

    pub fn active_agent_binary(&self) -> &'static str {
        self.registry
            .get(&self.selected_agent_id)
            .unwrap_or_else(|| self.registry.default_agent())
            .binary_name()
    }

    pub fn selected_agent_id(&self) -> &str {
        &self.selected_agent_id
    }

    pub fn set_selected_agent(&mut self, agent_id: &str) -> bool {
        if self.selected_agent_id != agent_id && self.registry.get(agent_id).is_some() {
            self.selected_agent_id = agent_id.to_string();
            self.loaded_key = None;
            true
        } else {
            false
        }
    }

    pub fn available_agents(&self) -> Vec<(&'static str, &'static str)> {
        self.registry
            .agents()
            .iter()
            .map(|a| (a.id(), a.display_name()))
            .collect()
    }

    pub fn active_list_command_label(&self) -> String {
        self.registry
            .get(&self.selected_agent_id)
            .unwrap_or_else(|| self.registry.default_agent())
            .list_command_label(MAX_SESSIONS_TO_LIST)
    }

    pub fn active_resume_command_preview(&self, session_id: &str) -> String {
        let agent = self
            .registry
            .get(&self.selected_agent_id)
            .unwrap_or_else(|| self.registry.default_agent());
        let mut parts =
            agent.build_launch_command(&AgentAction::ResumeSession(session_id.to_string()));
        if let Some(first) = parts.first_mut() {
            *first = agent.binary_name().to_string();
        }
        parts.join(" ")
    }

    pub fn state(&self) -> &SessionsLoadState {
        &self.state
    }

    /// Inicia una carga en segundo plano si cambió el proyecto, la ruta o el agente activo.
    pub fn ensure_loaded(&mut self, project_id: &str, cwd: Option<&str>) {
        let Some(cwd) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
            self.loaded_key = None;
            self.request_id = self.request_id.wrapping_add(1);
            self.state = SessionsLoadState::Idle;
            return;
        };

        let key = (
            project_id.to_string(),
            self.selected_agent_id.clone(),
            cwd.to_string(),
        );
        if self.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.reload(project_id, cwd);
    }

    /// Fuerza la recarga de sesiones en segundo plano para `(project_id, cwd)`.
    pub fn reload(&mut self, project_id: &str, cwd: &str) {
        self.request_id = self.request_id.wrapping_add(1);
        let req_id = self.request_id;
        self.loaded_key = Some((
            project_id.to_string(),
            self.selected_agent_id.clone(),
            cwd.to_string(),
        ));
        self.state = SessionsLoadState::Loading;

        let agent = self
            .registry
            .get(&self.selected_agent_id)
            .unwrap_or_else(|| self.registry.default_agent());
        let cwd_path = PathBuf::from(cwd);
        let tx = self.tx.clone();
        let wakeup = self.wakeup.clone();

        thread::spawn(move || {
            let result = agent.list_sessions(&cwd_path, MAX_SESSIONS_TO_LIST);
            if tx
                .send(SessionsResponse {
                    request_id: req_id,
                    result,
                })
                .is_ok()
                && let Some(cb) = &wakeup
            {
                cb();
            }
        });
    }

    /// Invalida el caché actual y libera sesiones en memoria (útil tras editar, eliminar o recargar `projects.toml`).
    pub fn invalidate(&mut self) {
        self.loaded_key = None;
        self.state = SessionsLoadState::Idle;
    }

    /// Procesa respuestas pendientes del hilo de fondo sin bloquear la UI.
    /// Devuelve `true` si el estado cambió y conviene refrescar la interfaz.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(resp) = self.rx.try_recv() {
            if resp.request_id != self.request_id {
                continue;
            }
            self.state = match resp.result {
                Ok(sessions) => SessionsLoadState::Loaded(sessions),
                Err(err) => SessionsLoadState::Error(err),
            };
            changed = true;
        }
        changed
    }

    /// Lanza el agente CLI activo en una nueva terminal del sistema en `cwd`.
    pub fn launch(&self, cwd: &str, action: &AgentAction) -> Result<(String, String), AgentError> {
        let agent_name = self.active_agent_name().to_string();
        let terminal = self.registry.launch_in_terminal(
            &self.selected_agent_id,
            &PathBuf::from(cwd),
            action,
        )?;
        Ok((agent_name, terminal))
    }
}

/// Construye la vista dedicada de Agente IA (barra superior fija + lista de sesiones a pantalla completa).
/// Solo dispara la carga en segundo plano cuando `should_load` es `true` (pestaña visible).
pub fn build_agent_view(
    project: &ProjectConfig,
    controller: Rc<RefCell<AgentPanelController>>,
    should_load: bool,
    on_refresh: Rc<dyn Fn()>,
    on_notify: Rc<dyn Fn(&str)>,
) -> gtk::Box {
    let cwd = project.effective_cwd().map(str::to_string);
    if should_load {
        controller
            .borrow_mut()
            .ensure_loaded(&project.id, cwd.as_deref());
    }

    let (agent_name, agent_binary, selected_agent_id, agents_list, list_cmd_label, state) = {
        let ctrl = controller.borrow();
        (
            ctrl.active_agent_name(),
            ctrl.active_agent_binary(),
            ctrl.selected_agent_id().to_string(),
            ctrl.available_agents(),
            ctrl.active_list_command_label(),
            ctrl.state().clone(),
        )
    };

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);

    // --- CABECERA FIJA (siempre visible, sin necesidad de scroll) ---
    let top_bar_inner = gtk::Box::new(gtk::Orientation::Vertical, 12);
    top_bar_inner.set_margin_top(14);
    top_bar_inner.set_margin_bottom(14);
    top_bar_inner.set_margin_start(20);
    top_bar_inner.set_margin_end(20);

    // Fila 1: Selector de agente a la izquierda + carpeta de trabajo del proyecto a la derecha.
    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    top_row.set_valign(gtk::Align::Center);

    if agents_list.len() > 1 {
        let switcher = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        switcher.add_css_class("linked");
        for (agent_id, display_name) in agents_list {
            let is_selected = agent_id == selected_agent_id;
            let btn = gtk::ToggleButton::builder()
                .label(display_name)
                .active(is_selected)
                .tooltip_text(format!("Usar {display_name} en este proyecto"))
                .build();
            let ctrl = controller.clone();
            let refresh = on_refresh.clone();
            btn.connect_clicked(move |b| {
                if b.is_active() {
                    if ctrl.borrow_mut().set_selected_agent(agent_id) {
                        refresh();
                    }
                } else {
                    b.set_active(true);
                }
            });
            switcher.append(&btn);
        }
        top_row.append(&switcher);
    }

    let spacer_top = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer_top.set_hexpand(true);
    top_row.append(&spacer_top);

    let cwd_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    cwd_box.set_valign(gtk::Align::Center);
    cwd_box.add_css_class("meta-pill");
    let folder_icon = gtk::Image::from_icon_name("folder-open-symbolic");
    folder_icon.set_pixel_size(14);
    let cwd_text = cwd
        .as_deref()
        .map(theme::shorten_home_path)
        .unwrap_or_else(|| "Sin carpeta configurada".into());
    let cwd_lbl = gtk::Label::builder()
        .label(&cwd_text)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(44)
        .tooltip_text(cwd.as_deref().unwrap_or("Sin carpeta de trabajo"))
        .build();
    cwd_box.append(&folder_icon);
    cwd_box.append(&cwd_lbl);
    top_row.append(&cwd_box);
    top_bar_inner.append(&top_row);

    // Fila 2: Acciones rápidas claras y espaciosas.
    let actions_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions_row.set_valign(gtk::Align::Center);

    let has_cwd = cwd.is_some();

    let new_btn = build_icon_label_button(
        "utilities-terminal-symbolic",
        "Nueva sesión",
        &format!("Abrir terminal en el proyecto ejecutando '{agent_binary}'"),
        &["suggested-action"],
        has_cwd,
    );
    {
        let ctrl = controller.clone();
        let cwd_opt = cwd.clone();
        let notify = on_notify.clone();
        new_btn.connect_clicked(move |_| {
            if let Some(dir) = cwd_opt.as_deref() {
                launch_with_toast(&ctrl, dir, &AgentAction::NewSession, &notify);
            }
        });
    }

    let continue_btn = build_icon_label_button(
        "media-playback-start-symbolic",
        "Continuar última",
        &format!("Abrir terminal en el proyecto ejecutando '{agent_binary} --continue'"),
        &[],
        has_cwd,
    );
    {
        let ctrl = controller.clone();
        let cwd_opt = cwd.clone();
        let notify = on_notify.clone();
        continue_btn.connect_clicked(move |_| {
            if let Some(dir) = cwd_opt.as_deref() {
                launch_with_toast(&ctrl, dir, &AgentAction::ContinueLast, &notify);
            }
        });
    }

    let actions_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    actions_spacer.set_hexpand(true);

    let refresh_btn = build_icon_label_button(
        "view-refresh-symbolic",
        "Actualizar",
        "Volver a listar conversaciones",
        &["flat"],
        has_cwd && !matches!(state, SessionsLoadState::Loading),
    );
    {
        let ctrl = controller.clone();
        let pid = project.id.clone();
        let cwd_opt = cwd.clone();
        let refresh = on_refresh.clone();
        refresh_btn.connect_clicked(move |_| {
            if let Some(dir) = cwd_opt.as_deref() {
                ctrl.borrow_mut().reload(&pid, dir);
                refresh();
            }
        });
    }

    actions_row.append(&new_btn);
    actions_row.append(&continue_btn);
    actions_row.append(&actions_spacer);
    actions_row.append(&refresh_btn);
    top_bar_inner.append(&actions_row);

    let top_clamp = adw::Clamp::builder()
        .maximum_size(920)
        .child(&top_bar_inner)
        .build();
    let top_surface = gtk::Box::new(gtk::Orientation::Vertical, 0);
    top_surface.add_css_class("agent-toolbar-surface");
    top_surface.append(&top_clamp);
    root.append(&top_surface);

    // --- LISTA DE CONVERSACIONES (ocupa toda la altura restante) ---
    let scope_note = if selected_agent_id == "agy" {
        " (historial global de agy; se reanuda en la carpeta del proyecto)"
    } else {
        ""
    };
    let sessions_description = match &state {
        SessionsLoadState::Loaded(list) if !list.is_empty() => {
            format!(
                "{} {} · Haz clic en una conversación para reanudarla en tu terminal{scope_note}",
                list.len(),
                if list.len() == 1 {
                    "sesión"
                } else {
                    "sesiones"
                }
            )
        }
        _ => format!("Historial reciente de {agent_name}{scope_note}"),
    };

    let group = adw::PreferencesGroup::builder()
        .title("Conversaciones recientes")
        .description(sessions_description)
        .build();

    match state {
        SessionsLoadState::Idle => {
            let row = adw::ActionRow::builder()
                .title("Sin carpeta de trabajo configurada")
                .subtitle("Edita el proyecto y asigna una carpeta para listar sesiones.")
                .build();
            let icon = gtk::Image::from_icon_name("dialog-information-symbolic");
            icon.add_css_class("dim-label");
            row.add_prefix(&icon);
            group.add(&row);
        }
        SessionsLoadState::Loading => {
            let row = adw::ActionRow::builder()
                .title(format!("Cargando sesiones de {agent_name}..."))
                .subtitle(format!("Ejecutando {list_cmd_label}"))
                .build();
            let spinner = gtk::Spinner::new();
            spinner.start();
            row.add_prefix(&spinner);
            group.add(&row);
        }
        SessionsLoadState::Error(err) => {
            let (title, subtitle) = match &err {
                AgentError::NotInstalled {
                    agent_name: name,
                    binary,
                } => (
                    format!("{name} no está instalado"),
                    format!(
                        "No se encontró '{binary}' en PATH. Instálalo para listar y reanudar conversaciones."
                    ),
                ),
                AgentError::InvalidDirectory(path) => (
                    "Carpeta de trabajo no encontrada".to_string(),
                    format!("Verifica la ruta del proyecto: {path}"),
                ),
                _ => (
                    format!("No se pudieron listar sesiones de {agent_name}"),
                    err.to_string(),
                ),
            };

            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&title))
                .subtitle(glib::markup_escape_text(&subtitle))
                .build();
            let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
            icon.add_css_class("warning");
            row.add_prefix(&icon);
            group.add(&row);
        }
        SessionsLoadState::Loaded(sessions) if sessions.is_empty() => {
            let row = adw::ActionRow::builder()
                .title("No hay sesiones previas en este proyecto")
                .subtitle(format!(
                    "Pulsa «Nueva sesión» para iniciar tu primera conversación con {agent_name}."
                ))
                .build();
            let icon = gtk::Image::from_icon_name("dialog-information-symbolic");
            icon.add_css_class("dim-label");
            row.add_prefix(&icon);
            group.add(&row);
        }
        SessionsLoadState::Loaded(sessions) => {
            for session in sessions {
                let title_escaped = glib::markup_escape_text(&session.title);
                let subtitle_text = format!("{}  ·  {}", session.date_label, session.id);
                let subtitle_escaped = glib::markup_escape_text(&subtitle_text);
                let resume_preview = controller
                    .borrow()
                    .active_resume_command_preview(&session.id);

                let row = adw::ActionRow::builder()
                    .title(title_escaped)
                    .subtitle(subtitle_escaped)
                    .subtitle_lines(1)
                    .title_lines(1)
                    .activatable(has_cwd)
                    .tooltip_text(format!("Reanudar sesión ({resume_preview})"))
                    .build();

                let prefix_icon = gtk::Image::from_icon_name("utilities-terminal-symbolic");
                prefix_icon.add_css_class("dim-label");
                row.add_prefix(&prefix_icon);

                let resume_pill = gtk::Label::builder()
                    .label("Reanudar")
                    .valign(gtk::Align::Center)
                    .css_classes(["meta-pill", "agent-resume-pill"])
                    .build();
                row.add_suffix(&resume_pill);

                let arrow = gtk::Image::from_icon_name("go-next-symbolic");
                arrow.add_css_class("dim-label");
                row.add_suffix(&arrow);

                if let Some(dir) = cwd.clone() {
                    let ctrl = controller.clone();
                    let sid = session.id.clone();
                    let notify = on_notify.clone();
                    row.connect_activated(move |_| {
                        launch_with_toast(
                            &ctrl,
                            &dir,
                            &AgentAction::ResumeSession(sid.clone()),
                            &notify,
                        );
                    });
                }

                group.add(&row);
            }
        }
    }

    let list_body = gtk::Box::new(gtk::Orientation::Vertical, 16);
    list_body.set_margin_top(16);
    list_body.set_margin_bottom(20);
    list_body.set_margin_start(20);
    list_body.set_margin_end(20);
    list_body.append(&group);

    let list_clamp = adw::Clamp::builder()
        .maximum_size(920)
        .child(&list_body)
        .build();

    let list_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list_clamp)
        .build();

    root.append(&list_scroll);
    root
}

fn build_icon_label_button(
    icon_name: &str,
    label: &str,
    tooltip: &str,
    css_classes: &[&str],
    sensitive: bool,
) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    let lbl = gtk::Label::new(Some(label));
    content.append(&icon);
    content.append(&lbl);

    let btn = gtk::Button::builder()
        .child(&content)
        .tooltip_text(tooltip)
        .sensitive(sensitive)
        .build();
    for class in css_classes {
        btn.add_css_class(class);
    }
    btn
}

fn launch_with_toast(
    controller: &Rc<RefCell<AgentPanelController>>,
    cwd: &str,
    action: &AgentAction,
    on_notify: &Rc<dyn Fn(&str)>,
) {
    match controller.borrow().launch(cwd, action) {
        Ok((agent_name, terminal)) => {
            let desc = match action {
                AgentAction::NewSession => {
                    format!("Abriendo nueva sesión de {agent_name} en {terminal}.")
                }
                AgentAction::ContinueLast => {
                    format!("Continuando última sesión de {agent_name} en {terminal}.")
                }
                AgentAction::ResumeSession(id) => {
                    format!("Reanudando sesión {id} de {agent_name} en {terminal}.")
                }
            };
            on_notify(&desc);
            if !REAP_TIMER_ACTIVE.swap(true, Ordering::AcqRel) {
                glib::timeout_add_seconds_local(5, || {
                    if terminal_launcher::reap_spawned_terminals() {
                        glib::ControlFlow::Continue
                    } else {
                        REAP_TIMER_ACTIVE.store(false, Ordering::Release);
                        glib::ControlFlow::Break
                    }
                });
            }
        }
        Err(err) => {
            on_notify(&err.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_discards_stale_responses_and_invalidates_cleanly() {
        let mut ctrl = AgentPanelController::new();
        ctrl.request_id = 5;

        ctrl.tx
            .send(SessionsResponse {
                request_id: 4,
                result: Ok(vec![AgentSession {
                    id: "old".into(),
                    title: "Vieja".into(),
                    updated_at_ms: None,
                    date_label: "ayer".into(),
                }]),
            })
            .unwrap();
        assert!(
            !ctrl.poll(),
            "respuestas con request_id antiguo deben descartarse"
        );
        assert!(matches!(ctrl.state(), SessionsLoadState::Idle));

        ctrl.tx
            .send(SessionsResponse {
                request_id: 5,
                result: Ok(vec![AgentSession {
                    id: "fresh".into(),
                    title: "Actual".into(),
                    updated_at_ms: None,
                    date_label: "hace 1 min".into(),
                }]),
            })
            .unwrap();
        assert!(ctrl.poll());
        assert!(
            matches!(ctrl.state(), SessionsLoadState::Loaded(list) if list.len() == 1 && list[0].id == "fresh")
        );

        ctrl.invalidate();
        assert!(matches!(ctrl.state(), SessionsLoadState::Idle));
        assert!(ctrl.loaded_key.is_none());
    }

    #[test]
    fn controller_switches_known_agent_and_rejects_unknown() {
        let mut ctrl = AgentPanelController::new();
        assert!(!ctrl.set_selected_agent("desconocido"));
        let other = if ctrl.selected_agent_id() == "agy" {
            "opencode"
        } else {
            "agy"
        };
        assert!(ctrl.set_selected_agent(other));
        assert_eq!(ctrl.selected_agent_id(), other);
        assert!(!ctrl.set_selected_agent(other));
    }
}
