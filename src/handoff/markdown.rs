//! Markdown neutro del traspaso (`traspaso/1`, TRA C.1).
//!
//! Cabecera YAML con los datos de la sesión de origen, una sección por turno
//! humano y un bloque de agente con todo lo que hizo hasta el siguiente
//! prompt: texto, una línea por herramienta (sin salidas) y las respuestas del
//! usuario a herramientas de pregunta. Cada turno lleva un comentario HTML
//! (`<!-- turno N · … -->`) para volver a analizar el archivo aunque el texto
//! del usuario contenga `##`.

use std::collections::BTreeMap;

use super::export::{Item, Transcript, Turn, clip};
use crate::harness::Harness;

/// Línea de herramienta: hasta aquí (TRA C.1, «~120 caracteres»).
const TOOL_LINE: usize = 120;
/// A partir de aquí las herramientas de un turno se resumen.
const COLLAPSE_OVER: usize = 30;
/// Herramientas que se ven al principio y al final de un turno resumido.
const KEEP_EACH_END: usize = 12;

/// Datos de la sesión de origen para la cabecera.
pub struct Origin<'a> {
    pub harness: Harness,
    pub id: &'a str,
    pub title: &'a str,
    pub folder: &'a str,
    pub branch: Option<&'a str>,
    pub model: Option<&'a str>,
    pub created_ms: Option<i64>,
    pub last_ms: Option<i64>,
}

pub fn render(t: &Transcript, o: &Origin, dest: Harness, now_ms: i64) -> String {
    let agent = o.harness.label();
    let mut out = String::new();
    out.push_str("---\nclaunch: traspaso/1\norigen:\n");
    yaml(&mut out, "  agente", Some(agent));
    yaml(&mut out, "  id", Some(o.id));
    yaml(&mut out, "  titulo", Some(o.title));
    yaml(&mut out, "  carpeta", Some(o.folder));
    yaml(&mut out, "  rama", o.branch);
    yaml(&mut out, "  modelo", o.model);
    yaml(&mut out, "  creada", o.created_ms.and_then(iso).as_deref());
    yaml(
        &mut out,
        "  ultima_actividad",
        o.last_ms.and_then(iso).as_deref(),
    );
    yaml(&mut out, "exportado", iso(now_ms).as_deref());
    out.push_str(&format!(
        "turnos: {}\nherramientas: {}\n",
        t.human_turns(),
        t.tools()
    ));
    out.push_str("omitido: razonamiento, salidas de herramientas, contexto inyectado, subagentes, ramas abandonadas\n");
    if let Some(p) = &t.partial {
        yaml(&mut out, "incompleto", Some(p));
    }
    out.push_str("---\n\n");
    out.push_str(&format!("# Traspaso · {agent} → {}\n\n", dest.label()));
    let branch = o
        .branch
        .map(|b| format!(" (rama `{b}`)"))
        .unwrap_or_default();
    out.push_str(&format!(
        "Historial de una sesión de {agent} en `{}`{branch}, exportado por claunch.\n",
        o.folder
    ));
    out.push_str("Incluye los mensajes del usuario, las respuestas del agente, una línea por herramienta y las respuestas del usuario a las preguntas del agente.\n");
    if let Some(p) = &t.partial {
        out.push_str(&format!("Ojo: {p}.\n"));
    }
    let mut n = 0;
    for turn in &t.turns {
        out.push('\n');
        match &turn.user {
            Some(text) => {
                n += 1;
                let ts = turn
                    .ts_ms
                    .and_then(iso)
                    .map(|t| format!(" · {t}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "<!-- turno {n} · usuario{ts} -->\n## Turno {n} — Usuario\n{}\n",
                    text.trim()
                ));
            }
            None => out.push_str("<!-- antes del primer mensaje del usuario -->\n"),
        }
        if !turn.items.is_empty() {
            let label = if n == 0 {
                "antes".to_string()
            } else {
                n.to_string()
            };
            out.push_str(&format!("\n<!-- turno {label} · agente -->\n### {agent}\n"));
            agent_block(&mut out, turn);
        }
    }
    out
}

/// Campo YAML como cadena JSON entre comillas (válida en YAML), o nada si falta.
fn yaml(out: &mut String, key: &str, value: Option<&str>) {
    if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
        out.push_str(&format!(
            "{key}: {}\n",
            serde_json::to_string(v).unwrap_or_default()
        ));
    }
}

/// Fecha ISO 8601 en UTC, al segundo.
pub fn iso(ms: i64) -> Option<String> {
    jiff::Timestamp::from_second(ms.div_euclid(1000))
        .ok()
        .map(|t| t.to_string())
}

