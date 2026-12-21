//! Modal «Integraciones»: todo lo opt-in de claunch en un solo lugar.
//!
//! Nada de aquí se ejecuta al arrancar ni al abrir un set: cada acción se
//! confirma en este modal y las que tocan archivos de agentes muestran primero
//! qué van a cambiar.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::config::{Config, ContinuityConfig, LanguageConfig, OptInConfig};
use crate::harness::Harness;
use crate::integrations::{self, AgentIntercomStatus};
use crate::ui::theme::{
    ACCENT, ACCENT_SOFT, AMBER, BG, GREEN, RED, SURFACE_HI, TEXT, TEXT_DIM, accent, bold, dim,
    faint,
};
use crate::ui::widgets::{self, TextInput};
use crate::util;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    ConnectExisting,
    CloneRepo,
    StartLocal,
    StopLocal,
    InstallClients,
    RevertClients,
    ForgetConnection,
    Language,
    Continuity,
    BackgroundApproval,
    WakeInactive,
    Refresh,
    Close,
}

impl MenuAction {
    pub fn label(self) -> &'static str {
        match self {
            MenuAction::ConnectExisting => "Conectar a un hub existente…",
            MenuAction::CloneRepo => "Clonar Agent Intercom (requiere git y red)…",
            MenuAction::StartLocal => "Iniciar hub local…",
            MenuAction::StopLocal => "Detener hub local",
            MenuAction::InstallClients => "Instalar en agentes…",
            MenuAction::RevertClients => "Revertir instalación en agentes",
            MenuAction::ForgetConnection => "Olvidar conexión guardada",
            MenuAction::Language => "Idioma y traducción…",
            MenuAction::Continuity => "Ver continuidad (config.toml)…",
            MenuAction::BackgroundApproval => {
                "Aprobación automática de subagentes en segundo plano"
            }
            MenuAction::WakeInactive => "Aviso en el prompt a agentes inactivos (wake)",
            MenuAction::Refresh => "Actualizar estado",
            MenuAction::Close => "Cerrar",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            MenuAction::ConnectExisting => "URL + invitación o clave de un hub ya desplegado",
            MenuAction::CloneRepo => "descarga agent-intercom-hub en los datos de claunch",
            MenuAction::StartLocal => "Node ≥ 24; base SQLite y proceso en segundo plano",
            MenuAction::StopLocal => "detiene solo el proceso del hub local",
            MenuAction::InstallClients => {
                "MODIFICA configs de agentes (MCP, hooks, skill) con copia"
            }
            MenuAction::RevertClients => "restaura los archivos de antes de instalar",
            MenuAction::ForgetConnection => "borra URL y clave guardadas por claunch",
            MenuAction::Language => "abre el mismo modal que L; traducción opt-in apagada",
            MenuAction::Continuity => "políticas opt-in en config.toml; apagadas por defecto",
            MenuAction::BackgroundApproval => {
                "opt-in apagado por defecto; solo lanzadores en segundo plano compatibles"
            }
            MenuAction::WakeInactive => "opt-in apagado por defecto; aviso PTY local solo en Unix",
            MenuAction::Refresh => "vuelve a leer estado y procesos",
            MenuAction::Close => "esc",
        }
    }

    pub fn is_toggle(self) -> bool {
        matches!(
            self,
            MenuAction::BackgroundApproval | MenuAction::WakeInactive
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingAction {
    CloneRepo,
    StartLocal,
    StopLocal,
    RevertClients,
    ForgetConnection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Menu,
    Url,
    Secret,
    SelectClients,
    Confirm(PendingAction),
    Continuity,
}

pub struct IntegrationsModal {
    pub view: View,
    pub sel: usize,
    pub url: TextInput,
    pub secret: TextInput,
    pub clients: Vec<(Harness, bool)>,
    pub client_sel: usize,
    pub status: AgentIntercomStatus,
    pub language: LanguageConfig,
    pub continuity: ContinuityConfig,
    pub opt_in: OptInConfig,
    pub translate_key_present: bool,
    pub note: Option<String>,
    pub error: Option<String>,
}

impl IntegrationsModal {
    pub fn new(cfg: &Config) -> Self {
        Self::from_status(cfg, integrations::agent_intercom_status())
    }

    pub fn from_status(cfg: &Config, status: AgentIntercomStatus) -> Self {
        let installed = &status.installed_clients;
        let clients = Harness::ALL
            .into_iter()
            .filter(|h| status.available_clients.contains(h))
            .map(|h| (h, installed.iter().any(|c| c == h.id())))
            .collect();
        let url = status.hub_url.clone().unwrap_or_default();
        IntegrationsModal {
            view: View::Menu,
            sel: 0,
            url: TextInput::new(&url),
            secret: TextInput::new(""),
            clients,
            client_sel: 0,
            status,
            language: cfg.language.clone(),
            continuity: cfg.continuity.clone(),
            opt_in: cfg.opt_in.clone(),
            translate_key_present: crate::language::api_key_present(),
            note: None,
            error: None,
        }
    }

    pub fn refresh(&mut self, cfg: &Config) {
        let installed = self.status.installed_clients.clone();
        let previous: Vec<(Harness, bool)> = self.clients.clone();
        self.status = integrations::agent_intercom_status();
        self.language = cfg.language.clone();
        self.continuity = cfg.continuity.clone();
        self.opt_in = cfg.opt_in.clone();
        self.translate_key_present = crate::language::api_key_present();
        // Conserva lo que el usuario marcó si el agente sigue disponible.
        for (harness, checked) in &mut self.clients {
            if let Some((_, old)) = previous.iter().find(|(h, _)| h == harness) {
                *checked = *old;
            } else {
                *checked = installed.iter().any(|c| c == harness.id());
            }
        }
        if self.clients.is_empty() {
            self.clients = self
                .status
                .available_clients
                .iter()
                .map(|h| (*h, installed.iter().any(|c| c == h.id())))
                .collect();
        }
        self.sel = self.sel.min(self.actions().len().saturating_sub(1));
    }

    pub fn actions(&self) -> Vec<MenuAction> {
        let mut actions = vec![MenuAction::ConnectExisting];
        if !self.status.repo_ready {
            actions.push(MenuAction::CloneRepo);
        }
        if self.status.repo_ready {
            if self.status.local_running {
                actions.push(MenuAction::StopLocal);
            } else {
                actions.push(MenuAction::StartLocal);
            }
        }
        let installed = !self.status.installed_clients.is_empty();
        if self.status.configured && !installed {
            actions.push(MenuAction::InstallClients);
        }
        if installed && self.status.snapshot_available {
            actions.push(MenuAction::RevertClients);
        }
        if self.status.has_hub && !installed {
            actions.push(MenuAction::ForgetConnection);
        }
        actions.push(MenuAction::Language);
        actions.push(MenuAction::Continuity);
        actions.push(MenuAction::BackgroundApproval);
        actions.push(MenuAction::WakeInactive);
        actions.push(MenuAction::Refresh);
        actions.push(MenuAction::Close);
        actions
    }

    /// Estado marcado (`[x]`/`[ ]`) de cada fila que es un interruptor opt-in.
    pub fn toggle_checked(&self, action: MenuAction) -> Option<bool> {
        match action {
            MenuAction::BackgroundApproval => Some(self.opt_in.background_auto_approval),
            MenuAction::WakeInactive => Some(self.opt_in.wake_inactive),
            _ => None,
        }
    }

    pub fn selected_action(&self) -> Option<MenuAction> {
        self.actions().get(self.sel).copied()
    }

    pub fn step(&mut self, delta: isize) {
        let len = if self.view == View::SelectClients {
            self.clients.len()
        } else {
            self.actions().len()
        };
        if len == 0 {
            return;
        }
        if self.view == View::SelectClients {
            self.client_sel = (self.client_sel as isize + delta).rem_euclid(len as isize) as usize;
        } else {
            self.sel = (self.sel as isize + delta).rem_euclid(len as isize) as usize;
        }
    }

    fn warning(&self, action: PendingAction) -> (String, String) {
        match action {
            PendingAction::CloneRepo => (
                "¿Clonar Agent Intercom?".into(),
                format!(
                    "Se ejecutará git clone de {} en {}. Requiere git y conexión; no toca la configuración de ningún agente.",
                    integrations::AGENT_INTERCOM_REPO_URL,
                    self.status.repo_path.display()
                ),
            ),
            PendingAction::StartLocal => (
                "¿Iniciar el hub local de Agent Intercom?".into(),
                "Se lanzará un proceso Node en segundo plano, con base SQLite y log en la carpeta de datos de claunch, y se creará una clave local. No modifica configuraciones de agentes.".into(),
            ),
            PendingAction::StopLocal => (
                "¿Detener el hub local?".into(),
                "Se terminará el proceso del hub local. Si instalaste clientes apuntando a este hub, dejarán de conectar hasta reiniciarlo.".into(),
            ),
            PendingAction::RevertClients => (
                "¿Revertir Agent Intercom en los agentes?".into(),
                format!(
                    "Se restaurarán exactamente los archivos que existían antes de instalar en: {}. También se eliminarán los archivos creados por el instalador.",
                    if self.status.installed_clients.is_empty() {
                        "los agentes".into()
                    } else {
                        self.status.installed_clients.join(", ")
                    }
                ),
            ),
            PendingAction::ForgetConnection => (
                "¿Olvidar la conexión de Agent Intercom?".into(),
                "claunch borrará la URL y la clave guardadas en su carpeta privada. No toca configuraciones de agentes ni detiene el hub local.".into(),
            ),
        }
    }
}

pub fn hints(m: &IntegrationsModal) -> Vec<(&'static str, &'static str)> {
    match &m.view {
        View::Menu => vec![
            ("↑↓", "mover"),
            ("⏎/espacio", "elegir/alternar"),
            ("r", "actualizar"),
            ("esc", "cerrar"),
        ],
        View::Url | View::Secret => vec![("⏎", "continuar"), ("esc", "volver")],
        View::SelectClients => vec![
            ("espacio", "marcar"),
            ("a", "todos/ninguno"),
            ("⏎", "instalar"),
            ("esc", "volver"),
        ],
        View::Confirm(_) => vec![("s", "sí"), ("n", "no"), ("esc", "cancelar")],
        View::Continuity => vec![("r", "actualizar"), ("esc", "volver")],
    }
}

/// Estado legible de idioma/traducción sin exponer jamás el valor de la clave.
pub fn language_status_text(language: &LanguageConfig, key_present: bool) -> String {
    let locale = language.response_locale.trim();
    if locale.is_empty() && !language.enforce && !language.auto_translate {
        return "sin configurar · pulsa L para ajustar".into();
    }
    let mut parts = vec![if locale.is_empty() {
        "sin locale".to_string()
    } else {
        locale.to_string()
    }];
    parts.push(if language.enforce {
        "exigir: sí".into()
    } else {
        "exigir: no".into()
    });
    if language.auto_translate {
        let provider = language
            .provider
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or("google");
        parts.push(format!(
            "traducir: sí ({provider}) · clave {}",
            if key_present { "presente" } else { "ausente" }
        ));
    } else {
        parts.push("traducir: no".into());
    }
    parts.join(" · ")
}

/// Resumen de los opt-in de seguridad; siempre deja claro que están apagados
/// por defecto hasta que el usuario los activa.
#[allow(dead_code)]
pub fn opt_in_status_text(opt_in: &OptInConfig) -> String {
    let state = |on: bool| {
        if on {
            "activado"
        } else {
            "apagado por defecto"
        }
    };
    format!(
        "aprobación auto: {} · wake: {}",
        state(opt_in.background_auto_approval),
        state(opt_in.wake_inactive)
    )
}

/// Resumen de políticas de continuidad: siempre indica que viven en config.toml.
pub fn continuity_status_text(continuity: &ContinuityConfig) -> String {
    let configured = continuity.harness.len();
    let enabled = continuity.harness.values().filter(|p| p.enabled).count();
    if configured == 0 {
        "apagada por defecto · políticas en config.toml".into()
    } else if enabled == 0 {
        format!("{configured} configurada(s), 0 activas · apagadas por defecto · config.toml")
    } else {
        format!("{enabled} activa(s) de {configured} · config.toml")
    }
}

fn mask_spans(input: &TextInput, focused: bool, width: usize) -> Vec<Span<'static>> {
    if input.value.is_empty() {
        return vec![Span::styled(
            "invitación (/join#aii_…) o clave aik_…".to_string(),
            Style::new().fg(TEXT_DIM).add_modifier(Modifier::ITALIC),
        )];
    }
    let visible: String = "•".repeat(input.value.chars().count().min(width.saturating_sub(2)));
    let cursor = if focused { "▌" } else { "" };
    vec![
        Span::styled(visible, bold(TEXT)),
        Span::styled(cursor.to_string(), Style::new().fg(ACCENT)),
    ]
}

fn status_lines(m: &IntegrationsModal, width: usize) -> Vec<Line<'static>> {
    let s = &m.status;
    let mut lines = Vec::new();
    let hub = if s.configured {
        format!(
            "conectado a {}",
            s.hub_url.as_deref().unwrap_or("(sin URL)")
        )
    } else {
        "sin conectar".into()
    };
    lines.push(Line::from(vec![
        Span::styled("Agent Intercom  ", bold(TEXT)),
        Span::styled(
            util::truncate(&hub, width.saturating_sub(16)),
            Style::new().fg(if s.configured { GREEN } else { TEXT_DIM }),
        ),
    ]));
    let local = if s.local_running {
        format!("activo en http://127.0.0.1:{}", s.local_port.unwrap_or(0))
    } else if s.repo_ready {
        "detenido (repo listo)".into()
    } else {
        "repo sin clonar".into()
    };
    lines.push(Line::from(vec![
        Span::styled("Hub local       ", bold(TEXT)),
        Span::styled(
            util::truncate(&local, width.saturating_sub(16)),
            Style::new().fg(if s.local_running { GREEN } else { TEXT_DIM }),
        ),
    ]));
    let node = match &s.node_version {
        Some(v) if s.node_ok => format!("{v} (OK)"),
        Some(v) => format!("{v} (requiere Node ≥ 24)"),
        None => "no encontrado (requiere Node ≥ 24)".into(),
    };
    lines.push(Line::from(vec![
        Span::styled("Node.js         ", bold(TEXT)),
        Span::styled(
            util::truncate(&node, width.saturating_sub(16)),
            Style::new().fg(if s.node_ok { TEXT_DIM } else { AMBER }),
        ),
    ]));
    let clients = if s.installed_clients.is_empty() {
        "ninguno".into()
    } else {
        format!(
            "{} (instantánea: {})",
            s.installed_clients.join(", "),
            if s.snapshot_available {
                "sí"
            } else {
                "no encontrada"
            }
        )
    };
    lines.push(Line::from(vec![
        Span::styled("Agentes         ", bold(TEXT)),
        Span::styled(
            util::truncate(&clients, width.saturating_sub(16)),
            Style::new().fg(if s.installed_clients.is_empty() {
                TEXT_DIM
            } else {
                ACCENT_SOFT
            }),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Repo            ", bold(TEXT)),
        Span::styled(
            util::truncate(&s.repo_path.to_string_lossy(), width.saturating_sub(16)),
            Style::new().fg(if s.repo_ready { TEXT_DIM } else { AMBER }),
        ),
    ]));
    let language_configured = !m.language.response_locale.trim().is_empty()
        || m.language.enforce
        || m.language.auto_translate;
    lines.push(Line::from(vec![
        Span::styled("Idioma          ", bold(TEXT)),
        Span::styled(
            util::truncate(
                &language_status_text(&m.language, m.translate_key_present),
                width.saturating_sub(16),
            ),
            Style::new().fg(if language_configured {
                ACCENT_SOFT
            } else {
                TEXT_DIM
            }),
        ),
    ]));
    let active_policies = m
        .continuity
        .harness
        .values()
        .filter(|policy| policy.enabled)
        .count();
    lines.push(Line::from(vec![
        Span::styled("Continuidad     ", bold(TEXT)),
        Span::styled(
            util::truncate(
                &continuity_status_text(&m.continuity),
                width.saturating_sub(16),
            ),
            Style::new().fg(if active_policies > 0 {
                ACCENT_SOFT
            } else {
                TEXT_DIM
            }),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Aprobación auto ", bold(TEXT)),
        Span::styled(
            util::truncate(
                if m.opt_in.background_auto_approval {
                    "activada (opt-in)"
                } else {
                    "apagada por defecto"
                },
                width.saturating_sub(16),
            ),
            Style::new().fg(if m.opt_in.background_auto_approval {
                ACCENT_SOFT
            } else {
                TEXT_DIM
            }),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Aviso wake      ", bold(TEXT)),
        Span::styled(
            util::truncate(
                if m.opt_in.wake_inactive {
                    "activado (opt-in, Unix)"
                } else {
                    "apagado por defecto"
                },
                width.saturating_sub(16),
            ),
            Style::new().fg(if m.opt_in.wake_inactive {
                ACCENT_SOFT
            } else {
                TEXT_DIM
            }),
        ),
    ]));
    lines
}

pub fn draw_modal(f: &mut Frame, area: Rect, m: &IntegrationsModal) -> Rect {
    let (title, subtitle, body_h) = match &m.view {
        View::Menu => (
            " Integraciones opt-in ",
            "Nada se activa solo: todo lo opt-in se confirma aquí.",
            34,
        ),
        View::Url => (
            " Agent Intercom · hub existente (1/2) ",
            "URL base del hub (https://intercom.example.com).",
            11,
        ),
        View::Secret => (
            " Agent Intercom · hub existente (2/2) ",
            "Invitación de un solo uso (/join#aii_…) o clave aik_…",
            11,
        ),
        View::SelectClients => (
            " Agent Intercom · instalar en agentes ",
            "Esto SÍ modifica configuraciones de agentes (proyecto aparte Agent Intercom).",
            23,
        ),
        View::Confirm(_) => (
            " Confirmar integración opt-in ",
            "Solo se ejecutará la acción que confirmes.",
            13,
        ),
        View::Continuity => (
            " Continuidad por umbrales (opt-in) ",
            "Políticas en config.toml; apagadas por defecto.",
            21,
        ),
    };
    let h = body_h + 4;
    let rect = widgets::centered(area, 80, h);
    let color = match m.view {
        View::SelectClients => AMBER,
        _ => ACCENT,
    };
    let title = Line::from(vec![
        Span::styled(" ⚙ ", bold(color)),
        Span::styled(title, bold(TEXT)),
    ]);
    let inner = widgets::modal_frame(f, rect, title, color);
    let w = inner.width as usize;
    let mut lines = vec![
        Line::from(Span::styled(util::truncate(subtitle, w), faint())),
        Line::raw(""),
    ];

    match &m.view {
        View::Menu => {
            lines.extend(status_lines(m, w));
            lines.push(Line::raw(""));
            let actions = m.actions();
            for (i, action) in actions.iter().enumerate() {
                let on = i == m.sel;
                let label = match m.toggle_checked(*action) {
                    Some(checked) => {
                        format!("{} {}", if checked { "[x]" } else { "[ ]" }, action.label())
                    }
                    None => action.label().to_string(),
                };
                let mut spans = vec![
                    Span::styled(if on { "▶ " } else { "  " }, bold(ACCENT)),
                    Span::styled(label.clone(), if on { bold(TEXT) } else { dim() }),
                ];
                if on {
                    let room = w.saturating_sub(2 + util::width(&label) + 3);
                    if room >= 8 {
                        spans.push(Span::styled(
                            format!("  {}", util::truncate(action.hint(), room)),
                            faint(),
                        ));
                    }
                }
                lines.push(Line::from(spans));
            }
            if let Some(error) = &m.error {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    format!("✗ {}", util::truncate(error, w.saturating_sub(3))),
                    Style::new().fg(RED),
                )));
            }
            if let Some(note) = &m.note {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    format!("✓ {}", util::truncate(note, w.saturating_sub(3))),
                    Style::new().fg(GREEN),
                )));
            }
        }
        View::Url => {
            lines.push(Line::from(Span::styled("URL  ", bold(TEXT))));
            let mut spans = vec![Span::styled("  ", accent())];
            spans.extend(
                m.url
                    .spans(true, "https://intercom.example.com", w.saturating_sub(4)),
            );
            lines.push(Line::from(spans));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "Se guarda solo en la carpeta de datos de claunch.",
                faint(),
            )));
            if let Some(error) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("✗ {}", util::truncate(error, w.saturating_sub(3))),
                    Style::new().fg(RED),
                )));
            }
        }
        View::Secret => {
            lines.push(Line::from(vec![
                Span::styled("Hub  ", bold(TEXT)),
                Span::styled(util::truncate(&m.url.value, w.saturating_sub(7)), dim()),
            ]));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled("Invitación o clave", bold(TEXT))));
            let mut spans = vec![Span::styled("  ", accent())];
            spans.extend(mask_spans(&m.secret, true, w.saturating_sub(4)));
            lines.push(Line::from(spans));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                util::truncate("La clave no se imprime ni se guarda en config.toml; sí en la carpeta privada de claunch.", w),
                faint(),
            )));
            if let Some(error) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("✗ {}", util::truncate(error, w.saturating_sub(3))),
                    Style::new().fg(RED),
                )));
            }
        }
        View::SelectClients => {
            for warning in [
                "Esto MODIFICA la configuración de tus agentes usando el instalador oficial de Agent Intercom:",
                "  · MCP agent_intercom, hooks, skill, ajustes del cliente, ~/.agentintercom y la variable de usuario AGENT_INTERCOM_KEY (Windows) o perfil de shell (Linux) si eliges Codex/OpenCode.",
                "  · Se omite el alias claude-ic; el instalador deja copias .bak y claunch guarda una instantánea para revertir.",
                "  · Al revertir, claunch restaura exactamente los archivos previos y elimina los creados.",
            ] {
                lines.push(Line::from(Span::styled(
                    util::truncate(warning, w),
                    Style::new().fg(AMBER),
                )));
            }
            lines.push(Line::raw(""));
            if m.clients.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No se detectaron agentes instalados en el PATH.",
                    dim(),
                )));
            } else {
                for (i, (harness, checked)) in m.clients.iter().enumerate() {
                    let on = i == m.client_sel;
                    lines.push(Line::from(vec![
                        Span::styled(if on { "▶ " } else { "  " }, bold(AMBER)),
                        Span::styled(
                            if *checked { "[x] " } else { "[ ] " },
                            if *checked { bold(GREEN) } else { dim() },
                        ),
                        Span::styled(
                            format!("{:<13}", harness.label()),
                            if on { bold(TEXT) } else { dim() },
                        ),
                        Span::styled(harness.id().to_string(), faint()),
                    ]));
                }
            }
            if !m.status.configured {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    "Primero conecta un hub existente o inicia el hub local.",
                    Style::new().fg(AMBER),
                )));
            }
            if let Some(error) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("✗ {}", util::truncate(error, w.saturating_sub(3))),
                    Style::new().fg(RED),
                )));
            }
        }
        View::Confirm(action) => {
            let (question, detail) = m.warning(*action);
            lines.push(Line::from(Span::styled(question, bold(TEXT))));
            lines.push(Line::raw(""));
            for chunk in textwrap(&detail, w) {
                lines.push(Line::from(Span::styled(chunk, dim())));
            }
            lines.push(Line::raw(""));
            if let Some(error) = &m.error {
                lines.push(Line::from(Span::styled(
                    format!("✗ {}", util::truncate(error, w.saturating_sub(3))),
                    Style::new().fg(RED),
                )));
            }
            lines.push(Line::from(vec![
                Span::styled(
                    "  s / ⏎  sí  ",
                    Style::new().fg(BG).bg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw("    "),
                Span::styled("  n / esc  no  ", Style::new().fg(TEXT_DIM).bg(SURFACE_HI)),
            ]));
        }
        View::Continuity => {
            for line in [
                "Esta versión solo avisa al cruzar umbrales; no deriva ni mueve tareas automáticamente.",
                "La transferencia automática de tareas se integrará con Agent Intercom más adelante.",
            ] {
                lines.push(Line::from(Span::styled(util::truncate(line, w), dim())));
            }
            lines.push(Line::raw(""));
            for h in Harness::ALL {
                match m.continuity.harness.get(&h) {
                    Some(policy) => {
                        let state = if policy.enabled { "activa" } else { "apagada" };
                        let state_color = if policy.enabled {
                            ACCENT_SOFT
                        } else {
                            TEXT_DIM
                        };
                        lines.push(Line::from(vec![
                            Span::styled(format!("{:<12}", h.id()), bold(TEXT)),
                            Span::styled(format!("{state:<8}"), Style::new().fg(state_color)),
                            Span::styled(
                                format!(
                                    "{}/{}/{}% · {}",
                                    policy.warn_percent,
                                    policy.prepare_percent,
                                    policy.handoff_percent,
                                    policy.window_selection.label()
                                ),
                                dim(),
                            ),
                        ]));
                        let destinations = if policy.destinations.is_empty() {
                            "ninguno (solo aviso)".to_string()
                        } else {
                            policy
                                .destinations
                                .iter()
                                .map(|d| d.id())
                                .collect::<Vec<_>>()
                                .join(" → ")
                        };
                        lines.push(Line::from(Span::styled(
                            util::truncate(&format!("  destinos: {destinations}"), w),
                            faint(),
                        )));
                    }
                    None => lines.push(Line::from(vec![
                        Span::styled(format!("{:<12}", h.id()), bold(TEXT)),
                        Span::styled("sin política", faint()),
                    ])),
                }
            }
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                util::truncate(
                    "Para activar: [continuity.harness.<id>] enabled = true; require_approved_policy = true; destinations = [\"codex\"]",
                    w,
                ),
                faint(),
            )));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        util::truncate(
            "Todo lo opt-in queda aquí; claunch no toca agentes al arrancar ni al abrir sets.",
            w,
        ),
        faint(),
    )));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    rect
}

