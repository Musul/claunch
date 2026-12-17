//! Exportador de Claude Code (`~/.claude/projects/*/<uuid>.jsonl`, TRA B.1).
//!
//! El orden no es el del archivo: es la cadena que va de la última línea
//! `user`/`assistant` hacia atrás por `parentUuid`. En una frontera de
//! compactación (`system/compact_boundary`, sin `parentUuid`) se sigue por
//! `logicalParentUuid`, que puede apuntar **hacia delante** (ciclo) o a una
//! línea que no existe (corte). Algoritmo corregido del informe: control de
//! visitados, solo se sigue un `logicalParentUuid` anterior a la frontera y, si
//! no vale, se salta a la última `user`/`assistant` anterior en el archivo.
//! Lo que queda fuera son ramas abandonadas (rewind, reintentos).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use super::export::{self, COMPACTED, INTERRUPTED, REJECTED, Transcript};
use crate::data::sessions::clean_prompt;

/// Líneas mayores (salidas de herramientas enormes) no se analizan.
const MAX_LINE: usize = 64 << 20;

/// Etiquetas de contexto inyectado que no son texto del usuario: las del
/// censo del informe (TRA B.1) y las salidas de los comandos `!` y `/`. Una
/// lista cerrada a propósito: un HTML que pegue el usuario es texto suyo.
const SKIP_TAGS: [&str; 11] = [
    "<task-notification>",
    "<system-reminder>",
    "<local-command-caveat>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<ide_opened_file>",
    "<ide_selection>",
    "<artifact-content-authored-by-others>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<command-message>",
];

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    subtype: Option<String>,
    uuid: Option<String>,
    #[serde(rename = "parentUuid")]
    parent: Option<String>,
    #[serde(rename = "logicalParentUuid")]
    logical: Option<String>,
    #[serde(rename = "isSidechain")]
    sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    #[serde(rename = "isCompactSummary")]
    compact_summary: Option<bool>,
    #[serde(rename = "isVisibleInTranscriptOnly")]
    transcript_only: Option<bool>,
    #[serde(rename = "isApiErrorMessage")]
    api_error: Option<bool>,
    timestamp: Option<String>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(rename = "toolUseResult", borrow)]
    tool_use_result: Option<&'a RawValue>,
    origin: Option<Value>,
    #[serde(borrow)]
    attachment: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Msg<'a> {
    id: Option<String>,
    /// Cadena o lista de bloques. No es un `enum` sin etiqueta: serde no sabe
    /// pasar un `RawValue` prestado por su búfer intermedio.
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

