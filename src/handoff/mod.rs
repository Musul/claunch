//! Traspaso de una conversación a otro agente («Continuar en…»).
//!
//! claunch exporta la sesión de origen a un Markdown neutro en
//! `<datos>/handoff/<token>/` y abre una sesión nueva del agente destino con
//! un primer prompt que se envía solo. Un registro aparte
//! (`<datos>/handoff/links.json`, solo identificadores y fechas) recuerda qué
//! sesión continúa a cuál. Ver `docs/traspaso.md`.

mod antigravity;
pub(crate) mod claude;
mod codex;
pub mod export;
pub mod launch;
pub mod markdown;
mod opencode;
mod pi;
pub mod registry;
pub mod template;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::data::{Catalog, SessionMeta};
use crate::harness::Harness;
use template::Template;

/// Las carpetas de traspaso se borran pasado este tiempo (dec §3).
const KEEP: Duration = Duration::from_secs(30 * 86_400);
pub const FILE_NAME: &str = "conversacion.md";

/// Marcas de traspaso de una sesión del catálogo (las rellena [`decorate`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Marks {
    /// Agente de la sesión de la que nació esta («↪ desde claude»).
    pub from: Option<Harness>,
    /// Agentes en los que se continuó, del traspaso más antiguo al más
    /// reciente («→ continuada en codex»).
    pub to: Vec<Harness>,
}

/// Primer prompt de una sesión nueva nacida de un traspaso. No va en
/// `LaunchOptions`: esas se aplanan en las entradas de los sets.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstPrompt {
    /// Texto que el agente envía solo al arrancar (plantilla ya rellena).
    pub text: String,
    /// Carpeta del traspaso, `<datos>/handoff/<token>`.
    pub dir: PathBuf,
    /// Markdown exportado, dentro de `dir`.
    pub file: PathBuf,
    /// 32 hex: nombre de la carpeta y marca del primer prompt.
    pub token: String,
    /// Sesión de origen: agente e id (para el registro).
    pub from: (Harness, String),
    /// Plantilla que eligió el usuario (la que se recuerda), aunque se haya
    /// usado la de una línea por fuerza.
    pub template: Template,
}

/// Lo que la interfaz prepara para exportar en segundo plano.
#[derive(Debug, Clone)]
pub struct Request {
    pub meta: SessionMeta,
    /// Título visible de la sesión de origen.
    pub title: String,
    /// Carpeta de la sesión, tal como se muestra en la cabecera del Markdown.
    pub folder: String,
    pub dest: Harness,
    /// Preferencia común del usuario para entregar al agente receptor.
    pub language_instruction: Option<String>,
    pub template: Template,
    /// El programa del destino no admite saltos de línea: plantilla de una línea.
    pub one_line: bool,
    /// Carpeta de traspasos (`paths::handoff_dir()`, o una temporal en las pruebas).
    pub base: PathBuf,
    pub now_ms: i64,
}

#[derive(Debug, Clone)]
pub struct Exported {
    pub first: FirstPrompt,
    /// Tamaño del Markdown, en bytes.
    pub bytes: usize,
    /// El destino no fija el id de la sesión nueva y el token del primer
    /// prompt queda fuera de lo que indexa (ruta de datos muy larga): la
    /// sesión nueva no se podrá unir al traspaso.
    pub unlinked: bool,
}

