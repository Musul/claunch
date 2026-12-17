//! Índice de los prompts del usuario, para que el filtro `/` encuentre una
//! sesión por lo que se le pidió y no solo por su título (dec §5).
//!
//! Vive en `<datos>/prompt-index.json`, aparte de `index.json` (ese se
//! reescribe entero cada 20 s): por sesión, una huella y el texto de todos sus
//! prompts humanos tal cual. En memoria va además plegado con `util::fold`
//! (al leer el archivo o la sesión), para no plegar megas en cada tecla; el
//! original es el que se enseña en la fila que casa por un prompt. Los prompts
//! salen de `handoff::user_prompts`, con las mismas reglas que el Markdown de
//! un traspaso.
//!
//! Lo mantiene un hilo propio (`claunch-prompts`): leer un historial entero
//! (Claude llega a 161 MB) pararía varios segundos el bucle de sesiones vivas
//! del worker. El worker le pasa las sesiones tras cada publicación y el hilo
//! manda el índice a la interfaz por el canal de siempre. Es el único que
//! escribe el archivo, y lo hace con `util::write_private`: es texto del
//! usuario (0600 en Unix).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{SessionMeta, WorkerMsg};
use crate::harness::Harness;

/// Versión del archivo: otra cualquiera se descarta y se reconstruye. La 1
/// guardaba el texto ya plegado (sin mayúsculas ni tildes).
const VERSION: u32 = 2;
/// Tope de texto por sesión. Con historiales enormes se queda lo más reciente,
/// que es lo que más se busca.
const MAX_TEXT: usize = 256 * 1024;
/// El archivo se reescribe como mucho con esta frecuencia.
const SAVE_EVERY: Duration = Duration::from_secs(20);
/// En una pasada larga (la primera, con todo el historial por leer) la
/// interfaz recibe lo ya leído cada tanto, en vez de esperar al final.
const PUBLISH_EVERY: Duration = Duration::from_secs(2);

/// Huella de una sesión: `<mtime_ms>:<size>:<prompts>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    mtime_ms: i64,
    size: u64,
    prompts: u32,
}

impl Stamp {
    fn of(m: &SessionMeta) -> Stamp {
        Stamp {
            mtime_ms: m.mtime_ms,
            size: m.size,
            prompts: m.prompts,
        }
    }

    fn parse(s: &str) -> Option<Stamp> {
        let mut it = s.split(':');
        let stamp = Stamp {
            mtime_ms: it.next()?.parse().ok()?,
            size: it.next()?.parse().ok()?,
            prompts: it.next()?.parse().ok()?,
        };
        it.next().is_none().then_some(stamp)
    }

    fn render(self) -> String {
        format!("{}:{}:{}", self.mtime_ms, self.size, self.prompts)
    }

    /// Hay que volver a leer la sesión. Un archivo que solo creció (respuestas
    /// del agente, herramientas) o una fecha que se movió no cambian lo que
    /// pidió el usuario: sin esto, una sesión de Claude trabajando se releería
    /// entera cada pocos segundos. Cambian si hay otro número de prompts o si
    /// el archivo encogió (reescrito).
    fn needs_read(self, now: Stamp) -> bool {
        self.prompts != now.prompts || now.size < self.size
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    stamp: Stamp,
    /// Los prompts tal cual y, para buscar, plegados. Compartidos: publicar el
    /// índice no copia el texto.
    text: Arc<str>,
    folded: Arc<str>,
}

impl Entry {
    fn new(stamp: Stamp, text: Arc<str>) -> Entry {
        let folded = crate::util::fold(&text).into();
        Entry {
            stamp,
            text,
            folded,
        }
    }
}

/// Prompts de cada sesión (ver el módulo).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PromptIndex {
    sessions: HashMap<Harness, HashMap<String, Entry>>,
}

/// Las sesiones que se listan: el catálogo deja fuera las ocultas, las vacías y
/// las que no tienen carpeta.
fn listed(m: &SessionMeta) -> bool {
    m.has_messages && !m.hidden && m.cwd.is_some()
}

