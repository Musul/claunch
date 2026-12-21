//! «Continuar en…» en la interfaz: el modal de la tecla `c`, la exportación
//! en segundo plano y las marcas de traspaso de las filas de sesión.
//!
//! Flujo: `c` → [`App::open_handoff`] (modal) → `⏎` lanza un hilo que exporta
//! el Markdown y rellena el primer prompt → [`App::poll_handoff`], en cada
//! `tick`, lo recoge y abre la sesión nueva con `execute` (es nueva: sin
//! guarda), que apunta el traspaso en el registro si el lanzamiento sale bien.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Weak};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::app::{
    App, LaunchRequest, Modal, Panel, Planned, Screen, SessRow, ToastKind, repo_and_agent,
};
use super::theme::*;
use super::widgets;
use crate::data::{Catalog, Session};
use crate::handoff::registry::{self, End, Link, Target};
use crate::handoff::template::Template;
use crate::handoff::{self, Exported};
use crate::harness::Harness;
use crate::launch::{LaunchItem, Mode, Terminal};
use crate::{paths, util};

/// Más allá de esto, mandar el historial entero a Pi (sin herramientas) se avisa.
const PI_INLINE_WARN: usize = 100 * 1024;

/// Estado del modal «Continuar en…».
#[derive(Debug)]
pub struct HandoffModal {
    /// Sesión de origen (por id: el catálogo puede cambiar con el modal abierto).
    pub id: String,
    pub from: Harness,
    pub title: String,
    /// Carpeta de la sesión, para mostrar.
    pub folder: String,
    /// Agentes que se pueden elegir (los instalados, también el de origen).
    pub agents: Vec<Harness>,
    pub agent: usize,
    pub template: Template,
    /// 0 = agente, 1 = primer prompt.
    pub focus: usize,
}

impl HandoffModal {
    pub fn dest(&self) -> Harness {
        self.agents[self.agent.min(self.agents.len() - 1)]
    }
}

/// Exportación en curso.
#[derive(Debug)]
struct Job {
    session: String,
    rx: Receiver<anyhow::Result<Exported>>,
    dest: Harness,
    cwd: PathBuf,
    label: String,
    title: String,
}

/// Lo que el traspaso guarda entre teclas y `tick`. Vive en `App::handoff`.
#[derive(Debug)]
pub struct HandoffState {
    /// Carpeta de traspasos y del registro (las pruebas ponen una temporal).
    pub base: PathBuf,
    jobs: Vec<Job>,
    /// Último catálogo con el que se puso al día el registro.
    seen: Weak<Catalog>,
    /// Ya se vio reindexar (o pasar un catálogo): el siguiente es completo.
    /// El primero que manda el worker es el índice guardado en disco, que
    /// puede no tener las sesiones más recientes (se guarda cada 20 s) ni las
    /// de un agente recién activado, y con él se podarían enlaces vivos.
    indexed: bool,
}

impl Default for HandoffState {
    fn default() -> Self {
        HandoffState {
            base: paths::handoff_dir(),
            jobs: Vec::new(),
            seen: Weak::new(),
            indexed: false,
        }
    }
}

#[cfg(test)]
impl HandoffState {
    pub fn exporting(&self) -> bool {
        !self.jobs.is_empty()
    }
}

impl App {
    /// Abre «Continuar en…» para la sesión `i` del catálogo.
    pub(crate) fn open_handoff(&mut self, i: usize) {
        let Some(s) = self.catalog.sessions.get(i) else {
            return;
        };
        if !s.cwd_exists {
            let msg = format!("La carpeta {} ya no existe", paths::display(&s.launch_cwd));
            self.toast(ToastKind::Error, msg);
            return;
        }
        let agents = self.installed();
        if agents.is_empty() {
            self.toast(
                ToastKind::Error,
                "No hay ningún agente instalado en el que continuar",
            );
            return;
        }
        if self.handoff.jobs.iter().any(|j| j.session == s.meta.id) {
            let msg = format!(
                "Ya se está exportando «{}»",
                util::truncate(s.meta.title(), 40)
            );
            self.toast(ToastKind::Info, msg);
            return;
        }
        let from = s.meta.harness;
        // Empieza en el primero distinto del origen; el de origen también vale (sesión limpia).
        let agent = agents.iter().position(|h| *h != from).unwrap_or(0);
        let modal = HandoffModal {
            id: s.meta.id.clone(),
            from,
            title: s.meta.title().to_string(),
            folder: paths::display(&s.launch_cwd),
            agents,
            agent,
            // La demo no lee nada real: ni siquiera la última plantilla elegida.
            template: if self.demo {
                Template::default()
            } else {
                registry::load(&self.handoff.base).last_template
            },
            focus: 0,
        };
        self.open_modal(Modal::Handoff(modal));
    }

