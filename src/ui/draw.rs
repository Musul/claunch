//! Dibujo de pantallas, modales y avisos.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, List, ListItem, ListState as RatatuiListState, Paragraph, Wrap,
};

use super::app::*;
use super::theme::{self, *};
use super::widgets::{self, ListState, clip, split_line};
use crate::config::{PaneArrangement, SessionRef, SetLayout};
use crate::data::graph::{Graph, Status};
use crate::data::{RootKind, Session};
use crate::harness::Harness;
use crate::{launch, paths, util};

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    f.buffer_mut().set_style(area, Style::new().bg(BG).fg(TEXT));
    app.hits.clear();
    app.needs_tick = false;
    app.flash_rect = None;
    if area.width < 64 || area.height < 18 {
        let p = Paragraph::new(vec![
            Line::from(Span::styled("❯ claunch", bold(ACCENT))),
            Line::from(Span::styled(
                format!(
                    "Agranda la terminal (mín. 64×18, ahora {}×{})",
                    area.width, area.height
                ),
                dim(),
            )),
        ]);
        f.render_widget(p, widgets::centered(area, 50, 3));
        return;
    }
    let [header, crumb, body, footer] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_header(f, app, header);
    draw_crumb(f, app, crumb);
    let body = body.inner(Margin::new(1, 0));

    let mut stack = std::mem::take(&mut app.stack);
    match stack.last_mut() {
        None => draw_home(f, app, body),
        Some(Screen::Repo {
            key,
            list,
            filter,
            pick,
        }) => draw_repo(f, app, body, key, list, filter, pick.is_some()),
        Some(Screen::PickRepo { list, filter, .. }) => draw_pick(f, app, body, list, filter),
        Some(Screen::SetEditor { set, row, name }) => draw_editor(f, app, body, *set, *row, name),
        Some(Screen::Map { sel, window, set }) => {
            draw_map(f, app, body, sel, *window, set.as_deref())
        }
        Some(Screen::Chat { row }) => draw_chat(f, app, body, *row),
    }
    app.stack = stack;
    draw_footer(f, app, footer);

    app.fx.intro(body);
    app.fx.screen(body);
    let flash = app.flash_rect;
    app.fx.flash(flash);
    draw_toasts(f, app, area);
    if app.modal.is_some() {
        widgets::scrim(f.buffer_mut(), area);
        draw_modal(f, app, area);
    }
    app.fx.process(f.buffer_mut(), area);
}

fn draw_chat(f: &mut Frame, app: &mut App, area: Rect, selected_row: usize) {
    let [nav, conversation] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)]).areas(area);
    let mut items = app
        .chat
        .conversations
        .iter()
        .map(|chat| {
            let mut spans = vec![
                Span::styled(
                    "codex  ",
                    Style::new().fg(theme::harness_color(Harness::Codex)),
                ),
                Span::raw(chat.title.chars().take(26).collect::<String>()),
            ];
            if chat.unread_coordination > 0 {
                spans.push(Span::styled(
                    format!("  ●{}", chat.unread_coordination),
                    Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(" [abierto]", faint()));
            }
            ListItem::new(Line::from(spans))
        })
        .collect::<Vec<_>>();
    let sessions = app
        .catalog
        .sessions
        .iter()
        .filter(|session| {
            !app.chat
                .conversations
                .iter()
                .any(|chat| chat.thread_id.as_deref() == Some(session.meta.id.as_str()))
        })
        .take(300)
        .collect::<Vec<_>>();
    items.extend(sessions.iter().map(|session| {
        let tag = session.meta.harness.tag();
        let title = session.meta.title();
        let name = if title.chars().count() > 34 {
            format!("{}…", title.chars().take(31).collect::<String>())
        } else {
            title.to_string()
        };
        let support = if session.meta.harness == Harness::Codex {
            "[chat]"
        } else {
            "[externo]"
        };
        ListItem::new(Line::from(vec![
            Span::styled(
                format!("{tag:<7}"),
                Style::new().fg(theme::harness_color(session.meta.harness)),
            ),
            Span::raw(name),
            Span::styled(format!(" {support}"), faint()),
        ]))
    }));
    let mut state = RatatuiListState::default();
    if !items.is_empty() {
        state.select(Some(selected_row.min(items.len() - 1)));
    }
    let count = items.len();
    let nav_block = Block::bordered().title(" Chats y sesiones ");
    let nav_inner = nav_block.inner(nav);
    f.render_stateful_widget(
        List::new(items)
            .block(nav_block)
            .highlight_style(Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD)),
        nav,
        &mut state,
    );
    if app.modal.is_none() && count > 0 {
        app.hits.push(Hit {
            list: ListId::ChatRows,
            rect: nav_inner,
            idx: None,
            offset: 0,
            item_h: 1,
            count,
        });
    }

    let [transcript, composer, status_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(5),
        Constraint::Length(2),
    ])
    .areas(conversation);
    if let Some(chat) = app.chat.selected() {
        let title = format!(" {} · {} ", chat.title, chat.cwd.display());
        let mut lines = Vec::new();
        if chat.coordination_tasks_loaded {
            lines.push(Line::from(Span::styled(
                format!("Tareas del set · {}", chat.coordination_tasks.len()),
                bold(AMBER),
            )));
            if chat.coordination_tasks.is_empty() {
                lines.push(Line::from(Span::styled("Sin tareas asignadas.", faint())));
            }
            for task in chat.coordination_tasks.iter().take(12) {
                let status = match task.status.as_str() {
                    "todo" => "pendiente",
                    "in_progress" => "en curso",
                    "blocked" => "bloqueada",
                    "done" => "lista",
                    other => other,
                };
                let handoff = if task.pending_handoff {
                    task.pending_handoff_to
                        .as_deref()
                        .map(|destination| match destination.split_once(" · ") {
                            Some((name, harness)) => {
                                format!(" · espera de recepción por {name} ({harness})")
                            }
                            None => format!(" · espera de recepción por {destination}"),
                        })
                        .unwrap_or_else(|| " · espera de recepción".to_string())
                } else {
                    String::new()
                };
                lines.push(Line::from(format!(
                    "· [{status}] {} — {}{handoff}",
                    task.title, task.assignee
                )));
            }
            if chat.coordination_tasks.len() > 12 {
                lines.push(Line::from(Span::styled(
                    format!("… y {} tareas más", chat.coordination_tasks.len() - 12),
                    faint(),
                )));
            }
            lines.push(Line::raw(""));
        }
        lines.extend(
            chat.messages
                .iter()
                .enumerate()
                .flat_map(|(index, message)| {
                    let translation_failed = chat.translation_failed(index);
                    let strict_translation = app.cfg.language.auto_translate
                        && (message.role == chat.assistant_role
                            || message.role.starts_with("Set · "))
                        && chat.show_translation
                        && message.translation.is_none()
                        && !translation_failed;
                    let displayed = if strict_translation {
                        "Respuesta original oculta mientras se traduce. Pulsa v para verla."
                    } else if chat.show_translation {
                        message.translation.as_deref().unwrap_or(&message.text)
                    } else {
                        &message.text
                    };
                    let role = if strict_translation {
                        format!("{} · traducción pendiente", message.role)
                    } else if translation_failed && chat.show_translation {
                        format!("{} · traducción falló; original", message.role)
                    } else if chat.show_translation && message.translation.is_some() {
                        format!("{} · traducción", message.role)
                    } else {
                        message.role.clone()
                    };
                    std::iter::once(Line::from(Span::styled(format!("{role}:"), bold(ACCENT))))
                        .chain(displayed.lines().map(|line| Line::from(line.to_string())))
                        .chain(std::iter::once(Line::raw("")))
                }),
        );
        let max_scroll = lines
            .len()
            .saturating_sub(transcript.height.saturating_sub(2) as usize);
        let scroll = max_scroll
            .saturating_sub(app.chat.scroll)
            .min(u16::MAX as usize) as u16;
        f.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(title))
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            transcript,
        );
        let composer_text = if app.chat.compose.is_empty() {
            "Escribe un mensaje…"
        } else {
            &app.chat.compose
        };
        f.render_widget(
            Paragraph::new(composer_text)
                .block(Block::bordered().title(" Mensaje · Ctrl+Enter agrega línea "))
                .wrap(Wrap { trim: false }),
            composer,
        );
        let (process_status, processes_running) = chat_process_status(
            &app.live,
            &app.catalog,
            &chat.executions,
            chat.thread_id.as_deref(),
            status_area.width as usize,
        );
        if processes_running {
            app.needs_tick = true;
        }
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(chat.status.as_str(), dim())),
                Line::from(Span::styled(
                    util::truncate(&process_status, status_area.width as usize),
                    faint(),
                )),
            ]),
            status_area,
        );
    } else {
        f.render_widget(Paragraph::new(vec![
            Line::from(Span::styled("Chat centralizado", bold(ACCENT))),
            Line::raw(""),
            Line::raw("Elige una sesión Codex para reanudarla o pulsa n para crear una nueva."),
            Line::raw("Claude, OpenCode, Antigravity y Pi siguen disponibles en su terminal mientras se implementan sus adaptadores."),
        ]).block(Block::bordered().title(" Conversación ")).wrap(Wrap { trim: true }), transcript);
        f.render_widget(
            Paragraph::new("n nuevo Codex · Enter abrir · i integrar · Esc volver")
                .block(Block::bordered().title(" Mensaje ")),
            composer,
        );
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(app.chat.status.as_str(), dim())),
                Line::from(Span::styled("Procesos: selecciona una sesión", faint())),
            ]),
            status_area,
        );
    }
}

fn chat_process_status(
    live_sessions: &HashMap<String, crate::data::LiveSession>,
    catalog: &crate::data::Catalog,
    executions: &[crate::chat::CommandExecution],
    thread_id: Option<&str>,
    width: usize,
) -> (String, bool) {
    let Some(thread_id) = thread_id else {
        return (
            "Procesos: esperando identificación de la sesión".into(),
            false,
        );
    };
    let live = live_sessions.get(thread_id);
    let archived = catalog.session(thread_id);
    let processes = live
        .map(|session| session.processes.as_slice())
        .filter(|processes| !processes.is_empty())
        .or_else(|| archived.map(|session| session.processes.as_slice()))
        .unwrap_or_default();
    let running = processes
        .iter()
        .filter(|process| process.state == "running")
        .count();
    let lost_on_restart = processes
        .iter()
        .filter(|process| {
            archived
                .is_some_and(|session| process_lost_on_restart(&session.process_events, process))
        })
        .count();
    let latest_execution = executions
        .iter()
        .rev()
        .find(|execution| matches!(execution.status.as_str(), "inProgress" | "running"))
        .or_else(|| executions.last());
    if processes.is_empty() {
        if let Some(execution) = latest_execution {
            return (
                command_execution_label(execution, width),
                matches!(execution.status.as_str(), "inProgress" | "running"),
            );
        }
        return ("Procesos observados: ninguno".into(), false);
    }
    let mut recent = processes.iter().rev().take(3).map(|process| {
        let state = match process.state.as_str() {
            "running" => "activo",
            "ended"
                if archived.is_some_and(|session| {
                    process_lost_on_restart(&session.process_events, process)
                }) =>
            {
                "proceso local perdido al reiniciar; remoto sin comprobar"
            }
            "ended" => "finalizó",
            "detached" => "separado",
            _ => process.state.as_str(),
        };
        let exit = process
            .exit_code
            .map(|code| format!(" · exit {code}"))
            .unwrap_or_default();
        let activity_ms = if process.state == "ended" {
            process.ended_ms.unwrap_or(process.last_seen_ms)
        } else {
            process.last_seen_ms
        };
        let activity_label = if process.state == "ended" {
            "fin"
        } else {
            "visto"
        };
        let activity_time = util::relative_time(activity_ms, util::now_ms());
        format!(
            "{} {state} · pid {}{exit} · {activity_label} {activity_time}",
            process.name, process.pid,
        )
    });
    let first = recent.next().unwrap_or_default();
    let details = std::iter::once(first)
        .chain(recent)
        .collect::<Vec<_>>()
        .join(" | ");
    if let Some(execution) = latest_execution {
        (
            command_execution_label(execution, width),
            running > 0 || matches!(execution.status.as_str(), "inProgress" | "running"),
        )
    } else {
        (
            format!(
                "Procesos observados: {details} · {lost_on_restart} procesos locales perdidos al reiniciar; estado remoto sin comprobar"
            ),
            running > 0,
        )
    }
}

fn process_lost_on_restart(
    events: &[crate::data::process_history::ProcessEvent],
    process: &crate::data::live::TrackedProcess,
) -> bool {
    events.iter().rev().any(|event| {
        event.kind == "local_process_lost_after_host_restart"
            && event.pid == process.pid
            && event.process_start == process.proc_start
    })
}

fn command_execution_label(execution: &crate::chat::CommandExecution, width: usize) -> String {
    let state = match execution.status.as_str() {
        "inProgress" | "running" => "ejecutándose",
        "completed" if execution.exit_code.is_some_and(|code| code != 0) => "falló",
        "completed" => "finalizó",
        "failed" => "falló",
        "declined" => "rechazado",
        "interrupted" => "interrumpido",
        other => other,
    };
    let exit = execution
        .exit_code
        .map(|code| format!(" · exit {code}"))
        .unwrap_or_default();
    let duration = execution
        .duration_ms
        .map(|ms| format!(" · {:.1}s", ms as f64 / 1000.0))
        .unwrap_or_default();
    let prefix = "Comando: ";
    let observed = execution
        .ended_ms
        .or(execution.started_ms)
        .map(|ms| format!(" · {}", util::relative_time(ms, util::now_ms())))
        .unwrap_or_default();
    let suffix = format!(" · {state}{exit}{duration}{observed}");
    let command_width = width
        .saturating_sub(util::width(prefix))
        .saturating_sub(util::width(&suffix));
    format!(
        "{prefix}{}{suffix}",
        util::truncate(&execution.command, command_width)
    )
}