/// Exporta la sesión y rellena el primer prompt. Puede tardar segundos con
/// historiales grandes (Claude llega a 161 MB): se llama desde un hilo.
pub fn export(req: &Request) -> anyhow::Result<Exported> {
    let t = export::read(&req.meta)?;
    anyhow::ensure!(
        t.human_turns() > 0 || t.tools() > 0,
        "la sesión no tiene mensajes que exportar"
    );
    let token = uuid::Uuid::new_v4().simple().to_string();
    let dir = req.base.join(&token);
    let file = dir.join(FILE_NAME);
    let origin = markdown::Origin {
        harness: req.meta.harness,
        id: &req.meta.id,
        title: &req.title,
        folder: &req.folder,
        branch: req.meta.git_branch.as_deref(),
        model: req.meta.model.as_deref(),
        created_ms: req.meta.started_ms,
        last_ms: Some(req.meta.mtime_ms).filter(|m| *m > 0),
    };
    let md = markdown::render(&t, &origin, req.dest, req.now_ms);
    // Carpeta 0700 y archivo 0600 en Unix: es la conversación del usuario.
    crate::util::write_private(&file, md.as_bytes())?;
    let git_status = crate::git::status_short(Path::new(&req.folder));
    let process_snapshot = crate::data::live::process_snapshot(&req.meta.id).map(|processes| {
        let observed_ms = processes
            .iter()
            .map(|process| process.last_seen_ms)
            .max()
            .unwrap_or_default();
        let fresh = (0..=2_000).contains(&req.now_ms.saturating_sub(observed_ms));
        let items: Vec<_> = processes
            .iter()
            .map(|process| {
                serde_json::json!({
                    "pid": process.pid,
                    "parent_pid": process.parent_pid,
                    "name": process.name,
                    "started_ms": process.started_ms,
                    "last_seen_ms": process.last_seen_ms,
                    "state": process.state,
                    "ended_ms": process.ended_ms,
                    "exit_code": process.exit_code,
                })
            })
            .collect();
        serde_json::json!({
            "observed_ms": observed_ms,
            "fresh_within_2_seconds": fresh,
            "processes": items,
        })
    });
    let checkpoint = serde_json::json!({
        "format": "claunch-checkpoint/1",
        "created_ms": req.now_ms,
        "source": {
            "harness": req.meta.harness,
            "session_id": req.meta.id,
            "title": req.title,
            "folder": req.folder,
            "branch": req.meta.git_branch,
            "model": req.meta.model,
            "started_ms": req.meta.started_ms,
            "last_activity_ms": req.meta.mtime_ms,
        },
        "destination_harness": req.dest,
        "language_instruction": req.language_instruction,
        "conversation_file": FILE_NAME,
        "transcript": {
            "human_turns": t.human_turns(),
            "tool_calls": t.tools(),
            "partial": t.partial,
        },
        "git_status": git_status,
        "process_snapshot": process_snapshot,
    });
    crate::util::write_private(
        &dir.join("checkpoint.json"),
        &serde_json::to_vec_pretty(&checkpoint)?,
    )?;
    let agent = req.meta.harness.label();
    let mut used = if req.one_line {
        Template::PathOnly
    } else {
        req.template
    };
    let mut text = template::fill(used, &t, agent, &file);
    // Sin id fijado de antemano, la sesión nueva se une por el token de su
    // primer prompt, que el índice recorta a 280 caracteres.
    let by_token = !launch::fixes_id(req.dest);
    if used == Template::Summary && by_token && !template::token_indexed(&text, &token) {
        used = Template::PathOnly;
        text = template::fill(used, &t, agent, &file);
    }
    if let Some(instruction) = req
        .language_instruction
        .as_deref()
        .map(str::trim)
        .filter(|instruction| !instruction.is_empty())
    {
        if req.one_line {
            text.push_str(" · ");
        } else {
            text.push_str("\n\n");
        }
        text.push_str(instruction);
    }
    // Ni con la plantilla de una línea (su ruta empieza antes): se avisa.
    let unlinked = by_token && !template::token_indexed(&text, &token);
    // Por un `.cmd` sin resolver la línea entera no pasa de unos 8 000 caracteres.
    anyhow::ensure!(
        !req.one_line || launch::batch_cost(&text) <= launch::BATCH_MAX,
        "el primer prompt no cabe en la línea de comandos del agente (su programa es un .cmd)"
    );
    let first = FirstPrompt {
        text,
        dir,
        file,
        token,
        from: (req.meta.harness, req.meta.id.clone()),
        template: req.template,
    };
    Ok(Exported {
        first,
        bytes: md.len(),
        unlinked,
    })
}

/// Prompts humanos de una sesión, en orden y sin recortar, con las mismas
/// reglas que el exportador.
/// Sin historial propio (un `.pb` heredado de Antigravity) solo se conoce el
/// primer prompt del índice, ya recortado (`SessionMeta::first_prompt`): la
/// lista sale vacía. Un fallo del lector llega como error (ver [`isolated`]).
/// La usa el hilo de `data::prompt_index`.
pub fn user_prompts(meta: &SessionMeta) -> anyhow::Result<Vec<String>> {
    isolated(|| {
        let t = export::read(meta)?;
        Ok(if t.prompts_from_index {
            Vec::new()
        } else {
            t.user_prompts()
        })
    })
}

