use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{Command, Event};

const MAX_EVENT_LINE: usize = 16 * 1024 * 1024;

struct ActiveTurn {
    child: Child,
    output: Receiver<Result<Value, String>>,
    marker: Option<PathBuf>,
    interrupted: bool,
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let status = self.child.wait().ok().and_then(|status| status.code());
        if let Some(marker) = self.marker.take() {
            crate::data::live::finish_marker(&marker, status);
            let _ = std::fs::remove_file(marker);
        }
    }
}

pub(super) fn run(
    command: Vec<String>,
    cwd: PathBuf,
    session_id: Option<String>,
    model: Option<String>,
    developer_instructions: Option<String>,
    coordination: Option<crate::coordination::Identity>,
    commands: Receiver<Command>,
    events: Sender<Event>,
) -> anyhow::Result<()> {
    let Some((program, prefix)) = command.split_first() else {
        bail!("no se encontró el ejecutable de OpenCode");
    };
    let mut known_session = session_id;
    if let Some(id) = known_session.clone() {
        let _ = events.send(Event::Ready { thread_id: id });
    }
    let mut pending = VecDeque::new();
    let mut active: Option<ActiveTurn> = None;
    let _ = events.send(Event::Status(
        "OpenCode listo · salida JSON estructurada".into(),
    ));

    loop {
        if active.is_none() {
            match commands.recv_timeout(Duration::from_millis(40)) {
                Ok(Command::Send(text)) => pending.push_back(text),
                Ok(Command::Interrupt) => {
                    let _ = events.send(Event::Status(
                        "No hay un turno activo que interrumpir".into(),
                    ));
                }
                Ok(Command::ApprovalReply { .. }) => {
                    let _ = events.send(Event::Status(
                        "OpenCode run no acepta permisos desde el chat central; revisa la sesión en su terminal".into(),
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            let Some(text) = pending.pop_front() else {
                continue;
            };
            active = match start_turn(
                program,
                prefix,
                &cwd,
                known_session.as_deref(),
                model.as_deref(),
                developer_instructions.as_deref(),
                coordination.as_ref(),
                &text,
                &events,
            ) {
                Ok(turn) => Some(turn),
                Err(error) => {
                    let _ = events.send(Event::Error(format!("{error:#}")));
                    continue;
                }
            };
            let _ = events.send(Event::Status("OpenCode está trabajando…".into()));
            continue;
        }

        let turn = active.as_mut().expect("se comprobó turno activo");
        loop {
            match commands.try_recv() {
                Ok(Command::Send(text)) => pending.push_back(text),
                Ok(Command::Interrupt) => {
                    turn.interrupted = true;
                    interrupt(&mut turn.child);
                }
                Ok(Command::ApprovalReply { .. }) => {
                    let _ = events.send(Event::Status(
                        "OpenCode run no admite aprobar permisos desde esta vista".into(),
                    ));
                }
                Err(_) => break,
            }
        }
        while let Ok(event) = turn.output.try_recv() {
            match event {
                Ok(value) => {
                    handle_event(&value, &mut known_session, turn.marker.as_deref(), &events)
                }
                Err(error) => {
                    let _ = events.send(Event::Error(error));
                }
            }
        }
        match turn
            .child
            .try_wait()
            .context("falló la consulta del proceso OpenCode")?
        {
            Some(status) => {
                let result = if turn.interrupted {
                    "interrupted"
                } else if status.success() {
                    "completed"
                } else {
                    let _ = events.send(Event::Error(format!(
                        "OpenCode terminó con {status}; consulta su log para el detalle"
                    )));
                    "failed"
                };
                let _ = events.send(Event::TurnFinished(json!({"status":result})));
                let completed = active.take().expect("turno finalizado");
                drop(completed);
            }
            None => thread::sleep(Duration::from_millis(40)),
        }
    }
}

fn interrupt(child: &mut Child) {
    #[cfg(unix)]
    {
        // OpenCode can flush its final JSON event and session state on SIGINT.
        // SAFETY: `child.id()` is the live PID returned by `Command::spawn`.
        let _ = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    }
    #[cfg(windows)]
    {
        let _ = child.kill();
    }
}

#[allow(clippy::too_many_arguments)]
fn start_turn(
    program: &str,
    prefix: &[String],
    cwd: &Path,
    session_id: Option<&str>,
    model: Option<&str>,
    developer_instructions: Option<&str>,
    coordination: Option<&crate::coordination::Identity>,
    user_text: &str,
    events: &Sender<Event>,
) -> anyhow::Result<ActiveTurn> {
    let mut args = prefix.to_vec();
    args.extend(["run".into(), "--format".into(), "json".into()]);
    if let Some(id) = session_id.filter(|value| !value.is_empty()) {
        args.extend(["--session".into(), id.into()]);
    }
    if let Some(model) = model.filter(|value| !value.is_empty()) {
        args.extend(["--model".into(), model.into()]);
    }
    let prompt = developer_instructions
        .filter(|value| !value.is_empty())
        .map_or_else(
            || user_text.to_string(),
            |instructions| format!("{instructions}\n\nMensaje del usuario:\n{user_text}"),
        );
    args.extend(["--".into(), prompt]);

    let started_ms = crate::util::now_ms();
    let mut process = ProcessCommand::new(program);
    process
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CLAUNCH_DATA_DIR", crate::paths::data_dir());
    if let Some(identity) = coordination {
        process
            .env("CLAUNCH_COORDINATION_TOKEN", &identity.token)
            .env("CLAUNCH_SET_RUN_ID", &identity.run_id)
            .env("CLAUNCH_SET_MEMBER_ID", &identity.member_id);
    }
    let mut child = process
        .spawn()
        .with_context(|| format!("no se pudo iniciar {program} run --format json"))?;
    let stdout = child.stdout.take().context("OpenCode no abrió stdout")?;
    let stderr = child.stderr.take().context("OpenCode no abrió stderr")?;
    let spec = crate::launch::RunSpec {
        token: uuid::Uuid::new_v4().to_string(),
        cwd: cwd.to_path_buf(),
        harness: crate::harness::Harness::Opencode,
        program: Path::new(program).to_path_buf(),
        args,
        title: format!(
            "Chat OpenCode · {}",
            cwd.file_name().unwrap_or_default().to_string_lossy()
        ),
        set_name: None,
        label: cwd
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        session_id: session_id.map(str::to_string),
        coordination: coordination.cloned(),
    };
    let marker = crate::data::live::publish(
        &crate::data::live::markers_dir(),
        &spec,
        child.id(),
        started_ms,
        None,
    );
    if let Err(error) = crate::runtime::client::ensure_monitoring() {
        crate::warn_log!("chat: no se activó el monitor persistente: {error:#}");
    }

    let (output_tx, output_rx) = mpsc::channel();
    thread::Builder::new()
        .name("claunch-opencode-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) if line.len() > MAX_EVENT_LINE => {
                        if output_tx
                            .send(Err("OpenCode emitió un evento mayor a 16 MiB".into()))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(_) => match serde_json::from_slice::<Value>(&line) {
                        Ok(value) => {
                            if output_tx.send(Ok(value)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = output_tx
                                .send(Err(format!("OpenCode emitió JSON inválido: {error}")));
                        }
                    },
                    Err(error) => {
                        let _ = output_tx.send(Err(format!("no se pudo leer OpenCode: {error}")));
                        break;
                    }
                }
            }
        })?;
    let error_events = events.clone();
    thread::Builder::new()
        .name("claunch-opencode-stderr".into())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    let _ = error_events.send(Event::Status(
                        "OpenCode informó un diagnóstico en stderr".into(),
                    ));
                }
            }
        })?;
    Ok(ActiveTurn {
        child,
        output: output_rx,
        marker,
        interrupted: false,
    })
}

