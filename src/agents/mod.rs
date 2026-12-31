pub mod agy;
pub mod opencode;

use std::env;
use std::fmt;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agents::agy::AgyAgent;
use crate::agents::opencode::OpenCodeAgent;
use crate::terminal_launcher;

pub(crate) const AGENT_LIST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_AGENT_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

/// Representa una conversación/sesión previa de un agente CLI dentro de un proyecto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    pub updated_at_ms: Option<i64>,
    pub date_label: String,
}

/// Acciones soportadas para lanzar un agente CLI en la terminal del sistema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    NewSession,
    ContinueLast,
    ResumeSession(String),
}

/// Errores estructurados al listar sesiones o lanzar un agente CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    InvalidDirectory(String),
    NotInstalled {
        agent_name: String,
        binary: String,
    },
    CommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    ParseError(String),
    LaunchError(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDirectory(path) => {
                write!(f, "La carpeta del proyecto no existe: '{path}'")
            }
            Self::NotInstalled { agent_name, binary } => write!(
                f,
                "{agent_name} no está instalado o no se encontró '{binary}' en PATH."
            ),
            Self::CommandFailed {
                command,
                code,
                stderr,
            } => {
                let code_txt = code.map(|c| format!(" (código {c})")).unwrap_or_default();
                let detail = stderr.trim();
                if detail.is_empty() {
                    write!(f, "Falló '{command}'{code_txt}.")
                } else {
                    write!(f, "Falló '{command}'{code_txt}: {detail}")
                }
            }
            Self::ParseError(msg) => {
                write!(f, "No se pudo interpretar la salida de sesiones: {msg}")
            }
            Self::LaunchError(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AgentError {}

/// Contrato extensible para integrar agentes de IA por CLI (OpenCode, Claude Code, Codex, etc.).
pub trait CliAgent: Send + Sync {
    /// Identificador estable interno (ej. `"opencode"`, `"claude"`, `"codex"`).
    fn id(&self) -> &'static str;

    /// Nombre visible para la interfaz (ej. `"OpenCode"`).
    fn display_name(&self) -> &'static str;

    /// Nombre del binario CLI esperado (ej. `"opencode"`, `"agy"`).
    fn binary_name(&self) -> &'static str;

    /// Indica si el binario del agente está disponible en el sistema.
    fn is_installed(&self) -> bool;

    /// Descripción legible del comando usado para listar sesiones (útil en mensajes de estado).
    fn list_command_label(&self, limit: usize) -> String;

    /// Lista las últimas `limit` sesiones del agente en el directorio `cwd`.
    fn list_sessions(&self, cwd: &Path, limit: usize) -> Result<Vec<AgentSession>, AgentError>;

    /// Construye el comando (programa + argumentos) para abrir el agente en terminal.
    fn build_launch_command(&self, action: &AgentAction) -> Vec<String>;
}

/// Registro central de agentes CLI disponibles en CoDeploy.
#[derive(Clone)]
pub struct AgentRegistry {
    agents: Vec<Arc<dyn CliAgent>>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self {
            agents: vec![Arc::new(OpenCodeAgent::new()), Arc::new(AgyAgent::new())],
        }
    }

    pub fn agents(&self) -> &[Arc<dyn CliAgent>] {
        &self.agents
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn CliAgent>> {
        self.agents.iter().find(|a| a.id() == id).cloned()
    }

    /// Devuelve el primer agente instalado en el sistema o, si ninguno lo está, el primero registrado.
    pub fn default_agent(&self) -> Arc<dyn CliAgent> {
        self.agents
            .iter()
            .find(|agent| agent.is_installed())
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.agents[0]))
    }

    /// Lanza el agente indicado dentro de una nueva terminal del sistema directamente en `cwd`.
    pub fn launch_in_terminal(
        &self,
        agent_id: &str,
        cwd: &Path,
        action: &AgentAction,
    ) -> Result<String, AgentError> {
        let agent = self
            .get(agent_id)
            .ok_or_else(|| AgentError::LaunchError(format!("Agente desconocido: '{agent_id}'.")))?;
        if !cwd.is_dir() {
            return Err(AgentError::InvalidDirectory(cwd.display().to_string()));
        }

        if let AgentAction::ResumeSession(id) = action
            && (id.is_empty()
                || id.starts_with('-')
                || id.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            return Err(AgentError::LaunchError(
                "El identificador de sesión no es válido.".into(),
            ));
        }

        let cmd = agent.build_launch_command(action);
        let program = cmd
            .first()
            .map(String::as_str)
            .unwrap_or(agent.binary_name());
        if terminal_launcher::find_in_path(program).is_none() {
            return Err(AgentError::NotInstalled {
                agent_name: agent.display_name().to_string(),
                binary: agent.binary_name().to_string(),
            });
        }

        terminal_launcher::launch_in_system_terminal(cwd, &cmd).map_err(AgentError::LaunchError)
    }
}