impl<'a> Msg<'a> {
    fn blocks(&self) -> Option<Vec<Block<'a>>> {
        let raw = self.content?.get();
        match raw.trim_start().as_bytes().first() {
            Some(b'"') => Some(vec![Block::text(serde_json::from_str(raw).ok()?)]),
            Some(b'[') => serde_json::from_str(raw).ok(),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Option<Value>,
    tool_use_id: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

impl Block<'_> {
    fn text(text: String) -> Self {
        Block {
            kind: Some("text".into()),
            text: Some(text),
            id: None,
            name: None,
            input: None,
            tool_use_id: None,
            content: None,
        }
    }
}

#[derive(Deserialize)]
struct Answers {
    answers: Option<Value>,
}

#[derive(Deserialize)]
struct Queued {
    #[serde(rename = "type")]
    kind: Option<String>,
    prompt: Option<Value>,
    #[serde(rename = "commandMode")]
    mode: Option<String>,
    origin: Option<Value>,
}

/// Lo que aporta una línea a la exportación (ya reducido: nada de salidas).
enum Piece {
    User(String),
    Mark(String),
    Answer {
        id: Option<String>,
        answers: Vec<String>,
    },
    Rejected(Option<String>),
    Text {
        msg: Option<String>,
        text: String,
    },
    Tool {
        id: Option<String>,
        name: String,
        arg: String,
    },
}

struct Node {
    parent: Option<String>,
    logical: Option<String>,
    line: usize,
    boundary: bool,
    ts_ms: Option<i64>,
    pieces: Vec<Piece>,
}

pub fn read(path: &Path) -> anyhow::Result<Transcript> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut by_uuid: HashMap<String, usize> = HashMap::new();
    // Líneas user/assistant de la conversación principal, en orden de archivo.
    let mut ua: Vec<usize> = Vec::new();
    let mut n = 0usize;
    export::for_each_line(path, MAX_LINE, |raw| {
        n += 1;
        // Tipos que nunca están en la cadena ni aportan nada: sin parsear.
        if let Some(rest) = raw.strip_prefix(b"{\"type\":\"") {
            let end = memchr::memchr(b'"', rest).unwrap_or(0);
            if matches!(
                &rest[..end],
                b"file-history-snapshot"
                    | b"api-request-blob"
                    | b"api-request"
                    | b"atis-latch"
                    | b"session-owner"
            ) {
                return;
            }
        }
        let Ok(l) = serde_json::from_slice::<Line>(raw) else {
            return;
        };
        let Some(uuid) = l.uuid.clone().filter(|u| !u.is_empty()) else {
            return;
        };
        let kind = l.kind.as_deref().unwrap_or("");
        let side = l.sidechain == Some(true);
        let pieces = if side {
            Vec::new()
        } else {
            pieces_of(&l, kind)
        };
        let i = nodes.len();
        nodes.push(Node {
            parent: l.parent.clone().filter(|p| !p.is_empty()),
            logical: l.logical.clone().filter(|p| !p.is_empty()),
            line: n,
            boundary: kind == "system" && l.subtype.as_deref() == Some("compact_boundary"),
            ts_ms: l.timestamp.as_deref().and_then(export::iso_ms),
            pieces,
        });
        if (kind == "user" || kind == "assistant") && !side {
            ua.push(i);
        }
        // Un uuid repetido: vale la última línea, como en el censo del informe.
        by_uuid.insert(uuid, i);
    })?;
    let chain = walk(&nodes, &by_uuid, &ua);
    Ok(emit(&nodes, &chain))
}

/// Cadena desde la hoja hasta la raíz, ya en orden cronológico.
fn walk(nodes: &[Node], by_uuid: &HashMap<String, usize>, ua: &[usize]) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut u = ua.last().copied();
    while let Some(i) = u {
        if !seen.insert(i) {
            break;
        }
        chain.push(i);
        let x = &nodes[i];
        if let Some(p) = &x.parent {
            u = by_uuid.get(p).copied();
            continue;
        }
        if x.boundary {
            let target = x
                .logical
                .as_ref()
                .and_then(|l| by_uuid.get(l))
                .copied()
                .filter(|&t| nodes[t].line < x.line && !seen.contains(&t));
            // Respaldo: la última user/assistant anterior a la frontera.
            u = target.or_else(|| {
                ua.iter()
                    .rev()
                    .copied()
                    .find(|&j| nodes[j].line < x.line)
                    .filter(|j| !seen.contains(j))
            });
            continue;
        }
        break;
    }
    chain.reverse();
    chain
}

fn emit(nodes: &[Node], chain: &[usize]) -> Transcript {
    let mut t = Transcript::default();
    let mut tools_seen: HashSet<String> = HashSet::new();
    let mut texts_seen: HashSet<(String, String)> = HashSet::new();
    for &i in chain {
        let node = &nodes[i];
        if node.boundary {
            t.mark(COMPACTED);
        }
        for p in &node.pieces {
            match p {
                Piece::User(text) => t.user(text, node.ts_ms),
                Piece::Mark(m) => t.mark(m),
                Piece::Answer { id, answers } => t.answer(id.as_deref(), answers.clone()),
                Piece::Rejected(feedback) => {
                    t.mark(REJECTED);
                    if let Some(f) = feedback {
                        t.answer(None, vec![f.clone()]);
                    }
                }
                // Un mensaje de la API se reparte en varias líneas con el mismo
                // `message.id`: cada bloque cuenta una vez.
                Piece::Text { msg, text } => {
                    if msg
                        .as_ref()
                        .is_none_or(|m| texts_seen.insert((m.clone(), text.clone())))
                    {
                        t.text(text);
                    }
                }
                Piece::Tool { id, name, arg } => {
                    if id.as_ref().is_none_or(|id| tools_seen.insert(id.clone())) {
                        t.tool(name, arg, id.as_deref());
                    }
                }
            }
        }
    }
    t
}

