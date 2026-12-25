use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::model::{ProjectConfig, ServiceConfig};

const MAX_LOG_LINES: usize = 3_000;
const DEFAULT_PTY_ROWS: u16 = 32;
const DEFAULT_PTY_COLS: u16 = 120;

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
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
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
    pending_line: String,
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
            pending_line: String::new(),
            run_id: 0,
            cancel_start: None,
            handle: None,
        }
    }
}

impl ServiceRuntime {
    /// Agrega texto recibido del PTY manejando `\r\n`, `\n` y sobrescrituras con `\r`.
    fn push_output(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.log_revision = self.log_revision.wrapping_add(1);
        }
        let mut chars = chunk.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        self.commit_pending_line();
                    } else {
                        // Sobrescribe la línea actual (típico en barras de progreso o spinners).
                        self.pending_line.clear();
                    }
                }
                '\n' => self.commit_pending_line(),
                _ => self.pending_line.push(ch),
            }
        }
    }

    fn push_system_line(&mut self, msg: impl Into<String>) {
        if !self.pending_line.is_empty() {
            self.commit_pending_line();
        }
        self.push_line_capped(msg.into());
        self.log_revision = self.log_revision.wrapping_add(1);
    }

    fn commit_pending_line(&mut self) {
        let line = std::mem::take(&mut self.pending_line);
        self.push_line_capped(line);
    }

    fn push_line_capped(&mut self, line: String) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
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
        self.pending_line.clear();
        self.log_revision = self.log_revision.wrapping_add(1);
    }
}

