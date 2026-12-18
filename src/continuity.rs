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
