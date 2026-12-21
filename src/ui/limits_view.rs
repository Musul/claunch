//! Límites de uso en la interfaz: la fila compacta de la cabecera (un valor
//! por agente instalado: el más apurado) y el panel de detalle (tecla `u`).

use std::cell::Cell;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::app::{App, Modal, ToastKind};
use super::theme::{self, *};
use super::widgets;
use crate::data::WorkerCmd;
use crate::data::limits::{self, AgentState, AgentUsage, LimitsCmd, Source, Today, Window, fmt};
use crate::harness::Harness;
use crate::util;

const MIN: i64 = 60_000;

static LOADING: AgentState = AgentState::Loading { last: None };
static DISABLED: AgentState = AgentState::Disabled;

/// Estado de un agente: el que aún no llegó del hilo se está consultando.
fn state_of(app: &App, h: Harness) -> &AgentState {
    if !app.cfg.general.show_usage {
        return &DISABLED;
    }
    app.limits.get(&h).unwrap_or(&LOADING)
}

/// Orden de lectura del panel: las fuentes con más detalle quedan al final.
fn panel_harnesses(app: &App) -> Vec<Harness> {
    let mut installed = app.installed();
    installed.sort_by_key(|h| *h == Harness::Opencode);
    installed
}

fn width(v: &[Span<'static>]) -> usize {
    v.iter().map(Span::width).sum()
}

// ---------------------------------------------------------------- cabecera

/// Final de la fila 0 de la cabecera, tras el aviso de bypass y el estado: la
/// versión (los agentes van en la fila 1). Sin agentes, el aviso de que no hay.
pub(super) fn status_tail(app: &App, room: usize) -> Vec<Span<'static>> {
    if app.installed().is_empty() {
        // El aviso no puede perderse por falta de sitio: se acorta hasta caber.
        let texts = [
            "  ⚠ no encuentro ningún agente (claude, codex, opencode, agy, pi)",
            "  ⚠ no encuentro ningún agente",
            "  ⚠ sin agentes",
        ];
        let text = texts
            .into_iter()
            .find(|t| util::width(t) <= room)
            .unwrap_or(texts[2]);
        return vec![Span::styled(text, bold(RED))];
    }
    let version = concat!("  v", env!("CARGO_PKG_VERSION"));
    if util::width(version) <= room {
        vec![Span::styled(version, faint())]
    } else {
        Vec::new()
    }
}

/// Fila 1 con `show_usage = false`: los agentes que se pueden lanzar, cada uno
/// con su color; si no caben, cuántos son; si tampoco, nada.
fn agent_list(installed: &[Harness], room: usize) -> Vec<Span<'static>> {
    let mut full = Vec::new();
    for (i, h) in installed.iter().enumerate() {
        if i > 0 {
            full.push(Span::styled(" · ", Style::new().fg(BORDER)));
        }
        full.push(Span::styled(
            h.tag(),
            Style::new().fg(theme::harness_color(*h)),
        ));
    }
    if width(&full) <= room {
        return full;
    }
    let n = installed.len();
    let short = format!("{n} {}", if n == 1 { "agente" } else { "agentes" });
    if util::width(&short) <= room {
        vec![Span::styled(short, faint())]
    } else {
        Vec::new()
    }
}

/// Lo que la fila dice de un agente.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// La ventana más apurada; `stale`: dato viejo (se atenúa).
    Pct {
        pct: f64,
        stale: bool,
    },
    /// Aviso de límite alcanzado vigente hasta esa hora.
    Limit(i64),
    /// Sin porcentaje: consumo de hoy (Pi siempre; opencode sin Console).
    Today(Today),
    /// Consultando por primera vez.
    Loading,
    NoData,
}

struct Item {
    h: Harness,
    v: Value,
}

fn value(h: Harness, st: &AgentState, now: i64) -> Value {
    let (u, failed, loading) = match st {
        AgentState::Disabled | AgentState::NoData { last: None, .. } => return Value::NoData,
        AgentState::Loading { last: None } => return Value::Loading,
        AgentState::Loading { last: Some(u) } => (u, false, true),
        AgentState::Ready(u) => (u, false, false),
        AgentState::NoData { last: Some(u), .. } => (u, true, false),
    };
    if let Some(t) = u.limit_until.filter(|t| *t > now) {
        return Value::Limit(t);
    }
    if let Some(pct) = limits::most_pressed(u, now) {
        // Codex y agy no se atenúan: su antigüedad va en el panel.
        let stale = match h {
            Harness::Claude => failed || now - u.fetched_ms > 3 * MIN,
            Harness::Opencode => now - u.observed_ms > 15 * MIN,
            _ => false,
        };
        return Value::Pct { pct, stale };
    }
    match &u.today {
        Some(t) => Value::Today(t.clone()),
        None if loading => Value::Loading,
        None => Value::NoData,
    }
}

/// Cuánto aprieta el agente, para ocultar primero a los que menos.
fn pressure(v: &Value) -> f64 {
    match v {
        Value::Limit(_) => f64::INFINITY,
        Value::Pct { pct, .. } => *pct,
        Value::Today(_) => -1.0,
        Value::Loading => -2.0,
        Value::NoData => -3.0,
    }
}

