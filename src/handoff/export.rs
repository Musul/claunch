//! Modelo común de una conversación exportada y lectura por agente.
//!
//! Cada lector (`claude.rs`, `codex.rs`…) recorre el historial de su agente y
//! llena un [`Transcript`]: turnos humanos con todo lo que hizo el agente hasta
//! el siguiente prompt (texto, una línea por herramienta, respuestas del
//! usuario a herramientas de pregunta y marcas de una línea). Las salidas de
//! herramientas, el razonamiento y el contexto inyectado no entran nunca: el
//! Markdown es para que otro agente sepa qué pasó, no una copia del archivo.

use std::io::{BufRead, BufReader};
use std::path::Path;

use serde_json::Value;

use crate::data::SessionMeta;
use crate::harness::Harness;

/// Marcas de una línea (TRA C.1).
pub const COMPACTED: &str = "— contexto compactado —";
pub const INTERRUPTED: &str = "— interrumpido por el usuario —";
pub const REJECTED: &str = "— el usuario rechazó la herramienta —";

/// Una llamada a herramienta: nombre y argumento principal (ruta, comando…).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tool {
    pub name: String,
    pub arg: String,
    /// Id de la llamada, para casar después la respuesta del usuario.
    pub id: Option<String>,
    /// Respuestas del usuario a esta herramienta (herramientas de pregunta).
    pub answers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// Texto del agente.
    Text(String),
    Tool(Tool),
    /// Decisión del usuario que no cuelga de una herramienta conocida.
    Answer(String),
    /// Marca de una línea (`— contexto compactado —`, `/comando args`…).
    Mark(String),
}

/// Un turno humano y todo lo que hizo el agente hasta el siguiente.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Turn {
    /// Texto del usuario. `None`: actividad anterior al primer prompt.
    pub user: Option<String>,
    pub ts_ms: Option<i64>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Transcript {
    pub turns: Vec<Turn>,
    /// Aviso cuando no se pudo leer el historial completo (se escribe en el Markdown).
    pub partial: Option<String>,
    /// Los prompts no salen de la conversación sino del índice, ya recortados:
    /// valen como contexto en el Markdown, no para `handoff::user_prompts`.
    pub prompts_from_index: bool,
}

impl Transcript {
    fn current(&mut self) -> &mut Turn {
        if self.turns.is_empty() {
            self.turns.push(Turn::default());
        }
        self.turns.last_mut().expect("hay al menos un turno")
    }

    /// Abre un turno con un prompt humano (vacío: no cuenta).
    pub fn user(&mut self, text: &str, ts_ms: Option<i64>) {
        let text = text.trim();
        if !text.is_empty() {
            self.turns.push(Turn {
                user: Some(text.to_string()),
                ts_ms,
                items: Vec::new(),
            });
        }
    }

    pub fn text(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.current().items.push(Item::Text(text.to_string()));
        }
    }

    pub fn tool(&mut self, name: &str, arg: &str, id: Option<&str>) {
        let tool = Tool {
            name: one_line(name),
            arg: one_line(arg),
            id: id.map(str::to_string),
            answers: Vec::new(),
        };
        self.current().items.push(Item::Tool(tool));
    }

    /// Respuestas del usuario a la herramienta `id` (la más reciente con ese
    /// id). Si no aparece, quedan sueltas: son decisiones y no se pierden.
    pub fn answer(&mut self, id: Option<&str>, answers: Vec<String>) {
        let answers: Vec<String> = answers
            .into_iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
        if answers.is_empty() {
            return;
        }
        if let Some(id) = id {
            let found = self
                .turns
                .iter_mut()
                .rev()
                .flat_map(|t| t.items.iter_mut().rev())
                .find_map(|it| match it {
                    Item::Tool(t) if t.id.as_deref() == Some(id) => Some(t),
                    _ => None,
                });
            if let Some(t) = found {
                t.answers.extend(answers);
                return;
            }
        }
        let turn = self.current();
        turn.items.extend(answers.into_iter().map(Item::Answer));
    }

    /// Marca de una línea; dos iguales seguidas cuentan una vez.
    pub fn mark(&mut self, mark: &str) {
        let mark = mark.trim();
        if mark.is_empty() {
            return;
        }
        let turn = self.current();
        if !matches!(turn.items.last(), Some(Item::Mark(m)) if m == mark) {
            turn.items.push(Item::Mark(mark.to_string()));
        }
    }

    /// Turnos con prompt humano.
    pub fn human_turns(&self) -> usize {
        self.turns.iter().filter(|t| t.user.is_some()).count()
    }

    pub fn tools(&self) -> usize {
        self.turns
            .iter()
            .flat_map(|t| &t.items)
            .filter(|i| matches!(i, Item::Tool(_)))
            .count()
    }

    /// Prompts humanos en orden, sin recortar.
    pub fn user_prompts(&self) -> Vec<String> {
        self.turns.iter().filter_map(|t| t.user.clone()).collect()
    }
}

/// Lee la conversación completa de una sesión del catálogo.
pub fn read(meta: &SessionMeta) -> anyhow::Result<Transcript> {
    match meta.harness {
        Harness::Claude => super::claude::read(&meta.file),
        Harness::Codex => super::codex::read(&meta.file),
        Harness::Opencode => super::opencode::read(&meta.file, &meta.id),
        Harness::Antigravity => super::antigravity::read(meta),
        Harness::Pi => super::pi::read(&meta.file),
    }
}

