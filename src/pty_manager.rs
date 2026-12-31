use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::model::{ProjectConfig, ServiceConfig};

const MAX_LOG_LINES: usize = 3_000;
const MAX_LINE_BYTES: usize = 16 * 1024;
const LINE_TRUNCATED_SUFFIX: &str = " … [línea truncada]";
const EVENT_CHANNEL_CAPACITY: usize = 256;
const MAX_EVENTS_PER_TICK: usize = 128;
const DEFAULT_PTY_ROWS: u16 = 32;
const DEFAULT_PTY_COLS: u16 = 120;
const WAIT_FOR_PORT_TIMEOUT: Duration = Duration::from_secs(120);

/// Identificador único de un servicio dentro de un proyecto.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServiceKey {
    pub project_id: String,
    pub service_id: String,
}

impl ServiceKey {
    pub fn new(project_id: impl Into<String>, service_id: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
            service_id: service_id.into(),
        }
    }
}

/// Estado actual en tiempo de ejecución de un servicio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceStatus {
    Stopped,
    Starting,
    Running { pid: Option<u32> },
    Exited { code: u32 },
    Failed(String),
}

impl ServiceStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running { .. })
    }
}

/// Eventos enviados desde los hilos de fondo (lectura PTY / espera de salida)
/// hacia el hilo principal o la interfaz gráfica.
#[derive(Debug)]
enum ProcessEvent {
    Spawned {
        key: ServiceKey,
        run_id: u64,
        pid: Option<u32>,
        handle: ActiveHandle,
    },
    Output {
        key: ServiceKey,
        run_id: u64,
        chunk: String,
    },
    Exited {
        key: ServiceKey,
        run_id: u64,
        code: u32,
    },
    Failed {
        key: ServiceKey,
        run_id: u64,
        error: String,
    },
}

struct ActiveHandle {
    pid: Option<u32>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    exited: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl std::fmt::Debug for ActiveHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveHandle")
            .field("pid", &self.pid)
            .finish()
    }
}

/// Estado en memoria y buffer de consola de un servicio.
pub struct ServiceRuntime {
    pub status: ServiceStatus,
    pub logs: VecDeque<String>,
    pub log_revision: u64,
    pub total_committed_lines: u64,
    pub reset_version: u64,
    pending_line: String,
    pending_truncated: bool,
    pending_cr: bool,
    run_id: u64,
    cancel_start: Option<Arc<AtomicBool>>,
    handle: Option<ActiveHandle>,
}

impl Default for ServiceRuntime {
    fn default() -> Self {
        Self {
            status: ServiceStatus::Stopped,
            logs: VecDeque::new(),
            log_revision: 0,
            total_committed_lines: 0,
            reset_version: 0,
            pending_line: String::new(),
            pending_truncated: false,
            pending_cr: false,
            run_id: 0,
            cancel_start: None,
            handle: None,
        }
    }
}

impl ServiceRuntime {
    /// Agrega texto recibido del PTY manejando `\r\n` (incluso partido entre chunks),
    /// `\n`, sobrescrituras con `\r` y truncado de líneas excesivamente largas.
    fn push_output(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.log_revision = self.log_revision.wrapping_add(1);
        }
        let mut chars = chunk.chars().peekable();
        while let Some(ch) = chars.next() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    self.commit_pending_line();
                    continue;
                }
                // El `\r` anterior no fue seguido por `\n`: sobrescribe la línea actual.
                self.pending_line.clear();
                self.pending_truncated = false;
            }

            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        self.commit_pending_line();
                    } else if chars.peek().is_none() {
                        // Diferimos la decisión por si el siguiente chunk empieza con `\n`.
                        self.pending_cr = true;
                    } else {
                        // Sobrescribe la línea actual (típico en barras de progreso o spinners).
                        self.pending_line.clear();
                        self.pending_truncated = false;
                    }
                }
                '\n' | '\u{2028}' | '\u{2029}' => self.commit_pending_line(),
                _ => {
                    if !self.pending_truncated {
                        if self.pending_line.len() + ch.len_utf8() <= MAX_LINE_BYTES {
                            self.pending_line.push(ch);
                        } else {
                            self.pending_line.push_str(LINE_TRUNCATED_SUFFIX);
                            self.pending_truncated = true;
                        }
                    }
                }
            }
        }
    }

    fn push_system_line(&mut self, msg: impl Into<String>) {
        self.pending_cr = false;
        if !self.pending_line.is_empty() {
            self.commit_pending_line();
        }
        self.pending_truncated = false;
        self.push_line_capped(msg.into());
        self.log_revision = self.log_revision.wrapping_add(1);
    }

    fn commit_pending_line(&mut self) {
        let line = std::mem::take(&mut self.pending_line);
        self.pending_truncated = false;
        self.push_line_capped(line);
    }

    fn push_line_capped(&mut self, line: String) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
        self.total_committed_lines = self.total_committed_lines.wrapping_add(1);
    }

    pub fn pending_line(&self) -> &str {
        &self.pending_line
    }

    /// Devuelve todas las líneas completas más la línea parcial activa (ej. un prompt de contraseña SSH).
    pub fn visible_lines(&self) -> impl Iterator<Item = &str> {
        let pending = if self.pending_line.is_empty() {
            None
        } else {
            Some(self.pending_line.as_str())
        };
        self.logs.iter().map(String::as_str).chain(pending)
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
        self.logs.shrink_to_fit();
        self.pending_line.clear();
        self.pending_line.shrink_to_fit();
        self.pending_truncated = false;
        self.pending_cr = false;
        self.reset_version = self.reset_version.wrapping_add(1);
        self.log_revision = self.log_revision.wrapping_add(1);
    }
}

/// Callback opcional invocado desde hilos de fondo al encolar un nuevo evento PTY.
pub type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

/// Motor central de CoDeploy: gestiona el ciclo de vida, E/S y apagado limpio de cada PTY.
pub struct ProcessManager {
    runtimes: HashMap<ServiceKey, ServiceRuntime>,
    event_tx: SyncSender<ProcessEvent>,
    event_rx: Receiver<ProcessEvent>,
    next_run_id: u64,
    wakeup: Option<WakeupCallback>,
    in_flight_terminations: Vec<Arc<AtomicBool>>,
    in_flight_spawns: Vec<Arc<AtomicBool>>,
}

struct FlagOnDrop(Arc<AtomicBool>);

