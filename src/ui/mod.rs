//! Bucle de la TUI.

pub mod app;
pub mod demo;
mod draw;
mod fx;
mod handoff_view;
mod integrations_view;
mod limits_view;
#[cfg(test)]
pub(crate) mod testutil;
pub mod theme;
pub mod widgets;

use std::io::{Write, stdout};
use std::time::{Duration, Instant};

use anyhow::Context;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::crossterm::{cursor, execute};

use crate::config::Config;
use crate::data::{self, ScanConfig, WorkerMsg};
use app::App;

type Term = Terminal<CrosstermBackend<std::io::Stdout>>;

fn enter() -> anyhow::Result<()> {
    enable_raw_mode()?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        cursor::Hide
    )?;
    // Título de la pestaña.
    print!("\x1b]0;❯ claunch\x07");
    stdout().flush()?;
    Ok(())
}

fn leave() {
    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
    let _ = disable_raw_mode();
}

pub fn scan_config(cfg: &Config) -> ScanConfig {
    ScanConfig {
        sources: cfg.harness_sources(),
        roots: cfg.scan_roots(),
        depth: cfg.general.scan_depth,
        exclude: cfg.general.scan_exclude.clone(),
        usage: cfg.general.show_usage,
        commands: crate::launch::Env::resolve(cfg)
            .map(|e| e.commands)
            .unwrap_or_default(),
        markers: data::live::markers_dir(),
        prompts: Some(crate::paths::prompt_index_path()),
    }
}

pub fn run() -> anyhow::Result<()> {
    let (cfg, cfg_error) = Config::load();
    crate::launch::cleanup_launch_dir();
    crate::handoff::cleanup();
    let (rx, cmd_tx) = data::spawn_worker(scan_config(&cfg));
    let app = App::new(cfg, cfg_error, Some(cmd_tx));
    run_app(app, &rx)
}

/// `claunch demo`: la interfaz con datos de ejemplo (sin leer ni escribir nada real).
pub fn run_demo() -> anyhow::Result<()> {
    let (_tx, rx) = std::sync::mpsc::channel::<WorkerMsg>();
    let mut app = demo::app();
    app.toast(
        app::ToastKind::Info,
        "Modo demo: datos de ejemplo, no se abre ni se guarda nada",
    );
    run_app(app, &rx)
}

fn run_app(mut app: App, rx: &std::sync::mpsc::Receiver<WorkerMsg>) -> anyhow::Result<()> {
    // Solo un pánico del hilo de la interfaz la termina: ese sí restaura la
    // terminal antes de imprimir. El de otro hilo (índice, límites, prompts,
    // una exportación) no para la interfaz, que seguiría dibujando sobre la
    // pantalla normal; tampoco se imprime, porque ensuciaría la pantalla
    // alternativa: va a claunch.log, solo con el sitio (el mensaje de un
    // pánico puede citar texto de una conversación).
    let ui_thread = std::thread::current().id();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            leave();
            data::limits::stop_queries();
            default_hook(info);
        } else {
            let thread = std::thread::current();
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_default();
            crate::warn_log!(
                "pánico en el hilo {} ({at})",
                thread.name().unwrap_or("sin nombre")
            );
        }
    }));
    // Por fuera del anterior: dentro de `handoff::isolated` el pánico ya se
    // convierte en un error que trata quien lo llamó, sin ensuciar el log.
    crate::handoff::quiet_isolated_panics();
    enter()?;
    let mut terminal: Term =
        Terminal::new(CrosstermBackend::new(stdout())).context("no se pudo iniciar la terminal")?;
    terminal.clear()?;
    let result = event_loop(&mut terminal, &mut app, rx);
    leave();
    // Una consulta de límites (agy tarda unos 18 s) no sobrevive a claunch:
    // su plazo lo vigila un hilo que muere con el proceso.
    data::limits::stop_queries();
    result
}