fn handle_event(
    value: &Value,
    session_id: &mut Option<String>,
    marker: Option<&Path>,
    events: &Sender<Event>,
) {
    if let Some(id) = value
        .get("sessionID")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        && session_id.as_deref() != Some(id)
    {
        *session_id = Some(id.to_string());
        if let Some(marker) = marker {
            crate::data::live::link_session(marker, id);
        }
        let _ = events.send(Event::Ready {
            thread_id: id.to_string(),
        });
    }
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        let _ = events.send(Event::Tool(value.clone()));
        return;
    };
    match kind {
        "text" => {
            if let Some(text) = value.pointer("/part/text").and_then(Value::as_str)
                && !text.is_empty()
            {
                let _ = events.send(Event::Text(text.to_string()));
            }
        }
        "tool_use" => {
            let part = value.get("part").cloned().unwrap_or_else(|| value.clone());
            let tool = part.get("tool").and_then(Value::as_str).unwrap_or_default();
            if matches!(tool, "bash" | "shell") {
                let state = part.get("state").unwrap_or(&part);
                let command = state
                    .pointer("/input/command")
                    .or_else(|| part.pointer("/input/command"))
                    .and_then(Value::as_str);
                if let Some(command) = command {
                    let id = part
                        .get("callID")
                        .or_else(|| part.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("opencode-command");
                    let output = state.get("output").and_then(Value::as_str).unwrap_or("");
                    let status = state
                        .get("status")
                        .and_then(Value::as_str)
                        .or_else(|| part.get("status").and_then(Value::as_str))
                        .map(|status| match status {
                            "error" | "failed" => "failed",
                            "pending" | "running" | "inProgress" => "inProgress",
                            "completed" | "done" => "completed",
                            "interrupted" | "cancelled" => "interrupted",
                            other => other,
                        })
                        .unwrap_or_else(|| {
                            if !output.is_empty() {
                                "completed"
                            } else {
                                "inProgress"
                            }
                        });
                    let exit_code = state
                        .pointer("/metadata/exitCode")
                        .or_else(|| state.pointer("/metadata/exit"))
                        .and_then(Value::as_i64);
                    let _ = events.send(Event::CommandExecution(json!({
                        "type":"commandExecution",
                        "id":id,
                        "command":command,
                        "status":status,
                        "exitCode":exit_code,
                        "aggregatedOutput":output
                    })));
                    return;
                }
            }
            let _ = events.send(Event::Tool(value.clone()));
        }
        "error" => {
            let message = value
                .pointer("/error/message")
                .or_else(|| value.pointer("/part/message"))
                .and_then(Value::as_str)
                .unwrap_or("OpenCode informó un error");
            let _ = events.send(Event::Error(message.to_string()));
        }
        "step_start" => {
            let _ = events.send(Event::Status("OpenCode está ejecutando un paso…".into()));
        }
        _ => {
            let _ = events.send(Event::Tool(value.clone()));
        }
    }
}
