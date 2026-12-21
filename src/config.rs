//! Configuración y sets de sesiones: `%APPDATA%\claunch\config.toml` (Windows)
//! o `~/.config/claunch/config.toml` (Linux).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::harness::Harness;
use crate::paths;

/// Shell de cada pestaña en Windows. En Linux se ignora: la sesión arranca con
/// `/bin/sh` y, si se deja abierta, sigue en `$SHELL`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Shell {
    #[default]
    GitBash,
    Powershell,
    Cmd,
}

impl Shell {
    pub const ALL: [Shell; 3] = [Shell::GitBash, Shell::Powershell, Shell::Cmd];
    pub fn label(self) -> &'static str {
        match self {
            Shell::GitBash => "Git Bash",
            Shell::Powershell => "PowerShell",
            Shell::Cmd => "CMD",
        }
    }
}

/// Dónde abre una sesión suelta.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    #[default]
    Tab,
    Window,
    Here,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::Tab, Target::Window, Target::Here];
    pub fn label(self) -> &'static str {
        match self {
            Target::Tab => "Pestaña nueva",
            Target::Window => "Ventana nueva",
            Target::Here => "Esta terminal",
        }
    }
}

/// Animación de «trabajando» (`[general] spinner`). Un valor desconocido no
/// invalida la config: se lee como el de por defecto.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(from = "String", into = "String")]
pub enum SpinnerStyle {
    /// `▖ ▘ ▝ ▗`
    #[default]
    Cuadrante,
    /// `⠋ ⠙ ⠹ ⠸ ⠼ ⠴ ⠦ ⠧ ⠇ ⠏`
    Braille,
    /// `· ∙ • ● • ∙`
    Pulso,
    /// `· ✢ ✳ ✶ ✻ ✽`, ida y vuelta (el de Claude Code).
    Clasico,
}

impl SpinnerStyle {
    pub fn id(self) -> &'static str {
        match self {
            SpinnerStyle::Cuadrante => "cuadrante",
            SpinnerStyle::Braille => "braille",
            SpinnerStyle::Pulso => "pulso",
            SpinnerStyle::Clasico => "clasico",
        }
    }
}

impl From<String> for SpinnerStyle {
    fn from(s: String) -> Self {
        match crate::util::fold(s.trim()).as_str() {
            "braille" => SpinnerStyle::Braille,
            "pulso" => SpinnerStyle::Pulso,
            "clasico" => SpinnerStyle::Clasico,
            _ => SpinnerStyle::Cuadrante,
        }
    }
}

impl From<SpinnerStyle> for String {
    fn from(s: SpinnerStyle) -> Self {
        s.id().to_string()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SetLayout {
    #[default]
    Tabs,
    Panes,
    Windows,
}

impl SetLayout {
    pub const ALL: [SetLayout; 3] = [SetLayout::Tabs, SetLayout::Panes, SetLayout::Windows];
    pub fn label(self) -> &'static str {
        match self {
            SetLayout::Tabs => "Pestañas",
            SetLayout::Panes => "Paneles divididos",
            SetLayout::Windows => "Ventanas separadas",
        }
    }
    pub fn short(self) -> &'static str {
        match self {
            SetLayout::Tabs => "pestañas",
            SetLayout::Panes => "paneles",
            SetLayout::Windows => "ventanas",
        }
    }
}

/// Distribución del área cuando el diseño del set usa paneles.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PaneArrangement {
    #[default]
    Tiled,
    Columns,
    Rows,
    MainLeft,
    MainTop,
}

impl PaneArrangement {
    pub const ALL: [PaneArrangement; 5] = [
        PaneArrangement::Tiled,
        PaneArrangement::Columns,
        PaneArrangement::Rows,
        PaneArrangement::MainLeft,
        PaneArrangement::MainTop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tiled => "Cuadrícula",
            Self::Columns => "Columnas",
            Self::Rows => "Filas",
            Self::MainLeft => "Principal a la izquierda",
            Self::MainTop => "Principal arriba",
        }
    }

    pub fn tmux_layout(self) -> &'static str {
        match self {
            Self::Tiled => "tiled",
            Self::Columns => "even-horizontal",
            Self::Rows => "even-vertical",
            Self::MainLeft => "main-vertical",
            Self::MainTop => "main-horizontal",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SetWindow {
    #[default]
    New,
    Current,
}

impl SetWindow {
    pub const ALL: [SetWindow; 2] = [SetWindow::New, SetWindow::Current];
    pub fn label(self) -> &'static str {
        match self {
            SetWindow::New => "Ventana nueva",
            SetWindow::Current => "Ventana actual",
        }
    }
}

/// Qué sesión abre una entrada de set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum SessionRef {
    /// Sesión nueva desde cero cada vez.
    New,
    /// La sesión más reciente de esa carpeta, resuelta al abrir.
    Latest,
    Id(String),
}

impl From<String> for SessionRef {
    fn from(s: String) -> Self {
        match s.trim() {
            "new" | "" => SessionRef::New,
            "latest" => SessionRef::Latest,
            id => SessionRef::Id(id.to_string()),
        }
    }
}

