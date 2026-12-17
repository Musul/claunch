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
    if marker.set_name.is_some() {
        history.set_name.clone_from(&marker.set_name);
    }
    if marker.coordination_run_id.is_some() {
        history
            .coordination_run_id
            .clone_from(&marker.coordination_run_id);
    }
    if marker.coordination_member_id.is_some() {
        history
            .coordination_member_id
            .clone_from(&marker.coordination_member_id);
    }
    let mut processes: HashMap<(u32, String), TrackedProcess> = history
        .processes
        .drain(..)
        .map(|p| ((p.pid, p.proc_start.clone()), p))
        .collect();
    for process in &marker.processes {
        processes.insert((process.pid, process.proc_start.clone()), process.clone());
    }
    history.processes = processes.into_values().collect();
    history.processes.sort_by_key(|p| (p.started_ms, p.pid));
    if history.processes.len() > 500 {
        let drop = history.processes.len() - 500;
        history.processes.drain(..drop);
    }
    crate::util::write_atomic(&path, &serde_json::to_vec(&history)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Historial acotado a una conversación indexada.
pub fn load(harness: Harness, session_id: &str) -> (Vec<TrackedProcess>, Option<String>) {
    let path = path(harness, session_id);
    let Ok(bytes) = std::fs::read(path) else {
        return (Vec::new(), None);
    };
    match serde_json::from_slice::<History>(&bytes) {
        Ok(history) => (history.processes, history.set_name),
        Err(err) => {
            crate::warn_log!("process-history: historial ilegible: {err}");
            (Vec::new(), None)
        }
    }
}
