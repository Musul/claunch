//! Antigravity: `agy -p "/usage" --output-format json` (agy 1.1.11 o posterior),
//! **solo** cuando el usuario lo pide (tecla `r` del panel o `claunch usage
//! --agy`): ejecutar agy usa la red con su cuenta y puede disparar su
//! actualizador. Entre medias se muestra el último dato guardado con su
//! antigüedad; caduca al pasar su `reset_time`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::{AgentState, AgentUsage, Source, Window, child, store};
use crate::harness::Harness;

pub(super) const TIMEOUT: Duration = Duration::from_secs(60);

pub(super) const NOT_SUPPORTED: &str =
    "este agy no admite /usage en modo -p (hace falta la 1.1.11 o posterior)";
const API_KEY: &str = "agy usa una clave de API: no hay cuota de cuenta";
const NEVER: &str = "sin consultar todavía: pulsa r en este panel (unos 20 s)";
const EXPIRED: &str = "el último dato caducó: pulsa r en este panel";
// Lo mismo en `claunch usage`, donde no hay panel.
const NEVER_CLI: &str = "sin consultar todavía: claunch usage --agy lo consulta (unos 20 s)";
const EXPIRED_CLI: &str = "el último dato caducó: claunch usage --agy lo consulta de nuevo";

/// Primer valor JSON del texto.
fn first_json(text: &str) -> Option<Value> {
    let at = text.find('{')?;
    serde_json::Deserializer::from_str(&text[at..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

/// Ventana de cuota con nombre legible y su orden.
fn window_label(window: &str) -> (String, u8) {
    match window {
        "weekly" => ("semana".into(), 2),
        // Otras ventanas (la de 5 h que cita la documentación) no se han visto en JSON.
        other => (other.replace('_', " "), 4),
    }
}

/// Ventanas de la respuesta de `/usage`. `Err` si no es la respuesta de esa orden.
pub(super) fn parse_agy_usage(text: &str, now: i64) -> Result<AgentUsage, String> {
    let v = first_json(text).ok_or(NOT_SUPPORTED)?;
    let cmd = v
        .get("command")
        .filter(|c| c.get("name").and_then(Value::as_str) == Some("usage"))
        .ok_or(NOT_SUPPORTED)?;
    // Según su CHANGELOG no abre ninguna conversación; si un día lo hiciera,
    // se indexaría como sesión de Antigravity en la carpeta de datos de claunch.
    let left_conversation = v
        .get("conversation_id")
        .and_then(Value::as_str)
        .is_some_and(|c| !c.is_empty())
        || v.get("num_turns")
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 0);
    if left_conversation {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            crate::warn_log!(
                "agy -p \"/usage\" dejó una conversación (num_turns > 0 o conversation_id): revisa la versión de agy"
            );
        }
    }
    let mut windows = Vec::new();
    for g in cmd
        .pointer("/data/groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let group = g.get("name").and_then(Value::as_str).unwrap_or("modelos");
        for b in g
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (short, rank) = window_label(b.get("window").and_then(Value::as_str).unwrap_or(""));
            // Solo la fracción restante da porcentaje; una cantidad suelta, no.
            let pct = b
                .get("remaining_fraction")
                .and_then(Value::as_f64)
                .map(|f| (1.0 - f) * 100.0);
            windows.push(Window {
                label: format!("{group} · {short}"),
                short,
                pct,
                resets_ms: b
                    .get("reset_time")
                    .and_then(Value::as_str)
                    .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                    .map(|t| t.as_millisecond()),
                active: !b.get("disabled").and_then(Value::as_bool).unwrap_or(false),
                limited: pct.is_some_and(|p| p >= 100.0),
                rank,
            });
        }
    }
    windows.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.label.cmp(&b.label)));
    Ok(AgentUsage {
        windows,
        ..AgentUsage::empty(Harness::Antigravity, Source::AgentCli, now)
    })
}

