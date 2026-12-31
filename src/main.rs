mod agents;
mod config;
mod model;
mod pty_manager;
mod terminal_launcher;
mod ui;

use std::path::PathBuf;

enum CliAction {
    Run {
        config_path: PathBuf,
        is_custom_config: bool,
    },
    ExitOk,
    ExitError,
}

fn parse_cli_args(args: impl IntoIterator<Item = String>) -> CliAction {
    let mut iter = args.into_iter().skip(1);
    let mut custom_path: Option<PathBuf> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return CliAction::ExitOk;
            }
            "-V" | "--version" => {
                println!("codeploy {}", env!("CARGO_PKG_VERSION"));
                return CliAction::ExitOk;
            }
            "-c" | "--config" => {
                let Some(path) = iter.next() else {
                    eprintln!("Error: '{arg}' requiere una ruta a projects.toml.");
                    print_usage();
                    return CliAction::ExitError;
                };
                custom_path = Some(PathBuf::from(path));
            }
            other if other.starts_with('-') => {
                eprintln!("Error: opción desconocida '{other}'.");
                print_usage();
                return CliAction::ExitError;
            }
            positional => {
                if custom_path.is_some() {
                    eprintln!("Error: argumento posicional inesperado '{positional}'.");
                    print_usage();
                    return CliAction::ExitError;
                }
                custom_path = Some(PathBuf::from(positional));
            }
        }
    }

    let is_custom_config = custom_path.is_some();
    CliAction::Run {
        config_path: custom_path.unwrap_or_else(config::default_config_path),
        is_custom_config,
    }
}

fn print_usage() {
    println!(
        "CoDeploy {} — Gestor de proyectos locales con múltiples terminales\n\n\
         Uso:\n  \
           codeploy [OPCIONES] [RUTA_PROJECTS_TOML]\n\n\
         Opciones:\n  \
           -c, --config <RUTA>   Usa un archivo projects.toml personalizado\n  \
           -h, --help            Muestra esta ayuda y sale\n  \
           -V, --version         Muestra la versión instalada y sale",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> gtk4::glib::ExitCode {
    match parse_cli_args(std::env::args()) {
        CliAction::Run {
            config_path,
            is_custom_config,
        } => ui::run(config_path, is_custom_config),
        CliAction::ExitOk => gtk4::glib::ExitCode::SUCCESS,
        CliAction::ExitError => gtk4::glib::ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_handle_help_version_config_and_unknown_flags() {
        assert!(matches!(
            parse_cli_args(["codeploy".into(), "--help".into()]),
            CliAction::ExitOk
        ));
        assert!(matches!(
            parse_cli_args(["codeploy".into(), "-V".into()]),
            CliAction::ExitOk
        ));
        assert!(matches!(
            parse_cli_args(["codeploy".into(), "--desconocida".into()]),
            CliAction::ExitError
        ));
        assert!(matches!(
            parse_cli_args(["codeploy".into(), "--config".into()]),
            CliAction::ExitError
        ));
        match parse_cli_args([
            "codeploy".into(),
            "--config".into(),
            "/tmp/custom.toml".into(),
        ]) {
            CliAction::Run {
                config_path,
                is_custom_config,
            } => {
                assert_eq!(config_path, PathBuf::from("/tmp/custom.toml"));
                assert!(is_custom_config);
            }
            _ => panic!("se esperaba CliAction::Run"),
        }
        match parse_cli_args(["codeploy".into()]) {
            CliAction::Run {
                is_custom_config, ..
            } => assert!(!is_custom_config),
            _ => panic!("se esperaba CliAction::Run"),
        }
    }
}