    /// Tecla con el modal abierto. El modal llega fuera de `self.modal`: para
    /// seguir abierto hay que volver a ponerlo; si no, se cierra.
    pub(crate) fn handoff_key(&mut self, mut m: HandoffModal, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                self.start_handoff(m);
                return;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                m.focus = 1 - m.focus.min(1)
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                let back = key.code == KeyCode::Left;
                if m.focus == 0 {
                    let n = m.agents.len();
                    m.agent = if back {
                        (m.agent + n - 1) % n
                    } else {
                        (m.agent + 1) % n
                    };
                } else {
                    m.template = if m.template == Template::Summary {
                        Template::PathOnly
                    } else {
                        Template::Summary
                    };
                }
            }
            _ => {}
        }
        self.modal = Some(Modal::Handoff(m));
    }

    /// `⏎` en el modal: prepara la exportación y la lanza en un hilo.
    fn start_handoff(&mut self, m: HandoffModal) {
        let Some(s) = self.catalog.session(&m.id).cloned() else {
            self.toast(ToastKind::Error, "Esa sesión ya no está en el catálogo");
            return;
        };
        let dest = m.dest();
        if self.demo {
            self.toast(
                ToastKind::Info,
                format!(
                    "Modo demo: aquí se continuaría «{}» en {}",
                    util::truncate(&m.title, 30),
                    dest.label()
                ),
            );
            return;
        }
        let cmd = match self.env.as_ref().map_err(String::clone).and_then(|e| {
            e.command(dest)
                .map(<[String]>::to_vec)
                .map_err(|e| format!("{e:#}"))
        }) {
            Ok(c) => c,
            Err(e) => {
                self.toast(ToastKind::Error, format!("No se pudo abrir: {e}"));
                return;
            }
        };
        // Se decide aquí, antes de rellenar la plantilla: el spec ya recibe los argumentos hechos.
        let one_line = handoff::launch::newlines_blocked(&cmd);
        if one_line && m.template == Template::Summary {
            let program = cmd[0]
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&cmd[0])
                .to_string();
            self.toast(ToastKind::Warn, format!("{program} no admite saltos de línea: el primer prompt irá en una línea, solo con la ruta del archivo"));
        }
        let label = self
            .catalog
            .repo(&s.repo_key)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let req = handoff::Request {
            meta: s.meta.clone(),
            title: m.title.clone(),
            folder: s.launch_cwd.to_string_lossy().into_owned(),
            dest,
            language_instruction: self.cfg.language.instruction(),
            template: m.template,
            one_line,
            base: self.handoff.base.clone(),
            now_ms: self.now_ms(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        // Un fallo del lector llega como error, sin pasar por el gancho de
        // pánico de la TUI (restauraría la terminal con la interfaz en marcha).
        handoff::quiet_isolated_panics();
        std::thread::spawn(move || {
            let _ = tx.send(handoff::isolated(|| handoff::export(&req)));
        });
        self.handoff.jobs.push(Job {
            session: m.id,
            rx,
            dest,
            cwd: s.launch_cwd.clone(),
            label,
            title: m.title,
        });
        self.toast(ToastKind::Info, "Exportando la conversación…");
    }

    /// Recoge las exportaciones terminadas y lanza su sesión; con un catálogo
    /// nuevo, une y poda el registro. Se llama en cada `tick`.
    pub(crate) fn poll_handoff(&mut self) {
        let mut i = 0;
        while i < self.handoff.jobs.len() {
            let result = match self.handoff.jobs[i].rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("la exportación se interrumpió"))
                }
            };
            let job = self.handoff.jobs.remove(i);
            match result {
                Ok(ex) => self.launch_handoff(job, ex),
                Err(e) => self.toast(ToastKind::Error, format!("No se pudo exportar: {e:#}")),
            }
        }
        // El registro solo lo escribe la interfaz, y solo con un catálogo
        // completo nuevo. El worker manda primero el índice de disco y, tras
        // reindexar (siempre con avisos de progreso), el completo.
        if self.progress.is_some() {
            // Reindexando: el catálogo de ahora es el de antes; el próximo vale.
            self.handoff.indexed = true;
            return;
        }
        let fresh = !std::ptr::eq(self.handoff.seen.as_ptr(), Arc::as_ptr(&self.catalog));
        if !self.loaded || !fresh {
            return;
        }
        self.handoff.seen = Arc::downgrade(&self.catalog);
        // El primero sin haber visto reindexar puede ser el de disco: se
        // espera al siguiente (si llegaron los dos juntos, solo se retrasa).
        if !std::mem::replace(&mut self.handoff.indexed, true) {
            return;
        }
        if !self.read_only && !self.demo && self.dry_run.is_none() {
            let scanned: Vec<Harness> = Harness::ALL
                .into_iter()
                .filter(|h| self.cfg.harness_enabled(*h))
                .collect();
            if let Err(e) =
                registry::reconcile(&self.handoff.base, &self.catalog, self.now_ms(), &scanned)
            {
                crate::warn_log!("traspaso: no se pudo poner al día el registro: {e:#}");
            }
        }
    }

    /// Abre la sesión nueva del destino con el primer prompt.
    fn launch_handoff(&mut self, job: Job, ex: Exported) {
        let dest = job.dest;
        // Sin modelo ni permisos en el modal: los predeterminados del destino.
        let mut opts = self.cfg.harness_defaults(dest);
        // Con nombre, el agente la guarda ya con el título del origen. Uno que
        // empiece por `-` o `@` se tomaría por una opción o un archivo.
        if dest.info().name && !job.title.starts_with(['-', '@']) {
            opts.name = Some(job.title.clone());
        }
        if handoff::launch::pi_without_tools(dest, &opts) && ex.bytes > PI_INLINE_WARN {
            let size = util::human_size(ex.bytes as u64);
            self.toast(
                ToastKind::Warn,
                format!(
                    "Pi está sin herramientas: el historial entero ({size}) va en su primer mensaje"
                ),
            );
        }
        if ex.unlinked {
            let msg = format!(
                "Con una carpeta de datos tan larga, la sesión nueva de {} no quedará marcada como continuación de esta",
                dest.label()
            );
            self.toast(ToastKind::Warn, msg);
        }
        let title = format!(
            "{} · ↪ {}",
            repo_and_agent(&job.label, dest),
            util::truncate(&job.title, 28)
        );
        let planned = Planned {
            cwd: job.cwd,
            label: job.label,
            title,
            harness: dest,
            lead: false,
            file: None,
            shell: self.default_shell(),
            tab_color: Some(self.tab_color(dest)),
            fixed_title: false,
            mode: Mode::New,
            opts,
            first_prompt: Some(ex.first),
            intercom_set_token: None,
        };
        let (placement, mut here) = self.single_placement();
        // Sin tmux ni escritorio gráfico (p. ej. por SSH fuera de tmux) no hay
        // dónde abrir pestañas, y este modal no pregunta el destino: se abre en
        // esta terminal en vez de fallar con el Markdown ya exportado.
        if matches!(&self.env, Ok(e) if e.terminal == Terminal::Unavailable) {
            here = true;
        }
        let label = format!("{} en {}", util::truncate(&job.title, 40), dest.label());
        self.execute(LaunchRequest {
            label,
            items: vec![planned],
            placement,
            here,
        });
    }

    /// Apunta en el registro los traspasos de una petición ya lanzada (C-7).
    pub(crate) fn record_handoffs(&mut self, req: &LaunchRequest, items: &[LaunchItem]) {
        if self.read_only || self.demo || self.dry_run.is_some() {
            return;
        }
        for (p, it) in req.items.iter().zip(items) {
            let Some(fp) = &p.first_prompt else { continue };
            let link = Link {
                token: fp.token.clone(),
                created_ms: self.now_ms(),
                from: End {
                    harness: fp.from.0,
                    id: fp.from.1.clone(),
                },
                to: Target {
                    harness: p.harness,
                    id: it.session_id.clone(),
                },
            };
            if let Err(e) = registry::record(&self.handoff.base, link, fp.template) {
                crate::warn_log!("traspaso: no se pudo apuntar en el registro: {e:#}");
            }
        }
    }
}