/// Texto que se guarda de una sesión: sus prompts unidos por `\n`, con el tope
/// de [`MAX_TEXT`] (se pierde lo más antiguo).
fn join_prompts(prompts: &[String]) -> String {
    let mut text = prompts.join("\n");
    if text.len() > MAX_TEXT {
        let mut cut = text.len() - MAX_TEXT;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
    text
}

impl PromptIndex {
    /// Prompts de la sesión, plegados y unidos por `\n` (`None`: aún sin leer):
    /// en esto se busca.
    pub fn text(&self, h: Harness, id: &str) -> Option<&str> {
        self.sessions.get(&h)?.get(id).map(|e| &*e.folded)
    }

    /// Los mismos prompts tal cual, para enseñarlos: plegar no toca los saltos
    /// de línea, así que la línea N de los dos textos es el mismo prompt.
    pub fn original(&self, h: Harness, id: &str) -> Option<&str> {
        self.sessions.get(&h)?.get(id).map(|e| &*e.text)
    }

    pub fn len(&self) -> usize {
        self.sessions.values().map(HashMap::len).sum()
    }

    fn entry(&self, m: &SessionMeta) -> Option<&Entry> {
        self.sessions.get(&m.harness)?.get(&m.id)
    }

    fn put(&mut self, m: &SessionMeta, entry: Entry) {
        self.sessions
            .entry(m.harness)
            .or_default()
            .insert(m.id.clone(), entry);
    }

    /// Sesiones listadas que hay que (re)leer, de la más reciente a la más
    /// antigua: en la primera pasada, Recientes se llena antes.
    fn stale<'a>(&self, metas: &'a [SessionMeta]) -> Vec<&'a SessionMeta> {
        let mut out: Vec<&SessionMeta> = metas
            .iter()
            .filter(|m| listed(m))
            .filter(|m| {
                self.entry(m)
                    .is_none_or(|e| e.stamp.needs_read(Stamp::of(m)))
            })
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.mtime_ms));
        out
    }

    /// Pone al día la huella de las sesiones que cambiaron sin prompts nuevos
    /// (no se releen). Devuelve si cambió alguna: hay que guardar, pero el
    /// texto que se busca es el mismo.
    fn touch(&mut self, metas: &[SessionMeta]) -> bool {
        let mut changed = false;
        for m in metas.iter().filter(|m| listed(m)) {
            if let Some(e) = self
                .sessions
                .get_mut(&m.harness)
                .and_then(|s| s.get_mut(&m.id))
            {
                let now = Stamp::of(m);
                if e.stamp != now && !e.stamp.needs_read(now) {
                    e.stamp = now;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Guarda los prompts leídos de una sesión.
    fn insert(&mut self, m: &SessionMeta, prompts: &[String]) {
        self.put(m, Entry::new(Stamp::of(m), join_prompts(prompts).into()));
    }

    /// Una sesión que no se pudo leer conserva lo que tenía, con la huella
    /// nueva: no se reintenta en cada pasada, solo cuando vuelva a cambiar.
    fn failed(&mut self, m: &SessionMeta) {
        let stamp = Stamp::of(m);
        let entry = match self.entry(m) {
            Some(e) => Entry { stamp, ..e.clone() },
            None => Entry::new(stamp, Arc::from("")),
        };
        self.put(m, entry);
    }

    /// Quita las sesiones que ya no se listan (borradas, ocultas, de un agente
    /// desactivado). Devuelve si quitó alguna.
    fn prune(&mut self, metas: &[SessionMeta]) -> bool {
        let keep: HashMap<Harness, std::collections::HashSet<&str>> = metas
            .iter()
            .filter(|m| listed(m))
            .fold(HashMap::new(), |mut acc, m| {
                acc.entry(m.harness).or_default().insert(m.id.as_str());
                acc
            });
        let before = self.len();
        for (h, sessions) in &mut self.sessions {
            sessions.retain(|id, _| keep.get(h).is_some_and(|ids| ids.contains(id.as_str())));
        }
        self.sessions.retain(|_, s| !s.is_empty());
        self.len() != before
    }

    /// Lee el archivo. Sin él, ilegible o de otra versión: vacío (se reconstruye).
    pub fn load(path: &Path) -> PromptIndex {
        let Ok(bytes) = std::fs::read(path) else {
            return PromptIndex::default();
        };
        Self::parse(&bytes).unwrap_or_else(|e| {
            crate::warn_log!("índice de prompts ilegible, se reconstruye: {e}");
            PromptIndex::default()
        })
    }

    /// Lo que hace `load` con el contenido: otra versión da vacío; las
    /// entradas que no se entienden se saltan.
    fn parse(bytes: &[u8]) -> serde_json::Result<PromptIndex> {
        let file = serde_json::from_slice::<DiskIn>(bytes)?;
        let mut index = PromptIndex::default();
        if file.version != VERSION {
            return Ok(index);
        }
        for (key, e) in file.sessions {
            let parsed = key.split_once(':').and_then(|(h, id)| {
                Some((Harness::parse(h)?, id.to_string(), Stamp::parse(&e.stamp)?))
            });
            if let Some((h, id, stamp)) = parsed {
                index
                    .sessions
                    .entry(h)
                    .or_default()
                    .insert(id, Entry::new(stamp, e.text.into()));
            }
        }
        Ok(index)
    }

    fn save(&self, path: &Path) -> anyhow::Result<()> {
        let sessions: BTreeMap<String, DiskOut> = self
            .sessions
            .iter()
            .flat_map(|(h, s)| {
                s.iter().map(move |(id, e)| {
                    (
                        format!("{}:{id}", h.id()),
                        DiskOut {
                            stamp: e.stamp.render(),
                            text: &e.text,
                        },
                    )
                })
            })
            .collect();
        let bytes = serde_json::to_vec(&DiskFile {
            version: VERSION,
            sessions,
        })?;
        crate::util::write_private(path, &bytes)
    }
}

/// `{"version":2,"sessions":{"<harness>:<id>":{"stamp":"…","text":"…"}}}`, con
/// `text` tal cual (se pliega al leerlo).
#[derive(Serialize)]
struct DiskFile<'a> {
    version: u32,
    sessions: BTreeMap<String, DiskOut<'a>>,
}

#[derive(Serialize)]
struct DiskOut<'a> {
    stamp: String,
    text: &'a str,
}

#[derive(Deserialize)]
struct DiskIn {
    version: u32,
    #[serde(default)]
    sessions: HashMap<String, DiskEntry>,
}

#[derive(Deserialize)]
struct DiskEntry {
    stamp: String,
    #[serde(default)]
    text: String,
}

/// Lector de los prompts de una sesión (en las pruebas, uno inventado).
type Reader = dyn Fn(&SessionMeta) -> anyhow::Result<Vec<String>>;

/// Arranca el hilo del índice. Devuelve por dónde mandarle las sesiones.
pub fn spawn(path: std::path::PathBuf, tx: Sender<WorkerMsg>) -> Sender<Vec<SessionMeta>> {
    let (metas_tx, metas_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("claunch-prompts".into())
        .spawn(move || run(&path, &metas_rx, &tx, &crate::handoff::user_prompts))
        .expect("no se pudo crear el hilo del índice de prompts");
    metas_tx
}

/// Bucle del hilo: con cada lista de sesiones, lee las que cambiaron, poda las
/// que ya no están y publica. Acaba cuando el worker o la interfaz se van.
fn run(path: &Path, metas: &Receiver<Vec<SessionMeta>>, tx: &Sender<WorkerMsg>, read: &Reader) {
    let mut index = PromptIndex::load(path);
    let publish =
        |index: &PromptIndex| tx.send(WorkerMsg::Prompts(Arc::new(index.clone()))).is_ok();
    if index.len() > 0 && !publish(&index) {
        return;
    }
    let mut unsaved = false;
    let mut saved_at: Option<Instant> = None;
    let mut save = |index: &PromptIndex, unsaved: &mut bool, force: bool| {
        if *unsaved && (force || saved_at.is_none_or(|t| t.elapsed() >= SAVE_EVERY)) {
            if let Err(e) = index.save(path) {
                crate::warn_log!("no se pudo guardar el índice de prompts: {e:#}");
            }
            saved_at = Some(Instant::now());
            *unsaved = false;
        }
    };
    loop {
        let mut latest = match metas.recv_timeout(SAVE_EVERY) {
            Ok(m) => m,
            // Sin novedades: lo pendiente de guardar ya puede ir a disco.
            Err(RecvTimeoutError::Timeout) => {
                save(&index, &mut unsaved, false);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Si el hilo va atrasado, solo cuenta la última lista.
        while let Ok(newer) = metas.try_recv() {
            latest = newer;
        }
        let mut changed = index.prune(&latest);
        unsaved |= changed | index.touch(&latest);
        let todo: Vec<SessionMeta> = index.stale(&latest).into_iter().cloned().collect();
        let started = Instant::now();
        let mut published = Instant::now();
        for m in &todo {
            match read(m) {
                Ok(prompts) => index.insert(m, &prompts),
                Err(e) => {
                    crate::warn_log!(
                        "índice de prompts: no se pudo leer la sesión {} {}: {e:#}",
                        m.harness.id(),
                        m.id
                    );
                    index.failed(m);
                }
            }
            changed = true;
            unsaved = true;
            if published.elapsed() >= PUBLISH_EVERY {
                if !publish(&index) {
                    return;
                }
                published = Instant::now();
                changed = false;
            }
            save(&index, &mut unsaved, false);
        }
        if todo.len() > 20 {
            crate::info_log!(
                "índice de prompts: {} sesiones leídas en {:.1} s",
                todo.len(),
                started.elapsed().as_secs_f64()
            );
        }
        if changed && !publish(&index) {
            return;
        }
        save(&index, &mut unsaved, false);
    }
    save(&index, &mut unsaved, true);
}

impl PromptIndex {
    /// Índice ya hecho, sin leer historiales: (agente, id, prompts). Lo usan la
    /// demo y las pruebas de la interfaz.
    pub fn with(sessions: &[(Harness, &str, &[&str])]) -> PromptIndex {
        let mut index = PromptIndex::default();
        for (h, id, prompts) in sessions {
            let meta = SessionMeta {
                harness: *h,
                id: (*id).into(),
                ..Default::default()
            };
            index.insert(
                &meta,
                &prompts.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
            );
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("prompts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn meta(h: Harness, id: &str, mtime_ms: i64, size: u64, prompts: u32) -> SessionMeta {
        SessionMeta {
            harness: h,
            id: id.into(),
            cwd: Some("/r".into()),
            has_messages: true,
            mtime_ms,
            size,
            prompts,
            ..Default::default()
        }
    }

    /// Lector inventado que apunta qué sesiones se leyeron.
    fn reader(
        prompts: &[(&str, &[&str])],
    ) -> (
        impl Fn(&SessionMeta) -> anyhow::Result<Vec<String>>,
        std::rc::Rc<RefCell<Vec<String>>>,
    ) {
        let table: HashMap<String, Vec<String>> = prompts
            .iter()
            .map(|(id, p)| (id.to_string(), p.iter().map(|s| s.to_string()).collect()))
            .collect();
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let seen = log.clone();
        let f = move |m: &SessionMeta| {
            seen.borrow_mut().push(m.id.clone());
            table
                .get(&m.id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("sesión inventada ilegible"))
        };
        (f, log)
    }

    /// Una pasada como la del hilo, sin hilo.
    fn pass(index: &mut PromptIndex, metas: &[SessionMeta], read: &Reader) {
        index.prune(metas);
        index.touch(metas);
        for m in index.stale(metas).into_iter().cloned().collect::<Vec<_>>() {
            match read(&m) {
                Ok(p) => index.insert(&m, &p),
                Err(_) => index.failed(&m),
            }
        }
    }

    #[test]
    fn builds_updates_and_prunes() {
        let (read, log) = reader(&[
            ("c1", &["Migración a Postgres", "añade índices"]),
            ("x1", &["Tests de integración"]),
            ("p1", &["algo"]),
        ]);
        let mut metas = vec![
            meta(Harness::Claude, "c1", 100, 5_000, 2),
            meta(Harness::Codex, "x1", 300, 9_000, 1),
            // Las ocultas y las vacías no se leen.
            SessionMeta {
                hidden: true,
                ..meta(Harness::Codex, "hija", 50, 10, 1)
            },
            SessionMeta {
                has_messages: false,
                ..meta(Harness::Pi, "p1", 50, 10, 0)
            },
        ];
        let mut index = PromptIndex::default();
        pass(&mut index, &metas, &read);
        // Plegado (sin tildes ni mayúsculas), unido por saltos de línea, la más reciente primero.
        assert_eq!(
            index.text(Harness::Claude, "c1"),
            Some("migracion a postgres\nanade indices")
        );
        assert_eq!(
            index.text(Harness::Codex, "x1"),
            Some("tests de integracion")
        );
        // Y tal cual, para enseñarlo.
        assert_eq!(
            index.original(Harness::Claude, "c1"),
            Some("Migración a Postgres\nañade índices")
        );
        assert_eq!(
            (index.len(), log.borrow().clone()),
            (2, vec!["x1".to_string(), "c1".to_string()])
        );

        // El agente respondió (el archivo creció) sin prompts nuevos: no se relee.
        log.borrow_mut().clear();
        metas[0] = meta(Harness::Claude, "c1", 200, 8_000, 2);
        pass(&mut index, &metas, &read);
        assert!(log.borrow().is_empty());
        assert_eq!(index.entry(&metas[0]).unwrap().stamp, Stamp::of(&metas[0]));
        // Un prompt más, o un archivo reescrito más corto: se relee.
        metas[0] = meta(Harness::Claude, "c1", 300, 9_000, 3);
        pass(&mut index, &metas, &read);
        metas[1] = meta(Harness::Codex, "x1", 400, 100, 1);
        pass(&mut index, &metas, &read);
        assert_eq!(log.borrow().clone(), ["c1", "x1"]);

        // Una sesión que ya no está se quita; una ilegible conserva lo que tenía.
        metas.remove(1);
        metas[0] = meta(Harness::Claude, "c1", 500, 9_500, 4);
        let (broken, _) = reader(&[]);
        pass(&mut index, &metas, &broken);
        assert_eq!((index.len(), index.text(Harness::Codex, "x1")), (1, None));
        assert_eq!(
            index.text(Harness::Claude, "c1"),
            Some("migracion a postgres\nanade indices")
        );
        // …y no se reintenta hasta que vuelva a cambiar.
        assert!(index.stale(&metas).is_empty());
    }

    #[test]
    fn huge_histories_keep_the_newest_text() {
        let old = "a".repeat(MAX_TEXT);
        let text = join_prompts(&[old, "ñandú reciente".into()]);
        assert_eq!(text.len(), MAX_TEXT);
        assert!(text.ends_with("\nñandú reciente") && text.starts_with('a'));
        // El corte respeta los caracteres de varios bytes (€ ocupa tres).
        let text = join_prompts(&["€".repeat(MAX_TEXT / 2)]);
        assert!(
            text.len() <= MAX_TEXT && text.len() > MAX_TEXT - 3 && text.chars().all(|c| c == '€')
        );
    }

    #[test]
    fn the_file_roundtrips_and_other_versions_are_dropped() {
        let dir = tmp("archivo");
        let path = dir.join("prompt-index.json");
        assert_eq!(
            PromptIndex::load(&path),
            PromptIndex::default(),
            "sin archivo, vacío"
        );
        let index = PromptIndex::with(&[
            (Harness::Claude, "c1", &["Uno", "dos"]),
            (Harness::Opencode, "ses_1", &["tres"]),
        ]);
        index.save(&path).unwrap();
        assert_eq!(PromptIndex::load(&path), index);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], 2);
        // En disco, tal cual; al leerlo se vuelve a plegar.
        assert_eq!(raw["sessions"]["claude:c1"]["text"], "Uno\ndos");
        assert_eq!(raw["sessions"]["opencode:ses_1"]["stamp"], "0:0:0");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // Otra versión (la 1 guardaba el texto plegado), basura o entradas que no
        // se entienden: se descartan (la basura, con `parse`: `load` lo apuntaría
        // en el claunch.log real).
        std::fs::write(
            &path,
            r#"{"version":1,"sessions":{"claude:c1":{"stamp":"1:2:3","text":"x"}}}"#,
        )
        .unwrap();
        assert_eq!(PromptIndex::load(&path).len(), 0);
        assert!(PromptIndex::parse(b"no es json").is_err());
        std::fs::write(&path, r#"{"version":2,"sessions":{"zzz:c1":{"stamp":"1:2:3","text":"x"},"claude:c2":{"stamp":"1:2","text":"y"},"pi:p1":{"stamp":"1:2:3","text":"Zeta"}}}"#).unwrap();
        let loaded = PromptIndex::load(&path);
        assert_eq!(
            (
                loaded.len(),
                loaded.text(Harness::Pi, "p1"),
                loaded.original(Harness::Pi, "p1")
            ),
            (1, Some("zeta"), Some("Zeta"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_thread_publishes_and_saves_on_exit() {
        let dir = tmp("hilo");
        let path = dir.join("prompt-index.json");
        // Historiales inventados de verdad, con el lector de los traspasos.
        let claude = dir.join("c1.jsonl");
        let line = serde_json::json!({"parentUuid": null, "type": "user", "uuid": "u1", "timestamp": "2026-01-02T10:00:00Z",
            "message": {"role": "user", "content": "Revisa la facturación inventada"}});
        std::fs::write(&claude, format!("{line}\n")).unwrap();
        let pi = dir.join("p1.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"p1","cwd":"/r"}"#.to_string(),
            serde_json::json!({"type": "message", "id": "a", "parentId": null, "message": {"role": "user", "content": "Ordena los scripts de despliegue"}}).to_string(),
        ];
        std::fs::write(&pi, lines.join("\n") + "\n").unwrap();
        let metas = vec![
            SessionMeta {
                file: claude,
                ..meta(Harness::Claude, "c1", 100, 10, 1)
            },
            SessionMeta {
                file: pi,
                ..meta(Harness::Pi, "p1", 200, 10, 1)
            },
        ];
        let (metas_tx, metas_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let p = path.clone();
        let worker =
            std::thread::spawn(move || run(&p, &metas_rx, &tx, &crate::handoff::user_prompts));
        metas_tx.send(metas).unwrap();
        let index = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkerMsg::Prompts(i) => i,
            _ => panic!("se esperaba el índice de prompts"),
        };
        assert_eq!(
            index.text(Harness::Claude, "c1"),
            Some("revisa la facturacion inventada")
        );
        assert_eq!(
            index.text(Harness::Pi, "p1"),
            Some("ordena los scripts de despliegue")
        );
        // Al irse el worker, guarda lo pendiente; al volver, lo publica nada más empezar.
        drop(metas_tx);
        worker.join().unwrap();
        assert_eq!(PromptIndex::load(&path), *index);
        let (_metas_tx, metas_rx) = mpsc::channel::<Vec<SessionMeta>>();
        let (tx, rx) = mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || run(&p, &metas_rx, &tx, &crate::handoff::user_prompts));
        assert!(
            matches!(rx.recv_timeout(Duration::from_secs(10)), Ok(WorkerMsg::Prompts(i)) if i.len() == 2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