// ---------------------------------------------------------------- marco

fn draw_header(f: &mut Frame, app: &mut App, area: Rect) {
    let shimmer = app.fx.shimmer_phase();
    let logo_area = Rect::new(
        area.x + 2,
        area.y,
        widgets::LOGO_WIDTH.min(area.width.saturating_sub(2)),
        3,
    );
    widgets::logo(f.buffer_mut(), logo_area, shimmer);

    let w = area.width.saturating_sub(widgets::LOGO_WIDTH + 4) as usize;
    let x = area.x + widgets::LOGO_WIDTH + 2;
    let right = |spans: Vec<Span<'static>>| {
        let width: usize = spans.iter().map(|s| s.width()).sum();
        let mut v = vec![Span::raw(" ".repeat(w.saturating_sub(width)))];
        v.extend(spans);
        Line::from(v)
    };
    let ms = app.started.elapsed().as_millis();
    let used = |v: &[Span<'static>]| v.iter().map(|s| s.width()).sum::<usize>();

    // Línea 0: aviso de bypass (prioritario) y estado: error, indexado o rótulo.
    let mut l0: Vec<Span<'static>> = Vec::new();
    let bypass_on = matches!(&app.bypass, Ok(b) if b.enabled);
    if bypass_on {
        l0.push(Span::styled(
            " ⚠ bypass global ",
            Style::new().fg(BG).bg(AMBER).add_modifier(Modifier::BOLD),
        ));
    }
    if bypass_on && used(&l0) + 18 <= w {
        l0.push(Span::styled("  B para cambiar", faint()));
    }
    let status: Vec<Span<'static>> = match app.progress {
        Some((d, t)) if d < t => {
            let mut v = vec![Span::styled(
                format!("  {} indexando ", widgets::spinner(ms)),
                accent(),
            )];
            v.extend(widgets::progress(d, t, 14));
            v.push(Span::styled(format!(" {d}/{t}"), faint()));
            v
        }
        _ if !app.loaded => vec![Span::styled(
            format!("  {} cargando…", widgets::spinner(ms)),
            accent(),
        )],
        _ => match (&app.env, &app.cfg_error) {
            (Err(_), _) => vec![Span::styled("  ⚠ entorno de arranque inválido", bold(RED))],
            (_, Some(_)) => vec![Span::styled("  ⚠ config.toml inválido", bold(AMBER))],
            _ => super::limits_view::status_tail(app, w.saturating_sub(used(&l0))),
        },
    };
    if !app.loaded || matches!(app.progress, Some((d, t)) if d < t) {
        app.needs_tick = true;
    }
    if used(&l0) + used(&status) <= w {
        l0.extend(status);
    }

    // Línea 1: límites de uso (`limits_view`). Línea 2: conteos y sesiones en vivo.
    let usage = super::limits_view::row(app, w, ms);
    let counts = count_spans(app, w, ms);
    let lines = match usage {
        Some(u) => vec![right(l0), right(u), right(counts)],
        None => vec![right(l0), right(counts), Line::raw("")],
    };
    if w > 10 {
        f.render_widget(Paragraph::new(lines), Rect::new(x, area.y, w as u16, 3));
    }
    // Filete con degradado marfil → borde.
    let y = area.y + 3;
    for i in 0..area.width {
        let t = i as f32 / area.width.max(1) as f32;
        let color = theme::lerp(ACCENT, BORDER, (t * 1.6).min(1.0));
        if let Some(cell) = f.buffer_mut().cell_mut((area.x + i, y)) {
            cell.set_symbol("─").set_fg(color);
        }
    }
}

/// Conteos de la cabecera: repos, sesiones, activas, trabajando y en espera.
/// Recorta por la izquierda si no cabe (los indicadores en vivo se quedan).
fn count_spans(app: &mut App, w: usize, ms: u128) -> Vec<Span<'static>> {
    let c = &app.catalog;
    let live = app.live.len();
    let busy = app.live.values().filter(|l| l.is_busy()).count();
    let waiting = app.live.values().filter(|l| l.is_waiting()).count();
    let sep = || Span::styled("  ·  ", faint());
    let mut live_part = vec![
        Span::styled(
            "● ",
            Style::new().fg(if live > 0 { GREEN } else { TEXT_FAINT }),
        ),
        Span::styled(live.to_string(), bold(TEXT)),
        Span::styled(if live == 1 { " activa" } else { " activas" }, faint()),
        sep(),
    ];
    if busy > 0 {
        app.needs_tick = true;
        live_part.push(Span::styled(
            format!("{} ", widgets::spinner(ms)),
            bold(AMBER),
        ));
        live_part.push(Span::styled(busy.to_string(), bold(AMBER)));
        live_part.push(Span::styled(" trabajando", Style::new().fg(AMBER)));
    } else {
        live_part.push(Span::styled(
            format!("{} 0 trabajando", widgets::spinner_icon()),
            faint(),
        ));
    }
    if waiting > 0 {
        live_part.push(sep());
        live_part.push(Span::styled("◐ ", bold(AMBER)));
        live_part.push(Span::styled(waiting.to_string(), bold(TEXT)));
        live_part.push(Span::styled(
            if waiting == 1 {
                " espera respuesta"
            } else {
                " esperan respuesta"
            },
            faint(),
        ));
    }
    let mut full = vec![
        Span::styled(c.repos.len().to_string(), bold(TEXT)),
        Span::styled(" repos", faint()),
        sep(),
        Span::styled(c.sessions.len().to_string(), bold(TEXT)),
        Span::styled(" sesiones", faint()),
        sep(),
    ];
    full.extend(live_part.iter().cloned());
    let width = |v: &[Span<'static>]| v.iter().map(|s| s.width()).sum::<usize>();
    if width(&full) <= w { full } else { live_part }
}

fn draw_crumb(f: &mut Frame, app: &App, area: Rect) {
    let parts = app.screen_name();
    let mut spans = vec![Span::raw("  ")];
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ›  ", faint()));
        }
        let last = i == parts.len() - 1;
        spans.push(Span::styled(
            p.clone(),
            if last { bold(TEXT) } else { dim() },
        ));
    }
    let now = jiff::Zoned::now();
    const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
    const MONTHS: [&str; 12] = [
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
    ];
    let clock = format!(
        "{} {} {} · {:02}:{:02}  ",
        DAYS[now.weekday().to_monday_zero_offset() as usize],
        now.day(),
        MONTHS[(now.month() - 1) as usize],
        now.hour(),
        now.minute()
    );
    let line = split_line(
        spans,
        vec![Span::styled(clock, faint())],
        area.width as usize,
    );
    f.render_widget(Paragraph::new(line), area);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let mut hints: Vec<(&str, &str)> = match (&app.modal, app.stack.last()) {
        (Some(Modal::Usage(m)), _) => super::limits_view::panel_hints(app, m),
        (Some(Modal::Handoff(m)), _) => super::handoff_view::modal_hints(app, m),
        (Some(Modal::BranchPicker(_)), _) => vec![
            ("↑↓", "rama"),
            ("/", "buscar"),
            ("r", "actualizar"),
            ("⏎", "anclar"),
            ("esc", "volver"),
        ],
        (Some(Modal::Proposals(_)), _) => vec![
            ("↑↓", "propuesta"),
            ("a", "aprobar y abrir"),
            ("d", "rechazar"),
            ("r", "actualizar"),
            ("esc", "volver"),
        ],
        (Some(Modal::TaskBoard(m)), _) if m.assigning => {
            vec![("↑↓", "responsable"), ("⏎", "asignar"), ("esc", "cancelar")]
        }
        (Some(Modal::TaskBoard(_)), _) => vec![
            ("↑↓", "tarea"),
            ("a", "reasignar"),
            ("1-4", "cambiar estado"),
            ("esc", "volver al chat"),
        ],
        (Some(Modal::OutputLog(_)), _) => vec![
            ("↑↓", "desplazar"),
            ("r", "actualizar salida"),
            ("esc", "cerrar"),
        ],
        (Some(Modal::Language(_)), _) => vec![
            ("↑↓", "campo"),
            ("←→/espacio", "activar"),
            ("tab", "siguiente"),
            ("enter", "guardar"),
            ("esc", "cancelar"),
        ],
        (Some(Modal::Options(m)), _) => {
            let mut v = vec![("↑↓", "campo"), ("←→", "cambiar"), ("⏎", "confirmar")];
            // Solo donde se aplican los predeterminados: una sesión nueva.
            if m.defaults.is_some() {
                v.push(("ctrl+s", "predeterminado"));
            }
            v.push(("esc", "cancelar"));
            v
        }
        (Some(Modal::Guard(g)), _) => {
            let mut v = if g.can_fork {
                vec![("f", "fork"), ("a", "abrir igual")]
            } else {
                vec![("a", "abrir igual")]
            };
            if g.choices().contains(&GuardChoice::Continue) {
                v.push(("c", "continuar en…"));
            }
            v.push(("esc", "cancelar"));
            v
        }
        (Some(Modal::Confirm(_)), _) => vec![
            ("s", "sí"),
            ("n", "no"),
            ("←→", "elegir"),
            ("⏎", "confirmar"),
        ],
        (Some(Modal::Help), _) => vec![("cualquier tecla", "cerrar")],
        (None, None) => match app.home.focus {
            Panel::Sets => vec![
                ("↑↓", "mover"),
                ("⏎", "abrir set"),
                ("m", "mapa del set"),
                ("M", "mapa general"),
                ("e", "editar"),
                ("n", "nuevo"),
                ("d", "borrar"),
                ("P", "propuestas"),
                ("L", "idioma"),
                ("⇥", "panel"),
                ("/", "filtrar"),
                ("?", "ayuda"),
                ("q", "salir"),
            ],
            _ => {
                let mut v = vec![
                    ("↑↓", "mover"),
                    ("⏎", "abrir"),
                    ("o", "opciones"),
                    ("i", "chat central"),
                    ("⇥", "panel"),
                    ("/", "filtrar"),
                    ("m", "mapa del set"),
                    ("M", "mapa general"),
                    ("n", "nuevo set"),
                    ("P", "propuestas"),
                    ("L", "idioma"),
                ];
                // El bypass global es de Claude Code: sin él solo se ofrece para apagarlo.
                if app.installed().contains(&Harness::Claude)
                    || app.bypass.as_ref().is_ok_and(|b| b.enabled)
                {
                    v.push(("B", "bypass"));
                }
                v.extend([("?", "ayuda"), ("q", "salir")]);
                v
            }
        },
        (None, Some(Screen::Repo { pick, .. })) => {
            let mut v = if pick.is_some() {
                vec![
                    ("↑↓", "mover"),
                    ("⏎", "elegir"),
                    ("/", "filtrar"),
                    ("esc", "volver"),
                ]
            } else {
                vec![
                    ("↑↓", "mover"),
                    ("⏎", "abrir"),
                    ("o", "opciones"),
                    ("i", "chat central"),
                    ("/", "filtrar"),
                    ("r", "refrescar"),
                    ("esc", "volver"),
                ]
            };
            // Con varios agentes, ⇥ elige el de «Nueva sesión».
            if app.installed().len() > 1 {
                let at = v.iter().position(|(k, _)| *k == "/").unwrap_or(v.len());
                v.insert(at, ("⇥", "agente"));
            }
            v
        }
        (None, Some(Screen::PickRepo { .. })) => vec![
            ("↑↓", "mover"),
            ("⏎", "elegir repo"),
            ("/", "filtrar"),
            ("esc", "volver"),
        ],
        (None, Some(Screen::Map { .. })) => {
            vec![
                ("↑↓", "elegir sesión"),
                ("⏎", "ir al repo"),
                ("t", "ventana de tiempo"),
                ("g", "mapa general"),
                ("r", "refrescar"),
                ("esc", "volver"),
            ]
        }
        (None, Some(Screen::Chat { .. })) => vec![
            ("↑↓", "sesiones"),
            ("⏎", "abrir Codex"),
            ("o", "abrir externo"),
            ("n", "nuevo chat"),
            ("t", "tareas del set"),
            ("P", "propuestas del set"),
            ("Ctrl+⏎", "nueva línea"),
            ("⏎", "enviar"),
            ("Ctrl+x", "interrumpir"),
            ("v", "original/traducción"),
            ("a/d", "aprobar/rechazar"),
            ("esc", "volver"),
        ],
        (None, Some(Screen::SetEditor { row, set, .. })) => {
            let entry_selected = app
                .editor_rows(*set)
                .get(*row)
                .is_some_and(|r| matches!(r, EdRow::Entry(_)));
            let mut v = vec![
                ("↑↓", "mover"),
                ("←→", "cambiar"),
                ("⏎", "editar/abrir"),
                ("a", "añadir"),
            ];
            if entry_selected {
                v.extend([("b", "anclar rama"), ("p", "elegir principal")]);
            }
            v.extend([("⇧↑↓", "reordenar"), ("d", "quitar"), ("esc", "volver")]);
            v
        }
    };
    // Atajos de la v0.5 (límites, traspaso): delante de «?» o, si no hay, de
    // «esc». En Inicio, delante del mapa o de «n»: el pie se corta por la
    // derecha y ahí no se verían a 100 columnas.
    if app.modal.is_none() {
        let home = app.stack.is_empty();
        for extra in [
            super::limits_view::footer_hint(app),
            super::handoff_view::footer_hint(app),
        ]
        .into_iter()
        .flatten()
        {
            let before = |key: &str| hints.iter().position(|(k, _)| *k == key);
            let first = if home {
                before("m").or_else(|| before("n"))
            } else {
                None
            };
            let at = first
                .or_else(|| before("?"))
                .or_else(|| before("esc"))
                .unwrap_or(hints.len());
            hints.insert(at, extra);
        }
    }
    f.render_widget(Paragraph::new(widgets::key_hints(&hints, area.width)), area);
}

