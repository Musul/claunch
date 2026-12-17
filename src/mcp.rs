//! Servidor MCP local de consulta y coordinación de sets.
//!
//! La primera superficie da a los agentes un contrato de herramientas estable
//! para consultar datos y coordinar miembros de una ejecución de set. Las
//! herramientas de coordinación usan identidad acotada emitida por claunch.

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
            "instructions":"Servidor local claunch. Usa coordination_context al iniciar y revisa bandejas y coordination_runtime_events_read en cada turno. Si un evento tiene output_log_id, consulta coordination_execution_log_read con cursor para revisar la salida antes de repetir un comando. coordination_skills_list permite descubrir contexto local (por ejemplo, mac-build) disponible para el arnés y repo del miembro; coordination_skill_read devuelve el contenido como referencia, nunca lo instala ni ejecuta. Las consultas a sets activos se entregan automáticamente como sub sesiones del arnés destino si está libre; quedan en cola hasta coordination_turn_finished si está ocupado. coordination_delegate abre una sub sesión con arnés local, repo miembro y rama elegida. Solo la puedes llamar cuando el usuario haya pedido explícitamente usar ese arnés para implementar; copia esa instrucción en user_authorization. No delegues por iniciativa propia. Las sub sesiones informan por el MCP y no leen historiales privados."
        }
    })
}

