use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as ProcessCommand, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{Command, Event};

const MAX_EVENT_LINE: usize = 16 * 1024 * 1024;

struct ChildGuard {
    child: Child,
    marker: Option<PathBuf>,
}

impl Drop for ChildGuard {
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
    let Some((program, args)) = command.split_first() else {
        bail!("no se encontró el ejecutable de Claude Code");
    };
    let mut claude_args = args.to_vec();
    claude_args.extend([
        "--print".into(),
        "--input-format".into(),
        "stream-json".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--include-partial-messages".into(),
        "--replay-user-messages".into(),
        // This adapter has no prompt host yet. Explicitly deny actions which
        // would wait for a human instead of hanging the central chat.
        "--permission-prompts".into(),
        "none".into(),
    ]);
    if let Some(id) = session_id.as_deref() {
        claude_args.extend(["--resume".into(), id.into()]);
    }
    if let Some(model) = model.as_deref().filter(|value| !value.is_empty()) {
        claude_args.extend(["--model".into(), model.into()]);
    }
    if let Some(instructions) = developer_instructions.filter(|value| !value.is_empty()) {
        claude_args.extend(["--append-system-prompt".into(), instructions]);
    }

    let started_ms = crate::util::now_ms();
    let mut process = ProcessCommand::new(program);
    process
        .args(&claude_args)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CLAUNCH_DATA_DIR", crate::paths::data_dir());
    if let Some(identity) = coordination.as_ref() {
        process
            .env("CLAUNCH_COORDINATION_TOKEN", &identity.token)
            .env("CLAUNCH_SET_RUN_ID", &identity.run_id)
            .env("CLAUNCH_SET_MEMBER_ID", &identity.member_id);
    }
    let child = process
        .spawn()
        .with_context(|| format!("no se pudo iniciar {program} en modo stream-json"))?;

    let marker_spec = crate::launch::RunSpec {
        token: uuid::Uuid::new_v4().to_string(),
        cwd: cwd.clone(),
        harness: crate::harness::Harness::Claude,
        program: Path::new(program).to_path_buf(),
        args: claude_args,
        title: format!(
            "Chat Claude · {}",
            cwd.file_name().unwrap_or_default().to_string_lossy()
        ),
        set_name: None,
        label: cwd
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        session_id: session_id.clone(),
        coordination: coordination.clone(),
    };
    let marker = crate::data::live::publish(
        &crate::data::live::markers_dir(),
        &marker_spec,
        child.id(),
        started_ms,
        None,
    );
    if let Err(error) = crate::runtime::client::ensure_monitoring() {
        crate::warn_log!("chat: no se activó el monitor persistente: {error:#}");
    }

    let mut child = ChildGuard { child, marker };
    let stdin = child.child.stdin.take().context("Claude no abrió stdin")?;
    let stdout = child
        .child
        .stdout
        .take()
        .context("Claude no abrió stdout")?;
    let stderr = child
        .child
        .stderr
        .take()
        .context("Claude no abrió stderr")?;
    let (incoming_tx, incoming_rx) = mpsc::channel();
    thread::Builder::new()
        .name("claunch-claude-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) if line.len() > MAX_EVENT_LINE => {
                        if incoming_tx
                            .send(Err("Claude emitió un evento mayor a 16 MiB".into()))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(_) => match serde_json::from_slice::<Value>(&line) {
                        Ok(value) => {
                            if incoming_tx.send(Ok(value)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = incoming_tx
                                .send(Err(format!("Claude emitió JSON inválido: {error}")));
                        }
                    },
                    Err(error) => {
                        let _ = incoming_tx.send(Err(format!("no se pudo leer Claude: {error}")));
                        break;
                    }
                }
            }
        })?;
    let error_events = events.clone();
    thread::Builder::new()
        .name("claunch-claude-stderr".into())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    let _ = error_events.send(Event::Status(
                        "Claude Code informó un diagnóstico en stderr".into(),
                    ));
                }
            }
        })?;

    let mut stdin = stdin;
    let mut stream = StreamEvents::default();
    let mut known_session = session_id;
    let mut connected = false;
    let _ = events.send(Event::Status(
        "Conectando con Claude Code · stream-json".into(),
    ));
    loop {
        match commands.recv_timeout(Duration::from_millis(40)) {
            Ok(Command::Send(text)) => {
                write_user_message(&mut stdin, &text)?;
                let _ = events.send(Event::Status("Enviando a Claude…".into()));
            }
            Ok(Command::Interrupt) => interrupt(&mut child.child, &events),
            Ok(Command::ApprovalReply { .. }) => {
                let _ = events.send(Event::Status(
                    "Claude print mode no admite aprobar desde esta vista; la petición fue denegada por el modo headless".into(),
                ));
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        while let Ok(message) = incoming_rx.try_recv() {
            let value = message.map_err(anyhow::Error::msg)?;
            stream.handle(&value, &events);
            if !connected {
                if let Some(id) = value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .or_else(|| value.pointer("/message/session_id").and_then(Value::as_str))
                    .filter(|id| !id.is_empty())
                {
                    known_session = Some(id.to_string());
                    if let Some(marker) = &child.marker {
                        crate::data::live::link_session(marker, id);
                    }
                    let _ = events.send(Event::Ready {
                        thread_id: id.to_string(),
                    });
                    connected = true;
                }
            }
            if value.get("type").and_then(Value::as_str) == Some("result") {
                if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                    known_session = Some(id.to_string());
                }
            }
        }
        if let Some(status) = child
            .child
            .try_wait()
            .context("falló la consulta del proceso Claude")?
        {
            if status.success() {
                let _ = events.send(Event::Status("Claude Code cerró la conversación".into()));
            } else {
                let _ = events.send(Event::Error(format!(
                    "Claude Code terminó con {status}; consulta stderr para el detalle"
                )));
            }
            break;
        }
    }
    if !connected && let Some(id) = known_session {
        let _ = events.send(Event::Ready { thread_id: id });
    }
    Ok(())
}