fn filter_title(base: &str, count: usize, filter: &Filter, focused: bool) -> Block<'static> {
    let mut block = widgets::panel(base, Some(count), focused);
    if filter.editing || !filter.text().is_empty() {
        let mut spans = vec![Span::styled(" / ", accent())];
        spans.extend(filter.input.spans(filter.editing, "filtrar…", 28));
        spans.push(Span::raw(" "));
        block = block.title_bottom(Line::from(spans));
    }
    block
}

// ---------------------------------------------------------------- filas

fn live_icon(app: &mut App, id: &str) -> Option<Span<'static>> {
    let l = app.live.get(id)?;
    if l.is_busy() {
        app.needs_tick = true;
        Some(Span::styled(
            format!("{} ", widgets::spinner(app.started.elapsed().as_millis())),
            bold(AMBER),
        ))
    } else if l.is_waiting() {
        Some(Span::styled("◐ ", bold(AMBER)))
    } else {
        Some(Span::styled("● ", Style::new().fg(GREEN)))
    }
}

/// Columnas que se guardan, como mínimo, para el trozo del prompt por el que
/// casa una fila (sin las comillas).
const HIT_MIN: usize = 24;

/// Las dos líneas de una fila de sesión. `filter` es el de la lista (para
/// enseñar el prompt por el que casó).
fn session_lines(
    app: &mut App,
    s: &Session,
    selected: bool,
    width: u16,
    show_repo: bool,
    filter: &str,
) -> Vec<Line<'static>> {
    let w = width as usize;
    let now = app.now_ms();
    let mut left = Vec::new();
    if let Some(icon) = live_icon(app, &s.meta.id) {
        left.push(icon);
    }
    left.extend(external_badge(app, &s.meta.id));
    let title_style = if selected { bold(TEXT) } else { text() };
    left.push(Span::styled(s.meta.title().to_string(), title_style));
    let time = Span::styled(
        util::relative_time(s.meta.mtime_ms, now),
        if selected { dim() } else { faint() },
    );
    // Cada fila dice de qué agente es, aunque todas sean del mismo.
    let right = vec![
        Span::styled(
            s.meta.harness.tag(),
            Style::new().fg(theme::harness_color(s.meta.harness)),
        ),
        Span::raw("  "),
        time,
    ];
    let tw = right.iter().map(|s| s.width()).sum::<usize>() + 2;
    let l1 = split_line(clip(left, w.saturating_sub(tw)), right, w);

    let sep = || Span::styled("  ·  ", Style::new().fg(BORDER));
    let mut meta: Vec<Span<'static>> = Vec::new();
    let push = |meta: &mut Vec<Span<'static>>, s: Span<'static>| {
        if !meta.is_empty() {
            meta.push(sep());
        }
        meta.push(s);
    };
    // Una marca de traspaso puede tener varios tramos (un color por agente).
    for group in super::handoff_view::badges(app, s) {
        if !meta.is_empty() {
            meta.push(sep());
        }
        meta.extend(group);
    }
    if show_repo && let Some(r) = app.catalog.repo(&s.repo_key) {
        push(
            &mut meta,
            Span::styled(r.name.clone(), Style::new().fg(ACCENT_SOFT)),
        );
    }
    if !s.cwd_exists {
        push(&mut meta, Span::styled("⚠ carpeta no existe", bold(RED)));
    }
    // Lo demás, de más a menos importante.
    let mut extra = Vec::new();
    if let Some(b) = &s.meta.git_branch {
        extra.push(Span::styled(format!("⎇ {b}"), dim()));
    }
    if let Some(wt) = &s.worktree {
        extra.push(Span::styled(
            format!("worktree {wt}"),
            Style::new().fg(ACCENT_SOFT),
        ));
    }
    if let Some(sub) = &s.subpath {
        extra.push(Span::styled(format!("▸ {sub}"), dim()));
    }
    let (surface, color) = theme::entrypoint(s.meta.entrypoint.as_deref().unwrap_or(""));
    if !surface.is_empty() && !show_repo {
        extra.push(Span::styled(surface, Style::new().fg(color)));
    }
    if !show_repo {
        if let Some(m) = &s.meta.model {
            extra.push(Span::styled(m.clone(), dim()));
        }
        extra.push(Span::styled(format!("{} prompts", s.meta.prompts), faint()));
        // Sin archivo propio (sesiones guardadas en una base de datos) no hay tamaño.
        if s.meta.size > 0 {
            extra.push(Span::styled(util::human_size(s.meta.size), faint()));
        }
    }
    // El verde queda para estados: un PR abierto no es una sesión activa.
    if let Some(pr) = s.meta.pr_number {
        extra.push(Span::styled(format!("PR #{pr}"), dim()));
    }
    // Una fila que casa con el filtro solo por un prompt tiene que enseñar ese
    // trozo, que dice por qué está en la lista: se le guarda sitio y los
    // metadatos que no quepan con él se quedan fuera.
    let reserve = if app.hidden_word(s, filter).is_some() {
        HIT_MIN + 2 + 5
    } else {
        0
    };
    for span in extra {
        let used: usize = meta.iter().map(|s| s.width()).sum();
        if reserve > 0 && used + 5 + span.width() + reserve > w {
            continue;
        }
        push(&mut meta, span);
    }
    let used: usize = meta.iter().map(|s| s.width()).sum();
    let room = w.saturating_sub(used + 5);
    if room > 12 {
        // Si la fila casa con el filtro solo por un prompt, ese prompt (algo más
        // visible: dice por qué está ahí); si no, el último, solo en la lista de un repo.
        let hit = app.prompt_excerpt(s, filter, room - 2);
        let last = || {
            s.meta
                .last_prompt
                .as_deref()
                .filter(|p| !show_repo && Some(*p) != s.meta.first_prompt.as_deref())
                .map(|p| util::truncate(p, room - 2))
        };
        let color = if hit.is_some() { TEXT_DIM } else { TEXT_FAINT };
        if let Some(p) = hit.or_else(last) {
            meta.push(sep());
            meta.push(Span::styled(
                format!("«{p}»"),
                Style::new().fg(color).add_modifier(Modifier::ITALIC),
            ));
        }
    }
    vec![l1, Line::from(clip(meta, w))]
}

/// Marca «ext» de una sesión abierta fuera de claunch, junto al icono de
/// sesión viva (ver docs/sesiones-externas.md).
fn external_badge(app: &App, id: &str) -> Option<Span<'static>> {
    app.live
        .get(id)
        .filter(|l| l.external)
        .map(|_| Span::styled("ext ", faint()))
}

fn repo_lines(app: &App, i: usize, selected: bool, width: u16) -> Vec<Line<'static>> {
    let r = &app.catalog.repos[i];
    let w = width as usize;
    let now = app.now_ms();
    let mut left = vec![Span::styled(
        r.name.clone(),
        if selected { bold(TEXT) } else { text() },
    )];
    let live = r
        .sessions
        .iter()
        .filter(|&&s| app.live.contains_key(&app.catalog.sessions[s].meta.id))
        .count();
    if live > 0 {
        left.push(Span::styled(format!("  ● {live}"), Style::new().fg(GREEN)));
    }
    if r.kind == RootKind::Folder {
        left.push(Span::styled("  carpeta", faint()));
    }
    if !r.exists {
        left.push(Span::styled("  no existe", bold(RED)));
    }
    let time = Span::styled(
        util::relative_time(r.last_activity_ms, now),
        if selected { dim() } else { faint() },
    );
    let tw = time.width() + 2;
    let l1 = split_line(clip(left, w.saturating_sub(tw)), vec![time], w);
    let parent = r.root.parent().map(paths::display).unwrap_or_default();
    let n = r.sessions.len();
    let count = match n {
        0 => "sin sesiones".to_string(),
        1 => "1 sesión".to_string(),
        n => format!("{n} sesiones"),
    };
    let count_w = util::width(&count) + 5;
    let l2 = vec![
        Span::styled(
            util::truncate_left(&parent, w.saturating_sub(count_w)),
            faint(),
        ),
        Span::styled("  ·  ", Style::new().fg(BORDER)),
        Span::styled(count, dim()),
    ];
    vec![l1, Line::from(clip(l2, w))]
}

fn set_lines(app: &App, row: Option<usize>, selected: bool, width: u16) -> Vec<Line<'static>> {
    let w = width as usize;
    let Some(i) = row else {
        return vec![
            Line::from(Span::styled("+ Nuevo set", bold(ACCENT))),
            Line::from(clip(
                vec![Span::styled(
                    "Varias sesiones de golpe: pestañas, paneles o ventanas",
                    faint(),
                )],
                w,
            )),
        ];
    };
    let s = &app.cfg.sets[i];
    let n = s.entries.len();
    let right = vec![Span::styled(
        format!("{} · {}", s.layout.short(), n),
        if selected { dim() } else { faint() },
    )];
    let rw = right.iter().map(|s| s.width()).sum::<usize>() + 2;
    let l1 = split_line(
        clip(
            vec![
                Span::styled("◆ ", accent()),
                Span::styled(s.name.clone(), if selected { bold(TEXT) } else { text() }),
            ],
            w - rw,
        ),
        right,
        w,
    );
    let names: Vec<String> = s
        .entries
        .iter()
        .map(|e| entry_label(e, &app.catalog))
        .collect();
    let l2 = if names.is_empty() {
        "vacío: e para añadir sesiones".to_string()
    } else {
        names.join("  +  ")
    };
    vec![l1, Line::from(clip(vec![Span::styled(l2, faint())], w))]
}

fn register(app: &mut App, list: ListId, inner: Rect, offset: usize, item_h: u16, count: usize) {
    app.hits.push(Hit {
        list,
        rect: inner,
        idx: None,
        offset,
        item_h,
        count,
    });
}

/// Rectángulo de la fila seleccionada (para el destello al lanzar).
fn selected_rect(inner: Rect, st: &ListState, item_h: u16) -> Option<Rect> {
    let slot = st.idx.checked_sub(st.offset)? as u16;
    let y = inner.y + slot * item_h;
    (y + item_h <= inner.bottom())
        .then(|| Rect::new(inner.x, y, inner.width.saturating_sub(1), item_h))
}

// ---------------------------------------------------------------- inicio

fn draw_home(f: &mut Frame, app: &mut App, area: Rect) {
    let wide = area.width >= 104;
    if wide {
        let [left, right] = Layout::horizontal([Constraint::Fill(11), Constraint::Fill(9)])
            .spacing(1)
            .areas(area);
        let [top, bottom] =
            Layout::vertical([Constraint::Fill(3), Constraint::Fill(2)]).areas(right);
        draw_panel(f, app, Panel::Repos, left);
        draw_panel(f, app, Panel::Recents, top);
        draw_panel(f, app, Panel::Sets, bottom);
    } else {
        let [tabs, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        let mut spans = vec![];
        for (i, p) in Panel::ALL.iter().enumerate() {
            let on = *p == app.home.focus;
            spans.push(Span::styled(
                format!(" {} {} ", i + 1, p.title()),
                if on {
                    Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    dim()
                },
            ));
            spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), tabs);
        let focus = app.home.focus;
        draw_panel(f, app, focus, rest);
    }
}

fn draw_panel(f: &mut Frame, app: &mut App, p: Panel, area: Rect) {
    let focused = app.home.focus == p && app.modal.is_none();
    let filter = if app.home.focus == p {
        app.home.filter.clone()
    } else {
        Filter::default()
    };
    let ft = filter.text().to_string();
    match p {
        Panel::Repos => {
            let rows = app.repo_rows(&ft);
            let keys: Vec<String> = rows
                .iter()
                .map(|&i| app.catalog.repos[i].key.clone())
                .collect();
            app.home.repos.sync(&keys);
            let block = filter_title(p.title(), rows.len(), &filter, focused);
            f.render_widget(block, area);
            if rows.is_empty() {
                empty(
                    f,
                    area,
                    if app.loaded {
                        "Sin repos. Revisa general.scan_roots en config.toml"
                    } else {
                        "Buscando repos…"
                    },
                );
                return;
            }
            let mut st = std::mem::take(&mut app.home.repos);
            let (inner, off) = widgets::draw_list(f, area, &mut st, rows.len(), 2, |i, sel, w| {
                repo_lines(app, rows[i], sel, w)
            });
            if focused {
                app.flash_rect = selected_rect(inner, &st, 2);
            }
            app.home.repos = st;
            register(app, ListId::Panel(p), inner, off, 2, rows.len());
        }
        Panel::Recents => {
            let rows = app.recent_rows(&ft);
            let keys: Vec<String> = rows
                .iter()
                .map(|&i| app.catalog.sessions[i].meta.id.clone())
                .collect();
            app.home.recents.sync(&keys);
            f.render_widget(filter_title(p.title(), rows.len(), &filter, focused), area);
            if rows.is_empty() {
                empty(
                    f,
                    area,
                    if app.loaded {
                        "Aún no hay sesiones"
                    } else {
                        "Cargando sesiones…"
                    },
                );
                return;
            }
            let mut st = std::mem::take(&mut app.home.recents);
            let sessions = app.catalog.clone();
            let (inner, off) = widgets::draw_list(f, area, &mut st, rows.len(), 2, |i, sel, w| {
                session_lines(app, &sessions.sessions[rows[i]], sel, w, true, &ft)
            });
            if focused {
                app.flash_rect = selected_rect(inner, &st, 2);
            }
            app.home.recents = st;
            register(app, ListId::Panel(p), inner, off, 2, rows.len());
        }
        Panel::Sets => {
            let rows = app.set_rows(&ft);
            let keys: Vec<String> = rows
                .iter()
                .map(|r| r.map(|i| i.to_string()).unwrap_or_else(|| "+".into()))
                .collect();
            app.home.sets.sync(&keys);
            f.render_widget(
                filter_title(p.title(), app.cfg.sets.len(), &filter, focused),
                area,
            );
            let mut st = std::mem::take(&mut app.home.sets);
            let (inner, off) = widgets::draw_list(f, area, &mut st, rows.len(), 2, |i, sel, w| {
                set_lines(app, rows[i], sel, w)
            });
            if focused {
                app.flash_rect = selected_rect(inner, &st, 2);
            }
            app.home.sets = st;
            register(app, ListId::Panel(p), inner, off, 2, rows.len());
        }
    }
}

