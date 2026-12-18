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
use std::time::{Duration, Instant};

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

fn source_quiescent(
    app: &App,
    session: &Session,
    session_id: &str,
    run_id: &str,
    member_id: &str,
    repo: &std::path::Path,
) -> bool {
    if !session.cwd_exists
        || app.live.contains_key(session_id)
        || session.processes.is_empty()
        || session
            .processes
            .iter()
            .any(|process| process.state != "ended")
        || session.processes.iter().any(|process| {
            process
                .coordination_run_id
                .as_deref()
                .is_some_and(|id| id != run_id)
                || process
                    .coordination_member_id
                    .as_deref()
                    .is_some_and(|id| id != member_id)
        })
    {
        return false;
    }
    let root_key = paths::key(repo);
    !app.live.values().any(|live| {
        if live.session_id == session_id {
            return true;
        }
        let cwd_key = paths::key(std::path::Path::new(&live.cwd));
        cwd_key == root_key || cwd_key.starts_with(&format!("{root_key}{}", paths::SEP))
    })
}

fn destination_has_capacity(
    app: &App,
    destination: Harness,
    policy: &crate::config::ContinuityPolicy,
    now_ms: i64,
) -> bool {
    if !app.installed().contains(&destination)
        || !matches!(&app.env, Ok(env) if env.command(destination).is_ok())
    {
        return false;
    }
    let Some(usage) = app.limits.get(&destination).and_then(|state| state.usage()) else {
        return false;
    };
    let age = now_ms.saturating_sub(usage.fetched_ms);
    age >= 0
        && age <= i64::from(policy.max_metric_age_seconds).saturating_mul(1_000)
        && crate::continuity::selected_percent(usage, policy.window_selection, now_ms)
            .is_some_and(|pct| pct <= f64::from(policy.destination_max_used_percent))
}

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
    auto: Option<AutoTransfer>,
}

#[derive(Debug, Clone)]
struct AutoTransfer {
    source_session_id: String,
    source_run_id: String,
    source_member_id: String,
    repo: PathBuf,
    task_id: String,
    idempotency_key: String,
    max_hops: u8,
    prepared: Option<crate::coordination::PreparedTaskHandoff>,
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
    last_auto_poll: Instant,
    auto_attempts: std::collections::HashMap<String, Instant>,
    launched_transfers: std::collections::HashSet<String>,
    unresolved_transfers: std::collections::HashSet<String>,
}

