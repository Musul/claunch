//! Límites de uso y consumo de todos los agentes, con un modelo común.
//!
//! Cada agente tiene su fuente, local siempre que se puede (detalle, red y
//! privacidad en `docs/limites.md`):
//! - Claude: la API de uso del plan con su credencial (`data::usage`, como en la 0.4).
//! - Codex: el último `token_count.rate_limits` de sus rollouts (solo disco).
//! - opencode: `opencode api experimental.usage.limits` (lo resuelve el propio
//!   opencode con sus credenciales) y su base local (consumo de hoy y avisos de
//!   «límite alcanzado»).
//! - Antigravity: `agy -p "/usage"`, solo cuando el usuario lo pide.
//! - Pi: no tiene límites; solo el consumo de hoy de sus JSONL.
//!
//! claunch no lee credenciales de ningún otro agente (solo, como antes, la de
//! Claude). Todo se normaliza a [`AgentUsage`] antes de sumar o mostrar.

mod antigravity;
mod child;
mod claude;
mod codex;
pub mod fmt;
mod opencode;
mod pi;
mod store;

pub use child::stop_all as stop_queries;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{ScanConfig, WorkerMsg};
use crate::harness::Harness;
use crate::{paths, util};

/// De dónde sale el dato (el panel lo dice junto a su antigüedad).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Api,
    AgentCli,
    LocalLog,
    LocalDb,
}

/// Una ventana de límite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// «sesión (5 h)», «semana», «Gemini Models · semana», «mes».
    pub label: String,
    /// «5 h», «sem», «mes».
    pub short: String,
    /// % USADO, sin recortar (Codex puede pasar de 100). `None`: sin dato fiable.
    pub pct: Option<f64>,
    pub resets_ms: Option<i64>,
    /// `false`: existe pero hoy no aplica (Claude).
    pub active: bool,
    /// Límite alcanzado.
    pub limited: bool,
    /// 0 = 5 h, 1 = semana, 2 = semana por modelo o grupo, 3 = mes, 4 = otras.
    pub rank: u8,
}

/// Tokens normalizados (la caché nunca dentro de la entrada; `output` incluye
/// `reasoning`), para poder sumar agentes que los cuentan distinto.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub fresh_in: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl Tokens {
    /// Sin caché: entrada nueva + salida.
    pub fn fresh(&self) -> u64 {
        self.fresh_in + self.output
    }

    /// Con caché: todo lo que pasó por el modelo.
    pub fn total(&self) -> u64 {
        self.fresh_in + self.cache_read + self.cache_write + self.output
    }

    pub fn add(&mut self, o: &Tokens) {
        self.fresh_in += o.fresh_in;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.output += o.output;
        self.reasoning += o.reasoning;
    }
}

/// Consumo desde las 00:00 locales (subagentes incluidos).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Today {
    pub tokens: Tokens,
    pub cost_usd: Option<f64>,
    /// A precio de lista (Pi), no lo cobrado.
    pub cost_estimated: bool,
    pub since_ms: i64,
}

/// Lo que se sabe de un agente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentUsage {
    pub harness: Harness,
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    pub today: Option<Today>,
    /// Aviso exacto («límite alcanzado · vuelve a las 03:44»).
    pub notice: Option<String>,
    /// Hasta cuándo vale el aviso de límite alcanzado (la fila dice «límite · HH:MM»).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_until: Option<i64>,
    /// Líneas del panel (presupuestos de opencode).
    pub budgets: Vec<String>,
    /// Explicaciones para el panel («sin sesión en OpenCode Console…», fallos de la consulta).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub source: Source,
    /// Cuándo produjo el dato el agente o su servidor.
    pub observed_ms: i64,
    /// Cuándo lo leyó claunch.
    pub fetched_ms: i64,
}