/// Ejecuta la consulta con el comando de `Env`, desde la carpeta de datos de
/// claunch (no se toca ningún repo).
pub(super) fn query(cmd: &[String], dir: &Path, now: i64) -> Result<AgentUsage, String> {
    let (program, mut args) = child::program(cmd).ok_or("sin comando de agy")?;
    args.extend(["-p", "/usage", "--output-format", "json"].map(String::from));
    let out =
        child::run(&program, &args, dir, dir, TIMEOUT).map_err(|e| e.describe("agy", TIMEOUT))?;
    match out.code {
        Some(2) if std::env::var_os("GEMINI_API_KEY").is_some() => Err(API_KEY.into()),
        Some(0) => parse_agy_usage(&out.stdout, now),
        _ => Err(NOT_SUPPORTED.into()),
    }
}

/// El último dato (guardado en disco) y el resultado de la última consulta.
pub(super) struct Tracker {
    dir: PathBuf,
    last: Option<AgentUsage>,
    reason: Option<String>,
    pub running: bool,
    /// Para `claunch usage`: los motivos no hablan del panel.
    cli: bool,
}

impl Tracker {
    pub(super) fn new(dir: &Path) -> Tracker {
        Tracker {
            dir: dir.to_path_buf(),
            last: store::load(dir, Harness::Antigravity),
            reason: None,
            running: false,
            cli: false,
        }
    }

    /// El de `claunch usage`.
    pub(super) fn for_cli(dir: &Path) -> Tracker {
        Tracker {
            cli: true,
            ..Tracker::new(dir)
        }
    }

    /// Resultado de una consulta. Devuelve el motivo del fallo para el log: lo
    /// registra quien llama (así las pruebas no escriben en el log real).
    #[must_use]
    pub(super) fn done(&mut self, result: Result<AgentUsage, String>, now: i64) -> Option<String> {
        self.running = false;
        match result {
            Ok(u) => {
                store::save(&self.dir, &u, now);
                self.last = Some(u);
                self.reason = None;
                None
            }
            Err(reason) => {
                self.reason = Some(reason.clone());
                Some(reason)
            }
        }
    }