impl Default for HandoffState {
    fn default() -> Self {
        HandoffState {
            base: paths::handoff_dir(),
            jobs: Vec::new(),
            seen: Weak::new(),
            indexed: false,
            last_auto_poll: Instant::now(),
            auto_attempts: std::collections::HashMap::new(),
            launched_transfers: std::collections::HashSet::new(),
            unresolved_transfers: std::collections::HashSet::new(),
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
            auto: None,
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

    /// Ejecuta la derivación por cuota solo cuando la política está activada,
    /// hay una tarea inequívoca y el proceso origen ya terminó.
    pub(crate) fn poll_auto_continuity(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.handoff.last_auto_poll) < Duration::from_millis(750) {
            return;
        }
        self.handoff.last_auto_poll = now;
        if self.read_only || self.demo || self.dry_run.is_some() || !self.loaded {
            return;
        }

        let now_ms = self.now_ms();
        let installed = self.installed();
        let pending = match crate::coordination::Store::pending_task_handoffs() {
            Ok(pending) => pending,
            Err(error) => {
                crate::warn_log!("continuidad: no se pudieron recuperar handoffs: {error:#}");
                Vec::new()
            }
        };
        for prepared in pending {
            if self
                .handoff
                .launched_transfers
                .contains(&prepared.transfer_id)
                || self
                    .handoff
                    .jobs
                    .iter()
                    .any(|job| job.session == prepared.source_session_id)
            {
                continue;
            }
            let destination_live = self.live.values().any(|session| {
                session.coordination_run_id.as_deref() == Some(prepared.identity.run_id.as_str())
                    && session.coordination_member_id.as_deref()
                        == Some(prepared.identity.member_id.as_str())
            });
            if destination_live {
                continue;
            }
            match crate::coordination::Store::member_has_observed_processes(
                &prepared.identity.run_id,
                &prepared.identity.member_id,
            ) {
                Ok(false) => {}
                Ok(true) => {
                    if self
                        .handoff
                        .unresolved_transfers
                        .insert(prepared.transfer_id.clone())
                    {
                        self.toast(
                            super::app::ToastKind::Warn,
                            "El receptor ya inició procesos pero no confirmó el handoff; claunch no lo relanzará automáticamente para evitar duplicar trabajo",
                        );
                        crate::warn_log!(
                            "continuidad: handoff {} tiene actividad previa sin confirmación; requiere revisión explícita",
                            prepared.transfer_id
                        );
                    }
                    continue;
                }
                Err(error) => {
                    if self
                        .handoff
                        .unresolved_transfers
                        .insert(prepared.transfer_id.clone())
                    {
                        crate::warn_log!(
                            "continuidad: no se pudo comprobar actividad previa del handoff {}; no se relanzará a ciegas: {error:#}",
                            prepared.transfer_id
                        );
                    }
                    continue;
                }
            }
            let Some(session) = self.catalog.session(&prepared.source_session_id).cloned() else {
                continue;
            };
            let Some(policy) = self.cfg.continuity.policy(session.meta.harness).cloned() else {
                continue;
            };
            if !policy.destinations.contains(&prepared.destination) {
                if let Err(error) =
                    crate::coordination::Store::cancel_task_handoff(&prepared.transfer_id)
                {
                    crate::warn_log!(
                        "continuidad: no se pudo cancelar un destino revocado: {error:#}"
                    );
                }
                continue;
            }
            if !destination_has_capacity(self, prepared.destination, &policy, now_ms) {
                continue;
            }
            let repo = self
                .catalog
                .repo(&session.repo_key)
                .map(|repo| repo.root.clone())
                .unwrap_or_else(|| session.launch_cwd.clone());
            if self.live.contains_key(&prepared.source_session_id)
                || session
                    .processes
                    .iter()
                    .any(|process| process.state != "ended")
            {
                if let Err(error) =
                    crate::coordination::Store::cancel_task_handoff(&prepared.transfer_id)
                {
                    crate::warn_log!(
                        "continuidad: no se pudo liberar un origen reactivado: {error:#}"
                    );
                }
                continue;
            }
            if !source_quiescent(
                self,
                &session,
                &prepared.source_session_id,
                &prepared.identity.run_id,
                &prepared.source_member_id,
                &repo,
            ) || !installed.contains(&prepared.destination)
                || !matches!(&self.env, Ok(env) if env.command(prepared.destination).is_ok())
            {
                continue;
            }
            let Some(dir) = prepared.checkpoint_path.parent().map(PathBuf::from) else {
                continue;
            };
            let file = dir.join(handoff::FILE_NAME);
            if !prepared.checkpoint_path.is_file() || !file.is_file() {
                crate::warn_log!(
                    "continuidad: falta checkpoint de handoff {}",
                    prepared.transfer_id
                );
                continue;
            }
            let token = dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            let first = handoff::FirstPrompt {
                text: String::new(),
                dir,
                file,
                token,
                from: (session.meta.harness, prepared.source_session_id.clone()),
                template: Template::PathOnly,
                coordination: Some(prepared.identity.clone()),
                set_name: Some(prepared.set_name.clone()),
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = tx.send(Ok(Exported {
                first,
                bytes: 0,
                unlinked: false,
            }));
            let label = self
                .catalog
                .repo(&session.repo_key)
                .map(|repo| repo.name.clone())
                .unwrap_or_else(|| repo.display().to_string());
            self.handoff.jobs.push(Job {
                session: prepared.source_session_id.clone(),
                rx,
                dest: prepared.destination,
                cwd: session.launch_cwd,
                label,
                title: session.meta.title().to_string(),
                auto: Some(AutoTransfer {
                    source_session_id: prepared.source_session_id.clone(),
                    source_run_id: prepared.identity.run_id.clone(),
                    source_member_id: prepared.source_member_id.clone(),
                    repo,
                    task_id: prepared.task_id.clone(),
                    idempotency_key: format!("resume:{}", prepared.transfer_id),
                    max_hops: 0,
                    prepared: Some(prepared),
                }),
            });
        }
        for source in Harness::ALL {
            let Some(policy) = self.cfg.continuity.policy(source).cloned() else {
                continue;
            };
            if !policy.require_approved_policy {
                continue;
            }
            let Some(source_usage) = self.limits.get(&source) else {
                continue;
            };
            if crate::continuity::evaluate(Some(&policy), source_usage, now_ms).stage
                != crate::continuity::Stage::Handoff
            {
                continue;
            }
            let candidate = match crate::coordination::Store::task_handoff_candidate(source) {
                Ok(Some(candidate)) => candidate,
                Ok(None) => continue,
                Err(error) => {
                    crate::warn_log!("continuidad: no se pudo buscar tarea: {error:#}");
                    continue;
                }
            };
            let cooldown = Duration::from_secs(u64::from(policy.cooldown_seconds));
            if self
                .handoff
                .auto_attempts
                .get(&candidate.task_id)
                .is_some_and(|at| at.elapsed() < cooldown)
                || self
                    .handoff
                    .jobs
                    .iter()
                    .any(|job| job.session == candidate.session_id)
            {
                continue;
            }
            let Some(session) = self.catalog.session(&candidate.session_id).cloned() else {
                continue;
            };
            if session.meta.harness != source
                || !source_quiescent(
                    self,
                    &session,
                    &candidate.session_id,
                    &candidate.run_id,
                    &candidate.member_id,
                    &candidate.repo,
                )
            {
                continue;
            }

            let destination = policy.destinations.iter().copied().find(|destination| {
                installed.contains(destination)
                    && destination_has_capacity(self, *destination, &policy, now_ms)
            });
            let Some(destination) = destination else {
                continue;
            };
            let Some(command) = self
                .env
                .as_ref()
                .ok()
                .and_then(|env| env.command(destination).ok())
            else {
                continue;
            };
            let one_line = handoff::launch::newlines_blocked(&command);
            let label = self
                .catalog
                .repo(&session.repo_key)
                .map(|repo| repo.name.clone())
                .unwrap_or_else(|| candidate.repo.display().to_string());
            let title = session.meta.title().to_string();
            let req = handoff::Request {
                meta: session.meta.clone(),
                title: title.clone(),
                folder: session.launch_cwd.to_string_lossy().into_owned(),
                dest: destination,
                language_instruction: self.cfg.language.instruction(),
                template: Template::PathOnly,
                one_line,
                base: self.handoff.base.clone(),
                now_ms,
            };
            let (tx, rx) = std::sync::mpsc::channel();
            handoff::quiet_isolated_panics();
            std::thread::spawn(move || {
                let _ = tx.send(handoff::isolated(|| handoff::export(&req)));
            });
            self.handoff
                .auto_attempts
                .insert(candidate.task_id.clone(), now);
            self.handoff.jobs.push(Job {
                session: candidate.session_id.clone(),
                rx,
                dest: destination,
                cwd: session.launch_cwd,
                label,
                title,
                auto: Some(AutoTransfer {
                    source_session_id: candidate.session_id,
                    source_run_id: candidate.run_id,
                    source_member_id: candidate.member_id,
                    repo: candidate.repo,
                    task_id: candidate.task_id,
                    idempotency_key: uuid::Uuid::new_v4().to_string(),
                    max_hops: policy.max_hops_per_task,
                    prepared: None,
                }),
            });
            self.toast(
                super::app::ToastKind::Info,
                format!(
                    "Preparando la continuación de la tarea en {} por uso de cuota",
                    destination.label()
                ),
            );
        }
    }

    /// Abre la sesión nueva del destino con el primer prompt.
    fn launch_handoff(&mut self, job: Job, mut ex: Exported) {
        let dest = job.dest;
        let mut transfer_id = None;
        if let Some(auto) = &job.auto {
            let Some(source) = self.catalog.session(&auto.source_session_id).cloned() else {
                self.toast(
                    super::app::ToastKind::Warn,
                    "La sesión origen ya no está indexada; no se lanzó el receptor",
                );
                return;
            };
            let Some(policy) = self.cfg.continuity.policy(source.meta.harness).cloned() else {
                return;
            };
            if !policy.destinations.contains(&dest) {
                if let Some(prepared) = &auto.prepared {
                    let _ = crate::coordination::Store::cancel_task_handoff(&prepared.transfer_id);
                }
                self.toast(
                    super::app::ToastKind::Warn,
                    "La política ya no autoriza ese arnés receptor",
                );
                return;
            }
            if !source_quiescent(
                self,
                &source,
                &auto.source_session_id,
                &auto.source_run_id,
                &auto.source_member_id,
                &auto.repo,
            ) {
                if let Some(prepared) = &auto.prepared {
                    let _ = crate::coordination::Store::cancel_task_handoff(&prepared.transfer_id);
                }
                self.toast(
                    super::app::ToastKind::Warn,
                    "La sesión origen o un proceso del repositorio volvió a estar activo; se canceló la derivación",
                );
                return;
            }
            if !destination_has_capacity(self, dest, &policy, self.now_ms()) {
                self.toast(
                    super::app::ToastKind::Warn,
                    "La cuota del arnés receptor cambió; la derivación queda pendiente",
                );
                return;
            }
            let prepared = if let Some(prepared) = &auto.prepared {
                prepared.clone()
            } else {
                let checkpoint = ex.first.dir.join("checkpoint.json");
                match crate::coordination::Store::prepare_task_handoff(
                    &auto.source_session_id,
                    &auto.task_id,
                    dest,
                    &auto.idempotency_key,
                    &checkpoint,
                    auto.max_hops,
                ) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        self.toast(
                            super::app::ToastKind::Error,
                            format!("No se pudo preparar la derivación de la tarea: {error:#}"),
                        );
                        return;
                    }
                }
            };
            if prepared.status != "awaiting_confirmation" {
                self.toast(
                    super::app::ToastKind::Warn,
                    "La tarea ya tiene una derivación preparada; no se lanzó otra sesión",
                );
                return;
            }
            let Some(dir) = prepared.checkpoint_path.parent().map(PathBuf::from) else {
                let _ = crate::coordination::Store::cancel_task_handoff(&prepared.transfer_id);
                self.toast(
                    super::app::ToastKind::Error,
                    "El checkpoint de continuidad no tiene una carpeta válida",
                );
                return;
            };
            ex.first.dir = dir.clone();
            ex.first.file = dir.join(handoff::FILE_NAME);
            let instruction_preview = prepared
                .task_instructions
                .split_whitespace()
                .take(180)
                .collect::<Vec<_>>()
                .join(" ");
            ex.first.text = format!(
                "Continúa la tarea «{}» en el set «{}». Lee {} y {}. Antes de editar, llama coordination_task_handoff_confirm con transfer_id=\"{}\" y espera status=confirmed. Después realiza esta tarea: {}",
                prepared.task_title,
                prepared.set_name,
                prepared.checkpoint_path.display(),
                ex.first.file.display(),
                prepared.transfer_id,
                instruction_preview
            );
            ex.first.coordination = Some(prepared.identity);
            ex.first.set_name = Some(prepared.set_name.clone());
            transfer_id = Some(prepared.transfer_id);
        }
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
        };
        let (placement, mut here) = self.single_placement();
        // Sin tmux ni escritorio gráfico (p. ej. por SSH fuera de tmux) no hay
        // dónde abrir pestañas, y este modal no pregunta el destino: se abre en
        // esta terminal en vez de fallar con el Markdown ya exportado.
        if matches!(&self.env, Ok(e) if e.terminal == Terminal::Unavailable) {
            here = true;
        }
        // Una derivación automática debe arrancar en su propio terminal para
        // que la nueva identidad MCP y la sesión queden supervisadas.
        if job.auto.is_some() {
            here = false;
        }
        let label = format!("{} en {}", util::truncate(&job.title, 40), dest.label());
        let batch_count = self.pending_batch_count();
        self.execute(LaunchRequest {
            label,
            items: vec![planned],
            placement,
            here,
        });
        if let Some(transfer_id) = transfer_id.as_deref() {
            if self.pending_batch_count() == batch_count {
                if let Err(error) = crate::coordination::Store::cancel_task_handoff(transfer_id) {
                    crate::warn_log!(
                        "continuidad: no se pudo cancelar el handoff fallido: {error:#}"
                    );
                }
                self.toast(
                    super::app::ToastKind::Error,
                    "No arrancó el agente receptor; la tarea permanece con el agente anterior",
                );
            } else {
                self.handoff
                    .launched_transfers
                    .insert(transfer_id.to_string());
            }
        }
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
            auto: None,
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
            coordination: None,
            set_name: None,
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
