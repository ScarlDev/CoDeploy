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
    /// Carpeta raíz opcional del proyecto (si se omite, se usa la `cwd` del primer servicio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub services: Vec<ServiceConfig>,
}

impl ProjectConfig {
    /// Devuelve la carpeta de trabajo efectiva del proyecto:
    /// prioriza `project.cwd` si está configurada y, en su defecto, la del primer servicio con `cwd`.
    pub fn effective_cwd(&self) -> Option<&str> {
        if let Some(cwd) = self.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(cwd);
        }
        self.services
            .iter()
            .map(|svc| svc.cwd.trim())
            .find(|cwd| !cwd.is_empty())
    }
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
                if service.wait_for_port == Some(0) {
                    service.wait_for_port = None;
                }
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
                    cwd: None,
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
                    cwd: None,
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

    for ch in input.chars().flat_map(char::to_lowercase) {
        let mapped = match ch {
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

/// Valida que una URL de servicio use únicamente los esquemas seguros `http://` o `https://`
/// con un host no vacío y sin espacios ni caracteres de control.
pub fn is_allowed_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host_port = authority;
    if host_port.starts_with('[') {
        // IPv6 literal: `[::1]` o `[::1]:8080`
        let Some(end_bracket) = host_port.find(']') else {
            return false;
        };
        let ipv6_inner = &host_port[1..end_bracket];
        if ipv6_inner.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        let after = &host_port[end_bracket + 1..];
        if after.is_empty() {
            true
        } else if let Some(port_str) = after.strip_prefix(':') {
            port_str.parse::<u16>().is_ok_and(|p| p > 0)
        } else {
            false
        }
    } else if let Some((host, port_str)) = host_port.split_once(':') {
        is_valid_hostname(host) && port_str.parse::<u16>().is_ok_and(|p| p > 0)
    } else {
        is_valid_hostname(host_port)
    }
}

fn is_valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.starts_with('-')
        && !host.ends_with('-')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_web_urls_strictly() {
        assert!(is_allowed_web_url("http://localhost:8000"));
        assert!(is_allowed_web_url("https://127.0.0.1:5173/app?a=1#top"));
        assert!(is_allowed_web_url("http://[::1]:3000"));

        assert!(!is_allowed_web_url(""));
        assert!(!is_allowed_web_url("http://"));
        assert!(!is_allowed_web_url("http://:8000"));
        assert!(!is_allowed_web_url("http://?query=1"));
        assert!(!is_allowed_web_url("http://@"));
        assert!(!is_allowed_web_url("http://[]"));
        assert!(!is_allowed_web_url("http://[not-ipv6]:3000"));
        assert!(!is_allowed_web_url("http://[::1]garbage"));
        assert!(!is_allowed_web_url("http://localhost:notaport"));
        assert!(!is_allowed_web_url("http://localhost:0"));
        assert!(!is_allowed_web_url("http://localhost:99999"));
        assert!(!is_allowed_web_url("file:///etc/passwd"));
        assert!(!is_allowed_web_url("javascript:alert(1)"));
        assert!(!is_allowed_web_url("http://localhost:8000/a b"));
        assert!(!is_allowed_web_url("http://user:pass@localhost:8000"));
        assert!(!is_allowed_web_url("http://evil.com@localhost:8000"));
        assert!(!is_allowed_web_url("http://-invalid.local:8000"));
        assert!(!is_allowed_web_url("http://bad..host:8000"));
        assert!(!is_allowed_web_url("http://host\"quote:8000"));
    }

    #[test]
    fn resolves_effective_cwd_with_fallback() {
        let mut proj = ProjectConfig {
            id: "demo".into(),
            name: "Demo".into(),
            description: String::new(),
            cwd: Some("  /srv/root  ".into()),
            services: vec![ServiceConfig {
                id: "api".into(),
                name: "API".into(),
                cwd: "/srv/api".into(),
                command: "echo ok".into(),
                delay_ms: 0,
                wait_for_port: None,
                auto_start: true,
                url: None,
                env: BTreeMap::new(),
            }],
        };
        assert_eq!(proj.effective_cwd(), Some("/srv/root"));

        proj.cwd = Some("   ".into());
        assert_eq!(proj.effective_cwd(), Some("/srv/api"));

        proj.cwd = None;
        proj.services.clear();
        assert_eq!(proj.effective_cwd(), None);
    }

    #[test]
    fn normalize_ids_sanitizes_zero_wait_for_port() {
        let mut cfg = AppConfig {
            projects: vec![ProjectConfig {
                id: "demo".into(),
                name: "Demo".into(),
                description: String::new(),
                cwd: None,
                services: vec![ServiceConfig {
                    id: "api".into(),
                    name: "API".into(),
                    cwd: "/tmp".into(),
                    command: "echo ok".into(),
                    delay_ms: 0,
                    wait_for_port: Some(0),
                    auto_start: true,
                    url: None,
                    env: BTreeMap::new(),
                }],
            }],
        };
        cfg.normalize_ids();
        assert_eq!(cfg.projects[0].services[0].wait_for_port, None);
    }

    #[test]
    fn slugify_normalizes_uppercase_accents_and_enie() {
        assert_eq!(
            slugify("Árbol Ñandú — Éxito Útil", "fallback"),
            "arbol-nandu-exito-util"
        );
        assert_eq!(slugify("Óscar Íñigo", "fallback"), "oscar-inigo");
        assert_eq!(slugify("   !!!   ", "fallback"), "fallback");
    }
}