impl AgentUsage {
    pub fn empty(harness: Harness, source: Source, now: i64) -> AgentUsage {
        AgentUsage {
            harness,
            plan: None,
            windows: Vec::new(),
            today: None,
            notice: None,
            limit_until: None,
            budgets: Vec::new(),
            notes: Vec::new(),
            source,
            observed_ms: now,
            fetched_ms: now,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentState {
    /// `show_usage = false`.
    Disabled,
    /// Consultando; `last` es lo que se sabía (se sigue mostrando).
    Loading {
        last: Option<AgentUsage>,
    },
    Ready(AgentUsage),
    /// Sin dato fiable; `last`, el último que hubo (el panel lo enseña).
    NoData {
        reason: String,
        last: Option<AgentUsage>,
    },
}

impl AgentState {
    pub fn usage(&self) -> Option<&AgentUsage> {
        match self {
            AgentState::Ready(u)
            | AgentState::Loading { last: Some(u) }
            | AgentState::NoData { last: Some(u), .. } => Some(u),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, AgentState::Loading { .. })
    }
}

/// Órdenes al hilo de límites (llegan por `WorkerCmd::Limits`).
pub enum LimitsCmd {
    /// Vuelve a leer todo ya; con `antigravity`, también pregunta a agy.
    Refresh { antigravity: bool },
    /// Comandos de los agentes instalados, que la interfaz vuelve a resolver con
    /// su `r` general (por si se instaló uno con claunch abierto).
    Installed(BTreeMap<Harness, Vec<String>>),
    /// Fin de una consulta en segundo plano (solo lo construye este módulo).
    Done(Done),
}

/// Resultado de una consulta lenta (campo privado: no se crea desde fuera).
pub struct Done(Finished);

enum Finished {
    Opencode(Result<opencode::Api, String>),
    Antigravity(Result<AgentUsage, String>),
}

/// Ventanas que cuentan para «el más apurado»: activas, con dato y sin el
/// reinicio vencido. Claude, como su cabecera de la 0.4: si ninguna está
/// activa, todas.
pub fn headline(u: &AgentUsage, now: i64) -> Vec<&Window> {
    let valid = |w: &&Window| w.pct.is_some() && w.resets_ms.is_none_or(|r| r > now);
    let active: Vec<&Window> = u
        .windows
        .iter()
        .filter(valid)
        .filter(|w| w.active)
        .collect();
    if active.is_empty() && u.harness == Harness::Claude {
        u.windows.iter().filter(valid).collect()
    } else {
        active
    }
}

/// El porcentaje más alto entre las ventanas que cuentan.
pub fn most_pressed(u: &AgentUsage, now: i64) -> Option<f64> {
    headline(u, now)
        .into_iter()
        .filter_map(|w| w.pct)
        .reduce(f64::max)
}

/// Registra el fallo de una fuente. Los `Tracker` no escriben en el log (las
/// pruebas no deben tocar el real): lo hace quien los usa.
fn log_failure(agent: &str, reason: Option<String>) {
    if let Some(r) = reason {
        crate::warn_log!("límites de {agent}: {r}");
    }
}

// ---------------------------------------------------------------- hilo

const LOCAL_EVERY: Duration = Duration::from_secs(60);
const API_EVERY: Duration = Duration::from_secs(5 * 60);

/// Arranca la lectura de límites de los agentes activos. `None` con
/// `show_usage = false` (no se lanza nada: ni la API de Claude, ni
/// `opencode api`, ni agy) o sin ningún agente.
pub fn spawn(cfg: &ScanConfig, tx: &Sender<WorkerMsg>) -> Option<Sender<LimitsCmd>> {
    if !cfg.usage || cfg.sources.is_empty() {
        return None;
    }
    let (me, rx) = mpsc::channel();
    let runner = Runner::new(cfg, tx.clone(), me.clone(), paths::usage_dir());
    match std::thread::Builder::new()
        .name("claunch-limits".into())
        .spawn(move || runner.run(rx))
    {
        Ok(_) => Some(me),
        Err(e) => {
            crate::warn_log!("no se pudo crear el hilo de límites: {e}");
            None
        }
    }
}

/// El hilo de límites: lecturas locales cada minuto, `opencode api` al
/// arrancar y cada 5 min, agy solo a petición. Las consultas lentas van en
/// hilos propios para no retrasar las demás; mientras corren, el agente está
/// en `Loading` conservando su último dato. Espera con `recv_timeout` para
/// atender al momento el `r` del panel.
struct Runner {
    tx: Sender<WorkerMsg>,
    me: Sender<LimitsCmd>,
    dir: PathBuf,
    homes: BTreeMap<Harness, PathBuf>,
    /// Comandos de los agentes instalados (solo de ellos se lee nada).
    commands: BTreeMap<Harness, Vec<String>>,
    /// El hilo de Claude ya está en marcha (va aparte; ver `claude::spawn`).
    claude: bool,
    codex: codex::Scanner,
    pi: pi::Scanner,
    opencode: opencode::Tracker,
    agy: antigravity::Tracker,
}

impl Runner {
    fn new(cfg: &ScanConfig, tx: Sender<WorkerMsg>, me: Sender<LimitsCmd>, dir: PathBuf) -> Runner {
        let homes: BTreeMap<Harness, PathBuf> = cfg.sources.iter().cloned().collect();
        let commands = cfg
            .commands
            .iter()
            .filter(|(h, _)| homes.contains_key(h))
            .map(|(h, c)| (*h, c.clone()))
            .collect();
        Runner {
            tx,
            me,
            homes,
            commands,
            claude: false,
            codex: codex::Scanner::default(),
            pi: pi::Scanner::default(),
            opencode: opencode::Tracker::new(&dir),
            agy: antigravity::Tracker::new(&dir),
            dir,
        }
    }

    fn installed(&self, h: Harness) -> bool {
        self.commands.contains_key(&h)
    }

    fn send(&self, h: Harness, st: AgentState) -> bool {
        self.tx.send(WorkerMsg::Limits(h, st)).is_ok()
    }

    /// Arranca el hilo de Claude si está instalado y aún no corre. Sin su
    /// carpeta de datos no hay sesión que consultar (se vuelve a mirar con la
    /// `r` general).
    fn start_claude(&mut self) {
        let Some(home) = self
            .homes
            .get(&Harness::Claude)
            .filter(|_| !self.claude && self.installed(Harness::Claude))
        else {
            return;
        };
        if home.is_dir() {
            claude::spawn(home.clone(), self.tx.clone());
            self.claude = true;
        } else {
            self.send(Harness::Claude, claude::no_home());
        }
    }

    /// Los agentes instalados según la `r` general: los nuevos se empiezan a
    /// leer ya, con su primera consulta (agy sigue siendo solo a petición).
    fn set_installed(&mut self, commands: BTreeMap<Harness, Vec<String>>) -> bool {
        let commands: BTreeMap<Harness, Vec<String>> = commands
            .into_iter()
            .filter(|(h, _)| self.homes.contains_key(h))
            .collect();
        if commands == self.commands && (self.claude || !self.installed(Harness::Claude)) {
            return true;
        }
        let opencode_is_new =
            commands.contains_key(&Harness::Opencode) && !self.installed(Harness::Opencode);
        self.commands = commands;
        self.start_claude();
        if opencode_is_new {
            self.start_opencode();
        }
        self.local()
    }

    /// Lanza `opencode api` si no está ya en marcha.
    fn start_opencode(&mut self) {
        let Some(cmd) = self
            .commands
            .get(&Harness::Opencode)
            .filter(|_| !self.opencode.running)
            .cloned()
        else {
            return;
        };
        self.opencode.running = true;
        let (me, dir) = (self.me.clone(), self.dir.clone());
        let spawned = std::thread::Builder::new()
            .name("claunch-opencode-api".into())
            .spawn(move || {
                let r = opencode::query(&cmd, &paths::home(), &dir);
                let _ = me.send(LimitsCmd::Done(Done(Finished::Opencode(r))));
            });
        if spawned.is_err() {
            log_failure(
                "opencode",
                self.opencode.api_done(
                    Err("no se pudo crear el hilo de la consulta".into()),
                    util::now_ms(),
                ),
            );
        }
    }

    /// Pregunta a agy si no está ya preguntando.
    fn start_agy(&mut self) {
        let Some(cmd) = self
            .commands
            .get(&Harness::Antigravity)
            .filter(|_| !self.agy.running)
            .cloned()
        else {
            return;
        };
        self.agy.running = true;
        let (me, dir) = (self.me.clone(), self.dir.clone());
        let spawned = std::thread::Builder::new()
            .name("claunch-agy-usage".into())
            .spawn(move || {
                let r = antigravity::query(&cmd, &dir, util::now_ms());
                let _ = me.send(LimitsCmd::Done(Done(Finished::Antigravity(r))));
            });
        if spawned.is_err() {
            log_failure(
                "Antigravity",
                self.agy.done(
                    Err("no se pudo crear el hilo de la consulta".into()),
                    util::now_ms(),
                ),
            );
        }
    }

    /// Lecturas locales y estado de todos los agentes de este hilo.
    fn local(&mut self) -> bool {
        let now = util::now_ms();
        let since = fmt::local_midnight(now);
        let mut ok = true;
        if let Some(home) = self
            .homes
            .get(&Harness::Codex)
            .filter(|_| self.installed(Harness::Codex))
        {
            let st = self.codex.state(home, now);
            ok &= self.send(Harness::Codex, st);
        }
        if let Some(home) = self
            .homes
            .get(&Harness::Opencode)
            .filter(|_| self.installed(Harness::Opencode))
        {
            let db = Harness::Opencode.units(home).into_iter().next();
            log_failure(
                "opencode",
                self.opencode.refresh_local(db.as_deref(), now, since),
            );
            ok &= self.send(Harness::Opencode, self.opencode.state(now));
        }
        if self.installed(Harness::Antigravity) {
            ok &= self.send(Harness::Antigravity, self.agy.state(now));
        }
        if let Some(home) = self
            .homes
            .get(&Harness::Pi)
            .filter(|_| self.installed(Harness::Pi))
        {
            let st = self.pi.state(home, now, since);
            ok &= self.send(Harness::Pi, st);
        }
        ok
    }

    fn run(mut self, rx: Receiver<LimitsCmd>) {
        // Primero lo lento, en segundo plano; luego lo local, que ya lo muestra en «consultando».
        self.start_claude();
        self.start_opencode();
        if !self.local() {
            return;
        }
        let mut next_local = Instant::now() + LOCAL_EVERY;
        let mut next_api = Instant::now() + API_EVERY;
        loop {
            let wait = next_local
                .min(next_api)
                .saturating_duration_since(Instant::now());
            let alive = match rx.recv_timeout(wait) {
                Ok(LimitsCmd::Refresh { antigravity }) => {
                    self.start_opencode();
                    if antigravity {
                        self.start_agy();
                    }
                    next_local = Instant::now() + LOCAL_EVERY;
                    next_api = Instant::now() + API_EVERY;
                    self.local()
                }
                Ok(LimitsCmd::Installed(commands)) => self.set_installed(commands),
                Ok(LimitsCmd::Done(Done(Finished::Opencode(r)))) => {
                    log_failure("opencode", self.opencode.api_done(r, util::now_ms()));
                    self.send(Harness::Opencode, self.opencode.state(util::now_ms()))
                }
                Ok(LimitsCmd::Done(Done(Finished::Antigravity(r)))) => {
                    log_failure("Antigravity", self.agy.done(r, util::now_ms()));
                    self.send(Harness::Antigravity, self.agy.state(util::now_ms()))
                }
                Err(RecvTimeoutError::Timeout) => {
                    let mut ok = true;
                    if Instant::now() >= next_api {
                        self.start_opencode();
                        next_api = Instant::now() + API_EVERY;
                        if self.installed(Harness::Opencode) {
                            ok = self.send(Harness::Opencode, self.opencode.state(util::now_ms()));
                        }
                    }
                    if Instant::now() >= next_local {
                        next_local = Instant::now() + LOCAL_EVERY;
                        ok &= self.local();
                    }
                    ok
                }
                // Este hilo guarda su propio emisor: no se llega aquí.
                Err(RecvTimeoutError::Disconnected) => false,
            };
            // Sin interfaz que escuche, se acaba.
            if !alive {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- claunch usage

/// Una lectura de cada fuente del agente (para `claunch usage`).
fn read_once(
    h: Harness,
    home: &Path,
    cmd: Option<&Vec<String>>,
    dir: &Path,
    ask_agy: bool,
) -> AgentState {
    let now = util::now_ms();
    let since = fmt::local_midnight(now);
    match h {
        Harness::Claude => claude::once(home),
        Harness::Codex => codex::Scanner::default().state(home, now),
        Harness::Opencode => {
            let mut t = opencode::Tracker::new(dir);
            log_failure(
                "opencode",
                t.refresh_local(
                    Harness::Opencode.units(home).first().map(PathBuf::as_path),
                    now,
                    since,
                ),
            );
            if let Some(cmd) = cmd {
                let r = opencode::query(cmd, &paths::home(), dir);
                log_failure("opencode", t.api_done(r, util::now_ms()));
            }
            t.state(util::now_ms())
        }
        Harness::Antigravity => {
            let mut t = antigravity::Tracker::for_cli(dir);
            if ask_agy && let Some(cmd) = cmd {
                let r = antigravity::query(cmd, dir, now);
                log_failure("Antigravity", t.done(r, util::now_ms()));
            }
            t.state(util::now_ms())
        }
        Harness::Pi => pi::Scanner::default().state(home, now, since),
    }
}

/// Texto de `claunch usage` para un agente.
fn print_agent(h: Harness, st: &AgentState, now: i64) {
    let u = st.usage();
    let plan = u
        .and_then(|u| u.plan.as_deref())
        .map(|p| format!(" · {p}"))
        .unwrap_or_default();
    println!("{}{plan}", h.label());
    let width = u
        .map(|u| {
            u.windows
                .iter()
                .map(|w| util::width(&w.label))
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
        .max(18);
    if let Some(u) = u {
        for w in &u.windows {
            let off = if w.active { "" } else { "  (no aplica ahora)" };
            let Some(pct) = w.pct.filter(|_| w.resets_ms.is_none_or(|r| r > now)) else {
                println!("{:<width$} sin dato", w.label);
                continue;
            };
            let filled = ((pct.clamp(0.0, 100.0) / 5.0).round() as usize).min(20);
            let reset = w
                .resets_ms
                .map(|r| format!("  reinicia {}", fmt::reset(r, now)))
                .unwrap_or_default();
            println!(
                "{:<width$} {}{} {:>3.0}%{reset}{off}",
                w.label,
                "█".repeat(filled),
                "░".repeat(20 - filled),
                pct
            );
        }
        for line in u.budgets.iter().chain(&u.notes) {
            println!("{line}");
        }
        if let Some(n) = u
            .notice
            .as_ref()
            .filter(|_| u.limit_until.is_none_or(|t| t > now))
        {
            println!("{n}");
        }
        if let Some(t) = &u.today {
            println!("hoy: {}", today_text(t));
        }
    }
    match st {
        AgentState::NoData { reason, last } => {
            println!("sin datos: {reason}");
            if let Some(l) = last {
                println!("(último dato: {})", fmt::ago(l.observed_ms, now));
            }
        }
        AgentState::Loading { .. } => println!("consultando…"),
        AgentState::Disabled => println!("desactivado"),
        AgentState::Ready(_) => {}
    }
}

/// Desglose de consumo: «entrada 0,5M · salida 0,3M (razonamiento 0,2M) · caché leída 73M · escrita 0 · $0,42 (precio de lista)».
pub fn today_text(t: &Today) -> String {
    let k = &t.tokens;
    let mut s = format!(
        "entrada {} · salida {}",
        fmt::tokens(k.fresh_in),
        fmt::tokens(k.output)
    );
    if k.reasoning > 0 {
        s.push_str(&format!(" (razonamiento {})", fmt::tokens(k.reasoning)));
    }
    s.push_str(&format!(
        " · caché leída {} · escrita {}",
        fmt::tokens(k.cache_read),
        fmt::tokens(k.cache_write)
    ));
    if let Some(c) = t.cost_usd {
        s.push_str(&format!(
            " · {}{}",
            fmt::cost(c),
            if t.cost_estimated {
                " (precio de lista)"
            } else {
                ""
            }
        ));
    }
    s
}

fn state_json(h: Harness, st: &AgentState) -> serde_json::Value {
    let (state, reason) = match st {
        AgentState::Ready(_) => ("ready", None),
        AgentState::Loading { .. } => ("loading", None),
        AgentState::NoData { reason, .. } => ("no-data", Some(reason.as_str())),
        AgentState::Disabled => ("disabled", None),
    };
    serde_json::json!({"harness": h, "state": state, "reason": reason, "usage": st.usage()})
}

/// `claunch usage [--json] [--agy]`: límites y consumo de los agentes activos e
/// instalados, una lectura de cada fuente. Antigravity solo se consulta con
/// `--agy`; si no, se muestra su último dato guardado. Se ejecuta aunque
/// `show_usage = false`: es una orden explícita.
pub fn cli(args: &[String]) -> ExitCode {
    let json = args.iter().any(|a| a == "--json");
    let ask_agy = args.iter().any(|a| a == "--agy");
    let (cfg, cfg_error) = crate::config::Config::load();
    if let Some(e) = cfg_error {
        eprintln!("claunch: {e}");
    }
    let env = match crate::launch::Env::resolve(&cfg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("claunch usage: {e:#}");
            return ExitCode::from(1);
        }
    };
    let dir = paths::usage_dir();
    let agents: Vec<(Harness, PathBuf, Option<Vec<String>>)> = env
        .installed()
        .into_iter()
        .map(|h| (h, cfg.harness_home(h), env.commands.get(&h).cloned()))
        .collect();
    // A la vez: opencode y agy pueden tardar decenas de segundos.
    let states: Vec<(Harness, AgentState)> = std::thread::scope(|s| {
        let jobs: Vec<_> = agents
            .iter()
            .map(|(h, home, cmd)| {
                (
                    *h,
                    s.spawn(|| read_once(*h, home, cmd.as_ref(), &dir, ask_agy)),
                )
            })
            .collect();
        jobs.into_iter()
            .map(|(h, j)| {
                (
                    h,
                    j.join().unwrap_or(AgentState::NoData {
                        reason: "la lectura falló".into(),
                        last: None,
                    }),
                )
            })
            .collect()
    });
    let now = util::now_ms();
    if json {
        let agents: Vec<serde_json::Value> =
            states.iter().map(|(h, st)| state_json(*h, st)).collect();
        println!("{}", serde_json::json!({"version": 1, "agents": agents}));
    } else if states.is_empty() {
        println!("No encuentro ningún agente instalado (claunch agents lo explica).");
    } else {
        for (i, (h, st)) in states.iter().enumerate() {
            if i > 0 {
                println!();
            }
            print_agent(*h, st, now);
        }
    }
    if states
        .iter()
        .any(|(_, st)| matches!(st, AgentState::Ready(_)))
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(pct: Option<f64>, active: bool, resets_ms: Option<i64>) -> Window {
        Window {
            label: "x".into(),
            short: "x".into(),
            pct,
            resets_ms,
            active,
            limited: false,
            rank: 0,
        }
    }

    #[test]
    fn the_most_pressed_window_skips_inactive_and_expired_ones() {
        let now = 1_000;
        let mut u = AgentUsage::empty(Harness::Codex, Source::LocalLog, now);
        u.windows = vec![
            w(Some(30.0), true, Some(now + 1)),
            w(Some(90.0), true, Some(now - 1)),
            w(Some(80.0), false, None),
            w(None, true, None),
        ];
        assert_eq!(most_pressed(&u, now), Some(30.0));
        u.windows.remove(0);
        assert_eq!(most_pressed(&u, now), None);
        // Claude sin ninguna activa: cuentan todas (como su cabecera de la 0.4).
        u.harness = Harness::Claude;
        assert_eq!(most_pressed(&u, now), Some(80.0));
    }

    #[test]
    fn tokens_are_normalized_before_adding() {
        let mut t = Tokens {
            fresh_in: 1,
            cache_read: 10,
            cache_write: 2,
            output: 5,
            reasoning: 3,
        };
        t.add(&Tokens {
            fresh_in: 1,
            ..Default::default()
        });
        assert_eq!((t.fresh(), t.total()), (7, 19));
        let today = Today {
            tokens: t,
            cost_usd: Some(0.42),
            cost_estimated: true,
            since_ms: 0,
        };
        assert_eq!(
            today_text(&today),
            "entrada 2 · salida 5 (razonamiento 3) · caché leída 10 · escrita 2 · $0,42 (precio de lista)"
        );
    }

    #[test]
    fn json_contract_of_claunch_usage() {
        let u = AgentUsage::empty(Harness::Pi, Source::LocalLog, 5);
        let v = state_json(Harness::Pi, &AgentState::Ready(u));
        assert_eq!(
            (
                v["harness"].as_str(),
                v["state"].as_str(),
                v["usage"]["source"].as_str()
            ),
            (Some("pi"), Some("ready"), Some("local-log"))
        );
        assert!(v["reason"].is_null() && v["usage"].get("notes").is_none());
        let v = state_json(
            Harness::Codex,
            &AgentState::NoData {
                reason: "r".into(),
                last: None,
            },
        );
        assert_eq!(
            (v["state"].as_str(), v["reason"].as_str()),
            (Some("no-data"), Some("r"))
        );
        assert!(v["usage"].is_null());
    }

    /// Comando que hace de agente (nunca se ejecuta uno de verdad): deja una
    /// marca al ejecutarse e imprime `json`. Lo que claunch añade detrás
    /// (`api …`, `-p /usage …`) le da igual.
    #[cfg(windows)]
    fn fake_agent(dir: &Path, name: &str, json: &str) -> Vec<String> {
        let file = dir.join(format!("{name}.cmd"));
        std::fs::write(
            &file,
            format!("@echo x> \"%~dp0{name}.ran\"\r\n@echo {json}\r\n"),
        )
        .unwrap();
        vec![file.to_string_lossy().into_owned()]
    }

    /// En Unix, `sh -c` en vez de un guion propio: ejecutar un archivo recién
    /// escrito puede fallar con ETXTBSY si otra prueba hace `fork` a la vez.
    #[cfg(not(windows))]
    fn fake_agent(dir: &Path, name: &str, json: &str) -> Vec<String> {
        let mark = dir.join(format!("{name}.ran"));
        vec![
            "sh".into(),
            "-c".into(),
            format!("touch '{}'; echo '{json}'", mark.display()),
        ]
    }

    /// Recoge lo que publica el hilo hasta que `done` se cumple (o 20 s).
    fn until(
        rx: &Receiver<WorkerMsg>,
        seen: &mut Vec<(Harness, AgentState)>,
        done: impl Fn(&[(Harness, AgentState)]) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(seen) {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(WorkerMsg::Limits(h, st)) => seen.push((h, st)),
                Ok(_) => {}
                Err(_) => return false,
            }
        }
        true
    }

    #[test]
    fn agy_is_asked_only_with_r_and_opencode_api_on_start() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-hilo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let agy = fake_agent(
            &base,
            "agy",
            r#"{"command":{"name":"usage","data":{"groups":[{"name":"Modelos","buckets":[{"window":"weekly","remaining_fraction":0.4,"reset_time":"2099-01-01T00:00:00Z"}]}]}}}"#,
        );
        let mut commands = BTreeMap::from([(Harness::Antigravity, agy)]);
        // Con `OPENCODE_DB` definida se leería la base real de quien ejecuta las pruebas.
        let with_opencode = std::env::var_os("OPENCODE_DB").is_none();
        if with_opencode {
            commands.insert(
                Harness::Opencode,
                fake_agent(&base, "opencode", r#"{"location":{},"data":null}"#),
            );
        }
        let sources = vec![
            (Harness::Opencode, base.join("opencode")),
            (Harness::Antigravity, base.join("gemini")),
        ];
        let cfg = ScanConfig {
            sources,
            commands,
            usage: true,
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        let (me, cmds) = mpsc::channel();
        let runner = Runner::new(&cfg, tx, me.clone(), base.join("usage"));
        std::thread::spawn(move || runner.run(cmds));
        let mut seen = Vec::new();
        let last = |seen: &[(Harness, AgentState)], h: Harness| {
            seen.iter()
                .rev()
                .find(|(x, _)| *x == h)
                .map(|(_, st)| st.clone())
        };
        // `opencode api` corre al arrancar (aquí responde que no hay sesión en Console).
        if with_opencode {
            assert!(until(
                &rx,
                &mut seen,
                |s| matches!(last(s, Harness::Opencode), Some(AgentState::NoData { reason, .. }) if reason == opencode::NO_SESSION)
            ));
            assert!(
                seen.iter()
                    .any(|(h, st)| *h == Harness::Opencode && st.is_loading()),
                "mientras pregunta, «consultando»"
            );
            assert!(base.join("opencode.ran").exists());
        }
        // agy no, hasta que se pide.
        assert!(until(&rx, &mut seen, |s| last(s, Harness::Antigravity).is_some()));
        assert!(matches!(
            last(&seen, Harness::Antigravity),
            Some(AgentState::NoData { last: None, .. })
        ));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!base.join("agy.ran").exists());
        me.send(LimitsCmd::Refresh { antigravity: true }).unwrap();
        assert!(until(&rx, &mut seen, |s| matches!(
            last(s, Harness::Antigravity),
            Some(AgentState::Ready(_))
        )));
        assert!(base.join("agy.ran").exists());
        let Some(AgentState::Ready(u)) = last(&seen, Harness::Antigravity) else {
            unreachable!()
        };
        assert_eq!(u.windows[0].pct.map(f64::round), Some(60.0));
        // Queda guardado para la próxima vez.
        assert_eq!(
            store::load(&base.join("usage"), Harness::Antigravity),
            Some(u)
        );
    }

    #[test]
    fn agents_installed_with_claunch_open_start_being_read() {
        let base = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-instalados-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // Al arrancar no hay ningún agente instalado.
        let sources = vec![
            (Harness::Antigravity, base.join("gemini")),
            (Harness::Pi, base.join("pi")),
        ];
        let cfg = ScanConfig {
            sources,
            usage: true,
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        let (me, cmds) = mpsc::channel();
        let runner = Runner::new(&cfg, tx, me.clone(), base.join("usage"));
        std::thread::spawn(move || runner.run(cmds));
        // La `r` general los encuentra; Codex está desactivado (sin carpeta en `sources`).
        let agy = fake_agent(&base, "agy", "{}");
        let installed = BTreeMap::from([
            (Harness::Codex, vec!["codex".to_string()]),
            (Harness::Antigravity, agy),
            (Harness::Pi, vec!["pi".to_string()]),
        ]);
        me.send(LimitsCmd::Installed(installed)).unwrap();
        let mut seen = Vec::new();
        assert!(until(&rx, &mut seen, |s| [
            Harness::Antigravity,
            Harness::Pi
        ]
        .iter()
        .all(|h| s.iter().any(|(x, _)| x == h))));
        assert!(seen.iter().any(|(h, st)| *h == Harness::Antigravity
            && matches!(st, AgentState::NoData { last: None, .. })));
        assert!(!seen.iter().any(|(h, _)| *h == Harness::Codex));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !base.join("agy.ran").exists(),
            "agy sigue siendo solo a petición"
        );
    }

    #[test]
    fn nothing_starts_with_show_usage_off() {
        let (tx, rx) = mpsc::channel();
        let cfg = ScanConfig {
            sources: vec![(Harness::Claude, PathBuf::from("no-existe"))],
            usage: false,
            ..Default::default()
        };
        assert!(spawn(&cfg, &tx).is_none());
        assert!(rx.try_recv().is_err());
    }
}
