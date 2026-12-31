use std::env;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

static SPAWNED_TERMINALS: OnceLock<Mutex<Vec<Child>>> = OnceLock::new();

const KNOWN_TERMINALS: &[&str] = &[
    "kitty",
    "alacritty",
    "ghostty",
    "wezterm",
    "ptyxis",
    "kgx",
    "gnome-terminal",
    "konsole",
    "xfce4-terminal",
    "foot",
    "tilix",
    "terminator",
    "x-terminal-emulator",
    "xterm",
];

/// Especificación lista para ejecutar un emulador de terminal del sistema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Busca un ejecutable en `PATH` (o valida si ya es una ruta directa ejecutable).
pub fn find_in_path(binary: &str) -> Option<PathBuf> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return None;
    }

    let candidate = Path::new(trimmed);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(trimmed);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::unistd::{AccessFlags, access};
        access(path, AccessFlags::X_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Recolecta sin bloquear cualquier proceso de terminal externo que ya haya finalizado
/// para evitar procesos zombi (`<defunct>`) sin crear hilos adicionales.
/// Devuelve `true` si todavía quedan procesos activos por recolectar.
pub fn reap_spawned_terminals() -> bool {
    let Some(store) = SPAWNED_TERMINALS.get() else {
        return false;
    };
    if let Ok(mut children) = store.lock() {
        children.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if children.is_empty() {
            children.shrink_to_fit();
            return false;
        }
        return true;
    }
    false
}

fn track_spawned_terminal(child: Child) {
    let store = SPAWNED_TERMINALS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut children) = store.lock() {
        children.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        children.push(child);
    }
}

fn split_shell_words(raw: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\'
                    && let Some(&next) = chars.peek()
                    && matches!(next, '"' | '\\' | '$' | '`')
                {
                    current.push(chars.next().unwrap());
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_word = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                        in_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut current));
                        in_word = false;
                    }
                }
                c => {
                    current.push(c);
                    in_word = true;
                }
            },
            Some(_) => unreachable!(),
        }
    }

    if quote.is_some() {
        return None;
    }
    if in_word {
        words.push(current);
    }
    Some(words)
}

fn parse_terminal_env(raw: &str) -> Option<(String, Vec<String>)> {
    let mut parts = split_shell_words(raw)?.into_iter();
    let program = parts.next()?;
    find_in_path(&program)?;
    let prefix_args: Vec<String> = parts.collect();
    Some((program, prefix_args))
}

/// Detecta el emulador de terminal disponible en el sistema (con argumentos prefijo si `$TERMINAL` los incluye).
/// Prioriza `$TERMINAL` si está definido y realmente existe; si no, prueba terminales Linux comunes.
pub fn detect_terminal_spec() -> Option<(String, Vec<String>)> {
    if let Ok(env_term) = env::var("TERMINAL")
        && let Some(spec) = parse_terminal_env(&env_term)
    {
        return Some(spec);
    }

    for &term in KNOWN_TERMINALS {
        if find_in_path(term).is_some() {
            return Some((term.to_string(), Vec::new()));
        }
    }

    None
}

/// Construye el comando y argumentos adecuados para abrir una nueva ventana/pestaña
/// del emulador de terminal en `cwd` ejecutando `command`.
#[cfg(test)]
pub fn build_terminal_launch(terminal: &str, cwd: &Path, command: &[String]) -> LaunchSpec {
    build_terminal_launch_with_prefix(terminal, &[], cwd, command)
}