    pub(super) fn state(&self, now: i64) -> AgentState {
        if self.running {
            return AgentState::Loading {
                last: self.last.clone(),
            };
        }
        let (never, expired) = if self.cli {
            (NEVER_CLI, EXPIRED_CLI)
        } else {
            (NEVER, EXPIRED)
        };
        let Some(u) = &self.last else {
            return AgentState::NoData {
                reason: self.reason.clone().unwrap_or_else(|| never.into()),
                last: None,
            };
        };
        let live = u
            .windows
            .iter()
            .any(|w| w.pct.is_some() && w.resets_ms.is_none_or(|r| r > now));
        match (&self.reason, live) {
            (None, true) => AgentState::Ready(u.clone()),
            // La consulta falló pero el dato anterior sigue valiendo: se muestra con el motivo.
            (Some(r), true) => AgentState::Ready(AgentUsage {
                notes: vec![r.clone()],
                ..u.clone()
            }),
            (r, false) => {
                let reason = r.clone().unwrap_or_else(|| {
                    if u.windows.is_empty() {
                        "agy no devolvió ninguna cuota".into()
                    } else {
                        expired.into()
                    }
                });
                AgentState::NoData {
                    reason,
                    last: Some(u.clone()),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_000_000_000;

    /// Forma de la respuesta real de agy 1.5.11, con valores inventados.
    fn answer(fraction: f64, reset: &str) -> String {
        format!(
            r#"{{"conversation_id":"","status":"SUCCESS","response":"Modelos A\tWeekly Limit Remaining\t30%\t{reset}\n","duration_seconds":0,"num_turns":0,
               "usage":{{"input_tokens":0,"output_tokens":0}},
               "command":{{"name":"usage","data":{{"description":"Cuota semanal por grupo.","groups":[
                 {{"name":"Modelos A","description":"Modelos de prueba","buckets":[{{"id":"a-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":{fraction},"reset_time":"{reset}"}}]}},
                 {{"name":"Modelos B","description":"Otros","buckets":[{{"id":"b-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"{reset}"}},
                                                                    {{"id":"b-otra","name":"Otra","window":"five_hour","remaining_amount":3}}]}}]}}}}}}"#
        )
    }

    #[test]
    fn usage_answer_becomes_windows() {
        let u = parse_agy_usage(&answer(0.3, "2026-11-26T17:53:45Z"), NOW).unwrap();
        let got: Vec<(&str, Option<i64>, u8)> = u
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.pct.map(|p| p.round() as i64), w.rank))
            .collect();
        assert_eq!(
            got,
            [
                ("Modelos A · semana", Some(70), 2),
                ("Modelos B · semana", Some(0), 2),
                ("Modelos B · five hour", None, 4)
            ]
        );
        assert_eq!(
            u.windows[0].resets_ms,
            Some(
                "2026-11-26T17:53:45Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .as_millisecond()
            )
        );
        assert_eq!(
            (u.harness, u.source, u.observed_ms),
            (Harness::Antigravity, Source::AgentCli, NOW)
        );
        // Otra orden, texto suelto o un agy antiguo: no admite `/usage`.
        assert_eq!(
            parse_agy_usage(
                &answer(0.3, "x").replace("\"name\":\"usage\"", "\"name\":\"quota\""),
                NOW
            ),
            Err(NOT_SUPPORTED.into())
        );
        assert_eq!(
            parse_agy_usage("Unknown flag: -p", NOW),
            Err(NOT_SUPPORTED.into())
        );
    }

    #[test]
    fn last_answer_survives_restarts_and_expires_with_its_reset() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut t = Tracker::new(&dir);
        assert!(matches!(
            t.state(NOW),
            AgentState::NoData { last: None, .. }
        ));
        let reset = jiff::Timestamp::from_millisecond(NOW + 3_600_000)
            .unwrap()
            .to_string();
        assert_eq!(
            t.done(parse_agy_usage(&answer(0.25, &reset), NOW), NOW),
            None
        );
        assert!(matches!(t.state(NOW), AgentState::Ready(_)));
        // Otra TUI (o tras reiniciar) lo lee de disco.
        let t2 = Tracker::new(&dir);
        assert!(matches!(t2.state(NOW), AgentState::Ready(_)));
        // Pasado el reinicio, «sin datos» con el último dato a la vista.
        assert_eq!(
            t2.state(NOW + 2 * 3_600_000),
            AgentState::NoData {
                reason: EXPIRED.into(),
                last: t2.last.clone()
            }
        );
        // Un fallo no borra el dato válido; su motivo es para el log.
        assert_eq!(
            t.done(Err(NOT_SUPPORTED.into()), NOW).as_deref(),
            Some(NOT_SUPPORTED)
        );
        let AgentState::Ready(u) = t.state(NOW) else {
            panic!()
        };
        assert_eq!(u.notes, [NOT_SUPPORTED]);
        t.running = true;
        assert!(matches!(
            t.state(NOW),
            AgentState::Loading { last: Some(_) }
        ));
        // En `claunch usage` no hay panel en el que pulsar r.
        let cli = Tracker::for_cli(&dir);
        assert_eq!(
            cli.state(NOW + 2 * 3_600_000),
            AgentState::NoData {
                reason: EXPIRED_CLI.into(),
                last: cli.last.clone()
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
        let never = Tracker::for_cli(&dir).state(NOW);
        assert_eq!(
            never,
            AgentState::NoData {
                reason: NEVER_CLI.into(),
                last: None
            }
        );
        for reason in [NEVER_CLI, EXPIRED_CLI] {
            assert!(!reason.contains("panel") && reason.contains("claunch usage --agy"));
        }
    }
}