fn pieces_of(l: &Line, kind: &str) -> Vec<Piece> {
    match kind {
        "user" => user_pieces(l),
        "assistant" => assistant_pieces(l),
        "attachment" => queued_prompt(l).map(Piece::User).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// `queued_command` humano: un prompt escrito mientras el agente trabajaba.
/// Llega a mitad de un turno y abre uno nuevo.
fn queued_prompt(l: &Line) -> Option<String> {
    let q: Queued = serde_json::from_str(l.attachment?.get()).ok()?;
    let human = q.origin.as_ref().and_then(|o| export::str_of(o, "kind")) == Some("human");
    if q.kind.as_deref() != Some("queued_command") || !human || q.mode.as_deref() != Some("prompt")
    {
        return None;
    }
    let text = match q.prompt? {
        Value::String(s) => s,
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| export::str_of(b, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    Some(text).filter(|t| !t.trim().is_empty())
}

fn user_pieces(l: &Line) -> Vec<Piece> {
    if l.is_meta == Some(true) || l.compact_summary == Some(true) || l.transcript_only == Some(true)
    {
        return Vec::new();
    }
    let Some(msg) = l
        .message
        .and_then(|m| serde_json::from_str::<Msg>(m.get()).ok())
    else {
        return Vec::new();
    };
    let Some(blocks) = msg.blocks() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // Resultados de herramientas: solo interesan las decisiones del usuario.
    if l.tool_use_result.is_some()
        || blocks
            .iter()
            .any(|b| b.kind.as_deref() == Some("tool_result"))
    {
        let answers = l
            .tool_use_result
            .and_then(|r| serde_json::from_str::<Answers>(r.get()).ok())
            .and_then(|a| a.answers);
        for b in blocks
            .iter()
            .filter(|b| b.kind.as_deref() == Some("tool_result"))
        {
            if let Some(feedback) = b.content.and_then(rejection) {
                out.push(Piece::Rejected(feedback));
            }
        }
        if let Some(a) = answers {
            let id = blocks.iter().find_map(|b| b.tool_use_id.clone());
            out.push(Piece::Answer {
                id,
                answers: export::strings(&a),
            });
        }
        return out;
    }
    // Solo los mensajes de una persona (sin `origin`: versiones antiguas).
    let kind = l.origin.as_ref().and_then(|o| export::str_of(o, "kind"));
    if kind.is_some_and(|k| k != "human") {
        return Vec::new();
    }
    let mut text = String::new();
    for b in &blocks {
        match (b.kind.as_deref(), b.text.as_deref()) {
            (Some("text"), Some(t)) => match classify(t) {
                Some(Kind::Text(s)) => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&s);
                }
                Some(Kind::Mark(m)) => out.push(Piece::Mark(m)),
                None => {}
            },
            (Some("image"), _) => text.push_str(if text.is_empty() {
                "[imagen]"
            } else {
                " [imagen]"
            }),
            _ => {}
        }
    }
    if !text.trim().is_empty() {
        out.insert(0, Piece::User(text));
    }
    out
}

enum Kind {
    Text(String),
    Mark(String),
}

/// Qué es un bloque de texto de un mensaje `user`.
fn classify(text: &str) -> Option<Kind> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("[Request interrupted by user") {
        return Some(Kind::Mark(INTERRUPTED.into()));
    }
    if t.contains("<command-name>") {
        // `/comando args` en una línea (lo saca igual que el índice).
        return clean_prompt(t).map(Kind::Mark);
    }
    if let Some(cmd) = inner(t, "bash-input") {
        return Some(Kind::Mark(format!(
            "— el usuario ejecutó `{}` —",
            export::one_line(cmd)
        )));
    }
    if let Some(pasted) = inner(t, "pasted_content") {
        return Some(Kind::Text(pasted.trim().to_string()));
    }
    if SKIP_TAGS.iter().any(|tag| t.starts_with(tag)) || t.starts_with("Caveat:") {
        return None;
    }
    Some(Kind::Text(t.to_string()))
}

/// Texto entre `<tag>` y `</tag>` si el bloque empieza por esa etiqueta.
fn inner<'a>(t: &'a str, tag: &str) -> Option<&'a str> {
    let rest = t.strip_prefix(&format!("<{tag}>"))?;
    Some(
        rest.find(&format!("</{tag}>"))
            .map_or(rest, |end| &rest[..end]),
    )
}

