//! Codex: el último `token_count.rate_limits` que dejó en sus rollouts.
//!
//! Solo disco: nada de red ni de `codex app-server`. Son porcentajes de la
//! cuenta que manda el servidor, pero solo se registran al usar Codex en este
//! equipo, así que el dato puede ser viejo: se muestra con su antigüedad y una
//! ventana cuyo reinicio ya pasó no tiene dato (no se pinta 0 %: pudo haber uso
//! desde otro equipo). Se leen también los hilos ocultos (subagentes,
//! `exec`…), que el índice no lista pero que también registran límites.
//!
//! Sin sesión de Codex en el equipo de desarrollo: todo esto se probó solo con
//! datos inventados con la forma documentada en `docs/limites.md`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{AgentState, AgentUsage, Source, Window, fmt};
use crate::harness::Harness;

/// Líneas más largas que esto (salidas de herramientas) se saltan sin leerlas.
const MAX_LINE: usize = 8 << 20;
/// Bloque de lectura hacia atrás.
const BLOCK: u64 = 64 * 1024;

/// Un evento `token_count` con al menos una ventana.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Event {
    pub ts_ms: i64,
    pub limit_id: String,
    pub limit_name: Option<String>,
    pub windows: Vec<Raw>,
    pub plan: Option<String>,
    pub reached: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Raw {
    /// Sin recortar: Codex puede pasar de 100.
    pub used: f64,
    pub minutes: Option<i64>,
    pub resets_ms: Option<i64>,
}

#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<Payload>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    rate_limits: Option<RateLimits>,
}

#[derive(Deserialize)]
struct RateLimits {
    limit_id: Option<String>,
    limit_name: Option<String>,
    primary: Option<RawWindow>,
    secondary: Option<RawWindow>,
    plan_type: Option<String>,
    rate_limit_reached_type: Option<String>,
}

#[derive(Deserialize)]
struct RawWindow {
    used_percent: Option<f64>,
    window_minutes: Option<f64>,
    /// Unix en segundos.
    resets_at: Option<f64>,
}

/// Evento de límites de una línea del rollout, si lo es.
pub(super) fn parse_codex_line(line: &[u8]) -> Option<Event> {
    // Casi ninguna línea lo es: se descartan sin analizar el JSON.
    if line.len() > MAX_LINE
        || memchr::memmem::find(line, b"\"token_count\"").is_none()
        || memchr::memmem::find(line, b"\"rate_limits\"").is_none()
    {
        return None;
    }
    let l: Line = serde_json::from_slice(line).ok()?;
    let p = l.payload.filter(|p| {
        l.kind.as_deref() == Some("event_msg") && p.kind.as_deref() == Some("token_count")
    })?;
    let rl = p.rate_limits?;
    let windows: Vec<Raw> = [rl.primary, rl.secondary]
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some(Raw {
                used: w.used_percent.filter(|u| u.is_finite())?,
                minutes: w.window_minutes.map(|m| m as i64),
                resets_ms: w.resets_at.map(|s| (s * 1000.0) as i64),
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    Some(Event {
        ts_ms: l
            .timestamp?
            .parse::<jiff::Timestamp>()
            .ok()?
            .as_millisecond(),
        limit_id: rl
            .limit_id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "codex".into()),
        limit_name: rl.limit_name.filter(|s| !s.is_empty()),
        windows,
        plan: rl.plan_type.filter(|s| !s.is_empty()),
        reached: rl.rate_limit_reached_type.filter(|s| !s.is_empty()),
    })
}

/// El último evento del archivo, leyendo desde el final en bloques y solo
/// líneas completas: la última puede estar a medio escribir.
fn last_event(path: &Path) -> Option<Event> {
    let mut f = File::open(path).ok()?;
    let mut end = f.metadata().ok()?.len();
    // Trozos (del más reciente al más antiguo) de una línea cuyo final ya se
    // vio y cuyo principio está antes de `end`. `None` mientras se está dentro
    // de la última línea del archivo, que no cuenta.
    let mut parts: Option<Vec<Vec<u8>>> = None;
    let mut size = 0usize;
    let mut buf = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(BLOCK);
        buf.resize((end - start) as usize, 0);
        f.seek(SeekFrom::Start(start)).ok()?;
        f.read_exact(&mut buf).ok()?;
        let mut seg_end = buf.len();
        for nl in memchr::memrchr_iter(b'\n', &buf) {
            if let Some(p) = parts.take() {
                let piece = &buf[nl + 1..seg_end];
                let found = if p.is_empty() {
                    parse_codex_line(piece)
                } else if size + piece.len() <= MAX_LINE {
                    let line: Vec<u8> = piece
                        .iter()
                        .chain(p.iter().rev().flatten())
                        .copied()
                        .collect();
                    parse_codex_line(&line)
                } else {
                    None
                };
                if found.is_some() {
                    return found;
                }
            }
            parts = Some(Vec::new());
            size = 0;
            seg_end = nl;
        }
        if let Some(p) = parts.as_mut() {
            size += seg_end;
            // Una línea gigante se sigue midiendo, pero no se guarda.
            if size <= MAX_LINE {
                p.push(buf[..seg_end].to_vec());
            } else {
                p.clear();
            }
        }
        end = start;
    }
    // La primera línea del archivo.
    let p = parts.filter(|_| size <= MAX_LINE)?;
    let line: Vec<u8> = p.iter().rev().flatten().copied().collect();
    parse_codex_line(&line)
}

