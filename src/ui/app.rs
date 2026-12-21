//! Estado de la TUI y manejo de eventos.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use tachyonfx::Motion;

use super::fx::Fx;
use super::handoff_view::{HandoffModal, HandoffState};
use super::integrations_view::{IntegrationsModal, MenuAction, PendingAction, View as IntegrationsView};
use super::limits_view::UsagePanel;
use super::widgets::{ListState, TextInput};
use crate::claude_settings::{self, BypassStatus};
use crate::config::{
    Config, LaunchOptions, PaneArrangement, SessionRef, SessionSet, SetEntry, SetLayout, SetWindow,
    Shell, Target,
};
use crate::data::graph::{self, Graph};
use crate::data::prompt_index::PromptIndex;
use crate::data::{Aliases, Catalog, LiveSession, RootKind, Session, WorkerCmd};
use crate::harness::{Harness, ModelInput};
use crate::launch::{Env, LaunchItem, Mode, Placement};
use crate::{paths, util};

// ---------------------------------------------------------------- tipos

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Panel {
    Repos,
    Recents,
    Sets,
}

impl Panel {
    pub const ALL: [Panel; 3] = [Panel::Repos, Panel::Recents, Panel::Sets];
    pub fn title(self) -> &'static str {
        match self {
            Panel::Repos => "Repositorios",
            Panel::Recents => "Recientes",
            Panel::Sets => "Sets",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListId {
    Panel(Panel),
    Sessions,
    PickRepos,
    SetRows,
    MapNodes,
    ChatRows,
}

/// Región clicable registrada al dibujar.
#[derive(Clone, Debug)]
pub struct Hit {
    pub list: ListId,
    pub rect: Rect,
    /// `Some(i)`: la región es la fila `i`. `None`: lista uniforme.
    pub idx: Option<usize>,
    pub offset: usize,
    pub item_h: u16,
    pub count: usize,
}

#[derive(Default, Clone)]
pub struct Filter {
    pub input: TextInput,
    pub editing: bool,
}

impl Filter {
    pub fn text(&self) -> &str {
        &self.input.value
    }
    pub fn clear(&mut self) {
        self.input = TextInput::default();
        self.editing = false;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PickCtx {
    pub set: usize,
    pub replace: Option<usize>,
}

pub enum Screen {
    Chat {
        row: usize,
    },
    Repo {
        key: String,
        list: ListState,
        filter: Filter,
        pick: Option<PickCtx>,
    },
    PickRepo {
        list: ListState,
        filter: Filter,
        ctx: PickCtx,
    },
    SetEditor {
        set: usize,
        row: usize,
        name: TextInput,
    },
    /// Mapa de sesiones: `sel` es la clave del nodo elegido; `window`, índice en `MAP_WINDOWS`.
    Map {
        sel: Option<String>,
        window: usize,
        /// Si se define, limita nodos y conexiones a las sesiones del set.
        set: Option<String>,
    },
}

/// Ventanas de tiempo del mapa: (milisegundos, rótulo).
pub const MAP_WINDOWS: [(i64, &str); 3] = [
    (3_600_000, "1 h"),
    (86_400_000, "24 h"),
    (7 * 86_400_000, "7 días"),
];
/// Nodos que caben en el mapa sin volverse ilegible.
pub const MAP_MAX_NODES: usize = 18;

struct GraphCache {
    at: Instant,
    window: usize,
    catalog: Arc<Catalog>,
    live: Arc<HashMap<String, LiveSession>>,
    graph: Arc<Graph>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessRow {
    New,
    Latest,
    Session(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EdRow {
    Name,
    Layout,
    Window,
    PaneArrangement,
    PaneMainSize,
    Entry(usize),
    Add,
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FieldId {
    Target,
    Shell,
    /// Agente con el que se abre una sesión nueva.
    Harness,
    Mode,
    Model,
    Permission,
    Name,
    Worktree,
    Title,
    Color,
}

impl FieldId {
    /// Campos que cambian con el harness (se rehacen al elegir otro agente).
    fn depends_on_harness(self) -> bool {
        matches!(
            self,
            FieldId::Mode
                | FieldId::Model
                | FieldId::Permission
                | FieldId::Name
                | FieldId::Worktree
        )
    }
}

pub enum FieldKind {
    Cycle {
        opts: Vec<(String, String)>,
        idx: usize,
    },
    Text {
        input: TextInput,
        placeholder: String,
    },
}

pub struct Field {
    pub id: FieldId,
    pub label: &'static str,
    pub kind: FieldKind,
    /// Ayuda de cada opción de un ciclo, en su mismo orden (vacío: la del campo).
    pub hints: Vec<&'static str>,
}

impl Field {
    fn cycle(
        id: FieldId,
        label: &'static str,
        opts: Vec<(String, String)>,
        current: &str,
    ) -> Field {
        let idx = opts.iter().position(|(v, _)| v == current).unwrap_or(0);
        Field {
            id,
            label,
            kind: FieldKind::Cycle { opts, idx },
            hints: Vec::new(),
        }
    }
    fn text(id: FieldId, label: &'static str, value: &str, placeholder: &str) -> Field {
        Field {
            id,
            label,
            kind: FieldKind::Text {
                input: TextInput::new(value),
                placeholder: placeholder.into(),
            },
            hints: Vec::new(),
        }
    }
    pub fn value(&self) -> String {
        match &self.kind {
            FieldKind::Cycle { opts, idx } => opts[*idx].0.clone(),
            FieldKind::Text { input, .. } => input.value.trim().to_string(),
        }
    }
    /// Texto de ayuda del valor actual.
    pub fn hint(&self) -> &'static str {
        if let FieldKind::Cycle { idx, .. } = &self.kind
            && let Some(h) = self.hints.get(*idx)
        {
            return h;
        }
        let v = self.value();
        match (self.id, v.as_str()) {
            (FieldId::Target, "tab") => "abre la sesión aparte; claunch queda abierto",
            (FieldId::Target, "window") => "abre otra ventana; claunch sigue abierto",
            (FieldId::Mode, "fork") => "copia nueva; la original queda intacta",
            (FieldId::Mode, _) => "continúa la misma sesión",
            (FieldId::Target, "here") => "reemplaza esta TUI hasta salir de la sesión",
            (FieldId::Harness, _) => "agente con el que se abre",
            (FieldId::Name, _) => "nombre visible de la sesión",
            (FieldId::Worktree, _) => "crea un git worktree aislado",
            (FieldId::Title, _) => "título fijo de la pestaña",
            _ => "",
        }
    }
}

/// Qué se abre o se guarda desde el modal de opciones.
pub enum OptPurpose {
    /// `existing`: id de la sesión que se reanuda o bifurca; `file`, su archivo.
    Launch {
        cwd: PathBuf,
        label: String,
        title: String,
        existing: Option<String>,
        file: Option<PathBuf>,
    },
    /// `own`: opciones que la entrada ya tenía escritas al abrir el modal; un
    /// modelo o unos permisos propios no se quitan aunque coincidan con el
    /// predeterminado del agente (el set no cambia de significado).
    Entry {
        ctx: PickCtx,
        repo: String,
        cwd: Option<String>,
        session: SessionRef,
        own: LaunchOptions,
    },
    /// Chat nuevo abierto dentro de la vista central.
    Chat {
        cwd: PathBuf,
        label: String,
        from_chat: bool,
    },
}

pub struct OptionsModal {
    pub purpose: OptPurpose,
    pub heading: String,
    pub sub: String,
    pub fields: Vec<Field>,
    pub focus: usize,
    /// Harness de la sesión: el suyo si ya existe; si es nueva, el del campo «Agente».
    pub harness: Harness,
    /// Predeterminados de claunch del agente del modal (`[harness.<id>]`), solo
    /// si el modal es de una sesión nueva: al reanudar no se aplican (dec §9,
    /// Q-3) y `Ctrl+S` no se ofrece. `Some` vacío = el agente no tiene.
    pub defaults: Option<LaunchOptions>,
    /// Respuesta asíncrona para que las consultas de catálogo no congelen la TUI.
    pub(super) model_catalog_rx: Option<Receiver<crate::model_catalog::ModelCatalogResult>>,
}

impl OptionsModal {
    fn model_cwd(&self) -> PathBuf {
        match &self.purpose {
            OptPurpose::Launch { cwd, .. } => cwd.clone(),
            OptPurpose::Entry { repo, cwd, .. } => paths::expand(cwd.as_deref().unwrap_or(repo)),
            OptPurpose::Chat { cwd, .. } => cwd.clone(),
        }
    }
}

fn spawn_model_catalog(
    harness: Harness,
    cwd: &Path,
) -> Option<Receiver<crate::model_catalog::ModelCatalogResult>> {
    (harness != Harness::Claude).then(|| crate::model_catalog::spawn(harness, cwd))
}

/// Rellena con los predeterminados lo que `o` deja en blanco (modelo y permisos).
fn with_defaults(mut o: LaunchOptions, d: &LaunchOptions) -> LaunchOptions {
    let blank = |v: &Option<String>| v.as_deref().is_none_or(|s| s.trim().is_empty());
    if blank(&o.model) {
        o.model = d.model.clone();
    }
    if blank(&o.permission_mode) {
        o.permission_mode = d.permission_mode.clone();
    }
    o
}

impl OptionsModal {
    pub fn field(&self, id: FieldId) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }
    /// Opciones con las que se lanzaría: en una sesión nueva, lo que quede en
    /// blanco sigue al predeterminado del agente.
    pub fn launch_options(&self) -> LaunchOptions {
        match &self.defaults {
            Some(d) => with_defaults(self.options(), d),
            None => self.options(),
        }
    }
    fn get(&self, id: FieldId) -> Option<String> {
        self.field(id).map(Field::value).filter(|v| !v.is_empty())
    }
    pub fn options(&self) -> LaunchOptions {
        LaunchOptions {
            shell: self.get(FieldId::Shell).map(|s| match s.as_str() {
                "powershell" => Shell::Powershell,
                "cmd" => Shell::Cmd,
                _ => Shell::GitBash,
            }),
            model: self.get(FieldId::Model),
            permission_mode: self.get(FieldId::Permission),
            fork: self.get(FieldId::Mode).as_deref() == Some("fork"),
            name: self.get(FieldId::Name),
            worktree: self.get(FieldId::Worktree),
        }
    }
    pub fn target(&self) -> Target {
        match self.get(FieldId::Target).as_deref() {
            Some("window") => Target::Window,
            Some("here") => Target::Here,
            _ => Target::Tab,
        }
    }
    /// Vista previa del comando (`claude …`, `codex …`).
    pub fn preview(&self) -> String {
        let opts = self.launch_options();
        let (mode, file) = match &self.purpose {
            OptPurpose::Launch {
                existing: Some(id),
                file,
                ..
            } => (
                if opts.fork {
                    Mode::Fork(id.clone())
                } else {
                    Mode::Resume(id.clone())
                },
                file.as_deref(),
            ),
            OptPurpose::Launch { existing: None, .. } => (Mode::New, None),
            OptPurpose::Entry {
                session: SessionRef::New,
                ..
            } => (Mode::New, None),
            OptPurpose::Entry {
                session: SessionRef::Latest,
                ..
            } => (
                if opts.fork {
                    Mode::Fork("<última>".into())
                } else {
                    Mode::Resume("<última>".into())
                },
                None,
            ),
            OptPurpose::Entry {
                session: SessionRef::Id(id),
                ..
            } => (
                if opts.fork {
                    Mode::Fork(id.clone())
                } else {
                    Mode::Resume(id.clone())
                },
                None,
            ),
            OptPurpose::Chat { .. } => (Mode::New, None),
        };
        let (args, _) = self.harness.args(&mode, &opts, file);
        let mut out = String::from(self.harness.info().program);
        for a in args {
            let shown =
                if a.len() == 36 && a.is_ascii() && a.chars().filter(|c| *c == '-').count() == 4 {
                    format!("{}…", &a[..8])
                } else if a.chars().count() > 30 && a.contains(['/', '\\']) {
                    // Ruta larga (archivo de sesión): basta el nombre.
                    let name = a.rsplit(['/', '\\']).next().unwrap_or(&a);
                    format!("…{}{}", paths::SEP, util::truncate(name, 24))
                } else if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a
                };
            out.push(' ');
            out.push_str(&shown);
        }
        out
    }
}

pub struct Planned {
    pub cwd: PathBuf,
    pub label: String,
    pub title: String,
    /// Principal explícito cuando la entrada pertenece a un set.
    #[allow(dead_code)]
    pub lead: bool,
    pub harness: Harness,
    /// Archivo de la sesión que se reanuda o bifurca (ver `Harness::args`).
    pub file: Option<PathBuf>,
    pub shell: Shell,
    pub tab_color: Option<String>,
    pub fixed_title: bool,
    pub mode: Mode,
    pub opts: LaunchOptions,
    /// Primer prompt que el agente envía solo (sesión nueva nacida de un traspaso).
    pub first_prompt: Option<crate::handoff::FirstPrompt>,
    /// Token de miembro del set de Agent Intercom, cuando se provisionó.
    pub intercom_set_token: Option<String>,
}

pub struct LaunchRequest {
    pub items: Vec<Planned>,
    pub placement: Placement,
    pub here: bool,
    pub label: String,
}

pub struct Conflict {
    pub item: usize,
    pub title: String,
    pub detail: String,
}

pub struct GuardModal {
    pub request: LaunchRequest,
    pub conflicts: Vec<Conflict>,
    pub choice: usize,
    /// Todas las sesiones en conflicto se pueden abrir como fork (depende del harness).
    pub can_fork: bool,
}

/// Qué hacer con una sesión que ya está abierta.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GuardChoice {
    Fork,
    OpenAnyway,
    /// «Continuar en…»: sesión nueva (de otro agente o del mismo) con el historial.
    Continue,
    Cancel,
}

impl GuardModal {
    /// Opciones que se ofrecen, en orden. «Continuar en…» solo cuando se pide
    /// una única sesión (no al abrir un set, dec §8); se deduce de la petición
    /// para no añadir campos que tendría que rellenar quien abre la guarda.
    pub fn choices(&self) -> &'static [GuardChoice] {
        let single =
            self.request.items.len() == 1 && !matches!(self.request.placement, Placement::Set(..));
        match (self.can_fork, single) {
            (true, true) => &[
                GuardChoice::Fork,
                GuardChoice::OpenAnyway,
                GuardChoice::Continue,
                GuardChoice::Cancel,
            ],
            (true, false) => &[
                GuardChoice::Fork,
                GuardChoice::OpenAnyway,
                GuardChoice::Cancel,
            ],
            (false, true) => &[
                GuardChoice::OpenAnyway,
                GuardChoice::Continue,
                GuardChoice::Cancel,
            ],
            (false, false) => &[GuardChoice::OpenAnyway, GuardChoice::Cancel],
        }
    }
}

pub enum ConfirmAction {
    DeleteSet(usize),
    RemoveEntry(usize, usize),
    /// Activar (`true`) o desactivar el bypass global de permisos.
    Bypass(bool),
}

pub struct ConfirmModal {
    pub message: String,
    pub detail: String,
    pub action: ConfirmAction,
    pub yes: bool,
}

pub struct BranchPickerModal {
    pub set: usize,
    pub entry: usize,
    pub branches: Vec<String>,
    pub filter: Filter,
    pub list: ListState,
}

pub struct LanguageModal {
    pub locale: TextInput,
    pub enforce: bool,
    pub auto_translate: bool,
    pub selected: usize,
}

pub struct OutputLogModal {
    pub session: String,
    pub log_id: String,
    pub content: String,
    pub cursor: u64,
    pub total: u64,
    pub scroll: u16,
    pub error: Option<String>,
}

pub enum Modal {
    Options(OptionsModal),
    Guard(GuardModal),
    Confirm(ConfirmModal),
    Help,
    /// Panel de límites de todos los agentes (tecla `u`).
    Usage(UsagePanel),
    /// «Continuar en…» (tecla `c`).
    Handoff(HandoffModal),
    BranchPicker(BranchPickerModal),
    /// Idioma y traducción opt-in (tecla `L`); también se abre desde
    /// Integraciones (`I`).
    Language(LanguageModal),
    /// Integraciones opt-in (tecla `I`): Agent Intercom, idioma y continuidad.
    Integrations(IntegrationsModal),
    OutputLog(OutputLogModal),
}

fn tail_chars(text: &str, limit: usize) -> String {
    let start = text
        .char_indices()
        .nth(text.chars().count().saturating_sub(limit))
        .map_or(text.len(), |(index, _)| index);
    text[start..].to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Warn,
    Error,
}

pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub born: Instant,
    pub ttl: Duration,
}

struct Batch {
    label: String,
    tokens: Vec<String>,
    confirmed: usize,
    born: Instant,
}

pub struct HomeState {
    pub focus: Panel,
    pub repos: ListState,
    pub recents: ListState,
    pub sets: ListState,
    pub filter: Filter,
}

const RECENTS: usize = 40;
const RECENT_ACTIVITY_MS: i64 = 90_000;

pub struct App {
    pub cfg: Config,
    pub cfg_error: Option<String>,
    pub env: Result<Env, String>,
    pub catalog: Arc<Catalog>,
    pub live: Arc<HashMap<String, LiveSession>>,
    pub aliases: Arc<Aliases>,
    /// Límites de uso de cada agente (fila de la cabecera y panel `u`); el
    /// que aún no ha llegado se está consultando.
    pub limits: std::collections::BTreeMap<Harness, crate::data::limits::AgentState>,
    /// Último nivel notificado para evitar repetir el mismo aviso en cada lectura.
    continuity_stages: BTreeMap<Harness, crate::continuity::Stage>,
    /// Correos leídos de metadatos locales; nunca tokens ni credenciales.
    pub account_emails: std::collections::BTreeMap<Harness, String>,
    /// Estimaciones de contexto del editor de sets (caducan en pocos segundos).
    context_estimates: HashMap<usize, (Instant, crate::data::context_estimate::SetEstimate)>,
    graph_cache: Option<GraphCache>,
    pub progress: Option<(usize, usize)>,
    pub loaded: bool,
    pub home: HomeState,
    /// Agente de «Nueva sesión» (⇥ lo cambia); ver `new_session_harness`.
    pub new_harness: Harness,
    pub stack: Vec<Screen>,
    pub modal: Option<Modal>,
    pub toasts: Vec<Toast>,
    batches: Vec<Batch>,
    last_poll: Instant,
    pub fx: Fx,
    pub hits: Vec<Hit>,
    pub flash_rect: Option<Rect>,
    pub needs_tick: bool,
    pub quit: bool,
    pub run_here: Option<LaunchItem>,
    pub worker: Option<Sender<WorkerCmd>>,
    /// Set que espera el resultado de un reescaneo antes de resolver sus ids.
    pub(crate) pending_set_refresh: Option<usize>,
    pub started: Instant,
    last_click: Option<(Instant, ListId, usize)>,
    /// Estado del bypass global de permisos (`~/.claude/settings.json`).
    pub bypass: Result<BypassStatus, String>,
    bypass_checked: Instant,
    /// Sin escrituras en config (modo snapshot).
    pub read_only: bool,
    /// Datos de ejemplo (`claunch demo`): nada se lanza ni se escribe.
    pub demo: bool,
    demo_epoch: u64,
    /// Si es `Some`, los lanzamientos se registran aquí en vez de ejecutarse (tests).
    pub dry_run: Option<Vec<(Vec<LaunchItem>, Placement, bool)>>,
    /// Traspasos en curso («Continuar en…»).
    pub handoff: HandoffState,
    /// Conversaciones abiertas en el chat central; sus turnos sobreviven al
    /// cambio de pantalla mientras la TUI siga abierta.
    pub chat: crate::chat::Hub,
    /// Prompts del usuario de cada sesión: el filtro `/` busca también en ellos
    /// (lo manda el hilo de `data::prompt_index`).
    pub prompts: Arc<PromptIndex>,
    prompt_memo: std::cell::RefCell<PromptMemo>,
}

/// Qué palabras del filtro están en los prompts de cada sesión. Las filas se
/// recalculan en cada fotograma y en cada tecla, y buscar cada vez en megas de
/// texto se notaría: vale mientras no cambien el filtro, el catálogo ni el
/// índice. Los `Weak` impiden que un catálogo nuevo ocupe la dirección del
/// anterior y se confunda con él.
#[derive(Default)]
struct PromptMemo {
    words: Vec<String>,
    catalog: std::sync::Weak<Catalog>,
    index: std::sync::Weak<PromptIndex>,
    /// Por sesión del catálogo, máscara de las palabras (las 64 primeras) que están en sus prompts.
    found: HashMap<usize, u64>,
}

impl App {
    pub fn new(cfg: Config, cfg_error: Option<String>, worker: Option<Sender<WorkerCmd>>) -> App {
        let env = Env::resolve(&cfg).map_err(|e| format!("{e:#}"));
        let account_emails = Harness::ALL
            .into_iter()
            .filter_map(|h| crate::data::accounts::email(&cfg, h).map(|email| (h, email)))
            .collect();
        let animations = cfg.general.animations && std::env::var_os("CLAUNCH_NO_ANIM").is_none();
        // Aquí y no al dibujar: así lo heredan también `snapshot` y la demo.
        super::widgets::set_spinner(cfg.general.spinner);
        let mut app = App {
            env,
            // Sin elegir, Claude: si no está instalado, `new_session_harness` cae al
            // primero que sí (y Claude es el primero de `Harness::ALL`), así que
            // equivale a «el primero instalado» sin mirar aquí el `Env` real.
            new_harness: cfg.general.default_harness.unwrap_or_default(),
            cfg_error,
            catalog: Arc::new(Catalog::default()),
            live: Arc::new(HashMap::new()),
            aliases: Arc::new(Aliases::new()),
            limits: Default::default(),
            continuity_stages: BTreeMap::new(),
            account_emails,
            context_estimates: HashMap::new(),
            graph_cache: None,
            progress: None,
            loaded: false,
            home: HomeState {
                focus: Panel::Repos,
                repos: ListState::default(),
                recents: ListState::default(),
                sets: ListState::default(),
                filter: Filter::default(),
            },
            stack: Vec::new(),
            modal: None,
            toasts: Vec::new(),
            batches: Vec::new(),
            last_poll: Instant::now(),
            fx: Fx::new(animations),
            hits: Vec::new(),
            flash_rect: None,
            needs_tick: false,
            quit: false,
            run_here: None,
            worker,
            pending_set_refresh: None,
            started: Instant::now(),
            last_click: None,
            bypass: claude_settings::status().map_err(|e| format!("{e:#}")),
            bypass_checked: Instant::now(),
            read_only: false,
            demo: false,
            demo_epoch: 0,
            dry_run: None,
            handoff: HandoffState::default(),
            chat: crate::chat::Hub::default(),
            prompts: Arc::new(PromptIndex::default()),
            prompt_memo: Default::default(),
            cfg,
        };
        if let Some(e) = app.cfg_error.clone() {
            app.toast(ToastKind::Error, format!("{e} — sets en solo lectura"));
        }
        match app.env.clone() {
            Err(e) => app.toast(ToastKind::Error, e),
            // Un agente mal configurado no impide usar los demás, pero se avisa.
            Ok(env) => {
                for (h, problem) in &env.problems {
                    app.toast(
                        ToastKind::Error,
                        format!("{} mal configurado: {problem}", h.label()),
                    );
                }
            }
        }
        app
    }

    // ------------------------------------------------------------ utilidades

    pub fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        let ttl = match kind {
            ToastKind::Error => Duration::from_secs(9),
            ToastKind::Warn => Duration::from_secs(7),
            _ => Duration::from_secs(4),
        };
        if matches!(kind, ToastKind::Error | ToastKind::Warn) {
            crate::warn_log!("{text}");
        }
        self.toasts.retain(|t| t.text != text);
        self.toasts.push(Toast {
            text,
            kind,
            born: Instant::now(),
            ttl,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.fx.toast = true;
    }

    pub(crate) fn save_config(&mut self) -> bool {
        if self.read_only {
            return true;
        }
        if self.cfg_error.is_some() {
            self.toast(
                ToastKind::Warn,
                "config.toml inválido: no se guardan cambios hasta corregirlo",
            );
            return false;
        }
        match self.cfg.save() {
            Ok(()) => {
                self.context_estimates.clear();
                true
            }
            Err(e) => {
                self.toast(
                    ToastKind::Error,
                    format!("no se pudo guardar la config: {e:#}"),
                );
                false
            }
        }
    }

    pub(crate) fn set_context_estimate(
        &mut self,
        set: usize,
    ) -> crate::data::context_estimate::SetEstimate {
        if let Some((at, estimate)) = self.context_estimates.get(&set)
            && at.elapsed() < Duration::from_secs(4)
        {
            return estimate.clone();
        }
        let estimate = if self.demo {
            crate::data::context_estimate::SetEstimate::default()
        } else {
            self.cfg
                .sets
                .get(set)
                .map(crate::data::context_estimate::estimate)
                .unwrap_or_default()
        };
        self.context_estimates
            .insert(set, (Instant::now(), estimate.clone()));
        estimate
    }

    pub fn now_ms(&self) -> i64 {
        util::now_ms()
    }

    /// Evalúa la política de continuidad del arnés cuando llega un dato de
    /// límites y avisa una sola vez por transición de nivel (aviso,
    /// preparación, umbral crítico). Las políticas apagadas no avisan.
    pub(crate) fn update_continuity(&mut self, harness: Harness) {
        let Some(state) = self.limits.get(&harness) else {
            return;
        };
        let evaluation =
            crate::continuity::evaluate(self.cfg.continuity.policy(harness), state, self.now_ms());
        let previous = self.continuity_stages.insert(harness, evaluation.stage);
        if previous == Some(evaluation.stage) {
            return;
        }
        let (kind, text) = match evaluation.stage {
            crate::continuity::Stage::Warn => (
                ToastKind::Warn,
                format!("{} se acerca al límite de cuota", harness.label()),
            ),
            crate::continuity::Stage::Prepare => (
                ToastKind::Warn,
                format!("{} alcanzó el umbral de preparación", harness.label()),
            ),
            crate::continuity::Stage::Handoff => (
                ToastKind::Warn,
                format!("{} alcanzó el umbral crítico configurado", harness.label()),
            ),
            _ => return,
        };
        self.toast(kind, text);
    }

    pub fn screen_name(&self) -> Vec<String> {
        let mut v = vec!["Inicio".to_string()];
        for s in &self.stack {
            match s {
                Screen::Repo { key, pick, .. } => {
                    let name = self
                        .catalog
                        .repo(key)
                        .map(|r| r.name.clone())
                        .unwrap_or_else(|| "repo".into());
                    if pick.is_some() {
                        v.push("elegir sesión".into());
                    }
                    v.push(name);
                }
                Screen::PickRepo { ctx, .. } => {
                    v.push(self.set_name(ctx.set));
                    v.push("elegir repo".into());
                }
                Screen::SetEditor { set, .. } => v.push(format!("Set: {}", self.set_name(*set))),
                Screen::Map { .. } => v.push("Mapa de sesiones".into()),
                Screen::Chat { .. } => v.push("Chat central".into()),
            }
        }
        v
    }

    fn set_name(&self, i: usize) -> String {
        self.cfg
            .sets
            .get(i)
            .map(|s| s.name.clone())
            .unwrap_or_default()
    }

    pub(crate) fn default_shell(&self) -> Shell {
        self.cfg.general.default_shell
    }

    /// Harness que se pueden lanzar: activos en la config y con ejecutable.
    pub fn installed(&self) -> Vec<Harness> {
        self.env.as_ref().map(Env::installed).unwrap_or_default()
    }

    /// Agente de «Nueva sesión»: el elegido si se puede lanzar; si no, el
    /// primero disponible (o el elegido, para que el fallo diga cuál falta).
    pub fn new_session_harness(&self) -> Harness {
        let installed = self.installed();
        if installed.is_empty() || installed.contains(&self.new_harness) {
            self.new_harness
        } else {
            installed[0]
        }
    }

    /// Palabra con la que el filtro encuentra las sesiones de un harness
    /// («codex» deja solo las suyas). Va siempre, también con un solo agente:
    /// la etiqueta sale en cada fila y el filtro debe encontrar lo que se ve.
    fn harness_word(&self, h: Harness) -> &'static str {
        h.tag()
    }

    /// Pasa al agente siguiente (o anterior) para «Nueva sesión».
    fn cycle_new_harness(&mut self, d: isize) {
        let installed = self.installed();
        if installed.len() > 1 {
            self.new_harness = cycle(&installed, self.new_session_harness(), d);
        }
    }

    /// Color de pestaña por defecto para un harness: el de `general.tab_color`
    /// si el usuario puso uno; si no, el del harness. El coral heredado de la
    /// 0.4 también cuenta como automático aunque la config no pasara por
    /// `Config::normalize` (p. ej. una `Config` montada a mano).
    pub fn tab_color(&self, h: Harness) -> String {
        let general = self.cfg.general.tab_color.trim();
        if general.is_empty() || general.eq_ignore_ascii_case(crate::config::LEGACY_AUTO_TAB_COLOR)
        {
            h.info().color.to_string()
        } else {
            general.to_string()
        }
    }

    /// Harness con el que se abrirá una entrada de set: el de su sesión si es
    /// una concreta (manda sobre lo que diga la entrada); si no, el de la entrada.
    pub fn entry_harness(&self, e: &SetEntry) -> Harness {
        match &e.session {
            SessionRef::Id(id) => self
                .catalog
                .session(id)
                .map_or(e.harness, |s| s.meta.harness),
            _ => e.harness,
        }
    }

    /// Color de pestaña de una entrada de set: el suyo o, sin él, el de su harness.
    pub fn entry_color(&self, e: &SetEntry) -> String {
        e.tab_color
            .clone()
            .unwrap_or_else(|| self.tab_color(self.entry_harness(e)))
    }

    // ------------------------------------------------------------ filas

    pub fn repo_rows(&self, filter: &str) -> Vec<usize> {
        let roots = self.cfg.scan_roots();
        (0..self.catalog.repos.len())
            .filter(|&i| {
                let r = &self.catalog.repos[i];
                // La lista principal representa repos Git encontrados dentro
                // del ámbito configurado, no carpetas deducidas de sesiones.
                r.kind == RootKind::Git
                    && r.root.join(".git").is_dir()
                    && roots.iter().any(|root| paths::key_within(&r.key, &paths::key(root)))
                    && (filter.is_empty()
                        || util::matches(filter, &format!("{} {}", r.name, r.root.display())))
            })
            .collect()
    }

    /// Sesiones de Recientes. Con filtro, una sesión entra si cada palabra está
    /// en lo que muestra su fila o en sus prompts (dec §5).
    pub fn recent_rows(&self, filter: &str) -> Vec<usize> {
        let words = util::filter_words(filter);
        let mut out = Vec::new();
        for (i, s) in self.catalog.sessions.iter().enumerate() {
            if out.len() >= RECENTS {
                break;
            }
            let repo = self
                .catalog
                .repo(&s.repo_key)
                .map(|r| r.name.as_str())
                .unwrap_or("");
            let hay = format!(
                "{} {} {} {}",
                s.meta.title(),
                repo,
                s.meta.git_branch.as_deref().unwrap_or(""),
                self.harness_word(s.meta.harness)
            );
            if words.is_empty() || self.row_matches(i, &words, &hay) {
                out.push(i);
            }
        }
        out
    }

    /// Cada palabra (ya plegada) está en el texto de la fila o en los prompts
    /// de la sesión `i`; así «codex postgres» encuentra la sesión de Codex que
    /// pidió algo de Postgres aunque su título no lo diga.
    fn row_matches(&self, i: usize, words: &[String], hay: &str) -> bool {
        let hay = util::fold(hay);
        let missing: Vec<usize> = (0..words.len())
            .filter(|&k| !hay.contains(words[k].as_str()))
            .collect();
        if missing.is_empty() {
            return true;
        }
        let hits = self.prompt_hits(i, words);
        let s = &self.catalog.sessions[i];
        missing.iter().all(|&k| match k {
            0..64 => hits & (1 << k) != 0,
            _ => self
                .prompts
                .text(s.meta.harness, &s.meta.id)
                .is_some_and(|t| t.contains(words[k].as_str())),
        })
    }

    /// Máscara de las palabras (las 64 primeras) que están en los prompts de la sesión `i`.
    fn prompt_hits(&self, i: usize, words: &[String]) -> u64 {
        let mut memo = self.prompt_memo.borrow_mut();
        let current = memo.words == words
            && std::ptr::eq(memo.catalog.as_ptr(), Arc::as_ptr(&self.catalog))
            && std::ptr::eq(memo.index.as_ptr(), Arc::as_ptr(&self.prompts));
        if !current {
            *memo = PromptMemo {
                words: words.to_vec(),
                catalog: Arc::downgrade(&self.catalog),
                index: Arc::downgrade(&self.prompts),
                found: HashMap::new(),
            };
        }
        *memo.found.entry(i).or_insert_with(|| {
            let s = &self.catalog.sessions[i];
            let Some(text) = self.prompts.text(s.meta.harness, &s.meta.id) else {
                return 0;
            };
            words
                .iter()
                .take(64)
                .enumerate()
                .filter(|(_, w)| text.contains(w.as_str()))
                .fold(0, |m, (k, _)| m | 1 << k)
        })
    }

    /// Primera palabra del filtro (ya plegada) que la fila de `s` no enseña: si
    /// la fila está en la lista, casó por un prompt. `None` sin filtro o si la
    /// fila ya lo dice todo.
    pub fn hidden_word(&self, s: &Session, filter: &str) -> Option<String> {
        let repo = self
            .catalog
            .repo(&s.repo_key)
            .map(|r| r.name.as_str())
            .unwrap_or("");
        let shown = util::fold(&format!(
            "{} {} {} {} {}",
            s.meta.title(),
            repo,
            s.meta.git_branch.as_deref().unwrap_or(""),
            s.subpath.as_deref().unwrap_or(""),
            self.harness_word(s.meta.harness)
        ));
        util::filter_words(filter)
            .into_iter()
            .find(|w| !shown.contains(w.as_str()))
    }

    /// Si la fila de `s` casa con el filtro solo gracias a sus prompts, el
    /// trozo del prompt con la primera palabra que la fila no muestra (como
    /// mucho `max` columnas), con sus mayúsculas y tildes. `None` sin filtro o
    /// si la fila ya lo dice todo.
    pub fn prompt_excerpt(&self, s: &Session, filter: &str, max: usize) -> Option<String> {
        let word = self.hidden_word(s, filter)?;
        let len = word.chars().count();
        // Plegar casi nunca cambia el número de caracteres; si lo cambia, las
        // posiciones del texto plegado no valen en el original.
        let same_length = |a: &str, b: &str| a.chars().count() == b.chars().count();
        // El primer y el último prompt están en el índice general.
        for p in [
            s.meta.last_prompt.as_deref(),
            s.meta.first_prompt.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let folded = util::fold(p);
            if let Some(at) = folded.find(word.as_str())
                && same_length(&folded, p)
            {
                return Some(util::excerpt(p, folded[..at].chars().count(), len, max));
            }
        }
        // Si no, el índice de prompts: se busca en el texto plegado y se enseña
        // la misma línea del original (plegar no toca los saltos de línea).
        let text = self.prompts.text(s.meta.harness, &s.meta.id)?;
        let at = text.find(word.as_str())?;
        let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
        let end = text[at..].find('\n').map_or(text.len(), |n| at + n);
        let line = &text[start..end];
        let nth = text[..start].matches('\n').count();
        let original = self
            .prompts
            .original(s.meta.harness, &s.meta.id)
            .and_then(|o| o.split('\n').nth(nth))
            .filter(|o| same_length(o, line));
        Some(util::excerpt(
            original.unwrap_or(line),
            text[start..at].chars().count(),
            len,
            max,
        ))
    }

    pub fn set_rows(&self, filter: &str) -> Vec<Option<usize>> {
        let mut v: Vec<Option<usize>> = (0..self.cfg.sets.len())
            .filter(|&i| filter.is_empty() || util::matches(filter, &self.cfg.sets[i].name))
            .map(Some)
            .collect();
        if filter.is_empty() {
            v.push(None);
        }
        v
    }

    /// Filas de la pantalla de un repo. El filtro busca en sus sesiones, también
    /// en los prompts (solo las de este repo: no hay búsqueda global).
    pub fn session_rows(&self, key: &str, filter: &str, pick: bool) -> Vec<SessRow> {
        let words = util::filter_words(filter);
        let mut v = vec![SessRow::New];
        if pick {
            v.push(SessRow::Latest);
        }
        if let Some(repo) = self.catalog.repo(key) {
            for &i in &repo.sessions {
                let s = &self.catalog.sessions[i];
                let hay = format!(
                    "{} {} {} {} {}",
                    s.meta.title(),
                    s.meta.git_branch.as_deref().unwrap_or(""),
                    s.meta.last_prompt.as_deref().unwrap_or(""),
                    s.subpath.as_deref().unwrap_or(""),
                    self.harness_word(s.meta.harness)
                );
                if words.is_empty() || self.row_matches(i, &words, &hay) {
                    v.push(SessRow::Session(i));
                }
            }
        }
        v
    }

    pub fn editor_rows(&self, set: usize) -> Vec<EdRow> {
        let mut v = vec![EdRow::Name, EdRow::Layout, EdRow::Window];
        if self.cfg.sets.get(set).is_some_and(|s| s.layout == SetLayout::Panes) {
            v.push(EdRow::PaneArrangement);
            if self.cfg.sets[set].pane_arrangement == PaneArrangement::MainLeft
                || self.cfg.sets[set].pane_arrangement == PaneArrangement::MainTop
            {
                v.push(EdRow::PaneMainSize);
            }
        }
        let n = self.cfg.sets.get(set).map(|s| s.entries.len()).unwrap_or(0);
        v.extend((0..n).map(EdRow::Entry));
        v.push(EdRow::Add);
        v.push(EdRow::Open);
        v
    }

    pub(crate) fn branch_rows(branches: &[String], filter: &str) -> Vec<Option<String>> {
        let words = util::filter_words(filter);
        let mut rows = if words.is_empty() {
            vec![None]
        } else {
            Vec::new()
        };
        rows.extend(branches.iter().filter_map(|branch| {
            let folded = util::fold(branch);
            words
                .iter()
                .all(|word| folded.contains(word))
                .then(|| Some(branch.clone()))
        }));
        rows
    }

    fn open_branch_picker(&mut self, set: usize, entry: usize) {
        let Some(e) = self.cfg.sets.get(set).and_then(|s| s.entries.get(entry)) else {
            return;
        };
        let repo = paths::expand(&e.repo);
        match crate::git::local_branches(&repo) {
            Ok(branches) => {
                let list = ListState {
                    idx: 0,
                    ..Default::default()
                };
                self.open_modal(Modal::BranchPicker(BranchPickerModal {
                    set,
                    entry,
                    branches,
                    filter: Filter::default(),
                    list,
                }));
            }
            Err(e) => self.toast(
                ToastKind::Error,
                format!("No se pudieron consultar las ramas: {e:#}"),
            ),
        }
    }

    fn branch_picker_key(&mut self, mut modal: BranchPickerModal, key: KeyEvent) {
        if let Some(changed) = Self::filter_key(&mut modal.filter, &key) {
            if changed {
                let rows = Self::branch_rows(&modal.branches, modal.filter.text());
                let keys: Vec<String> = rows
                    .iter()
                    .map(|b| b.as_deref().unwrap_or("\0").to_string())
                    .collect();
                modal.list.select(0, &keys);
            }
            self.modal = Some(Modal::BranchPicker(modal));
            return;
        }
        let rows = Self::branch_rows(&modal.branches, modal.filter.text());
        let keys: Vec<String> = rows
            .iter()
            .map(|b| b.as_deref().unwrap_or("\0").to_string())
            .collect();
        match key.code {
            KeyCode::Esc if !modal.filter.text().is_empty() => modal.filter.clear(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => return,
            KeyCode::Char('/') => modal.filter.editing = true,
            KeyCode::Char('r') | KeyCode::F(5) => {
                if let Some(e) = self
                    .cfg
                    .sets
                    .get(modal.set)
                    .and_then(|s| s.entries.get(modal.entry))
                {
                    match crate::git::local_branches(&paths::expand(&e.repo)) {
                        Ok(branches) => modal.branches = branches,
                        Err(e) => self.toast(
                            ToastKind::Error,
                            format!("No se pudieron consultar las ramas: {e:#}"),
                        ),
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => modal.list.step(-1, &keys),
            KeyCode::Down | KeyCode::Char('j') => modal.list.step(1, &keys),
            KeyCode::PageUp => modal.list.step(-8, &keys),
            KeyCode::PageDown => modal.list.step(8, &keys),
            KeyCode::Enter | KeyCode::Right => {
                let Some(branch) = rows.get(modal.list.idx).cloned() else {
                    self.modal = Some(Modal::BranchPicker(modal));
                    return;
                };
                if let Some(e) = self
                    .cfg
                    .sets
                    .get_mut(modal.set)
                    .and_then(|s| s.entries.get_mut(modal.entry))
                {
                    e.branch = branch.clone();
                    if self.save_config() {
                        self.toast(
                            ToastKind::Success,
                            branch.as_ref().map_or_else(
                                || "Rama desanclada de la entrada".into(),
                                |b| format!("Rama «{b}» anclada al set"),
                            ),
                        );
                    }
                }
                return;
            }
            _ => {}
        }
        self.modal = Some(Modal::BranchPicker(modal));
    }

    fn panel_keys(&self, p: Panel, filter: &str) -> Vec<String> {
        match p {
            Panel::Repos => self
                .repo_rows(filter)
                .into_iter()
                .map(|i| self.catalog.repos[i].key.clone())
                .collect(),
            Panel::Recents => self
                .recent_rows(filter)
                .into_iter()
                .map(|i| self.catalog.sessions[i].meta.id.clone())
                .collect(),
            Panel::Sets => self
                .set_rows(filter)
                .into_iter()
                .map(|i| i.map(|i| i.to_string()).unwrap_or_else(|| "+".into()))
                .collect(),
        }
    }

    pub fn sess_keys(&self, rows: &[SessRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                SessRow::New => "new".into(),
                SessRow::Latest => "latest".into(),
                SessRow::Session(i) => self.catalog.sessions[*i].meta.id.clone(),
            })
            .collect()
    }

    /// Reubica selecciones tras un refresco del catálogo.
    pub fn sync_lists(&mut self) {
        let f = self.home.filter.text().to_string();
        for p in Panel::ALL {
            let filter = if p == self.home.focus { f.as_str() } else { "" };
            let keys = self.panel_keys(p, filter);
            self.home_list(p).sync(&keys);
        }
        let mut stack = std::mem::take(&mut self.stack);
        for s in &mut stack {
            match s {
                Screen::Repo {
                    key,
                    list,
                    filter,
                    pick,
                } => {
                    let rows = self.session_rows(key, filter.text(), pick.is_some());
                    list.sync(&self.sess_keys(&rows));
                }
                Screen::PickRepo { list, filter, .. } => {
                    let keys: Vec<String> = self
                        .repo_rows(filter.text())
                        .into_iter()
                        .map(|i| self.catalog.repos[i].key.clone())
                        .collect();
                    list.sync(&keys);
                }
                Screen::SetEditor { .. } | Screen::Map { .. } | Screen::Chat { .. } => {}
            }
        }
        self.stack = stack;
    }

    /// Grafo de sesiones de la ventana `window`, recalculado como mucho cada segundo
    /// (o al llegar sesiones vivas o catálogo nuevos).
    pub fn graph(&mut self, window: usize) -> Arc<Graph> {
        if let Some(c) = &self.graph_cache
            && c.window == window
            && c.at.elapsed() < Duration::from_secs(1)
            && Arc::ptr_eq(&c.catalog, &self.catalog)
            && Arc::ptr_eq(&c.live, &self.live)
        {
            return c.graph.clone();
        }
        let ms = MAP_WINDOWS[window.min(MAP_WINDOWS.len() - 1)].0;
        let g = Arc::new(graph::build(
            &self.catalog,
            &self.live,
            &self.aliases,
            self.now_ms(),
            ms,
            MAP_MAX_NODES,
        ));
        self.graph_cache = Some(GraphCache {
            at: Instant::now(),
            window,
            catalog: self.catalog.clone(),
            live: self.live.clone(),
            graph: g.clone(),
        });
        g
    }

    fn open_map(&mut self) {
        self.push(Screen::Map {
            sel: None,
            window: 1,
            set: None,
        });
    }

    fn open_selected_set_map(&mut self) {
        let Some(index) = self.selected_set() else {
            self.toast(
                ToastKind::Info,
                "Selecciona un set para ver su mapa de sesiones",
            );
            return;
        };
        let Some(set) = self.cfg.sets.get(index) else {
            return;
        };
        self.push(Screen::Map {
            sel: None,
            window: 1,
            set: Some(set.name.clone()),
        });
    }

    /// Mapa global filtrado a las sesiones que claunch registró bajo este set.
    pub fn graph_for_set(&mut self, window: usize, set: Option<&str>) -> Arc<Graph> {
        let Some(set) = set else {
            return self.graph(window);
        };
        let live: HashMap<String, LiveSession> = self
            .live
            .iter()
            .filter(|(_, session)| session.set_name.as_deref() == Some(set))
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect();
        let member_ids: std::collections::HashSet<&str> = live.keys().map(String::as_str).collect();
        // El constructor también analiza los historiales del catálogo para
        // resolver nombres y enlaces. Si recibe el catálogo entero, puede
        // asociar una conversación ajena al set con un nodo que sí pertenece.
        // Conservamos solo las sesiones miembro y sus índices locales.
        let sessions: Vec<_> = self
            .catalog
            .sessions
            .iter()
            .filter(|session| member_ids.contains(session.meta.id.as_str()))
            .cloned()
            .collect();
        let by_id = sessions
            .iter()
            .enumerate()
            .map(|(index, session)| (session.meta.id.clone(), index))
            .collect();
        let repo_keys: std::collections::HashSet<&str> = sessions
            .iter()
            .map(|session| session.repo_key.as_str())
            .collect();
        let repos: Vec<_> = self
            .catalog
            .repos
            .iter()
            .filter(|repo| repo_keys.contains(repo.key.as_str()))
            .cloned()
            .collect();
        let repo_by_key = repos
            .iter()
            .enumerate()
            .map(|(index, repo)| (repo.key.clone(), index))
            .collect();
        let catalog = Catalog {
            sessions,
            by_id,
            repos,
            repo_by_key,
        };
        let ms = MAP_WINDOWS[window.min(MAP_WINDOWS.len() - 1)].0;
        Arc::new(graph::build(
            &catalog,
            &live,
            &self.aliases,
            self.now_ms(),
            ms,
            MAP_MAX_NODES,
        ))
    }

    pub fn home_list(&mut self, p: Panel) -> &mut ListState {
        match p {
            Panel::Repos => &mut self.home.repos,
            Panel::Recents => &mut self.home.recents,
            Panel::Sets => &mut self.home.sets,
        }
    }

    // ------------------------------------------------------------ eventos

    fn poll_model_catalog(&mut self) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let Modal::Options(mut options) = modal else {
            self.modal = Some(modal);
            return;
        };
        let mut completed = false;
        if let Some(rx) = options.model_catalog_rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok(choices)) => {
                    if let Some(field) = options
                        .fields
                        .iter_mut()
                        .find(|field| field.id == FieldId::Model)
                    {
                        merge_model_catalog(field, choices);
                    }
                    completed = true;
                    self.needs_tick = true;
                }
                Ok(Err(_error)) => {
                    completed = true;
                }
                Err(TryRecvError::Disconnected) => completed = true,
                Err(TryRecvError::Empty) => {}
            }
        }
        if completed {
            options.model_catalog_rx = None;
            self.needs_tick = true;
        }
        self.modal = Some(Modal::Options(options));
    }

    pub fn tick(&mut self) {
        self.poll_model_catalog();
        let now = Instant::now();
        self.toasts.retain(|t| now.duration_since(t.born) < t.ttl);
        if now.duration_since(self.last_poll) >= Duration::from_millis(250)
            && !self.batches.is_empty()
        {
            self.last_poll = now;
            self.poll_batches();
        }
        self.poll_handoff();
        let mut chat_changed = self.chat.poll();
        chat_changed |= self.chat.translate_completed(&self.cfg.language);
        if chat_changed {
            self.needs_tick = true;
        }
        // Demo: renueva los datos para que los mensajes «en vivo» sigan frescos.
        if self.demo {
            let epoch = self.started.elapsed().as_secs() / 30;
            if epoch != self.demo_epoch {
                self.demo_epoch = epoch;
                super::demo::refresh(self);
            }
            return;
        }
        // settings.json puede cambiar fuera (Claude, VS Code, a mano).
        if now.duration_since(self.bypass_checked) >= Duration::from_secs(3) {
            self.bypass_checked = now;
            self.bypass = claude_settings::status().map_err(|e| format!("{e:#}"));
        }
    }

    fn ask_bypass(&mut self) {
        if self.demo {
            self.toast(ToastKind::Info, "Modo demo: el bypass global no se toca");
            return;
        }
        // El bypass global es un ajuste de Claude Code: sin él no hay nada que cambiar.
        if !self.installed().contains(&Harness::Claude)
            && !claude_settings::settings_path().exists()
        {
            self.toast(
                ToastKind::Info,
                "El bypass global es de Claude Code, que no está instalado",
            );
            return;
        }
        match &self.bypass {
            Ok(s) if s.enabled => self.open_modal(Modal::Confirm(ConfirmModal {
                message: "¿Desactivar el bypass global de permisos?".into(),
                detail: "Claude volverá a pedir permiso antes de ejecutar herramientas en todas las sesiones nuevas. \
                         Se restaura el modo anterior y se respalda settings.json."
                    .into(),
                action: ConfirmAction::Bypass(false),
                yes: false,
            })),
            Ok(s) => {
                let policy = if s.blocked_by_policy { " Ojo: una política gestionada lo bloquea y no tendrá efecto." } else { "" };
                self.open_modal(Modal::Confirm(ConfirmModal {
                    message: "¿Activar bypass de permisos en TODAS las sesiones?".into(),
                    detail: format!(
                        "Escribe permissions.defaultMode = \"bypassPermissions\" en ~/.claude/settings.json. \
                         Claude ejecutará comandos, ediciones y llamadas de red sin preguntar, también en repos de \
                         producción. Para una sola sesión es más seguro usar o → Permisos.{policy}"
                    ),
                    action: ConfirmAction::Bypass(true),
                    yes: false,
                }))
            }
            Err(e) => {
                let e = e.clone();
                self.toast(ToastKind::Error, format!("No puedo leer settings.json: {e}"));
            }
        }
    }

    fn apply_bypass(&mut self, on: bool) {
        match claude_settings::set_bypass(on) {
            Ok(backup) => {
                self.bypass = claude_settings::status().map_err(|e| format!("{e:#}"));
                let state = if on { "activado" } else { "desactivado" };
                let b = backup
                    .map(|b| format!(" · respaldo {}", paths::display(&b)))
                    .unwrap_or_default();
                let kind = if on {
                    ToastKind::Warn
                } else {
                    ToastKind::Success
                };
                self.toast(
                    kind,
                    format!("Bypass global {state} (aplica a sesiones nuevas){b}"),
                );
            }
            Err(e) => self.toast(
                ToastKind::Error,
                format!("No se cambió settings.json: {e:#}"),
            ),
        }
    }

    fn poll_batches(&mut self) {
        let dir = paths::launch_dir();
        let mut done = Vec::new();
        for (bi, b) in self.batches.iter_mut().enumerate() {
            b.tokens.retain(|t| {
                let marker = dir.join(format!("{t}.started"));
                if marker.exists() {
                    let _ = std::fs::remove_file(&marker);
                    b.confirmed += 1;
                    false
                } else {
                    true
                }
            });
            if b.tokens.is_empty() || b.born.elapsed() > Duration::from_secs(15) {
                done.push(bi);
            }
        }
        for bi in done.into_iter().rev() {
            let b = self.batches.remove(bi);
            let total = b.confirmed + b.tokens.len();
            if b.tokens.is_empty() {
                let msg = if total == 1 {
                    format!("{} arrancó", b.label)
                } else {
                    format!("{}: {total}/{total} sesiones arrancaron", b.label)
                };
                self.toast(ToastKind::Success, msg);
                self.fx.shimmer();
                if self.cfg.general.exit_after_launch {
                    self.quit = true;
                }
            } else {
                self.toast(
                    ToastKind::Warn,
                    format!(
                        "{}: {}/{total} sin confirmar tras 15 s — revisa {}",
                        b.label,
                        b.tokens.len(),
                        if cfg!(windows) {
                            "Windows Terminal"
                        } else {
                            "la terminal (general.terminal)"
                        }
                    ),
                );
            }
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            let had_modal = self.modal.take().is_some();
            if !had_modal {
                if matches!(self.stack.last(), Some(Screen::Chat { .. })) {
                    if let Some(chat) = self.chat.selected_mut() {
                        chat.request_interrupt();
                    }
                } else {
                    self.quit = true;
                }
            }
            return;
        }
        if let Some(modal) = self.modal.take() {
            self.modal_key(modal, key);
            return;
        }
        match self.stack.pop() {
            None => self.home_key(key),
            Some(screen) => self.screen_key(screen, key),
        }
    }

    fn filter_key(filter: &mut Filter, key: &KeyEvent) -> Option<bool> {
        // Some(true) = consumida y el filtro cambió; Some(false) = consumida; None = no.
        if !filter.editing {
            return None;
        }
        match key.code {
            KeyCode::Esc => {
                filter.clear();
                Some(true)
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Enter
            | KeyCode::Tab
            | KeyCode::BackTab => None,
            KeyCode::Backspace if filter.input.value.is_empty() => {
                filter.editing = false;
                Some(false)
            }
            _ => filter.input.handle(key).then_some(true),
        }
    }

    fn home_key(&mut self, key: KeyEvent) {
        let focus = self.home.focus;
        if let Some(changed) = Self::filter_key(&mut self.home.filter, &key) {
            if changed {
                let keys = self.panel_keys(focus, &self.home.filter.input.value.clone());
                self.home_list(focus).select(0, &keys);
            }
            return;
        }
        let filter = self.home.filter.text().to_string();
        let keys = self.panel_keys(focus, &filter);
        let page = 8;
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.open_modal(Modal::Help),
            KeyCode::Char('r') | KeyCode::F(5) => self.refresh(),
            KeyCode::Char('/') => self.home.filter.editing = true,
            KeyCode::Esc if !filter.is_empty() => self.home.filter.clear(),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.cycle_panel(1),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.cycle_panel(-1),
            KeyCode::Char('1') => self.focus_panel(Panel::Repos),
            KeyCode::Char('2') => self.focus_panel(Panel::Recents),
            KeyCode::Char('3') => self.focus_panel(Panel::Sets),
            KeyCode::Up | KeyCode::Char('k') => self.home_list(focus).step(-1, &keys),
            KeyCode::Down | KeyCode::Char('j') => self.home_list(focus).step(1, &keys),
            KeyCode::PageUp => self.home_list(focus).step(-page, &keys),
            KeyCode::PageDown => self.home_list(focus).step(page, &keys),
            KeyCode::Home | KeyCode::Char('g') => self.home_list(focus).select(0, &keys),
            KeyCode::End | KeyCode::Char('G') => self.home_list(focus).select(usize::MAX, &keys),
            KeyCode::Enter => self.activate_home(false),
            KeyCode::Char('o') => self.activate_home(true),
            KeyCode::Char('n') => self.new_set(),
            // `m` siempre respeta el set seleccionado, aunque el foco esté en
            // otro panel. El mapa global queda como acción explícita (`M`).
            KeyCode::Char('m') => self.open_selected_set_map(),
            KeyCode::Char('M') => self.open_map(),
            KeyCode::Char('i') => match focus {
                Panel::Recents => {
                    if let Some(&i) = self.recent_rows(&filter).get(self.home.recents.idx) {
                        self.open_chat_session(i, false);
                    }
                }
                Panel::Repos => {
                    if let Some(&i) = self.repo_rows(&filter).get(self.home.repos.idx) {
                        let key = self.catalog.repos[i].key.clone();
                        self.open_repo(key.clone(), None);
                        self.open_chat_new(key, false);
                    }
                }
                Panel::Sets => self.push(Screen::Chat { row: 0 }),
            },
            KeyCode::Char('B') => self.ask_bypass(),
            KeyCode::Char('I') => self.open_integrations(),
            KeyCode::Char('L') => self.open_language(),
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_limits_panel()
            }
            KeyCode::Char('c') if focus == Panel::Recents => {
                if let Some(&i) = self.recent_rows(&filter).get(self.home.recents.idx) {
                    self.open_handoff(i);
                }
            }
            KeyCode::Char('e') if focus == Panel::Sets => {
                if let Some(i) = self.selected_set() {
                    self.push(Screen::SetEditor {
                        set: i,
                        row: 0,
                        name: TextInput::new(&self.cfg.sets[i].name),
                    });
                }
            }
            KeyCode::Delete | KeyCode::Char('d') if focus == Panel::Sets => {
                if let Some(i) = self.selected_set() {
                    self.open_modal(Modal::Confirm(ConfirmModal {
                        message: format!("¿Borrar el set «{}»?", self.cfg.sets[i].name),
                        detail: "Solo se borra el set; las sesiones no se tocan.".into(),
                        action: ConfirmAction::DeleteSet(i),
                        yes: false,
                    }));
                }
            }
            _ => {}
        }
    }

