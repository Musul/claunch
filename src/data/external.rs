//! Sesiones de Codex, opencode, Antigravity y Pi abiertas fuera de claunch.
//!
//! Solo se marcan cuando la unión proceso ↔ sesión es segura (detalle en
//! `docs/sesiones-externas.md`):
//! - el proceso es el **único** titular del lock de la sesión (Codex:
//!   `thread-writer-locks/<id>.lock`; Antigravity: `presence/<id>.lock`), o
//! - se lanzó nombrándola (`opencode -s <id>`, `agy --conversation <id>`,
//!   `pi --session-id <id>`…), salvo las formas que abren otra sesión
//!   (bifurcaciones, `--session` de otro proyecto…).
//!
//! No hay unión por carpeta y hora: con dos terminales en la misma carpeta
//! habría que adivinar, y una sesión marcada como abierta que no lo está es
//! peor que una sin marcar. Lo que abrió claunch no cuenta, porque ya lo ve
//! `live`: el proceso de cada aviso, cada `claunch run` y sus descendientes,
//! y los hijos directos de una TUI de claunch (ver [`Tracker::from_claunch`]).
//!
//! El argv de un proceso puede llevar prompts y claves: se clasifica y se
//! suelta. Nunca se guarda (la caché solo tiene lo clasificado) ni se registra.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::procs::{self, ProcDetail, RawProc};
use super::{LiveSession, MARKER_SLACK_MS, ScanConfig, SessionMeta};
use crate::harness::{Harness, Prev, antigravity};
use crate::paths;

/// Cada cuántas pasadas (de 1,5 s) se vuelve a leer un proceso que lo
/// necesita: Pi (su carpeta decide la sesión) o uno que no se dejó leer.
const REREAD_PASSES: u64 = 4;
/// Vida de un titular de lock en caché (Windows: preguntarlo cuesta 15-30 ms):
/// cubre que se suelte y se retome entre dos pasadas sin que se note en el
/// conjunto de procesos.
const HOLDER_TTL: Duration = Duration::from_secs(15);
/// Lo mismo cuando el titular es una terminal del agente, la que da la marca
/// (unas 4 pasadas): el lock puede pasar a otro proceso que ya existía (VS
/// Code, la aplicación) y, hasta que se pregunte otra vez, la sesión seguiría
/// saliendo como abierta en esa terminal.
const MARKED_TTL: Duration = Duration::from_secs(6);
/// Tope al subir por los padres de un proceso.
const MAX_DEPTH: usize = 64;

/// Para qué sirve un proceso de un agente, según su argv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Una sesión en una terminal.
    Interactive,
    /// Un encargo sin interfaz (`codex exec`, `agy -p`, `pi -p`…).
    Batch,
    /// Servicios, envoltorios y órdenes de mantenimiento.
    Helper,
}

/// Qué sesión nombra el argv al arrancar. Dice con cuál empezó: si el
/// usuario cambia de sesión dentro, el argv no se entera (los locks, sí).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// Sesión nueva.
    New,
    Id(String),
    /// Por nombre (`codex resume <nombre>`).
    Name(String),
    /// Por la ruta de su archivo (`pi --session <ruta>`).
    File(PathBuf),
    /// Id completo o prefijo (`pi --session <id>`).
    Prefix(String),
    /// Bifurca otra sesión; `new` es el id de la nueva si el argv lo fija.
    Fork {
        new: Option<String>,
    },
    /// La última, un selector o algo que no nombra ninguna.
    Other,
}

/// Estado entre pasadas (caché de procesos y de titulares de locks).
#[derive(Debug, Default)]
pub struct Tracker {
    pass: u64,
    /// Procesos ya leídos, por pid (con su identidad). Solo lo clasificado:
    /// nunca el argv.
    seen: HashMap<u32, Seen>,
    /// Último titular conocido de cada lock bloqueado (solo Windows).
    held: HashMap<PathBuf, Held>,
    /// Procesos de cada agente en la pasada anterior: si cambian, se vuelve a
    /// preguntar por los titulares.
    groups: HashMap<Harness, Vec<(u32, String)>>,
    /// Procesos de claunch ya leídos (`procStart` y si son un `claunch run`).
    /// De su argv solo se guarda eso.
    claunch: HashMap<u32, (String, bool)>,
    /// Linux: agente que dice el nombre de `/proc/<pid>/exe` de los procesos
    /// cuyo `comm` no lo dice (lanzados por un enlace con otro nombre), con su
    /// `procStart`. Se lee una vez por proceso.
    exes: HashMap<u32, (String, Option<Harness>)>,
}

#[derive(Debug)]
struct Seen {
    proc_start: String,
    /// `None`: no es una sesión de ese agente, o no se pudo leer.
    class: Option<Class>,
    /// Se pudo leer (si no, se reintenta pasado un rato).
    read: bool,
    pass: u64,
}

/// Lo que se guarda de un proceso leído.
#[derive(Debug)]
struct Class {
    role: Role,
    target: Target,
    /// Codex app-server conserva locks de los hilos que tiene cargados; estos
    /// identifican hilos abiertos, aunque no cuál está seleccionado en la TUI.
    codex_app_server: bool,
    /// Carpeta que da el argv (`codex -C`, `opencode <carpeta>`).
    dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
    tty: Option<bool>,
}

#[derive(Debug)]
struct Held {
    harness: Harness,
    /// Único titular (`pid`, `procStart`), o `None` si no se supo.
    owner: Option<(u32, String)>,
    at: Instant,
}

/// Lo que se necesita del sistema; las pruebas lo simulan.
trait Os {
    fn list(&self) -> Vec<RawProc>;
    fn inspect(&self, p: &RawProc) -> Option<ProcDetail>;
    /// Solo el ejecutable, sin leer el argv.
    fn exe(&self, p: &RawProc) -> Option<PathBuf>;
    fn locked(&self, file: &Path) -> Option<bool>;
    fn holders(&self, file: &Path) -> Vec<u32>;
    /// Reglas de Windows (nombres `.exe`, Pi por su argv) o de Linux.
    fn windows(&self) -> bool {
        cfg!(windows)
    }
}

struct System;

impl Os for System {
    fn list(&self) -> Vec<RawProc> {
        procs::list()
    }

    fn inspect(&self, p: &RawProc) -> Option<ProcDetail> {
        procs::inspect(p)
    }

    fn exe(&self, p: &RawProc) -> Option<PathBuf> {
        procs::exe(p)
    }

    fn locked(&self, file: &Path) -> Option<bool> {
        procs::locked(file)
    }

    fn holders(&self, file: &Path) -> Vec<u32> {
        procs::holders(file)
    }
}

/// Una sesión unida a su proceso en esta pasada.
type Union<'m, 'p> = (Harness, &'m SessionMeta, &'p RawProc);

impl Tracker {
    /// Añade a `live` (con `external = true`) las sesiones abiertas fuera de
    /// claunch cuya unión es segura. `own` son los procesos de los avisos de
    /// claunch (`pid`, `procStart`): ni ellos ni sus descendientes cuentan. No
    /// toca las sesiones que ya estén en `live`.
    pub fn scan(
        &mut self,
        cfg: &ScanConfig,
        metas: &HashMap<Harness, Prev>,
        own: &[(u32, Option<String>)],
        live: &mut HashMap<String, LiveSession>,
    ) {
        self.scan_with(&System, cfg, metas, own, live, Instant::now());
    }

    fn scan_with(
        &mut self,
        os: &impl Os,
        cfg: &ScanConfig,
        metas: &HashMap<Harness, Prev>,
        own: &[(u32, Option<String>)],
        live: &mut HashMap<String, LiveSession>,
        now: Instant,
    ) {
        self.pass += 1;
        let windows = os.windows();
        let visible = Visible::new(cfg, metas, windows);
        if visible.is_empty() {
            // Sin sesiones que unir no se mira el sistema (solo Claude, o
            // nada indexado todavía).
            *self = Tracker {
                pass: self.pass,
                ..Default::default()
            };
            return;
        }
        let procs = os.list();
        let by_pid: HashMap<u32, &RawProc> = procs.iter().map(|p| (p.pid, p)).collect();
        if !windows {
            self.read_exes(os, &procs);
        }
        let named: Vec<(&RawProc, Harness)> = procs
            .iter()
            .filter_map(|p| Some((p, self.kind(p, windows).filter(|h| visible.has(*h))?)))
            .collect();
        self.forget(&named);
        let me = std::process::id();
        if !named.is_empty() {
            self.read_claunch(os, &procs, me, windows);
        }
        let cands: HashMap<u32, (&RawProc, Harness)> = named
            .into_iter()
            .filter(|(p, _)| !self.from_claunch(p, &by_pid, own, me, windows))
            .map(|(p, h)| (p.pid, (p, h)))
            .collect();
        for &(p, h) in cands.values() {
            self.read(os, p, h);
        }

        let mut found: Vec<Union<'_, '_>> = Vec::new();
        if let Some(home) = cfg
            .home(Harness::Codex)
            .filter(|_| visible.has(Harness::Codex))
        {
            self.codex(
                os,
                &home.join("thread-writer-locks"),
                &visible,
                &by_pid,
                &cands,
                now,
                &mut found,
            );
        }
        if let Some(home) = cfg
            .home(Harness::Antigravity)
            .filter(|_| visible.has(Harness::Antigravity))
        {
            let dirs: Vec<PathBuf> = antigravity::DATA_DIRS
                .iter()
                .map(|d| home.join(d).join("presence"))
                .collect();
            self.antigravity(
                os, &dirs, &visible, &by_pid, &cands, windows, now, &mut found,
            );
        }
        self.opencode(&visible, &cands, &mut found);
        self.pi(&visible, &cands, &mut found);

        // Del proceso más antiguo al más nuevo: si dos nombran la misma sesión,
        // se queda el primero (está abierta igual).
        found.sort_by_key(|(_, _, p)| (p.started_ms, p.pid));
        for (h, meta, p) in found {
            // Ya abierta por claunch, por Claude o por otro proceso de esta pasada.
            if live.contains_key(&meta.id) {
                continue;
            }
            // Como con los avisos: un «trabajando» anterior al arranque es de
            // un proceso que murió a medias.
            let busy = meta.busy && meta.mtime_ms >= p.started_ms - MARKER_SLACK_MS;
            live.insert(
                meta.id.clone(),
                LiveSession {
                    harness: h,
                    pid: p.pid,
                    session_id: meta.id.clone(),
                    cwd: meta.cwd.clone().unwrap_or_default(),
                    entrypoint: "cli".into(),
                    status: if busy { "busy" } else { "idle" }.into(),
                    started_ms: p.started_ms,
                    external: true,
                    ..Default::default()
                },
            );
        }
    }

    /// Olvida los procesos que ya no están y, si cambió el conjunto de
    /// procesos de un agente, los titulares de sus locks.
    fn forget(&mut self, named: &[(&RawProc, Harness)]) {
        let alive: HashMap<u32, &str> = named
            .iter()
            .map(|(p, _)| (p.pid, p.proc_start.as_str()))
            .collect();
        self.seen
            .retain(|pid, s| alive.get(pid) == Some(&s.proc_start.as_str()));
        let mut groups: HashMap<Harness, Vec<(u32, String)>> = HashMap::new();
        for (p, h) in named {
            groups
                .entry(*h)
                .or_default()
                .push((p.pid, p.proc_start.clone()));
        }
        groups.values_mut().for_each(|g| g.sort());
        let changed: Vec<Harness> = Harness::ALL
            .into_iter()
            .filter(|h| groups.get(h) != self.groups.get(h))
            .collect();
        self.held.retain(|_, c| !changed.contains(&c.harness));
        self.groups = groups;
    }

