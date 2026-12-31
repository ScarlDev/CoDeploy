use std::env;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agents::{
    AGENT_LIST_TIMEOUT, AgentAction, AgentError, AgentSession, CliAgent, format_timestamp_ms,
    now_unix_ms, run_command_with_timeout,
};
use crate::terminal_launcher;

const OPENCODE_BIN: &str = "opencode";

/// Adaptador CLI para OpenCode (`opencode`).
#[derive(Debug, Default)]
pub struct OpenCodeAgent;

impl OpenCodeAgent {
    pub fn new() -> Self {
        Self
    }

    /// Resuelve el ejecutable `opencode` revisando `PATH` y ubicaciones comunes de instalación.
    fn resolve_binary() -> Option<String> {
        if terminal_launcher::find_in_path(OPENCODE_BIN).is_some() {
            return Some(OPENCODE_BIN.to_string());
        }

        if let Ok(home) = env::var("HOME") {
            let candidates = [
                PathBuf::from(&home).join(".opencode/bin/opencode"),
                PathBuf::from(&home).join(".local/bin/opencode"),
            ];
            for path in candidates {
                let path_str = path.to_string_lossy().into_owned();
                if terminal_launcher::find_in_path(&path_str).is_some() {
                    return Some(path_str);
                }
            }
        }

        None
    }
}

impl CliAgent for OpenCodeAgent {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn binary_name(&self) -> &'static str {
        OPENCODE_BIN
    }

    fn is_installed(&self) -> bool {
        Self::resolve_binary().is_some()
    }

    fn list_command_label(&self, limit: usize) -> String {
        format!("opencode session list -n {} --format json", limit.max(1))
    }

    fn list_sessions(&self, cwd: &Path, limit: usize) -> Result<Vec<AgentSession>, AgentError> {
        if !cwd.is_dir() {
            return Err(AgentError::InvalidDirectory(cwd.display().to_string()));
        }

        let binary = Self::resolve_binary().ok_or_else(|| AgentError::NotInstalled {
            agent_name: self.display_name().to_string(),
            binary: OPENCODE_BIN.to_string(),
        })?;

        let limit_str = limit.max(1).to_string();
        let cmd_label = self.list_command_label(limit);
        let output = run_command_with_timeout(
            &binary,
            &["session", "list", "-n", &limit_str, "--format", "json"],
            cwd,
            AGENT_LIST_TIMEOUT,
            self.display_name(),
            OPENCODE_BIN,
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
        parse_sessions_json(&stdout, now_unix_ms())
    }

    fn build_launch_command(&self, action: &AgentAction) -> Vec<String> {
        let bin = Self::resolve_binary().unwrap_or_else(|| OPENCODE_BIN.to_string());
        match action {
            AgentAction::NewSession => vec![bin],
            AgentAction::ContinueLast => vec![bin, "--continue".to_string()],
            AgentAction::ResumeSession(id) => vec![bin, "--session".to_string(), id.clone()],
        }
    }
}

/// Parsea la salida JSON de `opencode session list -n <N> --format json`.
pub fn parse_sessions_json(raw: &str, now_ms: i64) -> Result<Vec<AgentSession>, AgentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| AgentError::ParseError(format!("JSON inválido: {err}")))?;

    let items = match &value {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) => {
            if let Some(Value::Array(arr)) = map.get("sessions").or_else(|| map.get("data")) {
                arr.as_slice()
            } else {
                return Err(AgentError::ParseError(
                    "Se esperaba una lista JSON de sesiones.".into(),
                ));
            }
        }
        _ => {
            return Err(AgentError::ParseError(
                "Se esperaba un arreglo JSON de sesiones.".into(),
            ));
        }
    };

    let mut sessions = Vec::with_capacity(items.len());
    for item in items {
        let target = item.get("info").filter(|v| v.is_object()).unwrap_or(item);
        let Some(id) = first_non_empty_str(target, &["id", "sessionId", "session_id"]) else {
            continue;
        };

        let title = first_non_empty_str(target, &["title", "summary", "name"])
            .unwrap_or_else(|| "Sin título".to_string());

        let (updated_at_ms, date_label) = extract_date(target, now_ms);

        sessions.push(AgentSession {
            id,
            title,
            updated_at_ms,
            date_label,
        });
    }

    Ok(sessions)
}

