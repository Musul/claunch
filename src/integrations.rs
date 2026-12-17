//! Instalación del MCP y la skill de coordinación en los arneses disponibles.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::Context;
use serde_json::{Value, json};

pub fn cli(args: &[String]) -> ExitCode {
    let result = match args.first().map(String::as_str).unwrap_or("install") {
        "install" => install(),
        "status" => status(),
        other => Err(anyhow::anyhow!(
            "uso: claunch integrations [install|status] (no se reconoce {other})"
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch integrations: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn install() -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("no se pudo resolver la ruta de claunch")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    install_for(&exe)
}

pub(crate) fn install_for(exe: &Path) -> anyhow::Result<()> {
    let source = include_bytes!("../skills/claunch-coordination/SKILL.md");
    let h = home();
    let skills = [
        h.join(".agents/skills/claunch-coordination/SKILL.md"),
        h.join(".claude/skills/claunch-coordination/SKILL.md"),
        h.join(".config/opencode/skills/claunch-coordination/SKILL.md"),
        h.join(".gemini/config/skills/claunch-coordination/SKILL.md"),
    ];
    for path in skills {
        write_atomic(&path, source)?;
    }

    // Codex CLI: merge an owned MCP table into config.toml, preserving user settings.
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".codex"));
    let codex = codex_home.join("config.toml");
    let mut toml = if codex.exists() {
        std::fs::read_to_string(&codex)
            .with_context(|| format!("no se pudo leer {}", codex.display()))?
    } else {
        String::new()
    };
    if !toml.contains("[mcp_servers.claunch]") {
        toml.push_str(&format!("\n[mcp_servers.claunch]\ncommand = {}\nargs = [\"mcp\", \"serve\", \"--stdio\"]\nstartup_timeout_sec = 10\n", toml_string(&exe.to_string_lossy())));
        write_atomic(&codex, toml.as_bytes())?;
    }

    // OpenCode and Antigravity use JSON MCP maps. Preserve all unrelated entries.
    merge_json_server(
        &h.join(".config/opencode/opencode.json"),
        "mcp",
        "servers",
        &exe,
        true,
    )?;
    let gemini_config = std::env::var_os("GEMINI_CLI_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".gemini"));
    merge_json_server(
        &gemini_config.join("config/mcp_config.json"),
        "mcpServers",
        "",
        &exe,
        false,
    )?;

    // Claude Code CLI manages its own user-scoped config and preserves other servers.
    if crate::paths::which("claude").is_some() {
        let out = Command::new("claude")
            .args([
                "mcp",
                "add",
                "--scope",
                "user",
                "claunch",
                "--",
                &exe.to_string_lossy(),
                "mcp",
                "serve",
                "--stdio",
            ])
            .output();
        match out {
            Ok(out) if out.status.success() => println!("Claude Code: MCP instalado"),
            Ok(out) => eprintln!(
                "Claude Code: no se pudo registrar MCP: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => eprintln!("Claude Code: no se pudo ejecutar claude: {e}"),
        }
    }

    println!("Skill de coordinación instalada para Claude Code, Codex, OpenCode y Antigravity.");
    println!(
        "MCP claunch instalado en Codex, OpenCode y Antigravity; Claude se registra si su CLI está disponible."
    );
    println!("Reinicia los arneses abiertos para que carguen la integración.");
    Ok(())
}

fn status() -> anyhow::Result<()> {
    let h = home();
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".codex"));
    let gemini_config = std::env::var_os("GEMINI_CLI_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".gemini"));
    for (name, path) in [
        (
            "Skill compartida",
            h.join(".agents/skills/claunch-coordination/SKILL.md"),
        ),
        ("Codex MCP", codex_home.join("config.toml")),
        ("OpenCode MCP", h.join(".config/opencode/opencode.json")),
        (
            "Antigravity MCP",
            gemini_config.join("config/mcp_config.json"),
        ),
    ] {
        println!(
            "{}: {}",
            name,
            if path.exists() {
                "instalado"
            } else {
                "no instalado"
            }
        );
    }
    Ok(())
}

fn merge_json_server(
    path: &Path,
    outer: &str,
    inner: &str,
    exe: &Path,
    opencode: bool,
) -> anyhow::Result<()> {
    let mut root: Value = if path.exists() {
        serde_json::from_slice(
            &std::fs::read(path).with_context(|| format!("no se pudo leer {}", path.display()))?,
        )
        .with_context(|| format!("JSON inválido en {}; no se modificó", path.display()))?
    } else {
        json!({})
    };
    let root_obj = root
        .as_object_mut()
        .context("la raíz de configuración debe ser un objeto")?;
    let group = root_obj.entry(outer).or_insert_with(|| json!({}));
    let group_obj = group
        .as_object_mut()
        .context("la sección MCP debe ser un objeto")?;
    let servers = if inner.is_empty() {
        group_obj
    } else {
        group_obj
            .entry(inner)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("la lista MCP debe ser un objeto")?
    };
    let server = if opencode {
        json!({"type":"local","command":[exe,"mcp","serve","--stdio"],"timeout":10000,"pool":false})
    } else {
        json!({"command":exe,"args":["mcp","serve","--stdio"],"timeoutSeconds":10})
    };
    servers.insert("claunch".into(), server);
    let bytes = serde_json::to_vec_pretty(&root)?;
    write_atomic(path, &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("claunch-tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)
        .with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("no se pudo instalar {}", path.display()))?;
    Ok(())
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
