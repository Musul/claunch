//! Exportador de Codex (rollouts `sessions/AAAA/MM/DD/rollout-*.jsonl`, TRA B.2).
//!
//! Orden de archivo. Una sola fuente por cosa, para no duplicar: prompts y
//! respuestas de los `event_msg` `item_completed` (`UserMessage` y
//! `AgentMessage`, este con partes `"Text"` en mayúscula) y herramientas de
//! los `response_item` (`function_call`, `custom_tool_call`…). La respuesta
//! del usuario a `request_user_input` va en su `function_call_output`.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use super::export::{self, COMPACTED, Transcript};

/// Líneas mayores (salidas de varios MB) no se analizan.
const MAX_LINE: usize = 8 << 20;
/// Marca que el IDE antepone al texto real del usuario (igual que el índice).
const REQUEST_MARK: &str = "## My request for Codex:";
const IDE_PREFIX: &str = "# Context from my IDE setup:";
/// Envoltorios de contexto que Codex guarda como mensaje de usuario.
const SYSTEM_TAGS: [&str; 7] = [
    "<environment_context",
    "<user_instructions",
    "<turn_aborted",
    "<permissions",
    "<collaboration_mode",
    "<subagent_notification",
    "<skill>",
];
/// Herramientas de subagentes: su argumento es la tarea o el destino.
const AGENT_TOOLS: [&str; 6] = [
    "spawn_agent",
    "send_message",
    "followup_task",
    "wait_agent",
    "list_agents",
    "interrupt_agent",
];