    /// Linux: lee `/proc/<pid>/exe` de los procesos nuevos cuyo `comm` no dice
    /// el agente. `comm` es el nombre con el que se invocó: un enlace `oc ->
    /// opencode` se llama `oc`, pero su ejecutable sigue siendo opencode.
    fn read_exes(&mut self, os: &impl Os, procs: &[RawProc]) {
        let alive: HashMap<u32, &str> = procs
            .iter()
            .map(|p| (p.pid, p.proc_start.as_str()))
            .collect();
        self.exes
            .retain(|pid, (start, _)| alive.get(pid) == Some(&start.as_str()));
        for p in procs {
            if candidate(&p.name, false).is_some() || self.exes.contains_key(&p.pid) {
                continue;
            }
            let exe = os.exe(p);
            let h = exe
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .and_then(|n| candidate(n, false));
            self.exes.insert(p.pid, (p.proc_start.clone(), h));
        }
    }

    /// Agente al que puede pertenecer un proceso, sin abrirlo: por su nombre
    /// y, en Linux, también por lo leído en [`Tracker::read_exes`].
    fn kind(&self, p: &RawProc, windows: bool) -> Option<Harness> {
        candidate(&p.name, windows).or_else(|| {
            if windows {
                return None;
            }
            self.exes
                .get(&p.pid)
                .filter(|(start, _)| *start == p.proc_start)
                .and_then(|(_, h)| *h)
        })
    }

    /// Lee el argv de los procesos de claunch nuevos para saber cuáles son un
    /// `claunch run` (solo se guarda eso). Uno que no se deja leer se
    /// reintenta en la pasada siguiente.
    fn read_claunch(&mut self, os: &impl Os, procs: &[RawProc], me: u32, windows: bool) {
        let ours: HashMap<u32, &RawProc> = procs
            .iter()
            .filter(|p| p.pid != me && is_claunch(&p.name, windows))
            .map(|p| (p.pid, p))
            .collect();
        self.claunch
            .retain(|pid, (start, _)| ours.get(pid).is_some_and(|p| p.proc_start == *start));
        for (pid, p) in ours {
            if self.claunch.contains_key(&pid) {
                continue;
            }
            if let Some(d) = os.inspect(p) {
                self.claunch.insert(
                    pid,
                    (
                        p.proc_start.clone(),
                        d.argv.get(1).is_some_and(|a| a == "run"),
                    ),
                );
            }
        }
    }

    /// `Some(run)` si `p` es un proceso de claunch: un `claunch run` (`true`)
    /// o una TUI, esta u otra (`false`). El que no se pudo leer cuenta como
    /// `claunch run`, que es lo prudente.
    fn claunch_run(&self, p: &RawProc, me: u32, windows: bool) -> Option<bool> {
        if p.pid == me {
            return Some(false);
        }
        if !is_claunch(&p.name, windows) {
            return None;
        }
        Some(
            self.claunch
                .get(&p.pid)
                .filter(|(start, _)| *start == p.proc_start)
                .is_none_or(|(_, run)| *run),
        )
    }

    /// `true` si `p` lo abrió claunch (y ya lo ve `live`, o lo verá en cuanto
    /// publique su aviso):
    /// - el proceso de un aviso y sus descendientes;
    /// - los descendientes de un `claunch run`, que publica su aviso después de
    ///   arrancar el agente: sin esto, en ese hueco saldría como externo;
    /// - los hijos directos de una TUI de claunch, esta u otra: el agente de
    ///   «Esta terminal» antes de su aviso, o las consultas de límites.
    ///
    /// De una TUI no se sube más arriba ni se excluyen sus nietos: las
    /// ventanas que abre (una consola, un emulador de terminal) son hijas
    /// suyas y, con la shell que se queda abierta al salir del agente, en
    /// ellas se abren a mano sesiones que sí son externas.
    fn from_claunch(
        &self,
        p: &RawProc,
        by_pid: &HashMap<u32, &RawProc>,
        own: &[(u32, Option<String>)],
        me: u32,
        windows: bool,
    ) -> bool {
        let mut cur = p;
        for depth in 0..MAX_DEPTH {
            if own.iter().any(|(pid, start)| {
                *pid == cur.pid && start.as_ref().is_none_or(|s| *s == cur.proc_start)
            }) {
                return true;
            }
            if let Some(run) = self.claunch_run(cur, me, windows) {
                return run || depth <= 1;
            }
            let Some(&parent) = by_pid.get(&cur.ppid) else {
                return false;
            };
            // Un «padre» nacido después que el hijo es otro proceso con el pid
            // reciclado: la familia acaba aquí.
            if parent.pid == cur.pid || parent.started_ms > cur.started_ms {
                return false;
            }
            cur = parent;
        }
        false
    }

    /// Lee y clasifica un proceso si no está en caché o toca releerlo.
    fn read(&mut self, os: &impl Os, p: &RawProc, h: Harness) {
        let fresh = self
            .seen
            .get(&p.pid)
            .filter(|s| s.proc_start == p.proc_start)
            .is_some_and(|s| {
                // El argv no cambia; la carpeta, sí (y una sesión de Pi la necesita).
                let reread = !s.read
                    || (h == Harness::Pi
                        && s.class
                            .as_ref()
                            .is_some_and(|c| c.role == Role::Interactive));
                !reread || self.pass - s.pass < REREAD_PASSES
            });
        if fresh {
            return;
        }
        let detail = os.inspect(p);
        let class = detail.as_ref().and_then(|d| {
            let (role, target, dir) = classify(h, &p.name, d.exe.as_deref(), &d.argv)?;
            Some(Class {
                role,
                target,
                codex_app_server: h == Harness::Codex
                    && d.argv.get(1).is_some_and(|arg| arg == "app-server"),
                dir,
                cwd: d.cwd.clone(),
                tty: d.tty,
            })
        });
        // `detail` (con el argv) se suelta aquí.
        self.seen.insert(
            p.pid,
            Seen {
                proc_start: p.proc_start.clone(),
                class,
                read: detail.is_some(),
                pass: self.pass,
            },
        );
    }

    fn class(&self, p: &RawProc) -> Option<&Class> {
        self.seen
            .get(&p.pid)
            .filter(|s| s.proc_start == p.proc_start)?
            .class
            .as_ref()
    }

    /// Lo clasificado de un proceso que abre una sesión en una terminal.
    fn interactive(&self, p: &RawProc) -> Option<&Class> {
        // Un TUI sin terminal en la entrada o la salida no es una sesión que se use.
        self.class(p)
            .filter(|c| c.role == Role::Interactive && c.tty != Some(false))
    }