/// Lee los rollouts y recuerda el último evento de cada uno por `(tamaño,
/// mtime)`, para no releer nada que no cambió.
#[derive(Default)]
pub(super) struct Scanner {
    cache: HashMap<PathBuf, (u64, i64, Option<Event>)>,
}

impl Scanner {
    /// El evento más reciente de cada `limit_id`. Recorre los archivos del más
    /// nuevo al más viejo por `mtime` y para cuando uno es anterior al dato
    /// más viejo de los ya encontrados: ese archivo no puede traer nada más nuevo.
    pub(super) fn codex_latest(&mut self, files: &[PathBuf]) -> Vec<Event> {
        let mut found: Vec<(i64, u64, &PathBuf)> = files
            .iter()
            .filter_map(|p| {
                let m = std::fs::metadata(p).ok()?;
                Some((crate::data::sessions::mtime_ms(&m), m.len(), p))
            })
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(a.2)));
        let mut best: HashMap<String, Event> = HashMap::new();
        for (mtime, size, path) in found {
            if best
                .values()
                .map(|e| e.ts_ms)
                .min()
                .is_some_and(|floor| mtime < floor)
            {
                break;
            }
            let ev = match self.cache.get(path) {
                Some((s, m, ev)) if *s == size && *m == mtime => ev.clone(),
                _ => {
                    let ev = last_event(path);
                    self.cache.insert(path.clone(), (size, mtime, ev.clone()));
                    ev
                }
            };
            if let Some(ev) = ev
                && best.get(&ev.limit_id).is_none_or(|b| b.ts_ms < ev.ts_ms)
            {
                best.insert(ev.limit_id.clone(), ev);
            }
        }
        let alive: HashSet<&PathBuf> = files.iter().collect();
        self.cache.retain(|p, _| alive.contains(p));
        let mut events: Vec<Event> = best.into_values().collect();
        events.sort_by(|a, b| {
            (a.limit_id != "codex", &a.limit_id).cmp(&(b.limit_id != "codex", &b.limit_id))
        });
        events
    }

    pub(super) fn state(&mut self, home: &Path, now: i64) -> AgentState {
        let events = self.codex_latest(&Harness::Codex.units(home));
        usage_from(&events, now)
    }
}