thread_local! {
    /// El hilo está dentro de [`isolated`].
    static ISOLATED: Cell<bool> = const { Cell::new(false) };
    /// Dónde fue el último pánico de este hilo (lo apunta el gancho de
    /// [`quiet_isolated_panics`]), para el mensaje de error.
    static PANIC_AT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Ejecuta `f` y convierte un pánico en un error. Los lectores recorren
/// formatos ajenos que cambian con cada versión del agente: un fallo en uno
/// no debe tirar el hilo que lo llama.
pub fn isolated<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    PANIC_AT.with(|p| p.borrow_mut().take());
    let outer = ISOLATED.with(|c| c.replace(true));
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    ISOLATED.with(|c| c.set(outer));
    out.unwrap_or_else(|payload| {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("pánico");
        let at = PANIC_AT
            .with(|p| p.borrow_mut().take())
            .map(|at| format!(" en {at}"))
            .unwrap_or_default();
        Err(anyhow::anyhow!(
            "fallo interno al leer la sesión: {msg}{at}"
        ))
    })
}

/// Envuelve el gancho de pánico del proceso para que no intervenga en los
/// hilos que están dentro de [`isolated`]: ahí el pánico ya es un error que
/// trata quien llamó. Tiene que llamarse **después** de que la TUI ponga el
/// suyo, para quedar por fuera: lo hace `ui::run_app` justo detrás (y la
/// interfaz otra vez al lanzar una exportación, por si no pasó por ahí).
/// Solo la primera vez cuenta.
pub fn quiet_isolated_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Con `panic = "abort"` no hay nada que capturar: que actúe el de siempre.
            if cfg!(panic = "unwind") && ISOLATED.try_with(Cell::get).unwrap_or(false) {
                let at = info
                    .location()
                    .map(|l| format!("{}:{}", l.file(), l.line()));
                let _ = PANIC_AT.try_with(|p| *p.borrow_mut() = at);
            } else {
                prev(info);
            }
        }));
    });
}

/// Marca en el catálogo las sesiones de origen y destino de cada traspaso
/// registrado y da a las de destino el título de su origen. Lo llama el
/// worker tras cada `Catalog::build`; no escribe el registro (lo hace la
/// interfaz, ver `registry::reconcile`).
pub fn decorate(catalog: &mut Catalog) {
    decorate_from(catalog, &crate::paths::handoff_dir());
}

fn decorate_from(catalog: &mut Catalog, base: &Path) {
    let mut reg = registry::load(base);
    if reg.links.is_empty() {
        return;
    }
    registry::link_targets(&mut reg, catalog);
    registry::apply(catalog, &reg);
}

/// Borra las carpetas de traspaso caducadas (30 días). Se llama al abrir la
/// TUI. El registro no se poda aquí: aún no hay catálogo.
pub fn cleanup() {
    cleanup_in(&crate::paths::handoff_dir(), SystemTime::now());
}

