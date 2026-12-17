//! Servidor MCP local de solo lectura.
//!
//! La primera superficie da a los agentes un contrato de herramientas estable
//! para consultar sesiones, sets, arneses y límites. No crea ni modifica sets,
//! no abre sesiones y no expone aprobación de planes.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-11-25";

pub fn cli(args: &[String]) -> std::process::ExitCode {
    if args.first().map(String::as_str) != Some("serve") || !args.iter().any(|a| a == "--stdio") {
        eprintln!("uso: claunch mcp serve --stdio");
        return std::process::ExitCode::from(2);
    }
    match serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch mcp: {e:#}");
            std::process::ExitCode::from(1)
        }
    }
}

fn serve() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    let mut initialize_seen = false;
    let mut initialized = false;
    for line in stdin.lock().lines() {
        let line = line?;
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_message(
                    &mut stdout,
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("JSON inválido: {e}")}}),
                )?;
                continue;
            }
        };
        if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if let Some(id) = request.get("id") {
                write_message(
                    &mut stdout,
                    error(id.clone(), -32600, "jsonrpc debe ser 2.0"),
                )?;
            } else {
                write_message(
                    &mut stdout,
                    error(Value::Null, -32600, "jsonrpc debe ser 2.0"),
                )?;
            }
            continue;
        }
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            if let Some(id) = request.get("id") {
                write_message(
                    &mut stdout,
                    error(id.clone(), -32600, "solicitud JSON-RPC inválida"),
                )?;
            }
            continue;
        };
        let id = request.get("id").cloned();
        if let Some(id) = &id
            && !(id.is_string() || id.is_number() || id.is_null())
        {
            write_message(
                &mut stdout,
                error(Value::Null, -32600, "id debe ser texto, número o null"),
            )?;
            continue;
        }
        if id.is_none() {
            // Notifications (incluida notifications/initialized) no llevan respuesta.
            if method == "notifications/exit" {
                break;
            }
            if method == "notifications/initialized" && initialize_seen {
                initialized = true;
            }
            continue;
        }
        let id = id.unwrap_or(Value::Null);
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() {
            write_message(&mut stdout, error(id, -32602, "params debe ser un objeto"))?;
            continue;
        }
        let response = match method {
            "initialize" if !initialize_seen => {
                initialize_seen = true;
                initialize(&id, &params)
            }
            "initialize" => error(id, -32600, "el servidor ya se inicializó"),
            "ping" if initialized => json!({"jsonrpc":"2.0","id":id,"result":{}}),
            "tools/list" if initialized => {
                json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools()}})
            }
            "tools/call" if initialized => call_tool(&id, &params),
            "ping" | "tools/list" | "tools/call" => {
                error(id, -32002, "inicializa el servidor MCP primero")
            }
            _ => error(id, -32601, "método MCP no disponible"),
        };
        write_message(&mut stdout, response)?;
    }
    Ok(())
}

fn write_message(out: &mut impl Write, message: Value) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *out, &message)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn initialize(id: &Value, params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL);
    let supported = [PROTOCOL, "2024-11-05"];
    let version = if supported.contains(&requested) {
        requested
    } else {
        PROTOCOL
    };
    json!({
        "jsonrpc":"2.0", "id":id,
        "result": {
            "protocolVersion":version,
            "capabilities":{"tools":{"listChanged":false}},
            "serverInfo":{"name":"claunch","version":env!("CARGO_PKG_VERSION")},
            "instructions":"Servidor local de consulta. No puede abrir sesiones, modificar sets ni aprobar planes."
        }
    })
}

fn tools() -> Vec<Value> {
    vec![
        json!({"name":"agents_list","title":"Agentes instalados","description":"Lista los arneses configurados, sus sesiones contadas y disponibilidad.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"sessions_list","title":"Sesiones","description":"Busca sesiones indexadas por arnés, repositorio o límite. Devuelve metadatos y estado abierto/cerrado, sin prompts.","inputSchema":{"type":"object","properties":{"harness":{"type":"string","description":"claude, codex, opencode, antigravity o pi"},"repo":{"type":"string","description":"Texto que coincide con nombre o ruta del repositorio"},"limit":{"type":"integer","minimum":1,"maximum":500}},"additionalProperties":false}}),
        json!({"name":"sets_list","title":"Sets configurados","description":"Lista sets y entradas sin abrir sesiones.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"usage_get","title":"Uso y cuotas","description":"Consulta el resumen de cuotas disponible en claunch. Puede usar las fuentes remotas configuradas por los propios arneses.","inputSchema":{"type":"object","properties":{"refresh_antigravity":{"type":"boolean","description":"Solicita expresamente una consulta nueva a Antigravity; puede tardar."}},"additionalProperties":false}}),
    ]
}

fn call_tool(id: &Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error(id.clone(), -32602, "falta el nombre de la herramienta");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return error(id.clone(), -32602, "arguments debe ser un objeto");
    }
    let result = match name {
        "agents_list" => run_cli(&["agents".into(), "--json".into()]),
        "sessions_list" => sessions_call(&args),
        "sets_list" => run_cli(&["sets".into(), "--json".into()]),
        "usage_get" => usage_call(&args),
        _ => return error(id.clone(), -32602, "herramienta desconocida"),
    };
    match result {
        Ok(text) => {
            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}],"isError":false}})
        }
        Err(e) => {
            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":e}],"isError":true}})
        }
    }
}

fn sessions_call(args: &Value) -> Result<String, String> {
    let mut argv = vec!["sessions".to_string(), "--json".to_string()];
    for (key, flag) in [("harness", "--harness"), ("repo", "--repo")] {
        if let Some(v) = args.get(key) {
            let Some(v) = v.as_str() else {
                return Err(format!("{key} debe ser texto"));
            };
            argv.extend([flag.into(), v.into()]);
        }
    }
    if let Some(v) = args.get("limit") {
        let Some(v) = v.as_u64().filter(|n| (1..=500).contains(n)) else {
            return Err("limit debe estar entre 1 y 500".into());
        };
        argv.extend(["--limit".into(), v.to_string()]);
    }
    run_cli(&argv)
}

fn usage_call(args: &Value) -> Result<String, String> {
    let mut argv = vec!["usage".to_string(), "--json".to_string()];
    if args
        .get("refresh_antigravity")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        argv.push("--agy".into());
    }
    run_cli(&argv)
}

fn run_cli(args: &[String]) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("no se encontró claunch: {e}"))?;
    let output = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("no se pudo ejecutar la consulta: {e}"))?;
    let text = String::from_utf8(output.stdout)
        .map_err(|_| "la consulta devolvió texto no UTF-8".to_string())?;
    if !output.status.success() {
        return Err(if text.trim().is_empty() {
            format!("consulta finalizó con {}", output.status)
        } else {
            text
        });
    }
    Ok(text)
}