/// Verde < 60 %, ámbar < 85 %, rojo desde 85 %.
fn pct_color(pct: f64) -> ratatui::style::Color {
    if pct >= 85.0 {
        RED
    } else if pct >= 60.0 {
        AMBER
    } else {
        GREEN
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hint {
    Full,
    Short,
    None,
}

/// Una forma de la fila, de la más completa a la más corta.
#[derive(Clone, Copy)]
struct Step {
    sep: &'static str,
    /// Cifras del consumo: 3 = sin caché · total · coste; 2 = sin coste; 1 = solo sin caché.
    today: u8,
    /// « hoy» detrás del consumo.
    today_word: bool,
    hint: Hint,
    nodata_short: bool,
    /// «límite» sin la hora (está en el panel).
    limit_short: bool,
}

const fn step(
    sep: &'static str,
    today: u8,
    hint: Hint,
    nodata_short: bool,
    limit_short: bool,
    today_word: bool,
) -> Step {
    Step {
        sep,
        today,
        today_word,
        hint,
        nodata_short,
        limit_short,
    }
}

/// Se usa la primera que cabe; si ninguna, se ocultan agentes. Los dos últimos
/// pasos no están en la tabla del diseño: quitan la hora de «límite» y el
/// «hoy» del consumo para que a 100 columnas quepan siempre los cinco (Q-8).
const STEPS: [Step; 10] = [
    step("  ·  ", 3, Hint::Full, false, false, true),
    step(" · ", 3, Hint::Full, false, false, true),
    step(" · ", 3, Hint::Short, false, false, true),
    step(" · ", 2, Hint::Short, false, false, true),
    step(" · ", 1, Hint::Short, false, false, true),
    step(" · ", 1, Hint::Short, true, false, true),
    // Con un espacio, los colores de los agentes ya los separan.
    step(" ", 1, Hint::Short, true, false, true),
    step(" ", 1, Hint::None, true, false, true),
    step(" ", 1, Hint::None, true, true, true),
    step(" ", 1, Hint::None, true, true, false),
];

/// Desde este ancho de texto (el de una terminal de 100 columnas) no se oculta
/// ningún agente (Q-8): con cinco agentes y cifras de hasta cuatro caracteres,
/// la forma más corta mide como mucho 55.
const ALL_FROM: usize = 56;

fn value_spans(v: &Value, s: &Step) -> Vec<Span<'static>> {
    match v {
        Value::Pct { pct, stale } => {
            let c = pct_color(*pct);
            vec![Span::styled(
                format!("{pct:.0}%"),
                bold(if *stale { theme::lerp(c, BG, 0.45) } else { c }),
            )]
        }
        Value::Limit(t) => vec![Span::styled(
            if s.limit_short {
                "límite".to_string()
            } else {
                format!("límite · {}", fmt::clock(*t))
            },
            bold(RED),
        )],
        Value::Today(t) => {
            let dot = || Span::styled(" · ", faint());
            let mut v = vec![Span::styled(fmt::tokens(t.tokens.fresh()), bold(TEXT))];
            if s.today >= 2 {
                v.push(dot());
                v.push(Span::styled(fmt::tokens(t.tokens.total()), bold(TEXT)));
            }
            if s.today >= 3
                && let Some(c) = t.cost_usd
            {
                v.push(dot());
                v.push(Span::styled(fmt::cost(c), bold(TEXT)));
            }
            if s.today_word {
                v.push(Span::styled(" hoy", faint()));
            }
            v
        }
        Value::Loading => vec![Span::styled("…", faint())],
        Value::NoData => vec![Span::styled(
            if s.nodata_short { "–" } else { "sin datos" },
            faint(),
        )],
    }
}

fn item_spans(it: &Item, s: &Step) -> Vec<Span<'static>> {
    let mut v = vec![
        Span::styled(it.h.tag(), Style::new().fg(theme::harness_color(it.h))),
        Span::raw(" "),
    ];
    v.extend(value_spans(&it.v, s));
    v
}

fn join(items: &[&Item], s: &Step) -> Vec<Span<'static>> {
    let mut v = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            v.push(Span::styled(s.sep, faint()));
        }
        v.extend(item_spans(it, s));
    }
    v
}

/// La fila con todos los agentes en `w` columnas. Si no caben ni en su forma
/// más corta (solo por debajo de 100 columnas), se ocultan primero los «sin
/// datos» y luego los menos apurados; los que quedan van de más a menos
/// apurado y lo oculto se resume en «+N».
fn compact(items: &[Item], w: usize) -> Vec<Span<'static>> {
    let all: Vec<&Item> = items.iter().collect();
    for s in STEPS {
        let mut v = join(&all, &s);
        match s.hint {
            Hint::Full => v.extend([
                Span::raw("     "),
                Span::styled("u", bold(TEXT)),
                Span::styled(" detalle", faint()),
            ]),
            Hint::Short => v.extend([Span::raw("   "), Span::styled("u", bold(TEXT))]),
            Hint::None => {}
        }
        if width(&v) <= w {
            return v;
        }
    }
    if w >= ALL_FROM {
        // Solo con cifras absurdas (más de cuatro caracteres): todos, aunque el último se recorte.
        return widgets::clip(join(&all, &STEPS[STEPS.len() - 1]), w);
    }
    let mut order = all;
    // Estable: a igualdad, el orden de siempre.
    order.sort_by(|a, b| pressure(&b.v).total_cmp(&pressure(&a.v)));
    for limit_short in [false, true] {
        let s = step(" · ", 1, Hint::None, true, limit_short, true);
        for k in (1..order.len()).rev() {
            let mut v = join(&order[..k], &s);
            v.push(Span::styled(format!(" +{}", order.len() - k), faint()));
            if width(&v) <= w {
                return v;
            }
        }
    }
    // Ni uno con su «+N»: el más apurado, recortado.
    order
        .first()
        .map(|it| widgets::clip(item_spans(it, &STEPS[STEPS.len() - 1]), w))
        .unwrap_or_default()
}

/// Fila 1 de la cabecera: los límites de todos los agentes instalados. Con
/// `show_usage = false`, la lista de agentes. `None` sin agentes (la fila de
/// conteos sube).
pub(super) fn row(app: &mut App, w: usize, _ms: u128) -> Option<Vec<Span<'static>>> {
    let installed = app.installed();
    if installed.is_empty() {
        return None;
    }
    if !app.cfg.general.show_usage {
        return Some(agent_list(&installed, w));
    }
    let now = app.now_ms();
    let items: Vec<Item> = installed
        .iter()
        .map(|&h| Item {
            h,
            v: value(h, state_of(app, h), now),
        })
        .collect();
    // El spinner del panel se anima mientras algo se consulta.
    if matches!(app.modal, Some(Modal::Usage(_)))
        && installed.iter().any(|&h| state_of(app, h).is_loading())
    {
        app.needs_tick = true;
    }
    Some(compact(&items, w))
}

// ---------------------------------------------------------------- panel `u`

/// Estado del panel de límites (modal de la tecla `u`).
#[derive(Debug, Default)]
pub struct UsagePanel {
    /// Primera línea visible.
    scroll: usize,
    /// Del último dibujo: el manejador de teclas no conoce el tamaño del panel.
    max_scroll: Cell<usize>,
    page: Cell<usize>,
}