/// Igual que `build_terminal_launch`, preservando argumentos prefijo definidos en `$TERMINAL`
/// (ej. `kitty --single-instance` o `flatpak run org.wezfurlong.wezterm`).
pub fn build_terminal_launch_with_prefix(
    terminal: &str,
    prefix_args: &[String],
    cwd: &Path,
    command: &[String],
) -> LaunchSpec {
    let cwd_str = cwd.to_string_lossy().into_owned();
    let raw_basename = Path::new(terminal)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(terminal);
    let normalized_basename = if raw_basename == "flatpak" {
        prefix_args
            .iter()
            .rev()
            .find(|a| a.contains('.'))
            .map(|app_id| match app_id.as_str() {
                "org.gnome.Console" => "kgx".to_string(),
                "org.gnome.Terminal" => "gnome-terminal".to_string(),
                _ => app_id
                    .rsplit('.')
                    .next()
                    .unwrap_or(raw_basename)
                    .to_ascii_lowercase(),
            })
            .unwrap_or_else(|| raw_basename.to_ascii_lowercase())
    } else {
        raw_basename.to_ascii_lowercase()
    };

    let mut args = prefix_args.to_vec();
    match normalized_basename.as_str() {
        "kitty" => {
            args.push("--directory".into());
            args.push(cwd_str);
            args.push("--".into());
            args.extend(command.iter().cloned());
        }
        "alacritty" => {
            args.push("--working-directory".into());
            args.push(cwd_str);
            args.push("-e".into());
            args.extend(command.iter().cloned());
        }
        "ghostty" => {
            args.push(format!("--working-directory={cwd_str}"));
            args.push("-e".into());
            args.extend(command.iter().cloned());
        }
        "wezterm" => {
            args.push("start".into());
            args.push("--cwd".into());
            args.push(cwd_str);
            args.push("--".into());
            args.extend(command.iter().cloned());
        }
        "ptyxis" | "kgx" => {
            args.push("--working-directory".into());
            args.push(cwd_str);
            args.push("--".into());
            args.extend(command.iter().cloned());
        }
        "gnome-terminal" => {
            args.push(format!("--working-directory={cwd_str}"));
            args.push("--".into());
            args.extend(command.iter().cloned());
        }
        "konsole" => {
            args.push("--workdir".into());
            args.push(cwd_str);
            args.push("-e".into());
            args.extend(command.iter().cloned());
        }
        "xfce4-terminal" | "terminator" => {
            args.push(format!("--working-directory={cwd_str}"));
            args.push("-x".into());
            args.extend(command.iter().cloned());
        }
        "foot" => {
            args.push("-D".into());
            args.push(cwd_str);
            args.push("--".into());
            args.extend(command.iter().cloned());
        }
        "tilix" => {
            args.push("-w".into());
            args.push(cwd_str);
            args.push("-e".into());
            args.push(shell_join(command));
        }
        _ => {
            args.push("-e".into());
            args.extend(command.iter().cloned());
        }
    }

    LaunchSpec {
        program: terminal.to_string(),
        args,
    }
}

