//! Exportador de opencode 2 (base `opencode.db`, TRA B.4).
//!
//! Todo está en `session_message.data`, en orden de `seq`: `user` (`text`),
//! `assistant` (`content[]` con partes `text`, `reasoning` y `tool`) y
//! `compaction`. Una fila de asistente puede pesar varios MB (la entrada de
//! `write`/`edit` lleva el archivo entero), así que de cada herramienta solo se
//! sacan con `json_extract` las claves que hacen falta. La base es ajena y
//! está viva: solo lectura (`harness::sqlite::open_readonly`).

use std::path::Path;

use rusqlite::types::ValueRef;
use serde_json::Value;

use super::export::{self, COMPACTED, Transcript};
use crate::harness::sqlite;

/// Una fila por parte de contenido (o una sola para `user` y `compaction`).
const SQL: &str = "
SELECT m.type, m.time_created,
  CASE WHEN m.type = 'user' AND json_valid(m.data) THEN coalesce(nullif(json_extract(m.data, '$.text'), ''), json_extract(m.data, '$.metadata.displayText')) END,
  json_extract(j.value, '$.type'),
  CASE WHEN json_extract(j.value, '$.type') = 'text' THEN json_extract(j.value, '$.text') END,
  json_extract(j.value, '$.name'),
  CASE WHEN json_extract(j.value, '$.name') IN ('write', 'edit')
       THEN json_object('path', coalesce(json_extract(j.value, '$.state.input.path'), json_extract(j.value, '$.state.input.filePath')))
       ELSE json_extract(j.value, '$.state.input') END,
  json_extract(j.value, '$.state.metadata.answers')
FROM session_message m
LEFT JOIN json_each(CASE WHEN m.type = 'assistant' AND json_valid(m.data) THEN m.data ELSE '{}' END, '$.content') j
WHERE m.session_id = ?1 AND m.type IN ('user', 'assistant', 'compaction')
ORDER BY m.seq, j.key";

pub fn read(db: &Path, id: &str) -> anyhow::Result<Transcript> {
    let conn = sqlite::open_readonly(db)?;
    let mut stmt = conn.prepare(SQL)?;
    let mut rows = stmt.query([id])?;
    let mut t = Transcript::default();
    let text = |r: &rusqlite::Row, i: usize| -> Option<String> {
        match r.get_ref(i).ok()? {
            ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    };
    while let Some(r) = rows.next()? {
        let kind = text(r, 0).unwrap_or_default();
        let ts = r.get::<_, Option<i64>>(1).ok().flatten();
        match kind.as_str() {
            "user" => {
                if let Some(u) = text(r, 2) {
                    t.user(&u, ts);
                }
            }
            "compaction" => t.mark(COMPACTED),
            _ => match text(r, 3).as_deref() {
                Some("text") => {
                    if let Some(s) = text(r, 4) {
                        t.text(&s);
                    }
                }
                Some("tool") => {
                    let name = text(r, 5).unwrap_or_else(|| "herramienta".into());
                    let input: Value = text(r, 6)
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or(Value::Null);
                    let call = format!("oc-{}", t.tools());
                    t.tool(&name, &tool_arg(&name, &input), Some(&call));
                    if let Some(answers) =
                        text(r, 7).and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    {
                        t.answer(Some(&call), export::strings(&answers));
                    }
                }
                // `reasoning` y demás no se exportan.
                _ => {}
            },
        }
    }
    Ok(t)
}

/// Argumento principal de cada herramienta de opencode (TRA C.1).
fn tool_arg(name: &str, input: &Value) -> String {
    let s = |k: &str| export::str_of(input, k).map(str::to_string);
    let found = match name {
        "shell" | "bash" => s("command"),
        "read" | "write" | "edit" => s("path").or_else(|| s("filePath")),
        "grep" => s("pattern").map(|p| match s("path") {
            Some(dir) => format!("{p} en {dir}"),
            None => p,
        }),
        "glob" => s("pattern"),
        "webfetch" => s("url"),
        "websearch" => s("query"),
        "execute" => Some("código".into()),
        "skill" => s("id"),
        "question" => input.get("questions").and_then(Value::as_array).map(|qs| {
            qs.iter()
                .filter_map(|q| export::str_of(q, "question"))
                .collect::<Vec<_>>()
                .join(" · ")
        }),
        "subagent" => match (s("agent"), s("description")) {
            (Some(a), Some(d)) => Some(format!("{a}: {d}")),
            (a, d) => a.or(d),
        },
        "apply_patch" => s("input")
            .map(|p| export::patch_paths(&p))
            .filter(|p| !p.is_empty()),
        _ => None,
    };
    found
        .or_else(|| export::first_string(input))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::Item;
    use rusqlite::Connection;

    #[test]
    fn reads_rows_in_seq_order_with_questions() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-oc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("opencode.db");
        {
            let c = Connection::open(&db).unwrap();
            c.execute_batch(
                r#"CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL, seq integer NOT NULL,
                     time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
                INSERT INTO session_message VALUES
                 ('m1','ses_a','user',1,1790000000000,1,'{"metadata":{"displayText":"x"},"text":"prompt inventado","files":[]}'),
                 ('m2','ses_a','assistant',2,1790000001000,1,'{"content":[{"type":"reasoning","text":"no"},{"type":"tool","name":"read","state":{"status":"completed","input":{"path":"src/a.ts"},"content":"salida"}},{"type":"tool","name":"write","state":{"status":"completed","input":{"path":"b.ts","content":"enorme"}}},{"type":"tool","name":"question","state":{"status":"completed","input":{"questions":[{"question":"¿Seguimos?"}]},"metadata":{"answers":[["Sí"]]}}},{"type":"text","text":"Hecho."}]}'),
                 ('m0','ses_otra','user',1,1,1,'{"text":"de otra sesión"}'),
                 ('m3','ses_a','compaction',4,1790000002000,1,'{"reason":"auto"}'),
                 ('m4','ses_a','synthetic',5,1790000003000,1,'{"text":"sintético"}'),
                 ('m5','ses_a','assistant',6,1790000004000,1,'{trunc'),
                 ('m6','ses_a','user',3,1790000001500,1,'{"metadata":{"displayText":"solo display"},"text":""}');"#,
            )
            .unwrap();
        }
        let t = read(&db, "ses_a").unwrap();
        assert_eq!(t.user_prompts(), ["prompt inventado", "solo display"]);
        let tools: Vec<(&str, &str, Vec<String>)> = t.turns[0]
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Tool(x) => Some((x.name.as_str(), x.arg.as_str(), x.answers.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [
                ("read", "src/a.ts", vec![]),
                ("write", "b.ts", vec![]),
                ("question", "¿Seguimos?", vec!["Sí".to_string()])
            ]
        );
        assert!(t.turns[0].items.contains(&Item::Text("Hecho.".into())));
        assert!(t.turns[1].items.contains(&Item::Mark(COMPACTED.into())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
