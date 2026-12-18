//! Canales de conversación integrados por arnés.
//!
//! Cada adaptador declara sus capacidades reales. Codex usa App Server, Claude
//! Code usa `stream-json` y OpenCode emite eventos JSONL; el resto conserva
//! apertura externa hasta disponer de un protocolo verificable.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

mod claude;
mod codex;
mod opencode;

#[derive(Clone, Debug)]
pub enum Event {
    Ready {
        thread_id: String,
    },
    History(Vec<Message>),
    Text(String),
    Tool(Value),
    CommandExecution(Value),
    CommandOutput {
        item_id: String,
        delta: String,
    },
    Approval {
        request_id: Value,
        method: String,
        params: Value,
    },
    TurnFinished(Value),
    Status(String),
    Error(String),
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: String,
    pub text: String,
    pub translation: Option<String>,
    pub execution_id: Option<String>,
}

fn is_translatable_role(role: &str, assistant_role: &str) -> bool {
    role == assistant_role || role.starts_with("Set · ")
}

#[derive(Clone, Debug)]
pub struct CommandExecution {
    pub id: String,
    pub set_run_id: Option<String>,
    pub member_id: Option<String>,
    pub task_id: Option<String>,
    pub task_link_kind: Option<String>,
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub output: String,
    pub output_truncated: bool,
}

const MAX_COMMAND_OUTPUT: usize = 64 * 1024;

fn append_bounded(buffer: &mut String, value: &str, truncated: &mut bool) {
    if value.len() >= MAX_COMMAND_OUTPUT {
        let start = utf8_tail_start(value, MAX_COMMAND_OUTPUT);
        *buffer = value[start..].to_string();
        *truncated = true;
        return;
    }
    let overflow = buffer
        .len()
        .saturating_add(value.len())
        .saturating_sub(MAX_COMMAND_OUTPUT);
    if overflow > 0 {
        let start = utf8_tail_start(buffer, overflow);
        buffer.drain(..start);
        *truncated = true;
    }
    buffer.push_str(value);
}

fn utf8_tail_start(value: &str, requested: usize) -> usize {
    let mut start = value.len().saturating_sub(requested);
    while !value.is_char_boundary(start) {
        start += 1;
    }
    start
}

fn execution_label(execution: &CommandExecution) -> String {
    let status = match execution.status.as_str() {
        "inProgress" | "running" => "ejecutándose",
        "completed" if execution.exit_code.is_some_and(|code| code != 0) => "falló",
        "completed" => "finalizó",
        "failed" => "falló",
        "declined" => "rechazado",
        "interrupted" => "interrumpido",
        other => other,
    };
    let exit = execution
        .exit_code
        .map(|code| format!(" · exit {code}"))
        .unwrap_or_default();
    let duration = execution
        .duration_ms
        .map(|ms| format!(" · {:.1}s", ms as f64 / 1000.0))
        .unwrap_or_default();
    let observed = execution
        .ended_ms
        .or(execution.started_ms)
        .map(|ms| {
            format!(
                " · {}",
                crate::util::relative_time(ms, crate::util::now_ms())
            )
        })
        .unwrap_or_default();
    let short = |value: &str| value.chars().take(8).collect::<String>();
    let mut scope = String::new();
    if let Some(run_id) = &execution.set_run_id {
        scope.push_str(&format!(" · set {}", short(run_id)));
    }
    if let Some(member_id) = &execution.member_id {
        scope.push_str(&format!(" · miembro {}", short(member_id)));
    }
    if let Some(task_id) = &execution.task_id {
        let attribution = if execution.task_link_kind.as_deref() == Some("unique_active_assignee") {
            " · tarea única "
        } else {
            " · tarea "
        };
        scope.push_str(&format!("{attribution}{}", short(task_id)));
    }
    format!("{status}{exit}{duration}{observed}{scope}")
}

#[derive(Debug)]
pub enum Command {
    Send(String),
    Interrupt,
    ApprovalReply { request_id: Value, result: Value },
}