/// Abre una nueva ventana de terminal del sistema directamente en `cwd` ejecutando `command`.
/// Devuelve el nombre de la terminal lanzada si tuvo éxito.
pub fn launch_in_system_terminal(cwd: &Path, command: &[String]) -> Result<String, String> {
    if !cwd.is_dir() {
        return Err(format!(
            "La carpeta del proyecto no existe: '{}'",
            cwd.display()
        ));
    }
    if command.is_empty() {
        return Err("No se especificó ningún comando para ejecutar.".into());
    }

    reap_spawned_terminals();

    let (terminal, prefix_args) = detect_terminal_spec().ok_or_else(|| {
        "No se encontró un emulador de terminal compatible en PATH (define $TERMINAL o instala kitty, alacritty, ghostty, gnome-terminal, konsole, etc.)."
            .to_string()
    })?;

    let spec = build_terminal_launch_with_prefix(&terminal, &prefix_args, cwd, command);
    let child = Command::new(&spec.program)
        .args(&spec.args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("No se pudo abrir la terminal '{}': {err}", spec.program))?;
    track_spawned_terminal(child);

    let display = Path::new(&terminal)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&terminal)
        .to_string();
    Ok(display)
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let is_safe_unquoted = !arg.is_empty()
                && arg.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '_' | '-' | '.' | '/' | ':' | '@' | '+' | ',')
                });
            if is_safe_unquoted {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_args_for_common_terminals() {
        let cwd = Path::new("/home/dev/app");
        let cmd = vec![
            "opencode".to_string(),
            "--session".to_string(),
            "ses_123".to_string(),
        ];

        let kitty = build_terminal_launch("kitty", cwd, &cmd);
        assert_eq!(kitty.program, "kitty");
        assert_eq!(
            kitty.args,
            vec![
                "--directory",
                "/home/dev/app",
                "--",
                "opencode",
                "--session",
                "ses_123"
            ]
        );

        let gnome = build_terminal_launch("/usr/bin/gnome-terminal", cwd, &cmd);
        assert_eq!(gnome.program, "/usr/bin/gnome-terminal");
        assert_eq!(
            gnome.args,
            vec![
                "--working-directory=/home/dev/app",
                "--",
                "opencode",
                "--session",
                "ses_123"
            ]
        );

        let konsole = build_terminal_launch("konsole", cwd, &cmd);
        assert_eq!(
            konsole.args,
            vec![
                "--workdir",
                "/home/dev/app",
                "-e",
                "opencode",
                "--session",
                "ses_123"
            ]
        );

        let alacritty = build_terminal_launch("alacritty", cwd, &cmd);
        assert_eq!(
            alacritty.args,
            vec![
                "--working-directory",
                "/home/dev/app",
                "-e",
                "opencode",
                "--session",
                "ses_123"
            ]
        );

        let wezterm = build_terminal_launch("wezterm", cwd, &cmd);
        assert_eq!(
            wezterm.args,
            vec![
                "start",
                "--cwd",
                "/home/dev/app",
                "--",
                "opencode",
                "--session",
                "ses_123"
            ]
        );
    }

    #[test]
    fn rejects_nonexistent_directory_before_spawning() {
        let err = launch_in_system_terminal(
            Path::new("/ruta/inexistente/codeploy-test-xyz"),
            &["opencode".to_string()],
        )
        .expect_err("should reject missing cwd");
        assert!(err.contains("no existe"));
    }

    #[test]
    fn shell_join_quotes_all_shell_metacharacters() {
        let joined = shell_join(&[
            "opencode".into(),
            "--session".into(),
            "id|rm&$(whoami)>out".into(),
            "it's".into(),
            "".into(),
        ]);
        assert_eq!(
            joined,
            "opencode --session 'id|rm&$(whoami)>out' 'it'\\''s' ''"
        );
    }

    #[test]
    fn preserves_terminal_prefix_args_and_flatpak_detection() {
        let cwd = Path::new("/home/dev/app");
        let cmd = vec!["opencode".to_string()];

        let kitty =
            build_terminal_launch_with_prefix("kitty", &["--single-instance".into()], cwd, &cmd);
        assert_eq!(
            kitty.args,
            vec![
                "--single-instance",
                "--directory",
                "/home/dev/app",
                "--",
                "opencode"
            ]
        );

        let flatpak_wezterm = build_terminal_launch_with_prefix(
            "flatpak",
            &["run".into(), "org.wezfurlong.wezterm".into()],
            cwd,
            &cmd,
        );
        assert_eq!(
            flatpak_wezterm.args,
            vec![
                "run",
                "org.wezfurlong.wezterm",
                "start",
                "--cwd",
                "/home/dev/app",
                "--",
                "opencode"
            ]
        );

        let flatpak_ptyxis = build_terminal_launch_with_prefix(
            "flatpak",
            &["run".into(), "app.devsuite.Ptyxis".into()],
            cwd,
            &cmd,
        );
        assert_eq!(
            flatpak_ptyxis.args,
            vec![
                "run",
                "app.devsuite.Ptyxis",
                "--working-directory",
                "/home/dev/app",
                "--",
                "opencode"
            ]
        );

        let flatpak_console = build_terminal_launch_with_prefix(
            "flatpak",
            &["run".into(), "org.gnome.Console".into()],
            cwd,
            &cmd,
        );
        assert_eq!(
            flatpak_console.args,
            vec![
                "run",
                "org.gnome.Console",
                "--working-directory",
                "/home/dev/app",
                "--",
                "opencode"
            ]
        );
    }

    #[test]
    fn reaps_finished_spawned_children_without_leaking() {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn short-lived process");
        track_spawned_terminal(child);

        for _ in 0..20 {
            reap_spawned_terminals();
            let remaining = SPAWNED_TERMINALS
                .get()
                .and_then(|m| m.lock().ok())
                .map(|v| v.len())
                .unwrap_or(0);
            if remaining == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("el proceso hijo finalizado debió recolectarse sin quedar zombi");
    }

    #[test]
    fn splits_quoted_terminal_env_words_cleanly() {
        assert_eq!(
            split_shell_words("'/opt/my term/bin' --title \"CoDeploy Term\" --single-instance"),
            Some(vec![
                "/opt/my term/bin".to_string(),
                "--title".to_string(),
                "CoDeploy Term".to_string(),
                "--single-instance".to_string(),
            ])
        );
        assert_eq!(split_shell_words("kitty --title 'unclosed"), None);
    }
}