    fn selected_set(&self) -> Option<usize> {
        let rows = self.set_rows(self.home.filter.text());
        rows.get(self.home.sets.idx).copied().flatten()
    }

    fn focus_panel(&mut self, p: Panel) {
        if self.home.focus != p {
            self.home.focus = p;
            self.home.filter.clear();
        }
    }

    fn cycle_panel(&mut self, d: isize) {
        let i = Panel::ALL
            .iter()
            .position(|p| *p == self.home.focus)
            .unwrap_or(0) as isize;
        let n = Panel::ALL.len() as isize;
        self.focus_panel(Panel::ALL[((i + d).rem_euclid(n)) as usize]);
    }

    fn activate_home(&mut self, with_options: bool) {
        let filter = self.home.filter.text().to_string();
        self.home.filter.editing = false;
        match self.home.focus {
            Panel::Repos => {
                let rows = self.repo_rows(&filter);
                if let Some(&i) = rows.get(self.home.repos.idx) {
                    let key = self.catalog.repos[i].key.clone();
                    self.open_repo(key, None);
                }
            }
            Panel::Recents => {
                let rows = self.recent_rows(&filter);
                if let Some(&i) = rows.get(self.home.recents.idx) {
                    if with_options {
                        self.options_for_session(i)
                    } else {
                        self.launch_session(i)
                    }
                }
            }
            Panel::Sets => match self.set_rows(&filter).get(self.home.sets.idx).copied() {
                Some(Some(i)) if with_options => self.push(Screen::SetEditor {
                    set: i,
                    row: 0,
                    name: TextInput::new(&self.cfg.sets[i].name),
                }),
                Some(Some(i)) => self.launch_set(i),
                Some(None) => self.new_set(),
                None => {}
            },
        }
    }

