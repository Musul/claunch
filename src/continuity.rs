//! Evaluación común de políticas configuradas para continuidad por límites.
//!
//! Solo interpreta cuotas publicadas por el arnés. Nunca estima un porcentaje
//! a partir de los tokens de la conversación ni usa datos vencidos para
//! preparar un traspaso.

use crate::config::{ContinuityPolicy, ContinuityWindow};
use crate::data::limits::{self, AgentState, AgentUsage, Window};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stage {
    Disabled,
    Missing,
    Stale,
    Below,
    Warn,
    Prepare,
    Handoff,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Evaluation {
    pub stage: Stage,
    pub used_percent: Option<f64>,
}

pub fn evaluate(policy: Option<&ContinuityPolicy>, state: &AgentState, now_ms: i64) -> Evaluation {
    let Some(policy) = policy else {
        return Evaluation {
            stage: Stage::Disabled,
            used_percent: None,
        };
    };
    // El acceso normal viene de `ContinuityConfig::policy`, que ya filtra las
    // políticas apagadas. Mantener la condición aquí también evita que un
    // llamador futuro evalúe umbrales configurados pero sin activar.
    if !policy.enabled {
        return Evaluation {
            stage: Stage::Disabled,
            used_percent: None,
        };
    }
    let Some(usage) = state.usage() else {
        return Evaluation {
            stage: Stage::Missing,
            used_percent: None,
        };
    };
    evaluate_usage(policy, usage, now_ms)
}

fn evaluate_usage(policy: &ContinuityPolicy, usage: &AgentUsage, now_ms: i64) -> Evaluation {
    let max_age_ms = i64::from(policy.max_metric_age_seconds).saturating_mul(1_000);
    let age_ms = now_ms.saturating_sub(usage.fetched_ms);
    if age_ms < 0 || age_ms > max_age_ms {
        return Evaluation {
            stage: Stage::Stale,
            used_percent: None,
        };
    }
    let Some(pct) = selected_percent(usage, policy.window_selection, now_ms) else {
        return Evaluation {
            stage: Stage::Missing,
            used_percent: None,
        };
    };
    let stage = if pct >= f64::from(policy.handoff_percent) {
        Stage::Handoff
    } else if pct >= f64::from(policy.prepare_percent) {
        Stage::Prepare
    } else if pct >= f64::from(policy.warn_percent) {
        Stage::Warn
    } else {
        Stage::Below
    };
    Evaluation {
        stage,
        used_percent: Some(pct),
    }
}

pub(crate) fn selected_percent(
    usage: &AgentUsage,
    selection: ContinuityWindow,
    now_ms: i64,
) -> Option<f64> {
    if selection == ContinuityWindow::MostPressedActive {
        return limits::most_pressed(usage, now_ms);
    }
    let matches = |window: &&Window| match selection {
        ContinuityWindow::MostPressedActive => false,
        ContinuityWindow::FiveHours => window.rank == 0,
        ContinuityWindow::Weekly => matches!(window.rank, 1 | 2),
        ContinuityWindow::Monthly => window.rank == 3,
    };
    let usable = |window: &&Window| {
        window.pct.is_some() && window.resets_ms.is_none_or(|reset| reset > now_ms)
    };
    let active: Vec<_> = usage
        .windows
        .iter()
        .filter(matches)
        .filter(usable)
        .filter(|window| window.active)
        .collect();
    let windows = if active.is_empty() && usage.harness == crate::harness::Harness::Claude {
        usage
            .windows
            .iter()
            .filter(matches)
            .filter(usable)
            .collect()
    } else {
        active
    };
    windows
        .into_iter()
        .filter_map(|window| window.pct)
        .reduce(f64::max)
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "desactivada",
            Self::Missing => "sin métrica",
            Self::Stale => "dato vencido",
            Self::Below => "normal",
            Self::Warn => "aviso",
            Self::Prepare => "preparación",
            Self::Handoff => "umbral crítico",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::limits::{AgentUsage, Source, Window};
    use crate::harness::Harness;

    const NOW: i64 = 1_800_000_000_000;

    fn policy(window_selection: ContinuityWindow) -> ContinuityPolicy {
        ContinuityPolicy {
            enabled: true,
            window_selection,
            destinations: vec![Harness::Codex],
            ..Default::default()
        }
    }

    fn window(rank: u8, pct: Option<f64>, resets_ms: Option<i64>, active: bool) -> Window {
        Window {
            label: "ventana".into(),
            short: "v".into(),
            pct,
            resets_ms,
            active,
            limited: false,
            rank,
        }
    }

    fn ready(harness: Harness, fetched_ms: i64, windows: Vec<Window>) -> AgentState {
        AgentState::Ready(AgentUsage {
            harness,
            plan: None,
            windows,
            today: None,
            notice: None,
            limit_until: None,
            budgets: Vec::new(),
            notes: Vec::new(),
            source: Source::LocalLog,
            observed_ms: fetched_ms,
            fetched_ms,
        })
    }

    fn fresh_usage(harness: Harness, pct: f64) -> AgentState {
        ready(
            harness,
            NOW,
            vec![window(0, Some(pct), Some(NOW + 60_000), true)],
        )
    }

    #[test]
    fn disabled_or_absent_policy_never_evaluates() {
        let state = fresh_usage(Harness::Claude, 99.0);
        let none = evaluate(None, &state, NOW);
        assert_eq!((none.stage, none.used_percent), (Stage::Disabled, None));
        let mut default = ContinuityPolicy::default();
        assert!(!default.enabled);
        assert_eq!(evaluate(Some(&default), &state, NOW).stage, Stage::Disabled);
        default.enabled = false;
        default.warn_percent = 1;
        assert_eq!(evaluate(Some(&default), &state, NOW).stage, Stage::Disabled);
        // Sin estado de cuenta tampoco hay evaluación.
        assert_eq!(
            evaluate(None, &AgentState::Disabled, NOW).stage,
            Stage::Disabled
        );
    }

    #[test]
    fn missing_and_stale_metrics_are_not_used() {
        let p = policy(ContinuityWindow::MostPressedActive);
        for state in [
            AgentState::Disabled,
            AgentState::Loading { last: None },
            AgentState::NoData {
                reason: "sin dato".into(),
                last: None,
            },
        ] {
            let evaluation = evaluate(Some(&p), &state, NOW);
            assert_eq!(
                (evaluation.stage, evaluation.used_percent),
                (Stage::Missing, None)
            );
        }
        // Justo en el límite todavía vale; un milisegundo más es vencido.
        let at_edge = ready(
            Harness::Claude,
            NOW - 120_000,
            vec![window(0, Some(80.0), Some(NOW + 60_000), true)],
        );
        assert_eq!(evaluate(Some(&p), &at_edge, NOW).stage, Stage::Warn);
        let stale = ready(
            Harness::Claude,
            NOW - 120_001,
            vec![window(0, Some(80.0), Some(NOW + 60_000), true)],
        );
        assert_eq!(evaluate(Some(&p), &stale, NOW).stage, Stage::Stale);
        // Reloj hacia atrás: dato futuro tampoco es utilizable.
        let future = ready(
            Harness::Claude,
            NOW + 1,
            vec![window(0, Some(80.0), Some(NOW + 60_000), true)],
        );
        assert_eq!(evaluate(Some(&p), &future, NOW).stage, Stage::Stale);
        // Estado que conserva el último dato: se evalúa si es reciente.
        let last = Some(
            match ready(
                Harness::Claude,
                NOW,
                vec![window(0, Some(90.0), Some(NOW + 60_000), true)],
            ) {
                AgentState::Ready(u) => u,
                _ => unreachable!(),
            },
        );
        let loading = AgentState::Loading { last: last.clone() };
        assert_eq!(evaluate(Some(&p), &loading, NOW).stage, Stage::Handoff);
        let no_data = AgentState::NoData {
            reason: "fallo".into(),
            last,
        };
        assert_eq!(evaluate(Some(&p), &no_data, NOW).stage, Stage::Handoff);
    }

    #[test]
    fn no_compatible_or_expired_quota_returns_missing() {
        // Vacío o solo ventanas sin porcentaje o vencidas.
        let p = policy(ContinuityWindow::FiveHours);
        for state in [
            ready(Harness::Codex, NOW, Vec::new()),
            ready(
                Harness::Codex,
                NOW,
                vec![window(0, None, Some(NOW + 60_000), true)],
            ),
            ready(
                Harness::Codex,
                NOW,
                vec![window(0, Some(50.0), Some(NOW), true)],
            ),
            ready(
                Harness::Codex,
                NOW,
                vec![window(0, Some(50.0), Some(NOW - 1), true)],
            ),
        ] {
            let evaluation = evaluate(Some(&p), &state, NOW);
            assert_eq!(
                (evaluation.stage, evaluation.used_percent),
                (Stage::Missing, None)
            );
        }
        // La ventana de 5 h no es compatible con una selección semanal.
        let wrong_period = ready(
            Harness::Codex,
            NOW,
            vec![window(0, Some(95.0), Some(NOW + 60_000), true)],
        );
        let evaluation = evaluate(Some(&policy(ContinuityWindow::Weekly)), &wrong_period, NOW);
        assert_eq!(
            (evaluation.stage, evaluation.used_percent),
            (Stage::Missing, None)
        );
        // Una ventana inactiva no cuenta para selecciones explícitas…
        let inactive = ready(
            Harness::Codex,
            NOW,
            vec![window(1, Some(80.0), Some(NOW + 60_000), false)],
        );
        assert_eq!(
            evaluate(Some(&policy(ContinuityWindow::Weekly)), &inactive, NOW).stage,
            Stage::Missing
        );
        // …pero Claude conserva el respaldo histórico si todas están inactivas.
        let claude_inactive = ready(
            Harness::Claude,
            NOW,
            vec![window(1, Some(80.0), Some(NOW + 60_000), false)],
        );
        let evaluation = evaluate(
            Some(&policy(ContinuityWindow::Weekly)),
            &claude_inactive,
            NOW,
        );
        assert_eq!(
            (evaluation.stage, evaluation.used_percent),
            (Stage::Warn, Some(80.0))
        );
    }

    #[test]
    fn threshold_stages_follow_the_configured_percentages() {
        let p = policy(ContinuityWindow::FiveHours);
        for (pct, stage) in [
            (0.0, Stage::Below),
            (74.9, Stage::Below),
            (75.0, Stage::Warn),
            (84.9, Stage::Warn),
            (85.0, Stage::Prepare),
            (89.9, Stage::Prepare),
            (90.0, Stage::Handoff),
            (100.0, Stage::Handoff),
            (120.0, Stage::Handoff),
        ] {
            let evaluation = evaluate(Some(&p), &fresh_usage(Harness::Codex, pct), NOW);
            assert_eq!(evaluation.stage, stage, "{pct}");
            assert_eq!(evaluation.used_percent, Some(pct));
        }
    }

    #[test]
    fn window_selection_uses_highest_usable_percent_in_its_period() {
        let windows = vec![
            window(0, Some(40.0), Some(NOW + 60_000), true),
            window(1, Some(91.0), Some(NOW - 1), true), // vencida
            window(1, Some(78.0), Some(NOW + 60_000), true),
            window(2, Some(83.0), Some(NOW + 60_000), true),
            window(3, Some(96.0), Some(NOW + 60_000), true),
        ];
        let state = ready(Harness::Opencode, NOW, windows);
        let eval = |w| evaluate(Some(&policy(w)), &state, NOW);
        assert_eq!(eval(ContinuityWindow::FiveHours).used_percent, Some(40.0));
        assert_eq!(eval(ContinuityWindow::Weekly).used_percent, Some(83.0));
        assert_eq!(eval(ContinuityWindow::Monthly).used_percent, Some(96.0));
        assert_eq!(
            eval(ContinuityWindow::MostPressedActive).used_percent,
            Some(96.0)
        );
        assert_eq!(eval(ContinuityWindow::FiveHours).stage, Stage::Below);
        assert_eq!(eval(ContinuityWindow::Weekly).stage, Stage::Warn);
        assert_eq!(eval(ContinuityWindow::Monthly).stage, Stage::Handoff);
    }

    #[test]
    fn stage_labels_are_readable_and_stable() {
        assert_eq!(Stage::Disabled.label(), "desactivada");
        assert_eq!(Stage::Missing.label(), "sin métrica");
        assert_eq!(Stage::Stale.label(), "dato vencido");
        assert_eq!(Stage::Below.label(), "normal");
        assert_eq!(Stage::Warn.label(), "aviso");
        assert_eq!(Stage::Prepare.label(), "preparación");
        assert_eq!(Stage::Handoff.label(), "umbral crítico");
        assert_eq!(ContinuityWindow::FiveHours.label(), "5 horas");
        assert_eq!(ContinuityWindow::Weekly.label(), "semanal");
        assert_eq!(ContinuityWindow::Monthly.label(), "mensual");
    }
}