/// Rótulo, rótulo corto y orden de una ventana según su duración.
fn label(minutes: Option<i64>) -> (String, String, u8) {
    match minutes {
        Some(300) => ("5 h".into(), "5 h".into(), 0),
        Some(10080) => ("semana".into(), "sem".into(), 1),
        Some(m) if m > 0 && m % 1440 == 0 => {
            (format!("{} d", m / 1440), format!("{} d", m / 1440), 4)
        }
        Some(m) if m > 0 && m % 60 == 0 => (format!("{} h", m / 60), format!("{} h", m / 60), 4),
        Some(m) if m > 0 => (format!("{m} min"), format!("{m} min"), 4),
        _ => ("ventana".into(), "?".into(), 4),
    }
}

/// `rate_limit_reached_type` en palabras.
fn reached_text(kind: &str) -> String {
    match kind {
        "rate_limit_reached" => "límite alcanzado".into(),
        "workspace_owner_credits_depleted" => "créditos del espacio de trabajo agotados".into(),
        "workspace_member_credits_depleted" => {
            "tus créditos en el espacio de trabajo se agotaron".into()
        }
        "workspace_owner_usage_limit_reached" => {
            "límite de uso del espacio de trabajo alcanzado".into()
        }
        "workspace_member_usage_limit_reached" => {
            "tu límite de uso en el espacio de trabajo se alcanzó".into()
        }
        other => format!("límite: {}", other.replace('_', " ")),
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Estado a partir de los últimos eventos. Una ventana cuyo reinicio ya pasó
/// se queda sin porcentaje; si no queda ninguna con dato, «sin datos».
pub(super) fn usage_from(events: &[Event], now: i64) -> AgentState {
    let Some(newest) = events.iter().max_by_key(|e| e.ts_ms) else {
        return AgentState::NoData {
            reason: "Codex no ha dejado datos de límites en sus registros".into(),
            last: None,
        };
    };
    let mut windows = Vec::new();
    for e in events {
        // Otras familias de límites (no la general) llevan su nombre delante.
        let prefix = (e.limit_id != "codex")
            .then(|| format!("{} · ", e.limit_name.as_deref().unwrap_or(&e.limit_id)));
        for w in &e.windows {
            let (label, short, rank) = label(w.minutes);
            let expired = w.resets_ms.is_some_and(|r| r <= now);
            windows.push(Window {
                label: format!("{}{label}", prefix.as_deref().unwrap_or_default()),
                short,
                pct: (!expired).then_some(w.used),
                resets_ms: w.resets_ms,
                active: true,
                limited: !expired && w.used >= 100.0,
                rank,
            });
        }
    }
    windows.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.label.cmp(&b.label)));
    let live = windows.iter().any(|w| w.pct.is_some());
    let u = AgentUsage {
        plan: newest.plan.as_deref().map(capitalized),
        windows,
        notice: newest.reached.as_deref().filter(|_| live).map(reached_text),
        observed_ms: newest.ts_ms,
        ..AgentUsage::empty(Harness::Codex, Source::LocalLog, now)
    };
    if live {
        AgentState::Ready(u)
    } else {
        AgentState::NoData {
            reason: format!(
                "las ventanas del último dato ({}) ya se reiniciaron",
                fmt::day_clock(newest.ts_ms)
            ),
            last: Some(u),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DAY: i64 = 86_400_000;
    const NOW: i64 = 1_795_000_000_000;

    fn iso(ms: i64) -> String {
        jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
    }

    /// Línea `token_count` con la forma de los rollouts (valores inventados).
    fn tc(
        ts: i64,
        limit_id: &str,
        primary: serde_json::Value,
        secondary: serde_json::Value,
    ) -> String {
        json!({"timestamp": iso(ts), "type": "event_msg", "payload": {"type": "token_count",
            "info": {"total_token_usage": {"input_tokens": 10, "output_tokens": 2}},
            "rate_limits": {"limit_id": limit_id, "limit_name": null, "primary": primary, "secondary": secondary,
                "credits": {"has_credits": false}, "plan_type": "plus", "rate_limit_reached_type": null}}})
        .to_string()
    }

    fn win(used: f64, minutes: i64, resets_ms: i64) -> serde_json::Value {
        json!({"used_percent": used, "window_minutes": minutes, "resets_at": resets_ms / 1000})
    }

    #[test]
    fn reads_only_token_counts_with_windows() {
        let l = tc(
            NOW,
            "codex",
            win(61.0, 300, NOW + DAY),
            win(12.0, 10080, NOW + 5 * DAY),
        );
        let e = parse_codex_line(l.as_bytes()).unwrap();
        assert_eq!(
            (
                e.ts_ms,
                e.limit_id.as_str(),
                e.plan.as_deref(),
                e.windows.len()
            ),
            (NOW, "codex", Some("plus"), 2)
        );
        assert_eq!(
            e.windows[0],
            Raw {
                used: 61.0,
                minutes: Some(300),
                resets_ms: Some(NOW + DAY)
            }
        );
        // Sin ventanas, sin `rate_limits` o de otro tipo: no cuenta.
        assert!(
            parse_codex_line(tc(NOW, "premium", json!(null), json!(null)).as_bytes()).is_none()
        );
        let null = json!({"timestamp": iso(NOW), "type": "event_msg", "payload": {"type": "token_count", "rate_limits": null}}).to_string();
        assert!(parse_codex_line(null.as_bytes()).is_none());
        let other = json!({"timestamp": iso(NOW), "type": "response_item", "payload": {"type": "token_count", "rate_limits": {}}}).to_string();
        assert!(parse_codex_line(other.as_bytes()).is_none());
        assert!(parse_codex_line(b"{\"token_count\" \"rate_limits\" roto").is_none());
    }

    fn write(dir: &Path, name: &str, lines: &[String], mtime_ms: i64, tail: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("{}\n{tail}", lines.join("\n"))).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(mtime_ms as u64);
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
        p
    }

    #[test]
    fn newest_event_per_limit_id_wins_also_from_hidden_threads() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-codex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let filler = |n: usize| {
            (0..n).map(|i| json!({"timestamp": iso(NOW), "type": "response_item", "payload": {"type": "message", "n": i}}).to_string())
        };
        // Subagente (hilo oculto), el más reciente: dos eventos (vale el último),
        // solo `primary` de 10080 y pasado de 100 %; detrás, más de un bloque de
        // lectura y una última línea a medio escribir, que no cuenta.
        let hidden: Vec<String> = [
            json!({"timestamp": iso(NOW - DAY), "type": "session_meta", "payload": {"source": {"subagent": "review"}}}).to_string(),
            tc(NOW - DAY - 5_000, "codex", win(90.0, 10080, NOW + DAY), json!(null)),
            tc(NOW - DAY, "codex", win(112.0, 10080, NOW + DAY), json!(null)),
        ]
        .into_iter()
        .chain(filler(3000))
        .collect();
        let partial = tc(NOW, "codex", win(1.0, 10080, NOW + DAY), json!(null));
        let b = write(
            &dir,
            "rollout-b.jsonl",
            &hidden,
            NOW - DAY + 1_000,
            &partial[..60],
        );
        // Otro hilo algo anterior con otra familia de límites.
        let d = write(
            &dir,
            "rollout-d.jsonl",
            &[tc(
                NOW - DAY + 100,
                "codex_other",
                win(20.0, 300, NOW + DAY),
                json!(null),
            )],
            NOW - DAY + 500,
            "",
        );
        // Hilos más viejos que el dato más viejo ya encontrado: no se leen.
        let a = write(
            &dir,
            "rollout-a.jsonl",
            &[tc(
                NOW - 3 * DAY,
                "codex",
                win(40.0, 10080, NOW + DAY),
                json!(null),
            )],
            NOW - 3 * DAY,
            "",
        );
        let c = write(
            &dir,
            "rollout-c.jsonl",
            &[tc(
                NOW - 9 * DAY,
                "premium",
                win(1.0, 300, NOW),
                json!(null),
            )],
            NOW - 9 * DAY,
            "",
        );
        let mut sc = Scanner::default();
        let events = sc.codex_latest(&[a.clone(), b.clone(), c.clone(), d.clone()]);
        assert_eq!(
            events
                .iter()
                .map(|e| e.limit_id.as_str())
                .collect::<Vec<_>>(),
            ["codex", "codex_other"]
        );
        assert_eq!(
            (events[0].ts_ms, events[0].windows[0].used),
            (NOW - DAY, 112.0)
        );
        assert_eq!(events[1].windows[0].used, 20.0);
        assert!(sc.cache.contains_key(&b) && sc.cache.contains_key(&d));
        assert!(!sc.cache.contains_key(&a) && !sc.cache.contains_key(&c));

        let st = usage_from(&events, NOW);
        let AgentState::Ready(u) = &st else {
            panic!("{st:?}")
        };
        // La antigüedad es la del evento más nuevo de todos.
        assert_eq!(
            (u.plan.as_deref(), u.source, u.observed_ms),
            (Some("Plus"), Source::LocalLog, NOW - DAY + 100)
        );
        let labels: Vec<&str> = u.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["codex_other · 5 h", "semana"]);
        // Sin recortar y con el límite alcanzado.
        assert_eq!(
            (u.windows[1].pct, u.windows[1].limited),
            (Some(112.0), true)
        );

        // Con los reinicios ya pasados: «sin datos», sin 0 % y con la fecha del dato.
        match usage_from(&events, NOW + 2 * DAY) {
            AgentState::NoData {
                reason,
                last: Some(u),
            } => {
                assert!(reason.contains("ya se reiniciaron"), "{reason}");
                assert!(u.windows.iter().all(|w| w.pct.is_none()));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            usage_from(&[], NOW),
            AgentState::NoData { last: None, .. }
        ));
        // Sin cambios en disco, la segunda pasada sale de la caché; un archivo que ya no está sale de ella.
        assert_eq!(sc.codex_latest(&[b.clone(), d]), events);
        sc.codex_latest(&[b]);
        assert_eq!(sc.cache.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Con la lista de archivos de verdad (`Harness::Codex.units`): el rollout
    /// de un subagente, que el índice no lista, también cuenta.
    #[test]
    fn the_scanner_also_reads_the_rollouts_of_hidden_threads() {
        let home = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-codex-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let day = home.join("sessions").join("2026").join("11").join("22");
        std::fs::create_dir_all(&day).unwrap();
        let name = |id: &str| format!("rollout-2026-11-22T10-00-00-{id}.jsonl");
        let meta = |ts: i64, source: serde_json::Value| {
            json!({"timestamp": iso(ts), "type": "session_meta", "payload": {"source": source}})
                .to_string()
        };
        let (user_id, sub_id) = (
            "01900000-0000-7000-8000-0000000000a1",
            "01900000-0000-7000-8000-0000000000b2",
        );
        let user = [
            meta(NOW - 2 * DAY, json!("cli")),
            tc(
                NOW - 2 * DAY,
                "codex",
                win(10.0, 300, NOW + DAY),
                json!(null),
            ),
        ];
        write(&day, &name(user_id), &user, NOW - 2 * DAY, "");
        let sub = [
            meta(NOW - DAY, json!({"subagent": "review"})),
            tc(NOW - DAY, "codex", win(55.0, 300, NOW + DAY), json!(null)),
        ];
        write(&day, &name(sub_id), &sub, NOW - DAY, "");
        let st = Scanner::default().state(&home, NOW);
        let AgentState::Ready(u) = &st else {
            panic!("{st:?}")
        };
        assert_eq!((u.windows[0].pct, u.observed_ms), (Some(55.0), NOW - DAY));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn window_labels_come_from_their_length() {
        assert_eq!(label(Some(300)).0, "5 h");
        assert_eq!(label(Some(10080)).0, "semana");
        assert_eq!(label(Some(2880)).0, "2 d");
        assert_eq!(label(Some(120)).0, "2 h");
        assert_eq!(label(None).2, 4);
    }
}
