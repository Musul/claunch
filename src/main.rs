//! claunch — launcher TUI de repos y sesiones de agentes de código: Claude
//! Code, Codex, opencode, Antigravity y Pi.

mod chat;
mod claude_settings;
mod config;
mod continuity;
mod coordination;
mod data;
mod git;
mod handoff;
mod harness;
mod integrations;
mod language;
mod launch;
mod log;
mod mcp;
mod model_catalog;
mod paths;
mod preflight;
mod runtime;
mod setup;
mod terminal;
mod ui;
mod util;

use std::process::ExitCode;

const HELP: &str = "\
claunch — el centro de mando de tus agentes de código
          Claude Code, Codex, opencode, Antigravity y Pi

uso:
  claunch                       abre la TUI
  claunch open <set>            abre un set por nombre sin TUI
  claunch agents [--json | --installed]
                                agentes detectados: ejecutable, datos y sesiones
                                (--installed: solo los nombres de los instalados)
  claunch sessions [--json] [--harness ID] [--repo NOMBRE] [--limit N]
                                sesiones indexadas, su repo y estado en vivo
  claunch sets [--json]          sets configurados y sus entradas
  claunch mcp serve --stdio      servidor MCP local (consulta y coordinación)
  claunch supervisor [status|start|stop|serve]
                                núcleo persistente local (IPC y registro de eventos)
  claunch integrations [install|status]
                                instala o inspecciona MCP y skills en los arneses
  claunch preflight [--binary RUTA] [--json]
                                prueba un candidato en sandbox temporal; no instala
  claunch coordination proposals
  claunch coordination [approve|reject] <id>
                                revisa propuestas de coordinación (decisión humana)
  claunch bypass [status|on|off] [--yes]
                                bypass global de permisos de Claude (~/.claude/settings.json)
  claunch usage [--json] [--agy]
                                límites y consumo de hoy de todos los agentes
                                (--agy: pregunta también a Antigravity)
  claunch demo                  la interfaz con datos de ejemplo (para mostrarla)
";

#[cfg(windows)]
const HELP_PLATFORM: &str =
    "  claunch setup [--uninstall]   instala en ~/.local/bin y añade perfiles a Windows Terminal
  claunch --version

archivos:
  config y sets   %APPDATA%\\claunch\\config.toml
  índice y log    %LOCALAPPDATA%\\claunch\\
";

#[cfg(not(windows))]
const HELP_PLATFORM: &str = "  claunch setup                 instala en ~/.local/bin
  claunch --version

archivos:
  config y sets   ~/.config/claunch/config.toml
  índice y log    ~/.local/share/claunch/
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("run") => launch::run_main(rest),
        Some("bypass") => claude_settings::cli(rest),
        Some("setup") => setup::main(rest),
        Some("open") => open_set(rest),
        Some("agents" | "harness" | "harnesses") => report(ui::agents(rest)),
        Some("sessions") => report(ui::sessions(rest)),
        Some("sets") => report(ui::sets(rest)),
        Some("mcp") => mcp::cli(rest),
        Some("supervisor") => runtime::cli(rest),
        #[cfg(unix)]
        Some("__capture-pty") => runtime::pty::cli(rest),
        Some("integrations") => integrations::cli(rest),
        Some("preflight") => preflight::cli(rest),
        Some("coordination") => coordination::cli(rest),
        Some("usage") => data::limits::cli(rest),
        Some("snapshot") => report(ui::snapshot(rest)),
        Some("demo") => report(ui::run_demo()),
        Some("-h" | "--help" | "help") => {
            print!("{HELP}{HELP_PLATFORM}");
            ExitCode::SUCCESS
        }
        Some("-V" | "--version") => {
            println!("claunch {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        None => report(ui::run()),
        Some(other) => {
            eprintln!("claunch: subcomando desconocido «{other}»\n\n{HELP}{HELP_PLATFORM}");
            ExitCode::from(2)
        }
    }
}

fn report(r: anyhow::Result<()>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch: {e:#}");
            crate::warn_log!("{e:#}");
            ExitCode::from(1)
        }
    }
}

/// `claunch open <set>`: abre un set sin pasar por la TUI (atajos, scripts).
fn open_set(args: &[String]) -> ExitCode {
    let name = args.join(" ");
    let (cfg, err) = config::Config::load();
    if let Some(e) = err {
        eprintln!("claunch: {e}");
        return ExitCode::from(1);
    }
    let Some(idx) = cfg
        .sets
        .iter()
        .position(|s| util::fold(&s.name) == util::fold(&name))
    else {
        eprintln!(
            "claunch: no hay un set llamado «{name}». Sets: {}",
            cfg.sets
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        return ExitCode::from(1);
    };
    report(ui::open_set_headless(cfg, idx))
}