/// Motor central de CoDeploy: gestiona el ciclo de vida, E/S y apagado limpio de cada PTY.
pub struct ProcessManager {
    runtimes: HashMap<ServiceKey, ServiceRuntime>,
    event_tx: Sender<ProcessEvent>,
    event_rx: Receiver<ProcessEvent>,
    next_run_id: u64,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessManager {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            runtimes: HashMap::new(),
            event_tx,
            event_rx,
            next_run_id: 1,
            wake_ui: None,
        }
    }

    /// Permite registrar un callback opcional para despertar una UI cuando llegue nueva salida.
    #[allow(dead_code)]
    pub fn set_wake_callback(&mut self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.wake_ui = Some(callback);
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
        self.start_service_scheduled(project_id, service, 0, None);
    }

    /// Reinicia un servicio (detiene si estaba activo y lo vuelve a lanzar).
    pub fn restart_service(&mut self, project_id: &str, service: &ServiceConfig) {
        let key = ServiceKey::new(project_id, &service.id);
        if self.status(&key).is_active() {
            self.stop_service(&key);
        }
        self.start_service_scheduled(project_id, service, 0, None);
    }

    fn start_service_scheduled(
        &mut self,
        project_id: &str,
        service: &ServiceConfig,
        delay_ms: u64,
        wait_for_port: Option<u16>,
    ) {
        let key = ServiceKey::new(project_id, &service.id);
        if self.status(&key).is_active() {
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
        let wake = self.wake_ui.clone();

        thread::spawn(move || {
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
                while !is_local_port_open(port) {
                    if cancel_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(180));
                }

                if cancel_flag.load(Ordering::Relaxed) {
                    return;
                }

                let _ = tx.send(ProcessEvent::Output {
                    key: key.clone(),
                    run_id,
                    chunk: format!(
                        "[CoDeploy] Puerto local {port} listo. Iniciando '{}' en {}...\n",
                        service_clone.name, service_clone.cwd
                    ),
                });
                if let Some(cb) = &wake {
                    cb();
                }
            }

            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }

            spawn_in_pty(key, run_id, &service_clone, tx, wake);
        });
    }

    /// Detiene un servicio matando su grupo completo de procesos (PGID) para no dejar
    /// subprocesos o puertos huérfanos.
    pub fn stop_service(&mut self, key: &ServiceKey) {
        let Some(runtime) = self.runtimes.get_mut(key) else {
            return;
        };

        if let Some(cancel) = runtime.cancel_start.take() {
            cancel.store(true, Ordering::Relaxed);
        }

        let had_active = runtime.status.is_active();
        if let Some(handle) = runtime.handle.take() {
            terminate_handle_async(handle);
        }

        if had_active {
            runtime.status = ServiceStatus::Stopped;
            runtime.push_system_line("[CoDeploy] Proceso detenido por el usuario.");
            // Avanzamos `run_id` para ignorar eventos tardíos de este proceso ya detenido.
            runtime.run_id = self.next_run_id;
            self.next_run_id += 1;
        }
    }

    /// Detiene absolutamente todos los procesos activos (útil al cerrar CoDeploy).
    pub fn stop_all(&mut self) {
        let keys: Vec<ServiceKey> = self.runtimes.keys().cloned().collect();
        for key in keys {
            self.stop_service(&key);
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

    /// Redimensiona el PTY si cambia el tamaño del panel de consola.
    #[allow(dead_code)]
    pub fn resize_pty(&self, key: &ServiceKey, cols: u16, rows: u16) {
        if let Some(runtime) = self.runtimes.get(key)
            && let Some(handle) = &runtime.handle
            && let Ok(master) = handle.master.lock()
        {
            let _ = master.resize(PtySize {
                rows: rows.max(5),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    /// Procesa todos los eventos pendientes de los hilos de fondo (no bloqueante).
    /// Devuelve `true` si hubo cambios de estado o nuevos logs.
    #[allow(dead_code)]
    pub fn poll_events(&mut self) -> bool {
        let (status_changed, logs_changed) = self.poll_events_detailed();
        status_changed || logs_changed
    }

    /// Igual que `poll_events`, pero separa si cambió el estado de algún servicio
    /// (`status_changed`) o si llegaron líneas de salida (`logs_changed`).
    pub fn poll_events_detailed(&mut self) -> (bool, bool) {
        let mut status_changed = false;
        let mut logs_changed = false;
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                ProcessEvent::Spawned {
                    key,
                    run_id,
                    pid,
                    handle,
                } => {
                    status_changed = true;
                    if let Some(rt) = self.runtimes.get_mut(&key) {
                        if rt.run_id == run_id {
                            rt.status = ServiceStatus::Running { pid };
                            rt.handle = Some(handle);
                            rt.cancel_start = None;
                        } else {
                            // El usuario detuvo el servicio justo cuando terminaba de nacer.
                            terminate_handle_async(handle);
                        }
                    } else {
                        terminate_handle_async(handle);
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
                    status_changed = true;
                    logs_changed = true;
                    if let Some(rt) = self.runtimes.get_mut(&key)
                        && rt.run_id == run_id
                    {
                        rt.handle = None;
                        rt.cancel_start = None;
                        rt.status = ServiceStatus::Exited { code };
                        rt.push_system_line(format!(
                            "[CoDeploy] Proceso finalizado (código de salida: {code})."
                        ));
                    }
                }
                ProcessEvent::Failed { key, run_id, error } => {
                    status_changed = true;
                    logs_changed = true;
                    if let Some(rt) = self.runtimes.get_mut(&key)
                        && rt.run_id == run_id
                    {
                        rt.handle = None;
                        rt.cancel_start = None;
                        rt.status = ServiceStatus::Failed(error.clone());
                        rt.push_system_line(format!("[CoDeploy ERROR] {error}"));
                    }
                }
            }
        }
        (status_changed, logs_changed)
    }
}

impl Drop for ProcessManager {
    fn drop(&mut self) {
        self.stop_all();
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

fn spawn_in_pty(
    key: ServiceKey,
    run_id: u64,
    service: &ServiceConfig,
    tx: Sender<ProcessEvent>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let notify = |wake: &Option<Arc<dyn Fn() + Send + Sync>>| {
        if let Some(cb) = wake {
            cb();
        }
    };

    if !Path::new(&service.cwd).is_dir() {
        let _ = tx.send(ProcessEvent::Failed {
            key,
            run_id,
            error: format!("La carpeta de trabajo no existe: '{}'", service.cwd),
        });
        notify(&wake);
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
            let _ = tx.send(ProcessEvent::Failed {
                key,
                run_id,
                error: format!("No se pudo abrir un PTY del sistema: {err}"),
            });
            notify(&wake);
            return;
        }
    };

    let cmd = build_shell_command(service);
    let child = match pair.slave.spawn_command(cmd) {
        Ok(child) => child,
        Err(err) => {
            let _ = tx.send(ProcessEvent::Failed {
                key,
                run_id,
                error: format!("No se pudo ejecutar el comando: {err}"),
            });
            notify(&wake);
            return;
        }
    };

    // Cerramos el extremo esclavo en el proceso padre para detectar EOF limpiamente al salir el hijo.
    drop(pair.slave);

    let pid = child.process_id();
    let mut reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(err) => {
            let _ = tx.send(ProcessEvent::Failed {
                key,
                run_id,
                error: format!("No se pudo leer la salida del PTY: {err}"),
            });
            notify(&wake);
            return;
        }
    };

    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(err) => {
            let _ = tx.send(ProcessEvent::Failed {
                key,
                run_id,
                error: format!("No se pudo abrir la entrada del PTY: {err}"),
            });
            notify(&wake);
            return;
        }
    };

    let child_arc = Arc::new(Mutex::new(child));
    let handle = ActiveHandle {
        pid,
        writer: Arc::new(Mutex::new(writer)),
        master: Arc::new(Mutex::new(pair.master)),
        child: Arc::clone(&child_arc),
    };

    let _ = tx.send(ProcessEvent::Spawned {
        key: key.clone(),
        run_id,
        pid,
        handle,
    });
    notify(&wake);

    // Hilo lector: transmite salida en vivo sin bloquear la interfaz.
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                if tx
                    .send(ProcessEvent::Output {
                        key: key.clone(),
                        run_id,
                        chunk,
                    })
                    .is_err()
                {
                    break;
                }
                notify(&wake);
            }
            Err(_) => break,
        }
    }

    // Esperamos el código de salida del proceso hijo.
    let exit_code = child_arc
        .lock()
        .ok()
        .and_then(|mut c| c.wait().ok())
        .map(|status| status.exit_code())
        .unwrap_or(0);

    let _ = tx.send(ProcessEvent::Exited {
        key,
        run_id,
        code: exit_code,
    });
    notify(&wake);
}

fn build_shell_command(service: &ServiceConfig) -> CommandBuilder {
    let mut cmd = if cfg!(unix) {
        let shell = if Path::new("/bin/bash").exists() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        let mut builder = CommandBuilder::new(shell);
        if shell.ends_with("bash") {
            builder.arg("-lc");
        } else {
            builder.arg("-c");
        }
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
        cmd.env(k, v);
    }
    cmd
}

fn terminate_handle_async(handle: ActiveHandle) {
    thread::spawn(move || {
        #[cfg(unix)]
        if let Some(pid) = handle.pid {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;

            let pgid = Pid::from_raw(pid as i32);
            let _ = killpg(pgid, Signal::SIGTERM);

            // Damos un pequeño margen para cierre limpio (ej. cerrar conexiones o túneles).
            for _ in 0..12 {
                if let Ok(mut child) = handle.child.lock()
                    && matches!(child.try_wait(), Ok(Some(_)))
                {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }

            // Si no cerró por las buenas, forzamos la terminación de todo el grupo.
            let _ = killpg(pgid, Signal::SIGKILL);
        }

        if let Ok(mut child) = handle.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    });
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
}