fn agent_block(out: &mut String, turn: &Turn) {
    // Herramientas que se pueden resumir: las que no llevan respuestas del usuario.
    let plain: Vec<usize> = turn
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| matches!(i, Item::Tool(t) if t.answers.is_empty()))
        .map(|(i, _)| i)
        .collect();
    let hidden: Vec<usize> = if plain.len() > COLLAPSE_OVER {
        plain[KEEP_EACH_END..plain.len() - KEEP_EACH_END].to_vec()
    } else {
        Vec::new()
    };
    let mut summarized = false;
    // Tras una línea de lista, un párrafo necesita una línea en blanco o
    // Markdown lo pegaría al último elemento.
    let mut in_list = false;
    for (i, item) in turn.items.iter().enumerate() {
        if hidden.binary_search(&i).is_ok() {
            if !summarized {
                summarized = true;
                out.push_str(&summary(turn, &hidden));
                out.push('\n');
                in_list = true;
            }
            continue;
        }
        match item {
            Item::Text(text) => {
                if in_list {
                    out.push('\n');
                }
                out.push_str(text.trim());
                out.push_str("\n\n");
                in_list = false;
            }
            Item::Tool(t) => {
                let arg = if t.arg.is_empty() {
                    String::new()
                } else {
                    format!(" {}", t.arg)
                };
                out.push_str(&clip(&format!("- `{}`{arg}", t.name), TOOL_LINE));
                out.push('\n');
                for a in &t.answers {
                    out.push_str(&format!("  - ↳ el usuario respondió: «{}»\n", a.trim()));
                }
                in_list = true;
            }
            Item::Answer(a) => {
                out.push_str(&format!("- ↳ el usuario respondió: «{}»\n", a.trim()));
                in_list = true;
            }
            Item::Mark(m) => {
                if !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&format!("{m}\n\n"));
                in_list = false;
            }
        }
    }
}

/// «… y 57 más (Read ×20, Edit ×12, Bash ×25)».
fn summary(turn: &Turn, hidden: &[usize]) -> String {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for &i in hidden {
        if let Item::Tool(t) = &turn.items[i] {
            *count.entry(t.name.as_str()).or_default() += 1;
        }
    }
    let mut by: Vec<(&str, usize)> = count.into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let detail: Vec<String> = by.iter().map(|(n, c)| format!("{n} ×{c}")).collect();
    format!("- … y {} más ({})", hidden.len(), detail.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::export::COMPACTED;

    fn origin() -> Origin<'static> {
        Origin {
            harness: Harness::Claude,
            id: "0193a0c2-1111-7000-8000-000000000000",
            title: "Arreglar \"el\" login: ya",
            folder: r"C:\Users\demo\proyecto",
            branch: Some("main"),
            model: None,
            created_ms: Some(1_795_000_000_000),
            last_ms: Some(1_795_000_600_000),
        }
    }

    #[test]
    fn header_turn_comments_and_answers() {
        let mut t = Transcript::default();
        t.user(
            "El test del login falla, ¿lo miras?",
            Some(1_795_000_000_000),
        );
        t.tool("Read", "src/auth/login.rs", Some("a"));
        t.tool(
            "AskUserQuestion",
            "¿Arreglo también el de caducidad?",
            Some("q"),
        );
        t.answer(Some("q"), vec!["Sí, los dos".into()]);
        t.text("Ya está corregido.");
        t.mark(COMPACTED);
        t.user("## no es un título", None);
        let md = render(&t, &origin(), Harness::Codex, 1_795_001_000_000);
        assert!(
            md.starts_with("---\nclaunch: traspaso/1\norigen:\n  agente: \"Claude Code\"\n"),
            "{md}"
        );
        // Los valores van entre comillas: un título con «:» o comillas no rompe el YAML.
        assert!(md.contains("  titulo: \"Arreglar \\\"el\\\" login: ya\"\n"));
        assert!(md.contains("turnos: 2\nherramientas: 2\n") && !md.contains("modelo:"));
        assert!(md.contains("# Traspaso · Claude Code → Codex"));
        assert!(
            md.contains("<!-- turno 1 · usuario · 2026-")
                && md.contains("## Turno 1 — Usuario\nEl test del login falla, ¿lo miras?\n")
        );
        assert!(
            md.contains("<!-- turno 1 · agente -->\n### Claude Code\n- `Read` src/auth/login.rs\n")
        );
        assert!(md.contains("- `AskUserQuestion` ¿Arreglo también el de caducidad?\n  - ↳ el usuario respondió: «Sí, los dos»\n"));
        assert!(md.contains("Ya está corregido.") && md.contains(COMPACTED));
        assert!(
            md.contains("<!-- turno 2 · usuario -->\n## Turno 2 — Usuario\n## no es un título")
        );
    }

    #[test]
    fn many_tools_collapse_but_answers_do_not() {
        let mut t = Transcript::default();
        t.user("muchas herramientas", None);
        for i in 0..31 {
            t.tool(
                if i % 2 == 0 { "Read" } else { "Edit" },
                &format!("a{i}.rs"),
                Some(&format!("t{i}")),
            );
            if i == 15 {
                t.tool("AskUserQuestion", "¿Sigo?", Some("q"));
                t.answer(Some("q"), vec!["sigue".into()]);
            }
        }
        let md = render(&t, &origin(), Harness::Pi, 1_795_001_000_000);
        let shown = md.lines().filter(|l| l.starts_with("- `")).count();
        // 12 al principio, 12 al final y la pregunta (que nunca se resume).
        assert_eq!(shown, 25, "{md}");
        assert!(
            md.contains("- … y 7 más (Edit ×4, Read ×3)")
                || md.contains("- … y 7 más (Read ×4, Edit ×3)"),
            "{md}"
        );
        assert!(md.contains("«sigue»"));
        // Las líneas de herramienta no pasan de ~120 caracteres.
        let mut long = Transcript::default();
        long.user("x", None);
        long.tool("Bash", &"a".repeat(500), None);
        assert!(
            render(&long, &origin(), Harness::Pi, 0)
                .lines()
                .all(|l| l.chars().count() <= 200)
        );
    }
}