/// Resuelve un ejecutable CLI buscando primero en `PATH` y luego en rutas comunes bajo `$HOME` o absolutas.
pub(crate) fn resolve_agent_binary(
    binary_name: &str,
    home_rel_candidates: &[&str],
    abs_candidates: &[&str],
) -> Option<String> {
    if terminal_launcher::find_in_path(binary_name).is_some() {
        return Some(binary_name.to_string());
    }

    let mut candidates = Vec::new();
    if let Ok(home) = env::var("HOME") {
        let home_dir = PathBuf::from(home);
        for rel in home_rel_candidates {
            candidates.push(home_dir.join(rel));
        }
    }
    for abs in abs_candidates {
        candidates.push(PathBuf::from(abs));
    }

    for path in candidates {
        let path_str = path.to_string_lossy().into_owned();
        if terminal_launcher::find_in_path(&path_str).is_some() {
            return Some(path_str);
        }
    }

    None
}

/// Ejecuta un comando de listado de sesiones de un agente, validando `cwd`, binario y código de salida.
pub(crate) fn run_agent_list_command(
    resolved_binary: Option<String>,
    args: &[&str],
    cwd: &Path,
    agent_name: &str,
    binary_name: &str,
    cmd_label: &str,
) -> Result<String, AgentError> {
    if !cwd.is_dir() {
        return Err(AgentError::InvalidDirectory(cwd.display().to_string()));
    }

    let binary = resolved_binary.ok_or_else(|| AgentError::NotInstalled {
        agent_name: agent_name.to_string(),
        binary: binary_name.to_string(),
    })?;

    let output = run_command_with_timeout(
        &binary,
        args,
        cwd,
        AGENT_LIST_TIMEOUT,
        agent_name,
        binary_name,
        cmd_label,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(AgentError::CommandFailed {
            command: cmd_label.to_string(),
            code: output.status.code(),
            stderr: detail,
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Ejecuta un comando CLI con límite de tiempo para evitar hilos colgados si el agente no responde.
pub(crate) fn run_command_with_timeout(
    binary: &str,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
    agent_name: &str,
    binary_name: &str,
    cmd_label: &str,
) -> Result<Output, AgentError> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            AgentError::NotInstalled {
                agent_name: agent_name.to_string(),
                binary: binary_name.to_string(),
            }
        } else {
            AgentError::CommandFailed {
                command: cmd_label.to_string(),
                code: None,
                stderr: err.to_string(),
            }
        }
    })?;

    let stdout_rx = child.stdout.take().map(|pipe| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(MAX_AGENT_OUTPUT_BYTES).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let stderr_rx = child.stderr.take().map(|pipe| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(MAX_AGENT_OUTPUT_BYTES).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_child_tree(&mut child);
                    let _ = child.wait();
                    return Err(AgentError::CommandFailed {
                        command: cmd_label.to_string(),
                        code: None,
                        stderr: format!(
                            "Tiempo de espera agotado ({} s) al consultar sesiones.",
                            timeout.as_secs()
                        ),
                    });
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                kill_child_tree(&mut child);
                let _ = child.wait();
                return Err(AgentError::CommandFailed {
                    command: cmd_label.to_string(),
                    code: None,
                    stderr: err.to_string(),
                });
            }
        }
    };

    let stdout = collect_pipe_with_deadline(stdout_rx, &mut child, deadline);
    let stderr = collect_pipe_with_deadline(stderr_rx, &mut child, deadline);

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn collect_pipe_with_deadline(
    rx: Option<mpsc::Receiver<Vec<u8>>>,
    child: &mut std::process::Child,
    deadline: Instant,
) -> Vec<u8> {
    let Some(rx) = rx else {
        return Vec::new();
    };
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(150));
    match rx.recv_timeout(wait) {
        Ok(buf) => buf,
        Err(_) => {
            // Un proceso nieto heredó el descriptor del pipe y lo mantiene abierto:
            // limpiamos el grupo de procesos y damos un breve margen para leer lo pendiente.
            kill_child_tree(child);
            rx.recv_timeout(Duration::from_millis(150))
                .unwrap_or_default()
        }
    }
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        let pid = child.id();
        if pid > 0 && pid <= i32::MAX as u32 {
            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Devuelve el timestamp actual en milisegundos desde Unix epoch.
pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Formatea un timestamp Unix en milisegundos de forma legible (relativa reciente o `YYYY-MM-DD`).
pub fn format_timestamp_ms(ts_ms: i64, now_ms: i64) -> String {
    let diff_secs = now_ms.saturating_sub(ts_ms) / 1000;
    if (0..60).contains(&diff_secs) {
        return "hace un momento".into();
    }
    if (60..3600).contains(&diff_secs) {
        let mins = diff_secs / 60;
        return format!("hace {mins} min");
    }
    if (3600..86_400).contains(&diff_secs) {
        let hours = diff_secs / 3600;
        return format!("hace {hours} h");
    }
    if (86_400..172_800).contains(&diff_secs) {
        return "ayer".into();
    }
    if (172_800..604_800).contains(&diff_secs) {
        let days = diff_secs / 86_400;
        return format!("hace {days} días");
    }

    let days_since_epoch = ts_ms.div_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days_since_epoch);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Conversión civil desde días Unix (algoritmo de Howard Hinnant, sin dependencias externas).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_recent_and_older_timestamps() {
        let now = 1_779_600_000_000i64;
        assert_eq!(format_timestamp_ms(now - 20_000, now), "hace un momento");
        assert_eq!(format_timestamp_ms(now - 15 * 60_000, now), "hace 15 min");
        assert_eq!(format_timestamp_ms(now - 3 * 3_600_000, now), "hace 3 h");
        assert_eq!(format_timestamp_ms(now - 30 * 3_600_000, now), "ayer");
        assert_eq!(
            format_timestamp_ms(now - 4 * 86_400_000, now),
            "hace 4 días"
        );
        // 2024-01-15T00:00:00Z = 1705276800000 ms
        assert_eq!(format_timestamp_ms(1_705_276_800_000, now), "2024-01-15");
    }

    #[test]
    fn rejects_invalid_session_ids_before_launching() {
        let registry = AgentRegistry::new();
        for bad in [
            "",
            "   ",
            " ses_leading",
            "ses_trailing ",
            "\nses_newline",
            "--evil",
            "id con espacios",
            "id\nnewline",
        ] {
            let err = registry
                .launch_in_terminal(
                    "opencode",
                    Path::new("/tmp"),
                    &AgentAction::ResumeSession(bad.into()),
                )
                .expect_err("should reject invalid session id");
            assert!(matches!(err, AgentError::LaunchError(_)));
        }
    }

    #[test]
    fn command_timeout_kills_hanging_process() {
        let err = run_command_with_timeout(
            "/bin/sh",
            &["-c", "sleep 10"],
            Path::new("/tmp"),
            Duration::from_millis(120),
            "TestAgent",
            "sh",
            "sh -c sleep 10",
        )
        .expect_err("should time out");
        assert!(matches!(err, AgentError::CommandFailed { .. }));
    }

    #[test]
    fn command_with_inherited_pipe_grandchild_does_not_hang_past_deadline() {
        let start = Instant::now();
        let out = run_command_with_timeout(
            "/bin/sh",
            &["-c", "echo listo; sleep 10 &"],
            Path::new("/tmp"),
            Duration::from_millis(200),
            "TestAgent",
            "sh",
            "sh -c grandchild",
        )
        .expect("el comando padre sale con éxito sin colgarse");
        assert!(out.status.success());
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "no debe quedar bloqueado esperando un nieto con stdout heredado"
        );
    }

    #[test]
    fn rejects_unknown_agent_id_without_silent_fallback() {
        let registry = AgentRegistry::new();
        let err = registry
            .launch_in_terminal(
                "agente-inexistente",
                Path::new("/tmp"),
                &AgentAction::NewSession,
            )
            .expect_err("unknown agent id should fail");
        assert!(matches!(err, AgentError::LaunchError(msg) if msg.contains("agente-inexistente")));
    }
}
