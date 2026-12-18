//! Plantillas del primer prompt (TRA C.2 con la regla de dec §8: la ruta del
//! Markdown, que lleva el token del traspaso, va en la **primera línea**).
//!
//! Las dos empiezan por una letra y tienen varias palabras: así son seguras en
//! Pi (un mensaje que empieza por `-` o `@` es una opción o un archivo), con
//! `--` en Claude y Codex, con `=` en opencode, y no coinciden con ningún
//! subcomando de Claude (`--` no impide que `update` lo ejecute).

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::export::{Item, Transcript, Turn, clip, one_line};

/// Qué va en el primer prompt. Se recuerda la última elegida (registro).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Template {
    /// «inicio + últimos turnos + ruta del archivo».
    #[default]
    #[serde(rename = "resumen")]
    Summary,
    /// «solo la ruta del archivo» (una línea).
    #[serde(rename = "ruta")]
    PathOnly,
}

impl Template {
    pub fn label(self) -> &'static str {
        match self {
            Template::Summary => "inicio + últimos turnos + ruta del archivo",
            Template::PathOnly => "solo la ruta del archivo",
        }
    }
}

/// Presupuesto total de la plantilla 1 (dec §3) y de cada parte.
pub const BUDGET: usize = 6_000;
const FIRST_PROMPT: usize = 1_500;
const LAST_TURNS: usize = 3_500;
const MAX_TURNS: usize = 4;
/// Herramientas que se nombran en el resumen de un turno.
const TOOLS_PER_TURN: usize = 6;

/// Rellena la plantilla. Una plantilla 1 que no cabe en el presupuesto
/// (solo pasa con una ruta de datos enorme) cae a la 2.
pub fn fill(choice: Template, t: &Transcript, agent: &str, file: &Path) -> String {
    match choice {
        Template::PathOnly => path_only(agent, file),
        Template::Summary => {
            let s = summary(t, agent, file);
            if s.chars().count() <= BUDGET {
                s
            } else {
                path_only(agent, file)
            }
        }
    }
}

fn path_only(agent: &str, file: &Path) -> String {
    let checkpoint = file
        .parent()
        .map(|dir| dir.join("checkpoint.json"))
        .unwrap_or_default();
    format!(
        "Continúa una sesión empezada en {agent}: revisa {} para conocer rama y estado Git, luego lee {} (historial completo exportado por claunch: mensajes, respuestas y herramientas usadas), \
         resume en cinco líneas en qué punto quedó y propón el siguiente paso; no modifiques nada hasta que te lo confirme.",
        checkpoint.display(),
        file.display(),
    )
}

fn summary(t: &Transcript, agent: &str, file: &Path) -> String {
    let checkpoint = file
        .parent()
        .map(|dir| dir.join("checkpoint.json"))
        .unwrap_or_default();
    let mut s = format!(
        "Continúo aquí una sesión que empecé en {agent} en esta misma carpeta; el historial completo está en {} (Markdown exportado por claunch).\n\
         Revisa {} para conocer la rama y el estado Git. No repitas lo que ya está hecho.\n\n",
        file.display(),
        checkpoint.display(),
    );
    let human: Vec<&Turn> = t.turns.iter().filter(|x| x.user.is_some()).collect();
    if let Some(first) = human.first().and_then(|x| x.user.as_deref()) {
        s.push_str("Cómo empezó (primer mensaje del usuario):\n");
        s.push_str(&clip(first.trim(), FIRST_PROMPT));
        s.push_str("\n\n");
    }
    // El primer turno ya está arriba: los últimos salen de los demás (con un
    // solo turno, de ese, sin repetir el mensaje).
    let candidates: &[&Turn] = if human.len() > 1 { &human[1..] } else { &human };
    let k = candidates.len().min(MAX_TURNS);
    if k > 0 {
        let per = LAST_TURNS / k;
        let lines: Vec<String> = candidates[candidates.len() - k..]
            .iter()
            .map(|turn| turn_lines(turn, agent, per, human.len() == 1))
            .collect();
        s.push_str("Últimos turnos:\n");
        s.push_str(&lines.join("\n"));
        s.push_str("\n\n");
    }
    s.push_str("Antes de cambiar nada, dime en pocas líneas en qué punto estamos y cuál sería el siguiente paso.");
    s
}

