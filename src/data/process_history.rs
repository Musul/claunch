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

fn path(harness: Harness, session_id: &str) -> PathBuf {
    let id = session_id
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    crate::paths::data_dir()
        .join("process-history")
        .join(format!("{}-{id}.json", harness.id()))
}

/// Archiva lo observado para una sesión conocida. Los eventos repetidos
/// actualizan el estado por identidad de proceso (PID + hora de creación).
pub fn archive(marker: &Marker) -> anyhow::Result<()> {
    let Some(session_id) = marker.session_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let path = path(marker.harness, session_id);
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
                    session_id,
                    process,
                    "process_started",
                    process.first_seen_ms,
                ));
                match process.state.as_str() {
                    "ended" => new_events.push(event(
                        marker,
                        session_id,
                        process,
                        "process_ended",
                        process.ended_ms.unwrap_or(process.last_seen_ms),
                    )),
                    "detached" => new_events.push(event(
                        marker,
                        session_id,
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
                        "process_ended",
                        process.ended_ms.unwrap_or(process.last_seen_ms),
                    ),
                    "detached" => ("process_detached", process.last_seen_ms),
                    "running" => ("process_recovered", process.last_seen_ms),
                    _ => continue,
                };
                new_events.push(event(marker, session_id, process, kind, occurred_ms));
            }
            Some(_) => {}
        }
    }
    if new_events.is_empty() && !metadata_changed {
        return Ok(());
    }
    let next = history
        .events
        .last()
        .map_or(1, |e| e.sequence.saturating_add(1));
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
        event_id: uuid::Uuid::new_v4().to_string(),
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
) -> (Vec<TrackedProcess>, Option<String>, Vec<ProcessEvent>) {
    let path = path(harness, session_id);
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
    let supervisor_db = crate::paths::data_dir()
        .join("runtime")
        .join("supervisor.sqlite3");
    if path.exists() || supervisor_db.exists() {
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