    fn open_repo(&mut self, key: String, pick: Option<PickCtx>) {
        let mut list = ListState::default();
        let rows = self.session_rows(&key, "", pick.is_some());
        list.select(0, &self.sess_keys(&rows));
        self.push(Screen::Repo {
            key,
            list,
            filter: Filter::default(),
            pick,
        });
    }

    fn push(&mut self, s: Screen) {
        self.stack.push(s);
        self.fx.screen = Some(Motion::LeftToRight);
    }

    fn pop(&mut self) {
        self.fx.screen = Some(Motion::RightToLeft);
    }

    pub(crate) fn open_modal(&mut self, m: Modal) {
        self.modal = Some(m);
        self.fx.modal = true;
    }

    fn refresh(&mut self) {
        if self.demo {
            self.toast(ToastKind::Info, "Modo demo: datos de ejemplo");
            return;
        }
        // También se vuelve a mirar qué agentes hay (por si se instaló uno).
        if self.dry_run.is_none() {
            self.env = Env::resolve(&self.cfg).map_err(|e| format!("{e:#}"));
        }
        self.limits_follow_installed();
        if let Some(w) = &self.worker
            && w.send(WorkerCmd::Refresh).is_ok()
        {
            self.toast(ToastKind::Info, "Reescaneando repos y sesiones…");
            return;
        }
        self.toast(ToastKind::Error, "el indexador no responde");
    }

    /// Maneja una pantalla sacada de la pila; la vuelve a poner salvo que se cierre.
    fn screen_key(&mut self, mut screen: Screen, key: KeyEvent) {
        // Lo que la acción apile queda encima de la pantalla activa.
        let base = self.stack.len();
        let keep = match &mut screen {
            Screen::Repo { .. } => self.repo_key(&mut screen, key),
            Screen::PickRepo { .. } => self.pick_key(&mut screen, key),
            Screen::SetEditor { .. } => self.editor_key(&mut screen, key),
            Screen::Map { .. } => self.map_key(&mut screen, key),
            Screen::Chat { .. } => self.chat_key(&mut screen, key),
        };
        if keep {
            self.stack.insert(base.min(self.stack.len()), screen);
        } else {
            self.pop();
        }
    }

    fn repo_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let Screen::Repo {
            key: repo_key,
            list,
            filter,
            pick,
        } = screen
        else {
            return true;
        };
        if let Some(changed) = Self::filter_key(filter, &key) {
            if changed {
                let rows = self.session_rows(repo_key, filter.text(), pick.is_some());
                list.select(0, &self.sess_keys(&rows));
            }
            return true;
        }
        let rows = self.session_rows(repo_key, filter.text(), pick.is_some());
        let keys = self.sess_keys(&rows);
        match key.code {
            KeyCode::Esc if !filter.text().is_empty() => filter.clear(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => return false,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.open_modal(Modal::Help),
            KeyCode::Char('/') => filter.editing = true,
            KeyCode::Char('r') | KeyCode::F(5) => self.refresh(),
            // Agente de «Nueva sesión».
            KeyCode::Tab => self.cycle_new_harness(1),
            KeyCode::BackTab => self.cycle_new_harness(-1),
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_limits_panel()
            }
            KeyCode::Char('c') if pick.is_none() => {
                if let Some(SessRow::Session(i)) = rows.get(list.idx).copied() {
                    self.open_handoff(i);
                }
            }
            KeyCode::Char('i') if pick.is_none() => {
                if let Some(SessRow::Session(i)) = rows.get(list.idx).copied() {
                    self.open_chat_session(i, false);
                } else if matches!(rows.get(list.idx), Some(SessRow::New)) {
                    self.open_chat_new(repo_key.clone(), false);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => list.step(-1, &keys),
            KeyCode::Down | KeyCode::Char('j') => list.step(1, &keys),
            KeyCode::PageUp => list.step(-8, &keys),
            KeyCode::PageDown => list.step(8, &keys),
            KeyCode::Home | KeyCode::Char('g') => list.select(0, &keys),
            KeyCode::End | KeyCode::Char('G') => list.select(usize::MAX, &keys),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('o') => {
                filter.editing = false;
                let with_options = key.code == KeyCode::Char('o');
                let row = rows.get(list.idx).copied();
                let repo_key = repo_key.clone();
                match (row, *pick) {
                    (Some(r), Some(ctx)) => {
                        self.entry_options(ctx, &repo_key, r);
                    }
                    (Some(SessRow::New), None) => {
                        if with_options {
                            self.options_for_new(&repo_key)
                        } else {
                            self.launch_new(&repo_key)
                        }
                    }
                    (Some(SessRow::Session(i)), None) => {
                        if with_options {
                            self.options_for_session(i)
                        } else {
                            self.launch_session(i)
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        true
    }

    fn open_chat_session(&mut self, index: usize, from_chat: bool) {
        let Some(session) = self.catalog.sessions.get(index) else {
            return;
        };
        let harness = session.meta.harness;
        if !matches!(
            harness,
            Harness::Codex | Harness::Claude | Harness::Opencode
        ) {
            self.toast(
                ToastKind::Info,
                format!("{} aún requiere apertura externa", harness.label()),
            );
            return;
        }
        let Some(command) = self
            .env
            .as_ref()
            .ok()
            .and_then(|e| e.commands.get(&harness))
            .cloned()
        else {
            self.toast(
                ToastKind::Error,
                format!("No se encontró el ejecutable de {}", harness.label()),
            );
            return;
        };
        let cwd = session.launch_cwd.clone();
        let thread_id = session.meta.id.clone();
        let id = format!("{}:{}", harness.id(), session.meta.id);
        let set = session.process_set_name.as_deref();
        let branch = session.meta.git_branch.as_deref().unwrap_or("sin rama");
        let title = if let Some(set) = set {
            format!(
                "{set} / {} · {} · {branch}",
                session.repo_key,
                session.meta.title()
            )
        } else {
            format!("{} · {} · {branch}", session.meta.title(), session.repo_key)
        };
        let instruction = self.cfg.language.instruction();
        match harness {
            Harness::Codex => self.chat.add_codex(
                id,
                title,
                cwd,
                Some(thread_id),
                session.meta.model.clone(),
                command,
                instruction,
            ),
            Harness::Claude => self.chat.add_claude(
                id,
                title,
                cwd,
                Some(thread_id),
                Some(session.meta.file.clone()),
                session.meta.model.clone(),
                command,
                instruction,
            ),
            Harness::Opencode => self.chat.add_opencode(
                id,
                title,
                cwd,
                Some(thread_id),
                session.meta.model.clone(),
                command,
                instruction,
            ),
            _ => unreachable!("se filtraron arneses externos"),
        }
        if !from_chat {
            self.push(Screen::Chat { row: 0 });
        }
    }

    fn open_chat_new(&mut self, repo_key: String, from_chat: bool) {
        self.open_chat_new_for(Harness::Codex, repo_key, from_chat);
    }

    fn open_chat_new_for(&mut self, harness: Harness, repo_key: String, from_chat: bool) {
        let Some(repo) = self.catalog.repo(&repo_key) else {
            return;
        };
        if !matches!(
            harness,
            Harness::Codex | Harness::Claude | Harness::Opencode
        ) {
            self.toast(
                ToastKind::Info,
                format!("{} aún requiere apertura externa", harness.label()),
            );
            return;
        }
        let cwd = repo.root.clone();
        let label = repo.name.clone();
        let mut fields = Vec::new();
        if let Some(mut field) = model_field(
            harness,
            "",
            self.cfg.harness_defaults(harness).model.as_deref(),
        ) {
            self.add_model_history(harness, std::slice::from_mut(&mut field));
            fields.push(field);
        }
        let modal = OptionsModal {
            heading: format!("Nuevo chat · {}", harness.label()),
            sub: paths::display(&cwd),
            purpose: OptPurpose::Chat {
                cwd: cwd.clone(),
                label,
                from_chat,
            },
            fields,
            focus: 0,
            harness,
            defaults: None,
            model_catalog_rx: spawn_model_catalog(harness, &cwd),
        };
        self.open_modal(Modal::Options(modal));
    }

    fn chat_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let Screen::Chat { row } = screen else {
            return true;
        };
        let session_rows = self
            .catalog
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| {
                !self
                    .chat
                    .conversations
                    .iter()
                    .any(|chat| chat.thread_id.as_deref() == Some(session.meta.id.as_str()))
            })
            .map(|(i, _)| i)
            .take(300)
            .collect::<Vec<_>>();
        let chat_count = self.chat.conversations.len();
        let rows = chat_count + session_rows.len();
        match key.code {
            KeyCode::Esc => return false,
            KeyCode::Char('q') if self.chat.compose.is_empty() => self.quit = true,
            KeyCode::Up if !self.chat.compose.is_empty() => {
                self.chat.scroll = self.chat.scroll.saturating_add(1)
            }
            KeyCode::Up => *row = row.saturating_sub(1),
            KeyCode::Down if !self.chat.compose.is_empty() => {
                self.chat.scroll = self.chat.scroll.saturating_sub(1)
            }
            KeyCode::Down => *row = (*row + 1).min(rows.saturating_sub(1)),
            KeyCode::PageUp => self.chat.scroll = self.chat.scroll.saturating_add(12),
            KeyCode::PageDown => self.chat.scroll = self.chat.scroll.saturating_sub(12),
            KeyCode::Enter
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    || key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.chat.compose.push('\n')
            }
            KeyCode::Enter => {
                if self.chat.compose.is_empty() {
                    if *row < chat_count {
                        self.chat.select(self.chat.conversations[*row].id.clone());
                    } else if let Some(index) = session_rows.get(*row - chat_count).copied() {
                        self.open_chat_session(index, true);
                        *row = self
                            .chat
                            .selected
                            .as_deref()
                            .and_then(|selected| {
                                self.chat
                                    .conversations
                                    .iter()
                                    .position(|c| c.id == selected)
                            })
                            .unwrap_or(0);
                    }
                } else {
                    self.chat.send();
                }
            }
            KeyCode::Backspace => {
                self.chat.compose.pop();
            }
            KeyCode::Char('n') if self.chat.compose.is_empty() => {
                if *row < chat_count {
                    let conversation = &self.chat.conversations[*row];
                    let cwd = conversation.cwd.clone();
                    let harness = conversation.harness;
                    if let Some(repo) = self.catalog.repos.iter().find(|repo| repo.root == cwd) {
                        self.open_chat_new_for(harness, repo.key.clone(), true);
                        *row = self.chat.conversations.len().saturating_sub(1);
                    }
                } else if let Some(session) = session_rows
                    .get(*row - chat_count)
                    .and_then(|i| self.catalog.sessions.get(*i))
                {
                    self.open_chat_new_for(session.meta.harness, session.repo_key.clone(), true);
                    *row = self.chat.conversations.len().saturating_sub(1);
                } else if let Some(repo) = self.catalog.repos.first() {
                    self.open_chat_new(repo.key.clone(), true);
                    *row = self.chat.conversations.len().saturating_sub(1);
                }
            }
            KeyCode::Char('i') if self.chat.compose.is_empty() => {
                if *row < chat_count {
                    self.chat.select(self.chat.conversations[*row].id.clone());
                } else if let Some(index) = session_rows.get(*row - chat_count).copied() {
                    self.open_chat_session(index, true);
                    *row = self
                        .chat
                        .selected
                        .as_deref()
                        .and_then(|selected| {
                            self.chat
                                .conversations
                                .iter()
                                .position(|c| c.id == selected)
                        })
                        .unwrap_or(0);
                }
            }
            KeyCode::Char('o') if self.chat.compose.is_empty() && *row >= chat_count => {
                if let Some(index) = session_rows.get(*row - chat_count).copied() {
                    self.launch_session(index);
                }
            }
            KeyCode::Char('l') if self.chat.compose.is_empty() => {
                self.open_chat_output_log();
            }
            KeyCode::Char('v') if self.chat.compose.is_empty() => {
                if let Some(chat) = self.chat.selected_mut() {
                    chat.show_translation = !chat.show_translation;
                }
            }
            KeyCode::Char('a')
                if self.chat.compose.is_empty()
                    && self
                        .chat
                        .selected()
                        .is_some_and(|c| c.pending_approval.is_some()) =>
            {
                if let Some(chat) = self.chat.selected_mut() {
                    chat.approve(true);
                }
            }
            KeyCode::Char('d')
                if self.chat.compose.is_empty()
                    && self
                        .chat
                        .selected()
                        .is_some_and(|c| c.pending_approval.is_some()) =>
            {
                if let Some(chat) = self.chat.selected_mut() {
                    chat.approve(false);
                }
            }
            KeyCode::Char('x') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(chat) = self.chat.selected_mut() {
                    chat.request_interrupt();
                }
            }
            KeyCode::Char(c) => self.chat.compose.push(c),
            _ => {}
        }
        true
    }

    fn open_chat_output_log(&mut self) {
        let Some(session_id) = self.chat.selected().and_then(|chat| chat.thread_id.clone()) else {
            self.toast(
                ToastKind::Info,
                "Esta conversación no tiene una terminal registrada",
            );
            return;
        };
        let Some(session) = self.catalog.session(&session_id) else {
            self.toast(
                ToastKind::Info,
                "La sesión aún no tiene un log de terminal registrado",
            );
            return;
        };
        let Some(log_id) = session
            .process_events
            .iter()
            .rev()
            .find_map(|event| event.output_log_id.clone())
        else {
            self.toast(
                ToastKind::Info,
                "No hay salida capturada para esta sesión; abre la terminal desde claunch",
            );
            return;
        };
        let result = (|| {
            let (_, _, _, total) = crate::runtime::pty::read_log(&log_id, 0, 1)?;
            let offset = total.saturating_sub(8 * 1024);
            let (content, cursor, _, total) =
                crate::runtime::pty::read_log(&log_id, offset, 8 * 1024)?;
            anyhow::Ok((content, cursor, total))
        })();
        match result {
            Ok((content, cursor, total)) => self.open_modal(Modal::OutputLog(OutputLogModal {
                session: session.meta.title().to_string(),
                log_id,
                content,
                cursor,
                total,
                scroll: 0,
                error: None,
            })),
            Err(error) => self.toast(
                ToastKind::Error,
                format!("No se pudo leer la salida de terminal: {error:#}"),
            ),
        }
    }

    fn refresh_output_log(&mut self, modal: &mut OutputLogModal) {
        match crate::runtime::pty::read_log(&modal.log_id, modal.cursor, 8 * 1024) {
            Ok((more, cursor, _, total)) => {
                modal.content.push_str(&more);
                modal.content = tail_chars(&modal.content, 8 * 1024);
                modal.cursor = cursor;
                modal.total = total;
                modal.error = None;
            }
            Err(error) => modal.error = Some(format!("{error:#}")),
        }
    }

    fn map_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let Screen::Map { sel, window, set } = screen else {
            return true;
        };
        // Mantén las acciones del mapa dentro del mismo ámbito que el dibujo.
        // Usar el grafo global aquí hacía que las flechas/Enter buscaran índices
        // distintos de los nodos filtrados que ve el usuario en un mapa de set.
        let g = self.graph_for_set(*window, set.as_deref());
        let n = g.nodes.len();
        let cur = sel.as_deref().and_then(|k| g.index_of(k));
        let mut step = |d: isize| {
            if n > 0 {
                let i = match cur {
                    Some(i) => (i as isize + d).rem_euclid(n as isize) as usize,
                    None => 0,
                };
                *sel = Some(g.nodes[i].key.clone());
            }
        };
        match key.code {
            KeyCode::Esc | KeyCode::Backspace => return false,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.open_modal(Modal::Help),
            KeyCode::Char('r') | KeyCode::F(5) => self.refresh(),
            KeyCode::Up
            | KeyCode::Left
            | KeyCode::Char('k')
            | KeyCode::Char('h')
            | KeyCode::BackTab => step(-1),
            KeyCode::Down
            | KeyCode::Right
            | KeyCode::Char('j')
            | KeyCode::Char('l')
            | KeyCode::Tab => step(1),
            KeyCode::Char('t') => {
                *window = (*window + 1) % MAP_WINDOWS.len();
                self.graph_cache = None;
            }
            KeyCode::Char('g') if set.is_some() => {
                *set = None;
                *sel = None;
            }
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_limits_panel()
            }
            KeyCode::Char('c') => {
                let id = cur.and_then(|i| g.nodes[i].session_id.clone());
                if let Some(si) = id
                    .as_deref()
                    .and_then(|id| self.catalog.by_id.get(id).copied())
                {
                    self.open_handoff(si);
                }
            }
            KeyCode::Enter => {
                let id = cur.and_then(|i| g.nodes[i].session_id.clone());
                match id
                    .as_deref()
                    .and_then(|id| self.catalog.by_id.get(id).copied())
                {
                    Some(si) => {
                        let repo_key = self.catalog.sessions[si].repo_key.clone();
                        self.open_repo(repo_key.clone(), None);
                        let rows = self.session_rows(&repo_key, "", false);
                        let keys = self.sess_keys(&rows);
                        if let Some(pos) = rows.iter().position(|r| *r == SessRow::Session(si))
                            && let Some(Screen::Repo { list, .. }) = self.stack.last_mut()
                        {
                            list.select(pos, &keys);
                        }
                    }
                    None if cur.is_some() => {
                        self.toast(ToastKind::Info, "Esa sesión no está en este equipo")
                    }
                    None => {}
                }
            }
            _ => {}
        }
        true
    }

