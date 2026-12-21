//! Exportador de Pi (`~/.pi/agent/sessions/--<cwd>--/*.jsonl`, TRA B.3).
//!
//! Las ramas de `/tree` viven en el mismo archivo: vale el camino que va de
//! la última entrada con `id` a la raíz por `parentId` (sin `id`, sesiones
//! v1, el orden del archivo). Una `compaction` no corta el camino: los
//! mensajes anteriores siguen siendo antepasados; su `retainedTail` son copias
//! y no se exporta.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use super::export::{self, COMPACTED, Transcript};

const MAX_LINE: usize = 8 << 20;

#[derive(serde::Deserialize)]
struct Link {
    id: Option<String>,
    #[serde(rename = "parentId")]
    parent_id: Option<String>,
}

pub fn read(path: &Path) -> anyhow::Result<Transcript> {
    let mut entries: Vec<Value> = Vec::new();
    export::for_each_line(path, usize::MAX, |raw| {
        let head = &raw[..raw.len().min(512)];
        // Una línea enorme (imágenes, salidas) no se analiza, pero sigue siendo
        // un eslabón: Pi escribe `type`, `id` y `parentId` al principio.
        if raw.len() > MAX_LINE {
            let field = |key: &[u8]| {
                let at = memchr::memmem::find(head, key)? + key.len();
                let end = memchr::memchr(b'"', &head[at..])?;
                Some(String::from_utf8_lossy(&head[at..at + end]).into_owned())
            };
            entries.push(serde_json::json!({"type": "omitida", "id": field(b"\"id\":\""), "parentId": field(b"\"parentId\":\"")}));
            return;
        }
        // Los resultados de herramientas no se exportan, pero son eslabones del
        // camino: se guardan solo su `id` y su `parentId`.
        if memchr::memmem::find(head, b"\"role\":\"toolResult\"").is_some() {
            if let Ok(l) = serde_json::from_slice::<Link>(raw) {
                entries.push(
                    serde_json::json!({"type": "tool-result", "id": l.id, "parentId": l.parent_id}),
                );
            }
            return;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(raw)
            && v.get("type")
                .and_then(Value::as_str)
                .is_some_and(|k| k != "session")
        {
            entries.push(v);
        }
    })?;
    let mut t = Transcript::default();
    for i in path_order(&entries) {
        apply(&entries[i], &mut t);
    }
    Ok(t)
}

/// Índices del camino raíz → hoja (o todos, en orden, si no hay ids).
fn path_order(entries: &[Value]) -> Vec<usize> {
    let id = |e: &Value| {
        e.get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let by_id: HashMap<String, usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| id(e).map(|k| (k, i)))
        .collect();
    let Some(leaf) = entries.iter().rposition(|e| id(e).is_some()) else {
        return (0..entries.len()).collect();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(leaf);
    while let Some(i) = cur {
        if !seen.insert(i) {
            break;
        }
        out.push(i);
        cur = entries[i]
            .get("parentId")
            .and_then(Value::as_str)
            .and_then(|p| by_id.get(p))
            .copied();
    }
    out.reverse();
    out
}

fn apply(e: &Value, t: &mut Transcript) {
    let ts = export::str_of(e, "timestamp").and_then(export::iso_ms);
    match export::str_of(e, "type").unwrap_or("") {
        "message" => {
            let Some(m) = e.get("message") else { return };
            match export::str_of(m, "role").unwrap_or("") {
                "user" => t.user(&user_text(m.get("content").unwrap_or(&Value::Null)), ts),
                "assistant" => {
                    for b in m
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        match export::str_of(b, "type") {
                            Some("text") => {
                                t.text(b.get("text").and_then(Value::as_str).unwrap_or(""))
                            }
                            Some("toolCall") => {
                                let name = export::str_of(b, "name").unwrap_or("herramienta");
                                let args = b.get("arguments").unwrap_or(&Value::Null);
                                t.tool(name, &tool_arg(name, args), export::str_of(b, "id"));
                            }
                            // `thinking` no se exporta.
                            _ => {}
                        }
                    }
                }
                // Un comando `!` del usuario.
                "bashExecution" => {
                    if let Some(cmd) = export::str_of(m, "command") {
                        t.mark(&format!(
                            "— el usuario ejecutó `{}` —",
                            export::one_line(cmd)
                        ));
                    }
                }
                _ => {}
            }
        }
        "compaction" => t.mark(COMPACTED),
        "branch_summary" => t.mark("— resumen de una rama abandonada —"),
        _ => {}
    }
}

fn user_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut out: Vec<String> = Vec::new();
            for b in blocks {
                match export::str_of(b, "type") {
                    Some("text") => {
                        out.extend(b.get("text").and_then(Value::as_str).map(str::to_string))
                    }
                    Some("image") => out.push("[imagen]".into()),
                    _ => {}
                }
            }
            out.join(" ")
        }
        _ => String::new(),
    }
}

fn tool_arg(name: &str, args: &Value) -> String {
    let key = match name {
        "read" | "write" | "edit" | "ls" => "path",
        "bash" => "command",
        "grep" | "find" => "pattern",
        _ => "",
    };
    export::str_of(args, key)
        .map(str::to_string)
        .or_else(|| export::first_string(args))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::Item;

    #[test]
    fn follows_the_active_branch() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-pi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sesion.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"s","timestamp":"2026-01-02T10:00:00.000Z","cwd":"/r"}"#,
            r#"{"type":"message","id":"a","parentId":null,"timestamp":"2026-01-02T10:00:01.000Z","message":{"role":"user","content":"primero inventado"}}"#,
            r#"{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[{"type":"thinking","thinking":"x"},{"type":"toolCall","id":"t1","name":"read","arguments":{"path":"src/a.rs"}},{"type":"text","text":"Visto."}]}}"#,
            r#"{"type":"message","id":"c","parentId":"b","message":{"role":"toolResult","toolCallId":"t1","content":[{"type":"text","text":"salida"}]}}"#,
            // Rama abandonada desde «b».
            r#"{"type":"message","id":"d","parentId":"b","message":{"role":"user","content":"rama vieja"}}"#,
            r#"{"type":"compaction","id":"e","parentId":"c","summary":"resumen","retainedTail":[{"role":"user","content":"copia"}]}"#,
            r#"{"type":"message","id":"f","parentId":"e","message":{"role":"bashExecution","command":"ls -la","output":"x"}}"#,
            r#"{"type":"message","id":"g","parentId":"f","message":{"role":"user","content":[{"type":"text","text":"segundo"},{"type":"image","data":"AAAA"}]}}"#,
        ];
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let t = read(&p).unwrap();
        assert_eq!(t.user_prompts(), ["primero inventado", "segundo [imagen]"]);
        let items = &t.turns[0].items;
        assert!(matches!(&items[0], Item::Tool(x) if x.name == "read" && x.arg == "src/a.rs"));
        assert_eq!(
            items[1..],
            [
                Item::Text("Visto.".into()),
                Item::Mark(COMPACTED.into()),
                Item::Mark("— el usuario ejecutó `ls -la` —".into())
            ]
        );
        // v1: sin ids, orden de archivo.
        let v1 = dir.join("v1.jsonl");
        std::fs::write(&v1, "{\"type\":\"session\",\"cwd\":\"/r\"}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"uno\"}}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"dos\"}}\n").unwrap();
        assert_eq!(read(&v1).unwrap().user_prompts(), ["uno", "dos"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
