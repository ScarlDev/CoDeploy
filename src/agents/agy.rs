use std::env;
use std::path::{Path, PathBuf};

use crate::agents::{
    AGENT_LIST_TIMEOUT, AgentAction, AgentError, AgentSession, CliAgent, run_command_with_timeout,
};
use crate::terminal_launcher;

const AGY_BIN: &str = "agy";

/// Adaptador CLI para Antigravity CLI (`agy`).
#[derive(Debug, Default)]
pub struct AgyAgent;

impl AgyAgent {
    pub fn new() -> Self {
        Self
    }

    /// Resuelve el ejecutable `agy` revisando `PATH` y ubicaciones comunes de instalación.
    fn resolve_binary() -> Option<String> {
        if terminal_launcher::find_in_path(AGY_BIN).is_some() {
            return Some(AGY_BIN.to_string());
        }

        let mut candidates = Vec::new();
        if let Ok(home) = env::var("HOME") {
            candidates.push(PathBuf::from(&home).join(".local/bin/agy"));
            candidates.push(PathBuf::from(&home).join(".antigravity/bin/agy"));
        }
        candidates.push(PathBuf::from("/usr/local/bin/agy"));

        for path in candidates {
            let path_str = path.to_string_lossy().into_owned();
            if terminal_launcher::find_in_path(&path_str).is_some() {
                return Some(path_str);
            }
        }

        None
    }
}

impl CliAgent for AgyAgent {
    fn id(&self) -> &'static str {
        "agy"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity (agy)"
    }

    fn binary_name(&self) -> &'static str {
        AGY_BIN
    }

    fn is_installed(&self) -> bool {
        Self::resolve_binary().is_some()
    }

    fn list_command_label(&self, limit: usize) -> String {
        format!("agy conversations list --limit {} --sort age", limit.max(1))
    }

    fn list_sessions(&self, cwd: &Path, limit: usize) -> Result<Vec<AgentSession>, AgentError> {
        if !cwd.is_dir() {
            return Err(AgentError::InvalidDirectory(cwd.display().to_string()));
        }

        let binary = Self::resolve_binary().ok_or_else(|| AgentError::NotInstalled {
            agent_name: self.display_name().to_string(),
            binary: AGY_BIN.to_string(),
        })?;

        let limit_str = limit.max(1).to_string();
        let cmd_label = self.list_command_label(limit);
        let output = run_command_with_timeout(
            &binary,
            &[
                "conversations",
                "list",
                "--limit",
                &limit_str,
                "--sort",
                "age",
            ],
            cwd,
            AGENT_LIST_TIMEOUT,
            self.display_name(),
            AGY_BIN,
            &cmd_label,
        )?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if stderr.is_empty() { stdout } else { stderr };
            return Err(AgentError::CommandFailed {
                command: cmd_label,
                code: output.status.code(),
                stderr: detail,
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(parse_agy_conversations_output(&stdout))
    }

    fn build_launch_command(&self, action: &AgentAction) -> Vec<String> {
        let bin = Self::resolve_binary().unwrap_or_else(|| AGY_BIN.to_string());
        match action {
            AgentAction::NewSession => vec![bin],
            AgentAction::ContinueLast => vec![bin, "--continue".to_string()],
            AgentAction::ResumeSession(id) => vec![bin, "--resume".to_string(), id.clone()],
        }
    }
}

/// Parsea la tabla devuelta por `agy conversations list --limit <N> --sort age`.
///
/// Ejemplo de salida:
/// ```text
/// Saved conversations: 1 (total 1.4 MB)
///
/// ID                                    SIZE    MODIFIED          STATUS  TITLE
/// b3a82549-53f7-4116-9b61-5c18561af747  1.4 MB  2026-12-22 12:02  idle    Diagnóstico de Fuga
/// ```
pub fn parse_agy_conversations_output(raw: &str) -> Vec<AgentSession> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("No saved conversations") {
        return Vec::new();
    }

    let mut lines = raw.lines();
    for line in lines.by_ref() {
        let t = line.trim_start();
        if t.starts_with("ID") && t.contains("MODIFIED") && t.contains("TITLE") {
            break;
        }
    }

    let mut parsed_rows: Vec<(bool, AgentSession)> = Vec::new();
    for line in lines {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            continue;
        }

        let Some(id) = trimmed_line.split_whitespace().next() else {
            continue;
        };

        let (has_date, date_label, title) = parse_row_by_tokens(trimmed_line);
        parsed_rows.push((
            has_date,
            AgentSession {
                id: id.to_string(),
                title,
                updated_at_ms: None,
                date_label,
            },
        ));
    }

    // Ordenamos primero las sesiones con fecha válida (más recientes primero) y al final "Sin fecha".
    parsed_rows.sort_by(|(a_has, a), (b_has, b)| {
        b_has
            .cmp(a_has)
            .then_with(|| b.date_label.cmp(&a.date_label))
    });
    parsed_rows.into_iter().map(|(_, s)| s).collect()
}