impl Drop for FlagOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessManager {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(EVENT_CHANNEL_CAPACITY);
        Self {
            runtimes: HashMap::new(),
            event_tx,
            event_rx,
            next_run_id: 1,
            wakeup: None,
            in_flight_terminations: Vec::new(),
            in_flight_spawns: Vec::new(),
        }
    }

    /// Registra un callback thread-safe para despertar a la UI cuando lleguen eventos PTY.
    pub fn set_wakeup_callback(&mut self, wakeup: WakeupCallback) {
        self.wakeup = Some(wakeup);
    }

    pub fn runtime(&self, key: &ServiceKey) -> Option<&ServiceRuntime> {
        self.runtimes.get(key)
    }

    pub fn status(&self, key: &ServiceKey) -> ServiceStatus {
        self.runtimes
            .get(key)
            .map(|r| r.status.clone())
            .unwrap_or(ServiceStatus::Stopped)
    }

    pub fn clear_logs(&mut self, key: &ServiceKey) {
        if let Some(rt) = self.runtimes.get_mut(key) {
            rt.clear_logs();
        }
    }

    /// Detiene y elimina del mapa el estado/logs de un servicio eliminado.
    pub fn remove_runtime(&mut self, key: &ServiceKey) {
        self.stop_service(key);
        self.runtimes.remove(key);
    }

    /// Detiene y elimina del mapa el estado/logs de todos los servicios de un proyecto.
    pub fn remove_project_runtimes(&mut self, project_id: &str) {
        let keys: Vec<ServiceKey> = self
            .runtimes
            .keys()
            .filter(|k| k.project_id == project_id)
            .cloned()
            .collect();
        for key in keys {
            self.remove_runtime(&key);
        }
    }

    /// Detiene y elimina cualquier runtime cuyo `(project_id, service_id)` ya no exista en `config`.
    pub fn prune_missing(&mut self, config: &crate::model::AppConfig) {
        let stale_keys: Vec<ServiceKey> = self
            .runtimes
            .keys()
            .filter(|key| {
                !config.projects.iter().any(|p| {
                    p.id == key.project_id && p.services.iter().any(|s| s.id == key.service_id)
                })
            })
            .cloned()
            .collect();
        for key in stale_keys {
            self.remove_runtime(&key);
        }
    }

    /// Inicia todos los servicios con `auto_start = true` de un proyecto respetando
    /// su `delay_ms` y su espera opcional de puerto local (`wait_for_port`).
    pub fn start_project(&mut self, project: &ProjectConfig) {
        for service in &project.services {
            if !service.auto_start {
                continue;
            }
            let key = ServiceKey::new(&project.id, &service.id);
            if !self.status(&key).is_active() {
                self.start_service_scheduled(
                    &project.id,
                    service,
                    service.delay_ms,
                    service.wait_for_port,
                    None,
                );
            }
        }
    }

    /// Detiene todos los servicios activos de un proyecto.
    pub fn stop_project(&mut self, project: &ProjectConfig) {
        for service in &project.services {
            let key = ServiceKey::new(&project.id, &service.id);
            if self.status(&key).is_active() {
                self.stop_service(&key);
            }
        }
    }

    /// Inicia un servicio individual de inmediato (sin esperar `delay_ms` ni `wait_for_port`).
    pub fn start_service(&mut self, project_id: &str, service: &ServiceConfig) {
        self.start_service_scheduled(project_id, service, 0, None, None);
    }

    /// Reinicia un servicio asegurando que la instancia previa termine por completo
    /// (en segundo plano, sin bloquear la UI) antes de lanzar la nueva.
    pub fn restart_service(&mut self, project_id: &str, service: &ServiceConfig) {
        let key = ServiceKey::new(project_id, &service.id);
        let previous_handle = if self.status(&key).is_active() {
            self.detach_service_handle(&key)
        } else {
            None
        };
        self.start_service_scheduled(project_id, service, 0, None, previous_handle);
    }

    fn start_service_scheduled(
        &mut self,
        project_id: &str,
        service: &ServiceConfig,
        delay_ms: u64,
        wait_for_port: Option<u16>,
        previous_handle: Option<ActiveHandle>,
    ) {
        self.start_service_scheduled_with_timeout(
            project_id,
            service,
            delay_ms,
            wait_for_port,
            WAIT_FOR_PORT_TIMEOUT,
            previous_handle,
        );
    }

    fn start_service_scheduled_with_timeout(
        &mut self,
        project_id: &str,
        service: &ServiceConfig,
        delay_ms: u64,
        wait_for_port: Option<u16>,
        wait_timeout: Duration,
        previous_handle: Option<ActiveHandle>,
    ) {
        let key = ServiceKey::new(project_id, &service.id);
        if self.status(&key).is_active() {
            if let Some(handle) = previous_handle {
                self.terminate_handle_tracked(handle);
            }
            return;
        }

        let run_id = self.next_run_id;
        self.next_run_id += 1;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let runtime = self.runtimes.entry(key.clone()).or_default();
        runtime.run_id = run_id;
        runtime.status = ServiceStatus::Starting;
        runtime.cancel_start = Some(Arc::clone(&cancel_flag));
        runtime.handle = None;

        if delay_ms > 0 {
            runtime.push_system_line(format!(
                "[CoDeploy] Esperando {delay_ms} ms antes de iniciar '{}'...",
                service.name
            ));
        }
        if let Some(port) = wait_for_port {
            runtime.push_system_line(format!(
                "[CoDeploy] Esperando a que el puerto local {port} esté abierto para '{}'...",
                service.name
            ));
        }
        if delay_ms == 0 && wait_for_port.is_none() {
            runtime.push_system_line(format!(
                "[CoDeploy] Iniciando '{}' en {}",
                service.name, service.cwd
            ));
        }

        let service_clone = service.clone();
        let tx = self.event_tx.clone();
        let wakeup = self.wakeup.clone();
        let term_done = previous_handle
            .as_ref()
            .map(|_| self.track_termination_flag());
        let spawn_settled = self.track_spawn_flag();

        thread::spawn(move || {
            let spawn_guard = FlagOnDrop(spawn_settled);
            if let Some(old_handle) = previous_handle {
                terminate_handles_blocking(vec![old_handle], None);
                if let Some(done) = term_done {
                    done.store(true, Ordering::Release);
                }
            }

            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }

            if delay_ms > 0 {
                let mut remaining = delay_ms;
                while remaining > 0 {
                    if cancel_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let step = remaining.min(50);
                    thread::sleep(Duration::from_millis(step));
                    remaining -= step;
                }
            }

            if let Some(port) = wait_for_port {
                let wait_started = Instant::now();
                let mut warned_slow = false;
                while !is_local_port_open(port) {
                    if cancel_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let elapsed = wait_started.elapsed();
                    if elapsed >= wait_timeout {
                        send_event(
                            &tx,
                            &wakeup,
                            ProcessEvent::Failed {
                                key,
                                run_id,
                                error: format!(
                                    "Tiempo de espera agotado ({} s) esperando el puerto local {port}.",
                                    wait_timeout.as_secs().max(1)
                                ),
                            },
                        );
                        return;
                    }
                    if !warned_slow && elapsed >= Duration::from_secs(30) {
                        warned_slow = true;
                        send_event(
                            &tx,
                            &wakeup,
                            ProcessEvent::Output {
                                key: key.clone(),
                                run_id,
                                chunk: format!(
                                    "[CoDeploy] El puerto local {port} sigue cerrado tras 30 s; verifica si el servicio dependiente falló.\n"
                                ),
                            },
                        );
                    }
                    thread::sleep(Duration::from_millis(180));
                }

                if cancel_flag.load(Ordering::Relaxed) {
                    return;
                }

                send_event(
                    &tx,
                    &wakeup,
                    ProcessEvent::Output {
                        key: key.clone(),
                        run_id,
                        chunk: format!(
                            "[CoDeploy] Puerto local {port} listo. Iniciando '{}' en {}...\n",
                            service_clone.name, service_clone.cwd
                        ),
                    },
                );
            }

            if cancel_flag.load(Ordering::Acquire) {
                return;
            }

            spawn_in_pty(
                key,
                run_id,
                &service_clone,
                cancel_flag,
                spawn_guard,
                tx,
                wakeup,
            );
        });
    }

    fn track_spawn_flag(&mut self) -> Arc<AtomicBool> {
        self.in_flight_spawns
            .retain(|flag| !flag.load(Ordering::Acquire));
        let settled = Arc::new(AtomicBool::new(false));
        self.in_flight_spawns.push(Arc::clone(&settled));
        settled
    }

    fn track_termination_flag(&mut self) -> Arc<AtomicBool> {
        self.in_flight_terminations
            .retain(|flag| !flag.load(Ordering::Acquire));
        let done = Arc::new(AtomicBool::new(false));
        self.in_flight_terminations.push(Arc::clone(&done));
        done
    }

    fn terminate_handle_tracked(&mut self, handle: ActiveHandle) {
        let done = self.track_termination_flag();
        thread::spawn(move || {
            terminate_handles_blocking(vec![handle], None);
            done.store(true, Ordering::Release);
        });
    }

    /// Detiene un servicio matando su grupo completo de procesos (PGID) para no dejar
    /// subprocesos o puertos huérfanos.
    pub fn stop_service(&mut self, key: &ServiceKey) {
        if let Some(handle) = self.detach_service_handle(key) {
            self.terminate_handle_tracked(handle);
        }
    }

    fn detach_service_handle(&mut self, key: &ServiceKey) -> Option<ActiveHandle> {
        let runtime = self.runtimes.get_mut(key)?;

        if let Some(cancel) = runtime.cancel_start.take() {
            cancel.store(true, Ordering::Release);
        }

        let had_active = runtime.status.is_active();
        let handle = runtime.handle.take();
        if let Some(h) = &handle {
            h.stopped.store(true, Ordering::Release);
        }

        if had_active {
            runtime.status = ServiceStatus::Stopped;
            runtime.push_system_line("[CoDeploy] Proceso detenido por el usuario.");
            // Avanzamos `run_id` para ignorar eventos tardíos de este proceso ya detenido.
            runtime.run_id = self.next_run_id;
            self.next_run_id += 1;
        }
        handle
    }

    /// Detiene absolutamente todos los procesos activos en segundo plano (sin bloquear la UI).
    pub fn stop_all(&mut self) {
        let keys: Vec<ServiceKey> = self.runtimes.keys().cloned().collect();
        for key in keys {
            self.stop_service(&key);
        }
    }

    /// Detiene todos los procesos activos esperando de forma síncrona (hasta ~600 ms en paralelo)
    /// antes de escalar a `SIGKILL`. Debe usarse al cerrar la aplicación o en `Drop`.
    pub fn stop_all_blocking(&mut self) {
        let keys: Vec<ServiceKey> = self.runtimes.keys().cloned().collect();
        let mut handles = Vec::new();
        for key in keys {
            if let Some(handle) = self.detach_service_handle(&key) {
                handles.push(handle);
            }
        }
        // Drenar también cualquier proceso recién nacido cuyo `Spawned` aún no se procesó.
        while let Ok(event) = self.event_rx.try_recv() {
            if let ProcessEvent::Spawned { handle, .. } = event {
                handles.push(handle);
            }
        }
        terminate_handles_blocking(handles, Some(&self.event_rx));

        // Esperar también a que finalice cualquier terminación o arranque previo en curso
        // (ej. durante `restart_service`, `stop_service` o un `spawn_in_pty` recién lanzado),
        // drenando el canal para capturar y terminar cualquier proceso recién nacido.
        self.in_flight_terminations
            .retain(|flag| !flag.load(Ordering::Acquire));
        self.in_flight_spawns
            .retain(|flag| !flag.load(Ordering::Acquire));
        if !self.in_flight_terminations.is_empty() || !self.in_flight_spawns.is_empty() {
            // `terminate_handles_blocking` puede tardar hasta 600 ms (SIGTERM) + 200 ms (SIGKILL),
            // así que damos margen suficiente para que termine limpiamente antes de salir.
            let deadline = Instant::now() + Duration::from_millis(1200);
            while Instant::now() < deadline {
                let mut late_handles = Vec::new();
                while let Ok(event) = self.event_rx.try_recv() {
                    if let ProcessEvent::Spawned { handle, .. } = event {
                        late_handles.push(handle);
                    }
                }
                if !late_handles.is_empty() {
                    terminate_handles_blocking(late_handles, Some(&self.event_rx));
                }
                let terminations_done = self
                    .in_flight_terminations
                    .iter()
                    .all(|flag| flag.load(Ordering::Acquire));
                let spawns_done = self
                    .in_flight_spawns
                    .iter()
                    .all(|flag| flag.load(Ordering::Acquire));
                if terminations_done && spawns_done {
                    // Drenado final por si el último `Spawned` llegó justo antes de marcar `settled`.
                    let mut final_handles = Vec::new();
                    while let Ok(event) = self.event_rx.try_recv() {
                        if let ProcessEvent::Spawned { handle, .. } = event {
                            final_handles.push(handle);
                        }
                    }
                    if !final_handles.is_empty() {
                        terminate_handles_blocking(final_handles, Some(&self.event_rx));
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            self.in_flight_terminations.clear();
            self.in_flight_spawns.clear();
        }
    }

    /// Envía texto interactivo al PTY del servicio (ej. contraseña SSH o respuesta a un prompt).
    pub fn send_input(&self, key: &ServiceKey, data: &str) -> Result<(), String> {
        let Some(runtime) = self.runtimes.get(key) else {
            return Err("El servicio no está activo.".into());
        };
        let Some(handle) = &runtime.handle else {
            return Err("El servicio todavía no tiene una terminal activa.".into());
        };
        let mut writer = handle
            .writer
            .lock()
            .map_err(|_| "No se pudo bloquear la entrada del PTY.".to_string())?;
        writer
            .write_all(data.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|err| format!("Error al escribir en la terminal: {err}"))
    }

    /// Envía `Ctrl+C` (carácter ETX `0x03`) al PTY activo.
    pub fn send_ctrl_c(&self, key: &ServiceKey) -> Result<(), String> {
        self.send_input(key, "\x03")
    }

    /// Redimensiona el PTY si existe un proceso activo y devuelve `true` si se aplicó.
    pub fn resize_pty(&self, key: &ServiceKey, cols: u16, rows: u16) -> bool {
        if let Some(runtime) = self.runtimes.get(key)
            && let Some(handle) = &runtime.handle
            && let Ok(master) = handle.master.lock()
        {
            return master
                .resize(PtySize {
                    rows: rows.max(5),
                    cols: cols.max(20),
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .is_ok();
        }
        false
    }

    /// Procesa todos los eventos pendientes de los hilos de fondo (no bloqueante).
    /// Devuelve `true` si hubo cambios de estado o nuevos logs.
    #[cfg(test)]
    pub fn poll_events(&mut self) -> bool {
        let (status_changed, logs_changed, has_more) = self.poll_events_detailed();
        status_changed || logs_changed || has_more
    }

    /// Procesa hasta `MAX_EVENTS_PER_TICK` eventos pendientes para no bloquear el hilo principal de GTK.
    /// Devuelve `(status_changed, logs_changed, has_more)`.
    pub fn poll_events_detailed(&mut self) -> (bool, bool, bool) {
        let mut status_changed = false;
        let mut logs_changed = false;
        let mut processed = 0usize;
        let mut has_more = false;
        let mut stale_handles = Vec::new();

        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                ProcessEvent::Spawned {
                    key,
                    run_id,
                    pid,
                    handle,
                } => {
                    if let Some(rt) = self.runtimes.get_mut(&key) {
                        if rt.run_id == run_id {
                            rt.status = ServiceStatus::Running { pid };
                            rt.handle = Some(handle);
                            rt.cancel_start = None;
                            status_changed = true;
                        } else {
                            // El usuario detuvo el servicio justo cuando terminaba de nacer.
                            handle.stopped.store(true, Ordering::Release);
                            stale_handles.push(handle);
                        }
                    } else {
                        handle.stopped.store(true, Ordering::Release);
                        stale_handles.push(handle);
                    }
                }
                ProcessEvent::Output { key, run_id, chunk } => {
                    if let Some(rt) = self.runtimes.get_mut(&key)
                        && rt.run_id == run_id
                    {
                        rt.push_output(&chunk);
                        logs_changed = true;
                    }
                }
                ProcessEvent::Exited { key, run_id, code } => {
                    if let Some(rt) = self.runtimes.get_mut(&key)
                        && rt.run_id == run_id
                    {
                        rt.handle = None;
                        rt.cancel_start = None;
                        rt.status = ServiceStatus::Exited { code };
                        rt.push_system_line(format!(
                            "[CoDeploy] Proceso finalizado (código de salida: {code})."
                        ));
                        status_changed = true;
                        logs_changed = true;
                    }
                }
                ProcessEvent::Failed { key, run_id, error } => {
                    if let Some(rt) = self.runtimes.get_mut(&key)
                        && rt.run_id == run_id
                    {
                        rt.handle = None;
                        rt.cancel_start = None;
                        rt.status = ServiceStatus::Failed(error.clone());
                        rt.push_system_line(format!("[CoDeploy ERROR] {error}"));
                        status_changed = true;
                        logs_changed = true;
                    }
                }
            }

            processed += 1;
            if processed >= MAX_EVENTS_PER_TICK {
                has_more = true;
                break;
            }
        }

        for handle in stale_handles {
            self.terminate_handle_tracked(handle);
        }

        (status_changed, logs_changed, has_more)
    }
}

impl Drop for ProcessManager {
    fn drop(&mut self) {
        self.stop_all_blocking();
    }
}

fn is_local_port_open(port: u16) -> bool {
    let timeout = Duration::from_millis(120);
    let ipv4 = SocketAddr::from(([127, 0, 0, 1], port));
    if TcpStream::connect_timeout(&ipv4, timeout).is_ok() {
        return true;
    }
    let ipv6 = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port));
    TcpStream::connect_timeout(&ipv6, timeout).is_ok()
}

