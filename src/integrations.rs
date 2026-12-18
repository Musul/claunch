//! Instalación del MCP y la skill de coordinación en los arneses disponibles.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};

const CODEX_SET_ENV: [&str; 4] = [
    "CLAUNCH_COORDINATION_TOKEN",
    "CLAUNCH_SET_RUN_ID",
    "CLAUNCH_SET_MEMBER_ID",
    "CLAUNCH_DATA_DIR",
];

pub fn cli(args: &[String]) -> ExitCode {
    let result = match args.first().map(String::as_str).unwrap_or("install") {
        "install" => install(),
        "install-codex" => install_codex(),
        "status" => status(),
        other => Err(anyhow::anyhow!(
            "uso: claunch integrations [install|install-codex|status] (no se reconoce {other})"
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
    let exe = crate::paths::claunch_executable()
        .context("no se pudo resolver un ejecutable vigente de claunch")?;
    install_for(&exe)
}

fn install_codex() -> anyhow::Result<()> {
    let exe = crate::paths::claunch_executable()
        .context("no se pudo resolver un ejecutable vigente de claunch")?;
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"));
    let codex = codex_home.join("config.toml");
    let content = if codex.exists() {
        std::fs::read_to_string(&codex)
            .with_context(|| format!("no se pudo leer {}", codex.display()))?
    } else {
        String::new()
    };
    let updated = ensure_codex_mcp(&content, &exe)?;
    if updated != content {
        write_atomic(&codex, updated.as_bytes())?;
    }
    set_private_permissions(&codex)?;
    println!("Codex MCP actualizado y con identidad de set habilitada.");
    println!("Reinicia Codex para cargar la configuración.");
    Ok(())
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
    install_codex_for(exe, &h)?;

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

fn install_codex_for(exe: &Path, home: &Path) -> anyhow::Result<()> {
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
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
    set_private_permissions(&codex)?;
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
        let state = if name == "Codex MCP" {
            codex_mcp_status(&path)
        } else if path.exists() {
            "instalado".to_string()
        } else {
            "no instalado".to_string()
        };
        println!("{}: {}", name, state);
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
    println!("Codex CLI MCP: {}", codex_cli_server_status());
    println!(
        "Codex claunch MCP handshake: {}",
        probe_codex_mcp(&codex_home.join("config.toml"))
    );
    Ok(())
}

/// Comprueba el protocolo stdio fuera del proceso Codex. `codex mcp list` solo
/// describe la configuración; `auth_status` no es el estado de conexión.
/// Limitamos la ejecución a la entrada `claunch` exacta y a un timeout corto.
fn probe_codex_mcp(config_path: &Path) -> String {
    let configured = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|root| {
            let server = root.get("mcp_servers")?.get("claunch")?;
            let command = server.get("command")?.as_str()?.to_string();
            let args = server
                .get("args")?
                .as_array()?
                .iter()
                .map(|value| value.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            Some((command, args))
        });
    let Some((command, args)) = configured else {
        return "no se pudo probar: configuración claunch ausente o inválida".into();
    };
    if args != ["mcp", "serve", "--stdio"]
        || Path::new(&command).file_name().and_then(|s| s.to_str()) != Some("claunch")
    {
        return "no se probó: comando o argumentos no corresponden a claunch MCP".into();
    }

    let mut child = match Command::new(command)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return format!("no se pudo iniciar: {error}"),
    };
    let Some(mut input) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return "falló: stdin no disponible".into();
    };
    let Some(output) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return "falló: stdout no disponible".into();
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.send(format!("__IO_ERROR__:{error}"));
                    break;
                }
            }
        }
    });

    let result = (|| -> anyhow::Result<String> {
        let initialize = json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"claunch-integrations-status","version":env!("CARGO_PKG_VERSION")}
            }
        });
        writeln!(input, "{}", initialize)?;
        input.flush()?;
        let hello = probe_response(&rx)?;
        let hello: Value =
            serde_json::from_str(&hello).context("initialize devolvió JSON inválido")?;
        let server = hello
            .get("result")
            .and_then(|result| result.get("serverInfo"))
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .context("initialize no devolvió result.serverInfo.name")?;

        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
        )?;
        input.flush()?;
        let tools: Value = serde_json::from_str(&probe_response(&rx)?)
            .context("tools/list devolvió JSON inválido")?;
        let tools = tools
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .context("tools/list no devolvió result.tools")?;
        Ok(format!(
            "responde · {server} · {} herramientas",
            tools.len()
        ))
    })();
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap_or_else(|error| format!("falló el handshake: {error:#}"))
}

fn probe_response(receiver: &mpsc::Receiver<String>) -> anyhow::Result<String> {
    let line = receiver
        .recv_timeout(Duration::from_secs(4))
        .context("timeout esperando respuesta MCP")?;
    if let Some(error) = line.strip_prefix("__IO_ERROR__:") {
        anyhow::bail!("error leyendo stdout MCP: {error}");
    }
    Ok(line)
}

