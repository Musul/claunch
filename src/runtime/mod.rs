//! Supervisor local y persistencia compartida entre TUI y CLI.

#[cfg(unix)]
mod ipc;
#[cfg(unix)]
pub(crate) mod pty;
#[cfg(not(unix))]
#[allow(dead_code)]
pub(crate) mod pty {
    pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

    pub fn read_log(
        _id: &str,
        _offset: u64,
        _limit: usize,
    ) -> anyhow::Result<(String, u64, bool, u64)> {
        anyhow::bail!("el registro de salida del PTY solo está disponible en Unix")
    }
}
#[cfg_attr(not(unix), allow(dead_code))]
mod store;
#[cfg(unix)]
pub(crate) mod wake;
#[cfg(not(unix))]
#[allow(dead_code)]
mod ipc {
    pub fn serve() -> anyhow::Result<()> {
        anyhow::bail!("el supervisor persistente aún no está disponible en esta plataforma")
    }
    pub fn start() -> anyhow::Result<()> {
        anyhow::bail!("el supervisor persistente aún no está disponible en esta plataforma")
    }
    pub fn stop() -> anyhow::Result<bool> {
        anyhow::bail!("el supervisor persistente aún no está disponible en esta plataforma")
    }
    pub fn ping() -> anyhow::Result<Option<u32>> {
        Ok(None)
    }
    pub fn monitoring_active() -> bool {
        false
    }
    pub fn ensure_monitoring() -> anyhow::Result<()> {
        anyhow::bail!("la supervisión persistente aún no está disponible en esta plataforma")
    }
}

use std::process::ExitCode;

#[derive(Debug, Clone)]
pub(crate) struct PersistedExecution {
    pub id: String,
    pub session_id: String,
    pub command: String,
    pub cwd: Option<String>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub output: String,
    pub output_truncated: bool,
    pub updated_ms: i64,
}

pub fn cli(args: &[String]) -> ExitCode {
    let result = match args.first().map(String::as_str).unwrap_or("status") {
        "serve" => ipc::serve(),
        "start" => ipc::start().map(|_| println!("Supervisor claunch iniciado.")),
        "stop" => ipc::stop().map(|stopped| {
            println!(
                "{}",
                if stopped {
                    "Supervisor detenido."
                } else {
                    "Supervisor ya estaba detenido."
                }
            )
        }),
        "status" => match ipc::ping() {
            Ok(Some(pid)) => {
                println!("Supervisor activo · pid {pid}");
                Ok(())
            }
            Ok(None) => {
                println!("Supervisor detenido");
                Ok(())
            }
            Err(err) => Err(err),
        },
        other => Err(anyhow::anyhow!(
            "uso: claunch supervisor [status|start|stop|serve] (no se reconoce {other})"
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("claunch supervisor: {err:#}");
            ExitCode::from(1)
        }
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) mod client {
    use crate::data::process_history::ProcessEvent;

    #[cfg_attr(test, allow(dead_code))]
    pub fn monitoring_active() -> bool {
        #[cfg(unix)]
        {
            return super::ipc::ping().is_ok_and(|pid| pid.is_some());
        }
        #[cfg(not(unix))]
        false
    }

    pub fn ensure_monitoring() -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            return super::ipc::start();
        }
        #[cfg(not(unix))]
        anyhow::bail!("la supervisión persistente aún no está disponible en esta plataforma")
    }

    pub fn persist_execution(execution: &super::PersistedExecution) -> anyhow::Result<()> {
        super::store::Store::open()?.save_execution(execution)
    }

    pub fn list_executions(session_id: &str) -> Vec<super::PersistedExecution> {
        match try_list_executions(session_id) {
            Ok(executions) => executions,
            Err(error) => {
                crate::warn_log!("supervisor: no se pudieron recuperar ejecuciones: {error:#}");
                Vec::new()
            }
        }
    }

    pub fn try_list_executions(session_id: &str) -> anyhow::Result<Vec<super::PersistedExecution>> {
        super::store::Store::open()?.list_executions(session_id)
    }

    #[cfg(unix)]
    pub fn append_events(events: &[ProcessEvent]) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        super::ipc::request(&super::ipc::Request::AppendEvents {
            events: events.to_vec(),
        })?;
        Ok(())
    }

    #[cfg(not(unix))]
    pub fn append_events(_events: &[ProcessEvent]) -> anyhow::Result<()> {
        anyhow::bail!("IPC del supervisor aún no está disponible en esta plataforma")
    }

    /// Conversaciones con eventos en la réplica del supervisor (una sola
    /// lectura; si falla, se avisa y se trata como vacío).
    pub fn event_session_ids() -> std::collections::HashSet<String> {
        super::store::Store::event_session_ids().unwrap_or_else(|err| {
            crate::warn_log!("supervisor: no se pudo listar conversaciones con eventos: {err:#}");
            Default::default()
        })
    }

    #[cfg(unix)]
    pub fn list_events(session_id: &str, after_sequence: u64, limit: usize) -> Vec<ProcessEvent> {
        let result = super::ipc::request(&super::ipc::Request::ListEvents {
            session_id: session_id.to_string(),
            after_sequence,
            limit: limit.clamp(1, 500),
        });
        match result {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_default(),
            Ok(None) => Vec::new(),
            Err(err) => {
                crate::warn_log!("supervisor: no se pudieron consultar eventos: {err:#}");
                Vec::new()
            }
        }
    }

    #[cfg(not(unix))]
    pub fn list_events(
        _session_id: &str,
        _after_sequence: u64,
        _limit: usize,
    ) -> Vec<ProcessEvent> {
        Vec::new()
    }
}