fn send_event(
    tx: &SyncSender<ProcessEvent>,
    wakeup: &Option<WakeupCallback>,
    event: ProcessEvent,
) -> bool {
    if tx.send(event).is_ok() {
        if let Some(cb) = wakeup {
            cb();
        }
        true
    } else {
        false
    }
}

fn spawn_in_pty(
    key: ServiceKey,
    run_id: u64,
    service: &ServiceConfig,
    cancel_flag: Arc<AtomicBool>,
    spawn_guard: FlagOnDrop,
    tx: SyncSender<ProcessEvent>,
    wakeup: Option<WakeupCallback>,
) {
    if !Path::new(&service.cwd).is_dir() {
        send_event(
            &tx,
            &wakeup,
            ProcessEvent::Failed {
                key,
                run_id,
                error: format!("La carpeta de trabajo no existe: '{}'", service.cwd),
            },
        );
        return;
    }

    let pty_system = native_pty_system();
    let pair = match pty_system.openpty(PtySize {
        rows: DEFAULT_PTY_ROWS,
        cols: DEFAULT_PTY_COLS,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(err) => {
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Failed {
                    key,
                    run_id,
                    error: format!("No se pudo abrir un PTY del sistema: {err}"),
                },
            );
            return;
        }
    };

    let cmd = build_shell_command(service);
    let mut child = match pair.slave.spawn_command(cmd) {
        Ok(child) => child,
        Err(err) => {
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Failed {
                    key,
                    run_id,
                    error: format!("No se pudo ejecutar el comando: {err}"),
                },
            );
            return;
        }
    };

    // Cerramos el extremo esclavo en el proceso padre para detectar EOF limpiamente al salir el hijo.
    drop(pair.slave);

    let pid = child.process_id();
    if cancel_flag.load(Ordering::Acquire) {
        kill_pid_group_force(pid);
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    let mut reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(err) => {
            kill_pid_group_force(pid);
            let _ = child.kill();
            let _ = child.wait();
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Failed {
                    key,
                    run_id,
                    error: format!("No se pudo leer la salida del PTY: {err}"),
                },
            );
            return;
        }
    };

    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(err) => {
            kill_pid_group_force(pid);
            let _ = child.kill();
            let _ = child.wait();
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Failed {
                    key,
                    run_id,
                    error: format!("No se pudo abrir la entrada del PTY: {err}"),
                },
            );
            return;
        }
    };

    let killer = child.clone_killer();
    let exited = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    let handle = ActiveHandle {
        pid,
        writer: Arc::new(Mutex::new(writer)),
        master: Arc::new(Mutex::new(pair.master)),
        killer,
        exited: Arc::clone(&exited),
        stopped: Arc::clone(&stopped),
    };

    if let Err(mpsc::SendError(ProcessEvent::Spawned { handle, .. })) =
        tx.send(ProcessEvent::Spawned {
            key: key.clone(),
            run_id,
            pid,
            handle,
        })
    {
        // El ProcessManager ya fue destruido mientras nacía el hijo: terminamos el PGID de inmediato.
        terminate_handles_blocking(vec![handle], None);
        let _ = child.wait();
        return;
    }
    // El evento `Spawned` ya está en el canal: liberamos `spawn_guard` para que `stop_all_blocking`
    // pueda drenarlo y terminar el proceso si se está cerrando la aplicación.
    drop(spawn_guard);
    if let Some(cb) = &wakeup {
        cb();
    }

    // Hilo lector: transmite salida en vivo preservando caracteres UTF-8 multibyte entre lecturas.
    let mut buf = [0u8; 4096];
    let mut pending_utf8 = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // Si el servicio ya fue detenido, descartamos salida para no bloquearnos en `tx.send`.
                if stopped.load(Ordering::Acquire) {
                    continue;
                }
                let chunk = decode_utf8_chunk(&mut pending_utf8, &buf[..n]);
                if !chunk.is_empty()
                    && !send_event(
                        &tx,
                        &wakeup,
                        ProcessEvent::Output {
                            key: key.clone(),
                            run_id,
                            chunk,
                        },
                    )
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    if !stopped.load(Ordering::Acquire) {
        let trailing = flush_utf8_pending(&mut pending_utf8);
        if !trailing.is_empty() {
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Output {
                    key: key.clone(),
                    run_id,
                    chunk: trailing,
                },
            );
        }
    }

    // Esperamos el código de salida del proceso hijo sin bloquear ningún Mutex compartido.
    let wait_res = child.wait();
    exited.store(true, Ordering::Release);

    match wait_res {
        Ok(status) => {
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Exited {
                    key,
                    run_id,
                    code: status.exit_code(),
                },
            );
        }
        Err(err) => {
            send_event(
                &tx,
                &wakeup,
                ProcessEvent::Failed {
                    key,
                    run_id,
                    error: format!("Error al esperar finalización del proceso: {err}"),
                },
            );
        }
    }
}