fn empty(f: &mut Frame, area: Rect, msg: &str) {
    let inner = area.inner(Margin::new(2, 1));
    f.render_widget(
        Paragraph::new(Span::styled(msg.to_string(), faint())).wrap(Wrap { trim: true }),
        inner,
    );
}

// ---------------------------------------------------------------- repo

fn draw_repo(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    key: &str,
    list: &mut ListState,
    filter: &Filter,
    pick: bool,
) {
    let Some(repo) = app.catalog.repo(key).cloned() else {
        empty(f, area, "El repo ya no está en el índice (esc para volver)");
        return;
    };
    let [head, rest] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(area);
    let live = repo
        .sessions
        .iter()
        .filter(|&&s| app.live.contains_key(&app.catalog.sessions[s].meta.id))
        .count();
    let mut l1 = vec![Span::raw(" "), Span::styled(repo.name.clone(), bold(TEXT))];
    if repo.kind == RootKind::Folder {
        l1.push(Span::styled("  carpeta sin git", faint()));
    }
    if live > 0 {
        l1.push(Span::styled(
            format!("   ● {live} activa{}", if live == 1 { "" } else { "s" }),
            Style::new().fg(GREEN),
        ));
    }
    let l2 = vec![
        Span::raw(" "),
        Span::styled(paths::display(&repo.root), faint()),
    ];
    f.render_widget(Paragraph::new(vec![Line::from(l1), Line::from(l2)]), head);

    let rows = app.session_rows(key, filter.text(), pick);
    list.sync(&app.sess_keys(&rows));
    let title = if pick {
        "Elige la sesión para el set"
    } else {
        "Sesiones"
    };
    let n = rows
        .iter()
        .filter(|r| matches!(r, SessRow::Session(_)))
        .count();
    f.render_widget(filter_title(title, n, filter, app.modal.is_none()), rest);
    let catalog = app.catalog.clone();
    let root = paths::display(&repo.root);
    // Agente de «Nueva sesión»: se nombra siempre; ⇥ lo cambia si hay más de uno.
    let installed = app.installed();
    let agent = app.new_session_harness();
    let choose = installed.len() > 1;
    let agent_spans = |spans: &mut Vec<Span<'static>>| {
        spans.push(Span::styled("  ·  ", Style::new().fg(BORDER)));
        spans.push(Span::styled(
            agent.label(),
            bold(theme::harness_color(agent)),
        ));
        if !installed.contains(&agent) {
            spans.push(Span::styled("  sin instalar", bold(RED)));
        }
    };
    let (inner, off) =
        widgets::draw_list(f, rest, list, rows.len(), 2, |i, sel, w| match rows[i] {
            SessRow::New => {
                let mut l1 = vec![
                    Span::styled("✦ ", bold(ACCENT)),
                    Span::styled("Nueva sesión", bold(if sel { ACCENT_SOFT } else { ACCENT })),
                ];
                agent_spans(&mut l1);
                let hint = if choose {
                    vec![Span::styled("⇥ cambia de agente", faint())]
                } else {
                    Vec::new()
                };
                let sub = if pick {
                    "Una sesión desde cero cada vez que abras el set".to_string()
                } else {
                    format!("{} desde cero en {root}", agent.label())
                };
                vec![
                    split_line(l1, hint, w as usize),
                    Line::from(clip(vec![Span::styled(sub, faint())], w as usize)),
                ]
            }
            SessRow::Latest => {
                let mut l1 = vec![
                    Span::styled("↻ ", bold(ACCENT)),
                    Span::styled(
                        "Última sesión de este repo",
                        bold(if sel { ACCENT_SOFT } else { ACCENT }),
                    ),
                ];
                agent_spans(&mut l1);
                let sub = format!(
                    "Se elige al abrir el set: siempre la más reciente de {}",
                    agent.label()
                );
                vec![
                    Line::from(clip(l1, w as usize)),
                    Line::from(clip(vec![Span::styled(sub, faint())], w as usize)),
                ]
            }
            SessRow::Session(s) => {
                session_lines(app, &catalog.sessions[s], sel, w, false, filter.text())
            }
        });
    if app.modal.is_none() {
        app.flash_rect = selected_rect(inner, list, 2);
    }
    register(app, ListId::Sessions, inner, off, 2, rows.len());
}

fn draw_pick(f: &mut Frame, app: &mut App, area: Rect, list: &mut ListState, filter: &Filter) {
    let rows = app.repo_rows(filter.text());
    let keys: Vec<String> = rows
        .iter()
        .map(|&i| app.catalog.repos[i].key.clone())
        .collect();
    list.sync(&keys);
    f.render_widget(
        filter_title("Elige el repo", rows.len(), filter, app.modal.is_none()),
        area,
    );
    let (inner, off) = widgets::draw_list(f, area, list, rows.len(), 2, |i, sel, w| {
        repo_lines(app, rows[i], sel, w)
    });
    register(app, ListId::PickRepos, inner, off, 2, rows.len());
}

// ---------------------------------------------------------------- editor de sets

fn draw_editor(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    set: usize,
    row: usize,
    name: &super::widgets::TextInput,
) {
    let Some(s) = app.cfg.sets.get(set).cloned() else {
        return;
    };
    let rows = app.editor_rows(set);
    let wide = area.width >= 100;
    let (left, right) = if wide {
        let [l, r] = Layout::horizontal([Constraint::Fill(3), Constraint::Fill(2)])
            .spacing(1)
            .areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    let block = widgets::panel("Set", None, app.modal.is_none());
    let inner = block.inner(left).inner(Margin::new(1, 0));
    f.render_widget(block, left);

    let mut y = inner.y;
    let w = inner.width as usize;
    for (i, r) in rows.iter().enumerate() {
        let focused = i == row && app.modal.is_none();
        let h: u16 = match r {
            EdRow::Entry(_) => 2,
            EdRow::Open => 3,
            EdRow::Add => 2,
            _ => 1,
        };
        let gap_before = matches!(r, EdRow::Entry(0) | EdRow::Add | EdRow::Open)
            || (matches!(r, EdRow::Add) && s.entries.is_empty());
        if gap_before {
            y += 1;
        }
        if matches!(r, EdRow::Entry(0)) || (matches!(r, EdRow::Add) && s.entries.is_empty()) {
            if y < inner.bottom() {
                let label = format!("Sesiones · {}", s.entries.len());
                f.render_widget(
                    Paragraph::new(Span::styled(label, bold(TEXT_DIM))),
                    Rect::new(inner.x, y, inner.width, 1),
                );
            }
            y += 1;
        }
        if y + h > inner.bottom() {
            break;
        }
        let rect = Rect::new(inner.x, y, inner.width, h);
        app.hits.push(Hit {
            list: ListId::SetRows,
            rect,
            idx: Some(i),
            offset: 0,
            item_h: h,
            count: rows.len(),
        });
        if focused && !matches!(r, EdRow::Open) {
            f.buffer_mut().set_style(rect, Style::new().bg(SURFACE_HI));
        }
        let gutter = if focused {
            Span::styled("▌ ", accent())
        } else {
            Span::raw("  ")
        };
        let label = |t: &'static str| {
            Span::styled(
                format!("{t:<10}"),
                if focused { bold(ACCENT) } else { dim() },
            )
        };
        let cyc = |v: &str| {
            if focused {
                vec![
                    Span::styled("‹ ", accent()),
                    Span::styled(v.to_string(), bold(TEXT)),
                    Span::styled(" ›", accent()),
                ]
            } else {
                vec![Span::styled(v.to_string(), text())]
            }
        };
        let lines: Vec<Line> = match r {
            EdRow::Name => {
                let mut v = vec![gutter, label("Nombre")];
                v.extend(name.spans(focused, "nombre del set", w.saturating_sub(14)));
                vec![Line::from(v)]
            }
            EdRow::Layout => {
                let mut v = vec![gutter, label("Diseño")];
                v.extend(cyc(s.layout.label()));
                vec![Line::from(v)]
            }
            EdRow::Window => {
                let mut v = vec![gutter, label("Ventana")];
                v.extend(cyc(s.window.label()));
                if s.layout == SetLayout::Windows {
                    v.push(Span::styled("  (no aplica a ventanas separadas)", faint()));
                }
                vec![Line::from(v)]
            }
            EdRow::PaneArrangement => {
                let mut v = vec![gutter, label("Paneles")];
                v.extend(cyc(s.pane_arrangement.label()));
                vec![Line::from(v)]
            }
            EdRow::PaneMainSize => {
                let mut v = vec![gutter, label("Principal")];
                v.extend(cyc(&format!("{}%", s.pane_main_size)));
                vec![Line::from(v)]
            }
            EdRow::Entry(ei) => {
                let e = &s.entries[*ei];
                let title = entry_label(e, &app.catalog);
                let color = theme::parse_hex(&app.entry_color(e)).unwrap_or(ACCENT);
                let l1 = vec![
                    gutter.clone(),
                    Span::styled(format!("{} ", ei + 1), faint()),
                    Span::styled("■ ", Style::new().fg(color)),
                    Span::styled(title, if focused { bold(TEXT) } else { text() }),
                ];
                let what = match &e.session {
                    SessionRef::New => "nueva cada vez".to_string(),
                    SessionRef::Latest => "última al abrir".to_string(),
                    SessionRef::Id(id) => {
                        let ok = app.catalog.session(id).is_some();
                        format!(
                            "{}{}",
                            &id[..id.len().min(8)],
                            if ok { "" } else { " ⚠ no encontrada" }
                        )
                    }
                };
                // El agente siempre, también Claude (el de una sesión concreta es el suyo).
                let mut meta = vec![app.entry_harness(e).label().to_string(), what];
                if e.lead {
                    meta.push("★ principal".into());
                }
                // La shell solo se elige en Windows.
                if cfg!(windows) {
                    meta.push(
                        e.options
                            .shell
                            .unwrap_or(app.cfg.general.default_shell)
                            .label()
                            .to_string(),
                    );
                }
                if let Some(m) = &e.options.model {
                    meta.push(m.clone());
                }
                if let Some(p) = &e.options.permission_mode {
                    meta.push(p.clone());
                }
                if e.options.fork {
                    meta.push("fork".into());
                }
                if let Some(branch) = &e.branch {
                    meta.push(format!("rama {branch}"));
                }
                let dir = paths::display(&e.launch_dir());
                meta.push(dir);
                let l2 = vec![
                    Span::raw(if focused { "▌   " } else { "    " }).style(accent()),
                    Span::styled(meta.join("  ·  "), faint()),
                ];
                vec![Line::from(clip(l1, w)), Line::from(clip(l2, w))]
            }
            EdRow::Add => vec![
                Line::from(vec![gutter, Span::styled("+ Añadir sesión", bold(ACCENT))]),
                Line::from(Span::styled(
                    "    elige repo y sesión (o nueva / última)",
                    faint(),
                )),
            ],
            EdRow::Open => {
                let n = s.entries.len();
                let label = format!(
                    "  ▶  Abrir set · {n} {}  ",
                    if n == 1 { "sesión" } else { "sesiones" }
                );
                let style = if focused {
                    Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::new()
                        .fg(ACCENT)
                        .bg(ACCENT_BG)
                        .add_modifier(Modifier::BOLD)
                };
                let bw = util::width(&label) as u16;
                let btn = Rect::new(inner.x + 2, y + 1, bw.min(inner.width.saturating_sub(2)), 1);
                f.render_widget(Paragraph::new(Span::styled(label, style)), btn);
                if focused {
                    app.flash_rect = Some(btn);
                }
                let estimate = app.set_context_estimate(set);
                let context_text = if app.demo {
                    "contexto estimado omitido en demo".to_string()
                } else {
                    format!(
                        "contexto aprox. ~{} tokens por miembro · {} acumulados",
                        compact_tokens(
                            estimate
                                .entries
                                .iter()
                                .map(|e| e.current_total())
                                .max()
                                .unwrap_or(0)
                        ),
                        compact_tokens(estimate.current_total()),
                    )
                };
                f.render_widget(
                    Paragraph::new(Span::styled(
                        util::truncate(&context_text, inner.width.saturating_sub(4) as usize),
                        faint(),
                    )),
                    Rect::new(inner.x + 2, y + 2, inner.width.saturating_sub(2), 1),
                );
                vec![]
            }
        };
        if !lines.is_empty() {
            f.render_widget(Paragraph::new(lines), rect);
        }
        y += h;
    }
    if let Some(r) = right {
        draw_layout_preview(f, app, r, set, &s);
    }
}