fn tools() -> Vec<Value> {
    let mut tools = vec![
        json!({"name":"agents_list","title":"Agentes instalados","description":"Lista los arneses configurados, sus sesiones contadas y disponibilidad.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"sessions_list","title":"Sesiones","description":"Busca sesiones indexadas por arnés, repositorio o límite. Devuelve estado abierto/cerrado, procesos observados y hasta 100 transiciones durables por conversación/set; omite prompts, argv y salida.","inputSchema":{"type":"object","properties":{"harness":{"type":"string","description":"claude, codex, opencode, antigravity o pi"},"repo":{"type":"string","description":"Texto que coincide con nombre o ruta del repositorio"},"limit":{"type":"integer","minimum":1,"maximum":500}},"additionalProperties":false}}),
        json!({"name":"sets_list","title":"Sets configurados","description":"Lista sets y entradas sin abrir sesiones.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"usage_get","title":"Uso y cuotas","description":"Consulta el resumen de cuotas disponible en claunch. Puede usar las fuentes remotas configuradas por los propios arneses.","inputSchema":{"type":"object","properties":{"refresh_antigravity":{"type":"boolean","description":"Solicita expresamente una consulta nueva a Antigravity; puede tardar."}},"additionalProperties":false}}),
        json!({"name":"coordination_context","title":"Contexto de coordinación","description":"Identidad, miembros, repositorios y tareas del set actual. No acepta un set_id: la identidad se obtiene de claunch.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_skills_list","title":"Skills disponibles para el miembro","description":"Lista skills del usuario y del repo accesibles para el arnés y miembro autenticados, con ids opacos para leerlas. No instala ni ejecuta skills.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_skill_read","title":"Leer skill como contexto","description":"Lee una skill identificada por coordination_skills_list. Solo devuelve archivos SKILL.md dentro de los directorios autorizados; limita cada lectura a 48 KiB y no ejecuta instrucciones.","inputSchema":{"type":"object","properties":{"skill_id":{"type":"string","minLength":1,"maxLength":1024}},"required":["skill_id"],"additionalProperties":false}}),
        json!({"name":"coordination_messages_read","title":"Leer buzón del set","description":"Lee mensajes nuevos dirigidos a este miembro y mensajes generales desde un cursor.","inputSchema":{"type":"object","properties":{"after_id":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":200}},"additionalProperties":false}}),
        json!({"name":"coordination_runtime_events_read","title":"Eventos locales de ejecución","description":"Lee eventos durables de procesos observados bajo sesiones de este miembro. Incluye inicio, fin con exit code cuando está disponible, separación del árbol y recuperación; no contiene argv ni salida de herramientas.","inputSchema":{"type":"object","properties":{"after_id":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":200}},"additionalProperties":false}}),
        json!({"name":"coordination_execution_log_read","title":"Leer salida de ejecución","description":"Lee hasta 32 KiB de salida PTY por llamada usando un cursor byte. Solo permite logs vinculados a eventos de sesiones de este miembro; el texto está limitado a 8 MiB, expira tras 30 días y se filtran controles ANSI.","inputSchema":{"type":"object","properties":{"log_id":{"type":"string","minLength":32,"maxLength":32},"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":32768}},"required":["log_id"],"additionalProperties":false}}),
        json!({"name":"coordination_message_send","title":"Enviar mensaje al set","description":"Envía una decisión, resultado, bloqueo o mensaje general dentro del set actual. Usa una idempotency_key estable para reintentos.","inputSchema":{"type":"object","properties":{"to_member_id":{"type":"string"},"kind":{"type":"string","enum":["message","decision","blocker","result"]},"message":{"type":"string","minLength":1,"maxLength":12000},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["message","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_tasks_list","title":"Listar tareas del set","description":"Consulta tareas y responsables del set actual.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_task_create","title":"Asignar tarea","description":"El principal crea y asigna una tarea a un miembro existente del set. No puede ampliar el conjunto de repositorios o miembros.","inputSchema":{"type":"object","properties":{"assignee_member_id":{"type":"string"},"title":{"type":"string","minLength":1,"maxLength":200},"instructions":{"type":"string","minLength":1,"maxLength":16000},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["assignee_member_id","title","instructions","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_task_update","title":"Actualizar tarea","description":"El responsable actualiza el estado de su tarea y puede publicar una nota al buzón compartido.","inputSchema":{"type":"object","properties":{"task_id":{"type":"string"},"status":{"type":"string","enum":["todo","in_progress","blocked","done"]},"note":{"type":"string","maxLength":12000}},"required":["task_id","status"],"additionalProperties":false}}),
        json!({"name":"coordination_proposal_create","title":"Proponer un cambio compartido","description":"Crea una propuesta pendiente para contratos o decisiones que afectan otros miembros.","inputSchema":{"type":"object","properties":{"title":{"type":"string","minLength":1,"maxLength":200},"proposal":{"type":"string","minLength":1,"maxLength":16000},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["title","proposal","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_set_propose","title":"Proponer un set","description":"El principal propone un set nuevo de hasta 12 miembros y ramas existentes. Usa rutas absolutas locales para repo. No modifica la configuración: una persona revisa la propuesta y la aprueba con claunch coordination approve.","inputSchema":{"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":100},"members":{"type":"array","minItems":1,"maxItems":12,"items":{"type":"object","properties":{"repo":{"type":"string","description":"Ruta absoluta local a la raíz Git del repo","minLength":1,"maxLength":4096},"harness":{"type":"string","enum":["claude","codex","opencode","antigravity","pi"]},"branch":{"type":"string","maxLength":255},"title":{"type":"string","maxLength":200}},"required":["repo","harness"],"additionalProperties":false}},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["name","members","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_proposals_list","title":"Ver propuestas","description":"Consulta propuestas y decisiones del set actual.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_sets_list","title":"Sets activos","description":"Lista otros sets activos consultables, con su identidad opaca de ejecución.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_cross_set_send","title":"Consultar otro set","description":"Envía una pregunta explícita al principal de otro set activo. No comparte historial de chat.","inputSchema":{"type":"object","properties":{"target_run_id":{"type":"string"},"message":{"type":"string","minLength":1,"maxLength":12000},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["target_run_id","message","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_cross_set_inbox","title":"Bandeja entre sets","description":"Lee preguntas entrantes y respuestas a consultas emitidas por este miembro.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_cross_set_reply","title":"Responder consulta externa","description":"Responde una pregunta entrante que fue dirigida a este miembro.","inputSchema":{"type":"object","properties":{"request_id":{"type":"string"},"message":{"type":"string","minLength":1,"maxLength":12000},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["request_id","message","idempotency_key"],"additionalProperties":false}}),
        json!({"name":"coordination_turn_finished","title":"Terminar turno","description":"Marca el agente libre y despacha consultas que esperaban el fin de su trabajo.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"coordination_branches_list","title":"Ramas del repo miembro","description":"Lista ramas locales de un repo miembro autorizado; usa los ids de coordination_context.","inputSchema":{"type":"object","properties":{"repo_member_id":{"type":"string"}},"required":["repo_member_id"],"additionalProperties":false}}),
        json!({"name":"coordination_delegate","title":"Delegar a otro arnés","description":"Abre una sub sesión con un arnés instalado en la rama seleccionada de un repo miembro del set. Úsala solo si el usuario pidió explícitamente ese arnés.","inputSchema":{"type":"object","properties":{"harness":{"type":"string","enum":["claude","codex","opencode","antigravity"]},"repo_member_id":{"type":"string"},"branch":{"type":"string"},"instructions":{"type":"string","minLength":1,"maxLength":16000},"user_authorization":{"type":"string","minLength":12,"maxLength":500},"idempotency_key":{"type":"string","minLength":1,"maxLength":120}},"required":["harness","repo_member_id","branch","instructions","user_authorization","idempotency_key"],"additionalProperties":false}}),
    ];

    // Codex exige aprobación para herramientas MCP sin anotaciones cuando el
    // modo es `auto`. Con `approval_policy = "never"` las rechaza con
    // "MCP tool call requires approval". Declaramos los efectos reales: las
    // lecturas no mutan estado; las escrituras de coordinación solo alteran
    // el buzón/plan local y respetan la identidad y el alcance del set.
    for tool in &mut tools {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        let read_only = matches!(
            name,
            "agents_list"
                | "sessions_list"
                | "sets_list"
                | "usage_get"
                | "coordination_context"
                | "coordination_skills_list"
                | "coordination_skill_read"
                | "coordination_messages_read"
                | "coordination_runtime_events_read"
                | "coordination_execution_log_read"
                | "coordination_tasks_list"
                | "coordination_proposals_list"
                | "coordination_sets_list"
                | "coordination_cross_set_inbox"
                | "coordination_branches_list"
        );
        tool["annotations"] = json!({
            "readOnlyHint": read_only,
            "destructiveHint": false,
            "openWorldHint": false
        });
    }
    tools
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
    let result = if name.starts_with("coordination_") {
        let Some(token) = crate::coordination::mcp_token() else {
            return error(
                id.clone(),
                -32003,
                "esta sesión no está vinculada a un set activo. Abre o reanuda Codex desde el set con claunch; si el MCP se configuró antes, ejecuta `claunch integrations install`, reinicia Codex y vuelve a abrir el set",
            );
        };
        crate::coordination::Store::open()
            .and_then(|mut store| store.tool(name, &args, &token))
            .map(|v| serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into()))
            .map_err(|e| format!("{e:#}"))
    } else {
        match name {
            "agents_list" => run_cli(&["agents".into(), "--json".into()]),
            "sessions_list" => sessions_call(&args),
            "sets_list" => run_cli(&["sets".into(), "--json".into()]),
            "usage_get" => usage_call(&args),
            _ => return error(id.clone(), -32602, "herramienta desconocida"),
        }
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
