//! Exportador de Antigravity (TRA B.5).
//!
//! El historial completo está en
//! `<datos>/brain/<id>/.system_generated/logs/transcript_full.jsonl`, una línea
//! por paso y sin recortes (el `transcript.jsonl` de al lado sí recorta).
//! Sin esa carpeta, de la `.db` de la conversación solo salen los prompts
//! (pasos de tipo 14); de un `.pb` heredado, solo el primer prompt del índice
//! (recortado), y se dice en el Markdown.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::export::{self, Transcript};
use crate::data::SessionMeta;
use crate::harness::antigravity::{Val, pb_get, unwrap_request};
use crate::harness::sqlite;

const MAX_LINE: usize = 16 << 20;
pub const UNAVAILABLE: &str = "— historial completo no disponible para esta conversación —";
const PROMPTS_ONLY: &str =
    "solo los mensajes del usuario: esta conversación no guardó su historial completo";

pub fn read(meta: &SessionMeta) -> anyhow::Result<Transcript> {
    if let Some(full) = transcript_path(meta).filter(|p| p.is_file()) {
        return read_transcript(&full);
    }
    let is_db = meta
        .file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("db"))
        && meta
            .file
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "conversations");
    if is_db && let Ok(t) = read_prompts(&meta.file) {
        return Ok(t);
    }
    let mut t = Transcript::default();
    if let Some(p) = &meta.first_prompt {
        t.user(p, meta.started_ms);
        t.prompts_from_index = true;
    }
    t.mark(UNAVAILABLE);
    t.partial = Some(UNAVAILABLE.trim_matches(['—', ' ']).to_string());
    Ok(t)
}

/// `<datos>/brain/<id>/…/transcript_full.jsonl`. La sesión apunta a
/// `<datos>/conversations/<id>.db` o, sin archivo propio, al índice
/// `<datos>/conversation_summaries.db`. El id sale de una base ajena: solo se
/// usa si es un nombre de archivo simple.
fn transcript_path(meta: &SessionMeta) -> Option<PathBuf> {
    if meta.id.is_empty()
        || !meta
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let parent = meta.file.parent()?;
    let dir = if parent.file_name().is_some_and(|n| n == "conversations") {
        parent.parent()?
    } else {
        parent
    };
    Some(
        dir.join("brain")
            .join(&meta.id)
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl"),
    )
}

fn read_transcript(path: &Path) -> anyhow::Result<Transcript> {
    let mut t = Transcript::default();
    export::for_each_line(path, MAX_LINE, |raw| {
        let Ok(v) = serde_json::from_slice::<Value>(raw) else {
            return;
        };
        let ts = export::str_of(&v, "created_at").and_then(export::iso_ms);
        match export::str_of(&v, "type").unwrap_or("") {
            "USER_INPUT" => {
                if let Some(c) = v.get("content").and_then(Value::as_str) {
                    t.user(unwrap_request(c), ts);
                }
            }
            "PLANNER_RESPONSE" => {
                if let Some(c) = v.get("content").and_then(Value::as_str) {
                    t.text(c);
                }
                for call in v
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = export::str_of(call, "name").unwrap_or("herramienta");
                    let args = call
                        .get("args")
                        .map(export::json_or_value)
                        .unwrap_or(Value::Null);
                    t.tool(name, &tool_arg(name, &args), None);
                }
            }
            // Pensamiento, resultados (`GENERIC`), mensajes de sistema y errores no se exportan.
            _ => {}
        }
    })?;
    Ok(t)
}

/// Prompts de la `.db` de la conversación (pasos de tipo 14, campo 19.2).
fn read_prompts(db: &Path) -> anyhow::Result<Transcript> {
    let conn = sqlite::open_readonly(db)?;
    let mut stmt =
        conn.prepare("SELECT step_payload FROM steps WHERE step_type = 14 ORDER BY idx")?;
    let mut rows = stmt.query([])?;
    let mut t = Transcript::default();
    while let Some(r) = rows.next()? {
        // El campo entero: `pb_str` lo recorta a 4 KB (y puede partir un
        // carácter), y aquí hace falta el prompt completo (C-11).
        if let Ok(rusqlite::types::ValueRef::Blob(b)) = r.get_ref(0)
            && let Some(Val::Bytes(raw)) = pb_get(b, &[19, 2])
        {
            t.user(unwrap_request(&String::from_utf8_lossy(raw)), None);
        }
    }
    t.partial = Some(PROMPTS_ONLY.into());
    Ok(t)
}