fn write_user_message(stdin: &mut ChildStdin, text: &str) -> anyhow::Result<()> {
    serde_json::to_writer(
        &mut *stdin,
        &json!({
            "type":"user",
            "message":{"role":"user","content":[{"type":"text","text":text}]}
        }),
    )?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    Ok(())
}

fn interrupt(child: &mut Child, events: &Sender<Event>) {
    #[cfg(unix)]
    let result = {
        // SIGINT reaches Claude Code's own cancellation handler and allows its
        // stream/session writer to flush the interrupted turn.
        let pid = child.id() as libc::pid_t;
        let status = unsafe { libc::kill(pid, libc::SIGINT) };
        if status == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    #[cfg(windows)]
    let result = child.kill();
    let text = if result.is_ok() {
        "Cancelación solicitada a Claude"
    } else {
        "No se pudo cancelar la sesión Claude"
    };
    let _ = events.send(Event::Status(text.into()));
}

#[derive(Default)]
struct StreamEvents {
    tools: HashMap<String, (String, String)>,
    has_text_delta: bool,
}

impl StreamEvents {
    fn handle(&mut self, value: &Value, events: &Sender<Event>) {
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => {
                if let Some(error) = value.get("error").and_then(Value::as_str) {
                    let _ = events.send(Event::Error(format!("Claude: {error}")));
                }
            }
            "stream_event" => {
                let event = value.get("event").unwrap_or(&Value::Null);
                if event.get("type").and_then(Value::as_str) == Some("content_block_delta") {
                    let delta = event.get("delta").unwrap_or(&Value::Null);
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                self.has_text_delta |= !text.is_empty();
                                let _ = events.send(Event::Text(text.to_string()));
                            }
                        }
                        Some("input_json_delta") => {}
                        _ => {}
                    }
                }
            }
            "assistant" => self.assistant_message(value, events),
            "user" => self.tool_results(value, events),
            "result" => {
                if !self.has_text_delta
                    && let Some(result) = value.get("result").and_then(Value::as_str)
                    && !result.is_empty()
                {
                    let _ = events.send(Event::Text(result.to_string()));
                }
                self.has_text_delta = false;
                let _ = events.send(Event::TurnFinished(value.clone()));
            }
            "control_request" => {
                // The current Claude CLI adapter runs without an approval host.
                let _ = events.send(Event::Status(
                    "Claude solicitó una acción que requiere aprobación interactiva".into(),
                ));
            }
            _ => {}
        }
    }

    fn assistant_message(&mut self, value: &Value, events: &Sender<Event>) {
        let content = value
            .pointer("/message/content")
            .and_then(Value::as_array)
            .or_else(|| value.get("content").and_then(Value::as_array));
        let Some(content) = content else { return };
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") if !self.has_text_delta => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        let _ = events.send(Event::Text(text.to_string()));
                    }
                }
                Some("tool_use") => {
                    let Some(id) = block.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Herramienta Claude")
                        .to_string();
                    let command = block
                        .pointer("/input/command")
                        .and_then(Value::as_str)
                        .map(super::sanitize_command)
                        .unwrap_or_else(|| name.clone());
                    self.tools
                        .insert(id.to_string(), (name.clone(), command.clone()));
                    if name.eq_ignore_ascii_case("bash") {
                        let _ = events.send(Event::CommandExecution(json!({
                            "type":"commandExecution",
                            "id":id,
                            "command":command,
                            "status":"inProgress"
                        })));
                    } else {
                        let _ = events.send(Event::Tool(json!({"type":"toolUse","name":name})));
                    }
                }
                _ => {}
            }
        }
    }

    fn tool_results(&mut self, value: &Value, events: &Sender<Event>) {
        let content = value
            .pointer("/message/content")
            .and_then(Value::as_array)
            .or_else(|| value.get("content").and_then(Value::as_array));
        let Some(content) = content else { return };
        for block in content {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let output = block
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    block.get("content").and_then(Value::as_array).map(|parts| {
                        parts
                            .iter()
                            .filter_map(|part| part.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                })
                .unwrap_or_default();
            if let Some((name, command)) = self.tools.get(id) {
                if name.eq_ignore_ascii_case("bash") {
                    let output = bounded_output(&output);
                    let _ = events.send(Event::CommandOutput {
                        item_id: id.to_string(),
                        delta: output.clone(),
                    });
                    let is_error = block.get("is_error").and_then(Value::as_bool) == Some(true);
                    let _ = events.send(Event::CommandExecution(json!({
                        "type":"commandExecution",
                        "id":id,
                        "command":command,
                        // `is_error` only says the tool result failed; it does
                        // not reveal Bash's numeric exit code.
                        "status":if is_error {"failed"} else {"completed"},
                        "exitCode":Value::Null,
                        "aggregatedOutput":output
                    })));
                } else {
                    let _ = events.send(Event::Tool(json!({
                        "type":"toolResult",
                        "name":name,
                        "is_error":block.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                        "text":bounded_output(&output)
                    })));
                }
                self.tools.remove(id);
            }
        }
    }
}

fn bounded_output(value: &str) -> String {
    let mut output = String::new();
    let mut truncated = false;
    super::append_bounded(&mut output, value, &mut truncated);
    output
}
