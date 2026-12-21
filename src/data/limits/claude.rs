//! Claude: la consulta de `data::usage` tal cual (API de uso del plan cada
//! minuto con su credencial, `usage.json` compartido con las ventanas de la
//! 0.4, respeto de 429), adaptada al modelo común.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use super::{AgentState, AgentUsage, Source, Window};
use crate::data::WorkerMsg;
use crate::data::usage::{self, Outcome, Usage};
use crate::harness::Harness;

/// Una ventana por límite del plan.
pub(super) fn to_agent(u: &Usage) -> AgentUsage {
    let windows = u
        .limits
        .iter()
        .map(|l| Window {
            label: l.label.clone(),
            short: l.short.clone(),
            pct: Some(l.pct),
            resets_ms: l.resets_ms,
            active: l.active,
            limited: l.pct >= 100.0,
            rank: l.rank,
        })
        .collect();
    AgentUsage {
        plan: u.plan_label(),
        windows,
        observed_ms: u.fetched_ms,
        ..AgentUsage::empty(Harness::Claude, Source::Api, u.fetched_ms)
    }
}

/// Estado a partir de una lectura; un fallo conserva el último dato bueno.
pub(super) fn state(outcome: Outcome) -> AgentState {
    match outcome {
        Outcome::Fresh(u) => AgentState::Ready(to_agent(&u)),
        Outcome::Failed { reason, last } => AgentState::NoData {
            reason,
            last: last.as_ref().map(to_agent),
        },
    }
}

/// Una sola lectura (para `claunch usage`).
pub(super) fn once(home: &Path) -> AgentState {
    if !home.is_dir() {
        return no_home();
    }
    state(usage::poll(&usage::agent(), home).0)
}

pub(super) fn no_home() -> AgentState {
    AgentState::NoData {
        reason: "sin sesión de Claude: ejecuta claude e inicia sesión".into(),
        last: None,
    }
}

/// Hilo propio, como en la 0.4: lee al arrancar y luego cuando toca según la
/// caché compartida y los 429. Va aparte del hilo de límites porque la
/// consulta puede tardar hasta 15 s y no debe retrasar las lecturas locales.
pub(super) fn spawn(home: PathBuf, tx: Sender<WorkerMsg>) {
    let spawned = std::thread::Builder::new()
        .name("claunch-usage".into())
        .spawn(move || {
            let agent = usage::agent();
            let mut last: Option<Usage> = None;
            let mut last_reason = String::new();
            loop {
                let (outcome, wait) = usage::poll(&agent, &home);
                let outcome = match outcome {
                    Outcome::Fresh(u) => {
                        last = Some(u.clone());
                        last_reason.clear();
                        Outcome::Fresh(u)
                    }
                    Outcome::Failed {
                        reason,
                        last: cached,
                    } => {
                        if reason != last_reason {
                            crate::warn_log!("uso del plan: {reason}");
                            last_reason = reason.clone();
                        }
                        // El dato más nuevo entre el propio y el de la caché.
                        let best = match (cached, last.clone()) {
                            (Some(a), Some(b)) => {
                                Some(if a.fetched_ms >= b.fetched_ms { a } else { b })
                            }
                            (a, b) => a.or(b),
                        };
                        Outcome::Failed { reason, last: best }
                    }
                };
                if tx
                    .send(WorkerMsg::Limits(Harness::Claude, state(outcome)))
                    .is_err()
                {
                    return;
                }
                std::thread::sleep(wait);
            }
        });
    if let Err(e) = spawned {
        crate::warn_log!("no se pudo crear el hilo de uso del plan: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::usage::Limit;

    #[test]
    fn plan_limits_become_windows_and_failures_keep_the_last_data() {
        let limit = |short: &str, pct: f64, active: bool, rank: u8| Limit {
            label: short.into(),
            short: short.into(),
            pct,
            resets_ms: Some(9),
            active,
            rank,
        };
        let u = Usage {
            limits: vec![
                limit("5 h", 100.0, true, 0),
                limit("semana", 40.0, false, 1),
            ],
            plan: Some("max".into()),
            fetched_ms: 7,
        };
        let a = to_agent(&u);
        assert_eq!(
            (
                a.harness,
                a.plan.as_deref(),
                a.source,
                a.observed_ms,
                a.fetched_ms
            ),
            (Harness::Claude, Some("Max"), Source::Api, 7, 7)
        );
        assert_eq!(a.windows.len(), 2);
        assert!(a.windows[0].limited && !a.windows[1].limited && !a.windows[1].active);
        assert_eq!(
            state(Outcome::Fresh(u.clone())),
            AgentState::Ready(a.clone())
        );
        let failed = state(Outcome::Failed {
            reason: "sin conexión".into(),
            last: Some(u),
        });
        assert_eq!(
            failed,
            AgentState::NoData {
                reason: "sin conexión".into(),
                last: Some(a)
            }
        );
    }
}
