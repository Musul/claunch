//! Inventario durable de procesos observados bajo las sesiones de claunch.
//!
//! Solo guarda identidad y nombre de proceso, nunca argv ni salida. Un archivo
//! por sesión permite recuperarlo sin mantener un supervisor residente.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::data::live::{Marker, TrackedProcess};
use crate::harness::Harness;

#[derive(Debug, Default, Serialize, Deserialize)]
struct History {
    #[serde(default)]
    set_name: Option<String>,
    #[serde(default)]
    coordination_run_id: Option<String>,
    #[serde(default)]
    coordination_member_id: Option<String>,
    #[serde(default)]
    processes: Vec<TrackedProcess>,
    #[serde(default)]
    events: Vec<ProcessEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessEvent {
    #[serde(default = "event_schema_version")]
    pub schema_version: u16,
    pub event_id: String,
    pub sequence: u64,
    pub kind: String,
    pub session_id: String,
    pub harness: String,
    pub pid: u32,
    pub process_start: String,
    pub process_name: String,
    pub set_name: Option<String>,
    pub coordination_run_id: Option<String>,
    pub coordination_member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_log_id: Option<String>,
    pub occurred_ms: i64,
    pub observed_ms: i64,
    pub exit_code: Option<i32>,
}

fn event_schema_version() -> u16 {
    1
}

fn history_path(harness: Harness, session_id: &str) -> PathBuf {
    let id = session_id
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    crate::paths::data_dir()
        .join("process-history")
        .join(format!("{}-{id}.json", harness.id()))
}

/// Archiva lo observado para una sesión conocida o un marcador aún sin id.
/// Los eventos repetidos actualizan el estado por identidad de proceso
/// (PID + hora de creación).
pub fn archive(marker: &Marker) -> anyhow::Result<()> {
    // También guarda una identidad provisional antes de que el arnés publique
    // el id del chat. Esto permite reconocer, tras una caída, que un proceso
    // receptor llegó a arrancar y evita lanzarlo otra vez a ciegas.
    let session_id = marker
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("claunch:{}", marker.pid));
    let path = history_path(marker.harness, &session_id);
    let dir = path.parent().context("ruta de historial sin directorio")?;
    std::fs::create_dir_all(dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut history = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<History>(&bytes)
            .with_context(|| format!("historial ilegible: {}", path.display()))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => History::default(),
        Err(err) => return Err(err).with_context(|| format!("no se pudo leer {}", path.display())),
    };
    let provisional_path = marker
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|_| history_path(marker.harness, &format!("claunch:{}", marker.pid)))
        .filter(|candidate| candidate != &path && candidate.is_file());
    let migrated_provisional = if let Some(provisional_path) = provisional_path {
        let bytes = std::fs::read(&provisional_path).with_context(|| {
            format!(
                "no se pudo leer el historial provisional {}",
                provisional_path.display()
            )
        })?;
        let provisional: History = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "historial provisional ilegible: {}",
                provisional_path.display()
            )
        })?;
        let mut event_ids: std::collections::HashSet<String> = history
            .events
            .iter()
            .map(|event| event.event_id.clone())
            .collect();
        let mut provisional_events = provisional.events;
        provisional_events.sort_by_key(|event| event.sequence);
        let mut next_sequence = history
            .events
            .iter()
            .map(|event| event.sequence)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        for mut event in provisional_events {
            event.session_id.clone_from(&session_id);
            if event_ids.insert(event.event_id.clone()) {
                event.sequence = next_sequence;
                next_sequence = next_sequence.saturating_add(1);
                history.events.push(event);
            }
        }
        let mut processes: HashMap<(u32, String), TrackedProcess> = history
            .processes
            .drain(..)
            .map(|process| ((process.pid, process.proc_start.clone()), process))
            .collect();
        for process in provisional.processes {
            processes
                .entry((process.pid, process.proc_start.clone()))
                .or_insert(process);
        }
        history.processes = processes.into_values().collect();
        history.set_name = history.set_name.or(provisional.set_name);
        history.coordination_run_id = history
            .coordination_run_id
            .or(provisional.coordination_run_id);
        history.coordination_member_id = history
            .coordination_member_id
            .or(provisional.coordination_member_id);
        Some(provisional_path)
    } else {
        None
    };
    let metadata_changed = marker.set_name != history.set_name
        || marker.coordination_run_id != history.coordination_run_id
        || marker.coordination_member_id != history.coordination_member_id;
    history.set_name.clone_from(&marker.set_name);
    history
        .coordination_run_id
        .clone_from(&marker.coordination_run_id);
    history
        .coordination_member_id
        .clone_from(&marker.coordination_member_id);
    let prior: HashMap<(u32, String), TrackedProcess> = history
        .processes
        .iter()
        .cloned()
        .map(|p| ((p.pid, p.proc_start.clone()), p))
        .collect();
    let mut new_events = Vec::new();
    for process in &marker.processes {
        let previous = prior.get(&(process.pid, process.proc_start.clone()));
        match previous {
            None => {
                new_events.push(event(
                    marker,
                    &session_id,
                    process,
                    "process_started",
                    process.first_seen_ms,
                ));
                match process.state.as_str() {
                    "ended" => new_events.push(event(
                        marker,
                        &session_id,
                        process,
                        ended_event_kind(process),
                        process.ended_ms.unwrap_or(process.last_seen_ms),
                    )),
                    "detached" => new_events.push(event(
                        marker,
                        &session_id,
                        process,
                        "process_detached",
                        process.last_seen_ms,
                    )),
                    _ => {}
                }
            }
            Some(previous) if previous.state != process.state => {
                let (kind, occurred_ms) = match process.state.as_str() {
                    "ended" => (
                        ended_event_kind(process),
                        process.ended_ms.unwrap_or(process.last_seen_ms),
                    ),
                    "detached" => ("process_detached", process.last_seen_ms),
                    "running" => ("process_recovered", process.last_seen_ms),
                    _ => continue,
                };
                new_events.push(event(marker, &session_id, process, kind, occurred_ms));
            }
            Some(_) => {}
        }
    }
    if new_events.is_empty() && !metadata_changed && migrated_provisional.is_none() {
        return Ok(());
    }
    let next = history
        .events
        .iter()
        .map(|event| event.sequence)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    for (offset, e) in new_events.iter_mut().enumerate() {
        e.sequence = next.saturating_add(offset as u64);
    }
    let appended = new_events.clone();
    history.events.extend(new_events);
    let mut processes: HashMap<(u32, String), TrackedProcess> = prior;
    for process in &marker.processes {
        processes.insert((process.pid, process.proc_start.clone()), process.clone());
    }
    history.processes = processes.into_values().collect();
    history.processes.sort_by_key(|p| (p.started_ms, p.pid));
    if history.processes.len() > 500 {
        let drop = history.processes.len() - 500;
        history.processes.drain(..drop);
    }
    if history.events.len() > 2_000 {
        let drop = history.events.len() - 2_000;
        history.events.drain(..drop);
    }
    crate::util::write_atomic(&path, &serde_json::to_vec(&history)?)?;
    if let Some(provisional_path) = migrated_provisional {
        if let Err(error) = std::fs::remove_file(&provisional_path) {
            crate::warn_log!(
                "process-history: no se pudo retirar el historial provisional {}: {error}",
                provisional_path.display()
            );
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(unix)]
    if !appended.is_empty()
        && let Err(err) = crate::runtime::client::append_events(&appended)
    {
        crate::warn_log!("process-history: no se pudieron replicar eventos al supervisor: {err:#}");
    }
    for event in &appended {
        if let Err(err) = crate::coordination::publish_runtime_event(event) {
            crate::warn_log!("process-history: no se pudo notificar evento al miembro: {err:#}");
        }
    }
    Ok(())
}