/// La fecha de una carpeta cambia al crear o borrar archivos dentro, no al
/// editarlos: cuenta la más reciente entre la carpeta y su Markdown.
fn cleanup_in(base: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // Solo carpetas con nombre de token: nada más de `<datos>/handoff`.
        let is_token = name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_token || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = e.path();
        let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let newest = [modified(&dir), modified(&dir.join(FILE_NAME))]
            .into_iter()
            .flatten()
            .max();
        if newest
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > KEEP)
            && let Err(err) = std::fs::remove_dir_all(&dir)
        {
            crate::warn_log!("traspaso: no se pudo borrar {}: {err}", dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("traspaso-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pi_session(dir: &Path, text: &str) -> SessionMeta {
        let file = dir.join("sesion.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"s","cwd":"/r"}"#.to_string(),
            serde_json::json!({"type": "message", "id": "a", "parentId": null, "message": {"role": "user", "content": text}}).to_string(),
            r#"{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[{"type":"text","text":"Hecho."}]}}"#.to_string(),
        ];
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        SessionMeta {
            harness: Harness::Pi,
            id: "s".into(),
            file,
            mtime_ms: 1_795_000_000_000,
            ..Default::default()
        }
    }

    fn request(base: &Path, meta: SessionMeta, dest: Harness, template: Template) -> Request {
        Request {
            meta,
            title: "Demo".into(),
            folder: "/r".into(),
            dest,
            language_instruction: None,
            template,
            one_line: false,
            base: base.to_path_buf(),
            now_ms: 1_795_000_100_000,
        }
    }

    #[test]
    fn export_writes_the_markdown_and_fills_the_template() {
        let base = tmp("export");
        let meta = pi_session(&base, "prompt inventado");
        let ex = export(&request(
            &base,
            meta.clone(),
            Harness::Codex,
            Template::Summary,
        ))
        .unwrap();
        let f = &ex.first;
        assert_eq!(f.dir, base.join(&f.token));
        assert_eq!(f.file, f.dir.join(FILE_NAME));
        assert_eq!(f.from, (Harness::Pi, "s".to_string()));
        assert!(f.text.lines().next().unwrap().contains(&f.token));
        let md = std::fs::read_to_string(&f.file).unwrap();
        assert!(
            md.starts_with("---\nclaunch: traspaso/1\n")
                && md.contains("prompt inventado")
                && md.len() == ex.bytes
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&f.file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&f.dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        // Un destino que no admite saltos de línea recibe la plantilla de una línea,
        // pero se recuerda la que eligió el usuario.
        let one = export(&Request {
            one_line: true,
            ..request(&base, meta, Harness::Opencode, Template::Summary)
        })
        .unwrap();
        assert!(!one.first.text.contains('\n') && one.first.template == Template::Summary);
        // Sin mensajes no hay nada que exportar.
        let empty = SessionMeta {
            file: base.join("vacia.jsonl"),
            ..pi_session(&base, "x")
        };
        std::fs::write(&empty.file, "{\"type\":\"session\",\"id\":\"v\"}\n").unwrap();
        assert!(export(&request(&base, empty, Harness::Codex, Template::Summary)).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn export_writes_checkpoint_and_appends_language_instruction() {
        let base = tmp("checkpoint");
        let meta = pi_session(&base, "prompt inventado");
        let req = Request {
            language_instruction: Some("Responde exclusivamente en es-VE.".into()),
            ..request(&base, meta.clone(), Harness::Codex, Template::Summary)
        };
        let ex = export(&req).unwrap();
        let checkpoint_path = ex.first.dir.join("checkpoint.json");
        let raw = std::fs::read_to_string(&checkpoint_path).unwrap();
        let checkpoint: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(checkpoint["format"], "claunch-checkpoint/1");
        assert_eq!(checkpoint["created_ms"], req.now_ms);
        assert_eq!(checkpoint["source"]["harness"], "pi");
        assert_eq!(checkpoint["source"]["session_id"], "s");
        assert_eq!(checkpoint["source"]["title"], "Demo");
        assert_eq!(checkpoint["destination_harness"], "codex");
        assert_eq!(
            checkpoint["language_instruction"],
            "Responde exclusivamente en es-VE."
        );
        assert_eq!(checkpoint["conversation_file"], FILE_NAME);
        assert_eq!(checkpoint["transcript"]["human_turns"], 1);
        assert_eq!(checkpoint["transcript"]["tool_calls"], 0);
        assert!(checkpoint.get("git_status").is_some());
        assert!(checkpoint.get("process_snapshot").is_some());
        assert!(checkpoint.get("set_context").is_none());
        assert!(
            ex.first
                .text
                .ends_with("\n\nResponde exclusivamente en es-VE."),
            "{}",
            ex.first.text
        );
        // En plantilla de una línea la instrucción va separada por « · ».
        let one = export(&Request {
            one_line: true,
            ..req
        })
        .unwrap();
        assert!(!one.first.text.contains('\n'));
        assert!(
            one.first
                .text
                .ends_with(" · Responde exclusivamente en es-VE.")
        );
        // Una instrucción vacía no ensucia el prompt; el checkpoint la conserva tal cual.
        let blank = export(&Request {
            language_instruction: Some("   ".into()),
            ..request(&base, meta, Harness::Codex, Template::PathOnly)
        })
        .unwrap();
        assert!(!blank.first.text.contains("   "));
        assert!(
            std::fs::read_to_string(&blank.first.dir.join("checkpoint.json"))
                .unwrap()
                .contains("\"language_instruction\": \"   \"")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_token_out_of_the_index_falls_back_to_one_line() {
        // Carpeta de unos 180 caracteres: el token no cabe en los 280 primeros de la
        // plantilla 1 (95 antes de la ruta con «Pi»), pero sí en los de la 2 (40).
        let root = tmp("largo");
        let pad = 180usize
            .saturating_sub(root.to_string_lossy().chars().count() + 1)
            .max(1);
        let base = root.join("d".repeat(pad));
        std::fs::create_dir_all(&base).unwrap();
        let meta = pi_session(&base, "x");
        let ex = export(&request(
            &base,
            meta.clone(),
            Harness::Codex,
            Template::Summary,
        ))
        .unwrap();
        assert!(!ex.first.text.contains('\n') && !ex.unlinked);
        // Claude y Pi fijan el id: ahí no hace falta el token y se respeta la elección.
        let ex = export(&request(&base, meta, Harness::Claude, Template::Summary)).unwrap();
        assert!(ex.first.text.contains('\n') && !ex.unlinked);
        let _ = std::fs::remove_dir_all(base.parent().unwrap());
    }

    #[test]
    fn a_token_out_of_both_templates_is_reported() {
        // Tan larga que tampoco cabe con la plantilla de una línea (40 caracteres antes de la ruta).
        let base = tmp("larguisimo")
            .join("d".repeat(120))
            .join("e".repeat(120));
        std::fs::create_dir_all(&base).unwrap();
        let meta = pi_session(&base, "x");
        for template in [Template::Summary, Template::PathOnly] {
            let ex = export(&request(&base, meta.clone(), Harness::Codex, template)).unwrap();
            assert!(ex.unlinked && !template::token_indexed(&ex.first.text, &ex.first.token));
        }
        // Pi fija el id: la unión no depende del token.
        assert!(
            !export(&request(&base, meta, Harness::Pi, Template::PathOnly))
                .unwrap()
                .unlinked
        );
        let _ = std::fs::remove_dir_all(base.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_panicking_reader_becomes_an_error() {
        quiet_isolated_panics();
        let r: anyhow::Result<()> = isolated(|| panic!("lector inventado roto"));
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("lector inventado roto") && e.contains("mod.rs"),
            "{e}"
        );
        // Fuera de `isolated`, y después, todo sigue igual.
        assert_eq!(isolated(|| Ok(7)).unwrap(), 7);
        assert!(
            isolated(|| -> anyhow::Result<()> { anyhow::bail!("error normal") })
                .unwrap_err()
                .to_string()
                == "error normal"
        );
        assert!(!ISOLATED.with(Cell::get));
    }

    #[test]
    fn cleanup_removes_only_old_token_folders() {
        let base = tmp("limpieza");
        let old = base.join("0123456789abcdef0123456789abcdef");
        let other = base.join("no-es-un-token");
        for d in [&old, &other] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(FILE_NAME), "x").unwrap();
        }
        std::fs::write(registry::path(&base), "{}").unwrap();
        cleanup_in(&base, SystemTime::now());
        assert!(old.is_dir(), "reciente: se queda");
        cleanup_in(&base, SystemTime::now() + KEEP + Duration::from_secs(60));
        assert!(!old.exists() && other.is_dir() && registry::path(&base).is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn decorate_reads_the_registry() {
        let base = tmp("decorar");
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let meta = |h: Harness, id: &str| SessionMeta {
            harness: h,
            id: id.into(),
            file: format!("{id}.x").into(),
            cwd: Some(cwd.clone()),
            has_messages: true,
            ai_title: Some(format!("título {id}")),
            ..Default::default()
        };
        let mut c = Catalog::build(&[meta(Harness::Claude, "a"), meta(Harness::Pi, "b")], &[]);
        decorate_from(&mut c, &base);
        assert_eq!(c.session("a").unwrap().handoff, Marks::default());
        let link = registry::Link {
            token: "t".into(),
            created_ms: 1,
            from: registry::End {
                harness: Harness::Claude,
                id: "a".into(),
            },
            to: registry::Target {
                harness: Harness::Pi,
                id: Some("b".into()),
            },
        };
        registry::record(&base, link, Template::Summary).unwrap();
        decorate_from(&mut c, &base);
        assert_eq!(c.session("a").unwrap().handoff.to, [Harness::Pi]);
        assert_eq!(c.session("b").unwrap().meta.title(), "título a");
        let _ = std::fs::remove_dir_all(&base);
    }
}
