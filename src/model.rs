use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Configuración raíz almacenada en `projects.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AppConfig {
    #[serde(default)]
    pub projects: Vec<ProjectConfig>,
}

/// Un proyecto agrupa uno o varios servicios/terminales relacionados
/// (por ejemplo: túnel SSH + backend de un mismo sistema).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectConfig {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub services: Vec<ServiceConfig>,
}

/// Cada servicio equivale a una terminal independiente dentro de un proyecto.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceConfig {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Directorio de trabajo donde se ejecutará el comando.
    pub cwd: String,
    /// Comando de shell a ejecutar (ej. `ssh -N -L ...` o `npm run dev`).
    pub command: String,
    /// Milisegundos de espera antes de lanzar este servicio al iniciar el proyecto completo.
    #[serde(default)]
    pub delay_ms: u64,
    /// Puerto TCP local opcional a esperar (en `127.0.0.1` / `::1`) antes de arrancar
    /// al iniciar el proyecto completo (ideal para esperar un túnel SSH o base de datos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_for_port: Option<u16>,
    /// Si es `true`, arranca automáticamente cuando se pulsa "Iniciar todo" en el proyecto.
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// URL local opcional para abrir el servicio rápido en el navegador (ej. `http://localhost:5173`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Variables de entorno adicionales específicas para este servicio.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

impl AppConfig {
    /// Asegura que todos los proyectos y servicios tengan un `id` estable y único
    /// incluso si el usuario editó `projects.toml` a mano omitiendo los IDs.
    pub fn normalize_ids(&mut self) {
        let mut used_project_ids = Vec::new();
        for (p_idx, project) in self.projects.iter_mut().enumerate() {
            let base = if project.id.trim().is_empty() {
                slugify(&project.name, &format!("project-{}", p_idx + 1))
            } else {
                slugify(&project.id, &format!("project-{}", p_idx + 1))
            };
            project.id = make_unique(&base, &used_project_ids);
            used_project_ids.push(project.id.clone());

            let mut used_service_ids = Vec::new();
            for (s_idx, service) in project.services.iter_mut().enumerate() {
                let s_base = if service.id.trim().is_empty() {
                    slugify(&service.name, &format!("service-{}", s_idx + 1))
                } else {
                    slugify(&service.id, &format!("service-{}", s_idx + 1))
                };
                service.id = make_unique(&s_base, &used_service_ids);
                used_service_ids.push(service.id.clone());
            }
        }
    }

    /// Genera una configuración inicial genérica de ejemplo para el primer arranque.
    pub fn sample() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let mut cfg = Self {
            projects: vec![
                ProjectConfig {
                    id: "mi-backend".into(),
                    name: "Ejemplo Backend + SSH".into(),
                    description: "Plantilla con túnel SSH + servidor de aplicación".into(),
                    services: vec![
                        ServiceConfig {
                            id: "ssh-tunnel".into(),
                            name: "Túnel SSH".into(),
                            cwd: home.clone(),
                            command: "echo 'Configura aquí tu comando SSH (ej: ssh -N -L 5433:localhost:5432 usuario@servidor)'".into(),
                            delay_ms: 0,
                            wait_for_port: None,
                            auto_start: true,
                            url: None,
                            env: BTreeMap::new(),
                        },
                        ServiceConfig {
                            id: "backend".into(),
                            name: "API Backend".into(),
                            cwd: home.clone(),
                            command: "echo 'Configura aquí el comando de arranque de tu backend'".into(),
                            delay_ms: 0,
                            wait_for_port: None,
                            auto_start: true,
                            url: Some("http://localhost:8000".into()),
                            env: BTreeMap::new(),
                        },
                    ],
                },
                ProjectConfig {
                    id: "mi-frontend".into(),
                    name: "Ejemplo Frontend".into(),
                    description: "Servidor de desarrollo web".into(),
                    services: vec![ServiceConfig {
                        id: "frontend".into(),
                        name: "Dev Server".into(),
                        cwd: home,
                        command: "echo 'Configura aquí tu comando frontend (ej: npm run dev)'".into(),
                        delay_ms: 0,
                        wait_for_port: None,
                        auto_start: true,
                        url: Some("http://localhost:5173".into()),
                        env: BTreeMap::new(),
                    }],
                },
            ],
        };
        cfg.normalize_ids();
        cfg
    }
}

/// Convierte un texto libre (ej. "Túnel SSH") en un identificador seguro ("tunel-ssh").
pub fn slugify(input: &str, fallback: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;

    for ch in input.chars() {
        let mapped = match ch.to_ascii_lowercase() {
            'á' | 'à' | 'ä' | 'â' => Some('a'),
            'é' | 'è' | 'ë' | 'ê' => Some('e'),
            'í' | 'ì' | 'ï' | 'î' => Some('i'),
            'ó' | 'ò' | 'ö' | 'ô' => Some('o'),
            'ú' | 'ù' | 'ü' | 'û' => Some('u'),
            'ñ' => Some('n'),
            c if c.is_ascii_alphanumeric() => Some(c),
            _ => None,
        };

        if let Some(c) = mapped {
            slug.push(c);
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }

    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn make_unique(base: &str, existing: &[String]) -> String {
    if !existing.iter().any(|item| item == base) {
        return base.to_string();
    }
    let mut counter = 2usize;
    loop {
        let candidate = format!("{base}-{counter}");
        if !existing.iter().any(|item| item == &candidate) {
            return candidate;
        }
        counter += 1;
    }
}
