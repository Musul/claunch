//! Instalación del MCP y la skill de coordinación en los arneses disponibles.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::Context;
use serde_json::{Value, json};

const CODEX_SET_ENV: [&str; 3] = [
    "CLAUNCH_COORDINATION_TOKEN",
    "CLAUNCH_SET_RUN_ID",
    "CLAUNCH_SET_MEMBER_ID",
];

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

    // Codex CLI filters environment variables passed to MCP servers. Explicitly
    // forward claunch's per-session set identity; never write token values here.
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".codex"));
    let codex = codex_home.join("config.toml");
    let content = if codex.exists() {
        std::fs::read_to_string(&codex)
            .with_context(|| format!("no se pudo leer {}", codex.display()))?
    } else {
        String::new()
    };
    let updated = ensure_codex_mcp(&content, exe)?;
    if updated != content {
        write_atomic(&codex, updated.as_bytes())?;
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
    let codex_vars = codex_home_env_status(&codex_home.join("config.toml"));
    println!(
        "Codex set identity forwarding: {}",
        if codex_vars {
            "configurado"
        } else {
            "falta; ejecuta claunch integrations install y reinicia Codex"
        }
    );
    Ok(())
}

fn ensure_codex_mcp(content: &str, exe: &Path) -> anyhow::Result<String> {
    let root: toml::Value = if content.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        toml::from_str(content).context("config.toml de Codex inválido; no se modificó")?
    };
    let server = root.get("mcp_servers").and_then(|v| v.get("claunch"));
    let Some(server) = server else {
        let block = format!(
            "\n[mcp_servers.claunch]\ncommand = {}\nargs = [\"mcp\", \"serve\", \"--stdio\"]\nstartup_timeout_sec = 10\nenv_vars = [\"{}\", \"{}\", \"{}\"]\n",
            toml_string(&exe.to_string_lossy()),
            CODEX_SET_ENV[0],
            CODEX_SET_ENV[1],
            CODEX_SET_ENV[2]
        );
        return Ok(format!("{}{}", content, block));
    };
    let table = server
        .as_table()
        .context("mcp_servers.claunch debe ser una tabla TOML")?;
    let mut vars = match table.get("env_vars") {
        None => Vec::new(),
        Some(toml::Value::Array(values)) => values.clone(),
        Some(_) => anyhow::bail!("mcp_servers.claunch.env_vars debe ser una lista"),
    };
    let mut forwarded = std::collections::HashSet::new();
    for value in &vars {
        if let Some(name) = value.as_str() {
            forwarded.insert(name.to_string());
        } else if let Some(item) = value.as_table()
            && let Some(name) = item.get("name").and_then(toml::Value::as_str)
        {
            if item.get("source").and_then(toml::Value::as_str) == Some("remote")
                && CODEX_SET_ENV.contains(&name)
            {
                anyhow::bail!(
                    "env_vars reenvía {name} desde source=remote; requiere la sesión local"
                );
            }
            forwarded.insert(name.to_string());
        }
    }
    let missing: Vec<_> = CODEX_SET_ENV
        .iter()
        .filter(|name| !forwarded.contains(**name))
        .collect();
    if missing.is_empty() {
        return Ok(content.to_string());
    }
    for name in missing {
        vars.push(toml::Value::String((*name).to_string()));
    }
    let mut values = toml::map::Map::new();
    values.insert("env_vars".to_string(), toml::Value::Array(vars));
    let assignment = toml::to_string(&toml::Value::Table(values))?;
    let assignment = assignment.trim_end();
    let mut lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    let start = lines
        .iter()
        .position(|line| is_claunch_table_header(line))
        .context("config.toml define mcp_servers.claunch pero no se encontró su encabezado")?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find_map(|(i, line)| is_table_header(line).then_some(i))
        .unwrap_or(lines.len());
    let assignment_line = (start + 1..end).find(|i| is_env_vars_assignment(&lines[*i]));
    if let Some(index) = assignment_line {
        let last = toml_array_assignment_end(&lines, index, end)
            .context("no se pudo actualizar env_vars multilínea en config.toml")?;
        let indent = lines[index]
            .chars()
            .take_while(|c| c.is_whitespace())
            .collect::<String>();
        lines.splice(index..=last, [format!("{indent}{assignment}\n")]);
    } else {
        let insert = end;
        if insert > 0 && !lines[insert - 1].ends_with('\n') {
            lines[insert - 1].push('\n');
        }
        lines.insert(insert, format!("{assignment}\n"));
    }
    let updated = lines.concat();
    let _: toml::Value = toml::from_str(&updated)
        .context("la actualización de env_vars produjo TOML inválido; no se modificó")?;
    Ok(updated)
}

fn is_table_header(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('[') && toml::from_str::<toml::Value>(&format!("{line}\n")).is_ok()
}

fn is_claunch_table_header(line: &str) -> bool {
    let line = line.trim();
    if !line.starts_with('[') || line.starts_with("[[") {
        return false;
    }
    let Ok(value) = toml::from_str::<toml::Value>(&format!("{line}\n")) else {
        return false;
    };
    value
        .get("mcp_servers")
        .and_then(|v| v.get("claunch"))
        .and_then(toml::Value::as_table)
        .is_some_and(toml::Table::is_empty)
}

fn is_env_vars_assignment(line: &str) -> bool {
    let line = line.trim_start();
    line.strip_prefix("env_vars")
        .is_some_and(|tail| tail.trim_start().starts_with('='))
        || line
            .strip_prefix("\"env_vars\"")
            .is_some_and(|tail| tail.trim_start().starts_with('='))
}

fn toml_array_assignment_end(lines: &[String], start: usize, end: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut opened = false;
    let mut in_basic = false;
    let mut in_literal = false;
    let mut escape = false;
    for (index, line) in lines.iter().enumerate().take(end).skip(start) {
        let value = if index == start {
            line.split_once('=')?.1
        } else {
            line.as_str()
        };
        for ch in value.chars() {
            if escape {
                escape = false;
                continue;
            }
            if in_basic && ch == '\\' {
                escape = true;
                continue;
            }
            if !in_literal && ch == '"' {
                in_basic = !in_basic;
                continue;
            }
            if !in_basic && ch == '\'' {
                in_literal = !in_literal;
                continue;
            }
            if !in_basic && !in_literal {
                if ch == '#' {
                    break;
                }
                if ch == '[' {
                    depth += 1;
                    opened = true;
                } else if ch == ']' {
                    depth -= 1;
                    if opened && depth == 0 {
                        return Some(index);
                    }
                }
            }
        }
    }
    None
}

fn codex_home_env_status(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|root| {
            root.get("mcp_servers")?
                .get("claunch")?
                .get("env_vars")?
                .as_array()
                .cloned()
        })
        .is_some_and(|values| {
            CODEX_SET_ENV.iter().all(|required| {
                values.iter().any(|value| {
                    value.as_str() == Some(*required)
                        || value.as_table().is_some_and(|item| {
                            item.get("name").and_then(toml::Value::as_str) == Some(*required)
                                && item.get("source").and_then(toml::Value::as_str)
                                    != Some("remote")
                        })
                })
            })
        })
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