pub fn read(path: &Path) -> anyhow::Result<Transcript> {
    let mut t = Transcript::default();
    let mut questions: HashSet<String> = HashSet::new();
    export::for_each_line(path, MAX_LINE, |raw| {
        // Lo más pesado (razonamiento, salidas) se descarta sin parsear.
        let head = &raw[..raw.len().min(400)];
        let has = |needle: &[u8]| memchr::memmem::find(head, needle).is_some();
        if has(b"\"type\":\"reasoning\"")
            || (has(b"\"type\":\"function_call_output\"") && questions.is_empty())
        {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(raw) else {
            return;
        };
        let ts = export::str_of(&v, "timestamp").and_then(export::iso_ms);
        let p = v.get("payload").unwrap_or(&Value::Null);
        let ptype = export::str_of(p, "type").unwrap_or("");
        match export::str_of(&v, "type").unwrap_or("") {
            "event_msg" => match ptype {
                "item_completed" => {
                    let item = p.get("item").unwrap_or(&Value::Null);
                    match export::str_of(item, "type").unwrap_or("") {
                        "UserMessage" => {
                            if let Some(text) = item.get("content").and_then(human_text) {
                                t.user(&text, ts);
                            }
                        }
                        "AgentMessage" => {
                            for part in item
                                .get("content")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                            {
                                if matches!(
                                    export::str_of(part, "type"),
                                    Some("Text" | "text" | "output_text")
                                ) && let Some(text) = export::str_of(part, "text")
                                {
                                    t.text(text);
                                }
                            }
                        }
                        "ContextCompaction" => t.mark(COMPACTED),
                        _ => {}
                    }
                }
                // Variante antigua del prompt.
                "user_message" => {
                    if let Some(text) = p.get("message").and_then(human_text) {
                        t.user(&text, ts);
                    }
                }
                _ => {}
            },
            "response_item" => match ptype {
                "function_call" => {
                    let name = export::str_of(p, "name").unwrap_or("herramienta");
                    let call = export::str_of(p, "call_id");
                    let args = p
                        .get("arguments")
                        .map(export::json_or_value)
                        .unwrap_or(Value::Null);
                    if name == "request_user_input"
                        && let Some(c) = call
                    {
                        questions.insert(c.to_string());
                    }
                    t.tool(name, &function_arg(name, &args), call);
                }
                "function_call_output" => {
                    if let Some(call) =
                        export::str_of(p, "call_id").filter(|c| questions.contains(*c))
                    {
                        let out = p
                            .get("output")
                            .map(export::json_or_value)
                            .unwrap_or(Value::Null);
                        let answers = out
                            .get("answers")
                            .map(export::strings)
                            .unwrap_or_else(|| export::strings(&out));
                        t.answer(Some(call), answers);
                    }
                }
                "custom_tool_call" => {
                    let name = export::str_of(p, "name").unwrap_or("herramienta");
                    let input = p.get("input").and_then(Value::as_str).unwrap_or("");
                    t.tool(name, &custom_arg(name, input), export::str_of(p, "call_id"));
                }
                "web_search_call" => {
                    let query = p
                        .get("action")
                        .and_then(|a| export::str_of(a, "query"))
                        .unwrap_or("");
                    t.tool("web_search", query, None);
                }
                // Otras llamadas (`tool_search_call`, `image_generation_call`…): una línea.
                other if other.ends_with("_call") => {
                    t.tool(other.trim_end_matches("_call"), "", None)
                }
                _ => {}
            },
            "compacted" => t.mark(COMPACTED),
            _ => {}
        }
    })?;
    Ok(t)
}

/// Texto humano de un mensaje: sin el envoltorio del IDE ni contexto de sistema.
fn human_text(content: &Value) -> Option<String> {
    let mut text = String::new();
    let mut image = false;
    let parts = match content {
        Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
        Value::Array(a) => a.clone(),
        _ => return None,
    };
    for part in &parts {
        match (
            export::str_of(part, "type"),
            part.get("text").and_then(Value::as_str),
        ) {
            (Some("text" | "input_text"), Some(t)) => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            (Some(k), _) if k.contains("image") => image = true,
            _ => {}
        }
    }
    let body = match text.find(REQUEST_MARK) {
        Some(i) => &text[i + REQUEST_MARK.len()..],
        None if text.trim_start().starts_with(IDE_PREFIX) => "",
        None => &text,
    };
    let body = body.trim();
    if body.is_empty() {
        return image.then(|| "[imagen]".to_string());
    }
    if SYSTEM_TAGS.iter().any(|t| body.starts_with(t)) {
        return None;
    }
    Some(if image {
        format!("{body} [imagen]")
    } else {
        body.to_string()
    })
}

/// Argumento principal de una `function_call` (TRA B.2).
fn function_arg(name: &str, args: &Value) -> String {
    let command = |key: &str| match args.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        // Variantes antiguas: lista de argumentos (`["bash", "-lc", "…"]`).
        Some(Value::Array(a)) => Some(
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    };
    let found = match name {
        "shell_command" | "shell" => command("command"),
        "exec_command" => command("cmd").or_else(|| command("command")),
        "view_image" => export::str_of(args, "path").map(str::to_string),
        "update_plan" => Some(String::new()),
        "request_user_input" => args.get("questions").and_then(Value::as_array).map(|qs| {
            qs.iter()
                .filter_map(|q| export::str_of(q, "question"))
                .collect::<Vec<_>>()
                .join(" · ")
        }),
        n if AGENT_TOOLS.contains(&n) => export::str_of(args, "task_name")
            .or_else(|| export::str_of(args, "target"))
            .map(str::to_string),
        _ => None,
    };
    found
        .or_else(|| export::first_string(args))
        .unwrap_or_default()
}

/// Argumento de una `custom_tool_call`: rutas del parche, o un resumen del código.
fn custom_arg(name: &str, input: &str) -> String {
    match name {
        "apply_patch" => export::patch_paths(input),
        "exec" => format!("código, {} líneas", input.lines().count()),
        _ => input
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::Item;
    use serde_json::json;

    fn line(ts: &str, kind: &str, payload: Value) -> String {
        json!({"timestamp": ts, "type": kind, "payload": payload}).to_string()
    }

    fn user(text: &str) -> String {
        line(
            "2026-07-16T13:17:50.000Z",
            "event_msg",
            json!({"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}),
        )
    }

    fn agent(text: &str) -> String {
        line(
            "2026-07-16T13:18:10.000Z",
            "event_msg",
            json!({"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}}),
        )
    }

    fn item(p: Value) -> String {
        line("2026-07-16T13:18:00.000Z", "response_item", p)
    }

    #[test]
    fn reads_prompts_answers_tools_and_marks() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("rollout.jsonl");
        let lines = [
            line("2026-07-16T13:17:49.000Z", "session_meta", json!({"id": "x", "cwd": "/r"})),
            user("<environment_context>\n<cwd>/r</cwd>\n</environment_context>"),
            user("# Context from my IDE setup:\n\n## Active file: a.rs\n\n## My request for Codex:\nhaz el resumen inventado"),
            item(json!({"type": "reasoning", "summary": []})),
            item(json!({"type": "function_call", "name": "shell_command", "arguments": "{\"command\":\"cargo test\",\"workdir\":\"/r\"}", "call_id": "c1"})),
            item(json!({"type": "function_call_output", "call_id": "c1", "output": "muchas líneas"})),
            item(json!({"type": "function_call", "name": "request_user_input", "arguments": "{\"questions\":[{\"id\":\"q\",\"question\":\"¿Cuál?\"}]}", "call_id": "c2"})),
            item(json!({"type": "function_call_output", "call_id": "c2", "output": "{\"answers\":{\"q\":{\"answers\":[\"la segunda\"]}}}"})),
            item(json!({"type": "custom_tool_call", "name": "apply_patch", "input": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** End Patch", "call_id": "c3"})),
            item(json!({"type": "custom_tool_call", "name": "exec", "input": "const a = 1;\nconsole.log(a);"})),
            item(json!({"type": "web_search_call", "action": {"query": "clap -- separador"}})),
            item(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "duplicado"}]})),
            agent("Listo, los tests pasan."),
            json!({"timestamp": "2026-07-16T13:19:00.000Z", "type": "compacted", "payload": {"message": "resumen"}}).to_string(),
            line("2026-07-16T13:20:00.000Z", "event_msg", json!({"type": "user_message", "message": "segundo"})),
        ];
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let t = read(&p).unwrap();
        assert_eq!(t.user_prompts(), ["haz el resumen inventado", "segundo"]);
        let items = &t.turns[0].items;
        let tools: Vec<(&str, &str)> = items
            .iter()
            .filter_map(|i| match i {
                Item::Tool(x) => Some((x.name.as_str(), x.arg.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [
                ("shell_command", "cargo test"),
                ("request_user_input", "¿Cuál?"),
                ("apply_patch", "src/a.rs"),
                ("exec", "código, 2 líneas"),
                ("web_search", "clap -- separador")
            ]
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i, Item::Tool(x) if x.answers == ["la segunda"]))
        );
        assert_eq!(
            items.iter().filter(|i| matches!(i, Item::Text(_))).count(),
            1,
            "una sola fuente de texto"
        );
        assert!(items.contains(&Item::Mark(COMPACTED.into())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