/// Consulta la vista estructurada del propio CLI; `auth_status` es un campo
/// distinto de `enabled` y no debe interpretarse como estado de conexión.
fn codex_cli_server_status() -> String {
    let output = match Command::new("codex")
        .args(["mcp", "list", "--json"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => return format!("no se pudo consultar (exit {})", output.status),
        Err(error) => return format!("no disponible ({error})"),
    };
    let servers: Vec<Value> = match serde_json::from_slice(&output.stdout) {
        Ok(servers) => servers,
        Err(error) => return format!("respuesta JSON inválida ({error})"),
    };
    match servers
        .iter()
        .find(|server| server.get("name").and_then(Value::as_str) == Some("claunch"))
    {
        None => "claunch no aparece en la configuración del CLI".into(),
        Some(server) => {
            let enabled = server
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let auth = server
                .get("auth_status")
                .and_then(Value::as_str)
                .unwrap_or("desconocido");
            let state = if enabled {
                "habilitado"
            } else {
                "deshabilitado"
            };
            format!("{state} (auth_status={auth}; campo independiente)")
        }
    }
}

fn codex_mcp_status(path: &Path) -> String {
    if !path.exists() {
        return "no instalado".into();
    }
    let current = crate::paths::claunch_executable()
        .ok()
        .and_then(|path| path.canonicalize().ok())
        .unwrap_or_default();
    let configured = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|root| {
            let server = root.get("mcp_servers")?.get("claunch")?;
            let command = server.get("command")?.as_str()?.to_string();
            let args = server
                .get("args")?
                .as_array()?
                .iter()
                .map(|value| value.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            Some((command, args))
        });
    let Some((command, args)) = configured else {
        return "registrado, pero no se pudo validar; ejecuta claunch integrations install".into();
    };
    let configured_path = Path::new(&command)
        .canonicalize()
        .unwrap_or_else(|_| Path::new(&command).to_path_buf());
    if configured_path == current && args == ["mcp", "serve", "--stdio"] {
        "instalado y actualizado".into()
    } else {
        "ruta o argumentos desactualizados; ejecuta claunch integrations install".into()
    }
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
            "\n[mcp_servers.claunch]\ncommand = {}\nargs = [\"mcp\", \"serve\", \"--stdio\"]\nstartup_timeout_sec = 10\nenv_vars = [\"{}\", \"{}\", \"{}\", \"{}\"]\n",
            toml_string(&exe.to_string_lossy()),
            CODEX_SET_ENV[0],
            CODEX_SET_ENV[1],
            CODEX_SET_ENV[2],
            CODEX_SET_ENV[3]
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
    for name in missing {
        vars.push(toml::Value::String((*name).to_string()));
    }
    let mut values = toml::map::Map::new();
    values.insert("env_vars".to_string(), toml::Value::Array(vars));
    let env_vars = toml::to_string(&toml::Value::Table(values))?;
    let mut updated = content.to_string();
    for assignment in [
        format!("command = {}", toml_string(&exe.to_string_lossy())),
        "args = [\"mcp\", \"serve\", \"--stdio\"]".to_string(),
        env_vars.trim_end().to_string(),
    ] {
        updated = replace_codex_assignment(&updated, &assignment)?;
    }
    let _: toml::Value = toml::from_str(&updated)
        .context("la reparación de mcp_servers.claunch produjo TOML inválido; no se modificó")?;
    Ok(updated)
}

fn replace_codex_assignment(content: &str, assignment: &str) -> anyhow::Result<String> {
    let key = assignment
        .split_once('=')
        .map(|(key, _)| key.trim())
        .context("asignación TOML sin clave")?;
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
    let existing = (start + 1..end).find(|i| is_assignment(&lines[*i], key));
    if let Some(index) = existing {
        let last = if matches!(key, "args" | "env_vars") {
            toml_array_assignment_end(&lines, index, end)
                .with_context(|| format!("no se pudo actualizar {key} multilínea en config.toml"))?
        } else {
            index
        };
        let indent = lines[index]
            .chars()
            .take_while(|c| c.is_whitespace())
            .collect::<String>();
        lines.splice(index..=last, [format!("{indent}{assignment}\n")]);
    } else {
        if end > 0 && !lines[end - 1].ends_with('\n') {
            lines[end - 1].push('\n');
        }
        lines.insert(end, format!("{assignment}\n"));
    }
    Ok(lines.concat())
}

fn is_assignment(line: &str, key: &str) -> bool {
    let line = line.trim_start();
    line.strip_prefix(key)
        .is_some_and(|tail| tail.trim_start().starts_with('='))
        || line
            .strip_prefix(&format!("\"{key}\""))
            .is_some_and(|tail| tail.trim_start().starts_with('='))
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
    let tmp = path.with_extension(format!(
        "claunch-tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> anyhow::Result<()> {
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("no se pudo crear {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("no se pudo guardar {}", tmp.display()))?;
        drop(file);
        std::fs::rename(&tmp, path)
            .with_context(|| format!("no se pudo instalar {}", path.display()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result?;
    Ok(())
}

fn set_private_permissions(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).with_context(
            || {
                format!(
                    "no se pudieron restringir los permisos de {}",
                    path.display()
                )
            },
        )?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