/// «Usuario: …» y «<agente>: …; usó Read a.rs, Bash cargo test», en `max` caracteres.
fn turn_lines(turn: &Turn, agent: &str, max: usize, only_turn: bool) -> String {
    let user = if only_turn {
        "(el mensaje de arriba)".to_string()
    } else {
        one_line(turn.user.as_deref().unwrap_or(""))
    };
    let user = clip(&user, max / 3);
    let text = turn.items.iter().rev().find_map(|i| match i {
        Item::Text(t) => Some(one_line(t)),
        _ => None,
    });
    let tools: Vec<String> = turn
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Tool(t) if t.arg.is_empty() => Some(t.name.clone()),
            Item::Tool(t) => Some(format!("{} {}", t.name, clip(&t.arg, 40))),
            _ => None,
        })
        .collect();
    let mut used = tools
        .iter()
        .take(TOOLS_PER_TURN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if tools.len() > TOOLS_PER_TURN {
        used.push_str(", …");
    }
    let room = max.saturating_sub(user.chars().count() + agent.chars().count() + 12);
    // Se recorta el texto antes que la lista de herramientas: dice más del estado.
    let text_room = room.saturating_sub(used.chars().count() + 6);
    let reply = match (text, used.is_empty()) {
        (Some(t), true) => clip(&t, room),
        (Some(t), false) => format!("{}; usó {used}", clip(&t, text_room)),
        (None, false) => format!("usó {used}"),
        (None, true) => "(sin respuesta)".to_string(),
    };
    format!("Usuario: {user}\n{agent}: {}", clip(&reply, room))
}

/// Los indexadores guardan el primer prompt con espacios colapsados y
/// recortado a 280 caracteres (`sessions::collapse`): la unión de una sesión
/// nueva con su traspaso solo funciona si el token cae dentro.
pub fn token_indexed(text: &str, token: &str) -> bool {
    crate::data::sessions::collapse(text).contains(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript(turns: usize, long: usize) -> Transcript {
        let mut t = Transcript::default();
        for i in 0..turns {
            t.user(&format!("prompt {i} {}", "x".repeat(long)), None);
            t.tool("Read", &format!("src/a{i}.rs"), None);
            t.tool("Bash", "cargo test", None);
            t.text(&format!("respuesta {i} {}", "y".repeat(long)));
        }
        t
    }

    #[test]
    fn summary_has_the_path_first_and_fits_the_budget() {
        let token = "0123456789abcdef0123456789abcdef";
        let file = Path::new(r"C:\Users\demo\AppData\Local\claunch\handoff")
            .join(token)
            .join("conversacion.md");
        let t = transcript(9, 3_000);
        let s = fill(Template::Summary, &t, "Claude Code", &file);
        assert!(s.lines().next().unwrap().contains(token));
        assert!(s.chars().count() <= BUDGET, "{}", s.chars().count());
        assert!(s.starts_with(char::is_alphabetic) && s.split_whitespace().count() > 3);
        assert!(s.contains("Cómo empezó (primer mensaje del usuario):\nprompt 0 "));
        // De 2 a 4 turnos, los más recientes, en orden.
        assert_eq!(s.matches("\nUsuario: ").count(), 4);
        assert!(
            s.contains("Usuario: prompt 5")
                && s.contains("Usuario: prompt 8")
                && !s.contains("Usuario: prompt 4")
        );
        assert!(s.contains("usó Read src/a8.rs, Bash cargo test"));
        assert!(token_indexed(&s, token));
        // Una sola sesión corta: sin repetir el primer mensaje.
        let one = fill(Template::Summary, &transcript(1, 0), "Pi", &file);
        assert!(one.contains("Usuario: (el mensaje de arriba)\nPi: respuesta 0; usó Read src/a0.rs, Bash cargo test"), "{one}");
    }

    #[test]
    fn path_only_is_one_line_and_long_data_dirs_fall_back() {
        let token = "0123456789abcdef0123456789abcdef";
        let file = Path::new("/home/ana/.local/share/claunch/handoff")
            .join(token)
            .join("conversacion.md");
        let p = fill(Template::PathOnly, &Transcript::default(), "Codex", &file);
        assert!(
            !p.contains('\n')
                && p.starts_with("Continúa una sesión empezada en Codex: revisa /home/ana/")
                && p.contains("checkpoint.json")
                && p.contains("luego lee /home/ana/")
        );
        assert!(token_indexed(&p, token));
        // Con una carpeta de datos muy larga el token sale de los 280 primeros caracteres de la plantilla 1.
        let deep = Path::new("/")
            .join("d".repeat(150))
            .join(token)
            .join("conversacion.md");
        assert!(!token_indexed(
            &fill(Template::Summary, &transcript(2, 10), "Claude Code", &deep),
            token
        ));
        assert!(token_indexed(
            &fill(Template::PathOnly, &transcript(2, 10), "Claude Code", &deep),
            token
        ));
        // Una ruta enorme no cabe en el presupuesto: plantilla 2.
        let huge = Path::new("/").join("e".repeat(7_000)).join("c.md");
        assert!(!fill(Template::Summary, &transcript(2, 10), "Pi", &huge).contains('\n'));
    }

    #[test]
    fn template_ids_are_stable() {
        assert_eq!(
            serde_json::to_string(&Template::Summary).unwrap(),
            "\"resumen\""
        );
        assert_eq!(
            serde_json::from_str::<Template>("\"ruta\"").unwrap(),
            Template::PathOnly
        );
    }
}