/// Diagrama de cómo quedará el set (Windows Terminal o tmux).
fn draw_layout_preview(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    set_idx: usize,
    s: &crate::config::SessionSet,
) {
    let block = widgets::panel("Vista previa", None, false);
    let inner = block.inner(area).inner(Margin::new(1, 0));
    f.render_widget(block, area);
    let titles: Vec<(String, ratatui::style::Color)> = s
        .entries
        .iter()
        .map(|e| {
            let c = theme::parse_hex(&app.entry_color(e)).unwrap_or(ACCENT);
            (entry_label(e, &app.catalog), c)
        })
        .collect();
    if titles.is_empty() {
        empty(f, area, "Añade sesiones para ver el diseño");
        return;
    }
    let terminal = app.env.as_ref().ok().map(|e| &e.terminal);
    let mut caption = match s.layout {
        SetLayout::Tabs => format!(
            "{} pestañas en {}",
            titles.len(),
            s.window.label().to_lowercase()
        ),
        SetLayout::Panes => format!(
            "{} paneles en una pestaña ({})",
            titles.len(),
            s.window.label().to_lowercase()
        ),
        SetLayout::Windows if cfg!(windows) => {
            format!("{} ventanas de Windows Terminal", titles.len())
        }
        SetLayout::Windows => format!("{} ventanas", titles.len()),
    };
    if s.layout == SetLayout::Panes {
        caption.push_str(&format!(" · {}", s.pane_arrangement.label().to_lowercase()));
        if matches!(
            s.pane_arrangement,
            PaneArrangement::MainLeft | PaneArrangement::MainTop
        ) {
            caption.push_str(&format!(" {}%", s.pane_main_size));
        }
    }
    // Sin tmux, los emuladores de Linux solo abren ventanas sueltas.
    if matches!(terminal, Some(launch::Terminal::Emulator(_)))
        && s.layout != SetLayout::Windows
        && titles.len() > 1
    {
        caption.push_str(" · sin tmux se abren en ventanas separadas");
    }
    let context_height = (s.entries.len().min(5) as u16 + 4).min(inner.height.saturating_sub(3));
    let [cap, canvas, context] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(context_height),
    ])
    .areas(inner);
    f.render_widget(Paragraph::new(Span::styled(caption, faint())), cap);
    let canvas = Rect::new(canvas.x, canvas.y, canvas.width, canvas.height.min(12));
    let grid_rects = |area: Rect, count: usize| {
        let grid = launch::pane_grid(count);
        let cols = Layout::horizontal(vec![Constraint::Fill(1); grid.len()]).split(area);
        let mut rects = Vec::with_capacity(count);
        for (c, rows) in grid.iter().enumerate() {
            let cells = Layout::vertical(vec![Constraint::Fill(1); *rows]).split(cols[c]);
            rects.extend(cells.iter().copied());
        }
        rects
    };
    let boxed =
        |f: &mut Frame, r: Rect, title: &str, color: ratatui::style::Color, active: bool| {
            if r.width < 4 || r.height < 2 {
                return;
            }
            let b = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(if active {
                    color
                } else {
                    theme::lerp(color, SURFACE, 0.45)
                }))
                .style(Style::new().bg(SURFACE));
            let ir = b.inner(r);
            f.render_widget(b, r);
            if ir.height > 0 {
                let t = util::truncate(title, ir.width.saturating_sub(1) as usize);
                let y = ir.y + ir.height.saturating_sub(1) / 2;
                f.render_widget(
                    Paragraph::new(Span::styled(t, if active { bold(TEXT) } else { dim() }))
                        .alignment(ratatui::layout::Alignment::Center),
                    Rect::new(ir.x, y, ir.width, 1),
                );
            }
        };
    match s.layout {
        SetLayout::Panes => {
            let mut rects = Vec::with_capacity(titles.len());
            match s.pane_arrangement {
                PaneArrangement::Tiled => rects = grid_rects(canvas, titles.len()),
                PaneArrangement::Columns => {
                    rects.extend(
                        Layout::horizontal(vec![Constraint::Fill(1); titles.len()])
                            .split(canvas)
                            .iter()
                            .copied(),
                    );
                }
                PaneArrangement::Rows => {
                    rects.extend(
                        Layout::vertical(vec![Constraint::Fill(1); titles.len()])
                            .split(canvas)
                            .iter()
                            .copied(),
                    );
                }
                PaneArrangement::MainLeft if titles.len() > 1 => {
                    let [main, rest] = Layout::horizontal([
                        Constraint::Percentage(s.pane_main_size as u16),
                        Constraint::Fill(1),
                    ])
                    .areas(canvas);
                    rects.push(main);
                    rects.extend(grid_rects(rest, titles.len() - 1));
                }
                PaneArrangement::MainTop if titles.len() > 1 => {
                    let [main, rest] = Layout::vertical([
                        Constraint::Percentage(s.pane_main_size as u16),
                        Constraint::Fill(1),
                    ])
                    .areas(canvas);
                    rects.push(main);
                    rects.extend(grid_rects(rest, titles.len() - 1));
                }
                PaneArrangement::MainLeft | PaneArrangement::MainTop => {
                    rects.push(canvas);
                }
            }
            for (i, rect) in rects.into_iter().enumerate() {
                let (title, color) = &titles[i];
                boxed(f, rect, title, *color, i == 0);
            }
        }
        SetLayout::Tabs => {
            let [strip, body] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(canvas);
            let mut spans = Vec::new();
            for (i, (t, c)) in titles.iter().enumerate() {
                let label = format!(" {} ", util::truncate(t, 16));
                let st = if i == 0 {
                    Style::new().fg(BG).bg(*c).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(*c).bg(SURFACE_HI)
                };
                spans.push(Span::styled(label, st));
                spans.push(Span::raw(" "));
            }
            f.render_widget(
                Paragraph::new(Line::from(clip(spans, strip.width as usize))),
                strip,
            );
            boxed(f, body, &titles[0].0, titles[0].1, true);
        }
        SetLayout::Windows => {
            let n = titles.len().min(6) as u16;
            let bw = canvas.width.saturating_sub(3 * (n - 1)).max(10);
            let bh = canvas.height.saturating_sub(n - 1).clamp(3, 7);
            for i in (0..n).rev() {
                let r = Rect::new(
                    canvas.x + i * 3,
                    canvas.y + i,
                    bw.min(canvas.width - i * 3),
                    bh,
                );
                f.render_widget(ratatui::widgets::Clear, r);
                let (t, c) = &titles[i as usize];
                boxed(f, r, t, *c, i == 0);
            }
        }
    }
    draw_context_estimate(f, app, context, set_idx);
}

fn compact_tokens(tokens: usize) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn draw_context_estimate(f: &mut Frame, app: &mut App, area: Rect, set_idx: usize) {
    if area.height == 0 {
        return;
    }
    if app.demo {
        f.render_widget(
            Paragraph::new(Span::styled("Contexto estimado · omitido en demo", faint())),
            area,
        );
        return;
    }
    let estimate = app.set_context_estimate(set_idx);
    let mut lines = vec![Line::from(Span::styled(
        "Contexto aproximado por sesión",
        bold(ACCENT),
    ))];
    for entry in estimate
        .entries
        .iter()
        .take(area.height.saturating_sub(4) as usize)
    {
        let text = format!(
            "{} · {}  instr {}/{} · skills {} / {} · MCP {} / ~{} · total ~{}",
            util::truncate(&entry.label, 12),
            entry.harness.tag(),
            entry.instruction_files,
            compact_tokens(entry.instruction_tokens),
            entry.skills,
            compact_tokens(entry.skill_catalog_tokens),
            entry.mcp_servers,
            compact_tokens(entry.mcp_tokens),
            compact_tokens(entry.current_total()),
        );
        lines.push(Line::from(Span::styled(
            util::truncate(&text, area.width as usize),
            faint(),
        )));
    }
    lines.push(Line::from(Span::styled(
        format!(
            "Set ~{} acumulados · skills completas hasta ~{} bajo demanda",
            compact_tokens(estimate.current_total()),
            compact_tokens(estimate.skills_full_total())
        ),
        dim(),
    )));
    lines.push(Line::from(Span::styled(
        "Heurística ≈1 token/3.5 caracteres; no incluye prompt base ni historial",
        dim(),
    )));
    if estimate.entries.iter().any(|e| e.mcp_servers > 0) {
        lines.push(Line::from(Span::styled(
            "MCP ~500 tokens/servidor · no se ejecuta · excluye prompt base/historial",
            dim(),
        )));
    }
    f.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------- mapa

/// Arista «caliente»: hubo un mensaje hace menos de esto (se anima).
const HOT_MS: i64 = 120_000;

/// Colores de los mensajes del mapa: (reciente, de hace un rato, resaltado).
/// Van en el color de Claude porque solo sus sesiones se escriben entre sí: es
/// un dato de ese agente, no la marca de claunch.
fn map_colors() -> (
    ratatui::style::Color,
    ratatui::style::Color,
    ratatui::style::Color,
) {
    let claude = theme::harness_color(Harness::Claude);
    (
        claude,
        theme::lerp(claude, BG, 0.2),
        theme::lerp(claude, HIGHLIGHT, 0.55),
    )
}

fn status_icon(st: Status, ms: u128) -> (String, Style) {
    match st {
        Status::Busy => (widgets::spinner(ms).to_string(), bold(AMBER)),
        Status::Waiting => ("◐".into(), bold(AMBER)),
        Status::Idle => ("●".into(), Style::new().fg(GREEN)),
        Status::Closed => ("○".into(), faint()),
        Status::Remote => ("◇".into(), dim()),
        Status::Unknown => ("·".into(), faint()),
    }
}

fn status_word(st: Status) -> &'static str {
    match st {
        Status::Busy => "trabajando",
        Status::Waiting => "espera respuesta",
        Status::Idle => "inactiva",
        Status::Closed => "cerrada",
        Status::Remote => "otra máquina",
        Status::Unknown => "sin identificar",
    }
}

/// Centros de las fichas (en celdas, relativos a `area`). Los grafos pequeños
/// forman grupos compactos; los más grandes se expanden y se separan si se pisan.
/// `sizes`: ancho y alto de cada ficha.
fn map_layout(sizes: &[(f64, f64)], area: Rect) -> Vec<(f64, f64)> {
    let n = sizes.len();
    let (w, h) = (area.width as f64, area.height as f64);
    let (cx, cy) = (w / 2.0, h / 2.0);
    if n == 1 {
        return vec![(cx, cy)];
    }
    let max_w = sizes.iter().map(|s| s.0).fold(0.0, f64::max);
    let compactness = match n {
        2 => 0.0,
        3 => 0.38,
        4..=6 => 0.68,
        _ => 1.0,
    };
    let rx = (((w - max_w) / 2.0 - 1.0).max(1.0)) * compactness;
    let ry = (((h - 2.0) / 2.0 - 0.5).max(1.0)) * compactness;
    let stagger = n > 10;
    let mut pos: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            if n == 2 {
                let gap = 3.0;
                let span = (sizes[0].0 + sizes[1].0) / 2.0 + gap;
                return (cx + if i == 0 { -span / 2.0 } else { span / 2.0 }, cy);
            }
            let a = -std::f64::consts::FRAC_PI_2 + std::f64::consts::TAU * i as f64 / n as f64;
            let k = if stagger && i % 2 == 1 { 0.55 } else { 1.0 };
            (cx + rx * k * a.cos(), cy + ry * k * a.sin())
        })
        .collect();
    let clamp = |p: &mut (f64, f64), s: (f64, f64)| {
        p.0 = p.0.clamp(s.0 / 2.0, (w - s.0 / 2.0).max(s.0 / 2.0));
        p.1 = p.1.clamp(s.1 / 2.0, (h - s.1 / 2.0).max(s.1 / 2.0));
    };
    for _ in 0..400 {
        let mut moved = false;
        for i in 0..n {
            for j in i + 1..n {
                let (dx, dy) = (pos[j].0 - pos[i].0, pos[j].1 - pos[i].1);
                // Separación mínima: medio ancho de cada una + 2 columnas; alto + 1 fila.
                let ox = (sizes[i].0 + sizes[j].0) / 2.0 + 2.0 - dx.abs();
                let oy = (sizes[i].1 + sizes[j].1) / 2.0 + 1.0 - dy.abs();
                if ox <= 0.0 || oy <= 0.0 {
                    continue;
                }
                moved = true;
                // Empuja por el eje con menos solape (en filas cuesta el doble: celdas altas).
                if oy * 2.0 < ox {
                    let d = if dy >= 0.0 { oy / 2.0 } else { -oy / 2.0 };
                    pos[i].1 -= d;
                    pos[j].1 += d;
                } else {
                    let d = if dx >= 0.0 { ox / 2.0 } else { -ox / 2.0 };
                    pos[i].0 -= d;
                    pos[j].0 += d;
                }
                clamp(&mut pos[i], sizes[i]);
                clamp(&mut pos[j], sizes[j]);
            }
        }
        if !moved {
            break;
        }
    }
    pos
}