// ---------------------------------------------------------------- ayudantes

/// Pasa a `f` cada línea completa del archivo (sin `\r\n`). Las que superan
/// `max` bytes se saltan: son salidas de herramientas o imágenes, nunca algo
/// que se exporte. Lee línea a línea para no cargar archivos de cientos de MB.
pub fn for_each_line(path: &Path, max: usize, mut f: impl FnMut(&[u8])) -> anyhow::Result<()> {
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::with_capacity(1 << 16, file);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        // Una última línea sin salto puede estar a medio escribir: se salta.
        if buf.last() != Some(&b'\n') {
            return Ok(());
        }
        let mut line = &buf[..buf.len() - 1];
        if let Some(l) = line.strip_suffix(b"\r") {
            line = l;
        }
        if line.len() >= 2 && line.len() <= max {
            f(line);
        }
    }
}

/// Espacios colapsados en una sola línea.
pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Recorta a `max` caracteres con `…` al final.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Primera cadena no vacía de un objeto (o de una lista): el argumento de
/// una herramienta que no está en la tabla de su agente.
pub fn first_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Object(o) => o.values().find_map(|x| {
            x.as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
        }),
        Value::Array(a) => a.iter().find_map(first_string),
        _ => None,
    }
}

/// Cadena de `key` en un objeto.
pub fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Todas las cadenas de un valor, en orden (las respuestas a herramientas de
/// pregunta llegan con formas distintas en cada agente: mapa pregunta →
/// respuesta, listas, objetos anidados). Las claves no se incluyen.
pub fn strings(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
            Value::Bool(b) => out.push(if *b { "sí".into() } else { "no".into() }),
            Value::Number(n) => out.push(n.to_string()),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(v, &mut out);
    out
}

/// Una cadena que a su vez es JSON (argumentos de Codex, salidas…) o el valor tal cual.
pub fn json_or_value(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| v.clone()),
        other => other.clone(),
    }
}

/// Milisegundos de una fecha ISO 8601.
pub fn iso_ms(s: &str) -> Option<i64> {
    s.trim()
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|t| t.as_millisecond())
}

/// Rutas de un parche (`*** Add File: a.rs`…), unidas por comas.
pub fn patch_paths(patch: &str) -> String {
    const HEADS: [&str; 4] = [
        "*** Add File:",
        "*** Update File:",
        "*** Delete File:",
        "*** Move to:",
    ];
    let mut out: Vec<&str> = Vec::new();
    for line in patch.lines() {
        if let Some(p) = HEADS
            .iter()
            .find_map(|h| line.trim_start().strip_prefix(h))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn turns_tools_answers_and_marks() {
        let mut t = Transcript::default();
        // Antes del primer prompt (p. ej. una marca) hay un turno sin usuario.
        t.mark(COMPACTED);
        t.user("  hola  ", Some(1));
        t.tool("Read", "src/a.rs\n", Some("t1"));
        t.tool("AskUserQuestion", "¿Sigo?", Some("t2"));
        t.answer(Some("t2"), vec!["Sí".into(), " ".into()]);
        t.answer(Some("no-existe"), vec!["suelta".into()]);
        t.mark(INTERRUPTED);
        t.mark(INTERRUPTED);
        t.user("", None);
        assert_eq!(t.turns.len(), 2);
        assert_eq!(t.human_turns(), 1);
        assert_eq!(t.tools(), 2);
        assert_eq!(t.user_prompts(), ["hola"]);
        let items = &t.turns[1].items;
        assert_eq!(
            items[0],
            Item::Tool(Tool {
                name: "Read".into(),
                arg: "src/a.rs".into(),
                id: Some("t1".into()),
                answers: vec![]
            })
        );
        assert!(matches!(&items[1], Item::Tool(x) if x.answers == ["Sí"]));
        assert_eq!(items[2], Item::Answer("suelta".into()));
        assert_eq!(items[3..], [Item::Mark(INTERRUPTED.into())]);
    }

    #[test]
    fn helpers() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(one_line(" a\n b\t c "), "a b c");
        assert_eq!(
            first_string(&json!({"n": 1, "q": "x"})).as_deref(),
            Some("x")
        );
        assert_eq!(
            strings(&json!({"¿a?": "uno", "b": ["dos", {"c": "tres"}]})),
            ["uno", "dos", "tres"]
        );
        assert_eq!(json_or_value(&json!("{\"a\":1}")), json!({"a": 1}));
        assert_eq!(
            patch_paths(
                "*** Begin Patch\n*** Update File: a.rs\n@@\n*** Add File: b.rs\n*** Update File: a.rs\n"
            ),
            "a.rs, b.rs"
        );
        assert!(iso_ms("2026-11-19T09:50:00Z").is_some());
    }

    #[test]
    fn lines_skip_the_unfinished_and_the_huge() {
        let p = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("lineas-{}.jsonl", std::process::id()));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{\"a\":1}\r\n\n{\"b\":22222222}\n{\"c\":3}\n{\"sin\":").unwrap();
        let mut seen = Vec::new();
        for_each_line(&p, 9, |l| {
            seen.push(String::from_utf8_lossy(l).into_owned())
        })
        .unwrap();
        assert_eq!(seen, ["{\"a\":1}", "{\"c\":3}"]);
        let _ = std::fs::remove_file(&p);
    }
}