fn ended_event_kind(process: &TrackedProcess) -> &'static str {
    if process.exit_code.is_none()
        && crate::data::live::process_from_previous_boot(&process.proc_start)
    {
        "local_process_lost_after_host_restart"
    } else {
        "process_ended"
    }
}

/// Historial acotado a una conversación indexada.
fn event(
    marker: &Marker,
    session_id: &str,
    process: &TrackedProcess,
    kind: &str,
    occurred_ms: i64,
) -> ProcessEvent {
    ProcessEvent {
        schema_version: 1,
        event_id: format!(
            "{}:{}:{}:{}:{}",
            marker.harness.id(),
            process.pid,
            process.proc_start,
            kind,
            occurred_ms
        ),
        sequence: 0,
        kind: kind.to_string(),
        session_id: session_id.to_string(),
        harness: marker.harness.id().to_string(),
        pid: process.pid,
        process_start: process.proc_start.clone(),
        process_name: process.name.clone(),
        set_name: process.set_name.clone().or_else(|| marker.set_name.clone()),
        coordination_run_id: process
            .coordination_run_id
            .clone()
            .or_else(|| marker.coordination_run_id.clone()),
        coordination_member_id: process
            .coordination_member_id
            .clone()
            .or_else(|| marker.coordination_member_id.clone()),
        output_log_id: marker.output_log_id.clone(),
        occurred_ms,
        observed_ms: crate::util::now_ms(),
        exit_code: process.exit_code,
    }
}

/// Historial acotado a una conversación indexada.
pub fn load(
    harness: Harness,
    session_id: &str,
    supervised: &std::collections::HashSet<String>,
) -> (Vec<TrackedProcess>, Option<String>, Vec<ProcessEvent>) {
    let path = history_path(harness, session_id);
    let mut history = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<History>(&bytes) {
            Ok(history) => history,
            Err(err) => {
                crate::warn_log!("process-history: historial ilegible: {err}");
                History::default()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => History::default(),
        Err(err) => {
            crate::warn_log!("process-history: no se pudo leer {}: {err}", path.display());
            History::default()
        }
    };
    let mut sequences: std::collections::HashSet<(String, u64)> = history
        .events
        .iter()
        .map(|e| (e.session_id.clone(), e.sequence))
        .collect();
    // Solo se consulta al supervisor por las conversaciones con eventos: antes se
    // hacía una petición IPC por sesión y retrasaba la carga inicial.
    if path.exists() || supervised.contains(session_id) {
        for event in crate::runtime::client::list_events(session_id, 0, 500) {
            if sequences.insert((event.session_id.clone(), event.sequence)) {
                history.events.push(event);
            }
        }
    }
    history.events.sort_by_key(|e| e.sequence);
    if history.events.len() > 2_000 {
        let drop = history.events.len() - 2_000;
        history.events.drain(..drop);
    }
    (history.processes, history.set_name, history.events)
}