fn first_non_empty_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_date(obj: &Value, now_ms: i64) -> (Option<i64>, String) {
    let candidates = [
        obj.get("updated"),
        obj.get("time_updated"),
        obj.get("updatedAt"),
        obj.get("updated_at"),
        obj.get("time").and_then(|t| t.get("updated")),
        obj.get("created"),
        obj.get("time_created"),
        obj.get("createdAt"),
        obj.get("created_at"),
        obj.get("time").and_then(|t| t.get("created")),
    ];

    for candidate in candidates.into_iter().flatten() {
        if let Some(num) = candidate.as_i64() {
            let ts_ms = normalize_unix_ms(num);
            return (Some(ts_ms), format_timestamp_ms(ts_ms, now_ms));
        }
        if let Some(num) = candidate.as_u64() {
            let ts_ms = normalize_unix_ms(num as i64);
            return (Some(ts_ms), format_timestamp_ms(ts_ms, now_ms));
        }
        if let Some(text) = candidate.as_str() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(parsed) = trimmed.parse::<i64>() {
                let ts_ms = normalize_unix_ms(parsed);
                return (Some(ts_ms), format_timestamp_ms(ts_ms, now_ms));
            }
            return (None, format_iso_fallback(trimmed));
        }
    }

    (None, "Sin fecha".into())
}

fn normalize_unix_ms(raw: i64) -> i64 {
    // Si parece estar en segundos (menor que ~año 2001 en ms), convertimos a ms.
    if raw.abs() < 1_000_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn format_iso_fallback(iso: &str) -> String {
    // Convierte "2026-12-30T14:25:10.123Z" en "2026-12-30 14:25" si coincide con ISO-8601 ASCII.
    let bytes = iso.as_bytes();
    if bytes.len() >= 16 && bytes[..16].is_ascii() && bytes[10] == b'T' {
        format!("{} {}", &iso[..10], &iso[11..16])
    } else {
        iso.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_opencode_json_array() {
        let now = 1_779_590_000_000i64;
        let raw = r#"[
            {
                "id": "ses_1a84084b5ffezmGnGB55WKQAOM",
                "title": "Refactorizar autenticación JWT",
                "updated": 1779588800000,
                "created": 1779588600000,
                "projectId": "global",
                "directory": "/projects/Demo"
            },
            {
                "id": "ses_2b99",
                "title": "",
                "time_updated": 1705276800
            }
        ]"#;

        let sessions = parse_sessions_json(raw, now).expect("should parse valid json");
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "ses_1a84084b5ffezmGnGB55WKQAOM");
        assert_eq!(sessions[0].title, "Refactorizar autenticación JWT");
        assert_eq!(sessions[0].date_label, "hace 20 min");

        assert_eq!(sessions[1].id, "ses_2b99");
        assert_eq!(sessions[1].title, "Sin título");
        assert_eq!(sessions[1].date_label, "2024-01-15");
    }

    #[test]
    fn parses_wrapped_sessions_and_iso_dates() {
        let raw = r#"{
            "sessions": [
                {
                    "id": "ses_iso",
                    "summary": "Revisar migraciones SQL",
                    "updatedAt": "2026-12-29T18:45:00Z"
                }
            ]
        }"#;

        let sessions = parse_sessions_json(raw, 0).expect("should parse wrapped sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Revisar migraciones SQL");
        assert_eq!(sessions[0].date_label, "2026-12-29 18:45");
    }

    #[test]
    fn handles_empty_and_invalid_json_cleanly() {
        let empty = parse_sessions_json("   \n", 0).expect("empty output is empty list");
        assert!(empty.is_empty());

        let err = parse_sessions_json("{malformed", 0).expect_err("invalid json should fail");
        assert!(matches!(err, AgentError::ParseError(_)));
    }

    #[test]
    fn builds_expected_opencode_commands() {
        let agent = OpenCodeAgent::new();

        let new_cmd = agent.build_launch_command(&AgentAction::NewSession);
        assert_eq!(new_cmd.len(), 1);
        assert!(new_cmd[0].ends_with("opencode"));

        let cont_cmd = agent.build_launch_command(&AgentAction::ContinueLast);
        assert_eq!(cont_cmd.len(), 2);
        assert!(cont_cmd[0].ends_with("opencode"));
        assert_eq!(cont_cmd[1], "--continue");

        let resume_cmd = agent.build_launch_command(&AgentAction::ResumeSession("ses_abc".into()));
        assert_eq!(resume_cmd.len(), 3);
        assert!(resume_cmd[0].ends_with("opencode"));
        assert_eq!(resume_cmd[1], "--session");
        assert_eq!(resume_cmd[2], "ses_abc");
    }

    #[test]
    fn returns_invalid_directory_when_cwd_missing() {
        let agent = OpenCodeAgent::new();
        let err = agent
            .list_sessions(Path::new("/ruta/inexistente/codeploy-opencode-test"), 10)
            .expect_err("missing dir should error");
        assert!(matches!(err, AgentError::InvalidDirectory(_)));
    }

    #[test]
    fn format_iso_fallback_handles_multibyte_utf8_without_panicking() {
        let weird = "áéíóúTáéíóú12345";
        assert_eq!(format_iso_fallback(weird), weird);
        assert_eq!(
            format_iso_fallback("2026-12-30T14:25:10.123Z"),
            "2026-12-30 14:25"
        );
    }
}