    fn pick_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let Screen::PickRepo { list, filter, ctx } = screen else {
            return true;
        };
        if let Some(changed) = Self::filter_key(filter, &key) {
            if changed {
                let keys: Vec<String> = self
                    .repo_rows(filter.text())
                    .into_iter()
                    .map(|i| self.catalog.repos[i].key.clone())
                    .collect();
                list.select(0, &keys);
            }
            return true;
        }
        let rows = self.repo_rows(filter.text());
        let keys: Vec<String> = rows
            .iter()
            .map(|&i| self.catalog.repos[i].key.clone())
            .collect();
        match key.code {
            KeyCode::Esc if !filter.text().is_empty() => filter.clear(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => return false,
            KeyCode::Char('/') => filter.editing = true,
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_limits_panel()
            }
            KeyCode::Up | KeyCode::Char('k') => list.step(-1, &keys),
            KeyCode::Down | KeyCode::Char('j') => list.step(1, &keys),
            KeyCode::PageUp => list.step(-8, &keys),
            KeyCode::PageDown => list.step(8, &keys),
            KeyCode::Enter | KeyCode::Right => {
                filter.editing = false;
                if let Some(k) = keys.get(list.idx).cloned() {
                    let ctx = *ctx;
                    self.open_repo(k, Some(ctx));
                }
            }
            _ => {}
        }
        true
    }

    fn editor_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let Screen::SetEditor { set, row, name } = screen else {
            return true;
        };
        let set = *set;
        if set >= self.cfg.sets.len() {
            return false;
        }
        let rows = self.editor_rows(set);
        *row = (*row).min(rows.len() - 1);
        let current = rows[*row];
        let shift = key.modifiers.contains(KeyModifiers::SHIFT)
            || key.modifiers.contains(KeyModifiers::ALT);

        if current == EdRow::Name {
            match key.code {
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Enter
                | KeyCode::Esc => {
                    self.commit_set_name(set, name);
                }
                _ => {
                    name.handle(&key);
                    return true;
                }
            }
        }
        match key.code {
            KeyCode::Esc => return false,
            KeyCode::Up if shift => self.move_entry(set, row, &rows, -1),
            KeyCode::Down if shift => self.move_entry(set, row, &rows, 1),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => *row = row.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                *row = (*row + 1).min(rows.len() - 1)
            }
            KeyCode::Char('?') => self.open_modal(Modal::Help),
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_limits_panel()
            }
            KeyCode::Char('a') => self.start_pick(set, None),
            KeyCode::Char('b') => {
                if let EdRow::Entry(i) = current {
                    self.open_branch_picker(set, i);
                }
            }
            KeyCode::Char('p') => {
                if let EdRow::Entry(i) = current {
                    let was_lead = self.cfg.sets[set].entries[i].lead;
                    for (index, entry) in self.cfg.sets[set].entries.iter_mut().enumerate() {
                        entry.lead = !was_lead && index == i;
                    }
                    if !self.save_config() {
                        return true;
                    }
                    let title = entry_label(&self.cfg.sets[set].entries[i], &self.catalog);
                    self.toast(
                        ToastKind::Success,
                        if was_lead {
                            format!("Principal explícito quitado de «{title}»")
                        } else {
                            format!("«{title}» será el principal del set")
                        },
                    );
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter
                if matches!(
                    current,
                    EdRow::Layout
                        | EdRow::Window
                        | EdRow::PaneArrangement
                        | EdRow::PaneMainSize
                ) =>
            {
                let d: isize = if key.code == KeyCode::Left { -1 } else { 1 };
                let s = &mut self.cfg.sets[set];
                match current {
                    EdRow::Layout => {
                        s.layout = cycle(&SetLayout::ALL, s.layout, d);
                        if s.layout == SetLayout::Panes {
                            *row = 3;
                        }
                    }
                    EdRow::Window => s.window = cycle(&SetWindow::ALL, s.window, d),
                    EdRow::PaneArrangement => {
                        s.pane_arrangement = cycle(&PaneArrangement::ALL, s.pane_arrangement, d)
                    }
                    EdRow::PaneMainSize => {
                        s.pane_main_size = (s.pane_main_size as isize + d * 5).clamp(30, 80) as u8
                    }
                    _ => {}
                }
                self.save_config();
            }
            KeyCode::Enter => match current {
                EdRow::Name => *row = 1,
                EdRow::Entry(i) => self.edit_entry(set, i),
                EdRow::Add => self.start_pick(set, None),
                EdRow::Open => self.launch_set(set),
                _ => {}
            },
            KeyCode::Delete | KeyCode::Char('d') => {
                if let EdRow::Entry(i) = current {
                    let title = entry_label(&self.cfg.sets[set].entries[i], &self.catalog);
                    self.open_modal(Modal::Confirm(ConfirmModal {
                        message: format!("¿Quitar «{title}» del set?"),
                        detail: "La sesión no se borra.".into(),
                        action: ConfirmAction::RemoveEntry(set, i),
                        yes: false,
                    }));
                }
            }
            _ => {}
        }
        true
    }

    fn commit_set_name(&mut self, set: usize, name: &TextInput) {
        let n = name.value.trim();
        if n.is_empty() {
            self.toast(ToastKind::Warn, "El set necesita un nombre");
            return;
        }
        if self.cfg.sets[set].name != n {
            self.cfg.sets[set].name = n.to_string();
            self.save_config();
        }
    }

    fn move_entry(&mut self, set: usize, row: &mut usize, rows: &[EdRow], d: isize) {
        let EdRow::Entry(i) = rows[*row] else { return };
        let n = self.cfg.sets[set].entries.len() as isize;
        let j = i as isize + d;
        if j < 0 || j >= n {
            return;
        }
        self.cfg.sets[set].entries.swap(i, j as usize);
        *row = (*row as isize + d) as usize;
        self.save_config();
    }

    fn start_pick(&mut self, set: usize, replace: Option<usize>) {
        let mut list = ListState::default();
        let keys: Vec<String> = self.catalog.repos.iter().map(|r| r.key.clone()).collect();
        list.select(0, &keys);
        self.push(Screen::PickRepo {
            list,
            filter: Filter::default(),
            ctx: PickCtx { set, replace },
        });
    }

    fn new_set(&mut self) {
        if self.cfg_error.is_some() {
            self.toast(
                ToastKind::Warn,
                "config.toml inválido: corrígelo antes de crear sets",
            );
            return;
        }
        let n = self.cfg.sets.len() + 1;
        self.cfg.sets.push(SessionSet {
            name: format!("Set {n}"),
            ..Default::default()
        });
        let i = self.cfg.sets.len() - 1;
        self.save_config();
        self.home.focus = Panel::Sets;
        let keys = self.panel_keys(Panel::Sets, "");
        self.home.sets.select(i, &keys);
        self.push(Screen::SetEditor {
            set: i,
            row: 0,
            name: TextInput::new(&self.cfg.sets[i].name),
        });
    }

    fn edit_entry(&mut self, set: usize, i: usize) {
        let e = self.cfg.sets[set].entries[i].clone();
        let repo_name = self
            .catalog
            .repo_for_path(&paths::expand(&e.repo))
            .map(|r| r.name.clone())
            .unwrap_or_else(|| folder_name(&e.repo));
        let harness = self.entry_harness(&e);
        let default_title = default_entry_title(&repo_name, &e.session, harness, &self.catalog);
        let ctx = PickCtx {
            set,
            replace: Some(i),
        };
        let modal = self.build_entry_modal(
            ctx,
            e.repo.clone(),
            e.cwd.clone(),
            e.session.clone(),
            harness,
            default_title,
            Some(&e),
        );
        self.open_modal(Modal::Options(modal));
    }

    /// Tras elegir sesión para un set: abre el modal de la entrada.
    fn entry_options(&mut self, ctx: PickCtx, repo_key: &str, row: SessRow) {
        let Some(repo) = self.catalog.repo(repo_key) else {
            return;
        };
        let repo_root = repo.root.to_string_lossy().into_owned();
        let repo_name = repo.name.clone();
        // Nueva y «última» usan el agente elegido con ⇥ (se puede cambiar en el modal).
        let (session, cwd, harness) = match row {
            SessRow::New => (SessionRef::New, None, self.new_session_harness()),
            SessRow::Latest => (SessionRef::Latest, None, self.new_session_harness()),
            SessRow::Session(i) => {
                let s = &self.catalog.sessions[i];
                let cwd = (paths::key(&s.launch_cwd) != repo.key)
                    .then(|| s.launch_cwd.to_string_lossy().into_owned());
                (SessionRef::Id(s.meta.id.clone()), cwd, s.meta.harness)
            }
        };
        let default_title = default_entry_title(&repo_name, &session, harness, &self.catalog);
        let modal =
            self.build_entry_modal(ctx, repo_root, cwd, session, harness, default_title, None);
        self.open_modal(Modal::Options(modal));
    }

    #[allow(clippy::too_many_arguments)]
    fn build_entry_modal(
        &self,
        ctx: PickCtx,
        repo: String,
        cwd: Option<String>,
        session: SessionRef,
        harness: Harness,
        default_title: String,
        existing: Option<&SetEntry>,
    ) -> OptionsModal {
        let o = existing.map(|e| e.options.clone()).unwrap_or_default();
        // Una entrada «Nueva sesión» sin modelo o permisos propios sigue a los
        // predeterminados del agente: el modal los enseña como valor inicial.
        let defaults = (session == SessionRef::New).then(|| self.cfg.harness_defaults(harness));
        let shown = defaults
            .as_ref()
            .map_or_else(|| o.clone(), |d| with_defaults(o.clone(), d));
        let mut fields = vec![Field::text(
            FieldId::Title,
            "Título",
            existing.and_then(|e| e.title.as_deref()).unwrap_or(""),
            &default_title,
        )];
        if cfg!(windows) {
            fields.push(shell_field(o.shell.unwrap_or(self.default_shell())));
        }
        // El agente se elige para sesiones nuevas y «última»; una sesión concreta ya tiene el suyo.
        if !matches!(session, SessionRef::Id(_))
            && let Some(f) = self.harness_field(harness)
        {
            fields.push(f);
        }
        let mut dependent = harness_fields(
            harness,
            session != SessionRef::New,
            &shown,
            defaults.as_ref(),
        );
        self.add_model_history(harness, &mut dependent);
        fields.extend(dependent);
        fields.push(color_field(
            &existing
                .and_then(|e| e.tab_color.clone())
                .unwrap_or_else(|| self.tab_color(harness)),
        ));
        let what = match &session {
            SessionRef::New => "Nueva sesión".to_string(),
            SessionRef::Latest => "Última sesión (al abrir)".to_string(),
            SessionRef::Id(id) => self
                .catalog
                .session(id)
                .map(|s| s.meta.title().to_string())
                .unwrap_or_else(|| id.clone()),
        };
        let model_cwd = PathBuf::from(cwd.as_deref().unwrap_or(&repo));
        OptionsModal {
            heading: format!(
                "{} · {}",
                if ctx.replace.is_some() {
                    "Editar entrada"
                } else {
                    "Añadir al set"
                },
                util::truncate(&what, 36)
            ),
            sub: paths::display(Path::new(cwd.as_deref().unwrap_or(&repo))),
            purpose: OptPurpose::Entry {
                ctx,
                repo,
                cwd,
                session,
                own: o,
            },
            fields,
            focus: 0,
            harness,
            defaults,
            model_catalog_rx: spawn_model_catalog(harness, &model_cwd),
        }
    }

    /// Campo «Agente»: los harness que se pueden lanzar (y el actual, aunque
    /// falte). `None` si no hay nada que elegir.
    fn harness_field(&self, current: Harness) -> Option<Field> {
        let mut all = self.installed();
        if !all.contains(&current) {
            all.push(current);
            all.sort();
        }
        let opts = all
            .iter()
            .map(|h| (h.id().to_string(), h.label().to_string()))
            .collect();
        (all.len() > 1).then(|| Field::cycle(FieldId::Harness, "Agente", opts, current.id()))
    }

    /// Ofrece modelos observados recientemente en conversaciones del mismo
    /// arnés. Esto mantiene las opciones cercanas a los proveedores/cuentas
    /// configurados localmente y evita depender de catálogos genéricos caducos.
    fn add_model_history(&self, harness: Harness, fields: &mut [Field]) {
        let Some(field) = fields.iter_mut().find(|field| field.id == FieldId::Model) else {
            return;
        };
        let FieldKind::Cycle { opts, .. } = &mut field.kind else {
            return;
        };
        let mut models = self
            .catalog
            .sessions
            .iter()
            .filter(|session| session.meta.harness == harness)
            .filter_map(|session| {
                session
                    .meta
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
                    .map(|model| (session.meta.mtime_ms, model.to_string()))
            })
            .collect::<Vec<_>>();
        models.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
        let mut known = std::collections::HashSet::new();
        let mut at = 1.min(opts.len());
        for (_, model) in models {
            if known.insert(model.clone()) && !opts.iter().any(|(value, _)| value == &model) {
                opts.insert(at, (model.clone(), model));
                at += 1;
                if at >= 32 {
                    break;
                }
            }
        }
    }

    /// Cambia el harness del modal: rehace los campos que dependen de él y
    /// conserva el resto (destino, shell, título, nombre…).
    fn set_modal_harness(&mut self, m: &mut OptionsModal, h: Harness) {
        let old_color = self.tab_color(m.harness);
        m.harness = h;
        let existing = match &mut m.purpose {
            OptPurpose::Launch { existing, .. } => existing.is_some(),
            OptPurpose::Entry { session, own, .. } => {
                // Lo que la entrada tenía era para el agente anterior: los campos
                // vuelven a los predeterminados del nuevo y la entrada los sigue.
                *own = LaunchOptions::default();
                *session != SessionRef::New
            }
            OptPurpose::Chat { .. } => false,
        };
        let old: Vec<Field> = std::mem::take(&mut m.fields);
        let typed: HashMap<FieldId, String> = old
            .iter()
            .filter(|f| matches!(f.id, FieldId::Name | FieldId::Worktree))
            .map(|f| (f.id, f.value()))
            .collect();
        // Modelo y permisos empiezan en los predeterminados del agente nuevo.
        if m.defaults.is_some() {
            m.defaults = Some(self.cfg.harness_defaults(h));
        }
        let start = m.defaults.clone().unwrap_or_default();
        let mut fresh = harness_fields(h, existing, &start, m.defaults.as_ref());
        self.add_model_history(h, &mut fresh);
        m.model_catalog_rx = spawn_model_catalog(h, &m.model_cwd());
        for f in &mut fresh {
            if let (Some(v), FieldKind::Text { input, .. }) = (typed.get(&f.id), &mut f.kind) {
                *input = TextInput::new(v);
            }
        }
        let mut fresh = Some(fresh);
        for f in old {
            if f.id.depends_on_harness() {
                continue;
            }
            let is_agent = f.id == FieldId::Harness;
            // El color sigue al harness mientras no se haya elegido otro.
            let f = if f.id == FieldId::Color && f.value().eq_ignore_ascii_case(&old_color) {
                color_field(&self.tab_color(h))
            } else {
                f
            };
            m.fields.push(f);
            if is_agent && let Some(fresh) = fresh.take() {
                m.fields.extend(fresh);
            }
        }
        // El título por defecto de una entrada nombra al agente: también cambia.
        if let OptPurpose::Entry { repo, session, .. } = &m.purpose {
            let repo_name = self
                .catalog
                .repo_for_path(&paths::expand(repo))
                .map(|r| r.name.clone())
                .unwrap_or_else(|| folder_name(repo));
            let default_title = default_entry_title(&repo_name, session, h, &self.catalog);
            if let Some(Field {
                kind: FieldKind::Text { placeholder, .. },
                ..
            }) = m.fields.iter_mut().find(|f| f.id == FieldId::Title)
            {
                *placeholder = default_title;
            }
        }
        m.focus = m
            .fields
            .iter()
            .position(|f| f.id == FieldId::Harness)
            .unwrap_or(0);
    }

    fn launch_fields(&self, harness: Harness, existing: bool) -> Vec<Field> {
        let g = &self.cfg.general;
        let target = match g.default_target {
            Target::Tab => "tab",
            Target::Window => "window",
            Target::Here => "here",
        };
        let mut f = vec![Field::cycle(
            FieldId::Target,
            "Destino",
            Target::ALL
                .iter()
                .map(|t| {
                    let v = match t {
                        Target::Tab => "tab",
                        Target::Window => "window",
                        Target::Here => "here",
                    };
                    (v.to_string(), t.label().to_string())
                })
                .collect(),
            target,
        )];
        // La shell solo se elige en Windows; en Linux la sesión usa `$SHELL`.
        if cfg!(windows) {
            f.push(shell_field(g.default_shell));
        }
        // El agente solo se elige al crear: una sesión existente ya tiene el suyo.
        if !existing && let Some(a) = self.harness_field(harness) {
            f.push(a);
        }
        // Una sesión nueva empieza con los predeterminados del agente; al
        // reanudar, en blanco: la sesión sigue con lo suyo.
        let defaults = (!existing).then(|| self.cfg.harness_defaults(harness));
        let mut dependent = harness_fields(
            harness,
            existing,
            &defaults.clone().unwrap_or_default(),
            defaults.as_ref(),
        );
        self.add_model_history(harness, &mut dependent);
        f.extend(dependent);
        f
    }

    fn options_for_session(&mut self, i: usize) {
        let s = &self.catalog.sessions[i];
        let label = self
            .catalog
            .repo(&s.repo_key)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let harness = s.meta.harness;
        let modal = OptionsModal {
            heading: format!("Abrir · {}", util::truncate(s.meta.title(), 40)),
            sub: paths::display(&s.launch_cwd),
            purpose: OptPurpose::Launch {
                cwd: s.launch_cwd.clone(),
                label,
                title: s.meta.title().to_string(),
                existing: Some(s.meta.id.clone()),
                file: Some(s.meta.file.clone()),
            },
            fields: self.launch_fields(harness, true),
            focus: 0,
            harness,
            defaults: None,
            model_catalog_rx: spawn_model_catalog(harness, &s.launch_cwd),
        };
        self.open_modal(Modal::Options(modal));
    }

    fn options_for_new(&mut self, repo_key: &str) {
        let Some(r) = self.catalog.repo(repo_key) else {
            return;
        };
        let harness = self.new_session_harness();
        let modal = OptionsModal {
            heading: format!("Nueva sesión · {}", util::truncate(&r.name, 40)),
            sub: paths::display(&r.root),
            purpose: OptPurpose::Launch {
                cwd: r.root.clone(),
                label: r.name.clone(),
                title: new_session_title(&r.name, harness),
                existing: None,
                file: None,
            },
            fields: self.launch_fields(harness, false),
            focus: 0,
            harness,
            defaults: Some(self.cfg.harness_defaults(harness)),
            model_catalog_rx: spawn_model_catalog(harness, &r.root),
        };
        self.open_modal(Modal::Options(modal));
    }

    // ------------------------------------------------------------ modales

    fn modal_key(&mut self, modal: Modal, key: KeyEvent) {
        match modal {
            Modal::Help => {}
            Modal::Options(m) => self.options_key(m, key),
            Modal::Guard(m) => self.guard_key(m, key),
            Modal::Confirm(m) => self.confirm_key(m, key),
            Modal::Usage(m) => self.limits_panel_key(m, key),
            Modal::Handoff(m) => self.handoff_key(m, key),
            Modal::BranchPicker(m) => self.branch_picker_key(m, key),
            Modal::Language(m) => self.language_key(m, key),
            Modal::Integrations(m) => self.integrations_key(m, key),
            Modal::OutputLog(mut m) => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('l') => return,
                    KeyCode::Char('r') => self.refresh_output_log(&mut m),
                    KeyCode::Up | KeyCode::Char('k') => m.scroll = m.scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => m.scroll = m.scroll.saturating_add(1),
                    KeyCode::PageUp => m.scroll = m.scroll.saturating_sub(10),
                    KeyCode::PageDown => m.scroll = m.scroll.saturating_add(10),
                    _ => {}
                }
                self.modal = Some(Modal::OutputLog(m));
            }
        }
    }

    fn open_language(&mut self) {
        self.open_modal(Modal::Language(LanguageModal {
            locale: TextInput::new(&self.cfg.language.response_locale),
            enforce: self.cfg.language.enforce,
            auto_translate: self.cfg.language.auto_translate,
            selected: 0,
        }));
    }

    fn language_key(&mut self, mut modal: LanguageModal, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.modal = Some(Modal::Language(modal));
            return;
        }
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter if modal.selected < 3 => {
                modal.selected = (modal.selected + 1).min(3);
            }
            KeyCode::Up | KeyCode::BackTab => modal.selected = modal.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => modal.selected = (modal.selected + 1).min(3),
            KeyCode::Enter if modal.selected == 3 => {
                let locale = modal.locale.value.trim();
                if (modal.enforce || modal.auto_translate) && !valid_locale(locale) {
                    self.toast(
                        ToastKind::Warn,
                        "Indica un locale BCP 47 válido, por ejemplo es-VE",
                    );
                    self.modal = Some(Modal::Language(modal));
                    return;
                }
                if self.demo {
                    self.toast(
                        ToastKind::Info,
                        "Modo demo: la preferencia de idioma no se guarda",
                    );
                    self.modal = Some(Modal::Language(modal));
                    return;
                }
                self.cfg.language.response_locale = locale.to_string();
                self.cfg.language.enforce = modal.enforce;
                self.cfg.language.auto_translate = modal.auto_translate;
                self.cfg.language.provider = modal.auto_translate.then(|| "google".into());
                if self.save_config() {
                    self.toast(ToastKind::Success, "Preferencia de idioma guardada");
                }
                return;
            }
            KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right if modal.selected == 1 => {
                modal.enforce = !modal.enforce
            }
            KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right if modal.selected == 2 => {
                modal.auto_translate = !modal.auto_translate
            }
            _ if modal.selected == 0 => {
                modal.locale.handle(&key);
            }
            _ => {}
        }
        self.modal = Some(Modal::Language(modal));
    }

    fn open_integrations(&mut self) {
        self.open_modal(Modal::Integrations(IntegrationsModal::new(&self.cfg)));
    }

    fn integrations_key(&mut self, mut m: IntegrationsModal, key: KeyEvent) {
        let ctrl_alt = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let view = m.view.clone();
        match view {
            IntegrationsView::Menu => match key.code {
                KeyCode::Esc | KeyCode::Char('q') if !ctrl_alt => return,
                KeyCode::Up | KeyCode::Char('k') => m.step(-1),
                KeyCode::Down | KeyCode::Char('j') => m.step(1),
                KeyCode::Char('r') | KeyCode::F(5) => {
                    m.refresh(&self.cfg);
                    m.error = None;
                    m.note = Some("Estado actualizado".into());
                }
                KeyCode::Char(' ') if !ctrl_alt => {
                    if let Some(action) = m.selected_action()
                        && action.is_toggle()
                    {
                        self.toggle_integration_opt_in(&mut m, action);
                    }
                }
                KeyCode::Enter => match m.selected_action() {
                    Some(MenuAction::ConnectExisting) => {
                        m.url = TextInput::new(m.status.hub_url.as_deref().unwrap_or(""));
                        m.secret = TextInput::new("");
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Url;
                    }
                    Some(MenuAction::CloneRepo) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Confirm(PendingAction::CloneRepo);
                    }
                    Some(MenuAction::StartLocal) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Confirm(PendingAction::StartLocal);
                    }
                    Some(MenuAction::StopLocal) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Confirm(PendingAction::StopLocal);
                    }
                    Some(MenuAction::InstallClients) => {
                        if !m.status.configured {
                            m.error = Some("conecta un hub o inicia el hub local primero".into());
                        } else {
                            m.clients = m
                                .status
                                .available_clients
                                .iter()
                                .map(|h| {
                                    (
                                        *h,
                                        m.status.installed_clients.iter().any(|c| c == h.id()),
                                    )
                                })
                                .collect();
                            m.client_sel = 0;
                            m.error = None;
                            m.note = None;
                            m.view = IntegrationsView::SelectClients;
                        }
                    }
                    Some(MenuAction::RevertClients) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Confirm(PendingAction::RevertClients);
                    }
                    Some(MenuAction::ForgetConnection) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Confirm(PendingAction::ForgetConnection);
                    }
                    Some(MenuAction::Language) => {
                        self.open_language();
                        return;
                    }
                    Some(MenuAction::Continuity) => {
                        m.error = None;
                        m.note = None;
                        m.view = IntegrationsView::Continuity;
                    }
                    Some(MenuAction::BackgroundApproval)
                    | Some(MenuAction::WakeInactive) => {
                        if let Some(action) = m.selected_action() {
                            self.toggle_integration_opt_in(&mut m, action);
                        }
                    }
                    Some(MenuAction::Refresh) => {
                        m.refresh(&self.cfg);
                        m.error = None;
                        m.note = Some("Estado actualizado".into());
                    }
                    Some(MenuAction::Close) | None => return,
                },
                _ => {}
            },
            IntegrationsView::Url => match key.code {
                KeyCode::Esc => {
                    m.view = IntegrationsView::Menu;
                    m.error = None;
                }
                KeyCode::Enter if !ctrl_alt => match crate::integrations::normalize_hub_url(&m.url.value) {
                    Ok(url) => {
                        m.url = TextInput::new(&url);
                        m.secret = TextInput::new("");
                        m.error = None;
                        m.view = IntegrationsView::Secret;
                    }
                    Err(error) => m.error = Some(format!("{error:#}")),
                },
                _ if !ctrl_alt => {
                    m.url.handle(&key);
                }
                _ => {}
            },
            IntegrationsView::Secret => match key.code {
                KeyCode::Esc => {
                    m.view = IntegrationsView::Url;
                    m.error = None;
                }
                KeyCode::Enter if !ctrl_alt => {
                    let result = if self.demo || self.read_only {
                        Err(anyhow::anyhow!("modo demo/solo lectura: no se guarda nada"))
                    } else {
                        crate::integrations::connect_existing(&m.url.value, &m.secret.value)
                    };
                    match result {
                        Ok(url) => {
                            m.refresh(&self.cfg);
                            m.view = IntegrationsView::Menu;
                            m.error = None;
                            m.note = Some(format!("Conectado a Agent Intercom en {url}"));
                            self.toast(ToastKind::Success, format!("Agent Intercom conectado: {url}"));
                        }
                        Err(error) => m.error = Some(format!("{error:#}")),
                    }
                }
                _ if !ctrl_alt => {
                    m.secret.handle(&key);
                }
                _ => {}
            },
            IntegrationsView::SelectClients => match key.code {
                KeyCode::Esc => {
                    m.view = IntegrationsView::Menu;
                    m.error = None;
                }
                KeyCode::Up | KeyCode::Char('k') => m.step(-1),
                KeyCode::Down | KeyCode::Char('j') => m.step(1),
                KeyCode::Char(' ') if !m.clients.is_empty() => {
                    if let Some((_, checked)) = m.clients.get_mut(m.client_sel) {
                        *checked = !*checked;
                    }
                }
                KeyCode::Char('a') if !m.clients.is_empty() => {
                    let all_on = m.clients.iter().all(|(_, on)| *on);
                    for (_, on) in &mut m.clients {
                        *on = !all_on;
                    }
                }
                KeyCode::Enter if !ctrl_alt => {
                    let selected: Vec<Harness> = m
                        .clients
                        .iter()
                        .filter(|(_, on)| *on)
                        .map(|(h, _)| *h)
                        .collect();
                    if selected.is_empty() {
                        m.error = Some("marca al menos un agente con espacio".into());
                    } else if self.demo || self.read_only {
                        m.error = Some("modo demo/solo lectura: no se instala nada".into());
                    } else {
                        match crate::integrations::install_clients(&selected) {
                            Ok(note) => {
                                m.refresh(&self.cfg);
                                m.view = IntegrationsView::Menu;
                                m.error = None;
                                m.note = Some(note.clone());
                                self.toast(ToastKind::Success, note);
                            }
                            Err(error) => m.error = Some(format!("{error:#}")),
                        }
                    }
                }
                _ => {}
            },
            IntegrationsView::Confirm(action) => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    m.view = IntegrationsView::Menu;
                    m.error = None;
                }
                KeyCode::Char('s') | KeyCode::Char('y') | KeyCode::Char('S') | KeyCode::Char('Y') | KeyCode::Enter
                    if !ctrl_alt =>
                {
                    let result = if self.demo || self.read_only {
                        Err(anyhow::anyhow!("modo demo/solo lectura: no se ejecuta"))
                    } else {
                        match action {
                            PendingAction::CloneRepo => crate::integrations::clone_repo()
                                .map(|path| format!("Agent Intercom clonado en {}", path.display())),
                            PendingAction::StartLocal => crate::integrations::start_local_hub()
                                .map(|url| format!("Hub local activo en {url}")),
                            PendingAction::StopLocal => crate::integrations::stop_local_hub()
                                .map(|stopped| if stopped { "Hub local detenido".to_string() } else { "El hub local no estaba activo".to_string() }),
                            PendingAction::RevertClients => crate::integrations::revert_clients(),
                            PendingAction::ForgetConnection => crate::integrations::forget_connection()
                                .map(|()| "Conexión de Agent Intercom olvidada".to_string()),
                        }
                    };
                    match result {
                        Ok(note) => {
                            m.refresh(&self.cfg);
                            m.view = IntegrationsView::Menu;
                            m.error = None;
                            m.note = Some(note.clone());
                            self.toast(ToastKind::Success, note);
                        }
                        Err(error) => m.error = Some(format!("{error:#}")),
                    }
                }
                _ => {}
            },
            IntegrationsView::Continuity => match key.code {
                KeyCode::Esc => {
                    m.view = IntegrationsView::Menu;
                    m.error = None;
                }
                KeyCode::Char('r') | KeyCode::F(5) => {
                    m.refresh(&self.cfg);
                    m.error = None;
                    m.note = Some("Estado actualizado".into());
                }
                _ => {}
            },
        }
        self.modal = Some(Modal::Integrations(m));
    }

    /// Alterna un opt-in del modal Integraciones y lo guarda en `config.toml`.
    /// En demo o solo lectura no se escribe nada; si guardar falla se revierte
    /// el cambio en memoria para no dejar la config a medias.
    fn toggle_integration_opt_in(&mut self, m: &mut IntegrationsModal, action: MenuAction) {
        if self.demo || self.read_only {
            m.error = Some("modo demo/solo lectura: no se guarda nada".into());
            return;
        }
        let (label, on) = match action {
            MenuAction::BackgroundApproval => {
                self.cfg.opt_in.background_auto_approval =
                    !self.cfg.opt_in.background_auto_approval;
                (
                    "Aprobación automática en segundo plano",
                    self.cfg.opt_in.background_auto_approval,
                )
            }
            MenuAction::WakeInactive => {
                self.cfg.opt_in.wake_inactive = !self.cfg.opt_in.wake_inactive;
                ("Aviso wake a agentes inactivos", self.cfg.opt_in.wake_inactive)
            }
            _ => return,
        };
        if self.save_config() {
            m.opt_in = self.cfg.opt_in.clone();
            m.error = None;
            m.note = Some(format!(
                "{label}: {}",
                if on { "activado" } else { "desactivado" }
            ));
        } else {
            match action {
                MenuAction::BackgroundApproval => {
                    self.cfg.opt_in.background_auto_approval =
                        !self.cfg.opt_in.background_auto_approval;
                    m.opt_in.background_auto_approval =
                        self.cfg.opt_in.background_auto_approval;
                }
                MenuAction::WakeInactive => {
                    self.cfg.opt_in.wake_inactive = !self.cfg.opt_in.wake_inactive;
                    m.opt_in.wake_inactive = self.cfg.opt_in.wake_inactive;
                }
                _ => {}
            }
            m.error = Some("no se pudo guardar la configuración".into());
        }
    }

    fn options_key(&mut self, mut m: OptionsModal, key: KeyEvent) {
        let n = m.fields.len();
        let is_text = matches!(m.fields[m.focus].kind, FieldKind::Text { .. });
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                self.submit_options(m);
                return;
            }
            // Con Ctrl: las letras sueltas van al campo de texto (dec §8).
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.save_defaults(&mut m)
            }
            KeyCode::Up | KeyCode::BackTab => m.focus = (m.focus + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => m.focus = (m.focus + 1) % n,
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if !is_text => {
                if let FieldKind::Cycle { opts, idx } = &mut m.fields[m.focus].kind {
                    let len = opts.len();
                    *idx = if key.code == KeyCode::Left {
                        (*idx + len - 1) % len
                    } else {
                        (*idx + 1) % len
                    };
                }
                // Otro agente: otros modelos, permisos y opciones.
                if m.fields[m.focus].id == FieldId::Harness
                    && let Some(h) = Harness::parse(&m.fields[m.focus].value())
                {
                    self.set_modal_harness(&mut m, h);
                }
            }
            _ => {
                if let FieldKind::Text { input, .. } = &mut m.fields[m.focus].kind {
                    input.handle(&key);
                }
            }
        }
        self.modal = Some(Modal::Options(m));
    }

    /// `Ctrl+S`: guarda el modelo y los permisos del modal como predeterminados
    /// del agente en `[harness.<id>]` (un campo en blanco los borra). Solo en el
    /// modal de una sesión nueva, que es donde se aplican y donde los campos
    /// empiezan en ellos: en el de una sesión que se reanuda los campos están
    /// en blanco y guardar los borraría sin querer.
    fn save_defaults(&mut self, m: &mut OptionsModal) {
        if m.defaults.is_none() {
            self.toast(
                ToastKind::Info,
                "Los predeterminados se guardan desde las opciones de una sesión nueva",
            );
            return;
        }
        if self.cfg_error.is_some() {
            self.toast(
                ToastKind::Warn,
                "config.toml inválido: no se guardan cambios hasta corregirlo",
            );
            return;
        }
        let h = m.harness;
        let before = self.cfg.harness.get(&h).cloned();
        let entry = self.cfg.harness.entry(h).or_default();
        // Un campo que el agente no tiene no toca lo que se escribió a mano.
        if m.field(FieldId::Model).is_some() {
            entry.model = m.get(FieldId::Model);
        }
        if m.field(FieldId::Permission).is_some() {
            entry.permission_mode = m.get(FieldId::Permission);
        }
        // Sin nada propio, sin tabla: `[harness.<id>]` no se escribe vacía.
        if *entry == crate::config::HarnessCfg::default() {
            self.cfg.harness.remove(&h);
        }
        if !self.save_config() {
            match before {
                Some(b) => self.cfg.harness.insert(h, b),
                None => self.cfg.harness.remove(&h),
            };
            return;
        }
        let d = self.cfg.harness_defaults(h);
        let mut parts = Vec::new();
        if let Some(model) = &d.model {
            parts.push(format!("modelo {model}"));
        }
        if let Some(p) = &d.permission_mode {
            let label = h
                .info()
                .permissions
                .iter()
                .find(|x| x.value == p)
                .map_or(p.as_str(), |x| x.label);
            parts.push(format!("permisos {label}"));
        }
        let text = if parts.is_empty() {
            format!("Predeterminados de {} borrados", h.label())
        } else {
            format!(
                "Predeterminados de {} guardados ({})",
                h.label(),
                parts.join(" · ")
            )
        };
        self.toast(ToastKind::Success, text);
        if let Some(t) = self.toasts.last_mut() {
            t.ttl = Duration::from_secs(8);
        }
        // La opción en blanco pasa a nombrar el predeterminado nuevo.
        m.defaults = Some(d.clone());
        for f in &mut m.fields {
            let fresh = match f.id {
                FieldId::Model => {
                    let mut field = model_field(h, &f.value(), d.model.as_deref());
                    if let Some(field) = field.as_mut() {
                        self.add_model_history(h, std::slice::from_mut(field));
                    }
                    field
                }
                FieldId::Permission => {
                    permission_field(h, &f.value(), d.permission_mode.as_deref())
                }
                _ => None,
            };
            if let Some(fresh) = fresh {
                *f = fresh;
            }
        }
    }

    fn submit_options(&mut self, m: OptionsModal) {
        let opts = m.launch_options();
        // Sin rellenar con los predeterminados: distingue la opción en blanco.
        let raw = m.options();
        let target = m.target();
        let entry_title = m
            .field(FieldId::Title)
            .map(Field::value)
            .filter(|t| !t.is_empty());
        let entry_color = m.field(FieldId::Color).map(Field::value);
        let harness = m.harness;
        match m.purpose {
            OptPurpose::Launch {
                cwd,
                label,
                title,
                existing,
                file,
            } => {
                let mode = match existing {
                    Some(id) if opts.fork => Mode::Fork(id),
                    Some(id) => Mode::Resume(id),
                    None => Mode::New,
                };
                let title = match (&mode, opts.name.as_deref()) {
                    (Mode::New, Some(n)) => format!("{label} · {n}"),
                    // El agente pudo cambiar en el modal: el título lo sigue.
                    (Mode::New, None) => new_session_title(&label, harness),
                    (Mode::Fork(_), _) => format!("{title} (fork)"),
                    _ => title,
                };
                let planned = Planned {
                    cwd,
                    label,
                    title,
                    harness,
                    lead: false,
                    file,
                    shell: opts.shell.unwrap_or(self.default_shell()),
                    tab_color: Some(self.tab_color(harness)),
                    fixed_title: false,
                    mode,
                    opts: LaunchOptions {
                        shell: None,
                        ..opts
                    },
                    first_prompt: None,
                    intercom_set_token: None,
                };
                self.request(LaunchRequest {
                    label: planned.title.clone(),
                    placement: if target == Target::Window {
                        Placement::NewWindow
                    } else {
                        Placement::NewTab
                    },
                    here: target == Target::Here,
                    items: vec![planned],
                });
            }
            OptPurpose::Entry {
                ctx,
                repo,
                cwd,
                session,
                own,
            } => {
                let title = entry_title;
                // El color por defecto del harness no se guarda: sigue a la config.
                let color =
                    entry_color.filter(|c| !c.eq_ignore_ascii_case(&self.tab_color(harness)));
                let mut options = opts;
                // Conserva configuraciones anteriores sin volver a pedir un nombre libre.
                options.worktree = own.worktree.clone();
                if options.shell == Some(self.default_shell()) {
                    options.shell = None;
                }
                // Igual con el modelo y los permisos de una «Nueva sesión»: la opción
                // en blanco, o el predeterminado con el que empezó el modal, no se
                // guarda y la entrada lo sigue si cambia. Si la entrada ya tenía ese
                // valor escrito, se queda fijado aunque coincida (dec §1).
                if let Some(d) = &m.defaults {
                    let written =
                        |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
                    if raw.model.is_none() || (!written(&own.model) && options.model == d.model) {
                        options.model = None;
                    }
                    if raw.permission_mode.is_none()
                        || (!written(&own.permission_mode)
                            && options.permission_mode == d.permission_mode)
                    {
                        options.permission_mode = None;
                    }
                }
                let branch = ctx
                    .replace
                    .and_then(|i| self.cfg.sets.get(ctx.set)?.entries.get(i)?.branch.clone())
                    .or_else(|| match &session {
                        SessionRef::Id(id) => {
                            let branch = self.catalog.session(id)?.meta.git_branch.clone()?;
                            crate::git::local_branches(&paths::expand(&repo))
                                .ok()?
                                .contains(&branch)
                                .then_some(branch)
                        }
                        _ => None,
                    });
                let entry = SetEntry {
                    repo,
                    cwd,
                    branch,
                    session,
                    lead: ctx
                        .replace
                        .and_then(|i| self.cfg.sets.get(ctx.set)?.entries.get(i))
                        .is_some_and(|existing| existing.lead),
                    harness,
                    title,
                    tab_color: color,
                    options,
                };
                let Some(set) = self.cfg.sets.get_mut(ctx.set) else {
                    return;
                };
                match ctx.replace {
                    Some(i) if i < set.entries.len() => set.entries[i] = entry,
                    _ => set.entries.push(entry),
                }
                let saved = self.save_config();
                // Volver al editor del set.
                while matches!(
                    self.stack.last(),
                    Some(Screen::Repo { pick: Some(_), .. }) | Some(Screen::PickRepo { .. })
                ) {
                    self.stack.pop();
                }
                self.pop();
                let n = self.cfg.sets[ctx.set].entries.len();
                let entry = ctx.replace.unwrap_or(n.saturating_sub(1));
                let entry_row = self
                    .editor_rows(ctx.set)
                    .iter()
                    .position(|r| *r == EdRow::Entry(entry))
                    .unwrap_or(0);
                if let Some(Screen::SetEditor { row, .. }) = self.stack.last_mut() {
                    *row = entry_row;
                }
                if saved {
                    self.toast(
                        ToastKind::Success,
                        if ctx.replace.is_some() {
                            "Entrada actualizada"
                        } else {
                            "Sesión añadida al set"
                        },
                    );
                }
            }
            OptPurpose::Chat {
                cwd,
                label,
                from_chat,
            } => {
                let Some(command) = self
                    .env
                    .as_ref()
                    .ok()
                    .and_then(|env| env.commands.get(&harness))
                    .cloned()
                else {
                    self.toast(
                        ToastKind::Error,
                        format!("No se encontró el ejecutable de {}", harness.label()),
                    );
                    return;
                };
                let id = format!("{}:new:{}", harness.id(), uuid::Uuid::new_v4());
                let model = raw.model;
                let instruction = self.cfg.language.instruction();
                match harness {
                    Harness::Codex => self.chat.add_codex(
                        id,
                        format!("Nuevo chat · {label}"),
                        cwd,
                        None,
                        model,
                        command,
                        instruction,
                    ),
                    Harness::Claude => self.chat.add_claude(
                        id,
                        format!("Nuevo chat Claude · {label}"),
                        cwd,
                        None,
                        None,
                        model,
                        command,
                        instruction,
                    ),
                    Harness::Opencode => self.chat.add_opencode(
                        id,
                        format!("Nuevo chat OpenCode · {label}"),
                        cwd,
                        None,
                        model,
                        command,
                        instruction,
                    ),
                    _ => unreachable!("se filtraron arneses externos"),
                }
                if !from_chat {
                    self.push(Screen::Chat { row: 0 });
                }
            }
        }
    }

    fn guard_key(&mut self, mut m: GuardModal, key: KeyEvent) {
        let choices = m.choices();
        let choice = match key.code {
            // Como en la confirmación: una letra con Ctrl o Alt no elige nada.
            KeyCode::Char(_)
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.modal = Some(Modal::Guard(m));
                return;
            }
            KeyCode::Esc | KeyCode::Char('n') => return,
            KeyCode::Char('f') if m.can_fork => GuardChoice::Fork,
            KeyCode::Char('a') => GuardChoice::OpenAnyway,
            KeyCode::Char('c') if choices.contains(&GuardChoice::Continue) => GuardChoice::Continue,
            KeyCode::Up => {
                m.choice = m.choice.saturating_sub(1);
                self.modal = Some(Modal::Guard(m));
                return;
            }
            KeyCode::Down | KeyCode::Tab => {
                m.choice = (m.choice + 1).min(choices.len() - 1);
                self.modal = Some(Modal::Guard(m));
                return;
            }
            KeyCode::Enter => choices[m.choice.min(choices.len() - 1)],
            _ => {
                self.modal = Some(Modal::Guard(m));
                return;
            }
        };
        match choice {
            GuardChoice::Fork => {
                for c in &m.conflicts {
                    let p = &mut m.request.items[c.item];
                    if let Mode::Resume(id) = &p.mode {
                        p.mode = Mode::Fork(id.clone());
                        p.title = format!("{} (fork)", p.title);
                    }
                }
                self.execute(m.request);
            }
            GuardChoice::OpenAnyway => self.execute(m.request),
            GuardChoice::Continue => {
                let id = match m.request.items.first().map(|p| &p.mode) {
                    Some(Mode::Resume(id) | Mode::Fork(id)) => Some(id.as_str()),
                    _ => None,
                };
                match id.and_then(|id| self.catalog.by_id.get(id).copied()) {
                    Some(i) => self.open_handoff(i),
                    None => self.toast(
                        ToastKind::Error,
                        "Esa sesión no está en el catálogo: no se puede exportar",
                    ),
                }
            }
            GuardChoice::Cancel => {}
        }
    }

    fn confirm_key(&mut self, mut m: ConfirmModal, key: KeyEvent) {
        let yes = match key.code {
            // Una letra con Ctrl o Alt no es una respuesta (§6.1): Ctrl+S es
            // «guardar» en el modal de opciones y no debe borrar ni activar nada.
            KeyCode::Char(_)
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.modal = Some(Modal::Confirm(m));
                return;
            }
            KeyCode::Char('s') | KeyCode::Char('y') => true,
            KeyCode::Char('n') | KeyCode::Esc => return,
            KeyCode::Left | KeyCode::Right | KeyCode::Tab => {
                m.yes = !m.yes;
                self.modal = Some(Modal::Confirm(m));
                return;
            }
            KeyCode::Enter => m.yes,
            _ => {
                self.modal = Some(Modal::Confirm(m));
                return;
            }
        };
        if !yes {
            return;
        }
        match m.action {
            ConfirmAction::DeleteSet(i) if i < self.cfg.sets.len() => {
                let name = self.cfg.sets.remove(i).name;
                if self.save_config() {
                    self.toast(ToastKind::Success, format!("Set «{name}» borrado"));
                }
                // Cierra editores que apunten a índices desplazados.
                self.stack.retain(|s| {
                    !matches!(
                        s,
                        Screen::SetEditor { .. }
                            | Screen::PickRepo { .. }
                            | Screen::Repo { pick: Some(_), .. }
                    )
                });
                self.sync_lists();
            }
            ConfirmAction::RemoveEntry(s, i)
                if s < self.cfg.sets.len() && i < self.cfg.sets[s].entries.len() =>
            {
                self.cfg.sets[s].entries.remove(i);
                self.save_config();
            }
            ConfirmAction::Bypass(on) => self.apply_bypass(on),
            _ => {}
        }
    }

    // ------------------------------------------------------------ lanzar

    pub(crate) fn planned_for_session(&self, i: usize, opts: LaunchOptions) -> Planned {
        let s = &self.catalog.sessions[i];
        let label = self
            .catalog
            .repo(&s.repo_key)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let harness = s.meta.harness;
        Planned {
            cwd: s.launch_cwd.clone(),
            label,
            title: s.meta.title().to_string(),
            harness,
            lead: false,
            file: Some(s.meta.file.clone()),
            shell: opts.shell.unwrap_or(self.default_shell()),
            tab_color: Some(self.tab_color(harness)),
            fixed_title: false,
            mode: if opts.fork && harness.info().fork {
                Mode::Fork(s.meta.id.clone())
            } else {
                Mode::Resume(s.meta.id.clone())
            },
            opts,
            first_prompt: None,
            intercom_set_token: None,
        }
    }

    pub(crate) fn single_placement(&self) -> (Placement, bool) {
        match self.cfg.general.default_target {
            Target::Tab => (Placement::NewTab, false),
            Target::Window => (Placement::NewWindow, false),
            Target::Here => (Placement::NewTab, true),
        }
    }

    pub fn launch_session(&mut self, i: usize) {
        let s = &self.catalog.sessions[i];
        if !s.cwd_exists {
            self.toast(
                ToastKind::Error,
                format!("La carpeta {} ya no existe", paths::display(&s.launch_cwd)),
            );
            return;
        }
        let p = self.planned_for_session(i, LaunchOptions::default());
        let (placement, here) = self.single_placement();
        self.request(LaunchRequest {
            label: p.title.clone(),
            items: vec![p],
            placement,
            here,
        });
    }

    pub fn launch_new(&mut self, repo_key: &str) {
        let Some(r) = self.catalog.repo(repo_key) else {
            return;
        };
        if !r.exists {
            self.toast(
                ToastKind::Error,
                format!("La carpeta {} ya no existe", paths::display(&r.root)),
            );
            return;
        }
        let harness = self.new_session_harness();
        let p = Planned {
            cwd: r.root.clone(),
            label: r.name.clone(),
            title: new_session_title(&r.name, harness),
            harness,
            lead: false,
            file: None,
            shell: self.default_shell(),
            tab_color: Some(self.tab_color(harness)),
            fixed_title: false,
            mode: Mode::New,
            // Sin elegir nada: los predeterminados del agente (`[harness.<id>]`).
            opts: self.cfg.harness_defaults(harness),
            first_prompt: None,
            intercom_set_token: None,
        };
        let (placement, here) = self.single_placement();
        self.request(LaunchRequest {
            label: p.title.clone(),
            items: vec![p],
            placement,
            here,
        });
    }

    pub fn launch_set(&mut self, set: usize) {
        self.launch_set_after_refresh(set, true);
    }

    pub(crate) fn launch_set_after_refresh(&mut self, set: usize, allow_refresh: bool) {
        if self.pending_set_refresh.is_some() {
            return;
        }
        let Some(s) = self.cfg.sets.get(set).cloned() else {
            return;
        };
        if s.entries.is_empty() {
            self.toast(
                ToastKind::Warn,
                format!("El set «{}» no tiene sesiones: añade con a", s.name),
            );
            return;
        }
        if allow_refresh
            && self.pending_set_refresh.is_none()
            && s.entries.iter().any(|entry| {
                matches!(&entry.session, SessionRef::Id(id) if self.catalog.session(id).is_none())
            })
            && let Some(worker) = self.worker.as_ref()
        {
            if worker.send(WorkerCmd::Refresh).is_ok() {
                self.pending_set_refresh = Some(set);
                self.toast(
                    ToastKind::Info,
                    format!("Actualizando sesiones antes de abrir {}…", s.name),
                );
                return;
            }
        }
        let mut items = Vec::new();
        let mut entry_indices = Vec::new();
        let mut skipped = Vec::new();
        let mut recovered = Vec::new();
        for (entry_index, e) in s.entries.iter().enumerate() {
            let dir = if let Some(branch) = &e.branch {
                let repo_root = paths::expand(&e.repo);
                let configured_dir = e.launch_dir();
                let subdir = configured_dir
                    .strip_prefix(&repo_root)
                    .ok()
                    .map(Path::to_path_buf);
                match crate::git::ensure_branch_worktree(&repo_root, branch) {
                    Ok(root) => subdir.map_or(root.clone(), |sub| root.join(sub)),
                    Err(err) => {
                        skipped.push(format!("{} · rama {branch} ({err})", folder_name(&e.repo)));
                        continue;
                    }
                }
            } else {
                e.launch_dir()
            };
            let repo_name = self
                .catalog
                .repo_for_path(&dir)
                .map(|r| r.name.clone())
                .unwrap_or_else(|| folder_name(&e.repo));
            if !dir.is_dir() {
                skipped.push(format!("{repo_name} (carpeta no existe)"));
                continue;
            }
            // Sesión que se retoma (y su harness, que manda sobre el de la entrada).
            let found = match &e.session {
                SessionRef::New => None,
                // La más reciente de ese harness en la carpeta; si no hay, una nueva.
                SessionRef::Latest => {
                    let k = paths::key(&dir);
                    self.catalog
                        .sessions
                        .iter()
                        .find(|x| x.meta.harness == e.harness && paths::key(&x.launch_cwd) == k)
                }
                SessionRef::Id(id) => match self.catalog.session(id) {
                    Some(x)
                        if e.branch.as_deref().is_some_and(|branch| {
                            let current = x
                                .meta
                                .git_branch
                                .clone()
                                .or_else(|| crate::git::current_branch(&x.launch_cwd));
                            current.as_deref() != Some(branch)
                        }) =>
                    {
                        skipped.push(format!(
                            "{repo_name} (la conversación pertenece a otra rama)"
                        ));
                        continue;
                    }
                    Some(x) => Some(x),
                    None => {
                        let short: String = id.chars().take(8).collect();
                        recovered.push(format!("{repo_name} (sesión {short} no encontrada)"));
                        None
                    }
                },
            };
            let harness = found.map_or(e.harness, |x| x.meta.harness);
            let mode = match found {
                Some(x) if e.options.fork && harness.info().fork => Mode::Fork(x.meta.id.clone()),
                Some(x) => Mode::Resume(x.meta.id.clone()),
                None => Mode::New,
            };
            let title = e.title.clone().unwrap_or_else(|| {
                default_entry_title(&repo_name, &e.session, harness, &self.catalog)
            });
            // Lo que la entrada deja en blanco sigue al predeterminado del
            // agente, pero solo si la sesión es nueva: la que se retoma sigue
            // con lo suyo (también una «última» que encuentra sesión).
            let opts = match mode {
                Mode::New => with_defaults(e.options.clone(), &self.cfg.harness_defaults(harness)),
                _ => e.options.clone(),
            };
            let mut opts = opts;
            if e.branch.is_some() {
                // La rama seleccionada ya tiene su propio git worktree; evita
                // que un flag antiguo del arnés cree un segundo worktree aparte.
                opts.worktree = None;
            }
            items.push(Planned {
                cwd: dir,
                label: repo_name,
                harness,
                lead: e.lead,
                file: found.map(|x| x.meta.file.clone()),
                fixed_title: e.title.is_some(),
                title,
                shell: e.options.shell.unwrap_or(self.default_shell()),
                tab_color: Some(
                    e.tab_color
                        .clone()
                        .unwrap_or_else(|| self.tab_color(harness)),
                ),
                mode,
                opts,
                first_prompt: None,
                intercom_set_token: None,
            });
            entry_indices.push(entry_index);
        }
        if !skipped.is_empty() {
            self.toast(ToastKind::Warn, format!("Omitidas: {}", skipped.join(", ")));
        }
        if !recovered.is_empty() {
            self.toast(
                ToastKind::Warn,
                format!(
                    "Se abrirán sesiones nuevas para las entradas cuyo historial no aparece: {}",
                    recovered.join(", ")
                ),
            );
        }
        if items.is_empty() {
            return;
        }
        // Provisiona el set en el hub local de Agent Intercom, si está
        // configurado y con clientes instalados. Un fallo avisa pero no impide
        // abrir el set: simplemente se lanza sin tokens de miembro.
        let mut tokens: Vec<Option<String>> = vec![None; s.entries.len()];
        if !self.demo && !self.read_only && self.cfg_error.is_none() {
            match crate::integrations::provision_agent_intercom_set(&s) {
                Ok(provisioned) if provisioned.len() == s.entries.len() => tokens = provisioned,
                Ok(_) => {}
                Err(err) => self.toast(
                    ToastKind::Warn,
                    format!(
                        "Agent Intercom: no se pudo preparar el set «{}»; se abre sin tokens ({err:#})",
                        s.name
                    ),
                ),
            }
        }
        for (item, entry_index) in items.iter_mut().zip(entry_indices) {
            item.intercom_set_token = tokens.get(entry_index).cloned().flatten();
        }
        self.request(LaunchRequest {
            label: s.name.clone(),
            items,
            placement: Placement::Set(
                s.layout,
                s.window,
                s.pane_arrangement,
                s.pane_main_size,
            ),
            here: false,
        });
    }

    /// Revisa conflictos (sesión ya abierta) y lanza o abre la guarda.
    pub(crate) fn request(&mut self, req: LaunchRequest) {
        let now = self.now_ms();
        let mut conflicts = Vec::new();
        for (i, p) in req.items.iter().enumerate() {
            let Mode::Resume(id) = &p.mode else { continue };
            if let Some(l) = self.live.get(id) {
                let (surface, _) = super::theme::entrypoint(&l.entrypoint);
                let state = if l.is_busy() {
                    " · trabajando"
                } else if l.is_waiting() {
                    " · esperando respuesta"
                } else if l.status == "idle" {
                    " · inactiva"
                } else {
                    // Solo se sabe que el proceso sigue vivo.
                    ""
                };
                let since = util::relative_time(l.started_ms, now);
                let detail = if l.external {
                    // Vista por su proceso: no hay superficie, y «inactiva» solo
                    // diría que el agente guardó el turno entero.
                    format!(
                        "abierta fuera de claunch · pid {}{} · desde {since}",
                        l.pid,
                        if l.is_busy() { " · trabajando" } else { "" }
                    )
                } else {
                    format!(
                        "abierta en {} · pid {}{state} · desde {since}",
                        if surface.is_empty() {
                            "otra superficie"
                        } else {
                            surface
                        },
                        l.pid
                    )
                };
                conflicts.push(Conflict {
                    item: i,
                    title: p.title.clone(),
                    detail,
                });
            } else if let Some(s) = self.catalog.session(id)
                && now - s.meta.mtime_ms < RECENT_ACTIVITY_MS
            {
                conflicts.push(Conflict {
                    item: i,
                    title: p.title.clone(),
                    detail: format!(
                        "con actividad {} (puede seguir abierta)",
                        util::relative_time(s.meta.mtime_ms, now)
                    ),
                });
            }
        }
        if conflicts.is_empty() {
            self.execute(req);
        } else {
            // El fork solo se ofrece si todos los harness en conflicto saben bifurcar.
            let can_fork = conflicts
                .iter()
                .all(|c| req.items[c.item].harness.info().fork);
            self.open_modal(Modal::Guard(GuardModal {
                request: req,
                conflicts,
                choice: 0,
                can_fork,
            }));
        }
    }

    pub(crate) fn execute(&mut self, req: LaunchRequest) {
        let items: Vec<LaunchItem> = req
            .items
            .iter()
            .map(|p| {
                let (mut args, session_id) = p.harness.args(&p.mode, &p.opts, p.file.as_deref());
                // Traspaso: el primer prompt, siempre detrás de todo lo demás.
                if let Some(fp) = &p.first_prompt {
                    args.extend(crate::handoff::launch::prompt_args(p.harness, &p.opts, fp));
                }
                LaunchItem {
                    cwd: p.harness.launch_cwd(&p.cwd),
                    harness: p.harness,
                    args,
                    title: p.title.clone(),
                    set_name: if matches!(req.placement, Placement::Set(..)) {
                        Some(req.label.clone())
                    } else {
                        None
                    },
                    label: p.label.clone(),
                    shell: p.shell,
                    tab_color: p.tab_color.clone(),
                    fixed_title: p.fixed_title,
                    session_id,
                    first_prompt: p.first_prompt.is_some(),
                    intercom_set_token: p.intercom_set_token.clone(),
                }
            })
            .collect();
        if let Some(log) = &mut self.dry_run {
            log.push((items, req.placement, req.here));
            if self.demo {
                self.toast(
                    ToastKind::Info,
                    format!("Modo demo: aquí se abriría {}", req.label),
                );
            }
            return;
        }
        let env = match &self.env {
            Ok(e) => e.clone(),
            Err(e) => {
                self.toast(ToastKind::Error, e.clone());
                return;
            }
        };
        // Un harness sin instalar se avisa antes de abrir nada.
        if let Some(e) = items.iter().find_map(|it| env.command(it.harness).err()) {
            self.toast(ToastKind::Error, format!("No se pudo abrir: {e:#}"));
            return;
        }
        self.fx.flash = true;
        if req.here {
            // Los traspasos se apuntan cuando el lanzamiento salió bien: solo
            // aquí se conoce el id de la sesión nueva de Claude y Pi.
            self.record_handoffs(&req, &items);
            self.run_here = items.into_iter().next();
            return;
        }
        match env.launch(&items, req.placement) {
            Ok(tokens) => {
                self.record_handoffs(&req, &items);
                let n = tokens.len();
                self.batches.push(Batch {
                    label: req.label.clone(),
                    tokens: tokens.into_iter().map(|(t, _)| t).collect(),
                    confirmed: 0,
                    born: Instant::now(),
                });
                let what = if n == 1 {
                    "Abriendo".to_string()
                } else {
                    format!("Abriendo {n} sesiones de")
                };
                self.toast(ToastKind::Info, format!("{what} {}…", req.label));
            }
            Err(e) => self.toast(ToastKind::Error, format!("No se pudo abrir: {e:#}")),
        }
    }

    // ------------------------------------------------------------ ratón

    pub fn on_mouse(&mut self, ev: MouseEvent) {
        if self.modal.is_some() {
            if matches!(ev.kind, MouseEventKind::Down(MouseButton::Left)) {
                // Click fuera del modal no hace nada; dentro, tampoco (teclado).
            }
            return;
        }
        let (x, y) = (ev.column, ev.row);
        let Some(hit) = self
            .hits
            .iter()
            .find(|h| x >= h.rect.x && x < h.rect.right() && y >= h.rect.y && y < h.rect.bottom())
            .cloned()
        else {
            return;
        };
        match ev.kind {
            MouseEventKind::ScrollDown => self.mouse_step(hit.list, 1),
            MouseEventKind::ScrollUp => self.mouse_step(hit.list, -1),
            MouseEventKind::Down(MouseButton::Left) => {
                let idx = match hit.idx {
                    Some(i) => i,
                    None => hit.offset + ((y - hit.rect.y) / hit.item_h.max(1)) as usize,
                };
                if idx >= hit.count {
                    return;
                }
                let now = Instant::now();
                let double = matches!(self.last_click, Some((t, l, i)) if l == hit.list && i == idx && now.duration_since(t) < Duration::from_millis(450));
                self.last_click = Some((now, hit.list, idx));
                self.mouse_select(hit.list, idx);
                if double {
                    self.last_click = None;
                    self.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
            _ => {}
        }
    }

    fn mouse_step(&mut self, list: ListId, d: isize) {
        let code = if d > 0 { KeyCode::Down } else { KeyCode::Up };
        if let ListId::Panel(p) = list {
            self.focus_panel(p);
        }
        if list == ListId::SetRows {
            return;
        }
        self.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn mouse_select(&mut self, list: ListId, idx: usize) {
        match list {
            ListId::ChatRows => {
                if let Some(Screen::Chat { row }) = self.stack.last_mut() {
                    *row = idx;
                }
            }
            ListId::Panel(p) => {
                self.focus_panel(p);
                let keys = self.panel_keys(p, self.home.filter.text());
                self.home_list(p).select(idx, &keys);
            }
            _ => {
                let mut stack = std::mem::take(&mut self.stack);
                match stack.last_mut() {
                    Some(Screen::Repo {
                        key,
                        list: l,
                        filter,
                        pick,
                    }) => {
                        let rows = self.session_rows(key, filter.text(), pick.is_some());
                        l.select(idx, &self.sess_keys(&rows));
                    }
                    Some(Screen::PickRepo {
                        list: l, filter, ..
                    }) => {
                        let keys: Vec<String> = self
                            .repo_rows(filter.text())
                            .into_iter()
                            .map(|i| self.catalog.repos[i].key.clone())
                            .collect();
                        l.select(idx, &keys);
                    }
                    Some(Screen::Map { window, set, .. }) => {
                        if list == ListId::MapNodes {
                            let w = *window;
                            let set = set.clone();
                            self.stack = stack;
                            let g = self.graph_for_set(w, set.as_deref());
                            stack = std::mem::take(&mut self.stack);
                            if let (Some(node), Some(Screen::Map { sel, .. })) =
                                (g.nodes.get(idx), stack.last_mut())
                            {
                                *sel = Some(node.key.clone());
                            }
                        }
                    }
                    Some(Screen::SetEditor { row, set, name }) => {
                        if *row == 0 && idx != 0 {
                            let n = name.clone();
                            let s = *set;
                            self.stack = stack;
                            self.commit_set_name(s, &n);
                            stack = std::mem::take(&mut self.stack);
                            if let Some(Screen::SetEditor { row, .. }) = stack.last_mut() {
                                *row = idx;
                            }
                        } else {
                            *row = idx;
                        }
                    }
                    Some(Screen::Chat { row }) => {
                        *row = idx;
                    }
                    None => {}
                }
                self.stack = stack;
            }
        }
    }
}

impl App {
    /// Prepara un estado para `claunch snapshot` (solo desarrollo; no guarda nada
    /// ni lanza sesiones).
    pub fn apply_snapshot_script(&mut self, screen: &str) {
        self.read_only = true;
        let first_repo = self
            .catalog
            .repos
            .iter()
            .position(|r| r.sessions.len() > 2)
            .unwrap_or(0);
        let repo_key = self
            .catalog
            .repos
            .get(first_repo)
            .map(|r| r.key.clone())
            .unwrap_or_default();
        match screen {
            "recents" => self.home.focus = Panel::Recents,
            "sets" | "editor" | "editor-panes" | "editor-windows" => {
                if self.cfg.sets.is_empty() {
                    let entries = self
                        .catalog
                        .repos
                        .iter()
                        .take(3)
                        .enumerate()
                        .map(|(i, r)| SetEntry {
                            repo: r.root.to_string_lossy().into_owned(),
                            cwd: None,
                            branch: None,
                            session: if i == 1 {
                                SessionRef::New
                            } else {
                                SessionRef::Latest
                            },
                            lead: i == 0,
                            harness: Harness::Claude,
                            title: None,
                            tab_color: Some(super::theme::TAB_COLORS[i].0.into()),
                            options: LaunchOptions::default(),
                        })
                        .collect();
                    self.cfg.sets.push(SessionSet {
                        name: "Mi proyecto".into(),
                        layout: SetLayout::Panes,
                        entries,
                        ..Default::default()
                    });
                }
                self.home.focus = Panel::Sets;
                if screen.starts_with("editor") {
                    if screen == "editor-windows" {
                        self.cfg.sets[0].layout = SetLayout::Windows;
                    } else if screen == "editor" {
                        self.cfg.sets[0].layout = SetLayout::Tabs;
                    }
                    self.stack.push(Screen::SetEditor {
                        set: 0,
                        row: 3,
                        name: TextInput::new(&self.cfg.sets[0].name),
                    });
                }
            }
            "help" => self.modal = Some(Modal::Help),
            "map" => self.stack.push(Screen::Map {
                sel: None,
                window: 1,
                set: None,
            }),
            "map-week" => self.stack.push(Screen::Map {
                sel: None,
                window: 2,
                set: None,
            }),
            "bypass" => self.ask_bypass(),
            "limits" => self.open_limits_panel(),
            "handoff" => {
                if let Some(&i) = self.recent_rows("").first() {
                    self.open_handoff(i);
                }
            }
            "repo" | "options" | "new" | "guard" => {
                self.open_repo(repo_key.clone(), None);
                if let Some(Screen::Repo { list, .. }) = self.stack.last_mut() {
                    list.idx = 1;
                    list.key = None;
                }
                let sess = self
                    .catalog
                    .repo(&repo_key)
                    .and_then(|r| r.sessions.first().copied());
                match (screen, sess) {
                    ("options", Some(i)) => self.options_for_session(i),
                    ("new", _) => self.options_for_new(&repo_key),
                    ("guard", Some(i)) => {
                        let p = self.planned_for_session(i, LaunchOptions::default());
                        let title = p.title.clone();
                        let can_fork = p.harness.info().fork;
                        self.modal = Some(Modal::Guard(GuardModal {
                            request: LaunchRequest {
                                label: title.clone(),
                                items: vec![p],
                                placement: Placement::NewTab,
                                here: false,
                            },
                            conflicts: vec![Conflict {
                                item: 0,
                                title,
                                detail: "abierta en VS Code · pid 2372 · inactiva · desde hace 2 h"
                                    .into(),
                            }],
                            choice: 0,
                            can_fork,
                        }));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        self.fx.screen = None;
        self.fx.modal = false;
    }
}

// ---------------------------------------------------------------- helpers

fn cycle<T: Copy + PartialEq>(all: &[T], cur: T, d: isize) -> T {
    let i = all.iter().position(|x| *x == cur).unwrap_or(0) as isize;
    all[((i + d).rem_euclid(all.len() as isize)) as usize]
}

fn shell_field(current: Shell) -> Field {
    let v = |s: Shell| match s {
        Shell::GitBash => "git-bash",
        Shell::Powershell => "powershell",
        Shell::Cmd => "cmd",
    };
    Field::cycle(
        FieldId::Shell,
        "Shell",
        Shell::ALL
            .iter()
            .map(|s| (v(*s).to_string(), s.label().to_string()))
            .collect(),
        v(current),
    )
}

fn mode_field(fork: bool) -> Field {
    Field::cycle(
        FieldId::Mode,
        "Modo",
        vec![
            ("resume".into(), "Reanudar".into()),
            ("fork".into(), "Fork".into()),
        ],
        if fork { "fork" } else { "resume" },
    )
}

/// Campos que dependen del harness: modo (reanudar o fork), modelo, permisos
/// y, para sesiones nuevas, nombre y worktree. Solo los que el harness admite.
/// `o` trae los valores iniciales; `defaults`, los predeterminados de claunch
/// cuando se aplican (sesión nueva), para rotular la opción en blanco.
fn harness_fields(
    h: Harness,
    existing: bool,
    o: &LaunchOptions,
    defaults: Option<&LaunchOptions>,
) -> Vec<Field> {
    let info = h.info();
    let mut f = Vec::new();
    if existing && info.fork {
        f.push(mode_field(o.fork));
    }
    let default_model = defaults.and_then(|d| d.model.as_deref());
    let default_perm = defaults.and_then(|d| d.permission_mode.as_deref());
    f.extend(model_field(
        h,
        o.model.as_deref().unwrap_or(""),
        default_model,
    ));
    f.extend(permission_field(
        h,
        o.permission_mode.as_deref().unwrap_or(""),
        default_perm,
    ));
    if !existing {
        if info.name {
            f.push(Field::text(
                FieldId::Name,
                "Nombre",
                o.name.as_deref().unwrap_or(""),
                "opcional",
            ));
        }
        if info.worktree {
            f.push(Field::text(
                FieldId::Worktree,
                "Worktree",
                o.worktree.as_deref().unwrap_or(""),
                "opcional",
            ));
        }
    }
    f
}

/// Rótulo de la opción en blanco cuando hay predeterminado de claunch: elegirla
/// es seguirlo (en una sesión nueva lo que queda en blanco se rellena con él).
fn follows_default(shown: &str) -> String {
    format!("predeterminado ({shown})")
}

/// Campo de modelo en ciclo: opciones fijas, sugerencias y valor configurado.
fn model_field(h: Harness, current: &str, default: Option<&str>) -> Option<Field> {
    match h.info().model {
        ModelInput::Choice(models) => {
            let blank = default.map_or_else(|| "por defecto".to_string(), follows_default);
            let mut opts: Vec<(String, String)> = models
                .iter()
                .map(|m| {
                    (
                        m.to_string(),
                        if m.is_empty() {
                            blank.clone()
                        } else {
                            m.to_string()
                        },
                    )
                })
                .collect();
            // Un modelo escrito a mano en la config no se pierde al editar.
            if !models.contains(&current) {
                opts.push((current.to_string(), current.to_string()));
            }
            Some(Field::cycle(FieldId::Model, "Modelo", opts, current))
        }
        ModelInput::Suggested(example) => {
            let blank = default.map_or_else(|| "por defecto".to_string(), follows_default);
            let mut opts = vec![(String::new(), blank)];
            for model in [current, example] {
                if !model.is_empty() && !opts.iter().any(|(value, _)| value == model) {
                    opts.push((model.to_string(), model.to_string()));
                }
            }
            Some(Field::cycle(FieldId::Model, "Modelo", opts, current))
        }
    }
}

fn merge_model_catalog(field: &mut Field, catalog: Vec<crate::model_catalog::ModelChoice>) {
    let FieldKind::Cycle { opts, idx } = &mut field.kind else {
        return;
    };
    let selected = opts.get(*idx).map(|(value, _)| value.clone());
    let mut at = 1.min(opts.len());
    for choice in catalog {
        if choice.value.is_empty() {
            continue;
        }
        if let Some((_, label)) = opts.iter_mut().find(|(value, _)| value == &choice.value) {
            *label = choice.label;
        } else {
            opts.insert(at, (choice.value, choice.label));
            at += 1;
        }
    }
    if let Some(selected) = selected
        && let Some(index) = opts.iter().position(|(value, _)| value == &selected)
    {
        *idx = index;
    }
}

/// Campo de permisos con los modos del harness; `None` si solo tiene el de por defecto.
fn permission_field(h: Harness, current: &str, default: Option<&str>) -> Option<Field> {
    let perms = h.info().permissions;
    if perms.len() < 2 {
        return None;
    }
    let label = |v: &str| {
        perms
            .iter()
            .find(|p| p.value == v)
            .map_or_else(|| v.to_string(), |p| p.label.to_string())
    };
    let mut opts: Vec<(String, String)> = perms
        .iter()
        .map(|p| {
            (
                p.value.to_string(),
                match default {
                    Some(d) if p.value.is_empty() => follows_default(&label(d)),
                    _ => p.label.to_string(),
                },
            )
        })
        .collect();
    let mut hints: Vec<&'static str> = perms.iter().map(|p| p.hint).collect();
    if !perms.iter().any(|p| p.value == current) {
        opts.push((current.to_string(), current.to_string()));
        hints.push("");
    }
    let mut field = Field::cycle(FieldId::Permission, "Permisos", opts, current);
    field.hints = hints;
    Some(field)
}

/// Campo de color de pestaña: la paleta y, si no está en ella, el color actual.
fn color_field(color: &str) -> Field {
    let mut opts: Vec<(String, String)> = super::theme::TAB_COLORS
        .iter()
        .map(|(h, n)| (h.to_string(), n.to_string()))
        .collect();
    if !opts.iter().any(|(h, _)| h.eq_ignore_ascii_case(color)) {
        opts.insert(0, (color.to_string(), color.to_string()));
    }
    let mut field = Field::cycle(FieldId::Color, "Color", opts, "");
    if let FieldKind::Cycle { opts, idx } = &mut field.kind {
        *idx = opts
            .iter()
            .position(|(h, _)| h.eq_ignore_ascii_case(color))
            .unwrap_or(0);
    }
    field
}

pub fn folder_name(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

/// Valida una etiqueta BCP 47 sencilla (idioma de 2-3 letras y subetiquetas
/// alfanuméricas de 2-8) como la que acepta el traductor destino.
fn valid_locale(locale: &str) -> bool {
    if locale.len() > 35 {
        return false;
    }
    let mut parts = locale.split('-');
    let Some(language) = parts.next() else {
        return false;
    };
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// «repo · claude», «repo · codex»…: el agente se nombra siempre (Claude ya no
/// es el implícito), así dos pestañas del mismo repo con agentes distintos no
/// se llaman igual.
pub(crate) fn repo_and_agent(repo_name: &str, harness: Harness) -> String {
    format!("{repo_name} · {}", harness.tag())
}

/// Título de pestaña de una sesión nueva.
pub fn new_session_title(repo_name: &str, harness: Harness) -> String {
    format!("{} · nueva", repo_and_agent(repo_name, harness))
}

/// Título por defecto de una entrada de set. `harness` es el de la entrada
/// (para una sesión concreta no cuenta: la nombra su propio título).
pub fn default_entry_title(
    repo_name: &str,
    session: &SessionRef,
    harness: Harness,
    catalog: &Catalog,
) -> String {
    match session {
        SessionRef::New => new_session_title(repo_name, harness),
        SessionRef::Latest => format!("{} · última", repo_and_agent(repo_name, harness)),
        SessionRef::Id(id) => {
            let t = catalog
                .session(id)
                .map(|s| s.meta.title().to_string())
                .unwrap_or_else(|| id.chars().take(8).collect());
            format!("{repo_name} · {}", util::truncate(&t, 28))
        }
    }
}

pub fn entry_label(e: &SetEntry, catalog: &Catalog) -> String {
    if let Some(t) = &e.title {
        return t.clone();
    }
    let dir = e.launch_dir();
    let repo = catalog
        .repo_for_path(&dir)
        .map(|r| r.name.clone())
        .unwrap_or_else(|| folder_name(&e.repo));
    default_entry_title(&repo, &e.session, e.harness, catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::testutil::*;

    /// El modal ofrece exactamente lo que el harness admite.
    fn assert_fields_match(m: &OptionsModal, h: Harness, existing: bool) {
        let info = h.info();
        let has = |id: FieldId| m.fields.iter().any(|f| f.id == id);
        assert_eq!(
            has(FieldId::Mode),
            existing && info.fork,
            "{}: modo",
            info.id
        );
        assert!(has(FieldId::Model), "{}: modelo", info.id);
        assert_eq!(
            has(FieldId::Permission),
            info.permissions.len() > 1,
            "{}: permisos",
            info.id
        );
        assert_eq!(
            has(FieldId::Name),
            !existing && info.name,
            "{}: nombre",
            info.id
        );
        assert_eq!(
            has(FieldId::Worktree),
            !existing && info.worktree,
            "{}: worktree",
            info.id
        );
        assert!(
            m.preview().starts_with(info.program),
            "{}: {}",
            info.id,
            m.preview()
        );
    }

    #[test]
    fn repos_sorted_and_navigation() {
        let (mut app, _alpha, beta) = fixture("nav");
        assert_eq!(app.catalog.repos[0].root, beta);
        app.on_key(key(KeyCode::Enter));
        assert!(
            matches!(app.stack.last(), Some(Screen::Repo { key, .. }) if *key == paths::key(&beta))
        );
        app.on_key(key(KeyCode::Esc));
        assert!(app.stack.is_empty());
    }

    #[test]
    fn new_session_is_first_and_launches_in_repo_root() {
        let (mut app, _alpha, beta) = fixture("new");
        app.on_key(key(KeyCode::Enter)); // entra a beta
        app.on_key(key(KeyCode::Enter)); // «Nueva sesión»
        let (items, placement, here) = &launched(&app)[0];
        assert_eq!(items[0].cwd, beta);
        assert_eq!(items[0].args[0], "--session-id");
        assert_eq!(*placement, Placement::NewTab);
        assert!(!here);
        // Claude se nombra en la pestaña como cualquier otro agente.
        assert_eq!(items[0].title, "beta · claude · nueva");
    }

    #[test]
    fn guard_offers_fork_for_live_session() {
        let (mut app, _a, _b) = fixture("guard");
        let mut live = HashMap::new();
        live.insert(
            "s3".to_string(),
            LiveSession {
                pid: 1,
                session_id: "s3".into(),
                entrypoint: "claude-vscode".into(),
                status: "idle".into(),
                ..Default::default()
            },
        );
        app.live = Arc::new(live);
        app.on_key(key(KeyCode::Enter));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Guard(_))));
        assert!(launched(&app).is_empty());
        app.on_key(ch('f'));
        assert_eq!(
            launched(&app)[0].0[0].args,
            vec!["-r", "s3", "--fork-session"]
        );
    }

    #[test]
    fn filter_then_enter_opens_match() {
        let (mut app, alpha, _b) = fixture("filter");
        app.on_key(ch('/'));
        typed(&mut app, "alp");
        assert_eq!(app.repo_rows("alp").len(), 1);
        app.on_key(key(KeyCode::Enter));
        assert!(
            matches!(app.stack.last(), Some(Screen::Repo { key, .. }) if *key == paths::key(&alpha))
        );
    }

    #[test]
    fn options_modal_fork_and_window() {
        let (mut app, _a, _b) = fixture("options");
        app.on_key(ch('2')); // Recientes
        app.on_key(ch('o'));
        assert!(matches!(app.modal, Some(Modal::Options(_))));
        app.on_key(key(KeyCode::Right)); // Destino → ventana nueva
        // Bajar hasta «Modo» (en Windows hay antes una fila «Shell»).
        let Some(Modal::Options(m)) = &app.modal else {
            unreachable!()
        };
        let mode = m.fields.iter().position(|f| f.id == FieldId::Mode).unwrap();
        for _ in 0..mode {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Right)); // → fork
        app.on_key(key(KeyCode::Enter));
        let (items, placement, _) = &launched(&app)[0];
        assert_eq!(items[0].args, vec!["-r", "s3", "--fork-session"]);
        assert_eq!(*placement, Placement::NewWindow);
        assert!(items[0].title.ends_with("(fork)"));
    }

    #[test]
    fn build_set_end_to_end() {
        let (mut app, _a, beta) = fixture("set");
        app.on_key(ch('n'));
        assert_eq!(app.cfg.sets.len(), 1);
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        typed(&mut app, "Gestión");
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.cfg.sets[0].name, "Gestión");
        app.on_key(ch('a')); // elegir repo
        assert!(matches!(app.stack.last(), Some(Screen::PickRepo { .. })));
        app.on_key(key(KeyCode::Enter)); // beta
        app.on_key(key(KeyCode::Down)); // «Última sesión»
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Options(_))));
        app.on_key(key(KeyCode::Enter)); // guardar entrada
        assert!(matches!(app.stack.last(), Some(Screen::SetEditor { .. })));
        assert_eq!(app.cfg.sets[0].entries.len(), 1);
        assert_eq!(app.cfg.sets[0].entries[0].session, SessionRef::Latest);
        // Bajar hasta «Abrir set» y lanzarlo.
        for _ in 0..10 {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Enter));
        let (items, placement, _) = &launched(&app)[0];
        assert_eq!(
            *placement,
            Placement::Set(SetLayout::Tabs, SetWindow::New, PaneArrangement::Tiled, 0)
        );
        assert_eq!(items[0].cwd, beta);
        assert_eq!(items[0].args, vec!["-r", "s3"]);
        assert_eq!(items[0].harness, Harness::Claude);
    }

    #[test]
    fn tab_picks_the_agent_for_new_sessions() {
        let (mut app, _alpha, beta) = fixture_with(
            "tab-agent",
            &[Harness::Claude, Harness::Codex, Harness::Pi],
            &[],
        );
        app.on_key(key(KeyCode::Enter)); // entra a beta
        assert_eq!(app.new_session_harness(), Harness::Claude);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.new_session_harness(), Harness::Codex);
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.new_session_harness(), Harness::Claude, "da la vuelta");
        app.on_key(key(KeyCode::BackTab));
        assert_eq!(app.new_session_harness(), Harness::Pi);
        app.on_key(key(KeyCode::Enter)); // «Nueva sesión» con Pi
        let (items, _, _) = &launched(&app)[0];
        assert_eq!(items[0].harness, Harness::Pi);
        // Los harness que no son Claude arrancan con la ruta como la da el sistema.
        assert_eq!(items[0].cwd, paths::natural(&beta));
        assert_eq!(
            items[0].tab_color.as_deref(),
            Some(Harness::Pi.info().color)
        );
        // El título de la pestaña nombra al agente.
        assert_eq!(items[0].title, "beta · pi · nueva");
    }

    #[test]
    fn new_session_agent_falls_back_to_an_installed_one() {
        let (mut app, _a, _b) = fixture("agent-fallback");
        app.new_harness = Harness::Codex;
        assert_eq!(app.new_session_harness(), Harness::Claude);
        // Con un solo agente no hay nada que cambiar.
        app.on_key(key(KeyCode::Enter));
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.new_session_harness(), Harness::Claude);
        // Sin ninguno instalado se respeta el elegido: el fallo dirá cuál falta.
        app.env = Ok(test_env(&[]));
        assert_eq!(app.new_session_harness(), Harness::Codex);
        // Un color general propio manda sobre el de cada harness.
        assert_eq!(app.tab_color(Harness::Codex), Harness::Codex.info().color);
        app.cfg.general.tab_color = "#123456".into();
        assert_eq!(app.tab_color(Harness::Codex), "#123456");
    }

    #[test]
    fn without_default_harness_new_sessions_use_the_first_installed_agent() {
        let (mut app, _a, _b) =
            fixture_with("first-installed", &[Harness::Codex, Harness::Pi], &[]);
        assert_eq!(app.cfg.general.default_harness, None);
        assert_eq!(app.new_session_harness(), Harness::Codex);
        // Con Claude instalado es Claude: el primero de la lista.
        app.env = Ok(test_env(&[Harness::Pi, Harness::Claude]));
        assert_eq!(app.new_session_harness(), Harness::Claude);
        // Elegido en la config, manda.
        let mut cfg = Config::default();
        cfg.general.animations = false;
        cfg.general.default_harness = Some(Harness::Pi);
        let mut app = App::new(cfg, None, None);
        app.env = Ok(test_env(&Harness::ALL));
        assert_eq!(app.new_session_harness(), Harness::Pi);
    }

    #[test]
    fn legacy_coral_tab_color_still_means_each_agent_its_own() {
        let (mut app, _a, _b) = fixture("legacy-tab-color");
        for auto in ["", "#d97757", "#D97757"] {
            app.cfg.general.tab_color = auto.into();
            assert_eq!(
                app.tab_color(Harness::Pi),
                Harness::Pi.info().color,
                "{auto:?}"
            );
            assert_eq!(
                app.tab_color(Harness::Claude),
                Harness::Claude.info().color,
                "{auto:?}"
            );
        }
        app.cfg.general.tab_color = "#123456".into();
        assert_eq!(app.tab_color(Harness::Pi), "#123456");
    }

    #[test]
    fn options_modal_follows_the_chosen_agent() {
        let (mut app, _a, _b) = fixture_with("agent-field", &Harness::ALL, &[]);
        app.on_key(key(KeyCode::Enter)); // entra a beta
        app.on_key(ch('o')); // opciones de «Nueva sesión»
        assert_eq!(options(&app).harness, Harness::Claude);
        assert_fields_match(options(&app), Harness::Claude, false);
        let agent = options(&app)
            .fields
            .iter()
            .position(|f| f.id == FieldId::Harness)
            .expect("campo Agente");
        for _ in 0..agent {
            app.on_key(key(KeyCode::Down));
        }
        for expected in [
            Harness::Codex,
            Harness::Opencode,
            Harness::Antigravity,
            Harness::Pi,
            Harness::Claude,
        ] {
            app.on_key(key(KeyCode::Right));
            let m = options(&app);
            assert_eq!(m.harness, expected);
            assert_eq!(
                m.fields[m.focus].id,
                FieldId::Harness,
                "el foco sigue en Agente"
            );
            assert_fields_match(m, expected, false);
            // Destino y agente siguen ahí; ningún campo se repite.
            let mut ids: Vec<FieldId> = m.fields.iter().map(|f| f.id).collect();
            assert!(ids.contains(&FieldId::Target));
            let n = ids.len();
            ids.dedup();
            assert_eq!(ids.len(), n);
        }
        app.on_key(key(KeyCode::Left)); // de Claude vuelve a Pi
        app.on_key(key(KeyCode::Enter));
        let (items, _, _) = &launched(&app)[0];
        assert_eq!(items[0].harness, Harness::Pi);
        // El título sigue al agente elegido en el modal, no al que había al abrirlo.
        assert_eq!(items[0].title, "beta · pi · nueva");
    }

    #[test]
    fn entry_titles_and_colors_follow_the_agent() {
        let (mut app, _alpha, beta) = mixed("entry-agent");
        let entry = |session: SessionRef, harness: Harness| SetEntry {
            repo: beta.to_string_lossy().into_owned(),
            cwd: None,
            branch: None,
            session,
            lead: false,
            harness,
            title: None,
            tab_color: None,
            options: LaunchOptions::default(),
        };
        // Mismo repo, dos agentes: títulos distintos.
        assert_eq!(
            entry_label(&entry(SessionRef::Latest, Harness::Claude), &app.catalog),
            "beta · claude · última"
        );
        assert_eq!(
            entry_label(&entry(SessionRef::Latest, Harness::Codex), &app.catalog),
            "beta · codex · última"
        );
        assert_eq!(
            entry_label(&entry(SessionRef::New, Harness::Opencode), &app.catalog),
            "beta · opencode · nueva"
        );
        // Una sesión concreta manda sobre el harness de la entrada: color y agente son los suyos.
        let stale = entry(SessionRef::Id("x1".into()), Harness::Claude);
        assert_eq!(app.entry_harness(&stale), Harness::Codex);
        assert_eq!(app.entry_color(&stale), Harness::Codex.info().color);
        assert_eq!(
            app.entry_color(&entry(SessionRef::New, Harness::Pi)),
            Harness::Pi.info().color
        );
        // El color propio de la entrada, o uno general elegido por el usuario, mandan.
        let own = SetEntry {
            tab_color: Some("#000001".into()),
            ..entry(SessionRef::New, Harness::Pi)
        };
        assert_eq!(app.entry_color(&own), "#000001");
        app.cfg.general.tab_color = "#123456".into();
        assert_eq!(
            app.entry_color(&entry(SessionRef::New, Harness::Pi)),
            "#123456"
        );
    }

    #[test]
    fn entry_modal_placeholder_follows_the_agent() {
        let (mut app, _a, _b) = mixed("entry-placeholder");
        app.on_key(ch('n'));
        app.on_key(key(KeyCode::Down));
        app.on_key(ch('a'));
        app.on_key(key(KeyCode::Enter)); // beta
        app.on_key(key(KeyCode::Enter)); // «Nueva sesión» → modal de la entrada
        let placeholder = |app: &App| match &options(app).field(FieldId::Title).unwrap().kind {
            FieldKind::Text { placeholder, .. } => placeholder.clone(),
            _ => unreachable!(),
        };
        assert_eq!(placeholder(&app), "beta · claude · nueva");
        let agent = options(&app)
            .fields
            .iter()
            .position(|f| f.id == FieldId::Harness)
            .unwrap();
        for _ in 0..agent {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Right)); // Codex
        assert_eq!(placeholder(&app), "beta · codex · nueva");
    }

    #[test]
    fn existing_session_keeps_its_agent() {
        let (mut app, alpha, _beta) = mixed("agent-existing");
        // Recientes: x1 (Codex) es la más reciente.
        app.on_key(ch('2'));
        app.on_key(ch('o'));
        let m = options(&app);
        assert_eq!(m.harness, Harness::Codex);
        assert!(
            m.field(FieldId::Harness).is_none(),
            "una sesión existente no cambia de agente"
        );
        assert_fields_match(m, Harness::Codex, true);
        app.on_key(key(KeyCode::Esc));

        // Abrir la de Pi: su harness, su carpeta y su archivo de sesión.
        let i = app.catalog.by_id["p1"];
        let file = app.catalog.sessions[i]
            .meta
            .file
            .to_string_lossy()
            .into_owned();
        app.launch_session(i);
        let (items, _, _) = &launched(&app)[0];
        assert_eq!(items[0].harness, Harness::Pi);
        assert_eq!(items[0].cwd, paths::natural(&alpha));
        assert!(items[0].args.contains(&file), "{:?}", items[0].args);
        assert_eq!(items[0].session_id.as_deref(), Some("p1"));
    }

    #[test]
    fn sets_remember_the_agent() {
        let (mut app, _alpha, beta) = mixed("set-agent");
        app.on_key(ch('n'));
        app.on_key(key(KeyCode::Down)); // sale del nombre
        app.on_key(ch('a')); // elegir repo
        app.on_key(key(KeyCode::Enter)); // beta (el más reciente)
        app.on_key(key(KeyCode::Tab)); // agente: Codex
        app.on_key(key(KeyCode::Down)); // «Última sesión»
        app.on_key(key(KeyCode::Enter));
        assert_eq!(options(&app).harness, Harness::Codex);
        assert!(options(&app).field(FieldId::Harness).is_some());
        app.on_key(key(KeyCode::Enter)); // guardar
        let entry = &app.cfg.sets[0].entries[0];
        assert_eq!(
            (entry.harness, &entry.session),
            (Harness::Codex, &SessionRef::Latest)
        );
        // El color por defecto del harness no se guarda en la entrada.
        assert_eq!(entry.tab_color, None);

        // «Última» es la última de ese agente en la carpeta: x1, no la s3 de Claude.
        app.launch_set(0);
        let (items, _, _) = &launched(&app)[0];
        assert_eq!(items[0].harness, Harness::Codex);
        assert_eq!(items[0].session_id.as_deref(), Some("x1"));
        assert_eq!(items[0].cwd, paths::natural(&beta));
        assert_eq!(
            items[0].tab_color.as_deref(),
            Some(Harness::Codex.info().color)
        );

        // Sin sesiones de ese agente en la carpeta, abre una nueva con él.
        app.cfg.sets[0].entries[0].harness = Harness::Antigravity;
        app.launch_set(0);
        let (items, _, _) = &launched(&app)[1];
        assert_eq!(items[0].harness, Harness::Antigravity);
        let (new_args, _) = Harness::Antigravity.args(&Mode::New, &LaunchOptions::default(), None);
        assert_eq!(items[0].args, new_args);

        // Una sesión concreta manda sobre el harness que diga la entrada.
        app.cfg.sets[0].entries[0].session = SessionRef::Id("s3".into());
        app.launch_set(0);
        let (items, _, _) = &launched(&app)[2];
        assert_eq!(items[0].harness, Harness::Claude);
        assert_eq!(items[0].args, vec!["-r", "s3"]);
    }

    #[test]
    fn guard_without_fork_only_offers_to_open_anyway() {
        // Un harness que no sabe bifurcar desde la línea de comandos.
        let Some(h) = Harness::ALL.into_iter().find(|h| !h.info().fork) else {
            return;
        };
        let (mut app, _a, _b) = fixture_with(
            "guard-no-fork",
            &Harness::ALL,
            &[("n1", h, true, 200_000, "Sin fork")],
        );
        let mut live = HashMap::new();
        live.insert(
            "n1".to_string(),
            LiveSession {
                harness: h,
                pid: 7,
                session_id: "n1".into(),
                entrypoint: "cli".into(),
                ..Default::default()
            },
        );
        app.live = Arc::new(live);
        app.on_key(ch('2')); // Recientes: n1 es la más reciente
        app.on_key(key(KeyCode::Enter));
        let Some(Modal::Guard(g)) = &app.modal else {
            panic!("se esperaba la guarda")
        };
        assert!(!g.can_fork);
        assert!(
            !g.choices().contains(&GuardChoice::Fork) && g.choices()[0] == GuardChoice::OpenAnyway
        );
        assert!(
            !g.conflicts[0].detail.contains("inactiva"),
            "solo se sabe que está abierta: {}",
            g.conflicts[0].detail
        );
        app.on_key(ch('f')); // sin fork, la tecla no hace nada
        assert!(matches!(app.modal, Some(Modal::Guard(_))));
        assert!(launched(&app).is_empty());
        app.on_key(key(KeyCode::Enter)); // primera opción: abrir igual
        let (items, _, _) = &launched(&app)[0];
        assert_eq!(items[0].harness, h);
        assert_eq!(items[0].session_id.as_deref(), Some("n1"));
    }

    #[test]
    fn filter_finds_sessions_by_agent() {
        let (app, _a, _b) = mixed("filter-agent");
        let ids = |f: &str| -> Vec<String> {
            app.recent_rows(f)
                .into_iter()
                .map(|i| app.catalog.sessions[i].meta.id.clone())
                .collect()
        };
        assert_eq!(ids("codex"), ["x1"]);
        assert_eq!(ids("claude").len(), 3);
        assert_eq!(ids("pi alfa"), ["p1"]);
        // Con un solo agente también: la etiqueta sale en cada fila y el filtro la encuentra.
        let (solo, _a, _b) = fixture("filter-agent-solo");
        assert_eq!(solo.recent_rows("claude").len(), 3);
        assert!(solo.recent_rows("codex").is_empty());
    }

    fn screen_text(app: &mut App) -> String {
        let buf = render(app, 140, 40);
        (0..40)
            .map(|y| row_text(&buf, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_filter_also_searches_the_prompts_of_the_list_in_view() {
        let (mut app, alpha, beta) = mixed("filtro-prompts");
        // Una palabra que solo está en un prompt antiguo de s2 (alpha) y otra en x1 (Codex, beta).
        app.prompts = Arc::new(PromptIndex::with(&[
            (
                Harness::Claude,
                "s2",
                &["Primero", "Migración a Postgres 17", "último"],
            ),
            (Harness::Codex, "x1", &["tests de integración"]),
        ]));
        let ids = |app: &App, f: &str| {
            app.recent_rows(f)
                .into_iter()
                .map(|i| app.catalog.sessions[i].meta.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&app, "postgres"), ["s2"]);
        assert_eq!(ids(&app, "MIGRACIÓN"), ["s2"], "sin tildes ni mayúsculas");
        // Cada palabra vale en la fila o en los prompts: el agente y algo que se pidió.
        assert_eq!(ids(&app, "codex integracion"), ["x1"]);
        assert!(ids(&app, "claude integracion").is_empty());
        // En un repo, solo sus sesiones; Repositorios sigue buscando nombres y rutas.
        let s2 = app.catalog.by_id["s2"];
        assert_eq!(
            app.session_rows(&paths::key(&alpha), "postgres", false),
            [SessRow::New, SessRow::Session(s2)]
        );
        assert_eq!(
            app.session_rows(&paths::key(&beta), "postgres", false),
            [SessRow::New]
        );
        assert!(app.repo_rows("postgres").is_empty());
        // Con el filtro escrito, la fila enseña el prompt por el que está ahí,
        // tal como se escribió (aunque se busque en el texto plegado).
        app.on_key(ch('2'));
        app.on_key(ch('/'));
        typed(&mut app, "postgres");
        let all = screen_text(&mut app);
        assert!(all.contains("«Migración a Postgres 17»"), "{all}");
        // Otro índice (llega uno nuevo del hilo): lo recordado ya no vale.
        app.prompts = Arc::new(PromptIndex::with(&[(
            Harness::Claude,
            "s1",
            &["postgres en alfa"],
        )]));
        assert_eq!(ids(&app, "postgres"), ["s1"]);
    }

    #[test]
    fn a_match_in_the_last_prompt_is_shown_as_it_was_written() {
        let (mut app, _a, beta) = mixed("filtro-ultimo");
        {
            let c = Arc::get_mut(&mut app.catalog).unwrap();
            let s3 = c.by_id["s3"];
            c.sessions[s3].meta.first_prompt = Some("Arranca el proyecto".into());
            c.sessions[s3].meta.last_prompt = Some("Revisa la Migración del almacén".into());
        }
        app.prompts = Arc::new(PromptIndex::with(&[(
            Harness::Claude,
            "s3",
            &["Arranca el proyecto", "Revisa la Migración del almacén"],
        )]));
        let s3 = app.catalog.session("s3").unwrap().clone();
        assert_eq!(
            app.prompt_excerpt(&s3, "migracion", 60).as_deref(),
            Some("Revisa la Migración del almacén")
        );
        // Lo que ya se ve en la fila (título, agente) no necesita fragmento.
        assert_eq!(app.prompt_excerpt(&s3, "beta claude", 60), None);
        assert_eq!(app.prompt_excerpt(&s3, "", 60), None);
        // En la pantalla del repo, el fragmento ocupa el sitio del último prompt.
        app.open_repo(paths::key(&beta), None);
        if let Some(Screen::Repo { filter, .. }) = app.stack.last_mut() {
            filter.input = TextInput::new("almacen");
        }
        let all = screen_text(&mut app);
        assert!(all.contains("«Revisa la Migración del almacén»"), "{all}");
    }

    fn set_defaults(app: &mut App, h: Harness, model: Option<&str>, perm: Option<&str>) {
        let cfg = crate::config::HarnessCfg {
            model: model.map(Into::into),
            permission_mode: perm.map(Into::into),
            ..Default::default()
        };
        app.cfg.harness.insert(h, cfg);
    }

    fn has_pair(args: &[String], a: &str, b: &str) -> bool {
        args.windows(2).any(|w| w[0] == a && w[1] == b)
    }

    fn ctrl_s() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
    }

    /// Lleva el foco del modal de opciones al campo `id`.
    fn focus_field(app: &mut App, id: FieldId) {
        let target = options(app)
            .fields
            .iter()
            .position(|f| f.id == id)
            .expect("campo");
        while options(app).focus != target {
            app.on_key(key(KeyCode::Down));
        }
    }

    fn cycle_labels(m: &OptionsModal, id: FieldId) -> Vec<String> {
        match &m.field(id).unwrap().kind {
            FieldKind::Cycle { opts, .. } => opts.iter().map(|(_, l)| l.clone()).collect(),
            FieldKind::Text { .. } => panic!("se esperaba un ciclo"),
        }
    }

    #[test]
    fn defaults_apply_to_new_sessions_but_not_when_resuming() {
        let (mut app, _a, _b) = fixture("predeterminados");
        set_defaults(&mut app, Harness::Claude, Some("opus"), Some("plan"));
        app.on_key(key(KeyCode::Enter)); // entra a beta
        app.on_key(key(KeyCode::Enter)); // «Nueva sesión»
        let args = &launched(&app)[0].0[0].args;
        assert!(
            has_pair(args, "--model", "opus") && has_pair(args, "--permission-mode", "plan"),
            "{args:?}"
        );
        // Reanudar con ⏎: la sesión sigue con lo suyo (dec §9, Q-3).
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(launched(&app)[1].0[0].args, ["-r", "s3"]);
        // Tampoco las opciones de una sesión que se reanuda empiezan en ellos.
        app.on_key(ch('o'));
        assert_eq!(options(&app).field(FieldId::Model).unwrap().value(), "");
        assert_eq!(
            cycle_labels(options(&app), FieldId::Model)[0],
            "por defecto"
        );
    }

    #[test]
    fn the_options_modal_starts_on_the_defaults_and_ctrl_s_saves_them() {
        let (mut app, _a, _b) = fixture("predeterminados-modal");
        set_defaults(&mut app, Harness::Claude, Some("opus"), None);
        app.on_key(key(KeyCode::Enter)); // beta
        app.on_key(ch('o')); // opciones de «Nueva sesión»
        let m = options(&app);
        assert_eq!(m.field(FieldId::Model).unwrap().value(), "opus");
        // La opción en blanco dice qué predeterminado sigue.
        assert_eq!(cycle_labels(m, FieldId::Model)[0], "predeterminado (opus)");
        assert_eq!(cycle_labels(m, FieldId::Permission)[0], "por defecto");
        assert!(m.preview().contains("--model opus"), "{}", m.preview());
        assert!(
            screen_text(&mut app).contains("ctrl+s"),
            "el pie anuncia el atajo"
        );

        // Permisos «plan» y Ctrl+S: los dos quedan como predeterminados (en memoria: solo lectura).
        focus_field(&mut app, FieldId::Permission);
        while options(&app).field(FieldId::Permission).unwrap().value() != "plan" {
            app.on_key(key(KeyCode::Right));
        }
        app.on_key(ctrl_s());
        let saved = &app.cfg.harness[&Harness::Claude];
        assert_eq!(
            (saved.model.as_deref(), saved.permission_mode.as_deref()),
            (Some("opus"), Some("plan"))
        );
        let toast = &app.toasts.last().unwrap().text;
        assert_eq!(
            *toast,
            format!(
                "Predeterminados de {} guardados (modelo opus · permisos plan)",
                Harness::Claude.label()
            )
        );
        assert!(
            matches!(app.modal, Some(Modal::Options(_))),
            "el modal sigue abierto"
        );
        assert_eq!(
            cycle_labels(options(&app), FieldId::Permission)[0],
            "predeterminado (plan)"
        );

        // Vaciar los dos y guardar: se borran, y sin nada propio no queda tabla.
        while options(&app).field(FieldId::Permission).unwrap().value() != "" {
            app.on_key(key(KeyCode::Right));
        }
        focus_field(&mut app, FieldId::Model);
        while options(&app).field(FieldId::Model).unwrap().value() != "" {
            app.on_key(key(KeyCode::Left));
        }
        app.on_key(ctrl_s());
        assert!(!app.cfg.harness.contains_key(&Harness::Claude));
        assert_eq!(
            app.toasts.last().unwrap().text,
            format!("Predeterminados de {} borrados", Harness::Claude.label())
        );
        assert_eq!(
            cycle_labels(options(&app), FieldId::Model)[0],
            "por defecto"
        );

        // En las opciones de una sesión que se reanuda, Ctrl+S no guarda nada.
        set_defaults(&mut app, Harness::Claude, Some("opus"), None);
        app.on_key(key(KeyCode::Esc));
        app.on_key(key(KeyCode::Down));
        app.on_key(ch('o'));
        assert!(!screen_text(&mut app).contains("ctrl+s"));
        app.on_key(ctrl_s());
        assert_eq!(
            app.cfg.harness[&Harness::Claude].model.as_deref(),
            Some("opus")
        );
    }

    #[test]
    fn a_blank_model_choice_follows_the_default() {
        let (mut app, _a, _b) = mixed("predeterminados-modelo");
        set_defaults(&mut app, Harness::Codex, Some("gpt-5.6"), None);
        app.new_harness = Harness::Codex;
        app.on_key(key(KeyCode::Enter)); // beta
        app.on_key(ch('o'));
        assert_eq!(
            options(&app).field(FieldId::Model).unwrap().value(),
            "gpt-5.6"
        );
        // La primera opción deja que claunch siga el predeterminado.
        focus_field(&mut app, FieldId::Model);
        app.on_key(key(KeyCode::Left));
        assert_eq!(options(&app).field(FieldId::Model).unwrap().value(), "");
        assert_eq!(
            cycle_labels(options(&app), FieldId::Model)[0],
            "predeterminado (gpt-5.6)"
        );
        assert!(
            options(&app).preview().contains("--model gpt-5.6"),
            "{}",
            options(&app).preview()
        );
        app.on_key(key(KeyCode::Enter));
        let args = &launched(&app)[0].0[0].args;
        assert!(has_pair(args, "--model", "gpt-5.6"), "{args:?}");
    }

    #[test]
    fn set_entries_follow_the_defaults_only_for_new_sessions() {
        let (mut app, _alpha, beta) = mixed("predeterminados-set");
        set_defaults(&mut app, Harness::Codex, Some("gpt-5.6"), Some("ask"));
        let entry = |session: SessionRef| SetEntry {
            repo: beta.to_string_lossy().into_owned(),
            cwd: None,
            branch: None,
            session,
            lead: false,
            harness: Harness::Codex,
            title: None,
            tab_color: None,
            options: LaunchOptions::default(),
        };
        app.cfg.sets.push(SessionSet {
            name: "S".into(),
            entries: vec![entry(SessionRef::New), entry(SessionRef::Latest)],
            ..Default::default()
        });
        app.launch_set(0);
        let items = &launched(&app)[0].0;
        assert!(
            has_pair(&items[0].args, "--model", "gpt-5.6"),
            "{:?}",
            items[0].args
        );
        // «Última» encuentra x1: se reanuda sin modelo ni permisos.
        assert_eq!(items[1].session_id.as_deref(), Some("x1"));
        assert!(
            !items[1].args.iter().any(|a| a == "--model"),
            "{:?}",
            items[1].args
        );
        // Lo que dice la entrada manda sobre el predeterminado.
        app.cfg.sets[0].entries[0].options.model = Some("gpt-5.5".into());
        app.launch_set(0);
        assert!(has_pair(&launched(&app)[1].0[0].args, "--model", "gpt-5.5"));

        // Al añadir una «Nueva sesión» al set, el modal empieza en el
        // predeterminado y la entrada no lo copia: lo sigue si cambia.
        set_defaults(&mut app, Harness::Claude, Some("opus"), None);
        app.entry_options(
            PickCtx {
                set: 0,
                replace: None,
            },
            &paths::key(&beta),
            SessRow::New,
        );
        assert_eq!(options(&app).harness, Harness::Claude);
        assert_eq!(options(&app).field(FieldId::Model).unwrap().value(), "opus");
        app.on_key(key(KeyCode::Enter)); // guardar
        let added = app.cfg.sets[0].entries.last().unwrap();
        assert_eq!(
            (
                added.harness,
                &added.session,
                added.options.model.as_deref()
            ),
            (Harness::Claude, &SessionRef::New, None)
        );
    }

    #[test]
    fn editing_an_entry_keeps_what_it_had_written_even_if_it_matches_the_default() {
        let (mut app, _alpha, beta) = mixed("predeterminados-entrada-fija");
        set_defaults(&mut app, Harness::Claude, Some("opus"), Some("plan"));
        // Una entrada de la 0.4 con modelo y permisos escritos, iguales al predeterminado.
        let written = LaunchOptions {
            model: Some("opus".into()),
            permission_mode: Some("plan".into()),
            ..Default::default()
        };
        let entry = SetEntry {
            repo: beta.to_string_lossy().into_owned(),
            cwd: None,
            branch: None,
            session: SessionRef::New,
            lead: false,
            harness: Harness::Claude,
            title: None,
            tab_color: None,
            options: written,
        };
        app.cfg.sets.push(SessionSet {
            name: "S".into(),
            entries: vec![entry],
            ..Default::default()
        });
        let own = |app: &App| {
            let o = &app.cfg.sets[0].entries[0].options;
            (o.model.clone(), o.permission_mode.clone())
        };
        let fixed = (Some("opus".to_string()), Some("plan".to_string()));

        // Editar y guardar sin tocar nada: la entrada sigue fijada.
        app.edit_entry(0, 0);
        app.on_key(key(KeyCode::Enter));
        assert_eq!(own(&app), fixed);
        // Ctrl+S con sus mismos valores, tampoco la suelta.
        app.edit_entry(0, 0);
        app.on_key(ctrl_s());
        app.on_key(key(KeyCode::Enter));
        assert_eq!(own(&app), fixed);
        // Cambiar después el predeterminado no cambia lo que abre el set.
        set_defaults(
            &mut app,
            Harness::Claude,
            Some("sonnet"),
            Some("bypassPermissions"),
        );
        app.launch_set(0);
        let args = &launched(&app)[0].0[0].args;
        assert!(
            has_pair(args, "--model", "opus") && has_pair(args, "--permission-mode", "plan"),
            "{args:?}"
        );

        // Elegir a propósito la opción en blanco sí la pasa a seguir el predeterminado.
        app.edit_entry(0, 0);
        focus_field(&mut app, FieldId::Permission);
        while !options(&app)
            .field(FieldId::Permission)
            .unwrap()
            .value()
            .is_empty()
        {
            app.on_key(key(KeyCode::Right));
        }
        app.on_key(key(KeyCode::Enter));
        assert_eq!(own(&app), (Some("opus".to_string()), None));
    }

    #[test]
    fn the_new_shortcuts_fit_in_the_home_footer_at_100_columns() {
        let (mut app, _a, _b) = mixed("pie-inicio");
        // El estado real del bypass del equipo no cuenta en la prueba.
        app.bypass = Ok(crate::claude_settings::BypassStatus {
            enabled: false,
            mode: None,
            blocked_by_policy: false,
        });
        app.on_key(ch('2')); // Recientes, con una sesión elegida
        let footer = |app: &mut App, w: u16| {
            let buf = render(app, w, 30);
            (0..30)
                .map(|y| row_text(&buf, y))
                .find(|r| r.contains(" mover "))
                .expect("pie")
        };
        let f = footer(&mut app, 100);
        assert!(
            f.contains(" u ") && f.contains("límites") && f.contains("chat central"),
            "{f}"
        );
        // Lo que no cabe entero no sale: ningún atajo cortado a mitad.
        assert!(f.trim_end().ends_with("límites"), "{f}");
        assert!(
            footer(&mut app, 260).contains("bypass"),
            "{}",
            footer(&mut app, 260)
        );
        // Sin Claude, el bypass global (que es suyo) no se ofrece.
        app.env = Ok(test_env(&[Harness::Codex, Harness::Pi]));
        assert!(!footer(&mut app, 260).contains("bypass"));
    }

    #[test]
    fn l_opens_language_modal_validates_and_saves_opt_in() {
        let (mut app, _a, _b) = fixture("idioma-modal");
        app.on_key(ch('L'));
        let Some(Modal::Language(m)) = &app.modal else {
            panic!("se esperaba el modal de idioma")
        };
        assert_eq!(m.selected, 0);
        assert!(!m.enforce && !m.auto_translate);
        // Un locale inválido con exigir o traducir activo no cierra ni guarda.
        typed(&mut app, "es--VE");
        app.on_key(key(KeyCode::Tab));
        app.on_key(ch(' '));
        app.on_key(key(KeyCode::Tab));
        app.on_key(ch(' '));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Language(_))));
        assert_eq!(app.cfg.language.response_locale, "");
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text.contains("locale BCP 47 válido"))
        );
        // Corrige el locale y guarda: la clave de traducción nunca va a config.
        app.on_key(key(KeyCode::Up));
        app.on_key(key(KeyCode::Up));
        app.on_key(key(KeyCode::Up));
        for _ in 0.."es--VE".len() {
            app.on_key(key(KeyCode::Backspace));
        }
        typed(&mut app, "es-VE");
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.cfg.language.response_locale, "es-VE");
        assert!(app.cfg.language.enforce);
        assert!(app.cfg.language.auto_translate);
        assert_eq!(app.cfg.language.provider.as_deref(), Some("google"));
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text.contains("Preferencia de idioma guardada"))
        );
    }

    #[test]
    fn language_modal_does_not_write_in_demo() {
        let mut app = crate::ui::demo::app();
        app.on_key(ch('L'));
        typed(&mut app, "es-VE");
        app.on_key(key(KeyCode::Tab));
        app.on_key(ch(' '));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Language(_))));
        assert_eq!(app.cfg.language, crate::config::LanguageConfig::default());
        assert!(app.toasts.iter().any(|t| t.text.contains("Modo demo")));
    }

    #[test]
    fn continuity_notifies_once_per_stage_transition() {
        use crate::data::limits::{AgentState, AgentUsage, Source, Window};
        let (mut app, _a, _b) = mixed("continuidad-avisos");
        app.toasts.clear();
        let now = app.now_ms();
        app.cfg.continuity.harness.insert(
            Harness::Claude,
            crate::config::ContinuityPolicy {
                enabled: true,
                destinations: vec![Harness::Codex],
                ..Default::default()
            },
        );
        let state = |pct: f64| {
            AgentState::Ready(AgentUsage {
                plan: Some("Max".into()),
                windows: vec![Window {
                    label: "sesión (5 h)".into(),
                    short: "5 h".into(),
                    pct: Some(pct),
                    resets_ms: Some(now + 60_000),
                    active: true,
                    limited: false,
                    rank: 0,
                }],
                ..AgentUsage::empty(Harness::Claude, Source::Api, now)
            })
        };
        app.limits.insert(Harness::Claude, state(50.0));
        app.update_continuity(Harness::Claude);
        assert!(app.toasts.is_empty());
        app.limits.insert(Harness::Claude, state(80.0));
        app.update_continuity(Harness::Claude);
        assert_eq!(app.toasts.len(), 1);
        assert!(app.toasts[0].text.contains("se acerca al límite"));
        // Repetir la lectura con el mismo nivel no repite el aviso.
        app.update_continuity(Harness::Claude);
        assert_eq!(app.toasts.len(), 1);
        app.limits.insert(Harness::Claude, state(86.0));
        app.update_continuity(Harness::Claude);
        assert_eq!(app.toasts.len(), 2);
        assert!(app.toasts[1].text.contains("umbral de preparación"));
        app.limits.insert(Harness::Claude, state(95.0));
        app.update_continuity(Harness::Claude);
        assert_eq!(app.toasts.len(), 3);
        assert!(app.toasts[2].text.contains("umbral crítico"));
        // Política ausente: no avisa aunque la cuota esté al 99 %.
        app.limits.insert(Harness::Codex, state(99.0));
        app.update_continuity(Harness::Codex);
        assert_eq!(app.toasts.len(), 3);
    }

    #[test]
    fn integrations_menu_switches_to_language_and_shows_continuity() {
        let (mut app, _a, _b) = fixture("integraciones-opt-in");
        let status = || crate::integrations::AgentIntercomStatus {
            configured: false,
            has_hub: false,
            hub_url: None,
            local_running: false,
            local_port: None,
            repo_ready: false,
            repo_path: PathBuf::new(),
            node_version: None,
            node_ok: false,
            installed_clients: Vec::new(),
            snapshot_available: false,
            key_present: false,
            available_clients: Vec::new(),
        };
        app.modal = Some(Modal::Integrations(IntegrationsModal::from_status(
            &app.cfg,
            status(),
        )));
        let Some(Modal::Integrations(m)) = &app.modal else {
            unreachable!()
        };
        let language = m
            .actions()
            .iter()
            .position(|a| *a == MenuAction::Language)
            .unwrap();
        let continuity = m
            .actions()
            .iter()
            .position(|a| *a == MenuAction::Continuity)
            .unwrap();
        for _ in 0..language {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Language(_))));

        app.modal = Some(Modal::Integrations(IntegrationsModal::from_status(
            &app.cfg,
            status(),
        )));
        for _ in 0..continuity {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Enter));
        let Some(Modal::Integrations(m)) = &app.modal else {
            panic!("sigue en integraciones")
        };
        assert_eq!(m.view, IntegrationsView::Continuity);
        let buf = render(&mut app, 120, 40);
        let text: String = (0..40)
            .map(|y| row_text(&buf, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Continuidad por umbrales"), "{text}");
        assert!(text.contains("config.toml"), "{text}");
        app.on_key(key(KeyCode::Esc));
        let Some(Modal::Integrations(m)) = &app.modal else {
            unreachable!()
        };
        assert_eq!(m.view, IntegrationsView::Menu);
    }

    #[test]
    fn integrations_opt_in_toggles_are_off_and_blocked_in_read_only_or_demo() {
        let (mut app, _a, _b) = fixture("integraciones-toggles");
        let status = crate::integrations::AgentIntercomStatus {
            configured: false,
            has_hub: false,
            hub_url: None,
            local_running: false,
            local_port: None,
            repo_ready: false,
            repo_path: PathBuf::new(),
            node_version: None,
            node_ok: false,
            installed_clients: Vec::new(),
            snapshot_available: false,
            key_present: false,
            available_clients: Vec::new(),
        };
        app.modal = Some(Modal::Integrations(IntegrationsModal::from_status(
            &app.cfg,
            status.clone(),
        )));
        let Some(Modal::Integrations(m)) = &app.modal else {
            unreachable!()
        };
        let approval = m
            .actions()
            .iter()
            .position(|a| *a == MenuAction::BackgroundApproval)
            .unwrap();
        for _ in 0..approval {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Enter));
        let Some(Modal::Integrations(m)) = &app.modal else {
            unreachable!()
        };
        assert_eq!(m.view, IntegrationsView::Menu);
        assert_eq!(m.error.as_deref(), Some("modo demo/solo lectura: no se guarda nada"));
        assert!(!app.cfg.opt_in.background_auto_approval);
        assert_eq!(m.toggle_checked(MenuAction::BackgroundApproval), Some(false));

        // En modo demo tampoco se guarda ni se toca la config.
        let mut demo = crate::ui::demo::app();
        demo.cfg.opt_in = crate::config::OptInConfig::default();
        demo.modal = Some(Modal::Integrations(IntegrationsModal::from_status(
            &demo.cfg,
            status,
        )));
        let Some(Modal::Integrations(m)) = &demo.modal else {
            unreachable!()
        };
        let wake = m
            .actions()
            .iter()
            .position(|a| *a == MenuAction::WakeInactive)
            .unwrap();
        for _ in 0..wake {
            demo.on_key(key(KeyCode::Down));
        }
        demo.on_key(key(KeyCode::Char(' ')));
        let Some(Modal::Integrations(m)) = &demo.modal else {
            unreachable!()
        };
        assert_eq!(m.error.as_deref(), Some("modo demo/solo lectura: no se guarda nada"));
        assert!(!demo.cfg.opt_in.wake_inactive);
        assert_eq!(m.toggle_checked(MenuAction::WakeInactive), Some(false));
    }

    #[test]
    fn valid_locale_accepts_bcp47_tags_and_rejects_garbage() {
        for ok in ["es", "es-VE", "en-US", "zh-Hans-CN", "pt-br"] {
            assert!(valid_locale(ok), "{ok}");
        }
        let long = "x".repeat(40);
        for bad in [
            "",
            "e",
            "123",
            "es--VE",
            "es_",
            "es-VE-",
            "es VE",
            long.as_str(),
        ] {
            assert!(!valid_locale(bad), "{bad}");
        }
    }

    #[test]
    fn letters_with_ctrl_do_not_answer_the_confirmation_or_the_guard() {
        let (mut app, _a, _b) = fixture("confirmar-ctrl");
        app.cfg.sets.push(SessionSet {
            name: "S".into(),
            ..Default::default()
        });
        app.on_key(ch('3')); // Sets
        app.on_key(ch('g'));
        app.on_key(ch('d'));
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        // Ctrl+S es «guardar» en las opciones: aquí no borra el set.
        app.on_key(ctrl_s());
        assert!(
            matches!(app.modal, Some(Modal::Confirm(_))),
            "sigue preguntando"
        );
        assert_eq!(app.cfg.sets.len(), 1);
        app.on_key(ch('s'));
        assert!(app.cfg.sets.is_empty());

        // En la guarda de «ya abierta», Ctrl+A no abre la sesión.
        let mut live = HashMap::new();
        live.insert(
            "s3".to_string(),
            LiveSession {
                harness: Harness::Claude,
                pid: 7,
                session_id: "s3".into(),
                entrypoint: "cli".into(),
                ..Default::default()
            },
        );
        app.live = Arc::new(live);
        app.on_key(ch('2')); // Recientes: s3 es la más reciente
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Guard(_))));
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(matches!(app.modal, Some(Modal::Guard(_))));
        assert!(launched(&app).is_empty());
        app.on_key(ch('a'));
        assert_eq!(launched(&app)[0].0[0].session_id.as_deref(), Some("s3"));
    }
}