impl App {
    /// Abre el panel de límites (tecla `u`).
    pub(crate) fn open_limits_panel(&mut self) {
        self.open_modal(Modal::Usage(UsagePanel::default()));
    }

    /// Tecla con el panel abierto. El modal llega fuera de `self.modal`: para
    /// seguir abierto hay que volver a ponerlo; si no, se cierra. Su `r` es
    /// suya: no dispara el reescaneo general.
    pub(crate) fn limits_panel_key(&mut self, mut m: UsagePanel, key: KeyEvent) {
        let page = m.page.get().max(1);
        let max = m.max_scroll.get();
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => return,
            KeyCode::Char('r') | KeyCode::F(5) => self.refresh_limits(),
            KeyCode::Up | KeyCode::Char('k') => m.scroll = m.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => m.scroll = (m.scroll + 1).min(max),
            KeyCode::PageUp => m.scroll = m.scroll.saturating_sub(page),
            KeyCode::PageDown => m.scroll = (m.scroll + page).min(max),
            KeyCode::Home | KeyCode::Char('g') => m.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => m.scroll = max,
            _ => {}
        }
        self.modal = Some(Modal::Usage(m));
    }

    /// Con la `r` general, que vuelve a mirar qué agentes hay: el hilo de
    /// límites fijó los suyos al arrancar y así lee también los recién
    /// instalados (si no, se quedarían en «…» para siempre).
    pub(crate) fn limits_follow_installed(&self) {
        if let (true, Some(w), Ok(env)) = (self.cfg.general.show_usage, &self.worker, &self.env) {
            let _ = w.send(WorkerCmd::Limits(LimitsCmd::Installed(
                env.commands.clone(),
            )));
        }
    }

    /// Pide al hilo de límites que vuelva a leer todo, agy incluido (lo único
    /// que lo consulta desde la interfaz).
    fn refresh_limits(&mut self) {
        if !self.cfg.general.show_usage {
            return;
        }
        if self.demo {
            self.toast(ToastKind::Info, "Modo demo: datos de ejemplo");
            return;
        }
        let Some(w) = &self.worker else { return };
        if w.send(WorkerCmd::Limits(LimitsCmd::Refresh { antigravity: true }))
            .is_err()
        {
            self.toast(ToastKind::Error, "el hilo de límites no responde");
        }
    }
}

/// Barra de uso: verde < 60 %, ámbar < 85 %, rojo desde 85 %; llena desde 100 %.
fn usage_bar(pct: f64, width: usize, stale: bool) -> Vec<Span<'static>> {
    let filled = ((pct / 100.0) * width as f64)
        .round()
        .clamp(0.0, width as f64) as usize;
    let filled = if pct > 0.0 { filled.max(1) } else { 0 };
    let color = pct_color(pct);
    let color = if stale {
        theme::lerp(color, BG, 0.45)
    } else {
        color
    };
    vec![
        Span::styled("▰".repeat(filled), Style::new().fg(color)),
        Span::styled("▱".repeat(width - filled), Style::new().fg(BORDER)),
    ]
}

/// Antigüedad y fuente: «hace 1 min», «api.anthropic.com»; «dato de hace 4 meses», «registro local»…
fn source_text(h: Harness, u: Option<&AgentUsage>, now: i64) -> (Option<String>, &'static str) {
    let api = u.is_some_and(|u| u.source == Source::AgentCli);
    let src = match h {
        Harness::Claude => "api.anthropic.com",
        Harness::Opencode if api => "opencode api",
        Harness::Opencode => "base local",
        Harness::Antigravity => "agy -p \"/usage\"",
        _ => "registro local",
    };
    let age = match (h, u) {
        (_, None) | (Harness::Pi, _) => None,
        (Harness::Opencode, _) if !api => None,
        (Harness::Codex, Some(u)) => Some(format!("dato de {}", fmt::ago(u.observed_ms, now))),
        (_, Some(u)) => Some(fmt::ago(u.observed_ms, now)),
    };
    (age, src)
}

/// Desglose del consumo de hoy, partido en líneas de `w` columnas.
fn today_lines(t: &Today, w: usize) -> Vec<Line<'static>> {
    let k = &t.tokens;
    let mut parts = vec![format!("entrada {}", fmt::tokens(k.fresh_in))];
    let reasoning = if k.reasoning > 0 {
        format!(" (razonamiento {})", fmt::tokens(k.reasoning))
    } else {
        String::new()
    };
    parts.push(format!("salida {}{reasoning}", fmt::tokens(k.output)));
    parts.push(format!("caché leída {}", fmt::tokens(k.cache_read)));
    parts.push(format!("escrita {}", fmt::tokens(k.cache_write)));
    if let Some(c) = t.cost_usd {
        parts.push(format!(
            "{}{}",
            fmt::cost(c),
            if t.cost_estimated {
                " (precio de lista)"
            } else {
                ""
            }
        ));
    }
    let mut lines = Vec::new();
    let mut cur = vec![Span::styled("  hoy   ", dim())];
    let mut first = true;
    for p in parts {
        let piece = util::width(&p) + if first { 0 } else { 3 };
        if !first && width(&cur) + piece > w {
            lines.push(Line::from(std::mem::replace(
                &mut cur,
                vec![Span::raw("        ")],
            )));
            first = true;
        }
        if !first {
            cur.push(Span::styled(" · ", faint()));
        }
        cur.push(Span::styled(p, text()));
        first = false;
    }
    lines.push(Line::from(widgets::clip(cur, w)));
    lines
}