/// Decodifica bytes entrantes preservando secuencias UTF-8 incompletas al final del chunk.
fn decode_utf8_chunk(pending: &mut Vec<u8>, incoming: &[u8]) -> String {
    pending.extend_from_slice(incoming);
    let mut out = String::new();
    let mut consumed = 0usize;

    while consumed < pending.len() {
        match std::str::from_utf8(&pending[consumed..]) {
            Ok(valid) => {
                out.push_str(valid);
                consumed = pending.len();
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    if let Ok(prefix) =
                        std::str::from_utf8(&pending[consumed..consumed + valid_up_to])
                    {
                        out.push_str(prefix);
                    }
                    consumed += valid_up_to;
                }
                if let Some(bad_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    consumed += bad_len;
                } else {
                    // Secuencia UTF-8 incompleta al final del buffer: conservar para la próxima lectura.
                    break;
                }
            }
        }
    }

    if consumed > 0 {
        pending.drain(..consumed);
    }
    out
}

fn flush_utf8_pending(pending: &mut Vec<u8>) -> String {
    if pending.is_empty() {
        return String::new();
    }
    let out = String::from_utf8_lossy(pending).into_owned();
    pending.clear();
    out
}

fn resolve_posix_shell(env_shell: Option<&str>) -> (String, &'static str) {
    if let Some(candidate) = env_shell.map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(candidate);
        let basename = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if path.is_file() {
            match basename {
                "bash" | "zsh" => return (candidate.to_string(), "-lc"),
                "sh" | "dash" | "ash" | "ksh" => return (candidate.to_string(), "-c"),
                _ => {}
            }
        }
    }

    if Path::new("/bin/bash").exists() {
        ("/bin/bash".to_string(), "-lc")
    } else {
        ("/bin/sh".to_string(), "-c")
    }
}

