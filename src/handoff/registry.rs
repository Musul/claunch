//! Registro de traspasos: `<datos>/handoff/links.json`.
//!
//! Solo identificadores y fechas (ni texto de la conversación ni títulos): es
//! lo que sobrevive al borrado de los Markdown a los 30 días y lo que dibuja
//! «→ continuada en codex» y «↪ desde claude». La interfaz es su único
//! escritor (al lanzar y al llegar un catálogo nuevo); el worker solo lo lee.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::template::Template;
use crate::data::Catalog;
use crate::harness::Harness;

pub const VERSION: u32 = 1;
/// Un destino que sigue sin aparecer pasado este plazo no llegó a crearse.
const UNMATCHED_TTL_MS: i64 = 30 * 86_400_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub version: u32,
    #[serde(default)]
    pub last_template: Template,
    #[serde(default)]
    pub links: Vec<Link>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            version: VERSION,
            last_template: Template::default(),
            links: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    /// 32 hex: el nombre de la carpeta del traspaso y la marca que lleva el
    /// primer prompt (une la sesión nueva cuando el agente no deja fijar su id).
    pub token: String,
    pub created_ms: i64,
    pub from: End,
    pub to: Target,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub harness: Harness,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub harness: Harness,
    /// `None` hasta que se identifica la sesión nueva (Codex, opencode, agy).
    pub id: Option<String>,
}

pub fn path(base: &Path) -> PathBuf {
    base.join("links.json")
}

/// Lee el registro. Sin archivo, ilegible o de otra versión: uno vacío (solo
/// se pierden las marcas).
pub fn load(base: &Path) -> Registry {
    let Ok(bytes) = std::fs::read(path(base)) else {
        return Registry::default();
    };
    match serde_json::from_slice::<Registry>(&bytes) {
        Ok(r) if r.version == VERSION => r,
        Ok(_) => Registry::default(),
        Err(e) => {
            // El worker lo lee en cada publicación: el aviso, una sola vez.
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::warn_log!("registro de traspasos ilegible, se empieza de cero: {e}");
            }
            Registry::default()
        }
    }
}

pub fn save(base: &Path, reg: &Registry) -> anyhow::Result<()> {
    crate::util::write_private(&path(base), &serde_json::to_vec_pretty(reg)?)
}

/// Apunta un traspaso recién lanzado. Se relee justo antes de escribir para
/// no pisar lo que haya guardado otra TUI.
pub fn record(base: &Path, link: Link, template: Template) -> anyhow::Result<()> {
    let mut reg = load(base);
    reg.links.retain(|l| l.token != link.token);
    reg.links.push(link);
    reg.last_template = template;
    save(base, &reg)
}

/// Busca la sesión de los destinos aún sin id: la del agente destino cuyo
/// primer prompt contiene el token. Devuelve si cambió algo.
pub fn link_targets(reg: &mut Registry, catalog: &Catalog) -> bool {
    let taken: HashSet<(Harness, String)> = reg
        .links
        .iter()
        .filter_map(|l| Some((l.to.harness, l.to.id.clone()?)))
        .collect();
    let mut changed = false;
    for l in reg
        .links
        .iter_mut()
        .filter(|l| l.to.id.is_none() && !l.token.is_empty())
    {
        let found = catalog.sessions.iter().find(|s| {
            s.meta.harness == l.to.harness
                && s.meta
                    .first_prompt
                    .as_deref()
                    .is_some_and(|p| p.contains(&l.token))
                && !taken.contains(&(s.meta.harness, s.meta.id.clone()))
        });
        if let Some(s) = found {
            l.to.id = Some(s.meta.id.clone());
            changed = true;
        }
    }
    changed
}