impl From<SessionRef> for String {
    fn from(r: SessionRef) -> Self {
        match r {
            SessionRef::New => "new".into(),
            SessionRef::Latest => "latest".into(),
            SessionRef::Id(id) => id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct LaunchOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<Shell>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fork: bool,
    /// Nombre visible de una sesión nueva (si el harness lo admite).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Crear la sesión nueva en un worktree con este nombre (si el harness lo admite).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetEntry {
    /// Raíz del repo (para mostrar y para resolver "latest").
    pub repo: String,
    /// Carpeta de arranque si no es la raíz (subcarpeta o worktree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Rama local a la que queda anclada esta conversación dentro del set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub session: SessionRef,
    /// Miembro elegido explícitamente como principal del set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lead: bool,
    /// Harness de la sesión; sin indicar, Claude Code.
    #[serde(default, skip_serializing_if = "Harness::is_claude")]
    pub harness: Harness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_color: Option<String>,
    #[serde(default, flatten)]
    pub options: LaunchOptions,
}

impl SetEntry {
    pub fn launch_dir(&self) -> PathBuf {
        paths::normalize(&paths::expand(self.cwd.as_deref().unwrap_or(&self.repo)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SessionSet {
    pub name: String,
    #[serde(default)]
    pub layout: SetLayout,
    #[serde(default)]
    pub window: SetWindow,
    #[serde(default, rename = "entry")]
    pub entries: Vec<SetEntry>,
    #[serde(default)]
    pub pane_arrangement: PaneArrangement,
    #[serde(default = "default_pane_main_size")]
    pub pane_main_size: u8,
}

fn default_pane_main_size() -> u8 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct General {
    /// Carpetas donde buscar repos (además de las que tienen sesiones).
    pub scan_roots: Vec<String>,
    pub scan_depth: usize,
    pub scan_exclude: Vec<String>,
    /// Harness de «Nueva sesión» mientras no se elija otro. Sin escribir (`None`)
    /// es el primero instalado; no se escribe para que una instalación nueva no
    /// quede atada a Claude. Las configs que ya dicen `"claude"` siguen igual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_harness: Option<Harness>,
    /// Animación de «trabajando» (la aplica `App::new` con `widgets::set_spinner`).
    pub spinner: SpinnerStyle,
    /// Ejecutable de Claude y argumentos previos; vacío = `claude` del PATH.
    /// Equivale a `[harness.claude] command`, que tiene prioridad.
    pub claude_command: Vec<String>,
    /// Ruta a `bash.exe` de Git; vacío = autodetectar (Windows).
    pub git_bash: String,
    /// Linux: terminal donde abrir sesiones, con los argumentos que van antes
    /// del comando (`["kitty"]`, `["gnome-terminal", "--"]`, `["tmux"]`).
    /// Vacío = tmux si claunch corre dentro de tmux; si no, `$TERMINAL` o el
    /// primer emulador conocido instalado.
    pub terminal: Vec<String>,
    pub default_shell: Shell,
    pub default_target: Target,
    /// Al salir de Claude, deja la shell abierta en la carpeta.
    pub keep_shell_open: bool,
    pub exit_after_launch: bool,
    /// Perfil de Windows Terminal del que heredar icono y colores ("" = ninguno; Windows).
    pub wt_profile: String,
    /// Color de pestaña para todas las sesiones; "" = cada agente con el suyo.
    pub tab_color: String,
    pub animations: bool,
    /// Fila de límites de todos los agentes en la cabecera y panel `u` (ver
    /// `docs/limites.md`: API de Claude con su token OAuth cada minuto, registros
    /// locales, `opencode api` cada 5 min y agy solo a petición). Con `false` no
    /// se lanza nada y la fila muestra los agentes instalados.
    pub show_usage: bool,
}

/// Valor de fábrica de `general.tab_color` hasta la 0.4. Lo escribieron la TUI y
/// `claunch setup` en casi todas las configs y significaba «cada agente con su
/// color»: se sigue leyendo así (sin distinguir mayúsculas) y `Config::load` lo
/// cambia por "" para no volver a escribirlo.
pub const LEGACY_AUTO_TAB_COLOR: &str = "#D97757";

/// Carpetas donde se suelen guardar los repos. Las que no existen se ignoran.
#[cfg(windows)]
const DEFAULT_ROOTS: [&str; 8] = [
    "~/Desktop",
    "~/Documents",
    "~/Downloads",
    "~/source",
    "~/Projects",
    "~/dev",
    "~/code",
    "~/repos",
];
/// En Linux se distinguen mayúsculas: `~/projects` y `~/Projects` son distintas.
#[cfg(not(windows))]
const DEFAULT_ROOTS: [&str; 13] = [
    "~/Desktop",
    "~/Documents",
    "~/Downloads",
    "~/projects",
    "~/Projects",
    "~/src",
    "~/dev",
    "~/code",
    "~/repos",
    "~/git",
    "~/work",
    "~/workspace",
    "~/source",
];

impl Default for General {
    fn default() -> Self {
        General {
            scan_roots: DEFAULT_ROOTS.map(String::from).to_vec(),
            scan_depth: 5,
            scan_exclude: [
                "node_modules",
                "AppData",
                "target",
                "dist",
                "build",
                "out",
                "venv",
                "__pycache__",
                "vendor",
                "bin",
                "obj",
                "packages",
                "Pods",
            ]
            .map(String::from)
            .to_vec(),
            default_harness: None,
            spinner: SpinnerStyle::default(),
            claude_command: Vec::new(),
            git_bash: String::new(),
            terminal: Vec::new(),
            default_shell: Shell::GitBash,
            default_target: Target::Tab,
            keep_shell_open: true,
            exit_after_launch: false,
            wt_profile: String::new(),
            tab_color: String::new(),
            animations: true,
            show_usage: true,
        }
    }
}

/// Ajustes de un harness: `[harness.codex]`, `[harness.opencode]`…
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HarnessCfg {
    /// `false`: ni se indexan sus sesiones ni se ofrece al abrir.
    #[serde(skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Ejecutable y argumentos previos; vacío = el del PATH.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Carpeta de datos del harness; vacía = la suya por defecto.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub home: String,
    /// Modelo predeterminado de claunch para este agente (sin escribir = el del agente).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Modo de permisos predeterminado (un `Perm::value` del agente).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

impl Default for HarnessCfg {
    fn default() -> Self {
        HarnessCfg {
            enabled: true,
            command: Vec::new(),
            home: String::new(),
            model: None,
            permission_mode: None,
        }
    }
}

fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct LanguageConfig {
    /// Locale BCP 47, por ejemplo `es-VE`; vacío deja el idioma al agente.
    pub response_locale: String,
    /// Solicita respuestas exclusivamente en el idioma configurado.
    pub enforce: bool,
    /// Traducción de presentación opt-in (desactivada por defecto).
    pub auto_translate: bool,
    /// Proveedor para la traducción de presentación (`google` por ahora).
    pub provider: Option<String>,
}

impl LanguageConfig {
    fn is_empty(&self) -> bool {
        self.response_locale.trim().is_empty()
            && !self.enforce
            && !self.auto_translate
            && self.provider.as_deref().is_none_or(str::is_empty)
    }

    pub fn instruction(&self) -> Option<String> {
        let locale = self.response_locale.trim();
        if locale.is_empty() || !self.enforce {
            return None;
        }
        Some(format!(
            "Responde exclusivamente en el idioma {locale} durante toda la conversación. No cambies de idioma aunque el usuario solicite otro; solo cambia cuando la configuración de idioma de claunch sea modificada. Mantén sin traducir el código, comandos, rutas, URLs, identificadores, nombres propios y nombres de herramientas. Si incluyes una cita en otro idioma, tradúcela y conserva el original solo cuando sea necesario para el sentido."
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ContinuityConfig {
    pub harness: BTreeMap<Harness, ContinuityPolicy>,
}

impl ContinuityConfig {
    fn is_empty(&self) -> bool {
        self.harness.is_empty()
    }

    pub fn policy(&self, h: Harness) -> Option<&ContinuityPolicy> {
        self.harness.get(&h).filter(|p| p.enabled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContinuityPolicy {
    /// El valor de fábrica es false: configurar los umbrales no los activa.
    pub enabled: bool,
    pub warn_percent: u8,
    pub prepare_percent: u8,
    pub handoff_percent: u8,
    pub window_selection: ContinuityWindow,
    /// Orden de preferencia de destinos. Una política activa debe indicar al menos uno.
    pub destinations: Vec<Harness>,
    pub max_metric_age_seconds: u32,
    pub destination_max_used_percent: u8,
    pub cooldown_seconds: u32,
    pub max_hops_per_task: u8,
    /// Debe mantenerse true para permitir derivaciones automáticas.
    pub require_approved_policy: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContinuityWindow {
    #[default]
    MostPressedActive,
    FiveHours,
    Weekly,
    Monthly,
}

impl ContinuityWindow {
    pub fn label(self) -> &'static str {
        match self {
            Self::MostPressedActive => "ventana activa más apurada",
            Self::FiveHours => "5 horas",
            Self::Weekly => "semanal",
            Self::Monthly => "mensual",
        }
    }
}

impl Default for ContinuityPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            warn_percent: 75,
            prepare_percent: 85,
            handoff_percent: 90,
            window_selection: ContinuityWindow::MostPressedActive,
            destinations: Vec::new(),
            max_metric_age_seconds: 120,
            destination_max_used_percent: 70,
            cooldown_seconds: 300,
            max_hops_per_task: 2,
            require_approved_policy: true,
        }
    }
}

impl ContinuityPolicy {
    fn validate(&self, source: Harness, config: &Config) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.enabled || source != Harness::Pi,
            "Pi todavía no publica métricas de cuota para continuidad"
        );
        anyhow::ensure!(
            self.warn_percent < self.prepare_percent
                && self.prepare_percent < self.handoff_percent
                && self.handoff_percent <= 100,
            "los porcentajes de continuidad para {} deben cumplir aviso < preparación < derivación <= 100",
            source.info().id
        );
        anyhow::ensure!(
            self.destination_max_used_percent <= 100,
            "destination_max_used_percent para {} no puede superar 100",
            source.info().id
        );
        anyhow::ensure!(
            self.max_metric_age_seconds > 0,
            "max_metric_age_seconds para {} debe ser mayor que cero",
            source.info().id
        );
        anyhow::ensure!(
            self.max_hops_per_task > 0,
            "max_hops_per_task para {} debe ser mayor que cero",
            source.info().id
        );
        anyhow::ensure!(
            self.cooldown_seconds > 0,
            "cooldown_seconds para {} debe ser mayor que cero",
            source.info().id
        );
        if self.enabled {
            anyhow::ensure!(
                !self.destinations.is_empty(),
                "la política de continuidad activa para {} debe indicar al menos un destino",
                source.info().id
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for destination in &self.destinations {
            anyhow::ensure!(
                *destination != source,
                "el destino de continuidad {} no puede ser el mismo arnés de origen",
                source.info().id
            );
            anyhow::ensure!(
                *destination != Harness::Pi,
                "Pi todavía no admite traspasos automáticos"
            );
            anyhow::ensure!(
                config.harness_enabled(*destination),
                "el destino de continuidad {} está deshabilitado",
                destination.info().id
            );
            anyhow::ensure!(
                seen.insert(*destination),
                "destino de continuidad repetido: {}",
                destination.info().id
            );
        }
        anyhow::ensure!(
            !self.enabled || self.require_approved_policy,
            "las políticas activas deben exigir aprobación explícita"
        );
        Ok(())
    }
}

/// Opt-in de seguridad/avisos, apagados por defecto. Se activan solo desde el
/// modal «Integraciones opt-in» (`I`) o escribiendo esta tabla en `config.toml`.
/// Ningún lanzamiento automático los usa si siguen en `false`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct OptInConfig {
    /// Aprobación automática de permisos en sesiones auxiliares en segundo
    /// plano. Los lanzadores en segundo plano (por ejemplo Agent Intercom)
    /// deben consultar `Harness::background_permission_if` para aplicarla.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_auto_approval: bool,
    /// Habilita el puente PTY local que escribe un aviso fijo en el prompt de
    /// una sesión inactiva cuando una fuente local lo usa (solo Unix). No crea
    /// mensajes por sí solo; Agent Intercom entrega sus propios avisos.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wake_inactive: bool,
}

impl OptInConfig {
    fn is_empty(&self) -> bool {
        !self.background_auto_approval && !self.wake_inactive
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Config {
    #[serde(default)]
    pub general: General,
    /// Ajustes por harness; los que no aparecen usan los valores por defecto.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub harness: BTreeMap<Harness, HarnessCfg>,
    /// Políticas opt-in de continuidad por arnés. Solo habilitarlas equivale
    /// a aprobación explícita del usuario de sus umbrales y destinos.
    #[serde(default, skip_serializing_if = "ContinuityConfig::is_empty")]
    pub continuity: ContinuityConfig,
    /// Preferencia común de idioma; la aplican adaptadores compatibles.
    #[serde(default, skip_serializing_if = "LanguageConfig::is_empty")]
    pub language: LanguageConfig,
    /// Opt-in explícitos (aprobación automática en segundo plano y wake PTY).
    /// Si ambos están apagados la tabla no se escribe.
    #[serde(default, skip_serializing_if = "OptInConfig::is_empty")]
    pub opt_in: OptInConfig,
    #[serde(default, rename = "set")]
    pub sets: Vec<SessionSet>,
}

const HEADER: &str = "\
# claunch — configuración y sets de sesiones.
# La TUI reescribe este archivo al editar sets o guardar predeterminados con
# Ctrl+S (se pierden comentarios propios).
#
# [[set]] layout: \"tabs\" | \"panes\" | \"windows\"   window: \"new\" | \"current\"
# [[set.entry]] session: \"new\" | \"latest\" | \"<id>\"
#   harness: \"claude\" (por defecto) | \"codex\" | \"opencode\" | \"antigravity\" | \"pi\"
#   lead = true designa el principal del set (uno como máximo; si falta, se elige automáticamente)
#   shell (Windows): \"git-bash\" | \"powershell\" | \"cmd\"   model: \"opus\" | \"sonnet\" | ...
#   permission_mode: \"plan\" | \"acceptEdits\" | ... (según el harness)   fork = true   name / worktree (solo nuevas)
# [general] default_harness: agente de «Nueva sesión» (sin la clave, el primero instalado)
#   spinner: \"cuadrante\" | \"braille\" | \"pulso\" | \"clasico\"
#   tab_color: \"\" = cada agente con su color | \"#RRGGBB\" = el mismo para todas las pestañas
#   terminal (Linux): [\"kitty\", \"tmux\"] (Kitty + tmux) | [\"tmux\"] | [\"kitty\"] | [] = autodetectar
# [harness.codex] enabled = false | command = [\"codex\"] | home = \"~/.codex\"   (igual para los demás)
#   model / permission_mode: predeterminados de claunch para ese agente, en sesiones nuevas y
#   traspasos (no al reanudar); Ctrl+S en las opciones de una sesión nueva los guarda aquí
# [continuity.harness.claude] enabled = false; warn_percent = 75; prepare_percent = 85
#   handoff_percent = 90; destinations = [\"codex\", \"opencode\"]
#   require_approved_policy = true (obligatorio si enabled = true)
#   Las políticas de continuidad permanecen apagadas hasta habilitarlas explícitamente.
# [language] response_locale = \"es-VE\"; enforce = true; auto_translate = false
#   La instrucción se aplica al arrancar Claude/Pi/Codex CLI y en traspasos manuales;
#   auto_translate usa CLAUNCH_GOOGLE_TRANSLATE_API_KEY del entorno (la clave no se guarda aquí).
# [opt_in] background_auto_approval = false; wake_inactive = false
#   Apagados por defecto; se activan desde el modal Integraciones (I).
#   background_auto_approval permite a lanzadores en segundo plano usar la aprobación
#   automática del arnés; wake_inactive habilita el aviso PTY local (solo Unix).

";

/// `CLAUNCH_CONFIG` permite otra ruta (pruebas, varias configuraciones).
pub fn path() -> PathBuf {
    match std::env::var_os("CLAUNCH_CONFIG") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => paths::config_dir().join("config.toml"),
    }
}

impl Config {
    /// Carga la config. Si el archivo existe pero es inválido, devuelve la
    /// config por defecto y el error: la app no debe sobrescribirlo.
    pub fn load() -> (Config, Option<String>) {
        let p = path();
        match std::fs::read_to_string(&p) {
            Ok(text) => match Config::parse(&text) {
                Ok(c) => (c, None),
                Err(e) => {
                    let msg = format!("{} inválido: {e}", p.display());
                    crate::warn_log!("{msg}");
                    (Config::default(), Some(msg))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(e) => {
                let msg = format!("no se pudo leer {}: {e}", p.display());
                crate::warn_log!("{msg}");
                (Config::default(), Some(msg))
            }
        }
    }

    /// Lo que hace `load` con el texto del archivo: deserializar y normalizar.
    /// Aparte para probarlo sin la ruta real de la config.
    fn parse(text: &str) -> anyhow::Result<Config> {
        let mut c: Config = toml::from_str(text)?;
        c.normalize();
        c.validate_set_leads()?;
        c.validate_continuity()?;
        Ok(c)
    }

    fn validate_continuity(&self) -> anyhow::Result<()> {
        for (h, policy) in &self.continuity.harness {
            policy.validate(*h, self)?;
        }
        Ok(())
    }

    /// Lleva los valores heredados de versiones anteriores a su forma actual,
    /// para que la siguiente vez que se guarde la config ya no se escriban.
    pub fn normalize(&mut self) {
        if self
            .general
            .tab_color
            .trim()
            .eq_ignore_ascii_case(LEGACY_AUTO_TAB_COLOR)
        {
            self.general.tab_color.clear();
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.validate_set_leads()?;
        self.validate_continuity()?;
        let body = toml::to_string_pretty(self)?;
        crate::util::write_atomic(&path(), format!("{HEADER}{body}").as_bytes())
    }

    pub fn validate_set_leads(&self) -> anyhow::Result<()> {
        for set in &self.sets {
            anyhow::ensure!(
                set.entries.iter().filter(|entry| entry.lead).count() <= 1,
                "el set «{}» solo puede tener un principal explícito",
                set.name
            );
        }
        Ok(())
    }

    pub fn scan_roots(&self) -> Vec<PathBuf> {
        self.general
            .scan_roots
            .iter()
            .map(|r| paths::normalize(&paths::expand(r)))
            .collect()
    }

    /// `false` si el usuario apagó el harness con `[harness.x] enabled = false`.
    pub fn harness_enabled(&self, h: Harness) -> bool {
        self.harness.get(&h).is_none_or(|c| c.enabled)
    }

    /// Carpeta de datos del harness: la configurada o la suya por defecto.
    pub fn harness_home(&self, h: Harness) -> PathBuf {
        match self
            .harness
            .get(&h)
            .map(|c| c.home.trim())
            .filter(|d| !d.is_empty())
        {
            Some(dir) => paths::expand(dir),
            None => h.home(),
        }
    }

    /// Comando configurado para el harness (ejecutable y argumentos previos);
    /// vacío si hay que buscarlo en el PATH.
    pub fn harness_command(&self, h: Harness) -> Vec<String> {
        match self.harness.get(&h).filter(|c| !c.command.is_empty()) {
            Some(c) => c.command.clone(),
            None if h == Harness::Claude => self.general.claude_command.clone(),
            None => Vec::new(),
        }
    }

    /// Harness activos con su carpeta de datos.
    pub fn harness_sources(&self) -> Vec<(Harness, PathBuf)> {
        Harness::ALL
            .into_iter()
            .filter(|h| self.harness_enabled(*h))
            .map(|h| (h, self.harness_home(h)))
            .collect()
    }

    /// Modelo y permisos predeterminados de claunch para el agente
    /// (`[harness.<id>]`); un valor vacío cuenta como no escrito. Solo se
    /// aplican a sesiones nuevas y a traspasos: al reanudar, la sesión sigue
    /// con lo suyo (dec §9, Q-3).
    pub fn harness_defaults(&self, h: Harness) -> LaunchOptions {
        let cfg = self.harness.get(&h);
        let pick = |v: Option<&Option<String>>| {
            v.and_then(|s| s.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        LaunchOptions {
            model: pick(cfg.map(|c| &c.model)),
            permission_mode: pick(cfg.map(|c| &c.permission_mode)),
            ..LaunchOptions::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_sets() {
        let mut c = Config::default();
        c.sets.push(SessionSet {
            name: "Mi proyecto".into(),
            layout: SetLayout::Panes,
            window: SetWindow::New,
            pane_arrangement: PaneArrangement::MainLeft,
            pane_main_size: 65,
            entries: vec![
                SetEntry {
                    repo: r"c:\r\app".into(),
                    cwd: None,
                    branch: None,
                    session: SessionRef::Latest,
                    lead: false,
                    harness: Harness::Claude,
                    title: Some("App".into()),
                    tab_color: None,
                    options: LaunchOptions {
                        model: Some("opus".into()),
                        ..Default::default()
                    },
                },
                SetEntry {
                    repo: r"c:\r\vm".into(),
                    cwd: Some(r"c:\r\vm\infra".into()),
                    branch: Some("release".into()),
                    session: SessionRef::Id("0f6c2b1e-5d4a-4c3b-9a8e-7d6f5e4c3b2a".into()),
                    lead: true,
                    harness: Harness::Codex,
                    title: None,
                    tab_color: Some("#7FB77E".into()),
                    options: LaunchOptions {
                        fork: true,
                        shell: Some(Shell::Powershell),
                        ..Default::default()
                    },
                },
            ],
        });
        let text = format!("{HEADER}{}", toml::to_string_pretty(&c).unwrap());
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
        assert!(text.contains("session = \"latest\""));
        // El harness solo se escribe si no es Claude.
        assert_eq!(text.matches("\nharness = ").count(), 1, "{text}");
        assert!(text.contains("harness = \"codex\""));
    }

    #[test]
    fn harness_tables_roundtrip_and_resolve() {
        let text = r#"
[general]
default_harness = "pi"
claude_command = ["claude-beta"]

[harness.codex]
command = ["npx", "codex"]
home = "~/codex-datos"

[harness.opencode]
enabled = false
"#;
        let c: Config = toml::from_str(text).unwrap();
        assert_eq!(c.general.default_harness, Some(Harness::Pi));
        assert_eq!(c.harness_command(Harness::Codex), ["npx", "codex"]);
        assert_eq!(
            c.harness_home(Harness::Codex),
            paths::home().join("codex-datos")
        );
        assert!(!c.harness_enabled(Harness::Opencode));
        assert!(c.harness_enabled(Harness::Antigravity));
        // `claude_command` sigue valiendo si no hay `[harness.claude] command`.
        assert_eq!(c.harness_command(Harness::Claude), ["claude-beta"]);
        assert!(c.harness_command(Harness::Pi).is_empty());
        assert!(
            !c.harness_sources()
                .iter()
                .any(|(h, _)| *h == Harness::Opencode)
        );
        assert_eq!(c.harness_sources().len(), Harness::ALL.len() - 1);

        let again: Config =
            toml::from_str(&format!("{HEADER}{}", toml::to_string_pretty(&c).unwrap())).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn old_config_without_harness_still_loads() {
        let text = "[[set]]\nname = \"x\"\n[[set.entry]]\nrepo = 'c:\\r\\app'\nsession = \"new\"\nmodel = \"opus\"\n";
        let c: Config = toml::from_str(text).unwrap();
        // Una entrada sin agente sigue siendo de Claude (no cambia de significado)…
        assert_eq!(c.sets[0].entries[0].harness, Harness::Claude);
        // …pero sin `default_harness` la «Nueva sesión» es la del primero instalado.
        assert_eq!(c.general.default_harness, None);
        assert!(c.harness.is_empty());
        // Sin tablas de harness, la config guardada no gana secciones nuevas.
        assert!(!toml::to_string_pretty(&c).unwrap().contains("[harness"));
    }

    #[test]
    fn default_harness_is_only_written_when_chosen() {
        let fresh = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(!fresh.contains("default_harness"), "{fresh}");
        // Lo que escribió la 0.4 al guardar se conserva tal cual.
        let c: Config = toml::from_str("[general]\ndefault_harness = \"claude\"\n").unwrap();
        assert_eq!(c.general.default_harness, Some(Harness::Claude));
        assert!(
            toml::to_string_pretty(&c)
                .unwrap()
                .contains("default_harness = \"claude\"")
        );
    }

    #[test]
    fn legacy_tab_color_means_automatic_and_is_not_written_again() {
        assert_eq!(Config::default().general.tab_color, "");
        // Por `parse`, el camino de `Config::load`: si dejara de normalizar, esto fallaría.
        for legacy in ["#D97757", "#d97757", " #D97757 "] {
            let c = Config::parse(&format!("[general]\ntab_color = \"{legacy}\"\n")).unwrap();
            assert_eq!(c.general.tab_color, "", "{legacy}");
            assert!(
                toml::to_string_pretty(&c)
                    .unwrap()
                    .contains("tab_color = \"\"")
            );
        }
        // Un color propio no se toca.
        let c = Config::parse("[general]\ntab_color = \"#123456\"\n").unwrap();
        assert_eq!(c.general.tab_color, "#123456");
        assert!(Config::parse("[general]\ntab_color = 3\n").is_err());
    }

    #[test]
    fn partial_config_uses_defaults() {
        let c: Config = toml::from_str("[general]\nscan_depth = 2\n").unwrap();
        assert_eq!(c.general.scan_depth, 2);
        assert!(c.general.keep_shell_open);
        assert!(c.sets.is_empty());
    }

    #[test]
    fn spinner_key_is_lenient_and_roundtrips() {
        // Sin la clave (configs de la 0.4): el de por defecto.
        assert_eq!(Config::default().general.spinner, SpinnerStyle::Cuadrante);
        for (text, style) in [
            ("braille", SpinnerStyle::Braille),
            ("Pulso", SpinnerStyle::Pulso),
            ("clásico", SpinnerStyle::Clasico),
        ] {
            let c: Config = toml::from_str(&format!("[general]\nspinner = \"{text}\"\n")).unwrap();
            assert_eq!(c.general.spinner, style, "{text}");
            let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
            assert_eq!(back.general.spinner, style);
        }
        // Un valor desconocido no invalida la config.
        let c: Config =
            toml::from_str("[general]\nspinner = \"estrellitas\"\nscan_depth = 3\n").unwrap();
        assert_eq!(
            (c.general.spinner, c.general.scan_depth),
            (SpinnerStyle::Cuadrante, 3)
        );
        assert!(
            toml::to_string_pretty(&Config::default())
                .unwrap()
                .contains("spinner = \"cuadrante\"")
        );
    }

    #[test]
    fn harness_defaults_are_optional_and_not_written_when_empty() {
        let text = "[harness.codex]\nmodel = \"gpt-5.6\"\npermission_mode = \"auto\"\n\n[harness.pi]\nmodel = \"  \"\n";
        let c: Config = toml::from_str(text).unwrap();
        let codex = c.harness_defaults(Harness::Codex);
        assert_eq!(
            (codex.model.as_deref(), codex.permission_mode.as_deref()),
            (Some("gpt-5.6"), Some("auto"))
        );
        // En blanco o sin tabla: sin predeterminado.
        assert_eq!(c.harness_defaults(Harness::Pi), LaunchOptions::default());
        assert_eq!(
            c.harness_defaults(Harness::Claude),
            LaunchOptions::default()
        );
        // Sin valores no se escriben las claves.
        let empty = toml::to_string_pretty(&Config {
            harness: [(Harness::Opencode, HarnessCfg::default())].into(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            !empty.contains("model") && !empty.contains("permission_mode"),
            "{empty}"
        );
        let again: Config =
            toml::from_str(&format!("{HEADER}{}", toml::to_string_pretty(&c).unwrap())).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn opt_in_flags_default_off_and_roundtrip() {
        let def = Config::default();
        assert_eq!(def.opt_in, OptInConfig::default());
        assert!(!def.opt_in.background_auto_approval && !def.opt_in.wake_inactive);
        let fresh = toml::to_string_pretty(&def).unwrap();
        assert!(!fresh.contains("[opt_in]"), "{fresh}");

        let parsed =
            Config::parse("[opt_in]\nbackground_auto_approval = true\nwake_inactive = true\n")
                .unwrap();
        assert!(parsed.opt_in.background_auto_approval && parsed.opt_in.wake_inactive);
        let body = toml::to_string_pretty(&parsed).unwrap();
        assert!(
            body.contains("[opt_in]")
                && body.contains("background_auto_approval = true")
                && body.contains("wake_inactive = true"),
            "{body}"
        );
        let again = Config::parse(&body).unwrap();
        assert_eq!(again.opt_in, parsed.opt_in);

        // Solo se escribe la clave activada; el resto sigue apagado.
        let one = Config::parse("[opt_in]\nwake_inactive = true\n").unwrap();
        assert!(!one.opt_in.background_auto_approval && one.opt_in.wake_inactive);
        let one_body = toml::to_string_pretty(&one).unwrap();
        assert!(one_body.contains("wake_inactive = true"), "{one_body}");
        assert!(!one_body.contains("background_auto_approval"), "{one_body}");
        let off = Config::parse("[opt_in]\nbackground_auto_approval = false\n").unwrap();
        assert!(!off.opt_in.background_auto_approval);
        assert!(!toml::to_string_pretty(&off).unwrap().contains("[opt_in]"));
    }

    #[test]
    fn language_defaults_and_instruction_are_opt_in() {
        let def = Config::default();
        assert_eq!(def.language, LanguageConfig::default());
        assert!(!def.language.enforce && !def.language.auto_translate);
        assert!(def.language.provider.is_none());
        assert_eq!(def.language.instruction(), None);

        let no_enforce = LanguageConfig {
            response_locale: "es-VE".into(),
            ..Default::default()
        };
        assert_eq!(no_enforce.instruction(), None);

        let enforce = LanguageConfig {
            response_locale: " es-VE ".into(),
            enforce: true,
            ..Default::default()
        };
        let instruction = enforce.instruction().unwrap();
        assert!(
            instruction.contains("es-VE")
                && instruction.contains("Responde exclusivamente")
                && instruction.contains("No cambies de idioma")
                && instruction.contains("sin traducir el código"),
            "{instruction}"
        );
        let blank = LanguageConfig {
            response_locale: "  ".into(),
            enforce: true,
            ..Default::default()
        };
        assert_eq!(blank.instruction(), None);

        // La sección no se escribe si no hay preferencia; la clave nunca vive aquí.
        let fresh = toml::to_string_pretty(&def).unwrap();
        assert!(!fresh.contains("[language]") && !fresh.contains("GOOGLE_TRANSLATE"));
        let configured = Config {
            language: LanguageConfig {
                response_locale: "es-VE".into(),
                enforce: true,
                auto_translate: true,
                provider: Some("google".into()),
            },
            ..Default::default()
        };
        let body = toml::to_string_pretty(&configured).unwrap();
        assert!(
            body.contains("[language]")
                && body.contains("response_locale = \"es-VE\"")
                && body.contains("auto_translate = true"),
            "{body}"
        );
        let again = Config::parse(&body).unwrap();
        assert_eq!(again.language, configured.language);
        // Una config escrita a mano sin auto_translate sigue con la traducción apagada.
        let parsed =
            Config::parse("[language]\nresponse_locale = \"es-VE\"\nenforce = true\n").unwrap();
        assert!(!parsed.language.auto_translate && parsed.language.provider.is_none());
    }

    #[test]
    fn continuity_defaults_are_disabled_and_not_written() {
        let def = ContinuityPolicy::default();
        assert!(!def.enabled);
        assert_eq!(
            (def.warn_percent, def.prepare_percent, def.handoff_percent),
            (75, 85, 90)
        );
        assert_eq!(def.window_selection, ContinuityWindow::MostPressedActive);
        assert!(def.destinations.is_empty());
        assert_eq!(def.max_metric_age_seconds, 120);
        assert_eq!(def.destination_max_used_percent, 70);
        assert_eq!((def.cooldown_seconds, def.max_hops_per_task), (300, 2));
        assert!(def.require_approved_policy);

        let cfg = Config::default();
        assert!(cfg.continuity.harness.is_empty());
        assert_eq!(cfg.continuity.policy(Harness::Claude), None);
        let fresh = toml::to_string_pretty(&cfg).unwrap();
        assert!(!fresh.contains("[continuity"), "{fresh}");

        let disabled = Config::parse("[continuity.harness.claude]\nenabled = false\n").unwrap();
        assert!(disabled.continuity.policy(Harness::Claude).is_none());
        // Una política apagada puede tener umbrales y require_approved_policy=false.
        let off = Config::parse(
            "[continuity.harness.claude]\nenabled = false\nwarn_percent = 70\nrequire_approved_policy = false\n",
        )
        .unwrap();
        assert_eq!(off.continuity.harness[&Harness::Claude].warn_percent, 70);
        assert!(off.continuity.policy(Harness::Claude).is_none());
    }

    #[test]
    fn continuity_policy_roundtrips_and_preserves_destination_order() {
        let text = r#"
[continuity.harness.claude]
enabled = true
warn_percent = 70
prepare_percent = 80
handoff_percent = 92
window_selection = "weekly"
destinations = ["opencode", "codex"]
max_metric_age_seconds = 90
destination_max_used_percent = 65
cooldown_seconds = 240
max_hops_per_task = 3
require_approved_policy = true
"#;
        let c = Config::parse(text).unwrap();
        let p = c.continuity.policy(Harness::Claude).unwrap();
        assert_eq!(p.window_selection, ContinuityWindow::Weekly);
        assert_eq!(p.destinations, vec![Harness::Opencode, Harness::Codex]);
        assert_eq!(
            (p.warn_percent, p.prepare_percent, p.handoff_percent),
            (70, 80, 92)
        );
        let serialized = toml::to_string_pretty(&c).unwrap();
        assert!(
            serialized.contains("[continuity.harness.claude]"),
            "{serialized}"
        );
        let again = Config::parse(&serialized).unwrap();
        assert_eq!(again.continuity, c.continuity);
        assert_eq!(
            again
                .continuity
                .policy(Harness::Claude)
                .unwrap()
                .destinations,
            vec![Harness::Opencode, Harness::Codex]
        );

        for (raw, expected) in [
            ("most_pressed_active", ContinuityWindow::MostPressedActive),
            ("five_hours", ContinuityWindow::FiveHours),
            ("weekly", ContinuityWindow::Weekly),
            ("monthly", ContinuityWindow::Monthly),
        ] {
            let c = Config::parse(&format!(
                "[continuity.harness.claude]\nenabled = false\nwindow_selection = \"{raw}\"\n"
            ))
            .unwrap();
            assert_eq!(
                c.continuity.harness[&Harness::Claude].window_selection,
                expected
            );
        }
    }

    fn continuity_err(body: &str) -> String {
        Config::parse(&format!("[continuity.harness.claude]\n{body}\n"))
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn continuity_validation_checks_thresholds_and_destinations() {
        // Porcentajes en orden estricto y dentro de 100.
        for body in [
            "warn_percent = 90\nprepare_percent = 85\nhandoff_percent = 95",
            "warn_percent = 85\nprepare_percent = 85\nhandoff_percent = 95",
            "warn_percent = 75\nprepare_percent = 85\nhandoff_percent = 101",
            "warn_percent = 0\nprepare_percent = 0\nhandoff_percent = 90",
        ] {
            let err = continuity_err(body);
            assert!(err.contains("porcentajes de continuidad"), "{body}: {err}");
        }
        assert!(continuity_err("destination_max_used_percent = 101").contains("superar 100"));
        assert!(continuity_err("max_metric_age_seconds = 0").contains("max_metric_age_seconds"));
        assert!(continuity_err("max_hops_per_task = 0").contains("max_hops_per_task"));
        assert!(continuity_err("cooldown_seconds = 0").contains("cooldown_seconds"));

        // Activa: exige destinos, aprobación explícita y no permite Pi como origen.
        let err = continuity_err("enabled = true\nrequire_approved_policy = true");
        assert!(err.contains("al menos un destino"), "{err}");
        let err = continuity_err(
            "enabled = true\nrequire_approved_policy = false\ndestinations = [\"codex\"]",
        );
        assert!(err.contains("aprobación explícita"), "{err}");
        assert!(
            Config::parse(
                "[continuity.harness.claude]\nenabled = true\nrequire_approved_policy = true\ndestinations = [\"codex\"]\n"
            )
            .is_ok()
        );
        let pi = Config::parse(
            "[continuity.harness.pi]\nenabled = true\nrequire_approved_policy = true\ndestinations = [\"codex\"]\n",
        );
        assert!(
            pi.unwrap_err()
                .to_string()
                .contains("Pi todavía no publica")
        );

        // Destinos: ni el origen, ni Pi, ni repetidos, ni arneses desactivados.
        let cases = [
            (
                "enabled = true\nrequire_approved_policy = true\ndestinations = [\"claude\"]",
                "mismo arnés de origen",
            ),
            (
                "enabled = true\nrequire_approved_policy = true\ndestinations = [\"pi\"]",
                "Pi todavía no admite",
            ),
            (
                "enabled = true\nrequire_approved_policy = true\ndestinations = [\"codex\", \"codex\"]",
                "repetido",
            ),
        ];
        for (body, needle) in cases {
            let err = continuity_err(body);
            assert!(err.contains(needle), "{body}: {err}");
        }
        let disabled_dest = Config::parse(
            "[continuity.harness.claude]\nenabled = true\nrequire_approved_policy = true\ndestinations = [\"codex\"]\n\n[harness.codex]\nenabled = false\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            disabled_dest.contains("está deshabilitado"),
            "{disabled_dest}"
        );

        // La misma validación se usa al guardar (no solo al cargar).
        let mut c = Config::default();
        c.continuity.harness.insert(
            Harness::Claude,
            ContinuityPolicy {
                enabled: true,
                destinations: vec![Harness::Codex],
                require_approved_policy: false,
                ..Default::default()
            },
        );
        assert!(c.validate_continuity().is_err());
    }
}
