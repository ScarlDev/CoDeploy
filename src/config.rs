use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;

use crate::model::AppConfig;

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(toml::de::Error),
    Serialize(toml::ser::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "Error de lectura/escritura en configuración: {err}"),
            Self::Parse(err) => write!(f, "Error de sintaxis en projects.toml: {err}"),
            Self::Serialize(err) => write!(f, "Error al serializar projects.toml: {err}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(value: toml::de::Error) -> Self {
        Self::Parse(value)
    }
}

impl From<toml::ser::Error> for ConfigError {
    fn from(value: toml::ser::Error) -> Self {
        Self::Serialize(value)
    }
}

/// Devuelve la ruta estándar del archivo de configuración:
/// en Linux suele ser `~/.config/codeploy/projects.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("dev", "codeploy", "CoDeploy") {
        dirs.config_dir().join("projects.toml")
    } else {
        PathBuf::from("projects.toml")
    }
}

/// Carga `projects.toml`. Si todavía no existe, crea una plantilla inicial lista para editar.
pub fn load_or_create(path: &Path) -> Result<AppConfig, ConfigError> {
    if !path.exists() {
        let sample = AppConfig::sample();
        save(path, &sample)?;
        return Ok(sample);
    }

    let raw = fs::read_to_string(path)?;
    let mut config: AppConfig = toml::from_str(&raw)?;
    config.normalize_ids();
    Ok(config)
}

/// Guarda la configuración en formato TOML legible creando el directorio padre si no existe.
pub fn save(path: &Path, config: &AppConfig) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut normalized = config.clone();
    normalized.normalize_ids();
    let content = toml::to_string_pretty(&normalized)?;
    fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_config_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        std::env::temp_dir()
            .join(format!("codeploy-test-{tag}-{nanos}"))
            .join("projects.toml")
    }

    #[test]
    fn creates_sample_config_and_reloads_cleanly() {
        let path = temp_config_path("roundtrip");
        let created = load_or_create(&path).expect("should create sample config");
        assert_eq!(created.projects.len(), 2);
        assert_eq!(created.projects[0].services.len(), 2);

        let reloaded = load_or_create(&path).expect("should reload created config");
        assert_eq!(created, reloaded);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn normalizes_missing_and_duplicate_ids_from_manual_toml() {
        let raw = r#"
[[projects]]
name = "Mi Proyecto"

  [[projects.services]]
  name = "Túnel SSH"
  cwd = "/tmp"
  command = "echo ok"

  [[projects.services]]
  name = "Túnel SSH"
  cwd = "/tmp"
  command = "echo ok 2"
"#;
        let mut parsed: AppConfig = toml::from_str(raw).expect("valid toml");
        parsed.normalize_ids();

        assert_eq!(parsed.projects[0].id, "mi-proyecto");
        assert_eq!(parsed.projects[0].services[0].id, "tunel-ssh");
        assert_eq!(parsed.projects[0].services[1].id, "tunel-ssh-2");
        assert!(parsed.projects[0].services[0].auto_start);
    }
}