fn event_loop(
    terminal: &mut Term,
    app: &mut App,
    rx: &std::sync::mpsc::Receiver<WorkerMsg>,
) -> anyhow::Result<()> {
    let mut dirty = true;
    let mut last_draw = Instant::now();
    loop {
        while let Ok(msg) = rx.try_recv() {
            match msg {
                WorkerMsg::Progress { done, total } => app.progress = Some((done, total)),
                WorkerMsg::Catalog(c) => {
                    app.catalog = c;
                    app.loaded = true;
                    app.progress = None;
                    app.sync_lists();
                }
                WorkerMsg::RefreshComplete => {
                    if let Some(set) = app.pending_set_refresh.take() {
                        app.launch_set_after_refresh(set, false);
                    }
                }
                WorkerMsg::Live(l) => app.live = l,
                WorkerMsg::Aliases(a) => app.aliases = a,
                WorkerMsg::Limits(h, st) => {
                    app.limits.insert(h, st);
                    app.update_continuity(h);
                }
                // Con un filtro escrito, las filas que coinciden pueden cambiar.
                WorkerMsg::Prompts(p) => {
                    app.prompts = p;
                    app.sync_lists();
                }
            }
            dirty = true;
        }
        app.tick();

        let animating = app.fx.running() || app.needs_tick;
        if dirty || animating || last_draw.elapsed() > Duration::from_secs(1) {
            terminal.draw(|f| draw::draw(f, app))?;
            last_draw = Instant::now();
            dirty = false;
        }
        if app.quit {
            return Ok(());
        }
        if let Some(item) = app.run_here.take() {
            run_here(terminal, app, item)?;
            dirty = true;
            continue;
        }

        let timeout = if app.fx.running() {
            Duration::from_millis(16)
        } else if app.needs_tick {
            Duration::from_millis(90)
        } else {
            Duration::from_millis(250)
        };
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
                Event::Mouse(m) => app.on_mouse(m),
                Event::Resize(..) => {}
                _ => continue,
            }
            dirty = true;
        }
    }
}

