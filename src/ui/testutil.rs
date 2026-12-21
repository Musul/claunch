//! Ayudantes de las pruebas de la interfaz: una `App` con repos y sesiones de
//! ejemplo, sin mirar el equipo, y atajos de teclado. Los usan los tests de
//! `app.rs` y los de los módulos de cada pista de la v0.5.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::{App, Modal, OptionsModal};
use crate::config::Config;
use crate::data::{Catalog, SessionMeta};
use crate::harness::Harness;
use crate::launch::{Env, LaunchItem, Placement};
use crate::{paths, util};

pub fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

pub fn ch(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

pub fn typed(app: &mut App, s: &str) {
    for c in s.chars() {
        app.on_key(ch(c));
    }
}

/// Entorno de pruebas con estos agentes «instalados», sin mirar el equipo.
pub fn test_env(installed: &[Harness]) -> Env {
    Env {
        commands: installed
            .iter()
            .map(|h| (*h, vec![h.info().program.to_string()]))
            .collect(),
        problems: Default::default(),
        git_bash: None,
        terminal: crate::launch::Terminal::Unavailable,
        self_exe: PathBuf::from("claunch"),
        general: crate::config::General::default(),
    }
}

/// Dos repos: beta (sesión s3, la más reciente) y alpha (s1, s2), con solo
/// Claude instalado.
pub fn fixture(name: &str) -> (App, PathBuf, PathBuf) {
    fixture_with(name, &[Harness::Claude], &[])
}

/// Como `fixture`, con estos agentes instalados y sesiones extra:
/// (id, harness, en beta, antigüedad en ms, título).
pub fn fixture_with(
    name: &str,
    installed: &[Harness],
    extra: &[(&str, Harness, bool, i64, &str)],
) -> (App, PathBuf, PathBuf) {
    let base = std::env::temp_dir().join("claunch-tests").join(name);
    let alpha = base.join("alpha");
    let beta = base.join("beta");
    for r in [&alpha, &beta] {
        std::fs::create_dir_all(r.join(".git")).unwrap();
    }
    let now = util::now_ms();
    let meta = |id: &str, harness: Harness, cwd: &Path, age: i64, title: &str| SessionMeta {
        harness,
        id: id.into(),
        file: base.join(format!("{id}.jsonl")),
        mtime_ms: now - age,
        cwd: Some(cwd.to_string_lossy().into_owned()),
        ai_title: Some(title.into()),
        has_messages: true,
        prompts: 3,
        ..Default::default()
    };
    let mut metas = vec![
        meta("s1", Harness::Claude, &alpha, 3_600_000, "Primera alfa"),
        meta("s2", Harness::Claude, &alpha, 7_200_000, "Segunda alfa"),
        meta("s3", Harness::Claude, &beta, 600_000, "Beta reciente"),
    ];
    for (id, harness, in_beta, age, title) in extra {
        metas.push(meta(
            id,
            *harness,
            if *in_beta { &beta } else { &alpha },
            *age,
            title,
        ));
    }
    let mut cfg = Config::default();
    cfg.general.animations = false;
    cfg.general.scan_roots = vec![base.to_string_lossy().into_owned()];
    let mut app = App::new(cfg, None, None);
    app.env = Ok(test_env(installed));
    app.catalog = Arc::new(Catalog::build(&metas, &[]));
    app.loaded = true;
    app.read_only = true;
    app.dry_run = Some(Vec::new());
    app.toasts.clear();
    app.sync_lists();
    (app, paths::normalize(&alpha), paths::normalize(&beta))
}

/// Los cinco agentes instalados y, además de las de Claude, una sesión de
/// Codex en beta (x1, la más reciente de todas) y una de Pi en alpha (p1).
pub fn mixed(name: &str) -> (App, PathBuf, PathBuf) {
    fixture_with(
        name,
        &Harness::ALL,
        &[
            ("x1", Harness::Codex, true, 300_000, "Codex en beta"),
            ("p1", Harness::Pi, false, 900_000, "Pi en alfa"),
        ],
    )
}

pub fn options(app: &App) -> &OptionsModal {
    match &app.modal {
        Some(Modal::Options(m)) => m,
        _ => panic!("se esperaba el modal de opciones"),
    }
}

/// Lanzamientos registrados (las pruebas no abren nada).
pub fn launched(app: &App) -> &Vec<(Vec<LaunchItem>, Placement, bool)> {
    app.dry_run.as_ref().unwrap()
}

/// Dibuja la app en un terminal de prueba de `w`×`h`, sin animaciones.
pub fn render(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    app.fx.enabled = false;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| super::draw::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

/// Texto de la fila `y` de un buffer (las celdas anchas ocupan una sola vez).
pub fn row_text(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}
