use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as ProcessCommand, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{Command, Event};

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
    thread_id: Option<String>,
    model: Option<String>,
    developer_instructions: Option<String>,
    coordination: Option<crate::coordination::Identity>,
    commands: Receiver<Command>,
    events: Sender<Event>,
) -> anyhow::Result<()> {
    let Some((program, args)) = command.split_first() else {
        bail!("no se encontró el ejecutable de Codex");
    };
    let started_ms = crate::util::now_ms();
    let child = ProcessCommand::new(program)
        .args(args)
        .args(["app-server", "--listen", "stdio://"])
        .current_dir(&cwd)
        .envs(coordination.iter().flat_map(|identity| {
            [
                ("CLAUNCH_COORDINATION_TOKEN", identity.token.as_str()),
                ("CLAUNCH_SET_RUN_ID", identity.run_id.as_str()),
                ("CLAUNCH_SET_MEMBER_ID", identity.member_id.as_str()),
            ]
        }))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("no se pudo iniciar {program} app-server"))?;
    let marker_spec = crate::launch::RunSpec {
        token: uuid::Uuid::new_v4().to_string(),
        cwd: cwd.clone(),
        harness: crate::harness::Harness::Codex,
        program: Path::new(program).to_path_buf(),
        args: args
            .iter()
            .cloned()
            .chain(["app-server".into(), "--listen".into(), "stdio://".into()])
            .collect(),
        title: format!(
            "Chat Codex · {}",
            cwd.file_name().unwrap_or_default().to_string_lossy()
        ),
        set_name: None,
        label: cwd
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        session_id: thread_id.clone(),
        coordination: coordination.clone(),
    };
    let marker = crate::data::live::publish(
        &crate::data::live::markers_dir(),
        &marker_spec,
        child.id(),
        started_ms,
        None,
    );
    if let Err(err) = crate::runtime::client::ensure_monitoring() {
        crate::warn_log!("chat: no se activó el monitor persistente: {err:#}");
    }
    let mut child = ChildGuard { child, marker };
    let stdin = child
        .child
        .stdin
        .take()
        .context("app-server no abrió stdin")?;
    let stdout = child
        .child
        .stdout
        .take()
        .context("app-server no abrió stdout")?;
    let stderr = child
        .child
        .stderr
        .take()
        .context("app-server no abrió stderr")?;
    let (incoming_tx, incoming_rx) = mpsc::channel();
    thread::Builder::new()
        .name("claunch-codex-reader".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if incoming_tx
                            .send(serde_json::from_str::<Value>(&line))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = incoming_tx.send(Err(serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Codex app-server cerró stdout",
            ))));
        })?;
    let error_events = events.clone();
    thread::Builder::new()
        .name("claunch-codex-stderr".into())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    let _ = error_events.send(Event::Status(format!("Codex: {line}")));
                }
            }
        })?;

    let mut rpc = Rpc {
        stdin,
        incoming: incoming_rx,
        events: events.clone(),
        next_id: 1,
        active_turn: None,
    };
    rpc.request(
        "initialize",
        json!({
            "clientInfo": {"name": "claunch", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }),
    )?;
    rpc.notify("initialized", json!({}))?;

    let response = if let Some(id) = thread_id {
        let mut params = json!({"threadId": id, "cwd": cwd});
        if let Some(instructions) = developer_instructions.filter(|s| !s.is_empty()) {
            params["developerInstructions"] = json!(instructions);
        }
        rpc.request("thread/resume", params)?
    } else {
        let mut params = json!({"cwd": cwd});
        if let Some(model) = model.filter(|s| !s.is_empty()) {
            params["model"] = json!(model);
        }
        if let Some(instructions) = developer_instructions.filter(|s| !s.is_empty()) {
            params["developerInstructions"] = json!(instructions);
        }
        rpc.request("thread/start", params)?
    };
    let id = response
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .context("Codex no devolvió thread.id al abrir la conversación")?
        .to_string();
    if let Some(marker) = &child.marker {
        crate::data::live::link_session(marker, &id);
    }
    let history = response
        .pointer("/thread/turns")
        .and_then(Value::as_array)
        .map(|turns| {
            turns
                .iter()
                .flat_map(|turn| {
                    turn.get("items")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|item| {
                            let kind = item.get("type").and_then(Value::as_str)?;
                            let role = match kind {
                                "userMessage" => "Tú",
                                "agentMessage" => "Codex",
                                "commandExecution" => "Comando",
                                _ => return None,
                            };
                            let text = if kind == "commandExecution" {
                                let command = item
                                    .get("command")
                                    .and_then(Value::as_str)
                                    .map(super::sanitize_command)
                                    .unwrap_or_else(|| "comando".into());
                                let status = item
                                    .get("status")
                                    .and_then(Value::as_str)
                                    .unwrap_or("desconocido");
                                let mut output = String::new();
                                let mut truncated = false;
                                if let Some(raw_output) =
                                    item.get("aggregatedOutput").and_then(Value::as_str)
                                {
                                    super::append_bounded(&mut output, raw_output, &mut truncated);
                                }
                                let output = if output.is_empty() {
                                    "(sin salida capturada)".to_string()
                                } else {
                                    output
                                };
                                let clipped = if truncated {
                                    "\n… salida recortada; se conserva el tramo más reciente …"
                                } else {
                                    ""
                                };
                                Some(format!("$ {command}\n[{status}]\n{output}{clipped}"))
                            } else {
                                item.get("text")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or_else(|| {
                                        item.get("content").and_then(Value::as_array).map(|parts| {
                                            parts
                                                .iter()
                                                .filter_map(|part| {
                                                    part.get("text").and_then(Value::as_str)
                                                })
                                                .collect::<Vec<_>>()
                                                .join("")
                                        })
                                    })
                            }?;
                            Some(super::Message {
                                role: role.into(),
                                text,
                                translation: None,
                                execution_id: (kind == "commandExecution")
                                    .then(|| item.get("id")?.as_str().map(str::to_string))
                                    .flatten(),
                            })
                        })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    events.send(Event::History(history)).ok();
    if let Some(turns) = response.pointer("/thread/turns").and_then(Value::as_array) {
        for item in turns
            .iter()
            .flat_map(|turn| {
                turn.get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("commandExecution"))
        {
            events.send(Event::CommandExecution(item.clone())).ok();
        }
    }
    events
        .send(Event::Ready {
            thread_id: id.clone(),
        })
        .ok();

    loop {
        match commands.recv_timeout(Duration::from_millis(30)) {
            Ok(Command::Send(text)) => {
                if !text.trim().is_empty() {
                    rpc.request_async(
                        "turn/start",
                        json!({"threadId": id, "input": [{"type": "text", "text": text}]}),
                    )?;
                }
            }
            Ok(Command::Interrupt) => {
                if let Some(turn_id) = rpc.active_turn.clone() {
                    rpc.request_async(
                        "turn/interrupt",
                        json!({"threadId": id, "turnId": turn_id}),
                    )?;
                } else {
                    events
                        .send(Event::Status("No hay un turno activo para cancelar".into()))
                        .ok();
                }
            }
            Ok(Command::ApprovalReply { request_id, result }) => {
                rpc.reply(request_id, result)?;
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        while let Ok(message) = rpc.incoming.try_recv() {
            rpc.handle(message?)?;
        }
        if let Some(status) = child
            .child
            .try_wait()
            .context("falló la consulta de Codex")?
        {
            events
                .send(Event::Error(format!(
                    "Codex app-server terminó con {status}"
                )))
                .ok();
            break;
        }
    }
    Ok(())
}

struct Rpc {
    stdin: ChildStdin,
    incoming: Receiver<serde_json::Result<Value>>,
    events: Sender<Event>,
    next_id: u64,
    active_turn: Option<String>,
}

impl Rpc {
    fn write(&mut self, value: &Value) -> anyhow::Result<()> {
        serde_json::to_writer(&mut self.stdin, value)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        loop {
            match self.incoming.recv_timeout(Duration::from_secs(45)) {
                Ok(Ok(message)) if message.get("id") == Some(&json!(id)) => {
                    if let Some(error) = message.get("error") {
                        bail!("Codex {method} falló: {error}");
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
                Ok(Ok(message)) => self.handle(message)?,
                Ok(Err(error)) => return Err(error.into()),
                Err(RecvTimeoutError::Timeout) => {
                    bail!("tiempo de espera agotado en Codex {method}")
                }
                Err(RecvTimeoutError::Disconnected) => bail!("se cerró el canal de Codex"),
            }
        }
    }

    fn request_async(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
    }

    fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        self.write(&json!({"jsonrpc":"2.0", "method":method, "params":params}))
    }

    fn reply(&mut self, id: Value, result: Value) -> anyhow::Result<()> {
        self.write(&json!({"jsonrpc":"2.0", "id":id, "result":result}))
    }

    fn handle(&mut self, message: Value) -> anyhow::Result<()> {
        if let Some(error) = message.get("error") {
            self.events
                .send(Event::Error(format!("Codex respondió con error: {error}")))
                .ok();
            return Ok(());
        }
        if message.get("method").is_some() && message.get("id").is_some() {
            let method = message["method"].as_str().unwrap_or("unknown").to_string();
            if matches!(
                method.as_str(),
                "item/commandExecution/requestApproval"
                    | "item/fileChange/requestApproval"
                    | "item/permissions/requestApproval"
            ) {
                self.events
                    .send(Event::Approval {
                        request_id: message["id"].clone(),
                        method,
                        params: message.get("params").cloned().unwrap_or(Value::Null),
                    })
                    .ok();
            } else {
                self.write(&json!({"jsonrpc":"2.0", "id":message["id"], "error":{"code":-32601,"message":"claunch no admite esta solicitud del servidor"}}))?;
                self.events
                    .send(Event::Status(format!(
                        "Solicitud no compatible de Codex: {method}"
                    )))
                    .ok();
            }
            return Ok(());
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "item/started" | "item/completed" => {
                if let Some(item) = params.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("commandExecution") {
                        self.events.send(Event::CommandExecution(item.clone())).ok();
                    } else {
                        self.events.send(Event::Tool(item.clone())).ok();
                    }
                }
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(item_id), Some(delta)) = (
                    params.get("itemId").and_then(Value::as_str),
                    params.get("delta").and_then(Value::as_str),
                ) {
                    self.events
                        .send(Event::CommandOutput {
                            item_id: item_id.to_string(),
                            delta: delta.to_string(),
                        })
                        .ok();
                }
            }
            "item/agentMessage/delta" => {
                if let Some(text) = params.get("delta").and_then(Value::as_str) {
                    self.events.send(Event::Text(text.to_string())).ok();
                }
            }
            "turn/started" => {
                self.active_turn = params
                    .pointer("/turn/id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.events
                    .send(Event::Status("Turno iniciado".into()))
                    .ok();
            }
            "turn/completed" => {
                self.active_turn = None;
                self.events
                    .send(Event::TurnFinished(
                        params.get("turn").cloned().unwrap_or(Value::Null),
                    ))
                    .ok();
            }
            name if name.starts_with("item/") => {
                self.events.send(Event::Tool(params)).ok();
            }
            "error" => {
                self.events.send(Event::Error(params.to_string())).ok();
            }
            _ => {}
        }
        Ok(())
    }
}