/// Avisos y consumo complementario; las cuotas por ventana ya están en la tabla.
fn body(out: &mut Vec<Line<'static>>, u: &AgentUsage, now: i64, w: usize) {
    // Como en el diseño: la explicación («sin sesión en OpenCode Console…») antes del aviso.
    for line in u.budgets.iter().chain(&u.notes) {
        out.push(Line::from(Span::styled(
            format!("  {}", util::truncate(line, w.saturating_sub(2))),
            dim(),
        )));
    }
    let notice = u
        .notice
        .as_ref()
        .filter(|_| u.limit_until.is_none_or(|t| t > now));
    if let Some(n) = notice {
        out.push(Line::from(Span::styled(
            format!("  {}", util::truncate(n, w.saturating_sub(2))),
            bold(RED),
        )));
    }
    if let Some(t) = &u.today {
        out.extend(today_lines(t, w));
    }
    if u.windows.is_empty()
        && u.today.is_none()
        && notice.is_none()
        && u.budgets.is_empty()
        && u.notes.is_empty()
    {
        out.push(Line::from(Span::styled("  sin datos", faint())));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Period {
    FiveHours,
    Week,
    Month,
}

fn period(win: &Window) -> Option<Period> {
    match win.rank {
        0 => Some(Period::FiveHours),
        1 | 2 => Some(Period::Week),
        3 => Some(Period::Month),
        _ => None,
    }
}

fn supports_period(h: Harness, p: Period) -> bool {
    match (h, p) {
        (Harness::Claude | Harness::Codex, Period::FiveHours | Period::Week) => true,
        (Harness::Opencode, _) => true,
        (Harness::Antigravity, Period::Week) => true,
        _ => false,
    }
}

fn period_cell(
    h: Harness,
    st: &AgentState,
    p: Period,
    now: i64,
    width: usize,
) -> Vec<Span<'static>> {
    if st == &AgentState::Disabled {
        return vec![Span::styled(util::truncate("desactivado", width), faint())];
    }
    if !supports_period(h, p) {
        return vec![Span::styled(
            util::truncate("no compatible", width),
            faint(),
        )];
    }
    let Some(u) = st.usage() else {
        let state = match st {
            AgentState::Disabled => "desactivado",
            AgentState::Loading { .. } => "consultando",
            AgentState::NoData { .. } | AgentState::Ready(_) => "sin datos",
        };
        return vec![Span::styled(util::truncate(state, width), faint())];
    };
    let windows: Vec<&Window> = u
        .windows
        .iter()
        .filter(|win| period(win) == Some(p))
        .collect();
    if windows.is_empty() {
        return vec![Span::styled(util::truncate("sin datos", width), faint())];
    }
    let current: Vec<_> = windows
        .iter()
        .copied()
        .filter(|win| win.active && win.resets_ms.is_none_or(|r| r > now))
        .collect();
    let candidates = if current.is_empty() { windows } else { current };
    let Some(win) = candidates
        .into_iter()
        .max_by(|a, b| a.pct.unwrap_or(-1.0).total_cmp(&b.pct.unwrap_or(-1.0)))
    else {
        return vec![Span::styled(util::truncate("sin datos", width), faint())];
    };
    if win.resets_ms.is_some_and(|r| r <= now) {
        return vec![Span::styled(util::truncate("vencido", width), faint())];
    }
    let Some(pct) = win.pct else {
        return vec![Span::styled(util::truncate("sin datos", width), faint())];
    };
    if !win.active {
        return vec![Span::styled(
            util::truncate(&format!("{pct:.0}% · inactivo"), width),
            faint(),
        )];
    }
    let mut spans = Vec::new();
    let bar_width = if width >= 18 {
        4
    } else if width >= 14 {
        2
    } else {
        0
    };
    if bar_width > 0 {
        spans.extend(usage_bar(pct, bar_width, false));
        spans.push(Span::raw(" "));
    }
    let stale = matches!(st, AgentState::NoData { .. });
    spans.push(Span::styled(
        format!("{pct:.0}%"),
        if stale {
            faint()
        } else {
            bold(if win.limited || pct >= 100.0 {
                RED
            } else {
                pct_color(pct)
            })
        },
    ));
    if let Some(reset) = win.resets_ms.filter(|r| *r > now) {
        spans.push(Span::styled(
            format!(" ↻{}", fmt::until(reset, now)),
            faint(),
        ));
    }
    if win.limited || pct >= 100.0 {
        spans.push(Span::styled(" !", bold(RED)));
    }
    widgets::clip(spans, width)
}

fn usage_table(app: &App, w: usize) -> Vec<Line<'static>> {
    let installed = panel_harnesses(app);
    if installed.is_empty() || !app.cfg.general.show_usage {
        return Vec::new();
    }
    let first = (w / 5).clamp(8, 18);
    let cell = w.saturating_sub(first + 9) / 3;
    let widths = [first, cell, cell, cell];
    let labels = ["Arnés / plan", "5 horas", "Semanal", "Mensual"];
    let mut header = Vec::new();
    for (i, (label, width)) in labels.into_iter().zip(widths).enumerate() {
        if i > 0 {
            header.push(Span::raw(" │ "));
        }
        header.push(Span::styled(
            format!("{:<width$}", util::truncate(label, width)),
            bold(if i == 0 { ACCENT } else { TEXT }),
        ));
    }
    let mut out = vec![
        Line::from(header),
        Line::from(Span::styled("─".repeat(w), Style::new().fg(BORDER))),
    ];
    let now = app.now_ms();
    for h in installed {
        let st = state_of(app, h);
        let identity = st
            .usage()
            .and_then(|u| u.plan.as_deref())
            .map(|p| format!("{} · {p}", h.tag()))
            .unwrap_or_else(|| h.tag().to_string());
        let mut spans = vec![Span::styled(
            format!(
                "{:<width$}",
                util::truncate(&identity, widths[0]),
                width = widths[0]
            ),
            bold(theme::harness_color(h)),
        )];
        for (i, p) in [Period::FiveHours, Period::Week, Period::Month]
            .into_iter()
            .enumerate()
        {
            spans.push(Span::raw(" │ "));
            let v = period_cell(h, st, p, now, widths[i + 1]);
            let used = width(&v);
            spans.extend(v);
            if used < widths[i + 1] {
                spans.push(Span::raw(" ".repeat(widths[i + 1] - used)));
            }
        }
        out.push(Line::from(spans));
        if let Some(policy) = app.cfg.continuity.policy(h) {
            let evaluation = crate::continuity::evaluate(Some(policy), st, now);
            let destinations = if policy.destinations.is_empty() {
                "solo aviso".to_string()
            } else {
                policy
                    .destinations
                    .iter()
                    .map(|destination| destination.tag())
                    .collect::<Vec<_>>()
                    .join(" → ")
            };
            let current = evaluation
                .used_percent
                .map(|pct| format!("{pct:.0}%"))
                .unwrap_or_else(|| evaluation.stage.label().to_string());
            let detail = format!(
                "  ↳ continuidad {current} · {} · {}/{}/{}% · destinos {}",
                policy.window_selection.label(),
                policy.warn_percent,
                policy.prepare_percent,
                policy.handoff_percent,
                destinations
            );
            let style = match evaluation.stage {
                crate::continuity::Stage::Warn | crate::continuity::Stage::Prepare => {
                    Style::new().fg(AMBER)
                }
                crate::continuity::Stage::Handoff => Style::new().fg(RED),
                _ => faint(),
            };
            out.push(Line::from(Span::styled(util::truncate(&detail, w), style)));
        }
    }
    out
}