pub struct Connection {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

pub struct Conversation {
    pub id: String,
    pub title: String,
    pub harness: crate::harness::Harness,
    pub assistant_role: String,
    pub cwd: PathBuf,
    pub thread_id: Option<String>,
    pub messages: Vec<Message>,
    pub executions: Vec<CommandExecution>,
    pub status: String,
    pub pending_approval: Option<(Value, String, Value)>,
    pub show_translation: bool,
    pub unread_coordination: usize,
    pub coordination_tasks: Vec<crate::coordination::ChatCoordinationTask>,
    pub coordination_tasks_loaded: bool,
    translation_ready: bool,
    translation_job: Option<(usize, Receiver<Result<String, String>>)>,
    translation_queue: VecDeque<usize>,
    failed_translations: HashSet<usize>,
    coordination_identity: Option<crate::coordination::Identity>,
    coordination_cursor: i64,
    coordination_last_poll: Instant,
    coordination_tasks_last_poll: Option<Instant>,
    pub connection: Connection,
}

#[derive(Default)]
pub struct Hub {
    pub conversations: Vec<Conversation>,
    pub selected: Option<String>,
    pub compose: String,
    pub scroll: usize,
    pub status: String,
}

impl Hub {
    pub fn poll(&mut self) -> bool {
        let selected = self.selected.as_deref();
        self.conversations
            .iter_mut()
            .fold(false, |changed, conversation| {
                conversation.poll(selected == Some(conversation.id.as_str())) || changed
            })
    }

    pub fn translate_completed(&mut self, language: &crate::config::LanguageConfig) -> bool {
        if !language.auto_translate || language.response_locale.trim().is_empty() {
            for conversation in &mut self.conversations {
                conversation.translation_ready = false;
            }
            return false;
        }
        self.conversations
            .iter_mut()
            .fold(false, |changed, conversation| {
                conversation.translation_ready |= !conversation.translation_queue.is_empty();
                conversation.start_translation(language) || changed
            })
    }

    pub fn selected(&self) -> Option<&Conversation> {
        self.conversations
            .iter()
            .find(|c| Some(c.id.as_str()) == self.selected.as_deref())
    }

    pub fn selected_mut(&mut self) -> Option<&mut Conversation> {
        let selected = self.selected.as_deref()?;
        self.conversations.iter_mut().find(|c| c.id == selected)
    }

    pub fn select(&mut self, id: String) {
        self.selected = Some(id);
        self.compose.clear();
        self.scroll = 0;
        if let Some(conversation) = self.selected_mut() {
            conversation.unread_coordination = 0;
        }
    }

    pub fn add_codex(
        &mut self,
        id: String,
        title: String,
        cwd: PathBuf,
        thread_id: Option<String>,
        model: Option<String>,
        command: Vec<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) {
        if let Some(existing) = self.conversations.iter().find(|c| c.id == id) {
            self.selected = Some(existing.id.clone());
            return;
        }
        let conversation = Conversation::start_codex(
            id.clone(),
            title,
            cwd,
            thread_id,
            command,
            model,
            coordination,
            developer_instructions,
        );
        self.conversations.push(conversation);
        self.select(id);
    }

    pub fn add_claude(
        &mut self,
        id: String,
        title: String,
        cwd: PathBuf,
        session_id: Option<String>,
        transcript: Option<PathBuf>,
        model: Option<String>,
        command: Vec<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) {
        if let Some(existing) = self.conversations.iter().find(|c| c.id == id) {
            self.selected = Some(existing.id.clone());
            return;
        }
        let conversation = Conversation::start_claude(
            id.clone(),
            title,
            cwd,
            session_id,
            transcript,
            command,
            model,
            coordination,
            developer_instructions,
        );
        self.conversations.push(conversation);
        self.select(id);
    }

    pub fn add_opencode(
        &mut self,
        id: String,
        title: String,
        cwd: PathBuf,
        session_id: Option<String>,
        model: Option<String>,
        command: Vec<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) {
        if let Some(existing) = self.conversations.iter().find(|c| c.id == id) {
            self.selected = Some(existing.id.clone());
            return;
        }
        let conversation = Conversation::start_opencode(
            id.clone(),
            title,
            cwd,
            session_id,
            model,
            command,
            coordination,
            developer_instructions,
        );
        self.conversations.push(conversation);
        self.select(id);
    }

