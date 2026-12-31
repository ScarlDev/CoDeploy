use std::path::Path;

use crate::agents::{
    AgentAction, AgentError, AgentSession, CliAgent, resolve_agent_binary, run_agent_list_command,
};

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
        resolve_agent_binary(
            AGY_BIN,
            &[".local/bin/agy", ".antigravity/bin/agy"],
            &["/usr/local/bin/agy"],
        )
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
        let limit_str = limit.max(1).to_string();
        let cmd_label = self.list_command_label(limit);
        let stdout = run_agent_list_command(
            Self::resolve_binary(),
            &[
                "conversations",
                "list",
                "--limit",
                &limit_str,
                "--sort",
                "age",
            ],
            cwd,
            self.display_name(),
            AGY_BIN,
            &cmd_label,
        )?;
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
    if raw.trim().is_empty() {
        return Vec::new();
    }

    let mut lines = raw.lines();
    let mut found_header = false;
    for line in lines.by_ref() {
        let t = line.trim_start();
        if t.starts_with("ID") && t.contains("MODIFIED") && t.contains("TITLE") {
            found_header = true;
            break;
        }
    }
    if !found_header {
        return Vec::new();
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
        if !is_valid_conversation_id(id) {
            continue;
        }

        let Some((has_date, date_label, title)) = parse_row_by_tokens(trimmed_line) else {
            continue;
        };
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

fn is_valid_conversation_id(token: &str) -> bool {
    !token.is_empty() && !token.starts_with('-') && token.chars().any(|c| c.is_ascii_alphanumeric())
}

fn is_size_unit(token: &str) -> bool {
    matches!(
        token,
        "B" | "KB" | "MB" | "GB" | "TB" | "KiB" | "MiB" | "GiB"
    )
}

fn looks_like_size_columns(tokens: &[(&str, usize, usize)]) -> bool {
    let Some((t1, _, _)) = tokens.get(1) else {
        return false;
    };
    if !t1.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    if tokens.get(2).is_some_and(|(t2, _, _)| is_size_unit(t2)) {
        return true;
    }
    t1.ends_with('B')
}

fn parse_row_by_tokens(line: &str) -> Option<(bool, String, String)> {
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
            return Some((true, date, title));
        }
    }

    // Si la fecha es desconocida (ej. "unknown"), solo aceptamos filas que mantengan
    // la estructura de columnas de tabla (`ID  SIZE  MODIFIED  STATUS  TITLE...`) para evitar pies o separadores.
    if tokens.len() >= 4 && looks_like_size_columns(&tokens) {
        let has_separate_unit = tokens.get(2).is_some_and(|(t2, _, _)| is_size_unit(t2));
        // Columnas: [0]=ID, [1..2]=SIZE, [+0]=MODIFIED (1 token), [+1]=STATUS, [+2..]=TITLE
        let title_token_idx = if has_separate_unit { 5 } else { 4 };
        let raw_title = if let Some(&(_, title_start, _)) = tokens.get(title_token_idx) {
            line[title_start..].trim()
        } else {
            ""
        };
        let title = if raw_title.is_empty() || raw_title == "-" {
            "Sin título".to_string()
        } else {
            raw_title.to_string()
        };
        return Some((false, "Sin fecha".into(), title));
    }

    None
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
        assert_eq!(sessions[2].title, "Sin fecha válida");
    }

    #[test]
    fn handles_empty_agy_conversations_output() {
        assert!(parse_agy_conversations_output("No saved conversations found.\n").is_empty());
        assert!(parse_agy_conversations_output("   ").is_empty());
    }

    #[test]
    fn keeps_rows_when_title_mentions_no_saved_conversations() {
        let sample = "\
Saved conversations: 1 (total 1.0 MB)

ID                                    SIZE    MODIFIED          STATUS  TITLE
conv-1                                1.0 MB  2026-12-30 16:00  idle    Fix No saved conversations edge case
";
        let sessions = parse_agy_conversations_output(sample);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "conv-1");
        assert_eq!(sessions[0].title, "Fix No saved conversations edge case");
    }

    #[test]
    fn ignores_separator_and_footer_lines_after_agy_table() {
        let sample = "\
Saved conversations: 1 (total 1.0 MB)

ID                                    SIZE    MODIFIED          STATUS  TITLE
------------------------------------  ------  ----------------  ------  -----
conv-valid                            1.0 MB  2026-12-30 16:00  idle    Sesión real
Showing 1 of 42 conversations
";
        let sessions = parse_agy_conversations_output(sample);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "conv-valid");
        assert_eq!(sessions[0].title, "Sesión real");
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
