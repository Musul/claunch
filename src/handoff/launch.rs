//! Cómo recibe cada agente el primer prompt de un traspaso (TRA C.5 y A.6).
//!
//! Siempre al final, detrás de los argumentos de claunch: así ningún flag con
//! valor opcional o variádico se lo come. El prompt no pasa por ninguna shell
//! (va en el JSON del spec y `Command` lo entrega tal cual), pero un shim
//! `.cmd` de npm no admite saltos de línea: ver [`newlines_blocked`].

use std::path::Path;

use super::FirstPrompt;
use crate::config::LaunchOptions;
use crate::harness::Harness;
use crate::launch::Mode;

/// Perfil «sin herramientas» de Pi (`harness::pi`): no puede leer el archivo.
pub const PI_NO_TOOLS: &str = "no-tools";

/// Argumentos que se añaden al final de los de `Harness::args`.
pub fn prompt_args(h: Harness, opts: &LaunchOptions, fp: &FirstPrompt) -> Vec<String> {
    let text = fp.text.clone();
    match h {
        // `--add-dir=` con `=`: separado es variádico y se comería el prompt.
        // La carpeta del traspaso, no `<datos>/handoff`: no da acceso a los demás.
        Harness::Claude => vec![format!("--add-dir={}", fp.dir.display()), "--".into(), text],
        Harness::Codex => vec!["--".into(), text],
        // Effect CLI no acepta un valor que empiece por `-` tras un flag separado.
        Harness::Opencode => vec![format!("--prompt={text}")],
        // Sin `--add-dir` (dec §8): podría cambiar la carpeta con la que se agrupa.
        Harness::Antigravity => vec!["-i".into(), text],
        // Pi no entiende `--`. Sin herramientas no puede leer el archivo: va entero.
        Harness::Pi if pi_without_tools(h, opts) => vec![format!("@{}", fp.file.display()), text],
        Harness::Pi => vec![text],
    }
}

pub fn pi_without_tools(h: Harness, opts: &LaunchOptions) -> bool {
    h == Harness::Pi && opts.permission_mode.as_deref() == Some(PI_NO_TOOLS)
}

/// El agente fija el id de la sesión nueva al arrancar (`--session-id`): la
/// unión con el traspaso no depende del token del primer prompt.
pub fn fixes_id(h: Harness) -> bool {
    h.args(&Mode::New, &LaunchOptions::default(), None)
        .1
        .is_some()
}

/// Lo que cabe de prompt por un `.cmd`, ya escapado (TRA A.4: cmd.exe corta
/// hacia los 8 100 caracteres contando el resto de la línea).
pub const BATCH_MAX: usize = 7_000;

/// Largo de un argumento ya escapado por Rust hacia un `.cmd`: `%` ocupa 8
/// (`%%cd:~,%`) y `"` ocupa 2 (TRA A.3).
pub fn batch_cost(arg: &str) -> usize {
    arg.chars()
        .map(|c| match c {
            '%' => 8,
            '"' => 2,
            _ => 1,
        })
        .sum()
}

/// El programa es un `.cmd`/`.bat` que no se sabe resolver a su programa
/// real: Rust se niega a pasarle saltos de línea y cmd.exe corta la línea
/// hacia los 8 000 caracteres. Con él solo vale la plantilla de una línea.
pub fn newlines_blocked(cmd: &[String]) -> bool {
    let Some(program) = cmd.first().map(Path::new) else {
        return false;
    };
    let batch = program
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    batch && crate::paths::resolve_npm_shim(program).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::template::Template;
    use std::path::PathBuf;

    fn fp() -> FirstPrompt {
        let dir = PathBuf::from("/datos/handoff/0123456789abcdef0123456789abcdef");
        FirstPrompt {
            text: "Continúa una sesión".into(),
            file: dir.join("conversacion.md"),
            dir,
            token: "0123456789abcdef0123456789abcdef".into(),
            from: (Harness::Claude, "a".into()),
            template: Template::PathOnly,
            coordination: None,
            set_name: None,
        }
    }

    #[test]
    fn prompt_goes_last_with_each_agents_form() {
        let f = fp();
        let none = LaunchOptions::default();
        let dir = f.dir.display().to_string();
        let file = f.file.display().to_string();
        assert_eq!(
            prompt_args(Harness::Claude, &none, &f),
            [format!("--add-dir={dir}"), "--".into(), f.text.clone()]
        );
        assert_eq!(
            prompt_args(Harness::Codex, &none, &f),
            ["--", "Continúa una sesión"]
        );
        assert_eq!(
            prompt_args(Harness::Opencode, &none, &f),
            ["--prompt=Continúa una sesión"]
        );
        assert_eq!(
            prompt_args(Harness::Antigravity, &none, &f),
            ["-i", "Continúa una sesión"]
        );
        assert_eq!(prompt_args(Harness::Pi, &none, &f), ["Continúa una sesión"]);
        let no_tools = LaunchOptions {
            permission_mode: Some(PI_NO_TOOLS.into()),
            ..Default::default()
        };
        assert_eq!(
            prompt_args(Harness::Pi, &no_tools, &f),
            [format!("@{file}"), f.text.clone()]
        );
        // El perfil existe con ese valor en Pi (si cambia, esto lo dice).
        assert!(
            Harness::Pi
                .info()
                .permissions
                .iter()
                .any(|p| p.value == PI_NO_TOOLS)
        );
    }

    #[test]
    fn who_fixes_the_id_and_unresolvable_batch_files() {
        let fixed: Vec<Harness> = Harness::ALL.into_iter().filter(|h| fixes_id(*h)).collect();
        assert_eq!(fixed, [Harness::Claude, Harness::Pi]);
        assert!(!newlines_blocked(&["codex".to_string()]));
        assert!(!newlines_blocked(&[]));
        // Un `.cmd` que no existe no se puede resolver.
        assert!(newlines_blocked(&["C:/no-existe/agente.cmd".to_string()]));
        assert!(newlines_blocked(&["C:/no-existe/agente.BAT".to_string()]));
        assert_eq!(batch_cost("a%b\"c"), 1 + 8 + 1 + 2 + 1);
    }
}