    pub fn send(&mut self) -> bool {
        let text = std::mem::take(&mut self.compose);
        if text.trim().is_empty() {
            return false;
        }
        let Some(conversation) = self.selected_mut() else {
            self.compose = text;
            return false;
        };
        conversation.messages.push(Message {
            role: "Tú".into(),
            text: text.clone(),
            translation: None,
            execution_id: None,
        });
        conversation.translation_ready = false;
        if conversation.send(text) {
            conversation.status = "Enviando…".into();
            true
        } else {
            conversation.status = "No se pudo enviar el mensaje".into();
            false
        }
    }
}

impl Conversation {
    pub fn coordination_identity(&self) -> Option<&crate::coordination::Identity> {
        self.coordination_identity.as_ref()
    }

    pub fn start_codex(
        id: String,
        title: String,
        cwd: PathBuf,
        thread_id: Option<String>,
        command: Vec<String>,
        model: Option<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) -> Self {
        let connection = Connection::codex(
            command,
            cwd.clone(),
            thread_id.clone(),
            model,
            developer_instructions,
            coordination.clone(),
        );
        Self::start_with_connection(
            id,
            title,
            cwd,
            thread_id,
            crate::harness::Harness::Codex,
            "Codex",
            coordination,
            connection,
            Vec::new(),
        )
    }

    pub fn start_claude(
        id: String,
        title: String,
        cwd: PathBuf,
        session_id: Option<String>,
        transcript: Option<PathBuf>,
        command: Vec<String>,
        model: Option<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) -> Self {
        let connection = Connection::claude(
            command,
            cwd.clone(),
            session_id.clone(),
            model,
            developer_instructions,
            coordination.clone(),
        );
        let history = transcript
            .and_then(|path| read_claude_history(&path).ok())
            .unwrap_or_default();
        Self::start_with_connection(
            id,
            title,
            cwd,
            session_id,
            crate::harness::Harness::Claude,
            "Claude",
            coordination,
            connection,
            history,
        )
    }

    pub fn start_opencode(
        id: String,
        title: String,
        cwd: PathBuf,
        session_id: Option<String>,
        model: Option<String>,
        command: Vec<String>,
        coordination: Option<crate::coordination::Identity>,
        developer_instructions: Option<String>,
    ) -> Self {
        let connection = Connection::opencode(
            command,
            cwd.clone(),
            session_id.clone(),
            model,
            developer_instructions,
            coordination.clone(),
        );
        let history = session_id
            .as_deref()
            .and_then(|id| crate::harness::opencode::chat_history(id).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|(role, text)| Message {
                role,
                text,
                translation: None,
                execution_id: None,
            })
            .collect();
        Self::start_with_connection(
            id,
            title,
            cwd,
            session_id,
            crate::harness::Harness::Opencode,
            "OpenCode",
            coordination,
            connection,
            history,
        )
    }

