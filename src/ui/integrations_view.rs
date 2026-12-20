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
            MenuAction::Refresh => "vuelve a leer estado y procesos",
            MenuAction::Close => "esc",
        }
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
}

pub struct IntegrationsModal {
    pub view: View,
    pub sel: usize,
    pub url: TextInput,
    pub secret: TextInput,
    pub clients: Vec<(Harness, bool)>,
    pub client_sel: usize,
    pub status: AgentIntercomStatus,
    pub note: Option<String>,
    pub error: Option<String>,
}

impl IntegrationsModal {
    pub fn new() -> Self {
        let status = integrations::agent_intercom_status();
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
            note: None,
            error: None,
        }
    }

    pub fn refresh(&mut self) {
        let installed = self.status.installed_clients.clone();
        let previous: Vec<(Harness, bool)> = self.clients.clone();
        self.status = integrations::agent_intercom_status();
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
        actions.push(MenuAction::Refresh);
        actions.push(MenuAction::Close);
        actions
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
            ("⏎", "elegir"),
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
    lines
}

pub fn draw_modal(f: &mut Frame, area: Rect, m: &IntegrationsModal) -> Rect {
    let (title, subtitle, body_h) = match &m.view {
        View::Menu => (
            " Integraciones opt-in ",
            "Nada se activa solo: todo lo opt-in se confirma aquí.",
            20,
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
                let mut spans = vec![
                    Span::styled(if on { "▶ " } else { "  " }, bold(ACCENT)),
                    Span::styled(
                        action.label().to_string(),
                        if on { bold(TEXT) } else { dim() },
                    ),
                ];
                if on {
                    let room = w.saturating_sub(2 + util::width(action.label()) + 3);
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