    /// Codex: el lock vincula el proceso a un hilo. Un CLI interactivo identifica
    /// una conversación abierta; un app-server puede conservar varias cargadas,
    /// así que se marcan como abiertas/en reposo sin afirmar cuál está elegida.
    #[allow(clippy::too_many_arguments)]
    fn codex<'m, 'p>(
        &mut self,
        os: &impl Os,
        dir: &Path,
        visible: &Visible<'m>,
        by_pid: &HashMap<u32, &'p RawProc>,
        cands: &HashMap<u32, (&'p RawProc, Harness)>,
        now: Instant,
        found: &mut Vec<Union<'m, 'p>>,
    ) {
        // Solo los hilos visibles: los subagentes (ocultos) no se muestran como
        // chats del usuario.
        let locks = self.locks(
            os,
            Harness::Codex,
            &[dir.to_path_buf()],
            visible,
            false,
            by_pid,
            now,
        );
        for lock in locks {
            let (Some(meta), Some(pid)) = (lock.meta, lock.holder) else {
                continue;
            };
            if let Some(&(p, Harness::Codex)) = cands.get(&pid) {
                let class = self.class(p);
                if self.interactive(p).is_some() || class.is_some_and(|c| c.codex_app_server) {
                    found.push((Harness::Codex, meta, p));
                }
            }
        }
    }

    /// Antigravity: el único titular de `presence/<id>.lock` es un `agy`
    /// interactivo; si no, `--conversation <id>` mientras nadie más tenga
    /// esa conversación ni este proceso tenga otra.
    #[allow(clippy::too_many_arguments)]
    fn antigravity<'m, 'p>(
        &mut self,
        os: &impl Os,
        dirs: &[PathBuf],
        visible: &Visible<'m>,
        by_pid: &HashMap<u32, &'p RawProc>,
        cands: &HashMap<u32, (&'p RawProc, Harness)>,
        windows: bool,
        now: Instant,
        found: &mut Vec<Union<'m, 'p>>,
    ) {
        // También las conversaciones que no se listan: cómo usa `agy` sus
        // presencias no se ha visto en vivo, y una que tenga el proceso (aunque
        // sea nueva y aún sin indexar) basta para dudar.
        let locks = self.locks(os, Harness::Antigravity, dirs, visible, true, by_pid, now);
        // Un `agy` cuyo padre es otro `agy` es su actualizador o un auxiliar.
        let ok = |p: &RawProc| {
            self.interactive(p).is_some()
                && !child_of(p, by_pid, |q| {
                    self.kind(q, windows) == Some(Harness::Antigravity)
                })
        };
        for (meta, pid) in single_holders(&locks) {
            if let Some(&(p, Harness::Antigravity)) = cands.get(&pid)
                && ok(p)
            {
                found.push((Harness::Antigravity, meta, p));
            }
        }
        let holding: Vec<u32> = locks.iter().filter_map(|l| l.holder).collect();
        for &(p, h) in cands.values() {
            if h != Harness::Antigravity || holding.contains(&p.pid) || !ok(p) {
                continue;
            }
            let Some(Class {
                target: Target::Id(id),
                ..
            }) = self.class(p)
            else {
                continue;
            };
            let [meta] = visible.get(Harness::Antigravity, id) else {
                continue;
            };
            // Bloqueada por otro, o por alguien que no se sabe: no es de este.
            if locks.iter().any(|l| l.id == meta.id) {
                continue;
            }
            found.push((Harness::Antigravity, meta, p));
        }
    }

    /// opencode: TUI o `mini` con `-s <id>` (sin `--fork`) de una sesión del
    /// índice local. Con reserva: la TUI puede tener otras pestañas.
    fn opencode<'m, 'p>(
        &self,
        visible: &Visible<'m>,
        cands: &HashMap<u32, (&'p RawProc, Harness)>,
        found: &mut Vec<Union<'m, 'p>>,
    ) {
        for &(p, h) in cands.values() {
            if h != Harness::Opencode {
                continue;
            }
            let Some(c) = self.interactive(p) else {
                continue;
            };
            let Target::Id(id) = &c.target else { continue };
            let [meta] = visible.get(Harness::Opencode, id) else {
                continue;
            };
            if let Some(dir) = &c.dir {
                let dir = if dir.is_absolute() {
                    Some(dir.clone())
                } else {
                    c.cwd.as_ref().map(|cwd| cwd.join(dir))
                };
                // Si el posicional no es una carpeta, es un subcomando que claunch no conoce.
                if !dir.is_some_and(|d| d.is_dir()) {
                    continue;
                }
            }
            found.push((Harness::Opencode, meta, p));
        }
    }

    /// Pi (solo Windows: en Linux reescribe su argv). Resuelve la sesión en el
    /// proyecto de su carpeta, así que la unión exige que case también ella.
    fn pi<'m, 'p>(
        &self,
        visible: &Visible<'m>,
        cands: &HashMap<u32, (&'p RawProc, Harness)>,
        found: &mut Vec<Union<'m, 'p>>,
    ) {
        for &(p, h) in cands.values() {
            if h != Harness::Pi {
                continue;
            }
            let Some(c) = self.interactive(p) else {
                continue;
            };
            // Un proceso elevado no deja leer su carpeta: sin ella no se sabe el proyecto.
            let Some(cwd) = c.cwd.as_deref() else {
                continue;
            };
            let project = paths::key(cwd);
            let here = |m: &SessionMeta| {
                m.cwd
                    .as_deref()
                    .is_some_and(|d| paths::key(Path::new(d)) == project)
            };
            let meta = match &c.target {
                // Con ese id en otro proyecto, Pi crea otra sesión con el mismo id.
                Target::Id(id) | Target::Fork { new: Some(id) } => single(
                    visible
                        .get(Harness::Pi, id)
                        .iter()
                        .copied()
                        .filter(|m| here(m)),
                ),
                Target::File(f) => {
                    let file = paths::key(&cwd.join(f));
                    single(
                        visible
                            .all(Harness::Pi)
                            .filter(|m| paths::key(&m.file) == file),
                    )
                }
                // Pi busca en el proyecto el id exacto y, si no, el primer
                // prefijo; si solo lo encuentra en otro proyecto, bifurca. Aquí
                // se exige que en el proyecto solo haya una.
                Target::Prefix(x) => {
                    let mine: Vec<&SessionMeta> = visible
                        .all(Harness::Pi)
                        .filter(|m| here(m) && m.id.starts_with(x.as_str()))
                        .collect();
                    mine.iter()
                        .copied()
                        .find(|m| m.id == *x)
                        .or_else(|| single(mine.iter().copied()))
                }
                _ => None,
            };
            if let Some(meta) = meta {
                found.push((Harness::Pi, meta, p));
            }
        }
    }

    /// Locks `<id>.lock` bloqueados del agente, con su único titular si se
    /// sabe: los de sesiones visibles y, con `hidden`, también los demás.
    /// `locked` es barato y se mira en cada pasada; `holders` cuesta (15-30 ms
    /// en Windows) y se guarda.
    #[allow(clippy::too_many_arguments)]
    fn locks<'m>(
        &mut self,
        os: &impl Os,
        h: Harness,
        dirs: &[PathBuf],
        visible: &Visible<'m>,
        hidden: bool,
        by_pid: &HashMap<u32, &RawProc>,
        now: Instant,
    ) -> Vec<Lock<'m>> {
        let mut out = Vec::new();
        let mut seen: Vec<PathBuf> = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                let path = e.path();
                let Some(id) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".lock"))
                else {
                    continue;
                };
                let meta = match visible.get(h, id) {
                    [meta] => Some(*meta),
                    // Un id repetido no dice qué sesión es.
                    [_, _, ..] => continue,
                    // Sin sesión visible (un subagente, un huérfano o una recién creada).
                    [] if hidden => None,
                    [] => continue,
                };
                if os.locked(&path) == Some(true) {
                    let holder = self.holder(os, h, &path, by_pid, now);
                    out.push(Lock {
                        id: id.to_string(),
                        meta,
                        holder,
                    });
                    seen.push(path);
                }
            }
        }
        // Lo de los locks sueltos o borrados ya no sirve.
        self.held
            .retain(|path, c| c.harness != h || seen.contains(path));
        out
    }

    /// Único titular del lock, de la caché o preguntándolo. En Windows es el
    /// único proceso que tiene abierto el archivo; en Linux, el único que
    /// figura en `/proc/locks`. Allí preguntar es otra lectura de
    /// `/proc/locks`, como `locked`, y no se guarda.
    fn holder(
        &mut self,
        os: &impl Os,
        h: Harness,
        path: &Path,
        by_pid: &HashMap<u32, &RawProc>,
        now: Instant,
    ) -> Option<u32> {
        let cache = os.windows();
        if cache && let Some(c) = self.held.get(path) {
            // `None`: el titular ya no vive (o su pid es de otro proceso).
            let owner = match &c.owner {
                Some((pid, start)) => by_pid
                    .get(pid)
                    .filter(|p| p.proc_start == *start)
                    .map(|p| Some(*p)),
                None => Some(None),
            };
            if let Some(owner) = owner {
                let ttl = if owner.is_some_and(|p| self.interactive(p).is_some()) {
                    MARKED_TTL
                } else {
                    HOLDER_TTL
                };
                if now.saturating_duration_since(c.at) < ttl {
                    return owner.map(|p| p.pid);
                }
            }
        }
        self.held.remove(path);
        // Esta TUI no cuenta: es la que pregunta.
        let me = std::process::id();
        let pids: Vec<u32> = os
            .holders(path)
            .into_iter()
            .filter(|pid| *pid != me)
            .collect();
        let owner = match pids.as_slice() {
            // Codex abre un momento los locks de otros hilos al limpiar y al
            // publicar: con dos o más se pregunta otra vez en la pasada siguiente.
            [_, _, ..] => return None,
            // Recién nacido o ya muerto: tampoco se guarda.
            [pid] => Some(*by_pid.get(pid)?),
            [] => None,
        };
        let pid = owner.map(|p| p.pid);
        if cache {
            self.held.insert(
                path.to_path_buf(),
                Held {
                    harness: h,
                    owner: owner.map(|p| (p.pid, p.proc_start.clone())),
                    at: now,
                },
            );
        }
        pid
    }
}

/// Un lock bloqueado.
struct Lock<'m> {
    id: String,
    /// La sesión visible de ese id, si la hay.
    meta: Option<&'m SessionMeta>,
    /// Su único titular, si se sabe.
    holder: Option<u32>,
}

/// Las sesiones visibles cuyo titular no tiene ningún otro de los locks: un
/// proceso con dos sesiones bloqueadas no dice cuál mira el usuario.
fn single_holders<'m>(locks: &[Lock<'m>]) -> Vec<(&'m SessionMeta, u32)> {
    let mut count: HashMap<u32, usize> = HashMap::new();
    for pid in locks.iter().filter_map(|l| l.holder) {
        *count.entry(pid).or_default() += 1;
    }
    locks
        .iter()
        .filter_map(|l| Some((l.meta?, l.holder.filter(|pid| count[pid] == 1)?)))
        .collect()
}

/// El único elemento, si solo hay uno.
fn single<T>(mut it: impl Iterator<Item = T>) -> Option<T> {
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

/// Sesiones listadas en claunch de los agentes que se pueden detectar aquí, por id.
struct Visible<'m> {
    by: HashMap<Harness, HashMap<&'m str, Vec<&'m SessionMeta>>>,
}