fn tool_arg(name: &str, args: &Value) -> String {
    let key = match name {
        "run_command" => "CommandLine",
        "view_file" => "AbsolutePath",
        "write_to_file" | "replace_file_content" => "TargetFile",
        "list_dir" => "DirectoryPath",
        "find_by_name" => "Pattern",
        "grep_search" => "Query",
        "search_web" => "query",
        "read_url_content" => "Url",
        "manage_task" => "Action",
        _ => "",
    };
    export::str_of(args, key)
        .or_else(|| export::str_of(args, "toolSummary"))
        .map(str::to_string)
        .or_else(|| export::first_string(args))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::Item;
    use crate::harness::Harness;

    #[test]
    fn reads_the_full_transcript_or_says_it_is_missing() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let id = "4b3a2f1e-0dcf-4146-85c3-e7d9bf243816";
        let logs = base
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(base.join("conversations")).unwrap();
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-19T10:00:00Z","content":"<USER_REQUEST>\ndibuja el diagrama inventado\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"no","content":"Voy a mirar.","tool_calls":[{"name":"view_file","args":{"AbsolutePath":"C:\\r\\a.md","toolSummary":"leer"}},{"name":"run_command","args":"{\"CommandLine\":\"dir\",\"Cwd\":\"C:\\\\r\"}"}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"salida de herramienta"}"#,
            r#"{"step_index":3,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"sistema"}"#,
        ];
        std::fs::write(logs.join("transcript_full.jsonl"), lines.join("\n") + "\n").unwrap();
        let meta = SessionMeta {
            harness: Harness::Antigravity,
            id: id.into(),
            file: base.join("conversations").join(format!("{id}.db")),
            first_prompt: Some("dibuja el diagrama inventado".into()),
            ..Default::default()
        };
        let t = read(&meta).unwrap();
        assert_eq!(t.user_prompts(), ["dibuja el diagrama inventado"]);
        let items = &t.turns[0].items;
        assert_eq!(items[0], Item::Text("Voy a mirar.".into()));
        assert!(
            matches!(&items[1], Item::Tool(x) if x.name == "view_file" && x.arg == r"C:\r\a.md")
        );
        assert!(matches!(&items[2], Item::Tool(x) if x.name == "run_command" && x.arg == "dir"));
        assert_eq!(items.len(), 3);
        assert!(t.partial.is_none());
        assert!(!t.prompts_from_index);
        // Sin transcript ni `.db` legible: el primer prompt del índice (recortado) y el aviso.
        let other = SessionMeta {
            id: "otra".into(),
            file: base.join("conversations").join("otra.pb"),
            ..meta.clone()
        };
        let t = read(&other).unwrap();
        assert_eq!(t.user_prompts(), ["dibuja el diagrama inventado"]);
        assert!(t.turns[0].items.contains(&Item::Mark(UNAVAILABLE.into())) && t.partial.is_some());
        assert!(t.prompts_from_index, "no vale como prompts completos");
        assert_eq!(
            crate::handoff::user_prompts(&other).unwrap(),
            Vec::<String>::new()
        );
        // Un id con separadores no se usa para construir rutas.
        assert_eq!(
            transcript_path(&SessionMeta {
                id: "../x".into(),
                ..meta
            }),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Mensaje protobuf con un solo campo de bytes.
    fn pb_field(num: u64, bytes: &[u8]) -> Vec<u8> {
        fn varint(mut v: u64, out: &mut Vec<u8>) {
            while v >= 0x80 {
                out.push((v as u8) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        let mut out = Vec::new();
        varint((num << 3) | 2, &mut out);
        varint(bytes.len() as u64, &mut out);
        out.extend_from_slice(bytes);
        out
    }

    #[test]
    fn prompts_of_a_db_without_brain_are_not_clipped() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-agy-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("conversations")).unwrap();
        let db = base.join("conversations").join("sin-brain.db");
        // Más de 4 KB, con una «ñ» (dos bytes) partida justo donde `pb_str` cortaba
        // (15 bytes de `<USER_REQUEST>\n` + 4 080).
        let long = format!("{}ñandú final", "x".repeat(4_080));
        let payload = pb_field(
            19,
            &pb_field(
                2,
                format!("<USER_REQUEST>\n{long}\n</USER_REQUEST>").as_bytes(),
            ),
        );
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps VALUES (1, 14, ?1), (2, 15, ?2)",
                rusqlite::params![payload, vec![1u8, 2, 3]],
            )
            .unwrap();
        }
        let meta = SessionMeta {
            harness: Harness::Antigravity,
            id: "sin-brain".into(),
            file: db,
            first_prompt: Some("recortado…".into()),
            ..Default::default()
        };
        let t = read(&meta).unwrap();
        assert_eq!(t.user_prompts(), [long.clone()]);
        assert!(t.partial.is_some() && !t.prompts_from_index);
        assert_eq!(crate::handoff::user_prompts(&meta).unwrap(), [long]);
        let _ = std::fs::remove_dir_all(&base);
    }
}