fn parse_row_by_tokens(line: &str) -> (bool, String, String) {
    // Recopilamos cada token junto con su posición de byte en `line` para preservar espacios del título.
    let mut tokens: Vec<(&str, usize, usize)> = Vec::new();
    let mut in_token = false;
    let mut start = 0usize;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() {
            if in_token {
                tokens.push((&line[start..idx], start, idx));
                in_token = false;
            }
        } else if !in_token {
            start = idx;
            in_token = true;
        }
    }
    if in_token {
        tokens.push((&line[start..], start, line.len()));
    }

    // Buscamos el par `<YYYY-MM-DD> <HH:MM>` independientemente del ancho de SIZE o STATUS.
    for i in 1..tokens.len().saturating_sub(1) {
        if is_iso_date(tokens[i].0) && is_hh_mm(tokens[i + 1].0) {
            let date = format!("{} {}", tokens[i].0, tokens[i + 1].0);
            // Después de `<YYYY-MM-DD> <HH:MM>` viene `<STATUS>` y luego `<TITLE...>`.
            let raw_title = if let Some(&(_, title_start, _)) = tokens.get(i + 3) {
                line[title_start..].trim()
            } else {
                ""
            };
            let title = if raw_title.is_empty() || raw_title == "-" {
                "Sin título".to_string()
            } else {
                raw_title.to_string()
            };
            return (true, date, title);
        }
    }

    (false, "Sin fecha".into(), "Sin título".into())
}

fn is_iso_date(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_hh_mm(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[0..2].iter().all(u8::is_ascii_digit)
        && b[3..5].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_table_output_and_sorts_newest_first() {
        let sample = "\
Saved conversations: 2 (total 2.8 MB)

ID                                    SIZE    MODIFIED          STATUS  TITLE
b3a82549-53f7-4116-9b61-5c18561af747  1.4 MB  2026-12-22 12:02  idle    Diagnóstico de Fuga Plasma Shell
a1b2c3d4-0000-4116-9b61-5c18561af999  920 KB  2026-12-30 15:10  idle    Integrar agentes CLI en CoDeploy
";

        let sessions = parse_agy_conversations_output(sample);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "a1b2c3d4-0000-4116-9b61-5c18561af999");
        assert_eq!(sessions[0].title, "Integrar agentes CLI en CoDeploy");
        assert_eq!(sessions[0].date_label, "2026-12-30 15:10");

        assert_eq!(sessions[1].id, "b3a82549-53f7-4116-9b61-5c18561af747");
        assert_eq!(sessions[1].title, "Diagnóstico de Fuga Plasma Shell");
        assert_eq!(sessions[1].date_label, "2026-12-22 12:02");
    }

    #[test]
    fn handles_variable_column_widths_and_sorts_missing_dates_last() {
        let sample = "\
Saved conversations: 3 (total 12.8 MB)

ID                                    SIZE    MODIFIED          STATUS  TITLE
conv-no-date                          12 KB   unknown           idle    Sin fecha válida
conv-wide-cols                        10.45 MB  2026-12-30 15:45  running  Revisión de código con ñ y acentos
conv-older                            800 B   2026-12-20 09:00  idle    -
";
        let sessions = parse_agy_conversations_output(sample);
        assert_eq!(sessions.len(), 3);
        assert_eq!(sessions[0].id, "conv-wide-cols");
        assert_eq!(sessions[0].date_label, "2026-12-30 15:45");
        assert_eq!(sessions[0].title, "Revisión de código con ñ y acentos");

        assert_eq!(sessions[1].id, "conv-older");
        assert_eq!(sessions[1].date_label, "2026-12-20 09:00");
        assert_eq!(sessions[1].title, "Sin título");

        assert_eq!(sessions[2].id, "conv-no-date");
        assert_eq!(sessions[2].date_label, "Sin fecha");
    }

    #[test]
    fn handles_empty_agy_conversations_output() {
        assert!(parse_agy_conversations_output("No saved conversations found.\n").is_empty());
        assert!(parse_agy_conversations_output("   ").is_empty());
    }

    #[test]
    fn builds_expected_agy_commands() {
        let agent = AgyAgent::new();

        let new_cmd = agent.build_launch_command(&AgentAction::NewSession);
        assert_eq!(new_cmd.len(), 1);
        assert!(new_cmd[0].ends_with("agy"));

        let cont_cmd = agent.build_launch_command(&AgentAction::ContinueLast);
        assert_eq!(cont_cmd.len(), 2);
        assert!(cont_cmd[0].ends_with("agy"));
        assert_eq!(cont_cmd[1], "--continue");

        let resume_cmd = agent.build_launch_command(&AgentAction::ResumeSession("conv-123".into()));
        assert_eq!(resume_cmd.len(), 3);
        assert!(resume_cmd[0].ends_with("agy"));
        assert_eq!(resume_cmd[1], "--resume");
        assert_eq!(resume_cmd[2], "conv-123");
    }
}