/// Dibuja el modal y devuelve su rectángulo (para el efecto de apertura).
pub(super) fn draw_modal(f: &mut Frame, area: Rect, app: &App, m: &HandoffModal) -> Rect {
    const W: u16 = 72;
    let inner_w = (W as usize)
        .saturating_sub(6)
        .min(area.width.saturating_sub(8) as usize);
    let dest = m.dest();
    let mut warnings: Vec<String> = Vec::new();
    if dest == Harness::Opencode {
        let log = paths::display(&Harness::Opencode.home().join("log"));
        warnings.push(format!(
            "⚠ opencode copia el primer prompt en su log ({log})."
        ));
    }
    if handoff::launch::pi_without_tools(dest, &app.cfg.harness_defaults(dest)) {
        warnings
            .push("⚠ Pi está sin herramientas: el archivo entero va en su primer mensaje.".into());
    }
    let explain = format!(
        "Se exporta la conversación completa (se borra a los 30 días) y se abre una sesión nueva de {} en la misma carpeta, con sus predeterminados.",
        dest.label()
    );
    let mut lines = vec![
        Line::from(Span::styled(
            util::truncate_left(&format!("desde {} · {}", m.from.label(), m.folder), inner_w),
            faint(),
        )),
        Line::raw(""),
    ];
    let field = |focused: bool, label: &str, value: &str, style: Style, cycle: bool| {
        let arrows = focused && cycle;
        // El valor cabe en lo que dejan el gutter, el rótulo y las flechas del
        // ciclo; si no, se recorta con «…» (en 64 columnas no cabe entero).
        let value = Span::styled(
            util::truncate(
                value,
                inner_w.saturating_sub(17 + if arrows { 4 } else { 0 }),
            ),
            style,
        );
        let mut spans = vec![
            Span::styled(if focused { "▌ " } else { "  " }, accent()),
            Span::styled(
                format!("{label:<15}"),
                if focused { bold(ACCENT) } else { dim() },
            ),
        ];
        if arrows {
            spans.push(Span::styled("‹ ", accent()));
            spans.push(value.patch_style(Modifier::BOLD));
            spans.push(Span::styled(" ›", accent()));
        } else {
            spans.push(value);
        }
        Line::from(spans)
    };
    lines.push(field(
        m.focus == 0,
        "Agente",
        dest.label(),
        Style::new().fg(harness_color(dest)),
        m.agents.len() > 1,
    ));
    lines.push(field(
        m.focus == 1,
        "Primer prompt",
        m.template.label(),
        text(),
        true,
    ));
    lines.push(Line::raw(""));
    for w in &warnings {
        for l in wrap(w, inner_w) {
            lines.push(Line::from(Span::styled(l, Style::new().fg(AMBER))));
        }
    }
    for l in wrap(&explain, inner_w) {
        lines.push(Line::from(Span::styled(l, dim())));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            format!("  ⏎ Continuar en {}  ", dest.label()),
            Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled("  esc Cancelar  ", Style::new().fg(TEXT_DIM).bg(SURFACE_HI)),
    ]));
    let rect = widgets::centered(area, W, lines.len() as u16 + 4);
    let room = (W as usize).saturating_sub(22);
    let title = Line::from(vec![
        Span::styled(" ↪ ", bold(ACCENT)),
        Span::styled(
            format!("Continuar en… · «{}» ", util::truncate(&m.title, room)),
            bold(TEXT),
        ),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

/// Reparte un texto en líneas de `width` columnas, por palabras.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && util::width(&line) + 1 + util::width(word) > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// Atajos del pie con el modal abierto.
pub(super) fn modal_hints(_app: &App, _m: &HandoffModal) -> Vec<(&'static str, &'static str)> {
    vec![
        ("↑↓", "campo"),
        ("←→", "cambiar"),
        ("⏎", "continuar"),
        ("esc", "cancelar"),
    ]
}

/// Atajo que se añade al pie de las pantallas (delante de `?` o de `esc`):
/// solo cuando lo seleccionado es una sesión.
pub(super) fn footer_hint(app: &App) -> Option<(&'static str, &'static str)> {
    selected_session(app).then_some(("c", "continuar en…"))
}

fn selected_session(app: &App) -> bool {
    match app.stack.last() {
        None => {
            app.home.focus == Panel::Recents
                && !app.home.filter.editing
                && app
                    .recent_rows(app.home.filter.text())
                    .get(app.home.recents.idx)
                    .is_some()
        }
        Some(Screen::Repo {
            key,
            list,
            filter,
            pick: None,
        }) => {
            !filter.editing
                && matches!(
                    app.session_rows(key, filter.text(), false).get(list.idx),
                    Some(SessRow::Session(_))
                )
        }
        Some(Screen::Map { sel: Some(k), .. }) => k
            .strip_prefix("s:")
            .is_some_and(|id| app.catalog.by_id.contains_key(id)),
        _ => false,
    }
}

/// Líneas que se añaden al grupo «Sesiones» de la ayuda.
pub(super) fn help_keys() -> &'static [(&'static str, &'static str)] {
    &[("c", "continuar la sesión en otro agente")]
}

/// Marcas de la segunda línea de una fila de sesión («↪ desde claude»,
/// «→ continuada en codex, pi»), delante del resto de metadatos. Cada marca es
/// un grupo de tramos: la fila pone su separador entre marcas, no dentro, y
/// así cada agente de «continuada en» lleva su color.
pub(super) fn badges(_app: &App, s: &Session) -> Vec<Vec<Span<'static>>> {
    let mut out = Vec::new();
    if let Some(h) = s.handoff.from {
        out.push(vec![Span::styled(
            format!("↪ desde {}", h.tag()),
            Style::new().fg(harness_color(h)),
        )]);
    }
    if let Some((first, rest)) = s.handoff.to.split_first() {
        // El rótulo va con el primer agente: con un solo destino, la marca entera en su color.
        let mut spans = vec![Span::styled(
            format!("→ continuada en {}", first.tag()),
            Style::new().fg(harness_color(*first)),
        )];
        for h in rest {
            spans.push(Span::styled(", ", faint()));
            spans.push(Span::styled(h.tag(), Style::new().fg(harness_color(*h))));
        }
        out.push(spans);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{GuardChoice, GuardModal};
    use crate::ui::testutil::*;
    use std::time::{Duration, Instant};

    /// Carpeta de traspasos temporal: la exportación nunca escribe en la de datos real.
    fn isolate(app: &mut App, name: &str) -> PathBuf {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("handoff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        app.handoff.base = base.clone();
        base
    }

    /// Los `SessionMeta` de `testutil` apuntan a archivos que no existen: se escribe uno inventado.
    fn write_claude_session(app: &App, id: &str) {
        let s = app.catalog.session(id).unwrap();
        let lines = [
            serde_json::json!({"parentUuid": null, "type": "user", "uuid": "u1", "timestamp": "2026-01-02T10:00:00Z", "message": {"role": "user", "content": "arregla el login inventado"}}),
            serde_json::json!({"parentUuid": "u1", "type": "assistant", "uuid": "a1", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "Hecho."}]}}),
        ];
        std::fs::create_dir_all(s.meta.file.parent().unwrap()).unwrap();
        std::fs::write(
            &s.meta.file,
            lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
        )
        .unwrap();
    }

    fn modal(app: &App) -> &HandoffModal {
        match &app.modal {
            Some(Modal::Handoff(m)) => m,
            _ => panic!("se esperaba el modal «Continuar en…»"),
        }
    }

    fn wait_launch(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.handoff.exporting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            app.tick();
        }
        assert!(!app.handoff.exporting(), "la exportación no terminó");
    }

    #[test]
    fn c_opens_the_modal_and_enter_exports_and_launches() {
        let (mut app, _a, beta) = mixed("traspaso-flujo");
        let base = isolate(&mut app, "flujo");
        write_claude_session(&app, "s3");
        app.on_key(ch('2')); // Recientes: x1 (Codex), s3 (Claude)…
        app.on_key(key(KeyCode::Down));
        assert_eq!(footer_hint(&app), Some(("c", "continuar en…")));
        app.on_key(ch('c'));
        let m = modal(&app);
        assert_eq!((m.id.as_str(), m.from), ("s3", Harness::Claude));
        // Empieza en el primero distinto del origen; el de origen también se ofrece.
        assert_eq!(m.dest(), Harness::Codex);
        assert_eq!(m.agents, Harness::ALL);
        assert_eq!(m.template, Template::Summary);
        app.on_key(key(KeyCode::Right)); // → opencode
        assert_eq!(modal(&app).dest(), Harness::Opencode);
        app.on_key(key(KeyCode::Left)); // ← Codex
        app.on_key(ch('q')); // `q` no sale de claunch con el modal abierto
        assert!(!app.quit && app.modal.is_some());
        app.on_key(key(KeyCode::Enter));
        assert!(app.modal.is_none() && app.handoff.exporting());
        wait_launch(&mut app);
        let (items, _, _) = &launched(&app)[0];
        let it = &items[0];
        assert_eq!(it.harness, Harness::Codex);
        assert!(it.first_prompt);
        assert_eq!(it.cwd, Harness::Codex.launch_cwd(&beta));
        assert!(
            it.title
                .starts_with(&repo_and_agent("beta", Harness::Codex))
                && it.title.contains("↪ Beta reciente"),
            "{}",
            it.title
        );
        // Sesión nueva de Codex y, al final, `--` y el prompt con la ruta del Markdown.
        let n = it.args.len();
        assert_eq!(it.args[n - 2], "--");
        let prompt = &it.args[n - 1];
        let file = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .find(|e| e.path().is_dir())
            .unwrap()
            .path()
            .join(handoff::FILE_NAME);
        assert!(
            prompt
                .lines()
                .next()
                .unwrap()
                .contains(&file.display().to_string()),
            "{prompt}"
        );
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("arregla el login inventado")
        );
        // Con `dry_run` no se escribe el registro.
        assert!(!registry::path(&base).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn manual_handoff_carries_the_language_instruction() {
        let (mut app, _a, _b) = mixed("traspaso-idioma");
        let base = isolate(&mut app, "idioma");
        write_claude_session(&app, "s3");
        app.cfg.language = crate::config::LanguageConfig {
            response_locale: "es-VE".into(),
            enforce: true,
            auto_translate: false,
            provider: None,
        };
        let instruction = app.cfg.language.instruction().unwrap();
        app.on_key(ch('2')); // Recientes
        app.on_key(key(KeyCode::Down)); // s3
        app.on_key(ch('c'));
        app.on_key(key(KeyCode::Enter));
        wait_launch(&mut app);
        let it = &launched(&app)[0].0[0];
        let prompt = it.args.last().unwrap();
        assert!(prompt.ends_with(&format!("\n\n{instruction}")), "{prompt}");
        let dir = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .find(|e| e.path().is_dir())
            .unwrap()
            .path();
        let checkpoint: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("checkpoint.json")).unwrap()).unwrap();
        assert_eq!(checkpoint["language_instruction"], instruction.as_str());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn claude_destination_gets_add_dir_and_its_name() {
        let (mut app, _a, _b) = mixed("traspaso-claude");
        let base = isolate(&mut app, "claude");
        write_claude_session(&app, "s3");
        let i = app.catalog.by_id["s3"];
        app.open_handoff(i);
        // Hasta Claude (el mismo agente: sesión nueva y limpia).
        while modal(&app).dest() != Harness::Claude {
            app.on_key(key(KeyCode::Right));
        }
        app.on_key(key(KeyCode::Down));
        app.on_key(ch(' ')); // solo la ruta
        assert_eq!(modal(&app).template, Template::PathOnly);
        app.on_key(key(KeyCode::Enter));
        wait_launch(&mut app);
        let it = &launched(&app)[0].0[0];
        assert_eq!(it.harness, Harness::Claude);
        assert!(
            it.session_id.is_some(),
            "Claude fija el id de la sesión nueva"
        );
        assert!(
            it.args
                .windows(2)
                .any(|w| w[0] == "-n" && w[1] == "Beta reciente")
        );
        let n = it.args.len();
        assert!(it.args[n - 3].starts_with("--add-dir=") && it.args[n - 2] == "--");
        assert!(!it.args[n - 1].contains('\n'), "plantilla de una línea");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn without_anywhere_to_open_tabs_it_opens_in_this_terminal() {
        let (mut app, _a, _b) = mixed("traspaso-sin-terminal");
        let base = isolate(&mut app, "sin-terminal");
        write_claude_session(&app, "s3");
        // Lanzamiento de verdad (sin `dry_run`) en un entorno sin tmux ni
        // escritorio, como por SSH; el destino por defecto es «pestaña».
        app.dry_run = None;
        assert!(matches!(&app.env, Ok(e) if e.terminal == Terminal::Unavailable));
        let i = app.catalog.by_id["s3"];
        app.open_handoff(i);
        app.on_key(key(KeyCode::Enter));
        wait_launch(&mut app);
        let it = app.run_here.take().expect("se abre en esta terminal");
        assert_eq!(it.harness, Harness::Codex);
        assert!(it.first_prompt);
        assert!(
            !app.toasts
                .iter()
                .any(|t| t.text.starts_with("No se pudo abrir")),
            "{:?}",
            app.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn export_errors_toast_and_do_not_launch() {
        let (mut app, _a, _b) = mixed("traspaso-error");
        let base = isolate(&mut app, "error");
        // s1 apunta a un archivo que no existe.
        let i = app.catalog.by_id["s1"];
        app.open_handoff(i);
        app.on_key(key(KeyCode::Enter));
        wait_launch(&mut app);
        assert!(launched(&app).is_empty());
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text.starts_with("No se pudo exportar"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn guard_offers_continue_only_for_a_single_session() {
        let (mut app, _a, _b) = mixed("traspaso-guarda");
        isolate(&mut app, "guarda");
        let mut live = std::collections::HashMap::new();
        live.insert(
            "x1".to_string(),
            crate::data::LiveSession {
                harness: Harness::Codex,
                pid: 9,
                session_id: "x1".into(),
                entrypoint: "cli".into(),
                ..Default::default()
            },
        );
        app.live = Arc::new(live);
        app.on_key(ch('2')); // x1 es la más reciente
        app.on_key(key(KeyCode::Enter));
        let Some(Modal::Guard(g)) = &app.modal else {
            panic!("se esperaba la guarda")
        };
        assert!(g.choices().contains(&GuardChoice::Continue));
        app.on_key(ch('c'));
        assert_eq!(modal(&app).id, "x1");
        app.modal = None;
        // Una sola sesión: «Continuar en…» va antes de cancelar, con fork o sin él.
        let one = |app: &App, can_fork: bool| GuardModal {
            request: LaunchRequest {
                label: "x1".into(),
                items: vec![app.planned_for_session(app.catalog.by_id["x1"], Default::default())],
                placement: crate::launch::Placement::NewTab,
                here: false,
            },
            conflicts: Vec::new(),
            choice: 0,
            can_fork,
        };
        use GuardChoice::{Cancel, Continue, Fork, OpenAnyway};
        assert_eq!(
            one(&app, true).choices(),
            [Fork, OpenAnyway, Continue, Cancel]
        );
        assert_eq!(one(&app, false).choices(), [OpenAnyway, Continue, Cancel]);
        // Con un set (varias sesiones) no se ofrece.
        let p = app.planned_for_session(app.catalog.by_id["x1"], Default::default());
        let q = app.planned_for_session(app.catalog.by_id["s3"], Default::default());
        let g = GuardModal {
            request: LaunchRequest {
                label: "set".into(),
                items: vec![p, q],
                placement: crate::launch::Placement::NewTab,
                here: false,
            },
            conflicts: Vec::new(),
            choice: 0,
            can_fork: true,
        };
        assert!(!g.choices().contains(&GuardChoice::Continue));
        let one = app.planned_for_session(app.catalog.by_id["x1"], Default::default());
        let set = crate::launch::Placement::Set(
            crate::config::SetLayout::Tabs,
            crate::config::SetWindow::New,
            crate::config::PaneArrangement::Tiled,
            60,
        );
        let g = GuardModal {
            request: LaunchRequest {
                label: "set".into(),
                items: vec![one],
                placement: set,
                here: false,
            },
            conflicts: Vec::new(),
            choice: 0,
            can_fork: true,
        };
        assert!(!g.choices().contains(&GuardChoice::Continue));
    }

    #[test]
    fn missing_folder_no_agents_and_repeated_c() {
        let (mut app, _a, _b) = mixed("traspaso-avisos");
        isolate(&mut app, "avisos");
        let i = app.catalog.by_id["s3"];
        Arc::get_mut(&mut app.catalog).unwrap().sessions[i].cwd_exists = false;
        app.open_handoff(i);
        assert!(app.modal.is_none() && app.toasts.iter().any(|t| t.text.contains("ya no existe")));
        Arc::get_mut(&mut app.catalog).unwrap().sessions[i].cwd_exists = true;
        app.env = Ok(test_env(&[]));
        app.open_handoff(i);
        assert!(app.modal.is_none() && app.toasts.iter().any(|t| t.text.contains("ningún agente")));
        // Una exportación en curso de la misma sesión: no se abre otra.
        app.env = Ok(test_env(&Harness::ALL));
        let (_tx, rx) = std::sync::mpsc::channel();
        app.handoff.jobs.push(Job {
            session: "s3".into(),
            rx,
            dest: Harness::Pi,
            cwd: PathBuf::new(),
            label: String::new(),
            title: String::new(),
        });
        app.open_handoff(i);
        assert!(
            app.modal.is_none()
                && app
                    .toasts
                    .iter()
                    .any(|t| t.text.starts_with("Ya se está exportando"))
        );
    }

    #[test]
    fn a_launch_is_recorded_and_only_a_reindexed_catalog_reconciles() {
        let (mut app, _a, _b) = mixed("traspaso-registro");
        let base = isolate(&mut app, "registro");
        // Escribe de verdad (en la carpeta temporal): sin `dry_run` ni solo lectura.
        app.dry_run = None;
        app.read_only = false;
        let token = "0123456789abcdef0123456789abcdef";
        let dir = base.join(token);
        let first = handoff::FirstPrompt {
            text: "Continúa una sesión inventada".into(),
            file: dir.join(handoff::FILE_NAME),
            dir,
            token: token.into(),
            from: (Harness::Claude, "s3".into()),
            template: Template::PathOnly,
        };
        let mut p = app.planned_for_session(app.catalog.by_id["s3"], Default::default());
        (p.harness, p.mode, p.first_prompt) = (Harness::Pi, Mode::New, Some(first));
        // «Esta terminal»: el lanzamiento sale bien sin abrir nada.
        app.execute(LaunchRequest {
            label: "s3".into(),
            items: vec![p],
            placement: crate::launch::Placement::NewTab,
            here: true,
        });
        let it = app.run_here.take().expect("se abre en esta terminal");
        let reg = registry::load(&base);
        assert_eq!(reg.last_template, Template::PathOnly);
        assert_eq!(reg.links.len(), 1);
        let l = &reg.links[0];
        assert_eq!(
            (
                l.token.as_str(),
                l.from.harness,
                l.from.id.as_str(),
                l.to.harness
            ),
            (token, Harness::Claude, "s3", Harness::Pi)
        );
        assert!(
            l.to.id.is_some() && l.to.id == it.session_id,
            "Pi fija el id de la sesión nueva"
        );
        // Un destino de Codex aún sin identificar, con su token en el primer prompt.
        let pending = "fedcba9876543210fedcba9876543210";
        let link = Link {
            token: pending.into(),
            created_ms: app.now_ms(),
            from: End {
                harness: Harness::Claude,
                id: "s3".into(),
            },
            to: Target {
                harness: Harness::Codex,
                id: None,
            },
        };
        registry::record(&base, link, Template::PathOnly).unwrap();
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let meta = |h: Harness, id: &str, first: Option<String>| crate::data::SessionMeta {
            harness: h,
            id: id.into(),
            file: format!("{id}.jsonl").into(),
            cwd: Some(cwd.clone()),
            first_prompt: first,
            has_messages: true,
            ..Default::default()
        };
        // Primero llega el índice de disco, anterior a las dos sesiones: no se poda nada.
        app.catalog = Arc::new(Catalog::build(&[meta(Harness::Claude, "vieja", None)], &[]));
        app.poll_handoff();
        assert_eq!(registry::load(&base).links.len(), 2);
        // Reindexando: tampoco.
        app.progress = Some((1, 3));
        app.poll_handoff();
        assert_eq!(registry::load(&base).links.len(), 2);
        // El catálogo completo une el de Codex por su token.
        let codex_first = format!(
            "Continúa una sesión empezada en Claude Code: lee {}",
            base.join(pending).join(handoff::FILE_NAME).display()
        );
        let metas = [
            meta(Harness::Claude, "s3", None),
            meta(Harness::Codex, "x9", Some(codex_first)),
            meta(Harness::Pi, it.session_id.as_deref().unwrap(), None),
        ];
        app.progress = None;
        app.catalog = Arc::new(Catalog::build(&metas, &[]));
        app.poll_handoff();
        let reg = registry::load(&base);
        assert_eq!(reg.links.len(), 2);
        assert_eq!(
            reg.links
                .iter()
                .find(|l| l.token == pending)
                .unwrap()
                .to
                .id
                .as_deref(),
            Some("x9")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_demo_does_not_read_the_registry() {
        let (mut app, _a, _b) = mixed("traspaso-demo");
        let base = isolate(&mut app, "demo");
        let link = Link {
            token: "t".into(),
            created_ms: 1,
            from: End {
                harness: Harness::Claude,
                id: "s3".into(),
            },
            to: Target {
                harness: Harness::Pi,
                id: None,
            },
        };
        registry::record(&base, link, Template::PathOnly).unwrap();
        let i = app.catalog.by_id["s3"];
        app.open_handoff(i);
        assert_eq!(
            modal(&app).template,
            Template::PathOnly,
            "fuera de la demo, la última elegida"
        );
        app.modal = None;
        app.demo = true;
        app.open_handoff(i);
        assert_eq!(modal(&app).template, Template::default());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn badges_and_modal_render() {
        let (mut app, _a, _b) = mixed("traspaso-marcas");
        isolate(&mut app, "marcas");
        {
            let c = Arc::get_mut(&mut app.catalog).unwrap();
            let x = c.by_id["x1"];
            c.sessions[x].handoff.from = Some(Harness::Claude);
            let s = c.by_id["s3"];
            c.sessions[s].handoff.to = vec![Harness::Codex, Harness::Pi];
        }
        app.on_key(ch('2'));
        let buf = render(&mut app, 140, 40);
        let all: String = (0..40)
            .map(|y| row_text(&buf, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("↪ desde claude"), "{all}");
        assert!(all.contains("→ continuada en codex, pi"), "{all}");
        // Cada agente de «continuada en» con su color.
        let s = app.catalog.session("s3").unwrap().clone();
        let colors: Vec<_> = badges(&app, &s)[0]
            .iter()
            .filter(|sp| sp.content != ", ")
            .map(|sp| sp.style.fg)
            .collect();
        assert_eq!(
            colors,
            [
                Some(harness_color(Harness::Codex)),
                Some(harness_color(Harness::Pi))
            ]
        );
        // El modal, con el aviso de opencode.
        let i = app.catalog.by_id["s3"];
        app.open_handoff(i);
        app.on_key(key(KeyCode::Right));
        let buf = render(&mut app, 140, 40);
        let all: String = (0..40)
            .map(|y| row_text(&buf, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("Continuar en… · «Beta reciente»"), "{all}");
        assert!(
            all.contains("Agente")
                && all.contains("opencode")
                && all.contains("inicio + últimos turnos + ruta del archivo")
        );
        assert!(all.contains("⚠ opencode copia el primer prompt en su log"));
        assert!(all.contains("⏎ Continuar en opencode"));
        assert!(all.contains(" ⏎  continuar "), "pie del modal: {all}");
        // Cabe en la pantalla mínima.
        let small = render(&mut app, 64, 18);
        assert!((0..18).any(|y| row_text(&small, y).contains("Agente")));
    }

    /// Lo que sigue a `after` en la primera fila que lo contiene, hasta el marco del modal.
    fn after_in_modal(app: &mut App, w: u16, h: u16, after: &str) -> String {
        let buf = render(app, w, h);
        let row = (0..h)
            .map(|y| row_text(&buf, y))
            .find(|r| r.contains(after))
            .unwrap_or_else(|| panic!("sin «{after}» a {w}×{h}"));
        row.split_once(after)
            .unwrap()
            .1
            .split('│')
            .next()
            .unwrap()
            .trim_end()
            .to_string()
    }

    #[test]
    fn at_64_columns_the_modal_and_the_guard_cut_with_an_ellipsis() {
        let (mut app, _a, _b) = mixed("traspaso-estrecho");
        isolate(&mut app, "estrecho");
        let full = Template::Summary.label();
        app.open_handoff(app.catalog.by_id["s3"]);
        assert_eq!(
            after_in_modal(&mut app, 80, 24, "Primer prompt").trim(),
            full,
            "a 80 columnas cabe entero"
        );
        let cut = after_in_modal(&mut app, 64, 18, "Primer prompt");
        assert!(
            cut.ends_with('…') && full.starts_with(cut.trim().trim_end_matches('…')),
            "{cut}"
        );
        // Con el foco, también dentro de las flechas del ciclo.
        app.on_key(key(KeyCode::Down));
        let cut = after_in_modal(&mut app, 64, 18, "Primer prompt");
        assert!(cut.ends_with("… ›"), "{cut}");

        // La ayuda de «Continuar en…» en la guarda.
        app.modal = None;
        let mut live = std::collections::HashMap::new();
        live.insert(
            "x1".to_string(),
            crate::data::LiveSession {
                harness: Harness::Codex,
                pid: 9,
                session_id: "x1".into(),
                entrypoint: "cli".into(),
                ..Default::default()
            },
        );
        app.live = Arc::new(live);
        app.on_key(ch('2'));
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Guard(_))));
        let hint = "sesión nueva con otro agente (o el mismo)";
        assert_eq!(
            after_in_modal(&mut app, 80, 24, "Continuar en…"),
            format!("  ·  {hint}")
        );
        let cut = after_in_modal(&mut app, 64, 18, "Continuar en…");
        assert!(
            cut.ends_with('…')
                && hint.starts_with(cut.trim_start_matches("  ·  ").trim_end_matches('…')),
            "{cut}"
        );
    }
}