/// Suspende la TUI, corre el harness en esta terminal y vuelve.
fn run_here(
    terminal: &mut Term,
    app: &mut App,
    item: crate::launch::LaunchItem,
) -> anyhow::Result<()> {
    let env = match &app.env {
        Ok(e) => e.clone(),
        Err(e) => {
            app.toast(app::ToastKind::Error, e.clone());
            return Ok(());
        }
    };
    leave();
    let title = item.title.clone();
    let result = env.run_here(&item);
    enter()?;
    terminal.clear()?;
    match result {
        Ok(code) => app.toast(
            app::ToastKind::Info,
            format!("Volviste de {title} (salida {code})"),
        ),
        Err(e) => app.toast(
            app::ToastKind::Error,
            format!("No se pudo abrir aquí: {e:#}"),
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------- snapshot

/// `claunch snapshot <pantalla> <ancho>x<alto> <salida.html> [--demo]`: renderiza
/// con datos reales (o de ejemplo con `--demo`) a HTML para revisar el diseño en
/// un navegador o sacar capturas.
pub fn snapshot(args: &[String]) -> anyhow::Result<()> {
    use ratatui::backend::TestBackend;
    let demo = args.iter().any(|a| a == "--demo");
    let args: Vec<String> = args.iter().filter(|a| *a != "--demo").cloned().collect();
    let screen = args.first().map(String::as_str).unwrap_or("home");
    let (w, h) = args
        .get(1)
        .and_then(|s| s.split_once('x'))
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .unwrap_or((140u16, 40u16));
    let out = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "snapshot.html".into());

    let mut app = if demo {
        demo::app()
    } else {
        let (cfg, cfg_error) = Config::load();
        load_blocking(cfg, cfg_error, true)?
    };
    app.fx.enabled = false;
    // Tercer fotograma del spinner, el mismo de `widgets::spinner_icon` (con 0 ms
    // el clásico y el pulso darían «·», que no se lee como actividad).
    app.started = Instant::now()
        .checked_sub(Duration::from_millis(250))
        .unwrap_or(app.started);
    app.toasts.clear();
    app.apply_snapshot_script(screen);
    let mut terminal = Terminal::new(TestBackend::new(w, h))?;
    terminal.draw(|f| draw::draw(f, &mut app))?;
    let html = buffer_to_html(terminal.backend().buffer());
    std::fs::write(&out, html)?;
    println!("{out}");
    Ok(())
}

/// App con el catálogo completo ya indexado (sin TUI ni animaciones).
/// Con `usage`, espera también la primera lectura de los límites de los
/// agentes que se consultan solos (máx. 20 s en total; agy no, que solo se
/// consulta a petición).
fn load_blocking(cfg: Config, cfg_error: Option<String>, usage: bool) -> anyhow::Result<App> {
    let mut sc = scan_config(&cfg);
    sc.usage &= usage;
    // Estas órdenes no filtran: leer todos los historiales sería trabajo perdido.
    sc.prompts = None;
    let wait_limits = sc.usage;
    let (rx, _tx) = data::spawn_worker(sc);
    let mut app = App::new(cfg, cfg_error, None);
    app.fx.enabled = false;
    // El worker manda primero el índice en disco (si hay) y, tras reindexar
    // (siempre con mensajes de progreso), el catálogo completo.
    let mut saw_progress = false;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        anyhow::ensure!(Instant::now() < deadline, "el índice tardó más de 2 min");
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(WorkerMsg::Catalog(c)) => {
                app.catalog = c;
                app.loaded = true;
                if saw_progress {
                    break;
                }
            }
            Ok(WorkerMsg::Live(l)) => app.live = l,
            Ok(WorkerMsg::Aliases(a)) => app.aliases = a,
            Ok(WorkerMsg::Limits(h, st)) => {
                app.limits.insert(h, st);
            }
            Ok(WorkerMsg::Prompts(p)) => app.prompts = p,
            Ok(WorkerMsg::RefreshComplete) => {}
            Ok(WorkerMsg::Progress { .. }) => saw_progress = true,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("el indexador terminó sin catálogo")
            }
            Err(_) => {}
        }
    }
    let usage_deadline = Instant::now() + Duration::from_secs(20);
    let pending = |app: &App| {
        wait_limits
            && app
                .installed()
                .into_iter()
                .filter(|h| *h != crate::harness::Harness::Antigravity)
                .any(|h| {
                    app.limits
                        .get(&h)
                        .is_none_or(data::limits::AgentState::is_loading)
                })
    };
    while pending(&app) && Instant::now() < usage_deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(WorkerMsg::Limits(h, st)) => {
                app.limits.insert(h, st);
            }
            Ok(WorkerMsg::Live(l)) => app.live = l,
            Ok(WorkerMsg::Aliases(a)) => app.aliases = a,
            Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    app.sync_lists();
    Ok(app)
}