/// `Some(feedback)` si el resultado es un rechazo del usuario («The user
/// doesn't want to proceed…»), con lo que escribió si añadió algo.
fn rejection(content: &RawValue) -> Option<Option<String>> {
    let raw = content.get();
    if !raw.contains("doesn't want to proceed") && !raw.contains("doesn't want to take this action")
    {
        return None;
    }
    let text = match serde_json::from_str::<Value>(raw).ok()? {
        Value::String(s) => s,
        Value::Array(a) => a
            .iter()
            .filter_map(|b| export::str_of(b, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    // Minúsculas solo ASCII: conservan la longitud en bytes y el índice vale en
    // `text` (`to_lowercase` alarga algunos caracteres, como «İ», y el corte
    // caería fuera de rango o en mitad de un carácter).
    let lower = text.to_ascii_lowercase();
    let feedback = lower
        .find("the user said:")
        .map(|i| text[i + "the user said:".len()..].trim().to_string())
        .filter(|f| !f.is_empty());
    Some(feedback)
}

fn assistant_pieces(l: &Line) -> Vec<Piece> {
    if l.api_error == Some(true) {
        return Vec::new();
    }
    let Some(msg) = l
        .message
        .and_then(|m| serde_json::from_str::<Msg>(m.get()).ok())
    else {
        return Vec::new();
    };
    let id = msg.id.clone();
    msg.blocks()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|b| match b.kind.as_deref() {
            Some("text") => b.text.map(|text| Piece::Text {
                msg: id.clone(),
                text,
            }),
            Some("tool_use") => {
                let name = b.name.unwrap_or_default();
                let arg = b
                    .input
                    .as_ref()
                    .map(|i| tool_arg(&name, i))
                    .unwrap_or_default();
                Some(Piece::Tool {
                    id: b.id,
                    name,
                    arg,
                })
            }
            // `thinking` y lo demás no se exporta.
            _ => None,
        })
        .collect()
}

/// Argumento principal de cada herramienta de Claude Code (TRA C.1).
fn tool_arg(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" | "PowerShell" => "command",
        "Read" | "Write" | "Edit" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "Grep" | "Glob" => "pattern",
        "WebFetch" => "url",
        "WebSearch" | "ToolSearch" => "query",
        "Agent" | "Task" => "description",
        "Skill" => "skill",
        "Workflow" => "scriptPath",
        "SendMessage" => "to",
        "TaskStop" => "task_id",
        "AskUserQuestion" => {
            let qs = input.get("questions").and_then(Value::as_array).map(|qs| {
                qs.iter()
                    .filter_map(|q| export::str_of(q, "question"))
                    .collect::<Vec<_>>()
            });
            return qs.map(|q| q.join(" · ")).unwrap_or_default();
        }
        _ => "",
    };
    export::str_of(input, key)
        .map(str::to_string)
        .or_else(|| export::first_string(input))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::Item;
    use serde_json::json;

    fn write(name: &str, lines: &[Value]) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-claude-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&p, text).unwrap();
        p
    }

    fn user(uuid: &str, parent: Option<&str>, text: &str) -> Value {
        json!({"parentUuid": parent, "isSidechain": false, "type": "user", "uuid": uuid, "timestamp": "2026-01-02T10:00:00Z",
               "message": {"role": "user", "content": text}})
    }

    fn assistant(uuid: &str, parent: &str, msg: &str, block: Value) -> Value {
        json!({"parentUuid": parent, "isSidechain": false, "type": "assistant", "uuid": uuid,
               "message": {"id": msg, "role": "assistant", "content": [block]}})
    }

    fn boundary(uuid: &str, logical: &str) -> Value {
        json!({"parentUuid": null, "logicalParentUuid": logical, "type": "system", "subtype": "compact_boundary", "uuid": uuid})
    }

    fn prompts(t: &Transcript) -> Vec<String> {
        t.user_prompts()
    }

    #[test]
    fn chain_crosses_compaction_and_skips_abandoned_branches() {
        let p = write(
            "cadena.jsonl",
            &[
                user("u1", None, "primer prompt inventado"),
                assistant(
                    "a1",
                    "u1",
                    "m1",
                    json!({"type": "text", "text": "respuesta uno"}),
                ),
                // Rama abandonada (rewind): cuelga de u1 pero nadie sigue por ahí.
                user("x1", Some("u1"), "rama descartada"),
                boundary("b1", "a1"),
                json!({"parentUuid": "b1", "type": "user", "uuid": "s1", "isCompactSummary": true, "message": {"role": "user", "content": "resumen"}}),
                user("u2", Some("s1"), "segundo prompt"),
                assistant(
                    "a2",
                    "u2",
                    "m2",
                    json!({"type": "text", "text": "respuesta dos"}),
                ),
            ],
        );
        let t = read(&p).unwrap();
        assert_eq!(prompts(&t), ["primer prompt inventado", "segundo prompt"]);
        assert!(t.turns[0].items.contains(&Item::Mark(COMPACTED.into())));
    }

    #[test]
    fn forward_logical_parent_does_not_hang_and_missing_one_falls_back() {
        // La frontera apunta a una línea posterior que desciende de ella misma.
        let fwd = write(
            "ciclo.jsonl",
            &[
                user("u0", None, "antes de la frontera"),
                boundary("b1", "z9"),
                user("u1", Some("b1"), "después"),
                json!({"parentUuid": "u1", "type": "attachment", "uuid": "z9", "attachment": {"type": "date"}}),
                assistant("a1", "z9", "m1", json!({"type": "text", "text": "fin"})),
            ],
        );
        let t = read(&fwd).unwrap();
        assert_eq!(prompts(&t), ["antes de la frontera", "después"]);
        // Un `logicalParentUuid` que no existe: respaldo por orden de archivo.
        let cut = write(
            "corte.jsonl",
            &[
                user("u0", None, "historia previa"),
                assistant("a0", "u0", "m0", json!({"type": "text", "text": "vale"})),
                boundary("b1", "no-existe"),
                user("u1", Some("b1"), "tras el corte"),
            ],
        );
        assert_eq!(
            prompts(&read(&cut).unwrap()),
            ["historia previa", "tras el corte"]
        );
    }

    #[test]
    fn queued_commands_answers_rejections_and_grouped_blocks() {
        let tool = json!({"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {"questions": [{"question": "¿Arreglo también el test?"}]}});
        let p = write(
            "piezas.jsonl",
            &[
                user("u1", None, "arregla el login inventado"),
                // El mismo mensaje de la API repartido en dos líneas, con un bloque repetido.
                assistant(
                    "a1",
                    "u1",
                    "m1",
                    json!({"type": "text", "text": "Miro el código."}),
                ),
                assistant(
                    "a2",
                    "a1",
                    "m1",
                    json!({"type": "tool_use", "id": "t0", "name": "Read", "input": {"file_path": "src/login.rs"}}),
                ),
                assistant(
                    "a3",
                    "a2",
                    "m1",
                    json!({"type": "tool_use", "id": "t0", "name": "Read", "input": {"file_path": "src/login.rs"}}),
                ),
                assistant("a4", "a3", "m2", tool),
                json!({"parentUuid": "a4", "type": "user", "uuid": "r1", "toolUseResult": {"questions": [], "answers": {"¿Arreglo también el test?": "Sí, los dos"}},
                       "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}}),
                json!({"parentUuid": "r1", "type": "user", "uuid": "r2", "toolUseResult": "Error",
                       "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t2", "is_error": true,
                                   "content": "The user doesn't want to proceed with this tool use. To tell you how to proceed, the user said:\nusa otra rama"}]}}),
                json!({"parentUuid": "r2", "type": "attachment", "uuid": "q1",
                       "attachment": {"type": "queued_command", "prompt": "y de paso el README", "commandMode": "prompt", "origin": {"kind": "human"}}}),
                json!({"parentUuid": "q1", "type": "attachment", "uuid": "q2",
                       "attachment": {"type": "queued_command", "prompt": "aviso de otra sesión", "commandMode": "prompt", "origin": {"kind": "peer"}}}),
                user(
                    "u3",
                    Some("q2"),
                    "<command-name>/model</command-name>\n<command-args>opus</command-args>",
                ),
                json!({"parentUuid": "u3", "type": "user", "uuid": "u4", "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
                json!({"parentUuid": "u4", "type": "user", "uuid": "u5", "isMeta": true, "message": {"role": "user", "content": "contexto"}}),
                json!({"parentUuid": "u5", "type": "user", "uuid": "u6", "origin": {"kind": "peer"}, "message": {"role": "user", "content": "de otra sesión"}}),
                json!({"parentUuid": "u6", "type": "user", "uuid": "u7", "message": {"role": "user", "content": [
                    {"type": "text", "text": "<system-reminder>x</system-reminder>"}, {"type": "text", "text": "último"}, {"type": "image"}]}}),
            ],
        );
        let t = read(&p).unwrap();
        assert_eq!(
            prompts(&t),
            [
                "arregla el login inventado",
                "y de paso el README",
                "último [imagen]"
            ]
        );
        let first = &t.turns[0].items;
        assert_eq!(
            first
                .iter()
                .filter(|i| matches!(i, Item::Tool(x) if x.name == "Read"))
                .count(),
            1
        );
        assert!(first.iter().any(|i| matches!(i, Item::Tool(x) if x.name == "AskUserQuestion" && x.arg == "¿Arreglo también el test?" && x.answers == ["Sí, los dos"])));
        assert!(
            first.contains(&Item::Mark(REJECTED.into()))
                && first.contains(&Item::Answer("usa otra rama".into()))
        );
        let second = &t.turns[1].items;
        assert!(
            second.contains(&Item::Mark("/model opus".into()))
                && second.contains(&Item::Mark(INTERRUPTED.into()))
        );
        assert_eq!(t.tools(), 2);
    }

    #[test]
    fn rejection_feedback_after_non_ascii_text() {
        // «İ» ocupa 2 bytes y su minúscula 3: con `to_lowercase` el corte caía fuera de rango.
        let raw = |s: &str| serde_json::value::to_raw_value(&json!(s)).unwrap();
        let text =
            "The user doesn't want to proceed with this tool use. İİ The User Said: usa otra rama";
        assert_eq!(rejection(&raw(text)), Some(Some("usa otra rama".into())));
        assert_eq!(
            rejection(&raw(
                "The user doesn't want to proceed with this tool use. İ"
            )),
            Some(None)
        );
        assert_eq!(rejection(&raw("İİ resultado normal")), None);
    }

    #[test]
    fn sidechains_and_empty_files() {
        let p = write(
            "vacio.jsonl",
            &[json!({"type": "file-history-snapshot", "messageId": "x"})],
        );
        assert_eq!(read(&p).unwrap(), Transcript::default());
        let side = write(
            "lateral.jsonl",
            &[
                user("u1", None, "principal"),
                json!({"parentUuid": "u1", "isSidechain": true, "type": "user", "uuid": "s1", "message": {"role": "user", "content": "subagente"}}),
            ],
        );
        assert_eq!(prompts(&read(&side).unwrap()), ["principal"]);
        assert!(read(Path::new("no-existe.jsonl")).is_err());
        // Un HTML pegado por el usuario es texto suyo; las salidas de `!` no.
        let html = write(
            "html.jsonl",
            &[
                user("u1", None, "<div class=\"x\">hola</div> arréglalo"),
                user("u2", Some("u1"), "<bash-stdout>salida</bash-stdout>"),
                user(
                    "u3",
                    Some("u2"),
                    "<pasted_content>texto pegado</pasted_content>",
                ),
            ],
        );
        assert_eq!(
            prompts(&read(&html).unwrap()),
            ["<div class=\"x\">hola</div> arréglalo", "texto pegado"]
        );
    }
}