fn agent_block(
    out: &mut Vec<Line<'static>>,
    h: Harness,
    st: &AgentState,
    now: i64,
    w: usize,
    ms: u128,
    email: Option<&str>,
) {
    let u = st.usage();
    let tag = h.tag();
    let pad = (util::width(tag) + 2).max(8);
    let mut left = vec![
        Span::styled(format!("{tag:<pad$}"), bold(theme::harness_color(h))),
        Span::styled(h.label(), bold(TEXT)),
    ];
    if let Some(p) = u.and_then(|u| u.plan.clone()) {
        left.push(Span::styled(format!(" · {p}"), dim()));
    }
    // A la derecha, antigüedad y fuente; si no caben, solo la antigüedad.
    let (age, src) = source_text(h, u, now);
    let rights = [
        age.as_ref()
            .map(|a| format!("{a} · {src}"))
            .unwrap_or_else(|| src.into()),
        age.unwrap_or_default(),
    ];
    let right = rights
        .into_iter()
        .find(|r| width(&left) + util::width(r) < w)
        .unwrap_or_default();
    out.push(widgets::split_line(
        left,
        vec![Span::styled(right, faint())],
        w,
    ));
    let line =
        |text: String, style: Style| Line::from(Span::styled(util::truncate(&text, w), style));
    let account = email
        .map(|e| format!("  cuenta: {e}"))
        .unwrap_or_else(|| "  cuenta: correo no disponible".into());
    out.push(line(account, faint()));
    match st {
        AgentState::Disabled => out.push(line("  desactivado".into(), faint())),
        AgentState::Loading { last } => {
            let limit = match h {
                Harness::Opencode => " (hasta 20 s)",
                Harness::Antigravity => " (hasta 60 s)",
                _ => "",
            };
            out.push(line(
                format!("  {} consultando…{limit}", widgets::spinner(ms)),
                accent(),
            ));
            if let Some(u) = last {
                body(out, u, now, w);
            }
        }
        AgentState::Ready(u) => body(out, u, now, w),
        // Con el último dato aún válido (Claude sin conexión), se enseña con el motivo.
        AgentState::NoData {
            reason,
            last: Some(u),
        } if limits::most_pressed(u, now).is_some() => {
            body(out, u, now, w);
            out.push(line(format!("  ⚠ {reason}"), Style::new().fg(AMBER)));
        }
        AgentState::NoData { reason, .. } => {
            out.push(line(format!("  sin datos: {reason}"), dim()))
        }
    }
    // Cómo volver a preguntar a agy, si el motivo no lo dice ya.
    let says_r = matches!(st, AgentState::NoData { reason, .. } if reason.contains("pulsa r"));
    if h == Harness::Antigravity && !st.is_loading() && st != &AgentState::Disabled && !says_r {
        out.push(line("  r consulta de nuevo (unos 20 s)".into(), faint()));
    }
}

/// Contenido del panel en `w` columnas.
fn panel_lines(app: &App, w: usize, ms: u128) -> Vec<Line<'static>> {
    if !app.cfg.general.show_usage {
        return vec![Line::from(Span::styled(
            "Límites desactivados (show_usage = false en la configuración)",
            dim(),
        ))];
    }
    let installed = panel_harnesses(app);
    if installed.is_empty() {
        return vec![Line::from(Span::styled(
            "No encuentro ningún agente instalado (claunch agents lo explica).",
            dim(),
        ))];
    }
    let now = app.now_ms();
    let mut out = usage_table(app, w);
    out.push(Line::raw(""));
    for h in installed {
        agent_block(
            &mut out,
            h,
            state_of(app, h),
            now,
            w,
            ms,
            app.account_emails.get(&h).map(String::as_str),
        );
    }
    out
}

/// Dibuja el panel y devuelve su rectángulo (para el efecto de apertura).
pub(super) fn draw_panel(f: &mut Frame, area: Rect, app: &App, m: &UsagePanel) -> Rect {
    let w = area.width.saturating_sub(2).min(84);
    // Borde y márgenes de `modal_frame`: 3 columnas y 2 filas por lado.
    let lines = panel_lines(
        app,
        w.saturating_sub(6) as usize,
        app.started.elapsed().as_millis(),
    );
    let rect = widgets::centered(area, w, (lines.len() as u16).saturating_add(4));
    let title = Line::from(Span::styled(" Límites de uso ", bold(ACCENT)));
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let visible = inner.height as usize;
    let max = lines.len().saturating_sub(visible);
    m.max_scroll.set(max);
    m.page.set(visible);
    let offset = m.scroll.min(max);
    f.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(offset)
                .take(visible)
                .collect::<Vec<_>>(),
        ),
        inner,
    );
    if max > 0 {
        let mut sb = ScrollbarState::new(max).position(offset);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(Style::new().fg(BORDER))
                .thumb_symbol("┃")
                .thumb_style(Style::new().fg(TEXT_FAINT)),
            rect.inner(Margin::new(0, 1)),
            &mut sb,
        );
    }
    rect
}

/// Atajos del pie con el panel abierto.
pub(super) fn panel_hints(app: &App, _m: &UsagePanel) -> Vec<(&'static str, &'static str)> {
    if app.cfg.general.show_usage {
        vec![("r", "actualizar"), ("↑↓", "desplazar"), ("esc", "cerrar")]
    } else {
        vec![("esc", "cerrar")]
    }
}

/// Atajo que se añade al pie de las pantallas (delante de `?` o de `esc`).
pub(super) fn footer_hint(_app: &App) -> Option<(&'static str, &'static str)> {
    Some(("u", "límites"))
}