/// `claunch open <set>`: lanza el set y espera la confirmación de arranque.
pub fn open_set_headless(cfg: Config, idx: usize) -> anyhow::Result<()> {
    let name = cfg.sets[idx].name.clone();
    let mut app = load_blocking(cfg, None, false)?;
    app.toasts.clear();
    app.launch_set(idx);
    if let Some(app::Modal::Guard(g)) = &app.modal {
        for c in &g.conflicts {
            eprintln!("⚠ «{}»: {}", c.title, c.detail);
        }
        anyhow::bail!(
            "hay sesiones del set ya abiertas; ábrelo desde la TUI para elegir fork o abrir igual"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut shown = 0;
    loop {
        app.tick();
        for t in app.toasts.iter().skip(shown) {
            println!(
                "{} {}",
                match t.kind {
                    app::ToastKind::Success => "✓",
                    app::ToastKind::Error => "✕",
                    app::ToastKind::Warn => "⚠",
                    _ => "·",
                },
                t.text
            );
        }
        shown = app.toasts.len();
        if app
            .toasts
            .iter()
            .any(|t| matches!(t.kind, app::ToastKind::Success | app::ToastKind::Error))
            || app
                .toasts
                .iter()
                .any(|t| t.kind == app::ToastKind::Warn && t.text.contains("sin confirmar"))
        {
            break;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "sin confirmación de arranque para «{name}»"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    if app.toasts.iter().any(|t| t.kind == app::ToastKind::Error) {
        anyhow::bail!("no se pudo abrir «{name}»");
    }
    Ok(())
}

/// `claunch agents [--json | --installed]`: qué agentes ve claunch en este
/// equipo (si están activos, con qué ejecutable se lanzan, dónde guardan sus
/// datos y cuántas sesiones tienen). Sirve para diagnosticar por qué falta
/// alguno. `--installed` solo nombra los que se pueden lanzar, uno por línea
/// y sin indexar nada: lo usan los instaladores.
pub fn agents(args: &[String]) -> anyhow::Result<()> {
    use crate::harness::Harness;
    use crate::launch::Env;
    let json = args.iter().any(|a| a == "--json");
    let (cfg, cfg_error) = Config::load();
    // La salida puede ir a una tubería que se cierra antes (`| head`): no es un fallo.
    let mut out = stdout().lock();
    if args.iter().any(|a| a == "--installed") {
        for h in Env::resolve(&cfg)?.installed() {
            let _ = writeln!(out, "{}", h.label());
        }
        return Ok(());
    }
    if let Some(e) = &cfg_error {
        eprintln!("claunch: {e}");
    }
    let app = load_blocking(cfg.clone(), cfg_error, false)?;
    let env = app.env.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
    let rows: Vec<serde_json::Value> = Harness::ALL
        .into_iter()
        .map(|h| {
            let home = cfg.harness_home(h);
            serde_json::json!({
                "id": h.id(),
                "label": h.label(),
                "enabled": cfg.harness_enabled(h),
                "command": env.commands.get(&h),
                "problem": env.problems.get(&h),
                "install": h.info().install,
                "home": home,
                "home_exists": home.is_dir(),
                "sessions": app.catalog.sessions.iter().filter(|s| s.meta.harness == h).count(),
                "live": app.live.values().filter(|l| l.harness == h).count(),
            })
        })
        .collect();
    if json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    let _ = writeln!(
        out,
        "{:<13} {:<13} {:>8}  ejecutable y datos",
        "agente", "estado", "sesiones"
    );
    for (h, r) in Harness::ALL.into_iter().zip(&rows) {
        let enabled = r["enabled"].as_bool().unwrap_or(false);
        let command = env.commands.get(&h).map(|c| c.join(" "));
        let problem = env.problems.get(&h);
        let state = match (enabled, problem, &command) {
            (false, ..) => "desactivado",
            (true, Some(_), _) => "mal config.",
            (true, None, Some(_)) => "listo",
            (true, None, None) => "sin instalar",
        };
        let sessions = if enabled {
            r["sessions"].to_string()
        } else {
            "-".into()
        };
        let how = match (enabled, problem, command) {
            (false, ..) => format!("[harness.{}] enabled = false", h.id()),
            (true, Some(p), _) => p.clone(),
            (true, None, Some(c)) => c,
            (true, None, None) => format!("falta `{}`: {}", h.info().program, h.info().install),
        };
        let _ = writeln!(
            out,
            "{:<13} {:<13} {:>8}  {}",
            h.label(),
            state,
            sessions,
            how
        );
        let home = cfg.harness_home(h);
        let missing = if home.is_dir() { "" } else { " (no existe)" };
        let _ = writeln!(
            out,
            "{:<13} {:<13} {:>8}  datos: {}{missing}",
            "",
            "",
            "",
            crate::paths::display(&home)
        );
    }
    Ok(())
}

/// Lista sesiones indexadas con identificadores estables para scripts y agentes.
/// No incluye prompts ni argumentos de proceso; `--json` mantiene stdout como un
/// único documento JSON para poder usar el comando como interfaz de máquina.
pub fn sessions(args: &[String]) -> anyhow::Result<()> {
    let json = args.iter().any(|a| a == "--json");
    let option = |name: &str| {
        args.windows(2)
            .find(|p| p[0] == name)
            .map(|p| p[1].as_str())
    };
    let harness_filter = option("--harness")
        .map(|v| {
            crate::harness::Harness::parse(v)
                .ok_or_else(|| anyhow::anyhow!("arnés desconocido: {v}"))
        })
        .transpose()?;
    let repo_filter = option("--repo").map(crate::util::fold);
    let limit = option("--limit")
        .map(|v| {
            v.parse::<usize>()
                .map_err(|_| anyhow::anyhow!("--limit debe ser un entero positivo"))
        })
        .transpose()?
        .unwrap_or(usize::MAX);
    anyhow::ensure!(limit > 0, "--limit debe ser mayor que cero");

    let (cfg, cfg_error) = Config::load();
    if let Some(e) = &cfg_error {
        eprintln!("claunch: {e}");
    }
    let app = load_blocking(cfg, cfg_error, false)?;
    let rows: Vec<serde_json::Value> = app.catalog.sessions.iter().filter_map(|s| {
        if harness_filter.is_some_and(|h| s.meta.harness != h) { return None; }
        let repo = app.catalog.repo(&s.repo_key)?;
        if repo_filter.as_ref().is_some_and(|f| !crate::util::matches(f, &format!("{} {}", repo.name, repo.root.display()))) { return None; }
        let live = app.live.get(&s.meta.id);
        Some(serde_json::json!({
            "id": s.meta.id,
            "harness": s.meta.harness.id(),
            "title": s.meta.title(),
            "repo": {"name": repo.name, "root": repo.root, "kind": format!("{:?}", repo.kind).to_lowercase()},
            "cwd": s.launch_cwd,
            "cwd_exists": s.cwd_exists,
            "branch": s.meta.git_branch,
            "model": s.meta.model,
            "entrypoint": s.meta.entrypoint,
            "started_ms": s.meta.started_ms,
            "last_activity_ms": s.meta.mtime_ms,
            "process_history": {
                "set": s.process_set_name,
                "processes": s.processes.iter().map(|p| serde_json::json!({
                    "pid": p.pid,
                    "parent_pid": p.parent_pid,
                    "name": p.name,
                    "set": p.set_name,
                    "started_ms": p.started_ms,
                    "first_seen_ms": p.first_seen_ms,
                    "last_seen_ms": p.last_seen_ms,
                    "state": p.state,
                    "ended_ms": p.ended_ms,
                    "exit_code": p.exit_code,
                })).collect::<Vec<_>>(),
                "events": s.process_events.iter().rev().take(100).collect::<Vec<_>>(),
            },
            "live": live.map(|l| serde_json::json!({
                "open": true,
                "state": if l.is_busy() { "working" } else if l.is_waiting() { "waiting" } else { "idle" },
                "external": l.external,
                "pid": l.pid,
                "started_ms": l.started_ms,
                "set": l.set_name,
                "processes": l.processes.iter().map(|p| serde_json::json!({
                    "pid": p.pid,
                    "parent_pid": p.parent_pid,
                    "name": p.name,
                    "set": p.set_name,
                    "started_ms": p.started_ms,
                    "first_seen_ms": p.first_seen_ms,
                    "last_seen_ms": p.last_seen_ms,
                    "state": p.state,
                    "ended_ms": p.ended_ms,
                    "exit_code": p.exit_code,
                })).collect::<Vec<_>>(),
            })).unwrap_or_else(|| serde_json::json!({"open": false, "state": "closed"})),
            "continued_to": s.handoff.to.iter().map(|h| h.id()).collect::<Vec<_>>(),
            "continued_from": s.handoff.from.map(|h| h.id()),
        }))
    }).take(limit).collect();

    if json {
        println!("{}", serde_json::json!({"version": 1, "sessions": rows}));
    } else {
        println!(
            "{:<12} {:<13} {:<28} {:<20} {:<12} estado",
            "arnés", "id", "título", "repo", "rama"
        );
        for r in &rows {
            let live = if r["live"]["open"] == true {
                r["live"]["state"].as_str().unwrap_or("open")
            } else {
                "cerrada"
            };
            println!(
                "{:<12} {:<13} {:<28} {:<20} {:<12} {}",
                r["harness"].as_str().unwrap_or(""),
                crate::util::truncate(r["id"].as_str().unwrap_or(""), 12),
                crate::util::truncate(r["title"].as_str().unwrap_or(""), 27),
                crate::util::truncate(r["repo"]["name"].as_str().unwrap_or(""), 19),
                crate::util::truncate(r["branch"].as_str().unwrap_or(""), 11),
                live
            );
        }
        println!("{} sesiones", rows.len());
    }
    Ok(())
}

/// Lista la configuración de sets sin abrir sus sesiones.
pub fn sets(args: &[String]) -> anyhow::Result<()> {
    let (cfg, error) = Config::load();
    if let Some(e) = error {
        anyhow::bail!("{e}");
    }
    let rows: Vec<serde_json::Value> = cfg.sets.iter().enumerate().map(|(i, set)| {
        let entries: Vec<serde_json::Value> = set.entries.iter().map(|entry| serde_json::json!({
            "repo": entry.repo,
            "cwd": entry.cwd,
            "branch": entry.branch,
            "session": String::from(entry.session.clone()),
            "harness": entry.harness.id(),
            "title": entry.title,
            "model": entry.options.model,
            "permission_mode": entry.options.permission_mode,
            "fork": entry.options.fork,
            "worktree": entry.options.worktree,
        })).collect();
        serde_json::json!({"index": i, "name": set.name, "layout": set.layout, "window": set.window, "entries": entries})
    }).collect();
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::json!({"version": 1, "sets": rows}));
    } else if rows.is_empty() {
        println!("No hay sets configurados. Usa `claunch` para crear uno.");
    } else {
        for set in &rows {
            println!(
                "{} · {} · {} entradas",
                set["name"].as_str().unwrap_or(""),
                set["layout"].as_str().unwrap_or(""),
                set["entries"].as_array().map_or(0, Vec::len)
            );
        }
    }
    Ok(())
}

fn css(c: ratatui::style::Color, fallback: &str) -> String {
    match c {
        ratatui::style::Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => fallback.to_string(),
    }
}

fn buffer_to_html(buf: &ratatui::buffer::Buffer) -> String {
    use ratatui::style::Modifier;
    // Fondo y texto salen de la paleta: así las capturas no se quedan con los
    // colores de otra versión.
    let bg = css(theme::BG, "#000");
    let fg = css(theme::TEXT, "#eee");
    let mut s = format!(
        "<!doctype html><meta charset=utf-8><style>body{{margin:0;background:{bg}}}pre{{margin:0;padding:12px;font:15px/19px 'Cascadia Mono','Cascadia Code',Consolas,monospace;color:{fg}}}span{{white-space:pre;display:inline-block;width:1ch;height:19px;overflow:visible;vertical-align:top}}span.w{{width:2ch}}</style><pre>"
    );
    let area = buf.area;
    for y in 0..area.height {
        let mut x = 0;
        while x < area.width {
            let cell = &buf[(x, y)];
            let mut style = format!(
                "color:{};background:{}",
                css(cell.fg, &fg),
                css(cell.bg, &bg)
            );
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:bold");
            }
            if cell.modifier.contains(Modifier::ITALIC) {
                style.push_str(";font-style:italic");
            }
            let sym = cell.symbol();
            let esc = sym
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let cw = unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            let class = if cw > 1 { " class=w" } else { "" };
            s.push_str(&format!("<span{class} style=\"{style}\">{esc}</span>"));
            x += cw;
        }
        s.push('\n');
    }
    s.push_str("</pre>");
    s
}