fn draw_map(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    sel: &mut Option<String>,
    window: usize,
    set: Option<&str>,
) {
    use ratatui::widgets::canvas::{Canvas, Line as CLine};
    let g = app.graph_for_set(window, set);
    let ms = app.started.elapsed().as_millis();
    let now = app.now_ms();
    let wlabel = MAP_WINDOWS[window.min(MAP_WINDOWS.len() - 1)].1;
    if sel.as_deref().and_then(|k| g.index_of(k)).is_none() {
        // Por defecto, la sesión con más mensajes.
        let degree = |i: usize| {
            g.edges
                .iter()
                .filter(|e| e.from == i || e.to == i)
                .map(|e| e.count)
                .sum::<u32>()
        };
        *sel = (0..g.nodes.len())
            .max_by_key(|&i| (degree(i), std::cmp::Reverse(i)))
            .map(|i| g.nodes[i].key.clone());
    }
    let si = sel.as_deref().and_then(|k| g.index_of(k));

    let wide = area.width >= 100;
    let (left, right) = if wide {
        let [l, r] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(44)])
            .spacing(1)
            .areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    let links = g.edges.len();
    let title = set.map_or_else(
        || "Mapa de sesiones".to_string(),
        |name| format!("Mapa del set · {name}"),
    );
    let mut block = widgets::panel(&title, Some(g.nodes.len()), app.modal.is_none());
    block = block.title_bottom(Line::from(vec![
        Span::styled(
            format!(
                " {links} {} ",
                if links == 1 {
                    "conexión"
                } else {
                    "conexiones"
                }
            ),
            faint(),
        ),
        Span::styled(format!("· últimas {wlabel} "), faint()),
        Span::styled("t", bold(ACCENT)),
        Span::styled(" cambia ", faint()),
    ]));
    let inner = block.inner(left).inner(Margin::new(1, 0));
    f.render_widget(block, left);

    if g.nodes.is_empty() {
        empty(
            f,
            left,
            &format!(
                "No hay sesiones activas en este momento. Las conexiones entre sets aparecen aquí mientras sus agentes estén abiertos."
            ),
        );
        if let Some(r) = right {
            draw_map_detail(f, app, r, &g, None, now, ms, wlabel);
        }
        return;
    }

    let n = g.nodes.len();
    let max_chip = (inner.width / 3).clamp(14, 30);
    let chip_ws: Vec<u16> = g
        .nodes
        .iter()
        .map(|nd| {
            let sub = util::width(&nd.sub) + if nd.subagents > 0 { 5 } else { 0 };
            ((util::width(&nd.label).max(sub) + 5) as u16)
                .clamp(12, max_chip)
                .min(inner.width)
        })
        .collect();
    let sizes: Vec<(f64, f64)> = chip_ws.iter().map(|&w| (w as f64, 5.0)).collect();
    let centers = map_layout(&sizes, inner);
    let hot_any = g.edges.iter().any(|e| now - e.last_ms < HOT_MS);
    if hot_any
        || g.nodes.iter().any(|n| n.status == Status::Busy)
        || g.edges
            .iter()
            .any(|e| matches!(e.delivery_status.as_deref(), Some("pending" | "launching")))
    {
        app.needs_tick = true;
    }

    // Aristas (braille) debajo de las fichas.
    let (cw, ch) = (inner.width as f64, inner.height as f64);
    let (hot, deep, light) = map_colors();
    let edge_color = |e: &crate::data::graph::Edge| {
        let age = now - e.last_ms;
        let touches = si.is_some_and(|s| e.from == s || e.to == s);
        if e.cross_set {
            return if touches { AMBER } else { AMBER };
        }
        if e.delegation {
            return GREEN;
        }
        if e.coordination {
            if e.delivery_error.is_some() {
                return RED;
            }
            return match e.delivery_status.as_deref() {
                Some("pending") => AMBER,
                Some("launching") => ACCENT,
                Some("delivered") => ACCENT_SOFT,
                Some("answered") | Some("linked") => GREEN,
                _ if e.delivery_error.is_some() => RED,
                _ => ACCENT_SOFT,
            };
        }
        let base = if age < HOT_MS {
            hot
        } else if age < 15 * 60_000 {
            deep
        } else if age < 3_600_000 {
            theme::lerp(deep, TEXT_FAINT, 0.5)
        } else {
            TEXT_FAINT
        };
        if touches {
            if age < HOT_MS {
                light
            } else {
                theme::lerp(base, light, 0.6)
            }
        } else {
            base
        }
    };
    let lines: Vec<CLine> = g
        .edges
        .iter()
        .map(|e| {
            let (a, b) = (centers[e.from], centers[e.to]);
            CLine::new(a.0, ch - a.1, b.0, ch - b.1, edge_color(e))
        })
        .collect();
    let canvas = Canvas::default()
        .x_bounds([0.0, cw])
        .y_bounds([0.0, ch])
        .marker(ratatui::symbols::Marker::Braille)
        .paint(|ctx| {
            for l in &lines {
                ctx.draw(l);
            }
        });
    f.render_widget(canvas, inner);

    // Paquetes en movimiento sobre las aristas calientes (del emisor al receptor).
    for e in g.edges.iter().filter(|e| now - e.last_ms < HOT_MS) {
        let (a, b) = (centers[e.from], centers[e.to]);
        for k in 0..2 {
            let t = ((ms as f64 / 1800.0) + k as f64 * 0.5).fract();
            let (x, y) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            let (cx, cy) = (inner.x + x.floor() as u16, inner.y + y.floor() as u16);
            if cx < inner.right()
                && cy < inner.bottom()
                && let Some(cell) = f.buffer_mut().cell_mut((cx, cy))
            {
                cell.set_symbol("●").set_fg(light);
            }
        }
    }

    // Fichas.
    for (i, node) in g.nodes.iter().enumerate() {
        let (x, y) = centers[i];
        let cwid = chip_ws[i];
        let left_x = (inner.x as f64 + x - cwid as f64 / 2.0)
            .round()
            .max(inner.x as f64) as u16;
        let left_x = left_x.min(inner.right().saturating_sub(cwid));
        let top = (inner.y as f64 + y - 2.5).round().max(inner.y as f64) as u16;
        let top = top.min(inner.bottom().saturating_sub(5));
        let rect = Rect::new(left_x, top, cwid, 5.min(inner.height));
        let selected = Some(i) == si;
        let bg = if selected { SURFACE_HI } else { SURFACE };
        let border = if selected { ACCENT } else { TEXT_FAINT };
        let mut sub = node.sub.clone();
        if node.subagents > 0 {
            sub = format!("↳{} · {sub}", node.subagents);
        }
        let connections: Vec<_> = g
            .edges
            .iter()
            .filter(|edge| edge.from == i || edge.to == i)
            .collect();
        let messages = connections.iter().map(|edge| edge.count).sum::<u32>();
        let (icon, istyle) = status_icon(node.status, ms);
        let status = format!(
            "{icon} {}  ·  {} conexiones  ·  {messages} mensajes",
            status_word(node.status),
            connections.len()
        );
        let content = Rect::new(left_x, top, cwid, 5.min(inner.height));
        f.render_widget(ratatui::widgets::Clear, rect);
        f.buffer_mut().set_style(rect, Style::new().bg(bg));
        f.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(border))
                .style(Style::new().bg(bg)),
            content,
        );
        let body = Rect::new(
            left_x.saturating_add(1),
            top.saturating_add(1),
            cwid.saturating_sub(2),
            3,
        );
        let tw = body.width as usize;
        let l1 = Line::from(vec![
            Span::styled(format!("{icon} "), istyle),
            Span::styled(
                util::truncate(&node.label, tw.saturating_sub(2)),
                bold(TEXT),
            ),
        ]);
        let l2 = Line::from(Span::styled(util::truncate(&sub, tw), faint()));
        let l3 = Line::from(Span::styled(util::truncate(&status, tw), dim()));
        f.render_widget(
            Paragraph::new(vec![l1, l2, l3]).style(Style::new().bg(bg)),
            body,
        );
        app.hits.push(Hit {
            list: ListId::MapNodes,
            rect,
            idx: Some(i),
            offset: 0,
            item_h: 5,
            count: n,
        });
    }
    if g.hidden > 0 {
        let msg = format!(" +{} sin espacio: t para acotar la ventana ", g.hidden);
        let mw = util::width(&msg) as u16;
        if mw < inner.width {
            f.render_widget(
                Paragraph::new(Span::styled(msg, faint())),
                Rect::new(inner.right() - mw, inner.y, mw, 1),
            );
        }
    }

    match right {
        Some(r) => draw_map_detail(f, app, r, &g, si, now, ms, wlabel),
        None => {
            if let Some(i) = si {
                let node = &g.nodes[i];
                let (icon, istyle) = status_icon(node.status, ms);
                let line = Line::from(clip(
                    vec![
                        Span::styled(format!(" {icon} "), istyle),
                        Span::styled(node.label.clone(), bold(TEXT)),
                        Span::styled(
                            format!("  ·  {}  ·  {}", status_word(node.status), node.sub),
                            faint(),
                        ),
                    ],
                    inner.width as usize,
                ));
                f.render_widget(
                    Paragraph::new(line),
                    Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_map_detail(
    f: &mut Frame,
    app: &App,
    area: Rect,
    g: &Graph,
    si: Option<usize>,
    now: i64,
    ms: u128,
    wlabel: &str,
) {
    let block = widgets::panel("Detalle", None, false);
    let inner = block.inner(area).inner(Margin::new(1, 0));
    f.render_widget(block, area);
    let w = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    match si {
        None => {
            lines.push(Line::from(Span::styled(
                "Sin sesiones que mostrar",
                bold(TEXT),
            )));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "Aquí verás las sesiones abiertas y los",
                dim(),
            )));
            lines.push(Line::from(Span::styled(
                "mensajes que se mandan entre ellas.",
                dim(),
            )));
        }
        Some(i) => {
            let node = &g.nodes[i];
            let (icon, istyle) = status_icon(node.status, ms);
            lines.push(Line::from(clip(
                vec![
                    Span::styled(format!("{icon} "), istyle),
                    Span::styled(node.label.clone(), bold(TEXT)),
                ],
                w,
            )));
            if !node.sub.is_empty() {
                lines.push(Line::from(Span::styled(
                    util::truncate(&node.sub, w),
                    Style::new().fg(ACCENT_SOFT),
                )));
            }
            let mut st = status_word(node.status).to_string();
            if let Some(l) = node.session_id.as_deref().and_then(|id| app.live.get(id)) {
                if let Some(wf) = l.waiting_for.as_deref().filter(|_| l.is_waiting()) {
                    st = format!("{st} ({wf})");
                }
                // El agente se nombra siempre, también Claude: ya no es el implícito.
                st = format!("{st} · {}", l.harness.label());
                if let Some(set) = l.set_name.as_deref() {
                    st = format!("{st} · set {set}");
                }
                let (surface, _) = theme::entrypoint(&l.entrypoint);
                if !surface.is_empty() {
                    st = format!("{st} · {surface}");
                }
                st = format!("{st} · pid {}", l.pid);
            } else if let Some(s) = node
                .session_id
                .as_deref()
                .and_then(|id| app.catalog.session(id))
            {
                st = format!("{st} · {}", s.meta.harness.label());
            }
            lines.push(Line::from(Span::styled(util::truncate(&st, w), dim())));
            if node.subagents > 0 {
                let s = if node.subagents == 1 {
                    "subagente trabajando"
                } else {
                    "subagentes trabajando"
                };
                lines.push(Line::from(Span::styled(
                    format!("↳ {} {s}", node.subagents),
                    dim(),
                )));
            }
            if let Some(id) = node.session_id.as_deref() {
                let live = app.live.get(id);
                let archived = app.catalog.session(id);
                let processes = live
                    .map(|l| l.processes.as_slice())
                    .filter(|ps| !ps.is_empty())
                    .or_else(|| archived.map(|s| s.processes.as_slice()))
                    .unwrap_or_default();
                if !processes.is_empty() {
                    let running = processes.iter().filter(|p| p.state == "running").count();
                    let ended = processes.iter().filter(|p| p.state == "ended").count();
                    let lost_on_restart = archived.map_or(0, |session| {
                        processes
                            .iter()
                            .filter(|process| {
                                process_lost_on_restart(&session.process_events, process)
                            })
                            .count()
                    });
                    let detached = processes.iter().filter(|p| p.state == "detached").count();
                    lines.push(Line::from(Span::styled(
                        format!(
                            "Procesos · {running} activos · {} finalizados · {detached} separados · {lost_on_restart} locales perdidos al reiniciar",
                            ended.saturating_sub(lost_on_restart)
                        ),
                        bold(TEXT_DIM),
                    )));
                    for proc in processes.iter().rev().take(3) {
                        let set = proc
                            .set_name
                            .as_deref()
                            .or_else(|| live.and_then(|l| l.set_name.as_deref()));
                        let set = set.map(|name| format!(" · set {name}")).unwrap_or_default();
                        let exit = proc
                            .exit_code
                            .map(|code| format!(" · exit {code}"))
                            .unwrap_or_default();
                        let state = if archived.is_some_and(|session| {
                            process_lost_on_restart(&session.process_events, proc)
                        }) {
                            "local perdido al reiniciar; remoto sin comprobar"
                        } else {
                            proc.state.as_str()
                        };
                        let activity_ms = if proc.state == "ended" {
                            proc.ended_ms.unwrap_or(proc.last_seen_ms)
                        } else {
                            proc.last_seen_ms
                        };
                        let activity_label = if proc.state == "ended" {
                            "fin"
                        } else {
                            "visto"
                        };
                        let activity_time = util::relative_time(activity_ms, now);
                        lines.push(Line::from(Span::styled(
                            format!(
                                "↳ {} · pid {} · {}{}{} · {activity_label} {activity_time}",
                                proc.name, proc.pid, state, exit, set,
                            ),
                            dim(),
                        )));
                    }
                }
            }
            if node.last_ms > 0 {
                lines.push(Line::from(Span::styled(
                    format!(
                        "última actividad {}",
                        util::relative_time(node.last_ms, now)
                    ),
                    faint(),
                )));
            }
            lines.push(Line::raw(""));
            let mut mine: Vec<&crate::data::graph::Edge> = g
                .edges
                .iter()
                .filter(|e| e.from == i || e.to == i)
                .collect();
            mine.sort_by_key(|e| std::cmp::Reverse(e.last_ms));
            let total: u32 = mine.iter().map(|e| e.count).sum();
            lines.push(Line::from(vec![
                Span::styled("Conexiones", bold(TEXT_DIM)),
                Span::styled(
                    format!("  {} · {total} mensajes · {wlabel}", mine.len()),
                    faint(),
                ),
            ]));
            if mine.is_empty() {
                lines.push(Line::from(Span::styled(
                    "sin mensajes con otras sesiones",
                    faint(),
                )));
            } else {
                for edge in mine.iter().filter(|edge| edge.coordination).take(8) {
                    let outgoing = edge.from == i;
                    let other = if outgoing { edge.to } else { edge.from };
                    let arrow = if outgoing { "→" } else { "←" };
                    let state = match edge.delivery_status.as_deref() {
                        Some("pending") if edge.delivery_error.is_some() => "error al iniciar",
                        Some("pending") if edge.target_activity.as_deref() == Some("busy") => {
                            "pendiente · receptor ocupado"
                        }
                        Some("pending") if edge.target_activity.as_deref() == Some("waiting") => {
                            "pendiente · receptor espera entrada"
                        }
                        Some("pending") => "pendiente",
                        Some("launching") => "abriendo receptor",
                        Some("delivered") => "entregado · sin respuesta aún",
                        Some("answered") => "respondido",
                        Some("failed") => "falló",
                        Some("linked") => "vinculado",
                        _ => "estado desconocido",
                    };
                    let mut detail = format!(
                        "{arrow} {} · {state}",
                        util::truncate(&g.nodes[other].label, w.saturating_sub(28))
                    );
                    if let Some(error) = edge.delivery_error.as_deref() {
                        detail.push_str(" · error: ");
                        detail.push_str(&util::truncate(
                            error,
                            w.saturating_sub(util::width(&detail)),
                        ));
                    }
                    let color = if edge.delivery_error.is_some() {
                        RED
                    } else {
                        match edge.delivery_status.as_deref() {
                            Some("pending" | "launching") => AMBER,
                            Some("answered" | "linked") => GREEN,
                            _ => TEXT_DIM,
                        }
                    };
                    lines.push(Line::from(Span::styled(detail, Style::new().fg(color))));
                }
            }
            let room = (inner.height as usize).saturating_sub(lines.len() + 5);
            let (claude, _, _) = map_colors();
            for e in mine.iter().take(room.max(1)) {
                let out = e.from == i;
                let other = &g.nodes[if out { e.to } else { e.from }];
                let hot = now - e.last_ms < HOT_MS;
                let arrow = if out { "→ " } else { "← " };
                let right = format!(
                    "{}{} · {}",
                    if e.cross_set {
                        " otro set ·"
                    } else if e.delegation {
                        " sub sesión ·"
                    } else if e.coordination {
                        " coordinación ·"
                    } else {
                        ""
                    },
                    e.count,
                    util::relative_time(e.last_ms, now)
                );
                let name_w = w.saturating_sub(util::width(&right) + 3);
                lines.push(split_line(
                    vec![
                        Span::styled(
                            arrow,
                            if hot {
                                bold(claude)
                            } else {
                                Style::new().fg(claude)
                            },
                        ),
                        Span::styled(
                            util::truncate(&other.label, name_w),
                            if hot { bold(TEXT) } else { text() },
                        ),
                    ],
                    vec![Span::styled(
                        right,
                        if hot {
                            Style::new().fg(claude)
                        } else {
                            faint()
                        },
                    )],
                    w,
                ));
            }
        }
    }
    f.render_widget(Paragraph::new(lines), inner);

    // Leyenda al pie.
    if inner.height >= 6 {
        let legend = vec![
            Line::from(vec![
                Span::styled(widgets::spinner_icon(), bold(AMBER)),
                Span::styled(" trabajando  ", faint()),
                Span::styled("◐", bold(AMBER)),
                Span::styled(" espera  ", faint()),
                Span::styled("●", Style::new().fg(GREEN)),
                Span::styled(" inactiva", faint()),
            ]),
            Line::from(vec![
                Span::styled("○", faint()),
                Span::styled(" cerrada  ", faint()),
                Span::styled("◇", dim()),
                Span::styled(" otra máquina  ", faint()),
                Span::styled("━", Style::new().fg(AMBER)),
                Span::styled(" otro set  ", faint()),
                Span::styled("━", Style::new().fg(GREEN)),
                Span::styled(" sub sesión", faint()),
                Span::styled("↳", dim()),
                Span::styled(" subagentes", faint()),
            ]),
            Line::from(vec![
                Span::styled("●⠒⠒", bold(map_colors().0)),
                Span::styled(" mensaje hace < 2 min, va del emisor al receptor", faint()),
            ]),
        ];
        f.render_widget(
            Paragraph::new(legend),
            Rect::new(inner.x, inner.bottom() - 3, inner.width, 3),
        );
    }
}

// ---------------------------------------------------------------- modales

fn draw_modal(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(modal) = app.modal.take() else {
        return;
    };
    let rect = match &modal {
        Modal::Options(m) => draw_options(f, area, m),
        Modal::Guard(m) => draw_guard(f, area, m),
        Modal::Confirm(m) => draw_confirm(f, area, m),
        Modal::Help => draw_help(f, area),
        Modal::Usage(m) => super::limits_view::draw_panel(f, area, app, m),
        Modal::Handoff(m) => super::handoff_view::draw_modal(f, area, app, m),
        Modal::BranchPicker(m) => draw_branch_picker(f, area, app, m),
        Modal::Proposals(m) => draw_proposals(f, area, m),
        Modal::TaskBoard(m) => draw_task_board(f, area, m),
        Modal::Language(m) => draw_language(f, area, m),
        Modal::OutputLog(m) => draw_output_log(f, area, m),
    };
    app.fx.modal(rect);
    app.modal = Some(modal);
}

fn draw_output_log(f: &mut Frame, area: Rect, modal: &OutputLogModal) -> Rect {
    let rect = widgets::centered(area, 112, 26.min(area.height.saturating_sub(2)));
    let title = Line::from(vec![
        Span::styled(" ▤ ", bold(ACCENT)),
        Span::styled(
            format!("Salida de terminal · {}", modal.session),
            bold(TEXT),
        ),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "Log de sesión · {} / {} bytes · la salida capturada puede incluir texto de varias herramientas",
            modal.cursor, modal.total
        ),
        faint(),
    ))];
    if let Some(error) = &modal.error {
        lines.push(Line::from(Span::styled(error, Style::new().fg(AMBER))));
    } else if modal.content.is_empty() {
        lines.push(Line::from(Span::styled(
            "Todavía no hay salida capturada.",
            faint(),
        )));
    } else {
        lines.extend(modal.content.lines().map(Line::raw));
    }
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((modal.scroll, 0)),
        inner,
    );
    rect
}