fn textwrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(20);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ContinuityPolicy;
    use crate::harness::Harness;

    fn status() -> AgentIntercomStatus {
        AgentIntercomStatus {
            configured: false,
            has_hub: false,
            hub_url: None,
            local_running: false,
            local_port: None,
            repo_ready: false,
            repo_path: std::path::PathBuf::new(),
            node_version: None,
            node_ok: false,
            installed_clients: Vec::new(),
            snapshot_available: false,
            key_present: false,
            available_clients: Vec::new(),
        }
    }

    #[test]
    fn language_status_is_opt_in_and_never_includes_a_key_value() {
        let empty = LanguageConfig::default();
        assert!(language_status_text(&empty, false).contains("sin configurar"));

        let active = LanguageConfig {
            response_locale: "es-VE".into(),
            enforce: true,
            auto_translate: true,
            provider: Some("google".into()),
        };
        let present = language_status_text(&active, true);
        assert!(
            present.contains("es-VE")
                && present.contains("exigir: sí")
                && present.contains("traducir: sí (google)")
                && present.contains("clave presente"),
            "{present}"
        );
        let absent = language_status_text(&active, false);
        assert!(absent.contains("clave ausente"), "{absent}");
        let only_locale = LanguageConfig {
            response_locale: "es-VE".into(),
            ..Default::default()
        };
        let text = language_status_text(&only_locale, true);
        assert!(
            text.contains("exigir: no") && text.contains("traducir: no"),
            "{text}"
        );
    }

    #[test]
    fn continuity_status_keeps_policies_disabled_by_default() {
        let empty = ContinuityConfig::default();
        let text = continuity_status_text(&empty);
        assert!(
            text.contains("apagada por defecto") && text.contains("config.toml"),
            "{text}"
        );

        let mut cfg = Config::default();
        cfg.continuity
            .harness
            .insert(Harness::Claude, ContinuityPolicy::default());
        let text = continuity_status_text(&cfg.continuity);
        assert!(
            text.contains("1 configurada(s), 0 activas") && text.contains("config.toml"),
            "{text}"
        );

        let mut enabled = ContinuityPolicy::default();
        enabled.enabled = true;
        enabled.destinations = vec![Harness::Codex];
        cfg.continuity.harness.insert(Harness::Claude, enabled);
        let text = continuity_status_text(&cfg.continuity);
        assert!(text.contains("1 activa(s) de 1"), "{text}");
    }

    #[test]
    fn menu_exposes_language_and_continuity_actions() {
        let cfg = Config::default();
        let mut modal = IntegrationsModal::from_status(&cfg, status());
        let actions = modal.actions();
        assert!(actions.contains(&MenuAction::Language), "{actions:?}");
        assert!(actions.contains(&MenuAction::Continuity), "{actions:?}");
        assert_eq!(actions.last(), Some(&MenuAction::Close));
        assert_eq!(modal.selected_action(), Some(MenuAction::ConnectExisting));
        modal.step(-1);
        assert_eq!(modal.selected_action(), Some(MenuAction::Close));
        let lines = status_lines(&modal, 70)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lines.contains("Idioma") && lines.contains("Continuidad"),
            "{lines}"
        );
        assert!(lines.contains("config.toml"), "{lines}");
    }

    #[test]
    fn menu_exposes_opt_in_toggles_off_by_default() {
        let cfg = Config::default();
        let modal = IntegrationsModal::from_status(&cfg, status());
        let actions = modal.actions();
        assert!(
            actions.contains(&MenuAction::BackgroundApproval),
            "{actions:?}"
        );
        assert!(actions.contains(&MenuAction::WakeInactive), "{actions:?}");
        assert_eq!(
            modal.toggle_checked(MenuAction::BackgroundApproval),
            Some(false)
        );
        assert_eq!(modal.toggle_checked(MenuAction::WakeInactive), Some(false));
        assert_eq!(modal.toggle_checked(MenuAction::Language), None);
        assert!(MenuAction::BackgroundApproval.is_toggle());
        assert!(MenuAction::WakeInactive.is_toggle());
        let text = opt_in_status_text(&cfg.opt_in);
        assert!(
            text.contains("aprobación auto: apagado por defecto")
                && text.contains("wake: apagado por defecto"),
            "{text}"
        );
        let mut enabled = cfg.clone();
        enabled.opt_in.background_auto_approval = true;
        enabled.opt_in.wake_inactive = true;
        let modal = IntegrationsModal::from_status(&enabled, status());
        assert_eq!(
            modal.toggle_checked(MenuAction::BackgroundApproval),
            Some(true)
        );
        assert_eq!(modal.toggle_checked(MenuAction::WakeInactive), Some(true));
        let lines = status_lines(&modal, 70)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lines.contains("activada (opt-in)") && lines.contains("activado (opt-in, Unix)"),
            "{lines}"
        );
    }
}