    fn start_with_connection(
        id: String,
        title: String,
        cwd: PathBuf,
        thread_id: Option<String>,
        harness: crate::harness::Harness,
        assistant_role: &str,
        coordination: Option<crate::coordination::Identity>,
        connection: Connection,
        messages: Vec<Message>,
    ) -> Self {
        let coordination_cursor = coordination
            .as_ref()
            .and_then(|identity| crate::coordination::Store::chat_message_cursor(identity).ok())
            .unwrap_or(0);
        let restored = if matches!(
            harness,
            crate::harness::Harness::Codex
                | crate::harness::Harness::Claude
                | crate::harness::Harness::Opencode
        ) {
            thread_id
                .as_deref()
                .map(crate::runtime::client::list_executions)
                .unwrap_or_default()
                .into_iter()
                .map(|execution| CommandExecution {
                    id: execution.id,
                    set_run_id: execution.set_run_id,
                    member_id: execution.member_id,
                    task_id: execution.task_id,
                    task_link_kind: execution.task_link_kind,
                    command: execution.command,
                    cwd: execution.cwd.map(PathBuf::from),
                    status: execution.status,
                    exit_code: execution.exit_code,
                    duration_ms: execution.duration_ms,
                    started_ms: execution.started_ms,
                    ended_ms: execution.ended_ms,
                    output: execution.output,
                    output_truncated: execution.output_truncated,
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut messages = messages;
        for execution in &restored {
            let output = if execution.output.is_empty() {
                "(sin salida capturada)"
            } else {
                execution.output.as_str()
            };
            let suffix = if execution.output_truncated {
                "\n… salida recortada; se conserva el tramo más reciente …"
            } else {
                ""
            };
            messages.push(Message {
                role: "Comando".into(),
                text: format!(
                    "$ {}\n[{}]\n{output}{suffix}",
                    execution.command,
                    execution_label(execution)
                ),
                translation: None,
                execution_id: Some(execution.id.clone()),
            });
        }
        let mut conversation = Self {
            id,
            title,
            cwd,
            harness,
            assistant_role: assistant_role.to_string(),
            thread_id,
            messages,
            executions: restored,
            status: format!("Conectando con {assistant_role}…"),
            pending_approval: None,
            show_translation: true,
            unread_coordination: 0,
            coordination_tasks: Vec::new(),
            coordination_tasks_loaded: false,
            translation_ready: false,
            translation_job: None,
            translation_queue: VecDeque::new(),
            failed_translations: HashSet::new(),
            coordination_identity: coordination,
            coordination_cursor,
            coordination_last_poll: Instant::now(),
            coordination_tasks_last_poll: None,
            connection,
        };
        // Claude y OpenCode cargan el historial antes de iniciar el adaptador,
        // mientras Codex lo entrega como `Event::History`. Al reabrir, traduce
        // solo la respuesta más reciente; el resto queda disponible en original
        // sin provocar una factura por procesar todo el historial.
        conversation.queue_latest_history_translation();
        conversation
    }

    pub fn poll(&mut self, selected: bool) -> bool {
        let mut changed = false;
        if let Some((index, receiver)) = &self.translation_job {
            match receiver.try_recv() {
                Ok(Ok(translated)) => {
                    let index = *index;
                    if let Some(message) = self.messages.get_mut(index) {
                        message.translation = Some(translated);
                        self.show_translation = true;
                        self.status = "Turno finalizado · traducción automática".into();
                    }
                    self.failed_translations.remove(&index);
                    self.translation_job = None;
                    self.translation_ready = !self.translation_queue.is_empty();
                    changed = true;
                }
                Ok(Err(error)) => {
                    self.failed_translations.insert(*index);
                    self.status = format!("Traducción no disponible · {error}");
                    self.translation_job = None;
                    self.translation_ready = !self.translation_queue.is_empty();
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed_translations.insert(*index);
                    self.status = "Falló el servicio de traducción".into();
                    self.translation_job = None;
                    self.translation_ready = !self.translation_queue.is_empty();
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Ok(event) = self.connection.events.try_recv() {
            changed = true;
            match event {
                Event::Ready { thread_id } => {
                    self.thread_id = Some(thread_id);
                    self.status = format!("Conectado · {}", self.assistant_role);
                }
                Event::History(messages) => {
                    self.messages = messages;
                    self.failed_translations.clear();
                    self.translation_queue.clear();
                    self.queue_latest_history_translation();
                }
                Event::Text(text) => {
                    if let Some(last) = self
                        .messages
                        .last_mut()
                        .filter(|m| m.role == self.assistant_role)
                    {
                        last.text.push_str(&text);
                    } else {
                        self.messages.push(Message {
                            role: self.assistant_role.clone(),
                            text,
                            translation: None,
                            execution_id: None,
                        });
                    }
                }
                Event::Tool(value) => {
                    let label = value
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("evento");
                    self.messages.push(Message {
                        role: "Herramienta".into(),
                        text: format!("{label}: {value}"),
                        translation: None,
                        execution_id: None,
                    });
                }
                Event::CommandExecution(value) => self.update_command_execution(value),
                Event::CommandOutput { item_id, delta } => {
                    self.append_command_output(&item_id, &delta)
                }
                Event::Approval {
                    request_id,
                    method,
                    params,
                } => {
                    let detail = params
                        .get("command")
                        .and_then(Value::as_str)
                        .or_else(|| params.get("reason").and_then(Value::as_str))
                        .unwrap_or("Codex solicita autorización")
                        .to_string();
                    self.status = "Permiso pendiente · A aceptar / D rechazar".into();
                    self.pending_approval = Some((request_id, method, params));
                    self.messages.push(Message {
                        role: "Permiso".into(),
                        text: detail,
                        translation: None,
                        execution_id: None,
                    });
                }
                Event::TurnFinished(turn) => {
                    if let Some(index) = self
                        .messages
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, message)| message.role == self.assistant_role)
                        .map(|(index, _)| index)
                    {
                        self.queue_translation(index);
                    }
                    self.status = format!(
                        "Turno finalizado · {}",
                        turn.get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("estado informado por Codex")
                    );
                }
                Event::Status(status) => self.status = status,
                Event::Error(error) => self.status = format!("Error: {error}"),
            }
        }
        let coordination_count = self.poll_coordination_messages();
        if selected {
            self.unread_coordination = 0;
        } else {
            self.unread_coordination = self.unread_coordination.saturating_add(coordination_count);
        }
        changed || coordination_count > 0 || self.poll_coordination_tasks()
    }

    fn poll_coordination_messages(&mut self) -> usize {
        if self.coordination_last_poll.elapsed() < Duration::from_millis(750) {
            return 0;
        }
        self.coordination_last_poll = Instant::now();
        let Some(identity) = self.coordination_identity.as_ref() else {
            return 0;
        };
        let batch = match crate::coordination::Store::chat_messages_after(
            identity,
            self.coordination_cursor,
            100,
        ) {
            Ok(batch) => batch,
            Err(error) => {
                crate::warn_log!("chat: no se pudieron leer mensajes del set: {error:#}");
                return 0;
            }
        };
        self.coordination_cursor = batch.next_cursor;
        let mut added = 0;
        for message in batch.messages {
            let kind = match message.kind.as_str() {
                "decision" => "decisión",
                "blocker" => "bloqueo",
                "result" => "resultado",
                _ => "mensaje",
            };
            self.messages.push(Message {
                role: format!("Set · {} · {kind}", message.sender),
                text: message.body,
                translation: None,
                execution_id: None,
            });
            self.queue_translation(self.messages.len() - 1);
            added += 1;
        }
        added
    }

    fn poll_coordination_tasks(&mut self) -> bool {
        if self
            .coordination_tasks_last_poll
            .is_some_and(|at| at.elapsed() < Duration::from_millis(1_500))
        {
            return false;
        }
        self.coordination_tasks_last_poll = Some(Instant::now());
        let Some(identity) = self.coordination_identity.as_ref() else {
            return false;
        };
        match crate::coordination::Store::chat_tasks(identity) {
            Ok(tasks) => {
                let changed = !self.coordination_tasks_loaded
                    || self.coordination_tasks.len() != tasks.len()
                    || self
                        .coordination_tasks
                        .iter()
                        .zip(&tasks)
                        .any(|(old, new)| {
                            old.task_id != new.task_id
                                || old.title != new.title
                                || old.status != new.status
                                || old.assignee_id != new.assignee_id
                                || old.assignee != new.assignee
                                || old.pending_handoff != new.pending_handoff
                                || old.pending_handoff_to != new.pending_handoff_to
                        });
                self.coordination_tasks = tasks;
                self.coordination_tasks_loaded = true;
                changed
            }
            Err(error) => {
                crate::warn_log!("chat: no se pudieron leer tareas del set: {error:#}");
                false
            }
        }
    }

    fn start_translation(&mut self, language: &crate::config::LanguageConfig) -> bool {
        if !self.translation_ready || self.translation_job.is_some() {
            return false;
        }
        let Some(index) = self.translation_queue.pop_front() else {
            self.translation_ready = false;
            return false;
        };
        let Some(source) = self.messages.get(index).map(|message| message.text.clone()) else {
            self.translation_ready = !self.translation_queue.is_empty();
            return false;
        };
        if self.messages[index].translation.is_some() {
            self.translation_ready = !self.translation_queue.is_empty();
            return self.start_translation(language);
        }
        let (tx, rx) = mpsc::channel();
        let locale = language.response_locale.clone();
        let provider = language.provider.clone();
        let _ = thread::Builder::new()
            .name("claunch-response-translation".into())
            .spawn(move || {
                let result =
                    crate::language::translate_response(provider.as_deref(), &locale, &source)
                        .map_err(|error| error.to_string());
                let _ = tx.send(result);
            });
        self.translation_job = Some((index, rx));
        self.translation_ready = !self.translation_queue.is_empty();
        self.status = format!("Traduciendo respuesta a {}…", language.response_locale);
        true
    }

    fn queue_translation(&mut self, index: usize) {
        if self.messages.get(index).is_none_or(|message| {
            !is_translatable_role(&message.role, &self.assistant_role)
                || message.translation.is_some()
        }) || self.translation_queue.contains(&index)
            || self
                .translation_job
                .as_ref()
                .is_some_and(|(active, _)| *active == index)
        {
            return;
        }
        self.translation_queue.push_back(index);
        self.translation_ready = true;
    }

    fn queue_latest_history_translation(&mut self) {
        if let Some(index) = self
            .messages
            .iter()
            .enumerate()
            .rev()
            .find(|(_, message)| is_translatable_role(&message.role, &self.assistant_role))
            .map(|(index, _)| index)
        {
            self.queue_translation(index);
        }
    }

    pub fn translation_failed(&self, index: usize) -> bool {
        self.failed_translations.contains(&index)
    }

    fn update_command_execution(&mut self, item: Value) {
        if item.get("type").and_then(Value::as_str) != Some("commandExecution") {
            return;
        }
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let command = item
            .get("command")
            .and_then(Value::as_str)
            .map(sanitize_command)
            .unwrap_or_else(|| "comando".into());
        let cwd = item.get("cwd").and_then(Value::as_str).map(PathBuf::from);
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("running")
            .to_string();
        let exit_code = item
            .get("exitCode")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok());
        let duration_ms = item.get("durationMs").and_then(Value::as_u64);
        let observed_ms = crate::util::now_ms();
        let is_active = matches!(status.as_str(), "running" | "inProgress");
        let is_waiting = matches!(status.as_str(), "pending" | "queued");
        let is_terminal = !is_active
            && !is_waiting
            && (exit_code.is_some()
                || duration_ms.is_some()
                || matches!(
                    status.as_str(),
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "canceled"
                        | "interrupted"
                        | "timedOut"
                        | "killed"
                        | "rejected"
                ));
        let inferred_start = duration_ms
            .and_then(|duration| i64::try_from(duration).ok())
            .map(|duration| observed_ms.saturating_sub(duration));
        let output = item
            .get("aggregatedOutput")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(execution) = self.executions.iter_mut().find(|entry| entry.id == id) {
            execution.command = command;
            execution.cwd = cwd;
            execution.status = status;
            execution.exit_code = exit_code;
            execution.duration_ms = duration_ms;
            if execution.started_ms.is_none() {
                execution.started_ms = if is_active {
                    Some(observed_ms)
                } else {
                    inferred_start
                };
            }
            if execution.ended_ms.is_none() && is_terminal {
                execution.ended_ms = Some(observed_ms);
            }
            if !output.is_empty() {
                execution.output.clear();
                execution.output_truncated = false;
                append_bounded(
                    &mut execution.output,
                    output,
                    &mut execution.output_truncated,
                );
            }
        } else {
            let identity = self.coordination_identity.as_ref();
            let assigned_tasks: Vec<_> = self
                .coordination_tasks
                .iter()
                .filter(|task| {
                    identity.is_some_and(|identity| task.assignee_id == identity.member_id)
                        && task.status == "in_progress"
                        && !task.pending_handoff
                })
                .collect();
            let task_id = (assigned_tasks.len() == 1).then(|| assigned_tasks[0].task_id.clone());
            self.executions.push(CommandExecution {
                id: id.to_string(),
                set_run_id: identity.map(|identity| identity.run_id.clone()),
                member_id: identity.map(|identity| identity.member_id.clone()),
                task_link_kind: task_id
                    .as_ref()
                    .map(|_| "unique_active_assignee".to_string()),
                task_id,
                command,
                cwd,
                status,
                exit_code,
                duration_ms,
                started_ms: if is_active {
                    Some(observed_ms)
                } else {
                    inferred_start
                },
                ended_ms: is_terminal.then_some(observed_ms),
                output: String::new(),
                output_truncated: false,
            });
            if self.executions.len() > 100 {
                self.executions.remove(0);
            }
        }
        self.refresh_execution_message(id);
        self.persist_execution(id);
    }

    fn append_command_output(&mut self, id: &str, delta: &str) {
        let Some(execution) = self.executions.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        append_bounded(
            &mut execution.output,
            delta,
            &mut execution.output_truncated,
        );
        self.refresh_execution_message(id);
        self.persist_execution(id);
    }

    fn persist_execution(&self, id: &str) {
        let Some(session_id) = self.thread_id.as_deref() else {
            return;
        };
        let Some(execution) = self.executions.iter().find(|entry| entry.id == id) else {
            return;
        };
        let durable = crate::runtime::PersistedExecution {
            id: execution.id.clone(),
            session_id: session_id.to_string(),
            set_run_id: execution.set_run_id.clone(),
            member_id: execution.member_id.clone(),
            task_link_kind: execution.task_link_kind.clone(),
            task_id: execution.task_id.clone(),
            command: execution.command.clone(),
            cwd: execution
                .cwd
                .as_ref()
                .map(|cwd| cwd.to_string_lossy().into_owned()),
            status: execution.status.clone(),
            exit_code: execution.exit_code,
            duration_ms: execution.duration_ms,
            started_ms: execution.started_ms,
            ended_ms: execution.ended_ms,
            output: execution.output.clone(),
            output_truncated: execution.output_truncated,
            updated_ms: crate::util::now_ms(),
        };
        if let Err(error) = crate::runtime::client::persist_execution(&durable)
            && execution.status != "running"
            && execution.status != "inProgress"
        {
            crate::warn_log!(
                "chat: no se persistió la ejecución {}: {error:#}",
                execution.id
            );
        }
    }

    fn refresh_execution_message(&mut self, id: &str) {
        let Some(execution) = self.executions.iter().find(|entry| entry.id == id) else {
            return;
        };
        let status = execution_label(execution);
        let output = if execution.output.is_empty() {
            "(sin salida capturada)".to_string()
        } else {
            execution.output.clone()
        };
        let suffix = if execution.output_truncated {
            "\n… salida recortada; se conserva el tramo más reciente …"
        } else {
            ""
        };
        let message = Message {
            role: "Comando".into(),
            text: format!("$ {}\n[{status}]\n{output}{suffix}", execution.command),
            translation: None,
            execution_id: Some(id.to_string()),
        };
        if let Some(existing) = self
            .messages
            .iter_mut()
            .find(|message| message.execution_id.as_deref() == Some(id))
        {
            *existing = message;
        } else {
            self.messages.push(message);
        }
    }

    pub fn send(&self, text: String) -> bool {
        self.connection.commands.send(Command::Send(text)).is_ok()
    }

    pub fn interrupt(&self) -> bool {
        self.connection.commands.send(Command::Interrupt).is_ok()
    }

    pub fn request_interrupt(&mut self) -> bool {
        if self.interrupt() {
            self.status = "Cancelación solicitada · esperando confirmación del arnés".into();
            true
        } else {
            self.status = "No se pudo solicitar la cancelación".into();
            false
        }
    }

    pub fn approve(&mut self, accept: bool) -> bool {
        let Some((request_id, method, params)) = self.pending_approval.take() else {
            return false;
        };
        let result = if method == "item/permissions/requestApproval" {
            if accept {
                serde_json::json!({"permissions":params.get("permissions").cloned().unwrap_or_else(|| serde_json::json!({})),"scope":"turn"})
            } else {
                serde_json::json!({"permissions":{},"scope":"turn"})
            }
        } else if method == "item/fileChange/requestApproval" {
            serde_json::json!({"decision":if accept {"accept"} else {"decline"}})
        } else {
            serde_json::json!({"decision":if accept {"accept"} else {"decline"}})
        };
        self.connection
            .commands
            .send(Command::ApprovalReply { request_id, result })
            .is_ok()
    }
}

/// Oculta valores de asignaciones sensibles y opciones habituales antes de
/// representar el comando en pantalla. El comando original no se persiste aquí.
fn sanitize_command(command: &str) -> String {
    let mut output = Vec::new();
    let mut hide_next = 0usize;
    for part in command.split_whitespace() {
        if hide_next > 0 {
            output.push("[oculto]".to_string());
            hide_next -= 1;
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if lower.contains("authorization:") {
            output.push("[autorización oculta]".to_string());
            hide_next = if lower.contains("bearer") { 1 } else { 2 };
            continue;
        }
        let secret_key = [
            "token",
            "bearer",
            "password",
            "passwd",
            "secret",
            "api_key",
            "api-key",
            "apikey",
            "private_key",
            "credential",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        if secret_key {
            if let Some((key, _)) = part.split_once('=') {
                output.push(format!("{key}=[oculto]"));
            } else {
                output.push(part.to_string());
                hide_next = 1;
            }
        } else {
            output.push(part.to_string());
        }
    }
    output.join(" ")
}

fn read_claude_history(path: &std::path::Path) -> anyhow::Result<Vec<Message>> {
    use crate::handoff::export::Item;

    let transcript = crate::handoff::claude::read(path)?;
    let mut messages = Vec::new();
    for turn in transcript.turns {
        if let Some(text) = turn.user {
            messages.push(Message {
                role: "Tú".into(),
                text,
                translation: None,
                execution_id: None,
            });
        }
        for item in turn.items {
            let (role, text) = match item {
                Item::Text(text) => ("Claude", text),
                Item::Tool(tool) => {
                    let argument = if tool.name.eq_ignore_ascii_case("bash") {
                        sanitize_command(&tool.arg)
                    } else {
                        tool.arg
                    };
                    ("Herramienta", format!("{} · {}", tool.name, argument))
                }
                Item::Answer(answer) => ("Tú", answer),
                Item::Mark(mark) => ("Estado", mark),
            };
            messages.push(Message {
                role: role.into(),
                text,
                translation: None,
                execution_id: None,
            });
        }
    }
    Ok(messages)
}

impl Connection {
    pub fn codex(
        command: Vec<String>,
        cwd: PathBuf,
        thread_id: Option<String>,
        model: Option<String>,
        developer_instructions: Option<String>,
        coordination: Option<crate::coordination::Identity>,
    ) -> Self {
        let (commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        thread::Builder::new()
            .name("claunch-codex-chat".into())
            .spawn(move || {
                if let Err(error) = codex::run(
                    command,
                    cwd,
                    thread_id,
                    model,
                    developer_instructions,
                    coordination,
                    commands_rx,
                    events_tx.clone(),
                ) {
                    let _ = events_tx.send(Event::Error(format!("{error:#}")));
                }
            })
            .expect("no se pudo crear el worker del chat");
        Self {
            commands: commands_tx,
            events: events_rx,
        }
    }

    pub fn claude(
        command: Vec<String>,
        cwd: PathBuf,
        session_id: Option<String>,
        model: Option<String>,
        developer_instructions: Option<String>,
        coordination: Option<crate::coordination::Identity>,
    ) -> Self {
        let (commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        thread::Builder::new()
            .name("claunch-claude-chat".into())
            .spawn(move || {
                if let Err(error) = claude::run(
                    command,
                    cwd,
                    session_id,
                    model,
                    developer_instructions,
                    coordination,
                    commands_rx,
                    events_tx.clone(),
                ) {
                    let _ = events_tx.send(Event::Error(format!("{error:#}")));
                }
            })
            .expect("no se pudo crear el worker del chat");
        Self {
            commands: commands_tx,
            events: events_rx,
        }
    }

    pub fn opencode(
        command: Vec<String>,
        cwd: PathBuf,
        session_id: Option<String>,
        model: Option<String>,
        developer_instructions: Option<String>,
        coordination: Option<crate::coordination::Identity>,
    ) -> Self {
        let (commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        thread::Builder::new()
            .name("claunch-opencode-chat".into())
            .spawn(move || {
                if let Err(error) = opencode::run(
                    command,
                    cwd,
                    session_id,
                    model,
                    developer_instructions,
                    coordination,
                    commands_rx,
                    events_tx.clone(),
                ) {
                    let _ = events_tx.send(Event::Error(format!("{error:#}")));
                }
            })
            .expect("no se pudo crear el worker del chat");
        Self {
            commands: commands_tx,
            events: events_rx,
        }
    }
}