fn build_shell_command(service: &ServiceConfig) -> CommandBuilder {
    let mut cmd = if cfg!(unix) {
        let env_shell = std::env::var("SHELL").ok();
        let (shell, flag) = resolve_posix_shell(env_shell.as_deref());
        let mut builder = CommandBuilder::new(shell);
        builder.arg(flag);
        builder.arg(&service.command);
        builder
    } else {
        let mut builder = CommandBuilder::new("cmd");
        builder.args(["/C", &service.command]);
        builder
    };

    cmd.cwd(&service.cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for (k, v) in &service.env {
        if is_valid_env_key(k) {
            cmd.env(k, v);
        }
    }
    cmd
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && !key
            .chars()
            .any(|c| c.is_whitespace() || c == '=' || c == '\0')
}

fn kill_pid_group_force(pid: Option<u32>) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        if let Some(pid) = pid
            && pid > 0
            && pid <= i32::MAX as u32
        {
            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn terminate_handles_blocking(
    mut handles: Vec<ActiveHandle>,
    drain_rx: Option<&Receiver<ProcessEvent>>,
) {
    if handles.is_empty() {
        return;
    }

    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        // 1. Marcamos todos los handles como detenidos (para desbloquear lectores)
        //    y enviamos SIGTERM a todos los grupos de procesos válidos en paralelo.
        for handle in &handles {
            handle.stopped.store(true, Ordering::Release);
            if let Some(pid) = handle.pid
                && pid > 0
                && pid <= i32::MAX as u32
            {
                let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
            }
        }

        // 2. Damos un margen conjunto de hasta 600 ms para apagado limpio,
        //    drenando el canal acotado para desbloquear hilos lectores si estuviera lleno.
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if let Some(rx) = drain_rx {
                while let Ok(event) = rx.try_recv() {
                    if let ProcessEvent::Spawned { handle, .. } = event {
                        handle.stopped.store(true, Ordering::Release);
                        if let Some(pid) = handle.pid
                            && pid > 0
                            && pid <= i32::MAX as u32
                        {
                            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
                        }
                        handles.push(handle);
                    }
                }
            }
            if handles.iter().all(|h| h.exited.load(Ordering::Acquire)) {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }

        // 3. Forzamos SIGKILL en cualquier grupo que siga vivo.
        let mut sent_sigkill = false;
        for handle in &mut handles {
            if !handle.exited.load(Ordering::Acquire) {
                kill_pid_group_force(handle.pid);
                let _ = handle.killer.kill();
                sent_sigkill = true;
            }
        }

        // 4. Esperamos brevemente a que el kernel recolecte los procesos tras SIGKILL
        //    para evitar carreras de puerto ocupado (`EADDRINUSE`) en reinicios inmediatos.
        if sent_sigkill {
            let kill_deadline = Instant::now() + Duration::from_millis(200);
            while Instant::now() < kill_deadline {
                if let Some(rx) = drain_rx {
                    while let Ok(event) = rx.try_recv() {
                        if let ProcessEvent::Spawned { mut handle, .. } = event {
                            handle.stopped.store(true, Ordering::Release);
                            kill_pid_group_force(handle.pid);
                            let _ = handle.killer.kill();
                            handles.push(handle);
                        }
                    }
                }
                if handles.iter().all(|h| h.exited.load(Ordering::Acquire)) {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = drain_rx;
        for handle in &mut handles {
            if !handle.exited.load(Ordering::Acquire) {
                let _ = handle.killer.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Instant;

    fn make_service(id: &str, command: &str, delay_ms: u64) -> ServiceConfig {
        ServiceConfig {
            id: id.into(),
            name: id.into(),
            cwd: "/tmp".into(),
            command: command.into(),
            delay_ms,
            wait_for_port: None,
            auto_start: true,
            url: None,
            env: BTreeMap::new(),
        }
    }

    fn poll_until(
        manager: &mut ProcessManager,
        timeout_ms: u64,
        mut cond: impl FnMut(&ProcessManager) -> bool,
    ) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(timeout_ms) {
            manager.poll_events();
            if cond(manager) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        manager.poll_events();
        cond(manager)
    }

    #[test]
    fn runs_command_captures_output_and_exits() {
        let mut manager = ProcessManager::new();
        let svc = make_service("hello", "echo 'Hola desde PTY CoDeploy'", 0);
        let key = ServiceKey::new("demo", "hello");

        manager.start_service("demo", &svc);

        let done = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(done, "el servicio debería terminar con código 0");

        let output: String = manager
            .runtime(&key)
            .unwrap()
            .visible_lines()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            output.contains("Hola desde PTY CoDeploy"),
            "salida inesperada: {output}"
        );
    }

    #[test]
    fn supports_interactive_pty_input() {
        let mut manager = ProcessManager::new();
        let svc = make_service(
            "interactive",
            "read -r secreto && echo RECIBIDO:$secreto",
            0,
        );
        let key = ServiceKey::new("demo", "interactive");

        manager.start_service("demo", &svc);

        let running = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Running { .. })
        });
        assert!(running, "el servicio interactivo debería arrancar");

        // Pequeña espera para que `read` quede listo en bash.
        thread::sleep(Duration::from_millis(120));
        manager
            .send_input(&key, "clave123\n")
            .expect("debería enviar input al PTY");

        let finished = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(finished, "el servicio debería finalizar tras recibir input");

        let output: String = manager
            .runtime(&key)
            .unwrap()
            .visible_lines()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            output.contains("RECIBIDO:clave123"),
            "debería reflejar el texto enviado: {output}"
        );
    }

    #[test]
    fn stops_long_running_service_cleanly() {
        let mut manager = ProcessManager::new();
        let svc = make_service("sleeper", "echo LISTO && sleep 30", 0);
        let key = ServiceKey::new("demo", "sleeper");

        manager.start_service("demo", &svc);

        let ready = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("LISTO")))
                .unwrap_or(false)
        });
        assert!(ready, "el proceso largo debería imprimir LISTO");

        manager.stop_service(&key);
        assert_eq!(manager.status(&key), ServiceStatus::Stopped);
    }

    #[test]
    fn waits_for_tcp_port_before_spawning_service() {
        use std::net::TcpListener;

        // Reservamos un puerto efímero libre y lo cerramos temporalmente.
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let mut backend = make_service("backend", "echo BACKEND_ARRANCADO", 0);
        backend.wait_for_port = Some(port);

        let project = ProjectConfig {
            id: "ssh-demo".into(),
            name: "SSH Demo".into(),
            description: String::new(),
            cwd: None,
            services: vec![backend],
        };

        let mut manager = ProcessManager::new();
        let key = ServiceKey::new("ssh-demo", "backend");
        manager.start_project(&project);

        // Mientras el puerto siga cerrado, el servicio permanece en `Starting`.
        thread::sleep(Duration::from_millis(250));
        manager.poll_events();
        assert_eq!(manager.status(&key), ServiceStatus::Starting);

        // Abrimos el puerto (simulando que el túnel SSH terminó de conectar).
        let _listener = TcpListener::bind(("127.0.0.1", port)).expect("rebind test port");

        let done = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(done, "el servicio debería arrancar al abrirse el puerto");

        let output: String = manager
            .runtime(&key)
            .unwrap()
            .visible_lines()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            output.contains("BACKEND_ARRANCADO"),
            "salida esperada tras abrir puerto: {output}"
        );
    }

    #[test]
    fn preserves_split_multibyte_utf8_across_chunks() {
        let mut pending = Vec::new();
        let text = "Señal ✔ ⚡ lista";
        let bytes = text.as_bytes();
        // Partimos justo en medio de 'ñ' y de '✔'.
        let mut reconstructed = String::new();
        for chunk in bytes.chunks(2) {
            reconstructed.push_str(&decode_utf8_chunk(&mut pending, chunk));
        }
        reconstructed.push_str(&flush_utf8_pending(&mut pending));
        assert_eq!(reconstructed, text);
    }

    #[test]
    fn stop_all_blocking_kills_sigterm_ignoring_process() {
        let mut manager = ProcessManager::new();
        let svc = make_service("stubborn", "trap '' TERM; echo LISTO_TERCO; sleep 30", 0);
        let key = ServiceKey::new("demo", "stubborn");

        manager.start_service("demo", &svc);

        let ready = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("LISTO_TERCO")))
                .unwrap_or(false)
        });
        assert!(ready, "el proceso debería estar ejecutándose");

        let start = Instant::now();
        manager.stop_all_blocking();
        assert_eq!(manager.status(&key), ServiceStatus::Stopped);
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "stop_all_blocking no debería quedarse bloqueado"
        );
    }

    #[test]
    fn removes_runtime_entries_on_cleanup() {
        let mut manager = ProcessManager::new();
        let svc = make_service("ephemeral", "echo hola", 0);
        let key = ServiceKey::new("proj-a", "ephemeral");

        manager.start_service("proj-a", &svc);
        assert!(manager.runtime(&key).is_some());

        manager.remove_project_runtimes("proj-a");
        assert!(manager.runtime(&key).is_none());
    }

    #[test]
    fn handles_split_crlf_and_carriage_return_overwrites() {
        let mut rt = ServiceRuntime::default();
        // `\r\n` partido entre dos chunks no debe borrar la línea.
        rt.push_output("linea uno\r");
        rt.push_output("\nlinea dos\r\n");
        // `\r` sin `\n` sobrescribe la línea parcial (spinner/progreso).
        rt.push_output("cargando 10%\rcargando 100%");
        let lines: Vec<&str> = rt.visible_lines().collect();
        assert_eq!(lines, vec!["linea uno", "linea dos", "cargando 100%"]);
    }

    #[test]
    fn prune_missing_removes_stale_runtimes_only() {
        let mut manager = ProcessManager::new();
        let svc_keep = make_service("keep", "echo keep", 0);
        let svc_drop = make_service("drop", "echo drop", 0);
        let key_keep = ServiceKey::new("p1", "keep");
        let key_drop = ServiceKey::new("p1", "drop");

        manager.start_service("p1", &svc_keep);
        manager.start_service("p1", &svc_drop);

        let cfg = crate::model::AppConfig {
            projects: vec![ProjectConfig {
                id: "p1".into(),
                name: "P1".into(),
                description: String::new(),
                cwd: None,
                services: vec![svc_keep],
            }],
        };

        manager.prune_missing(&cfg);
        assert!(manager.runtime(&key_keep).is_some());
        assert!(manager.runtime(&key_drop).is_none());
    }

    #[test]
    fn restart_service_waits_for_previous_process_before_respawning() {
        let mut manager = ProcessManager::new();
        let svc = make_service("restartable", "echo V1 && sleep 30", 0);
        let key = ServiceKey::new("demo", "restartable");

        manager.start_service("demo", &svc);
        let started = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("V1")))
                .unwrap_or(false)
        });
        assert!(started);

        let svc_v2 = make_service("restartable", "echo V2_OK", 0);
        manager.restart_service("demo", &svc_v2);

        let finished = poll_until(&mut manager, 4000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(
            finished,
            "el servicio reiniciado debería completar con código 0"
        );

        let output: String = manager
            .runtime(&key)
            .unwrap()
            .visible_lines()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("V2_OK"), "salida inesperada: {output}");
    }

    #[test]
    fn resize_pty_returns_false_when_stopped_and_true_when_running() {
        let mut manager = ProcessManager::new();
        let svc = make_service("resizable", "echo READY && sleep 30", 0);
        let key = ServiceKey::new("demo", "resizable");

        assert!(!manager.resize_pty(&key, 100, 30));

        manager.start_service("demo", &svc);
        let running = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Running { .. })
        });
        assert!(running);
        assert!(manager.resize_pty(&key, 100, 30));

        manager.stop_all_blocking();
        assert!(!manager.resize_pty(&key, 90, 25));
    }

    #[test]
    fn stop_all_blocking_waits_for_in_flight_restart_termination() {
        let mut manager = ProcessManager::new();
        let svc = make_service("restarting", "trap '' TERM; echo READY_R && sleep 30", 0);
        let key = ServiceKey::new("demo", "restarting");

        manager.start_service("demo", &svc);
        let ready = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("READY_R")))
                .unwrap_or(false)
        });
        assert!(ready);

        // Disparamos reinicio e inmediatamente cerramos la aplicación.
        manager.restart_service("demo", &svc);
        let start = Instant::now();
        manager.stop_all_blocking();

        assert_eq!(manager.status(&key), ServiceStatus::Stopped);
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "stop_all_blocking debería completar en un plazo acotado"
        );
    }

    #[test]
    fn truncates_excessively_long_pending_lines_and_recovers_on_newline() {
        let mut rt = ServiceRuntime::default();
        let huge = "A".repeat(MAX_LINE_BYTES + 2_000);
        rt.push_output(&huge);
        assert!(rt.pending_line().ends_with(LINE_TRUNCATED_SUFFIX));
        assert!(rt.pending_line().len() <= MAX_LINE_BYTES + LINE_TRUNCATED_SUFFIX.len());

        rt.push_output("\nsegunda linea\n");
        let lines: Vec<&str> = rt.visible_lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(LINE_TRUNCATED_SUFFIX));
        assert_eq!(lines[1], "segunda linea");

        rt.clear_logs();
        assert!(rt.logs.is_empty());
        assert_eq!(rt.logs.capacity(), 0);
    }

    #[test]
    fn poll_events_detailed_respects_per_tick_budget() {
        let mut manager = ProcessManager::new();
        let key = ServiceKey::new("demo", "flood");
        let rt = manager.runtimes.entry(key.clone()).or_default();
        rt.run_id = 1;

        for i in 0..(MAX_EVENTS_PER_TICK + 10) {
            manager
                .event_tx
                .send(ProcessEvent::Output {
                    key: key.clone(),
                    run_id: 1,
                    chunk: format!("linea {i}\n"),
                })
                .expect("channel capacity accommodates test burst");
        }

        let (_, logs_changed_1, has_more_1) = manager.poll_events_detailed();
        assert!(logs_changed_1);
        assert!(has_more_1, "debe indicar que quedan eventos pendientes");
        assert_eq!(
            manager.runtime(&key).unwrap().logs.len(),
            MAX_EVENTS_PER_TICK
        );

        let (_, logs_changed_2, has_more_2) = manager.poll_events_detailed();
        assert!(logs_changed_2);
        assert!(!has_more_2);
        assert_eq!(
            manager.runtime(&key).unwrap().logs.len(),
            MAX_EVENTS_PER_TICK + 10
        );
    }

    #[test]
    fn stop_service_is_tracked_by_stop_all_blocking() {
        let mut manager = ProcessManager::new();
        let svc = make_service("stubborn-stop", "trap '' TERM; echo READY_S && sleep 30", 0);
        let key = ServiceKey::new("demo", "stubborn-stop");

        manager.start_service("demo", &svc);
        let ready = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("READY_S")))
                .unwrap_or(false)
        });
        assert!(ready);

        manager.stop_service(&key);
        assert!(
            !manager.in_flight_terminations.is_empty(),
            "stop_service debe registrar la terminación asíncrona"
        );
        manager.stop_all_blocking();
        assert!(manager.in_flight_terminations.is_empty());
    }

    #[test]
    fn resolves_posix_shell_safely_with_fallback() {
        let (sh, flag) = resolve_posix_shell(Some("/bin/sh"));
        assert_eq!(sh, "/bin/sh");
        assert_eq!(flag, "-c");

        let (fallback_sh, _) = resolve_posix_shell(Some("/usr/bin/nonexistent-fish-shell"));
        assert!(fallback_sh == "/bin/bash" || fallback_sh == "/bin/sh");
    }

    #[test]
    fn stale_exited_and_failed_events_do_not_trigger_status_change() {
        let mut manager = ProcessManager::new();
        let key = ServiceKey::new("demo", "stale");
        let rt = manager.runtimes.entry(key.clone()).or_default();
        rt.run_id = 5;
        rt.status = ServiceStatus::Running { pid: Some(1234) };

        manager
            .event_tx
            .send(ProcessEvent::Exited {
                key: key.clone(),
                run_id: 4,
                code: 1,
            })
            .unwrap();
        manager
            .event_tx
            .send(ProcessEvent::Failed {
                key: key.clone(),
                run_id: 3,
                error: "error obsoleto".into(),
            })
            .unwrap();

        let (status_changed, logs_changed, has_more) = manager.poll_events_detailed();
        assert!(!status_changed, "eventos obsoletos no deben marcar cambio");
        assert!(!logs_changed);
        assert!(!has_more);
        assert_eq!(
            manager.status(&key),
            ServiceStatus::Running { pid: Some(1234) }
        );
    }

    #[test]
    fn wait_for_port_fails_cleanly_after_timeout() {
        use std::net::TcpListener;

        let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = probe.local_addr().unwrap().port();
        drop(probe);

        let svc = make_service("timeout-svc", "echo NUNCA", 0);
        let key = ServiceKey::new("demo", "timeout-svc");

        let mut manager = ProcessManager::new();
        manager.start_service_scheduled_with_timeout(
            "demo",
            &svc,
            0,
            Some(closed_port),
            Duration::from_millis(250),
            None,
        );

        let failed = poll_until(
            &mut manager,
            3000,
            |m| matches!(m.status(&key), ServiceStatus::Failed(ref msg) if msg.contains("Tiempo de espera agotado")),
        );
        assert!(
            failed,
            "debería fallar al agotarse el tiempo de espera del puerto"
        );
    }

    #[test]
    fn injects_valid_env_vars_and_skips_malformed_keys() {
        let mut manager = ProcessManager::new();
        let mut svc = make_service("env-test", "echo ENV=$CODEPLOY_TEST_VAR", 0);
        svc.env.insert("CODEPLOY_TEST_VAR".into(), "valor42".into());
        svc.env.insert("BAD KEY".into(), "ignored".into());
        svc.env.insert("BAD=KEY".into(), "ignored".into());
        svc.env.insert(String::new(), "ignored".into());
        let key = ServiceKey::new("demo", "env-test");

        manager.start_service("demo", &svc);
        let done = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(done);

        let output: String = manager
            .runtime(&key)
            .unwrap()
            .visible_lines()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            output.contains("ENV=valor42"),
            "salida inesperada: {output}"
        );
    }

    #[test]
    fn splits_unicode_line_and_paragraph_separators_into_lines() {
        let mut rt = ServiceRuntime::default();
        rt.push_output("uno\u{2028}dos\u{2029}tres");
        let lines: Vec<&str> = rt.visible_lines().collect();
        assert_eq!(lines, vec!["uno", "dos", "tres"]);
        assert_eq!(rt.pending_line(), "tres");
    }

    #[test]
    fn stop_all_blocking_waits_for_in_flight_spawn_and_cleans_up() {
        let mut manager = ProcessManager::new();
        let svc = make_service("fast-stop", "sleep 30", 0);
        let key = ServiceKey::new("demo", "fast-stop");

        manager.start_service("demo", &svc);
        assert!(
            !manager.in_flight_spawns.is_empty(),
            "start_service debe registrar el arranque en vuelo"
        );

        // Detenemos inmediatamente antes de que llegue `ProcessEvent::Spawned`.
        manager.stop_all_blocking();
        assert_eq!(manager.status(&key), ServiceStatus::Stopped);
        assert!(manager.in_flight_spawns.is_empty());
    }

    #[test]
    fn send_ctrl_c_interrupts_running_process() {
        let mut manager = ProcessManager::new();
        let svc = make_service(
            "ctrlc",
            "trap 'echo SIGINT_OK; exit 0' INT; echo READY_INT; while :; do sleep 1; done",
            0,
        );
        let key = ServiceKey::new("demo", "ctrlc");

        manager.start_service("demo", &svc);
        let ready = poll_until(&mut manager, 3000, |m| {
            m.runtime(&key)
                .map(|r| r.visible_lines().any(|l| l.contains("READY_INT")))
                .unwrap_or(false)
        });
        assert!(ready);

        // Pequeño margen para asegurar que el bucle/sleep ya esté activo bajo carga en paralelo.
        thread::sleep(Duration::from_millis(80));
        manager.send_ctrl_c(&key).expect("send Ctrl+C");
        let done = poll_until(&mut manager, 3000, |m| {
            matches!(m.status(&key), ServiceStatus::Exited { code: 0 })
        });
        assert!(done, "el proceso debió recibir SIGINT y salir");
    }
}