impl<'m> Visible<'m> {
    fn new(cfg: &ScanConfig, metas: &'m HashMap<Harness, Prev>, windows: bool) -> Visible<'m> {
        let mut by: HashMap<Harness, HashMap<&str, Vec<&SessionMeta>>> = HashMap::new();
        for (h, prev) in metas {
            if !detectable(*h, windows) || cfg.home(*h).is_none() {
                continue;
            }
            // Las mismas que lista el catálogo (`Catalog::build`).
            for m in prev
                .values()
                .filter(|m| m.has_messages && !m.hidden && m.cwd.is_some())
            {
                by.entry(*h)
                    .or_default()
                    .entry(m.id.as_str())
                    .or_default()
                    .push(m);
            }
        }
        Visible { by }
    }

    fn is_empty(&self) -> bool {
        self.by.is_empty()
    }

    fn has(&self, h: Harness) -> bool {
        self.by.contains_key(&h)
    }

    fn get(&self, h: Harness, id: &str) -> &[&'m SessionMeta] {
        self.by
            .get(&h)
            .and_then(|m| m.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn all(&self, h: Harness) -> impl Iterator<Item = &'m SessionMeta> + '_ {
        self.by
            .get(&h)
            .into_iter()
            .flat_map(|m| m.values().flatten().copied())
    }
}

/// Agentes cuyas sesiones externas se pueden unir en esta plataforma. Claude
/// publica las suyas; Pi en Linux reescribe su argv (`process.title`) y no
/// queda nada que lo una a su sesión.
fn detectable(h: Harness, windows: bool) -> bool {
    match h {
        Harness::Claude => false,
        Harness::Pi => windows,
        Harness::Codex | Harness::Opencode | Harness::Antigravity => true,
    }
}

/// Agente al que puede pertenecer un proceso por su nombre, sin abrirlo.
fn candidate(name: &str, windows: bool) -> Option<Harness> {
    if windows {
        // `OpenCode.exe` es la aplicación de escritorio (Electron): se descarta
        // sin abrirla, como `opencode-cli.exe` y `opencode-pty.exe` (su servicio).
        if name == "OpenCode.exe" {
            return None;
        }
        return match name.to_ascii_lowercase().as_str() {
            "codex.exe" => Some(Harness::Codex),
            "opencode.exe" => Some(Harness::Opencode),
            "agy.exe" => Some(Harness::Antigravity),
            // Pi es `node <…>/cli.js`: se sabe al leer su argv.
            "node.exe" => Some(Harness::Pi),
            _ => None,
        };
    }
    match name {
        "codex" => Some(Harness::Codex),
        "agy" => Some(Harness::Antigravity),
        // `comm` es el nombre con el que se invocó (`opencode`, `opencode2`,
        // `opencode.exe`…); `opencode-cli` y `opencode-pty` son su servicio.
        n if n.starts_with("opencode") && !n.starts_with("opencode-") => Some(Harness::Opencode),
        _ => None,
    }
}

fn is_claunch(name: &str, windows: bool) -> bool {
    if windows {
        name.eq_ignore_ascii_case("claunch.exe")
    } else {
        name == "claunch"
    }
}

/// El padre de `p` (si nació antes que él) cumple `is`.
fn child_of(p: &RawProc, by_pid: &HashMap<u32, &RawProc>, is: impl Fn(&RawProc) -> bool) -> bool {
    by_pid
        .get(&p.ppid)
        .is_some_and(|q| q.pid != p.pid && q.started_ms <= p.started_ms && is(q))
}

// ---------------------------------------------------------------- argv

/// Rol, sesión nombrada y carpeta explícita de un proceso del agente `h`
/// según su argv. `None`: no es de ese agente o su argv no se entiende sin
/// dudas (y entonces no se une).
fn classify(
    h: Harness,
    name: &str,
    exe: Option<&Path>,
    argv: &[String],
) -> Option<(Role, Target, Option<PathBuf>)> {
    let args = argv.get(1..)?;
    match h {
        // Publica sus sesiones él mismo (`live::scan`).
        Harness::Claude => None,
        // Su envoltorio de npm (`node …/codex.js`) no llega aquí: por el nombre
        // es candidato de Pi (que lo descarta) y la sesión es de su hijo `codex`.
        Harness::Codex => codex(args),
        Harness::Opencode => opencode(args),
        Harness::Antigravity => agy(args),
        Harness::Pi => pi(name, exe, args),
    }
}

/// El proceso es `node` (por su nombre o por su ejecutable).
fn is_node(name: &str, exe: Option<&Path>) -> bool {
    let node = |n: &str| {
        let n = n.to_ascii_lowercase();
        n == "node" || n == "node.exe"
    };
    node(name)
        || exe
            .and_then(|e| e.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(node)
}

/// Script que ejecuta node (su primer argumento que no es una opción), con
/// su posición y la ruta con `/`, sin barras repetidas y en minúsculas (el
/// shim de npm deja `npm\\node_modules`).
fn node_script(args: &[String]) -> Option<(usize, String)> {
    let at = args.iter().position(|a| !a.starts_with('-'))?;
    let mut s = args[at].replace('\\', "/").to_ascii_lowercase();
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    Some((at, s))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// Palabra en minúsculas con guiones, como los subcomandos.
fn is_word(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Opciones y posicionales de un argv.
struct Args<'a> {
    opts: Vec<(&'a str, Option<&'a str>)>,
    pos: Vec<&'a str>,
    /// Posicionales antes de `--`: los de después nunca son subcomandos.
    before_dashes: usize,
}

impl<'a> Args<'a> {
    /// Al estilo de clap y yargs: `--opción=valor`, `--opción valor`, `-xvalor`,
    /// `-x valor`. `values` son las opciones con valor; `multi`, las que se
    /// comen todos los valores que las siguen.
    fn parse(args: &'a [String], values: &[&str], multi: &[&str]) -> Args<'a> {
        let mut out = Args {
            opts: Vec::new(),
            pos: Vec::new(),
            before_dashes: usize::MAX,
        };
        let mut it = args.iter().map(String::as_str).peekable();
        while let Some(a) = it.next() {
            if a == "--" {
                out.before_dashes = out.pos.len();
                out.pos.extend(it.by_ref());
                break;
            }
            if !a.starts_with('-') || a == "-" {
                out.pos.push(a);
                continue;
            }
            let (name, inline) = if a.starts_with("--") {
                match a.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (a, None),
                }
            } else {
                match a.char_indices().nth(2) {
                    Some((i, _)) if values.contains(&&a[..i]) => {
                        (&a[..i], Some(a[i..].strip_prefix('=').unwrap_or(&a[i..])))
                    }
                    _ => (a, None),
                }
            };
            let value = if inline.is_some() {
                inline
            } else if multi.contains(&name) {
                let mut last = None;
                while let Some(v) = it.next_if(|v| !v.starts_with('-')) {
                    last = Some(v);
                }
                last
            } else if values.contains(&name) {
                it.next()
            } else {
                None
            };
            out.opts.push((name, value));
        }
        out
    }

    /// Al estilo del paquete `flag` de Go (`agy`): `-x` o `--x`, con el valor
    /// tras `=` o en el argumento siguiente si la opción lo lleva. Las
    /// opciones acaban en el primer posicional; lo que sigue es del
    /// subcomando. Los nombres se guardan sin guiones.
    fn parse_go(args: &'a [String], values: &[&str]) -> Args<'a> {
        let mut out = Args {
            opts: Vec::new(),
            pos: Vec::new(),
            before_dashes: usize::MAX,
        };
        let mut it = args.iter().map(String::as_str);
        while let Some(a) = it.next() {
            if a == "--" {
                out.before_dashes = 0;
                out.pos.extend(it);
                break;
            }
            let Some(flag) = a
                .strip_prefix("--")
                .or_else(|| a.strip_prefix('-'))
                .filter(|f| !f.is_empty() && !f.starts_with('-'))
            else {
                out.pos.push(a);
                out.pos.extend(it);
                break;
            };
            let (name, inline) = match flag.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (flag, None),
            };
            let value = if inline.is_some() {
                inline
            } else if values.contains(&name) {
                it.next()
            } else {
                None
            };
            out.opts.push((name, value));
        }
        out
    }

    fn has(&self, names: &[&str]) -> bool {
        self.opts.iter().any(|(n, _)| names.contains(n))
    }

    /// Valor de la última aparición de la opción.
    fn value(&self, names: &[&str]) -> Option<&'a str> {
        self.opts
            .iter()
            .rev()
            .find(|(n, _)| names.contains(n))
            .and_then(|(_, v)| *v)
    }

    /// El subcomando: el primer posicional, si va antes de `--`.
    fn command(&self) -> Option<&'a str> {
        if self.before_dashes == 0 {
            None
        } else {
            self.pos.first().copied()
        }
    }
}

/// Opciones de `codex` que llevan valor (`--help` de la 0.167).
const CODEX_VALUES: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "--remote",
    "--remote-auth-token-env",
    "-m",
    "--model",
    "--local-provider",
    "-p",
    "--profile",
    "-s",
    "--sandbox",
    "-C",
    "--cd",
    "--add-dir",
    "-a",
    "--ask-for-approval",
];
/// `-i/--image <FILE>...` se come todos los valores que la siguen.
const CODEX_MULTI: &[&str] = &["-i", "--image"];

fn codex(args: &[String]) -> Option<(Role, Target, Option<PathBuf>)> {
    let a = Args::parse(args, CODEX_VALUES, CODEX_MULTI);
    if a.has(&["-h", "--help", "-V", "--version"]) {
        return Some((Role::Helper, Target::Other, None));
    }
    let dir = a.value(&["-C", "--cd"]).map(PathBuf::from);
    let (role, target) = match a.command() {
        None => (Role::Interactive, Target::New),
        Some("resume") => {
            let target = match a.pos.get(1) {
                _ if a.has(&["--last"]) => Target::Other,
                // Codex lo toma por UUID si se puede leer como tal; si no, por nombre.
                Some(x) if is_uuid(x) => Target::Id(x.to_ascii_lowercase()),
                Some(x) => Target::Name(x.to_string()),
                None => Target::Other,
            };
            (Role::Interactive, target)
        }
        Some("fork") => (Role::Interactive, Target::Fork { new: None }),
        Some("exec" | "e" | "review") => (Role::Batch, Target::Other),
        // Una palabra suelta es un subcomando (`app-server`, `mcp`, `agents`,
        // que es multisesión, y los de versiones nuevas). Un prompt de una
        // sola palabra se confunde con uno y su sesión no se marca: mejor eso
        // que marcar un servicio.
        Some(w) if is_word(w) => (Role::Helper, Target::Other),
        // Cualquier otro posicional es el prompt de una sesión nueva.
        Some(_) => (Role::Interactive, Target::New),
    };
    Some((role, target, dir))
}

/// Opciones de `opencode` (TUI y `mini`) que llevan valor (`--help` de la 2.2.5).
const OPENCODE_VALUES: &[&str] = &[
    "-s",
    "--session",
    "--server",
    "--prompt",
    "--log-level",
    "-m",
    "--model",
    "--agent",
    "--replay-limit",
];
/// Subcomandos de `opencode` sin sesión interactiva, salvo `run` (`--help` de la 2.2.5).
const OPENCODE_HELPERS: &[&str] = &[
    "serve",
    "acp",
    "api",
    "session",
    "service",
    "debug",
    "models",
    "stats",
    "auth",
    "mcp",
    "plugin",
    "upgrade",
    "update",
    "uninstall",
    "reload",
    "pair",
];

fn opencode(args: &[String]) -> Option<(Role, Target, Option<PathBuf>)> {
    let a = Args::parse(args, OPENCODE_VALUES, &[]);
    if a.has(&["-h", "--help", "-v", "--version", "--completions"]) {
        return Some((Role::Helper, Target::Other, None));
    }
    let target = match (a.value(&["-s", "--session"]), a.has(&["-c", "--continue"])) {
        // `-c` es «la última», también junto a `-s`.
        (_, true) => Target::Other,
        // `mini --fork` abre una sesión nueva a partir de esa.
        (Some(_), false) if a.has(&["--fork"]) => Target::Fork { new: None },
        (Some(id), false) => Target::Id(id.to_string()),
        (None, false) => Target::New,
    };
    match a.pos.as_slice() {
        [] | ["mini"] => Some((Role::Interactive, target, None)),
        ["run", ..] => Some((Role::Batch, Target::Other, None)),
        [sub, ..] if OPENCODE_HELPERS.contains(sub) => Some((Role::Helper, Target::Other, None)),
        // La TUI admite una carpeta; quien une comprueba que lo sea.
        [dir] => Some((Role::Interactive, target, Some(PathBuf::from(dir)))),
        _ => None,
    }
}

/// Opciones de `agy` que llevan valor (su `--help`); las demás son interruptores.
const AGY_VALUES: &[&str] = &[
    "add-dir",
    "agent",
    "conversation",
    "effort",
    "i",
    "prompt-interactive",
    "input-format",
    "json-schema",
    "log-file",
    "mode",
    "model",
    "output-format",
    "p",
    "print",
    "print-timeout",
    "project",
    "prompt",
    "settings",
];
/// Subcomandos de `agy` (su `--help`): ninguno es una sesión interactiva.
const AGY_COMMANDS: &[&str] = &[
    "acp",
    "agent",
    "agents",
    "changelog",
    "help",
    "install",
    "mcp",
    "mic-serve",
    "models",
    "plugin",
    "plugins",
    "remote-control",
    "update",
];

fn agy(args: &[String]) -> Option<(Role, Target, Option<PathBuf>)> {
    let a = Args::parse_go(args, AGY_VALUES);
    if a.has(&["h", "help", "version"]) {
        return Some((Role::Helper, Target::Other, None));
    }
    match a.command() {
        Some(sub) if AGY_COMMANDS.contains(&sub) => {
            return Some((Role::Helper, Target::Other, None));
        }
        // Un posicional que no es subcomando: no se sabe qué hace.
        Some(_) => return None,
        None => {}
    }
    if a.has(&["p", "print", "prompt"]) {
        return Some((Role::Batch, Target::Other, None));
    }
    // Sus conversaciones viven en agentes remotos, no en esta máquina.
    if a.has(&["remote-agent"]) {
        return Some((Role::Helper, Target::Other, None));
    }
    let target = match a.value(&["conversation"]) {
        Some(id) => Target::Id(id.to_string()),
        None if a.has(&["c", "continue"]) => Target::Other,
        None => Target::New,
    };
    Some((Role::Interactive, target, None))
}

/// Subcomandos de Pi (`main.js`): gestionan paquetes o la configuración.
const PI_COMMANDS: &[&str] = &["install", "remove", "uninstall", "update", "list", "config"];

/// `node <…>/pi-coding-agent/dist/cli.js [argumentos de Pi]`.
fn pi(name: &str, exe: Option<&Path>, args: &[String]) -> Option<(Role, Target, Option<PathBuf>)> {
    if !is_node(name, exe) {
        return None;
    }
    let (at, script) = node_script(args)?;
    if script.ends_with("/pi-coding-agent/dist/rpc-entry.js") {
        return Some((Role::Helper, Target::Other, None));
    }
    if !script.ends_with("/pi-coding-agent/dist/cli.js") {
        return None;
    }
    let args = &args[at + 1..];
    if args
        .first()
        .is_some_and(|a| PI_COMMANDS.contains(&a.as_str()))
    {
        return Some((Role::Helper, Target::Other, None));
    }
    let p = PiArgs::parse(args);
    if p.help || p.version || p.list_models {
        return Some((Role::Helper, Target::Other, None));
    }
    if p.print || matches!(p.mode, Some("json" | "rpc")) || p.export {
        return Some((Role::Batch, Target::Other, None));
    }
    let target = if p.no_session || p.session_dir {
        // Sin archivo, o en una carpeta de sesiones que claunch no indexa.
        Target::Other
    } else if p.fork {
        Target::Fork {
            new: p.session_id.map(str::to_string),
        }
    } else if p.session_id.is_some() && (p.session.is_some() || p.cont || p.resume) {
        // `--session-id` no se combina con `--session`, `-c` ni `-r`: Pi da error.
        Target::Other
    } else if let Some(id) = p.session_id {
        Target::Id(id.to_string())
    } else if let Some(s) = p.session {
        // Pi la toma por ruta si lleva una barra o acaba en `.jsonl`.
        if s.contains(['/', '\\']) || s.ends_with(".jsonl") {
            Target::File(PathBuf::from(s))
        } else {
            Target::Prefix(s.to_string())
        }
    } else if p.cont || p.resume {
        Target::Other
    } else {
        Target::New
    };
    Some((Role::Interactive, target, None))
}

/// Lo que importa del argv de Pi, leído como su `cli/args.js` (0.81).
#[derive(Default)]
struct PiArgs<'a> {
    help: bool,
    version: bool,
    list_models: bool,
    print: bool,
    export: bool,
    no_session: bool,
    session_dir: bool,
    cont: bool,
    resume: bool,
    fork: bool,
    mode: Option<&'a str>,
    session: Option<&'a str>,
    session_id: Option<&'a str>,
}

impl<'a> PiArgs<'a> {
    fn parse(args: &'a [String]) -> PiArgs<'a> {
        let mut p = PiArgs::default();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            let next = args.get(i + 1).map(String::as_str);
            match a {
                "--help" | "-h" => p.help = true,
                "--version" | "-v" => p.version = true,
                "--continue" | "-c" => p.cont = true,
                "--resume" | "-r" => p.resume = true,
                "--no-session" => p.no_session = true,
                // Las que llevan valor solo lo toman si lo hay.
                "--mode"
                | "--provider"
                | "--model"
                | "--api-key"
                | "--system-prompt"
                | "--append-system-prompt"
                | "--name"
                | "-n"
                | "--session"
                | "--session-id"
                | "--fork"
                | "--session-dir"
                | "--models"
                | "--tools"
                | "-t"
                | "--exclude-tools"
                | "-xt"
                | "--thinking"
                | "--export"
                | "--extension"
                | "-e"
                | "--skill"
                | "--prompt-template"
                | "--theme"
                    if next.is_some() =>
                {
                    i += 1;
                    match a {
                        "--mode" => p.mode = next,
                        "--session" => p.session = next,
                        "--session-id" => p.session_id = next,
                        "--fork" => p.fork = true,
                        "--session-dir" => p.session_dir = true,
                        "--export" => p.export = true,
                        _ => {}
                    }
                }
                "--print" | "-p" => {
                    p.print = true;
                    if next.is_some_and(|n| {
                        !n.starts_with('@') && (!n.starts_with('-') || n.starts_with("---"))
                    }) {
                        i += 1;
                    }
                }
                "--list-models" => {
                    p.list_models = true;
                    if next.is_some_and(|n| !n.starts_with('-') && !n.starts_with('@')) {
                        i += 1;
                    }
                }
                // Una opción larga desconocida se come el valor siguiente si no parece otra opción.
                _ if a.starts_with("--") && !a.contains('=') => {
                    if next.is_some_and(|n| !n.starts_with('-') && !n.starts_with('@')) {
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use super::*;

    /// Pids de mentira, lejos de cualquier pid real (el de las pruebas cuenta
    /// como «esta TUI»).
    const P: u32 = 7_000_000;
    const UUID: &str = "019f8a1c-2f1e-7d3c-8b4a-5e6f7a8b9c14";

    fn argv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn of(h: Harness, name: &str, v: &[&str]) -> Option<(Role, Target, Option<PathBuf>)> {
        classify(h, name, None, &argv(v))
    }

    fn role(r: Option<(Role, Target, Option<PathBuf>)>) -> Option<Role> {
        r.map(|(role, _, _)| role)
    }

    fn open(t: Target) -> Option<(Role, Target, Option<PathBuf>)> {
        Some((Role::Interactive, t, None))
    }

    /// Hilo de Codex `n` (un UUID distinto para cada uno).
    fn thread(n: u32) -> String {
        format!("019f8a1c-2f1e-7d3c-8b4a-{n:012x}")
    }

    #[test]
    fn codex_argv() {
        let c = |v: &[&str]| of(Harness::Codex, "codex.exe", v);
        assert_eq!(c(&["codex"]), open(Target::New));
        assert_eq!(
            c(&["codex", "-m", "gpt-5.5", "arregla el login"]),
            open(Target::New)
        );
        assert_eq!(
            c(&["codex", "resume", UUID.to_uppercase().as_str()]),
            open(Target::Id(UUID.into()))
        );
        assert_eq!(
            c(&["codex", "resume", "mi-hilo"]),
            open(Target::Name("mi-hilo".into()))
        );
        assert_eq!(c(&["codex", "resume", "--last"]), open(Target::Other));
        assert_eq!(
            c(&["codex", "fork", UUID]),
            open(Target::Fork { new: None })
        );
        // Las opciones con valor no se toman por el subcomando; `-C` da la carpeta.
        assert_eq!(
            c(&["codex", "-c", "model=x", "-C", "/r/app", "resume", UUID]),
            Some((
                Role::Interactive,
                Target::Id(UUID.into()),
                Some(PathBuf::from("/r/app"))
            ))
        );
        assert_eq!(
            c(&["codex", "--cd=/r/app", "-s", "read-only"]),
            Some((
                Role::Interactive,
                Target::New,
                Some(PathBuf::from("/r/app"))
            ))
        );
        // `-i` se come sus imágenes, y tras `--` todo es el prompt.
        assert_eq!(
            c(&["codex", "-i", "a.png", "b.png", "--", "exec"]),
            open(Target::New)
        );
        assert_eq!(role(c(&["codex", "exec", "hola"])), Some(Role::Batch));
        assert_eq!(
            role(c(&["codex", "e", "--json", "hola"])),
            Some(Role::Batch)
        );
        assert_eq!(
            role(c(&["codex", "-a", "never", "review"])),
            Some(Role::Batch)
        );
        // VS Code, la app y el daemon (`app-server`), y `agents`, que es multisesión.
        assert_eq!(
            role(c(&[
                "codex",
                "-c",
                "features.code_mode_host=true",
                "app-server",
                "--analytics-default-enabled"
            ])),
            Some(Role::Helper)
        );
        assert_eq!(
            role(c(&["codex", "app-server", "--listen", "unix://"])),
            Some(Role::Helper)
        );
        assert_eq!(role(c(&["codex", "agents"])), Some(Role::Helper));
        assert_eq!(role(c(&["codex", "subcomando-nuevo"])), Some(Role::Helper));
        assert_eq!(role(c(&["codex", "--version"])), Some(Role::Helper));
        assert_eq!(of(Harness::Codex, "codex.exe", &[]), None);
        // Su envoltorio de npm es un `node` (candidato de Pi): no es una sesión de Pi.
        let wrapper = argv(&[
            "node",
            r"C:\npm\\node_modules\@openai\codex\bin\codex.js",
            "resume",
            UUID,
        ]);
        assert_eq!(classify(Harness::Pi, "node.exe", None, &wrapper), None);
    }

    #[test]
    fn opencode_argv() {
        let o = |v: &[&str]| of(Harness::Opencode, "opencode.exe", v);
        assert_eq!(o(&["opencode"]), open(Target::New));
        assert_eq!(
            o(&["opencode", "-s", "ses_1"]),
            open(Target::Id("ses_1".into()))
        );
        assert_eq!(
            o(&[
                "opencode",
                "--session=ses_1",
                "--server",
                "http://x:4096",
                "../app"
            ]),
            Some((
                Role::Interactive,
                Target::Id("ses_1".into()),
                Some(PathBuf::from("../app"))
            ))
        );
        assert_eq!(
            o(&["opencode", "mini", "-s", "ses_1"]),
            open(Target::Id("ses_1".into()))
        );
        // `mini --fork` estrena sesión: el id del argv no es la que se usa.
        assert_eq!(
            o(&["opencode", "mini", "-s", "ses_1", "--fork"]),
            open(Target::Fork { new: None })
        );
        assert_eq!(o(&["opencode", "-c"]), open(Target::Other));
        assert_eq!(o(&["opencode", "-c", "-s", "ses_1"]), open(Target::Other));
        assert_eq!(
            role(o(&["opencode", "run", "-s", "ses_1", "hola"])),
            Some(Role::Batch)
        );
        assert_eq!(
            role(o(&["opencode", "serve", "--service"])),
            Some(Role::Helper)
        );
        assert_eq!(role(o(&["opencode", "--version"])), Some(Role::Helper));
        assert_eq!(o(&["opencode", "a", "b"]), None);
    }

    #[test]
    fn antigravity_argv() {
        let a = |v: &[&str]| of(Harness::Antigravity, "agy.exe", v);
        assert_eq!(a(&["agy"]), open(Target::New));
        assert_eq!(
            a(&["agy", "--conversation", "c-1", "--mode", "plan"]),
            open(Target::Id("c-1".into()))
        );
        assert_eq!(
            a(&["agy", "-conversation=c-1"]),
            open(Target::Id("c-1".into()))
        );
        assert_eq!(a(&["agy", "-i", "hola", "--model", "m"]), open(Target::New));
        assert_eq!(a(&["agy", "-c"]), open(Target::Other));
        assert_eq!(role(a(&["agy", "-p", "hola"])), Some(Role::Batch));
        assert_eq!(
            role(a(&["agy", "-p", "/usage", "--output-format", "json"])),
            Some(Role::Batch)
        );
        assert_eq!(
            role(a(&["agy", "--prompt=hola", "--conversation", "c-1"])),
            Some(Role::Batch)
        );
        // Lo que va tras el subcomando es suyo.
        assert_eq!(
            role(a(&["agy", "mcp", "--conversation", "c-1"])),
            Some(Role::Helper)
        );
        assert_eq!(role(a(&["agy", "--remote-agent"])), Some(Role::Helper));
        assert_eq!(role(a(&["agy", "--help"])), Some(Role::Helper));
        assert_eq!(a(&["agy", "hola"]), None);
    }

    #[test]
    fn pi_argv() {
        let cli = r"C:\Users\ana\AppData\Roaming\npm\\node_modules\@earendil-works\pi-coding-agent\dist\cli.js";
        let p = |args: &[&str]| {
            let mut v = vec!["node", cli];
            v.extend_from_slice(args);
            of(Harness::Pi, "node.exe", &v)
        };
        assert_eq!(p(&[]), open(Target::New));
        assert_eq!(
            p(&["--session-id", "abc", "--model", "x"]),
            open(Target::Id("abc".into()))
        );
        assert_eq!(
            p(&["--session", r"C:\s\a.jsonl"]),
            open(Target::File(PathBuf::from(r"C:\s\a.jsonl")))
        );
        assert_eq!(
            p(&["--session", "5c4b"]),
            open(Target::Prefix("5c4b".into()))
        );
        assert_eq!(
            p(&["--fork", "5c4b", "--session-id", "nueva"]),
            open(Target::Fork {
                new: Some("nueva".into())
            })
        );
        assert_eq!(p(&["--fork", "5c4b"]), open(Target::Fork { new: None }));
        assert_eq!(p(&["-c"]), open(Target::Other));
        assert_eq!(p(&["--session-id", "abc", "-c"]), open(Target::Other));
        assert_eq!(
            p(&["--no-session", "--session-id", "abc"]),
            open(Target::Other)
        );
        assert_eq!(
            p(&["--session-dir", "/otra", "--session-id", "abc"]),
            open(Target::Other)
        );
        // Valores y prompts sueltos no confunden la lectura.
        assert_eq!(
            p(&[
                "--api-key",
                "k",
                "--desconocida",
                "v",
                "--session-id",
                "abc",
                "hola"
            ]),
            open(Target::Id("abc".into()))
        );
        assert_eq!(
            p(&["--mode", "text", "--session-id", "abc"]),
            open(Target::Id("abc".into()))
        );
        assert_eq!(
            role(p(&["-p", "hola", "--session-id", "abc"])),
            Some(Role::Batch)
        );
        assert_eq!(role(p(&["--mode", "rpc"])), Some(Role::Batch));
        assert_eq!(
            role(p(&["--mode", "json", "--session-id", "abc"])),
            Some(Role::Batch)
        );
        assert_eq!(role(p(&["--export", "x.html"])), Some(Role::Batch));
        assert_eq!(role(p(&["--list-models"])), Some(Role::Helper));
        assert_eq!(role(p(&["install", "npm:x"])), Some(Role::Helper));
        // Otros programas de node, el modo RPC, o algo que no es node.
        assert_eq!(
            of(
                Harness::Pi,
                "node.exe",
                &["node", "server.js", "--session-id", "abc"]
            ),
            None
        );
        let rpc = "/usr/lib/node_modules/@earendil-works/pi-coding-agent/dist/rpc-entry.js";
        assert_eq!(
            role(of(Harness::Pi, "node.exe", &["node", rpc])),
            Some(Role::Helper)
        );
        assert_eq!(of(Harness::Pi, "bash.exe", &["bash", cli]), None);
        assert_eq!(
            classify(
                Harness::Pi,
                "x",
                Some(Path::new("/usr/bin/node")),
                &argv(&["node", cli])
            ),
            open(Target::New)
        );
    }

    /// Un sistema de mentira: procesos con su argv y su carpeta, y quién tiene
    /// cada lock.
    #[derive(Default)]
    struct FakeOs {
        procs: Vec<RawProc>,
        details: HashMap<u32, ProcDetail>,
        /// Ejecutable de cada proceso (`/proc/<pid>/exe`).
        exes: HashMap<u32, PathBuf>,
        locks: HashMap<PathBuf, Vec<u32>>,
        linux: bool,
        listed: Cell<usize>,
        inspected: Cell<usize>,
        exe_read: Cell<usize>,
        asked: Cell<usize>,
    }

    impl FakeOs {
        fn add(
            &mut self,
            pid: u32,
            ppid: u32,
            name: &str,
            started_ms: i64,
            argv: &[&str],
            cwd: Option<&Path>,
        ) {
            self.procs.push(RawProc {
                pid,
                ppid,
                name: name.into(),
                started_ms,
                proc_start: format!("t{started_ms}"),
            });
            self.details.insert(
                pid,
                ProcDetail {
                    argv: super::tests::argv(argv),
                    cwd: cwd.map(Path::to_path_buf),
                    ..Default::default()
                },
            );
        }
    }

    fn bump(c: &Cell<usize>) {
        c.set(c.get() + 1);
    }

    impl Os for FakeOs {
        fn list(&self) -> Vec<RawProc> {
            bump(&self.listed);
            self.procs.clone()
        }

        fn inspect(&self, p: &RawProc) -> Option<ProcDetail> {
            bump(&self.inspected);
            self.details.get(&p.pid).cloned()
        }

        fn exe(&self, p: &RawProc) -> Option<PathBuf> {
            bump(&self.exe_read);
            self.exes.get(&p.pid).cloned()
        }

        fn locked(&self, file: &Path) -> Option<bool> {
            Some(self.locks.get(file).is_some_and(|h| !h.is_empty()))
        }

        fn holders(&self, file: &Path) -> Vec<u32> {
            bump(&self.asked);
            self.locks.get(file).cloned().unwrap_or_default()
        }

        fn windows(&self) -> bool {
            !self.linux
        }
    }

    /// Carpetas de datos de los agentes y sus sesiones, en una carpeta temporal.
    struct Env {
        dir: PathBuf,
        cfg: ScanConfig,
        metas: HashMap<Harness, Prev>,
    }

    impl Env {
        fn new(name: &str) -> Env {
            let dir = std::env::temp_dir()
                .join("claunch-tests")
                .join(format!("external-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["app", "api"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let sources = [
                Harness::Codex,
                Harness::Opencode,
                Harness::Antigravity,
                Harness::Pi,
            ]
            .into_iter()
            .map(|h| (h, dir.join(h.id())))
            .collect();
            Env {
                cfg: ScanConfig {
                    sources,
                    ..Default::default()
                },
                metas: HashMap::new(),
                dir,
            }
        }

        fn app(&self) -> PathBuf {
            self.dir.join("app")
        }

        fn api(&self) -> PathBuf {
            self.dir.join("api")
        }

        /// Una sesión visible en `cwd`; su archivo va en una carpeta por proyecto.
        fn session(&mut self, h: Harness, id: &str, cwd: &Path) -> &mut SessionMeta {
            let project = cwd.file_name().unwrap().to_string_lossy().into_owned();
            let m = SessionMeta {
                harness: h,
                id: id.into(),
                file: self
                    .dir
                    .join(h.id())
                    .join(project)
                    .join(format!("{id}.jsonl")),
                cwd: Some(cwd.to_string_lossy().into_owned()),
                has_messages: true,
                mtime_ms: 1_000,
                ..Default::default()
            };
            self.metas
                .entry(h)
                .or_default()
                .entry(h.index_key(&m))
                .or_insert(m)
        }

        /// El lock (vacío) de la sesión: el de Codex o el `presence` de Antigravity.
        fn lock(&self, h: Harness, id: &str) -> PathBuf {
            let dir = match h {
                Harness::Codex => self.dir.join("codex").join("thread-writer-locks"),
                _ => self
                    .dir
                    .join("antigravity")
                    .join("antigravity-cli")
                    .join("presence"),
            };
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{id}.lock"));
            std::fs::write(&path, "").unwrap();
            path
        }

        fn scan(
            &self,
            t: &mut Tracker,
            os: &FakeOs,
            own: &[(u32, Option<String>)],
            live: HashMap<String, LiveSession>,
        ) -> HashMap<String, LiveSession> {
            self.scan_at(t, os, own, live, Instant::now())
        }

        fn scan_at(
            &self,
            t: &mut Tracker,
            os: &FakeOs,
            own: &[(u32, Option<String>)],
            mut live: HashMap<String, LiveSession>,
            now: Instant,
        ) -> HashMap<String, LiveSession> {
            t.scan_with(os, &self.cfg, &self.metas, own, &mut live, now);
            live
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn keys(live: &HashMap<String, LiveSession>) -> Vec<&str> {
        let mut k: Vec<&str> = live.keys().map(String::as_str).collect();
        k.sort();
        k
    }

    #[test]
    fn a_codex_thread_locked_by_a_single_terminal_is_external() {
        let mut e = Env::new("codex");
        let app = e.app();
        e.session(Harness::Codex, UUID, &app);
        let lock = e.lock(Harness::Codex, UUID);
        let mut os = FakeOs::default();
        os.add(P, 1, "WindowsTerminal.exe", 1_000, &["wt"], None);
        // Lanzado con otro hilo: manda el lock, que dice con cuál trabaja ahora.
        os.add(
            P + 1,
            P,
            "codex.exe",
            50_000,
            &["codex", "resume", &thread(9)],
            Some(&app),
        );
        os.locks.insert(lock.clone(), vec![P + 1]);
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        let l = &live[UUID];
        assert!(l.external);
        assert_eq!(
            (
                l.harness,
                l.pid,
                l.session_id.as_str(),
                l.status.as_str(),
                l.entrypoint.as_str(),
                l.started_ms
            ),
            (Harness::Codex, P + 1, UUID, "idle", "cli", 50_000)
        );
        assert_eq!(l.cwd, app.to_string_lossy());
        // En la pasada siguiente no se relee el proceso ni se pregunta otra vez por el titular.
        assert_eq!(keys(&e.scan(&mut t, &os, &[], HashMap::new())), [UUID]);
        assert_eq!((os.inspected.get(), os.asked.get()), (1, 1));
        // Codex abre un momento los locks de otros hilos: con dos titulares, nada…
        os.add(P + 2, P, "codex.exe", 60_000, &["codex"], Some(&app));
        os.locks.insert(lock.clone(), vec![P + 1, P + 2]);
        assert!(e.scan(&mut t, &os, &[], HashMap::new()).is_empty());
        // …y en la pasada siguiente se pregunta otra vez.
        os.locks.insert(lock.clone(), vec![P + 1]);
        assert_eq!(e.scan(&mut t, &os, &[], HashMap::new())[UUID].pid, P + 1);
        // Suelto: ya no está abierta.
        os.locks.insert(lock, Vec::new());
        assert!(e.scan(&mut t, &os, &[], HashMap::new()).is_empty());
    }

    #[test]
    fn busy_counts_only_if_saved_after_the_process_started() {
        let mut e = Env::new("ocupada");
        let app = e.app();
        let m = e.session(Harness::Codex, UUID, &app);
        (m.busy, m.mtime_ms) = (true, 48_000);
        let lock = e.lock(Harness::Codex, UUID);
        let mut os = FakeOs::default();
        os.add(P + 1, 1, "codex.exe", 50_000, &["codex"], Some(&app));
        os.locks.insert(lock, vec![P + 1]);
        let mut t = Tracker::default();
        assert!(e.scan(&mut t, &os, &[], HashMap::new())[UUID].is_busy());
        // Un «trabajando» de antes de que arrancara el proceso es de otro que murió a medias.
        e.metas
            .get_mut(&Harness::Codex)
            .unwrap()
            .values_mut()
            .for_each(|m| m.mtime_ms = 10_000);
        assert_eq!(
            e.scan(&mut t, &os, &[], HashMap::new())[UUID].status,
            "idle"
        );
    }

    #[test]
    fn services_batches_and_doubtful_holders_are_not_external() {
        let mut e = Env::new("dudas");
        let app = e.app();
        let ids: Vec<String> = (1..=5).map(thread).collect();
        let locks: Vec<PathBuf> = ids
            .iter()
            .map(|id| {
                e.session(Harness::Codex, id, &app);
                e.lock(Harness::Codex, id)
            })
            .collect();
        let mut os = FakeOs::default();
        // El app-server conserva cargado este hilo: se lista como abierto/idle.
        os.add(
            P + 1,
            1,
            "codex.exe",
            1_000,
            &["codex", "app-server", "--analytics-default-enabled"],
            None,
        );
        os.locks.insert(locks[0].clone(), vec![P + 1]);
        // Un `codex exec`.
        os.add(
            P + 2,
            1,
            "codex.exe",
            2_000,
            &["codex", "exec", "hola"],
            None,
        );
        os.locks.insert(locks[1].clone(), vec![P + 2]);
        // Un CLI interactivo abierto se asocia a sus hilos bloqueados.
        os.add(P + 3, 1, "codex.exe", 3_000, &["codex"], None);
        os.locks.insert(locks[2].clone(), vec![P + 3]);
        os.locks.insert(locks[3].clone(), vec![P + 3]);
        // `resume <id>` sin que nadie tenga el lock: en Codex el argv no basta.
        os.add(
            P + 4,
            1,
            "codex.exe",
            4_000,
            &["codex", "resume", &ids[4]],
            None,
        );
        // El titular no se deja leer (otro usuario, o ya no es el mismo proceso).
        os.add(P + 5, 1, "codex.exe", 5_000, &["codex"], None);
        os.details.remove(&(P + 5));
        let other = thread(6);
        e.session(Harness::Codex, &other, &app);
        os.locks.insert(e.lock(Harness::Codex, &other), vec![P + 5]);
        // Un hilo oculto (subagente) o que no está en el índice no se mira.
        os.locks
            .insert(e.lock(Harness::Codex, &thread(7)), vec![P + 6]);
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(live.len(), 3, "app-server y los dos hilos cargados por CLI");
        assert_eq!(live[&ids[0]].status, "idle");
        assert!(live.contains_key(&ids[2]) && live.contains_key(&ids[3]));
        assert_eq!(
            os.asked.get(),
            5,
            "solo se pregunta por los locks de sesiones visibles"
        );
    }

    #[test]
    fn processes_started_by_claunch_are_never_external() {
        let mut e = Env::new("propios");
        let app = e.app();
        let ids: Vec<String> = (1..=6).map(thread).collect();
        let locks: Vec<PathBuf> = ids
            .iter()
            .map(|id| {
                e.session(Harness::Codex, id, &app);
                e.lock(Harness::Codex, id)
            })
            .collect();
        let me = std::process::id();
        let mut os = FakeOs::default();
        // El proceso de un aviso…
        os.add(P + 1, 1, "codex.exe", 10_000, &["codex"], None);
        // …y el hijo del de otro (el `cmd.exe` de un shim de npm).
        os.add(P + 2, 1, "cmd.exe", 10_000, &["cmd"], None);
        os.add(P + 3, P + 2, "codex.exe", 10_500, &["codex"], None);
        // Sin aviso todavía (o sin poder escribirlo), pero hijo de un `claunch run`.
        os.add(P + 4, 1, "claunch.exe", 11_000, &["claunch", "run"], None);
        os.add(P + 5, P + 4, "bash.exe", 11_100, &["bash"], None);
        os.add(P + 6, P + 5, "codex.exe", 11_500, &["codex"], None);
        // Hijo de esta misma TUI.
        os.add(me, 1, "pruebas.exe", 5_000, &["pruebas"], None);
        os.add(P + 7, me, "codex.exe", 12_000, &["codex"], None);
        // Pid reciclado: su «padre» es un claunch nacido después que él. No es de claunch.
        os.add(P + 8, 1, "claunch.exe", 90_000, &["claunch"], None);
        os.add(P + 9, P + 8, "codex.exe", 20_000, &["codex"], None);
        for (lock, pid) in locks.iter().zip([P + 1, P + 3, P + 6, P + 7, P + 9]) {
            os.locks.insert(lock.clone(), vec![pid]);
        }
        let own = [(P + 1, Some("t10000".to_string())), (P + 2, None)];
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &own, HashMap::new());
        assert_eq!(keys(&live), [ids[4].as_str()]);
        assert_eq!(live[&ids[4]].pid, P + 9);
        // Un aviso de otro proceso que tuvo el mismo pid no tapa al de ahora.
        let own = [(P + 1, Some("t1".to_string()))];
        let live = e.scan(&mut t, &os, &own, HashMap::new());
        assert_eq!(
            keys(&live),
            [ids[0].as_str(), ids[1].as_str(), ids[4].as_str()]
        );
    }

    #[test]
    fn sessions_opened_by_hand_in_windows_that_claunch_opened_are_external() {
        let mut e = Env::new("ventanas");
        let app = e.app();
        let ids: Vec<String> = (1..=6).map(thread).collect();
        let locks: Vec<PathBuf> = ids
            .iter()
            .map(|id| {
                e.session(Harness::Codex, id, &app);
                e.lock(Harness::Codex, id)
            })
            .collect();
        let me = std::process::id();
        let mut os = FakeOs::default();
        os.add(me, 1, "pruebas.exe", 1_000, &["pruebas"], None);
        // La consola que abrió esta TUI (sin Windows Terminal), con la shell que
        // queda abierta al salir del agente, y un `codex` lanzado allí a mano.
        os.add(
            P + 1,
            me,
            "bash.exe",
            2_000,
            &["bash", "--login", "-i"],
            None,
        );
        os.add(
            P + 2,
            P + 1,
            "codex.exe",
            3_000,
            &["codex", "resume", &ids[0]],
            None,
        );
        // Lo mismo un nivel más abajo: un emulador de terminal y su shell.
        os.add(P + 3, me, "kitty", 2_000, &["kitty"], None);
        os.add(P + 4, P + 3, "sh", 2_100, &["sh"], None);
        os.add(P + 5, P + 4, "codex.exe", 3_000, &["codex"], None);
        // En una ventana de otra TUI de claunch.
        os.add(P + 6, 1, "claunch.exe", 1_500, &["claunch"], None);
        os.add(P + 7, P + 6, "cmd.exe", 2_000, &["cmd", "/k"], None);
        os.add(P + 8, P + 7, "codex.exe", 3_000, &["codex"], None);
        // El agente de «Esta terminal» de esa otra TUI, antes de su aviso: no.
        os.add(P + 9, P + 6, "codex.exe", 3_000, &["codex"], None);
        // Un `claunch run` en una ventana de esta TUI: su agente, tampoco.
        os.add(
            P + 10,
            P + 1,
            "claunch.exe",
            2_500,
            &["claunch", "run", "C:/datos/launch/x.json"],
            None,
        );
        os.add(P + 11, P + 10, "codex.exe", 3_000, &["codex"], None);
        // Un claunch que no se deja leer cuenta como `claunch run`.
        os.add(P + 12, 1, "claunch.exe", 1_500, &["claunch"], None);
        os.details.remove(&(P + 12));
        os.add(P + 13, P + 12, "bash.exe", 2_000, &["bash"], None);
        os.add(P + 14, P + 13, "codex.exe", 3_000, &["codex"], None);
        for (lock, pid) in locks
            .iter()
            .zip([P + 2, P + 5, P + 8, P + 9, P + 11, P + 14])
        {
            os.locks.insert(lock.clone(), vec![pid]);
        }
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(
            keys(&live),
            [ids[0].as_str(), ids[1].as_str(), ids[2].as_str()]
        );
        assert_eq!(
            (live[&ids[0]].pid, live[&ids[1]].pid, live[&ids[2]].pid),
            (P + 2, P + 5, P + 8)
        );
        // El argv de cada claunch se lee una vez (el que no se deja, en cada
        // pasada); el de esta TUI, nunca.
        let read = os.inspected.get();
        assert_eq!(read, 6, "tres claunch y tres codex");
        e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(os.inspected.get(), read + 1);
    }

    #[test]
    fn a_thread_that_passes_to_an_app_server_counts_as_open() {
        let mut e = Env::new("relevo");
        let app = e.app();
        e.session(Harness::Codex, UUID, &app);
        let lock = e.lock(Harness::Codex, UUID);
        for linux in [false, true] {
            let codex = if linux { "codex" } else { "codex.exe" };
            let mut os = FakeOs {
                linux,
                ..Default::default()
            };
            os.add(P + 1, 1, codex, 1_000, &["codex"], Some(&app));
            // VS Code, la aplicación o el daemon, ya en marcha.
            os.add(
                P + 2,
                1,
                codex,
                2_000,
                &["codex", "app-server", "--analytics-default-enabled"],
                None,
            );
            os.locks.insert(lock.clone(), vec![P + 1]);
            let (mut t, t0) = (Tracker::default(), Instant::now());
            assert_eq!(
                e.scan_at(&mut t, &os, &[], HashMap::new(), t0)[UUID].pid,
                P + 1
            );
            // La terminal suelta el hilo y lo toma el servicio entre dos
            // pasadas, sin que cambien los procesos. Un app-server que conserva
            // el lock mantiene el hilo abierto, aunque no diga cuál se usa.
            os.locks.insert(lock.clone(), vec![P + 2]);
            let next = e.scan_at(
                &mut t,
                &os,
                &[],
                HashMap::new(),
                t0 + Duration::from_millis(1_500),
            );
            if linux {
                // Preguntar es leer otra vez `/proc/locks`: se ve en la pasada siguiente.
                assert_eq!(next[UUID].pid, P + 2);
            } else {
                // En Windows preguntar cuesta y se guarda, pero para una
                // terminal solo unas pasadas (no los 15 s del resto).
                assert_eq!(next[UUID].pid, P + 1);
                let later = e.scan_at(&mut t, &os, &[], HashMap::new(), t0 + MARKED_TTL);
                assert_eq!(later[UUID].pid, P + 2);
            }
            assert_eq!(os.asked.get(), 2, "linux: {linux}");
        }
    }

    #[test]
    fn on_linux_an_agent_started_through_a_link_with_another_name_is_found_by_its_executable() {
        let mut e = Env::new("enlace");
        let app = e.app();
        e.session(Harness::Opencode, "ses_1", &app);
        e.session(Harness::Codex, UUID, &app);
        let lock = e.lock(Harness::Codex, UUID);
        let mut os = FakeOs {
            linux: true,
            ..Default::default()
        };
        // `~/bin/oc -> opencode`: su `comm` es `oc`.
        os.add(P + 1, 1, "oc", 5_000, &["oc", "-s", "ses_1"], Some(&app));
        os.exes
            .insert(P + 1, PathBuf::from("/home/ana/.opencode/bin/opencode"));
        // Lo mismo con Codex, que se une por su lock.
        os.add(P + 2, 1, "cx", 6_000, &["cx"], Some(&app));
        os.exes.insert(P + 2, PathBuf::from("/opt/codex/bin/codex"));
        os.locks.insert(lock, vec![P + 2]);
        // Otro programa, y uno que no deja leer su ejecutable (de otro usuario).
        os.add(P + 3, 1, "bash", 1_000, &["bash"], None);
        os.exes.insert(P + 3, PathBuf::from("/usr/bin/bash"));
        os.add(P + 4, 1, "sshd", 1_000, &["sshd"], None);
        // Al que ya reconoce su `comm` no se le lee el ejecutable.
        os.add(P + 5, 1, "opencode", 7_000, &["opencode"], Some(&app));
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(keys(&live), [UUID, "ses_1"]);
        assert_eq!((live[UUID].pid, live["ses_1"].pid), (P + 2, P + 1));
        assert_eq!(os.exe_read.get(), 4);
        // Una vez por proceso.
        e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(os.exe_read.get(), 4);
    }

    #[test]
    fn the_npm_wrapper_of_codex_is_not_the_session_its_child_is() {
        let mut e = Env::new("envoltorio");
        let app = e.app();
        let (a, b) = (thread(1), thread(2));
        e.session(Harness::Codex, &a, &app);
        e.session(Harness::Codex, &b, &app);
        // Con sesiones de Pi, `node.exe` es candidato (de Pi) y se lee.
        e.session(Harness::Pi, "abc", &app);
        let (la, lb) = (e.lock(Harness::Codex, &a), e.lock(Harness::Codex, &b));
        let js = r"C:\npm\\node_modules\@openai\codex\bin\codex.js";
        let mut os = FakeOs::default();
        // `codex resume <id>` por el shim de npm: `node codex.js` y su hijo
        // `codex.exe`, que es quien tiene el lock.
        os.add(
            P + 1,
            1,
            "node.exe",
            1_000,
            &["node", js, "resume", &a],
            Some(&app),
        );
        os.add(
            P + 2,
            P + 1,
            "codex.exe",
            1_100,
            &["codex", "resume", &a],
            Some(&app),
        );
        os.locks.insert(la, vec![P + 2]);
        // Un envoltorio que tuviera él el lock tampoco sería la sesión.
        os.add(
            P + 3,
            1,
            "node.exe",
            2_000,
            &["node", js, "resume", &b],
            Some(&app),
        );
        os.locks.insert(lb, vec![P + 3]);
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(keys(&live), [a.as_str()]);
        assert_eq!(live[&a].pid, P + 2);
        assert_eq!(os.inspected.get(), 3, "los dos node.exe y el codex.exe");
    }

    #[test]
    fn sessions_already_open_are_left_alone() {
        let mut e = Env::new("ya-abierta");
        let app = e.app();
        e.session(Harness::Codex, UUID, &app);
        let lock = e.lock(Harness::Codex, UUID);
        let mut os = FakeOs::default();
        os.add(P + 1, 1, "codex.exe", 1_000, &["codex"], None);
        os.locks.insert(lock, vec![P + 1]);
        let before = LiveSession {
            harness: Harness::Codex,
            pid: 123,
            session_id: UUID.into(),
            status: "busy".into(),
            ..Default::default()
        };
        let mut t = Tracker::default();
        let live = e.scan(
            &mut t,
            &os,
            &[],
            HashMap::from([(UUID.to_string(), before.clone())]),
        );
        assert_eq!(live, HashMap::from([(UUID.to_string(), before)]));
    }

    #[test]
    fn opencode_sessions_named_in_the_command_line() {
        let mut e = Env::new("opencode");
        let (app, api) = (e.app(), e.api());
        for id in ["ses_1", "ses_2", "ses_3"] {
            e.session(Harness::Opencode, id, &app);
        }
        let mut os = FakeOs::default();
        os.add(
            P + 1,
            1,
            "opencode.exe",
            5_000,
            &["opencode", "-s", "ses_1"],
            Some(&app),
        );
        // Otra TUI con la misma sesión, abierta después: se queda la primera.
        os.add(
            P + 2,
            1,
            "opencode.exe",
            6_000,
            &["opencode", "--session", "ses_1"],
            Some(&api),
        );
        // `mini --fork`, `-c`, `run`, el servicio y la aplicación de escritorio: no.
        os.add(
            P + 3,
            1,
            "opencode.exe",
            7_000,
            &["opencode", "mini", "-s", "ses_2", "--fork"],
            Some(&app),
        );
        os.add(
            P + 4,
            1,
            "opencode.exe",
            7_000,
            &["opencode", "-c", "-s", "ses_2"],
            Some(&app),
        );
        os.add(
            P + 5,
            1,
            "opencode.exe",
            7_000,
            &["opencode", "run", "-s", "ses_2", "hola"],
            Some(&app),
        );
        os.add(
            P + 6,
            1,
            "opencode-cli.exe",
            7_000,
            &["opencode-cli", "serve", "--service"],
            None,
        );
        os.add(
            P + 7,
            1,
            "OpenCode.exe",
            7_000,
            &["OpenCode", "-s", "ses_2"],
            None,
        );
        // Con carpeta: vale si existe (relativa a la del proceso)…
        os.add(
            P + 8,
            1,
            "opencode.exe",
            8_000,
            &["opencode", "-s", "ses_3", "app"],
            Some(&e.dir),
        );
        // …y no si no lo es (sería un subcomando que claunch no conoce).
        os.add(
            P + 9,
            1,
            "opencode.exe",
            9_000,
            &["opencode", "-s", "ses_2", "subcomando-nuevo"],
            Some(&app),
        );
        // Un id que no está en el índice local (`--server` de otra máquina).
        os.add(
            P + 10,
            1,
            "opencode.exe",
            9_000,
            &["opencode", "--server", "http://otra:4096", "-s", "ses_9"],
            Some(&app),
        );
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(keys(&live), ["ses_1", "ses_3"]);
        assert_eq!((live["ses_1"].pid, live["ses_3"].pid), (P + 1, P + 8));
        // Los que se descartan por el nombre ni se abren.
        assert_eq!(os.inspected.get(), 8);
    }

    #[test]
    fn antigravity_by_presence_lock_or_by_conversation_argument() {
        let mut e = Env::new("agy");
        let app = e.app();
        for id in ["c-1", "c-2", "c-3", "c-4", "c-5"] {
            e.session(Harness::Antigravity, id, &app);
        }
        let (c1, c3) = (
            e.lock(Harness::Antigravity, "c-1"),
            e.lock(Harness::Antigravity, "c-3"),
        );
        let (c5, nueva) = (
            e.lock(Harness::Antigravity, "c-5"),
            e.lock(Harness::Antigravity, "sin-indexar"),
        );
        let mut os = FakeOs::default();
        // Tiene la presencia de c-1 aunque se lanzara con c-2: manda el lock.
        os.add(
            P + 1,
            1,
            "agy.exe",
            5_000,
            &["agy", "--conversation", "c-2"],
            Some(&app),
        );
        os.locks.insert(c1, vec![P + 1]);
        // Un `agy` hijo de otro (su actualizador) no cuenta, aunque tenga un lock.
        os.add(P + 2, P + 1, "agy.exe", 6_000, &["agy"], None);
        os.locks.insert(c3, vec![P + 2]);
        // `--conversation` sin lock que diga otra cosa: cuenta por el argv.
        os.add(
            P + 3,
            1,
            "agy.exe",
            7_000,
            &["agy", "--conversation", "c-4"],
            Some(&app),
        );
        // `-p` no es una sesión interactiva.
        os.add(
            P + 4,
            1,
            "agy.exe",
            4_000,
            &["agy", "-p", "hola", "--conversation", "c-4"],
            None,
        );
        // La conversación la tiene otro proceso: no es de este.
        os.add(
            P + 5,
            1,
            "agy.exe",
            9_000,
            &["agy", "--conversation", "c-3"],
            Some(&app),
        );
        // Con dos presencias, aunque una sea de una conversación aún sin indexar: no se sabe cuál.
        os.add(
            P + 6,
            1,
            "agy.exe",
            9_500,
            &["agy", "--conversation", "c-5"],
            Some(&app),
        );
        os.locks.insert(c5, vec![P + 6]);
        os.locks.insert(nueva, vec![P + 6]);
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(keys(&live), ["c-1", "c-4"]);
        assert_eq!((live["c-1"].pid, live["c-4"].pid), (P + 1, P + 3));
    }

    #[test]
    fn pi_sessions_only_on_windows_and_in_their_project() {
        let mut e = Env::new("pi");
        let (app, api) = (e.app(), e.api());
        let cli = "C:/npm/node_modules/@earendil-works/pi-coding-agent/dist/cli.js";
        e.session(Harness::Pi, "abc", &app);
        // El mismo id en otro proyecto (Pi lo permite).
        e.session(Harness::Pi, "abc", &api);
        let f1 = e
            .session(Harness::Pi, "f1", &api)
            .file
            .to_string_lossy()
            .into_owned();
        e.session(Harness::Pi, "5c4b3a2f", &app);
        e.session(Harness::Pi, "5c4b9999", &app);
        e.session(Harness::Pi, "g1", &api);
        e.session(Harness::Pi, "x9", &app);
        e.session(Harness::Pi, "y9", &app);
        let mut os = FakeOs::default();
        // `--session-id`: casan id y carpeta.
        os.add(
            P + 1,
            1,
            "node.exe",
            5_000,
            &["node", cli, "--session-id", "abc"],
            Some(&app),
        );
        // Por ruta: vale aunque sea de otro proyecto (Pi usa la carpeta de su cabecera).
        os.add(
            P + 2,
            1,
            "node.exe",
            6_000,
            &["node", cli, "--session", &f1],
            Some(&app),
        );
        // Prefijo: ambiguo en el proyecto, no; único, sí.
        os.add(
            P + 3,
            1,
            "node.exe",
            7_000,
            &["node", cli, "--session", "5c4b"],
            Some(&app),
        );
        os.add(
            P + 4,
            1,
            "node.exe",
            8_000,
            &["node", cli, "--session", "5c4b3"],
            Some(&app),
        );
        // `--session` de otro proyecto: Pi bifurca a una sesión nueva.
        os.add(
            P + 5,
            1,
            "node.exe",
            9_000,
            &["node", cli, "--session", "g1"],
            Some(&app),
        );
        // `-p` y `--mode rpc` no son sesiones interactivas.
        os.add(
            P + 6,
            1,
            "node.exe",
            10_000,
            &["node", cli, "-p", "hola", "--session-id", "x9"],
            Some(&app),
        );
        os.add(
            P + 7,
            1,
            "node.exe",
            10_000,
            &["node", cli, "--mode", "rpc", "--session-id", "x9"],
            Some(&app),
        );
        // Sin carpeta (un proceso elevado) no se sabe el proyecto.
        os.add(
            P + 8,
            1,
            "node.exe",
            11_000,
            &["node", cli, "--session-id", "x9"],
            None,
        );
        // `--session-id` desde otra carpeta: Pi crea otra sesión con ese id.
        os.add(
            P + 9,
            1,
            "node.exe",
            12_000,
            &["node", cli, "--session-id", "y9"],
            Some(&api),
        );
        // Otro programa de node.
        os.add(
            P + 10,
            1,
            "node.exe",
            1_000,
            &["node", "server.js", "--session-id", "y9"],
            Some(&app),
        );
        let mut t = Tracker::default();
        let live = e.scan(&mut t, &os, &[], HashMap::new());
        assert_eq!(keys(&live), ["5c4b3a2f", "abc", "f1"]);
        assert_eq!(live["abc"].pid, P + 1);
        assert_eq!(live["abc"].cwd, app.to_string_lossy());
        // La carpeta de una sesión de Pi se relee cada pocas pasadas; el resto de node, nunca.
        let read = os.inspected.get();
        for _ in 0..REREAD_PASSES {
            e.scan(&mut t, &os, &[], HashMap::new());
        }
        assert_eq!(
            os.inspected.get(),
            read + 7,
            "los siete Pi interactivos, una vez"
        );
        // En Linux Pi reescribe su argv: no se detecta, y ni se mira el sistema si no hay más.
        os.linux = true;
        let listed = os.listed.get();
        assert!(
            e.scan(&mut Tracker::default(), &os, &[], HashMap::new())
                .is_empty()
        );
        assert_eq!(os.listed.get(), listed);
    }

    #[test]
    fn processes_are_matched_by_identity_not_by_pid() {
        let mut e = Env::new("identidad");
        let app = e.app();
        e.session(Harness::Opencode, "ses_1", &app);
        let mut os = FakeOs::default();
        os.add(
            P + 1,
            1,
            "opencode.exe",
            5_000,
            &["opencode", "-s", "ses_1"],
            Some(&app),
        );
        let mut t = Tracker::default();
        assert_eq!(keys(&e.scan(&mut t, &os, &[], HashMap::new())), ["ses_1"]);
        // El mismo pid, reciclado por otro proceso: se vuelve a leer y ya no es la sesión.
        os = FakeOs::default();
        os.add(
            P + 1,
            1,
            "opencode.exe",
            9_000,
            &["opencode", "serve"],
            Some(&app),
        );
        assert!(e.scan(&mut t, &os, &[], HashMap::new()).is_empty());
        assert_eq!(os.inspected.get(), 1);
    }

    #[test]
    fn rows_say_ext_and_the_guard_says_outside_claunch() {
        use crate::ui::app::Modal;
        use crate::ui::testutil;
        let (mut app, _, _) = testutil::mixed("external-ui");
        let started_ms = app.now_ms() - 2 * 3_600_000;
        let l = LiveSession {
            harness: Harness::Codex,
            pid: 4321,
            session_id: "x1".into(),
            status: "busy".into(),
            started_ms,
            external: true,
            ..Default::default()
        };
        app.live = Arc::new(HashMap::from([("x1".to_string(), l)]));
        let buf = testutil::render(&mut app, 120, 32);
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| testutil::row_text(&buf, y))
            .collect();
        let row = rows
            .iter()
            .find(|r| r.contains("Codex en beta"))
            .expect("fila de la sesión");
        assert!(row.contains(" ext Codex en beta"), "{row}");
        assert_eq!(
            rows.iter().filter(|r| r.contains(" ext ")).count(),
            1,
            "solo la externa"
        );
        // Al reanudarla salta la guarda, con su propio texto.
        let i = app.catalog.by_id["x1"];
        app.launch_session(i);
        let Some(Modal::Guard(g)) = &app.modal else {
            panic!("se esperaba la guarda de «ya abierta»")
        };
        assert_eq!(
            g.conflicts[0].detail,
            "abierta fuera de claunch · pid 4321 · trabajando · desde hace 2 h"
        );
    }
}