fn draw_proposals(f: &mut Frame, area: Rect, modal: &ProposalQueueModal) -> Rect {
    let rect = widgets::centered(area, 112, 24.min(area.height.saturating_sub(2)));
    let title = Line::from(vec![
        Span::styled(" ◈ ", bold(ACCENT)),
        Span::styled(
            if modal.identity.is_some() {
                "Propuestas del set actual"
            } else {
                "Propuestas de agentes"
            },
            bold(TEXT),
        ),
        Span::styled(format!(" · {} pendientes", modal.proposals.len()), faint()),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    if modal.proposals.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled("No hay propuestas pendientes.", faint())),
            inner,
        );
        return rect;
    }
    let list_height = (modal.proposals.len().min(5) as u16 + 1).min(inner.height / 2);
    let [list_area, detail_area] =
        Layout::vertical([Constraint::Length(list_height), Constraint::Min(3)]).areas(inner);
    let selected = modal.selected.min(modal.proposals.len() - 1);
    let items: Vec<ListItem> = modal
        .proposals
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let prefix = if i == selected { "▌ " } else { "  " };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, accent()),
                Span::styled(
                    format!("{} · ", p.set_name),
                    if i == selected { bold(TEXT) } else { text() },
                ),
                Span::styled(
                    util::truncate(&p.title, 48),
                    if i == selected { bold(TEXT) } else { text() },
                ),
                Span::styled(format!(" · {}", p.author), faint()),
            ]))
        })
        .collect();
    let mut state = RatatuiListState::default();
    state.select(Some(selected));
    f.render_stateful_widget(List::new(items), list_area, &mut state);

    let p = &modal.proposals[selected];
    let mut details = vec![Line::from(vec![Span::styled(
        format!("{} · {} · por {}", p.kind, p.set_name, p.author),
        bold(ACCENT),
    )])];
    if p.kind == "set" {
        match serde_json::from_str::<crate::config::SessionSet>(&p.body) {
            Ok(set) => {
                details.push(Line::from(Span::styled(
                    format!("Set «{}» · {} miembros", set.name, set.entries.len()),
                    text(),
                )));
                for entry in set.entries.iter().take(4) {
                    let repo = std::path::Path::new(&entry.repo)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&entry.repo);
                    let branch = entry
                        .branch
                        .as_deref()
                        .map(|b| format!(" · rama {b}"))
                        .unwrap_or_default();
                    let principal = if entry.lead { " · principal" } else { "" };
                    let session = match &entry.session {
                        SessionRef::New => "nueva".to_string(),
                        SessionRef::Latest => "última".to_string(),
                        SessionRef::Id(id) => format!("retoma {}", &id[..id.len().min(8)]),
                    };
                    details.push(Line::from(Span::styled(
                        util::truncate(
                            &format!(
                                "• {repo} · {} · {session}{branch}{principal}",
                                entry.harness.label()
                            ),
                            inner.width as usize,
                        ),
                        dim(),
                    )));
                }
                if set.entries.len() > 4 {
                    details.push(Line::from(Span::styled(
                        format!("… y {} miembros más", set.entries.len() - 4),
                        faint(),
                    )));
                }
            }
            Err(_) => details.push(Line::from(Span::styled(
                "El contenido de la propuesta no se pudo interpretar.",
                dim(),
            ))),
        }
    } else {
        details.push(Line::from(Span::styled(
            util::truncate(&p.body, inner.width as usize),
            dim(),
        )));
    }
    details.push(Line::from(Span::styled(
        format!(
            "ID {} · creada {}",
            p.id,
            util::relative_time(p.created_ms, util::now_ms())
        ),
        faint(),
    )));
    f.render_widget(
        Paragraph::new(details).wrap(Wrap { trim: true }),
        detail_area,
    );
    rect
}

fn draw_task_board(f: &mut Frame, area: Rect, modal: &TaskBoardModal) -> Rect {
    let rect = widgets::centered(area, 112, 24.min(area.height.saturating_sub(2)));
    let title = Line::from(vec![
        Span::styled(" ◉ ", bold(ACCENT)),
        Span::styled("Tareas del set", bold(TEXT)),
        Span::styled(format!(" · {}", modal.tasks.len()), faint()),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    if modal.tasks.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                "Este set todavía no tiene tareas asignadas.",
                faint(),
            )),
            inner,
        );
        return rect;
    }
    let list_height = (modal.tasks.len().min(6) as u16 + 1).min(inner.height / 2);
    let [list_area, detail_area] =
        Layout::vertical([Constraint::Length(list_height), Constraint::Min(3)]).areas(inner);
    let selected = modal.selected.min(modal.tasks.len() - 1);
    let items = modal
        .tasks
        .iter()
        .enumerate()
        .map(|(index, task)| {
            let prefix = if index == selected { "▌ " } else { "  " };
            let status = match task.status.as_str() {
                "todo" => "pendiente",
                "in_progress" => "en curso",
                "blocked" => "bloqueada",
                "done" => "lista",
                other => other,
            };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, accent()),
                Span::styled(format!("[{status}] "), faint()),
                Span::styled(util::truncate(&task.title, 66), text()),
                Span::styled(format!(" · {}", task.assignee), faint()),
            ]))
        })
        .collect::<Vec<_>>();
    let mut state = RatatuiListState::default();
    state.select(Some(selected));
    f.render_stateful_widget(List::new(items), list_area, &mut state);

    let task = &modal.tasks[selected];
    let mut details = vec![Line::from(vec![
        Span::styled(task.title.clone(), bold(ACCENT)),
        Span::styled(format!(" · responsable {}", task.assignee), faint()),
    ])];
    details.push(Line::raw(format!("ID {}", task.task_id)));
    if modal.assigning {
        details.push(Line::from(Span::styled(
            "Selecciona un miembro del set para asignar esta tarea:",
            bold(ACCENT),
        )));
        for (index, member) in modal.members.iter().enumerate() {
            let selected = index == modal.member_selected;
            details.push(Line::from(vec![
                Span::styled(if selected { "▌ " } else { "  " }, accent()),
                Span::styled(
                    format!("{} · {}", member.name, member.harness),
                    if selected { bold(TEXT) } else { dim() },
                ),
            ]));
        }
    }
    if task.pending_handoff {
        details.push(Line::from(Span::styled(
            task.pending_handoff_to.as_deref().map_or_else(
                || "Transferencia pendiente de confirmación del receptor.".to_string(),
                |destination| format!("Transferencia pendiente de confirmación por {destination}."),
            ),
            bold(AMBER),
        )));
        details.push(Line::from(Span::styled(
            "Los cambios de estado se habilitan al confirmar o cancelar el traspaso.",
            faint(),
        )));
    }
    details.push(Line::raw(""));
    details.extend(
        modal
            .instructions
            .lines()
            .map(|line| Line::raw(line.to_string())),
    );
    f.render_widget(
        Paragraph::new(details).wrap(Wrap { trim: true }),
        detail_area,
    );
    rect
}

fn draw_language(f: &mut Frame, area: Rect, modal: &LanguageModal) -> Rect {
    let rect = widgets::centered(area, 76, 14);
    let title = Line::from(vec![
        Span::styled(" 文 ", bold(ACCENT)),
        Span::styled("Idioma y traducción", bold(TEXT)),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let rows = [
        format!("Idioma preferido   {}", modal.locale.value),
        format!(
            "Exigir idioma      {}",
            if modal.enforce { "[x]" } else { "[ ]" }
        ),
        format!(
            "Traducir respuestas {}",
            if modal.auto_translate { "[x]" } else { "[ ]" }
        ),
        "Guardar preferencias".to_string(),
    ];
    let mut lines = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            Line::from(vec![
                Span::styled(if i == modal.selected { "▌ " } else { "  " }, accent()),
                Span::styled(
                    row.clone(),
                    if i == modal.selected {
                        bold(TEXT)
                    } else {
                        text()
                    },
                ),
                if i == 0 && modal.selected == 0 {
                    Span::styled("▏", accent())
                } else {
                    Span::raw("")
                },
            ])
        })
        .collect::<Vec<_>>();
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Google Cloud Translation requiere CLAUNCH_GOOGLE_TRANSLATE_API_KEY.",
        faint(),
    )));
    lines.push(Line::from(Span::styled(
        "Al activarlo, el texto de respuestas Codex se envía a Google al terminar cada turno.",
        dim(),
    )));
    f.render_widget(Paragraph::new(std::mem::take(&mut lines)), inner);
    rect
}