/// Quita los enlaces que ya no llevan a nada: ninguna de las dos sesiones
/// existe (dec §8), o el destino sigue sin aparecer a los 30 días (Q-9). Solo
/// se juzga a los agentes de `scanned` (los que se indexan): de uno apagado
/// no se sabe si sus sesiones existen.
pub fn prune(reg: &mut Registry, catalog: &Catalog, now_ms: i64, scanned: &[Harness]) -> bool {
    let exists = |h: Harness, id: &str| catalog.session(id).is_some_and(|s| s.meta.harness == h);
    let before = reg.links.len();
    reg.links.retain(|l| {
        // Destino sin identificar: no se sabe si existe, así que no cuenta
        // como «ninguna de las dos»; se le da el plazo entero.
        let Some(to) = l.to.id.as_deref() else {
            return now_ms - l.created_ms <= UNMATCHED_TTL_MS;
        };
        if !scanned.contains(&l.from.harness) || !scanned.contains(&l.to.harness) {
            return true;
        }
        exists(l.from.harness, &l.from.id) || exists(l.to.harness, to)
    });
    reg.links.len() != before
}

/// Marcas y títulos en el catálogo. Un enlace cuenta cuando su destino ya
/// está identificado (Q-9): un agente que no llegó a enviar el primer prompt
/// no deja un «→ continuada en …» que no lleva a ninguna parte.
pub fn apply(catalog: &mut Catalog, reg: &Registry) {
    let find = |c: &Catalog, h: Harness, id: &str| {
        c.by_id
            .get(id)
            .copied()
            .filter(|&i| c.sessions[i].meta.harness == h)
    };
    let mut links: Vec<&Link> = reg.links.iter().filter(|l| l.to.id.is_some()).collect();
    links.sort_by_key(|l| l.created_ms);
    // (destino, origen) de los títulos que pone el traspaso.
    let mut titled: Vec<(usize, Option<usize>, Harness)> = Vec::new();
    for l in &links {
        let origin = find(catalog, l.from.harness, &l.from.id);
        let dest =
            l.to.id
                .as_deref()
                .and_then(|id| find(catalog, l.to.harness, id));
        if let Some(o) = origin {
            let to = &mut catalog.sessions[o].handoff.to;
            if !to.contains(&l.to.harness) {
                to.push(l.to.harness);
            }
        }
        if let Some(d) = dest {
            catalog.sessions[d].handoff.from = Some(l.from.harness);
            // El título lo pone el usuario (o el agente al nombrarla); si no, el del origen.
            if catalog.sessions[d].meta.custom_title.is_none() {
                titled.push((d, origin, l.from.harness));
            }
        }
    }
    // Cadenas de traspasos: el título del origen puede venir a su vez de su
    // origen. Como mucho 5 saltos.
    for _ in 0..5 {
        let mut changed = false;
        for &(d, origin, from) in &titled {
            let title = match origin {
                Some(o) => catalog.sessions[o].meta.title().to_string(),
                None => format!("↪ sesión de {}", from.label()),
            };
            if catalog.sessions[d].meta.custom_title.as_deref() != Some(title.as_str()) {
                catalog.sessions[d].meta.custom_title = Some(title);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Lo que hace la interfaz al llegar un catálogo completo: une los destinos
/// pendientes, poda y guarda si cambió algo.
pub fn reconcile(
    base: &Path,
    catalog: &Catalog,
    now_ms: i64,
    scanned: &[Harness],
) -> anyhow::Result<bool> {
    if !path(base).exists() {
        return Ok(false);
    }
    let mut reg = load(base);
    let changed = link_targets(&mut reg, catalog) | prune(&mut reg, catalog, now_ms, scanned);
    if changed {
        save(base, &reg)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::SessionMeta;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn catalog(extra: &[(&str, Harness, Option<&str>, Option<&str>)]) -> Catalog {
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let metas: Vec<SessionMeta> = extra
            .iter()
            .enumerate()
            .map(|(i, (id, h, first, title))| SessionMeta {
                harness: *h,
                id: id.to_string(),
                file: format!("{id}.jsonl").into(),
                mtime_ms: 1_000 + i as i64,
                cwd: Some(cwd.clone()),
                first_prompt: first.map(str::to_string),
                ai_title: title.map(str::to_string),
                has_messages: true,
                ..Default::default()
            })
            .collect();
        Catalog::build(&metas, &[])
    }

    fn link(
        token: &str,
        from: (Harness, &str),
        to: (Harness, Option<&str>),
        created_ms: i64,
    ) -> Link {
        Link {
            token: token.into(),
            created_ms,
            from: End {
                harness: from.0,
                id: from.1.into(),
            },
            to: Target {
                harness: to.0,
                id: to.1.map(str::to_string),
            },
        }
    }

    #[test]
    fn roundtrip_and_unknown_versions() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("registro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(load(&base), Registry::default());
        record(
            &base,
            link(TOKEN, (Harness::Claude, "a"), (Harness::Codex, None), 5),
            Template::PathOnly,
        )
        .unwrap();
        let r = load(&base);
        assert_eq!((r.links.len(), r.last_template), (1, Template::PathOnly));
        // Sin texto de la conversación ni títulos: solo ids, agentes y fechas.
        let text = std::fs::read_to_string(path(&base)).unwrap();
        assert!(
            text.contains("\"last_template\": \"ruta\"") && text.contains("\"harness\": \"codex\""),
            "{text}"
        );
        std::fs::write(path(&base), r#"{"version":7,"links":[{"x":1}]}"#).unwrap();
        assert_eq!(load(&base), Registry::default());
        std::fs::write(path(&base), "no es json").unwrap();
        assert_eq!(load(&base), Registry::default());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn targets_are_found_by_token_and_marks_and_titles_applied() {
        let first = format!(
            "Continúa una sesión empezada en Claude Code: lee /d/handoff/{TOKEN}/conversacion.md (historial…"
        );
        let mut c = catalog(&[
            (
                "a",
                Harness::Claude,
                Some("prompt de origen"),
                Some("Arreglar el login"),
            ),
            ("x", Harness::Codex, Some(first.as_str()), None),
            ("p", Harness::Pi, Some("otro"), None),
            // El título que el agente dedujo del primer prompt describe la plantilla: no vale.
            (
                "q",
                Harness::Pi,
                Some("otro más"),
                Some("Resumen del traspaso"),
            ),
        ]);
        let mut reg = Registry {
            links: vec![
                link(TOKEN, (Harness::Claude, "a"), (Harness::Codex, None), 1),
                // Pi fija el id de antemano; su origen es la de Codex (cadena).
                link("t2", (Harness::Codex, "x"), (Harness::Pi, Some("p")), 2),
                // Destino aún sin identificar: no cuenta para las marcas.
                link("t3", (Harness::Claude, "a"), (Harness::Opencode, None), 3),
                // Origen borrado: el destino se titula con el agente de origen.
                link(
                    "t4",
                    (Harness::Antigravity, "borrada"),
                    (Harness::Pi, Some("q")),
                    4,
                ),
            ],
            ..Default::default()
        };
        assert!(link_targets(&mut reg, &c));
        assert_eq!(reg.links[0].to.id.as_deref(), Some("x"));
        assert!(!link_targets(&mut reg, &c), "idempotente");
        apply(&mut c, &reg);
        let s = |id: &str| c.session(id).unwrap();
        assert_eq!(s("a").handoff.to, [Harness::Codex]);
        assert_eq!(
            (s("x").handoff.from, s("x").handoff.to.clone()),
            (Some(Harness::Claude), vec![Harness::Pi])
        );
        assert_eq!(s("x").meta.title(), "Arreglar el login");
        assert_eq!(
            s("p").meta.title(),
            "Arreglar el login",
            "el título sigue la cadena"
        );
        assert_eq!(s("q").meta.title(), "↪ sesión de Antigravity");
        // Un nombre puesto por el usuario (o con `-n`/`--name`) no se toca.
        let mut c2 = catalog(&[("q", Harness::Pi, Some("p"), None)]);
        c2.sessions[0].meta.custom_title = Some("Nombre propio".into());
        apply(&mut c2, &reg);
        assert_eq!(c2.session("q").unwrap().meta.title(), "Nombre propio");
        assert_eq!(
            c2.session("q").unwrap().handoff.from,
            Some(Harness::Antigravity)
        );
    }

    #[test]
    fn pruning_keeps_what_still_leads_somewhere() {
        let c = catalog(&[
            ("a", Harness::Claude, None, Some("t")),
            ("x", Harness::Codex, None, Some("t")),
        ]);
        let day = 86_400_000;
        let now = 40 * day;
        let mut reg = Registry {
            links: vec![
                link(
                    "vivo",
                    (Harness::Claude, "a"),
                    (Harness::Codex, Some("borrada")),
                    now,
                ),
                link(
                    "destino",
                    (Harness::Claude, "borrada"),
                    (Harness::Codex, Some("x")),
                    now,
                ),
                link(
                    "muerto",
                    (Harness::Claude, "borrada"),
                    (Harness::Codex, Some("otra")),
                    now,
                ),
                link(
                    "viejo-sin-destino",
                    (Harness::Claude, "a"),
                    (Harness::Codex, None),
                    now - 31 * day,
                ),
                link(
                    "reciente-sin-destino",
                    (Harness::Claude, "a"),
                    (Harness::Codex, None),
                    now - day,
                ),
                // Sin origen y con el destino aún sin identificar: puede existir, se espera.
                link(
                    "pendiente",
                    (Harness::Claude, "borrada"),
                    (Harness::Codex, None),
                    now - day,
                ),
                // Agente apagado: no se sabe si existe, se queda.
                link(
                    "apagado",
                    (Harness::Claude, "borrada"),
                    (Harness::Pi, Some("p")),
                    now,
                ),
            ],
            ..Default::default()
        };
        assert!(prune(&mut reg, &c, now, &[Harness::Claude, Harness::Codex]));
        let tokens: Vec<&str> = reg.links.iter().map(|l| l.token.as_str()).collect();
        assert_eq!(
            tokens,
            [
                "vivo",
                "destino",
                "reciente-sin-destino",
                "pendiente",
                "apagado"
            ]
        );
    }

    #[test]
    fn reconcile_links_by_token_prunes_and_saves() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("registro-reconciliar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let day = 86_400_000;
        let now = 40 * day;
        let first = format!(
            "Continúa una sesión empezada en Claude Code: lee /d/handoff/{TOKEN}/conversacion.md (historial…"
        );
        let c = catalog(&[
            ("a", Harness::Claude, Some("origen"), Some("t")),
            ("x", Harness::Codex, Some(first.as_str()), None),
        ]);
        let all = Harness::ALL;
        // Sin registro no se crea nada.
        assert!(!reconcile(&base, &c, now, &all).unwrap());
        assert!(!path(&base).exists());
        record(
            &base,
            link(
                TOKEN,
                (Harness::Claude, "a"),
                (Harness::Codex, None),
                now - day,
            ),
            Template::PathOnly,
        )
        .unwrap();
        record(
            &base,
            link(
                "muerto",
                (Harness::Claude, "borrada"),
                (Harness::Pi, Some("otra")),
                now,
            ),
            Template::PathOnly,
        )
        .unwrap();
        assert!(reconcile(&base, &c, now, &all).unwrap());
        let r = load(&base);
        assert_eq!(
            r.links.len(),
            1,
            "el enlace sin ninguna de las dos sesiones se poda"
        );
        assert_eq!(
            (r.links[0].token.as_str(), r.links[0].to.id.as_deref()),
            (TOKEN, Some("x"))
        );
        assert_eq!(r.last_template, Template::PathOnly);
        // Ya unido, la regla de 30 días sin destino no le afecta.
        assert!(!reconcile(&base, &c, now + 31 * day, &all).unwrap());
        assert_eq!(load(&base).links.len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