/// Líneas que se añaden al grupo «Sesiones» de la ayuda.
pub(super) fn help_keys() -> &'static [(&'static str, &'static str)] {
    &[("u", "límites de todos los agentes")]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::Screen;
    use crate::ui::testutil::*;

    fn panel_open(app: &App) -> bool {
        matches!(app.modal, Some(Modal::Usage(_)))
    }

    #[test]
    fn u_opens_and_closes_the_panel_on_every_screen() {
        let (mut app, _, _) = mixed("limites-u");
        app.on_key(ch('u'));
        assert!(panel_open(&app));
        app.on_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_key(ch('u'));
        app.on_key(ch('u'));
        assert!(app.modal.is_none(), "u también cierra");
        app.on_key(key(KeyCode::Enter)); // entra en beta
        assert!(!app.stack.is_empty());
        app.on_key(ch('u'));
        assert!(panel_open(&app));
        // `q` en el panel no sale de claunch.
        app.on_key(ch('q'));
        assert!(!app.quit && panel_open(&app));
        app.on_key(key(KeyCode::Esc));
        // Con el filtro escribiéndose, `u` es una letra más.
        app.on_key(ch('/'));
        app.on_key(ch('u'));
        assert!(app.modal.is_none());

        let on = |app: &App, screen: fn(&Screen) -> bool| app.stack.last().is_some_and(screen);
        // Mapa: se cierra y se sigue en él.
        app.stack.clear();
        app.on_key(ch('M'));
        assert!(on(&app, |s| matches!(s, Screen::Map { .. })));
        app.on_key(ch('u'));
        assert!(panel_open(&app));
        app.on_key(key(KeyCode::Esc));
        assert!(app.modal.is_none() && on(&app, |s| matches!(s, Screen::Map { .. })));
        // Editor de sets: en la fila «Nombre» la `u` se escribe; en las demás abre el panel.
        app.stack.clear();
        app.on_key(ch('n'));
        assert!(on(&app, |s| matches!(s, Screen::SetEditor { .. })));
        app.on_key(ch('u'));
        assert!(app.modal.is_none());
        app.on_key(key(KeyCode::Down));
        app.on_key(ch('u'));
        assert!(panel_open(&app));
        app.on_key(key(KeyCode::Esc));
        // Elegir repo (desde el editor), también con su filtro.
        app.on_key(ch('a'));
        assert!(on(&app, |s| matches!(s, Screen::PickRepo { .. })));
        app.on_key(ch('u'));
        assert!(panel_open(&app));
        app.on_key(key(KeyCode::Esc));
        assert!(app.modal.is_none() && on(&app, |s| matches!(s, Screen::PickRepo { .. })));
        app.on_key(ch('/'));
        app.on_key(ch('u'));
        assert!(app.modal.is_none());
    }

    #[test]
    fn r_in_the_panel_asks_the_limits_thread_and_not_the_index() {
        let (mut app, _, _) = mixed("limites-r");
        let (tx, rx) = std::sync::mpsc::channel();
        app.worker = Some(tx);
        app.on_key(ch('u'));
        app.on_key(ch('r'));
        assert!(matches!(
            rx.try_recv(),
            Ok(WorkerCmd::Limits(LimitsCmd::Refresh { antigravity: true }))
        ));
        assert!(rx.try_recv().is_err(), "nada más: ni el reescaneo general");
        assert!(app.toasts.iter().all(|t| !t.text.contains("Reescaneando")));
        assert!(panel_open(&app));
        // Con `show_usage = false` el panel lo explica y no se pide nada.
        app.cfg.general.show_usage = false;
        app.on_key(ch('r'));
        assert!(rx.try_recv().is_err());
        let buf = render(&mut app, 120, 30);
        assert!(
            (0..30).any(|y| row_text(&buf, y).contains("Límites desactivados (show_usage = false"))
        );
    }

    #[test]
    fn the_general_r_tells_the_limits_thread_which_agents_there_are() {
        let (mut app, _, _) = mixed("limites-r-general");
        let (tx, rx) = std::sync::mpsc::channel();
        app.worker = Some(tx);
        app.on_key(ch('r'));
        let Ok(WorkerCmd::Limits(LimitsCmd::Installed(m))) = rx.try_recv() else {
            panic!("sin la lista de agentes")
        };
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), app.installed());
        assert!(matches!(rx.try_recv(), Ok(WorkerCmd::Refresh)));
        // Con `show_usage = false` no hay hilo de límites al que decírselo.
        app.cfg.general.show_usage = false;
        app.on_key(ch('r'));
        assert!(matches!(rx.try_recv(), Ok(WorkerCmd::Refresh)));
        assert!(rx.try_recv().is_err());
    }

    /// Las cinco filas de referencia con los valores del ejemplo aprobado
    /// (los de la demo): claude 61 %, codex 12 %, opencode 76 %, agy sin datos y
    /// Pi 0,7M · 74M · $0,42. A 80 y 64 columnas, como se aprobó: sin los «sin
    /// datos» y de más a menos apurado.
    #[test]
    fn the_row_at_every_reference_width() {
        let mut app = crate::ui::demo::app();
        for (w, want) in [
            (
                140,
                "claude 61% · codex 12% · opencode 76% · agy sin datos · pi 0,7M · 74M · $0,42 hoy     u detalle",
            ),
            (
                120,
                "claude 61% · codex 12% · opencode 76% · agy sin datos · pi 0,7M hoy   u",
            ),
            (
                100,
                "claude 61% codex 12% opencode 76% agy – pi 0,7M hoy   u",
            ),
            (80, "opencode 76% · claude 61% +3"),
            (64, "opencode 76% +4"),
        ] {
            let buf = render(&mut app, w, 24);
            let row = row_text(&buf, 1);
            let row = row.trim_end();
            assert!(row.ends_with(&format!(" {want}")), "{w}: «{row}»");
            // La fila 0 ya no lista los agentes: solo la versión.
            assert!(
                row_text(&buf, 0)
                    .trim_end()
                    .ends_with(concat!("v", env!("CARGO_PKG_VERSION")))
            );
            assert!(!row_text(&buf, 0).contains("codex"));
        }
    }

    /// Como en el ejemplo del diseño (7.3): la explicación, el aviso y el consumo.
    #[test]
    fn opencode_in_the_panel_explains_first_and_then_warns() {
        let mut app = crate::ui::demo::app();
        let now = util::now_ms();
        let t = Today {
            tokens: limits::Tokens {
                fresh_in: 500_000,
                output: 250_000,
                ..Default::default()
            },
            cost_usd: Some(0.0),
            cost_estimated: false,
            since_ms: now,
        };
        let u = AgentUsage {
            today: Some(t),
            notice: Some("límite alcanzado · vuelve a las 03:44".into()),
            limit_until: Some(now + 30 * MIN),
            notes: vec![
                "sin sesión en OpenCode Console: inicia sesión con «opencode auth login»".into(),
            ],
            ..AgentUsage::empty(Harness::Opencode, Source::LocalDb, now)
        };
        app.limits.insert(Harness::Opencode, AgentState::Ready(u));
        app.open_limits_panel();
        let buf = render(&mut app, 140, 40);
        let at = |s: &str| {
            (0..40)
                .position(|y| row_text(&buf, y).contains(s))
                .unwrap_or_else(|| panic!("falta «{s}»"))
        };
        assert!(at("sin sesión en OpenCode Console") < at("límite alcanzado · vuelve"));
        assert!(at("límite alcanzado · vuelve") < at("entrada 0,5M"));
    }

    /// Q-8: a 100 columnas salen siempre los cinco, también con opencode solo
    /// con consumo o con «límite» y porcentajes de tres cifras.
    #[test]
    fn at_100_columns_the_five_always_show() {
        let mut app = crate::ui::demo::app();
        let now = util::now_ms();
        let pct = |h: Harness, p: f64| {
            let w = Window {
                label: "semana".into(),
                short: "sem".into(),
                pct: Some(p),
                resets_ms: Some(now + 60 * MIN),
                active: true,
                limited: p >= 100.0,
                rank: 1,
            };
            AgentState::Ready(AgentUsage {
                windows: vec![w],
                ..AgentUsage::empty(h, Source::LocalLog, now)
            })
        };
        let today = |h: Harness, fresh_in: u64| {
            let t = Today {
                tokens: limits::Tokens {
                    fresh_in,
                    cache_read: 9_000_000,
                    ..Default::default()
                },
                cost_usd: Some(0.3),
                cost_estimated: false,
                since_ms: now,
            };
            AgentState::Ready(AgentUsage {
                today: Some(t),
                ..AgentUsage::empty(h, Source::LocalDb, now)
            })
        };
        app.limits = [
            (Harness::Claude, pct(Harness::Claude, 61.0)),
            (Harness::Codex, pct(Harness::Codex, 12.0)),
            (Harness::Opencode, today(Harness::Opencode, 800_000)),
            (Harness::Antigravity, pct(Harness::Antigravity, 30.0)),
            (Harness::Pi, today(Harness::Pi, 700_000)),
        ]
        .into();
        let row = row_text(&render(&mut app, 100, 24), 1);
        assert!(
            row.trim_end()
                .ends_with(" claude 61% codex 12% opencode 0,8M agy 30% pi 0,7M"),
            "«{row}»"
        );
        let mut limited = AgentUsage::empty(Harness::Opencode, Source::LocalDb, now);
        limited.limit_until = Some(now + 30 * MIN);
        app.limits
            .insert(Harness::Claude, pct(Harness::Claude, 100.0));
        app.limits
            .insert(Harness::Codex, pct(Harness::Codex, 112.0));
        app.limits
            .insert(Harness::Opencode, AgentState::Ready(limited));
        let row = row_text(&render(&mut app, 100, 24), 1);
        assert!(
            row.trim_end()
                .ends_with(" claude 100% codex 112% opencode límite agy 30% pi 0,7M"),
            "«{row}»"
        );
        // Con más sitio, la hora y el «hoy» vuelven.
        let row = row_text(&render(&mut app, 120, 24), 1);
        assert!(
            row.contains(&format!("opencode límite · {}", fmt::clock(now + 30 * MIN)))
                && row.contains("pi 0,7M hoy"),
            "«{row}»"
        );
    }

    /// Columna donde empieza `needle` en la fila `y`.
    fn find(buf: &ratatui::buffer::Buffer, y: u16, needle: &str) -> Option<u16> {
        let cells: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        let n: Vec<String> = needle.chars().map(String::from).collect();
        (0..cells.len().saturating_sub(n.len()))
            .find(|&i| cells[i..i + n.len()].iter().zip(&n).all(|(a, b)| *a == b))
            .map(|i| i as u16)
    }

    #[test]
    fn colors_of_the_row() {
        let mut app = crate::ui::demo::app();
        let fg = |buf: &ratatui::buffer::Buffer, x: u16| buf[(x, 1)].fg;
        let buf = render(&mut app, 140, 24);
        for h in Harness::ALL {
            let x = find(&buf, 1, &format!("{} ", h.tag())).unwrap();
            assert_eq!(fg(&buf, x), theme::harness_color(h), "{}", h.tag());
        }
        assert_eq!(fg(&buf, find(&buf, 1, "12%").unwrap()), GREEN);
        assert_eq!(fg(&buf, find(&buf, 1, "61%").unwrap()), AMBER);
        assert!(
            buf[(find(&buf, 1, "61%").unwrap(), 1)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        // 90 % en rojo; un dato de Claude de hace 10 min, atenuado.
        let now = util::now_ms();
        if let Some(AgentState::Ready(u)) = app.limits.get_mut(&Harness::Claude) {
            u.windows[1].pct = Some(90.0);
            u.fetched_ms = now - 10 * MIN;
        }
        let buf = render(&mut app, 140, 24);
        assert_eq!(
            fg(&buf, find(&buf, 1, "90%").unwrap()),
            theme::lerp(RED, BG, 0.45)
        );
        if let Some(AgentState::Ready(u)) = app.limits.get_mut(&Harness::Claude) {
            u.fetched_ms = now;
        }
        let buf = render(&mut app, 140, 24);
        assert_eq!(fg(&buf, find(&buf, 1, "90%").unwrap()), RED);
    }

    #[test]
    fn a_reached_limit_and_first_queries_in_the_row() {
        let now = util::now_ms();
        let mut u = AgentUsage::empty(Harness::Opencode, Source::LocalDb, now);
        u.limit_until = Some(now + 30 * MIN);
        let items = [
            Item {
                h: Harness::Claude,
                v: Value::Loading,
            },
            Item {
                h: Harness::Opencode,
                v: value(Harness::Opencode, &AgentState::Ready(u.clone()), now),
            },
        ];
        let text: String = compact(&items, 200)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(
            text.starts_with(&format!(
                "claude …  ·  opencode límite · {}",
                fmt::clock(now + 30 * MIN)
            )),
            "{text}"
        );
        // Pasada la hora, vuelve a lo de siempre (aquí, nada).
        assert_eq!(
            value(Harness::Opencode, &AgentState::Ready(u), now + 31 * MIN),
            Value::NoData
        );
        // Muy estrecho: el más apurado, aunque sea recortado.
        let text: String = compact(&items, 12)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(text, "opencode lí…");
    }

    #[test]
    fn with_show_usage_off_row_1_lists_the_agents() {
        let mut app = crate::ui::demo::app();
        app.cfg.general.show_usage = false;
        let buf = render(&mut app, 140, 24);
        assert!(
            row_text(&buf, 1)
                .trim_end()
                .ends_with("claude · codex · opencode · agy · pi"),
            "{}",
            row_text(&buf, 1)
        );
        let buf = render(&mut app, 64, 24);
        assert!(
            row_text(&buf, 1).trim_end().ends_with("5 agentes"),
            "{}",
            row_text(&buf, 1)
        );
        // Sin agentes, el aviso va en la fila 0.
        let (mut app, _, _) = fixture_with("limites-sin-agentes", &[], &[]);
        let buf = render(&mut app, 140, 24);
        assert!(row_text(&buf, 0).contains("no encuentro ningún agente"));
    }

    #[test]
    fn the_panel_shows_every_agent_and_scrolls() {
        let mut app = crate::ui::demo::app();
        app.open_limits_panel();
        let buf = render(&mut app, 140, 40);
        let screen: Vec<String> = (0..40).map(|y| row_text(&buf, y)).collect();
        let has = |s: &str| screen.iter().any(|l| l.contains(s));
        assert!(has(" Límites de uso "));
        assert!(has("Claude Code · Max") && has("api.anthropic.com"));
        assert!(has("38%") && has("61%") && has("22%") && has("76%") && has("41%"));
        assert!(
            !has("sesión (5 h)") && !has("  semana"),
            "las ventanas están en la tabla y no se repiten abajo"
        );
        assert!(has("Codex · Plus") && has("dato de hace 25 min · registro local"));
        assert!(has("hace 3 min · opencode api"));
        // agy: el motivo ya dice cómo consultar; con un dato, la pista va aparte.
        assert!(has("sin datos: sin consultar todavía: pulsa r") && !has("r consulta de nuevo"));
        assert!(
            has("entrada 0,6M · salida 0,1M (razonamiento 30k)") && has("$0,42 (precio de lista)")
        );
        assert!(has("actualizar") && has("desplazar"), "pie del panel");
        let now = util::now_ms();
        let w = Window {
            label: "Modelos · semana".into(),
            short: "semana".into(),
            pct: Some(30.0),
            resets_ms: Some(now + 60 * MIN),
            active: true,
            limited: false,
            rank: 2,
        };
        let agy = AgentUsage {
            windows: vec![w],
            ..AgentUsage::empty(Harness::Antigravity, Source::AgentCli, now - 2 * 60 * MIN)
        };
        app.limits
            .insert(Harness::Antigravity, AgentState::Ready(agy));
        let buf = render(&mut app, 140, 40);
        let screen: Vec<String> = (0..40).map(|y| row_text(&buf, y)).collect();
        let has = |s: &str| screen.iter().any(|l| l.contains(s));
        assert!(
            has("hace 2 h · agy -p \"/usage\"")
                && has("30%")
                && !has("Modelos · semana")
                && has("r consulta de nuevo (unos 20 s)")
        );
        // En la terminal mínima no cabe todo: se desplaza.
        let first = |app: &mut App| {
            let buf = render(app, 64, 18);
            (0..18).any(|y| row_text(&buf, y).contains("Arnés"))
        };
        assert!(first(&mut app));
        for _ in 0..9 {
            app.on_key(key(KeyCode::Down));
        }
        assert!(
            !first(&mut app),
            "tras desplazar la tabla, el detalle de Claude ya no se ve"
        );
        app.on_key(key(KeyCode::Home));
        assert!(first(&mut app));
    }

    #[test]
    fn usage_table_shows_the_enabled_continuity_policy_line() {
        let (mut app, _a, _b) = mixed("limites-continuidad");
        let now = app.now_ms();
        let usage = AgentUsage {
            plan: Some("Max".into()),
            windows: vec![Window {
                label: "sesión (5 h)".into(),
                short: "5 h".into(),
                pct: Some(82.0),
                resets_ms: Some(now + 60 * MIN),
                active: true,
                limited: false,
                rank: 0,
            }],
            ..AgentUsage::empty(Harness::Claude, Source::Api, now)
        };
        app.limits.insert(Harness::Claude, AgentState::Ready(usage));
        app.cfg.continuity.harness.insert(
            Harness::Claude,
            crate::config::ContinuityPolicy {
                enabled: true,
                destinations: vec![Harness::Codex, Harness::Opencode],
                ..Default::default()
            },
        );
        app.open_limits_panel();
        let screen = |app: &mut App| -> String {
            let buf = render(app, 140, 60);
            (0..60)
                .map(|y| row_text(&buf, y))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let text = screen(&mut app);
        assert!(text.contains("↳ continuidad 82%"), "{text}");
        assert!(text.contains("ventana activa más apurada"), "{text}");
        assert!(text.contains("75/85/90%"), "{text}");
        assert!(text.contains("destinos codex"), "{text}");
        // Apagada: la línea no se muestra.
        app.cfg
            .continuity
            .harness
            .get_mut(&Harness::Claude)
            .unwrap()
            .enabled = false;
        assert!(!screen(&mut app).contains("↳ continuidad"));
    }
}