fn draw_branch_picker(f: &mut Frame, area: Rect, app: &App, m: &BranchPickerModal) -> Rect {
    let rows = App::branch_rows(&m.branches, m.filter.text());
    let height = (rows.len() as u16 + 8).clamp(10, area.height.saturating_sub(2));
    let rect = widgets::centered(area, 74, height);
    let repo = app.cfg.sets[m.set].entries[m.entry].repo.clone();
    let set_name = app.cfg.sets[m.set].name.clone();
    let title = Line::from(vec![
        Span::styled(" ⎇ ", bold(ACCENT)),
        Span::styled("Anclar conversación · ", bold(TEXT)),
        Span::styled(util::truncate(&set_name, 42), dim()),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let mut lines = vec![
        Line::from(Span::styled(
            util::truncate(&repo, inner.width as usize),
            faint(),
        )),
        Line::from(vec![
            Span::styled("Buscar  ", dim()),
            Span::styled(m.filter.text(), text()),
            Span::styled(
                if m.filter.editing {
                    "▏"
                } else {
                    "  / para escribir"
                },
                faint(),
            ),
        ]),
    ];
    let selected = app.cfg.sets[m.set].entries[m.entry].branch.as_deref();
    let visible_rows = inner.height.saturating_sub(3) as usize;
    let start = m.list.idx.saturating_sub(visible_rows.saturating_sub(1));
    for (idx, branch) in rows.iter().enumerate().skip(start).take(visible_rows) {
        let focused = idx == m.list.idx;
        let (name, current) = match branch {
            Some(branch) => (branch.as_str(), selected == Some(branch.as_str())),
            None => ("Sin anclar", selected.is_none()),
        };
        let style = if focused { bold(TEXT) } else { text() };
        lines.push(Line::from(vec![
            Span::styled(if focused { "▌ " } else { "  " }, accent()),
            Span::styled(
                if current { "◆ " } else { "  " },
                if current { accent() } else { faint() },
            ),
            Span::styled(name.to_string(), style),
        ]));
    }
    if rows.is_empty() || m.branches.is_empty() {
        lines.push(Line::from(Span::styled(
            "No hay ramas locales que coincidan.",
            faint(),
        )));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn draw_options(f: &mut Frame, area: Rect, m: &OptionsModal) -> Rect {
    let h = m.fields.len() as u16 + 10;
    let rect = widgets::centered(area, 72, h);
    let title = Line::from(vec![
        Span::styled(" ✦ ", bold(ACCENT)),
        Span::styled(format!("{} ", m.heading), bold(TEXT)),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let w = inner.width as usize;
    let mut lines = vec![
        Line::from(Span::styled(util::truncate_left(&m.sub, w), faint())),
        Line::raw(""),
    ];
    for (i, field) in m.fields.iter().enumerate() {
        let focused = i == m.focus;
        let mut spans = vec![
            Span::styled(if focused { "▌ " } else { "  " }, accent()),
            Span::styled(
                format!("{:<10}", field.label),
                if focused { bold(ACCENT) } else { dim() },
            ),
        ];
        let value_w = w.saturating_sub(14);
        match &field.kind {
            FieldKind::Cycle { opts, idx } => {
                let v = opts[*idx].1.clone();
                if focused {
                    spans.push(Span::styled("‹ ", accent()));
                    spans.push(Span::styled(v, bold(TEXT)));
                    spans.push(Span::styled(" ›", accent()));
                } else {
                    spans.push(Span::styled(v, text()));
                }
                if field.id == FieldId::Color
                    && let Some(c) = theme::parse_hex(&opts[*idx].0)
                {
                    spans.push(Span::styled("  ■■", Style::new().fg(c)));
                }
            }
            FieldKind::Text { input, placeholder } => {
                spans.extend(input.spans(focused, placeholder, value_w.min(36)));
            }
        }
        let hint = if field.id == FieldId::Model && m.model_catalog_rx.is_some() {
            "consultando modelos disponibles…"
        } else {
            field.hint()
        };
        if focused && !hint.is_empty() {
            let used: usize = spans.iter().map(|s| s.width()).sum();
            if used + 4 + util::width(hint) <= w {
                spans.push(Span::styled(format!("   {hint}"), faint()));
            }
        }
        lines.push(Line::from(clip(spans, w)));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("$ ", faint()),
        Span::styled(
            util::truncate(&m.preview(), w.saturating_sub(2)),
            Style::new().fg(TEXT_DIM),
        ),
    ]));
    lines.push(Line::raw(""));
    let action = match m.purpose {
        OptPurpose::Entry { .. } => "Guardar en el set",
        OptPurpose::Chat { .. } => "Iniciar chat",
        _ => "Abrir",
    };
    lines.push(Line::from(vec![
        Span::styled(
            format!("  ⏎ {action}  "),
            Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled("  esc Cancelar  ", Style::new().fg(TEXT_DIM).bg(SURFACE_HI)),
    ]));
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn draw_guard(f: &mut Frame, area: Rect, m: &GuardModal) -> Rect {
    let n = m.conflicts.len().min(4) as u16;
    let choices = m.choices();
    // Una fila por opción (con «Continuar en…» pueden ser cuatro).
    let rect = widgets::centered(
        area,
        72,
        8 + choices.len() as u16 + n * 2 + u16::from(m.conflicts.len() > 4),
    );
    let title = Line::from(vec![
        Span::styled(" ⚠ ", bold(AMBER)),
        Span::styled(
            if n > 1 {
                "Sesiones ya abiertas "
            } else {
                "Sesión ya abierta "
            },
            bold(TEXT),
        ),
    ]);
    let inner = widgets::modal_frame(f, rect, title, AMBER);
    let w = inner.width as usize;
    let mut lines = Vec::new();
    for c in m.conflicts.iter().take(4) {
        lines.push(Line::from(Span::styled(
            format!("«{}»", util::truncate(&c.title, w.saturating_sub(2))),
            bold(TEXT),
        )));
        lines.push(Line::from(Span::styled(
            util::truncate(&c.detail, w),
            dim(),
        )));
    }
    if m.conflicts.len() > 4 {
        lines.push(Line::from(Span::styled(
            format!("… y {} más", m.conflicts.len() - 4),
            faint(),
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Abrirla otra vez pone a dos procesos a escribir",
        text(),
    )));
    lines.push(Line::from(Span::styled("el mismo historial.", text())));
    if m.can_fork {
        lines.push(Line::raw(""));
    } else {
        lines.push(Line::from(Span::styled(
            "Este agente no sabe abrirla como copia (fork).",
            faint(),
        )));
    }
    let opts = choices.iter().map(|c| match c {
        GuardChoice::Fork => ("f", "Abrir como fork", "copia nueva y segura"),
        GuardChoice::OpenAnyway => ("a", "Abrir igual", "bajo tu riesgo"),
        GuardChoice::Continue => (
            "c",
            "Continuar en…",
            "sesión nueva con otro agente (o el mismo)",
        ),
        GuardChoice::Cancel => ("esc", "Cancelar", ""),
    });
    for (i, (k, label, hint)) in opts.enumerate() {
        let on = i == m.choice;
        let (k, label) = (format!(" {k} "), format!("  {label}"));
        // La ayuda se recorta al sitio que quede (o se quita si no da para
        // leerla): en terminales estrechas no se corta a mitad de palabra.
        let room = w.saturating_sub(2 + util::width(&k) + util::width(&label) + 5);
        let hint = if hint.is_empty() || room < 8 {
            String::new()
        } else {
            format!("  ·  {}", util::truncate(hint, room))
        };
        lines.push(Line::from(vec![
            Span::styled(if on { "▌ " } else { "  " }, Style::new().fg(AMBER)),
            Span::styled(k, Style::new().fg(TEXT).bg(SURFACE_HI)),
            Span::styled(label, if on { bold(TEXT) } else { dim() }),
            Span::styled(hint, faint()),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn draw_confirm(f: &mut Frame, area: Rect, m: &ConfirmModal) -> Rect {
    let danger = matches!(
        m.action,
        ConfirmAction::Bypass(true) | ConfirmAction::DeleteSet(_)
    );
    let color = if matches!(m.action, ConfirmAction::Bypass(true)) {
        AMBER
    } else if danger {
        RED
    } else {
        ACCENT
    };
    let detail_lines = (util::width(&m.detail) / 60 + 1) as u16;
    let rect = widgets::centered(area, 68, 9 + detail_lines);
    let title = Line::from(vec![
        Span::styled(" ● ", bold(color)),
        Span::styled("Confirmar ", bold(TEXT)),
    ]);
    let inner = widgets::modal_frame(f, rect, title, color);
    let [msg, detail, buttons] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(
        Paragraph::new(Span::styled(m.message.clone(), bold(TEXT))).wrap(Wrap { trim: true }),
        msg,
    );
    f.render_widget(
        Paragraph::new(Span::styled(m.detail.clone(), dim())).wrap(Wrap { trim: true }),
        detail,
    );
    let yes_label = match m.action {
        ConfirmAction::DeleteSet(_) => "  s  Sí, borrar  ",
        ConfirmAction::RemoveEntry(..) => "  s  Sí, quitar  ",
        ConfirmAction::Bypass(true) => "  s  Sí, activar  ",
        ConfirmAction::Bypass(false) => "  s  Sí, desactivar  ",
    };
    let on = Style::new().fg(BG).bg(color).add_modifier(Modifier::BOLD);
    let off = Style::new().fg(TEXT_DIM).bg(SURFACE_HI);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(yes_label, if m.yes { on } else { off }),
            Span::raw("   "),
            Span::styled("  n  No  ", if m.yes { off } else { on }),
        ])),
        buttons,
    );
    rect
}

fn draw_help(f: &mut Frame, area: Rect) -> Rect {
    // Alto: las 29 líneas de abajo más marco y margen. En terminales bajas se
    // recorta por abajo, como siempre.
    let rect = widgets::centered(area, 74, 33);
    let title = Line::from(vec![
        Span::styled(" ? ", bold(ACCENT)),
        Span::styled("Atajos ", bold(TEXT)),
    ]);
    let inner = widgets::modal_frame(f, rect, title, ACCENT);
    let mut sessions: Vec<(&str, &str)> = vec![
        // Como mucho 52 columnas: es lo que cabe junto a la tecla.
        (
            "o",
            if cfg!(windows) {
                "opciones: destino, shell, agente, modelo, permisos"
            } else {
                "opciones: destino, agente, fork, modelo, permisos"
            },
        ),
        (
            "ctrl+s",
            "en opciones: guardar como predeterminado del agente",
        ),
        ("⇥", "en un repo: agente de «Nueva sesión»"),
        ("r  F5", "reescanear repos y sesiones"),
    ];
    sessions.extend_from_slice(super::limits_view::help_keys());
    sessions.extend_from_slice(super::handoff_view::help_keys());
    let groups: [(&str, &[(&str, &str)]); 4] = [
        (
            "Navegar",
            &[
                ("↑↓ j k", "mover"),
                ("⇥ ←→ 1 2 3", "cambiar de panel"),
                ("⏎", "abrir / entrar"),
                ("esc", "volver"),
                ("/", "filtrar, también en los prompts (⏎ abre)"),
                ("ratón", "click, doble click, rueda"),
            ],
        ),
        ("Sesiones", sessions.as_slice()),
        (
            "Sets",
            &[
                ("n", "nuevo set"),
                ("e", "editar"),
                ("d", "borrar / quitar entrada"),
                ("a", "añadir sesión"),
                ("⇧↑↓", "reordenar"),
            ],
        ),
        (
            "Global",
            &[
                ("m", "mapa: cómo se comunican las sesiones"),
                ("L", "idioma fijo y traducción del chat Codex"),
                ("B", "bypass global de permisos de Claude (settings.json)"),
                ("q  ctrl+c", "salir"),
            ],
        ),
    ];
    let mut lines = Vec::new();
    for (g, keys) in groups {
        lines.push(Line::from(Span::styled(g, bold(ACCENT_SOFT))));
        for (k, d) in keys {
            lines.push(Line::from(vec![
                Span::styled(format!("  {k:<14}"), bold(TEXT)),
                Span::styled(d.to_string(), dim()),
            ]));
        }
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(Span::styled(
        format!("Config y sets: {}", paths::display(&crate::config::path())),
        faint(),
    )));
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn draw_toasts(f: &mut Frame, app: &mut App, area: Rect) {
    let mut y = area.bottom().saturating_sub(2);
    let mut newest = None;
    for t in app.toasts.iter().rev() {
        let (icon, color) = match t.kind {
            ToastKind::Info => ("●", ACCENT),
            ToastKind::Success => ("✓", GREEN),
            ToastKind::Warn => ("⚠", AMBER),
            ToastKind::Error => ("✕", RED),
        };
        let max = (area.width as usize).saturating_sub(10).min(76);
        let text = util::truncate(&t.text, max);
        let w = util::width(&text) as u16 + 6;
        if y < area.y + 6 {
            break;
        }
        let rect = Rect::new(area.right().saturating_sub(w + 2), y - 2, w, 3);
        f.render_widget(ratatui::widgets::Clear, rect);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(color))
            .style(Style::new().bg(SURFACE));
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {icon} "), bold(color)),
                Span::styled(text, text_style()),
            ])),
            inner,
        );
        if newest.is_none() {
            newest = Some(rect);
        }
        y = y.saturating_sub(3);
    }
    if let Some(r) = newest {
        app.fx.toast(r);
    }
}

fn text_style() -> Style {
    theme::text()
}
