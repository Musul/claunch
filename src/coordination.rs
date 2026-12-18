//! Buzón y tareas durables para coordinar miembros de una ejecución de set.
//!
//! Cada proceso MCP recibe una credencial opaca vinculada a un miembro concreto.
//! Las llamadas nunca aceptan identidad, set ni ruta desde argumentos del modelo.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data::process_history::ProcessEvent;
use crate::harness::Harness;
use crate::paths;

const MAX_MESSAGE: usize = 12_000;
const MAX_TASK: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub run_id: String,
    pub member_id: String,
    /// Se guarda en el spec privado de lanzamiento y se pasa al harness por env.
    pub token: String,
}

#[derive(Debug, Clone)]
pub struct MemberInput {
    pub name: String,
    pub harness: Harness,
    pub repo: PathBuf,
    pub session_id: Option<String>,
    pub lead: bool,
}

#[derive(Debug, Clone)]
pub struct RunLaunch {
    pub run_id: String,
    pub identities: Vec<Identity>,
}

#[derive(Debug, Clone)]
pub struct PreparedTaskHandoff {
    pub transfer_id: String,
    pub identity: Identity,
    pub checkpoint_path: PathBuf,
    pub source_session_id: String,
    pub source_member_id: String,
    pub task_id: String,
    pub destination: Harness,
    pub set_name: String,
    pub task_title: String,
    pub task_instructions: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct TaskHandoffCandidate {
    pub run_id: String,
    pub member_id: String,
    pub session_id: String,
    pub task_id: String,
    pub repo: PathBuf,
}

#[derive(Debug, Clone)]
struct Member {
    run_id: String,
    id: String,
    token: String,
    name: String,
    harness: String,
    repo: String,
    session_id: Option<String>,
    role: String,
}

#[derive(Debug, Clone)]
pub struct MapLink {
    pub from_member: String,
    pub to_member: String,
    pub created_ms: i64,
    pub kind: String,
    pub status: String,
    pub delivery_error: Option<String>,
    pub target_state: Option<String>,
}

/// Mensaje nuevo del buzón que la vista central puede mostrar al miembro.
#[derive(Debug, Clone)]
pub struct ChatCoordinationMessage {
    pub sender: String,
    pub kind: String,
    pub body: String,
}

/// Resumen de una tarea que la vista central puede mostrar sin exponer
/// instrucciones completas ni datos de otros sets.
#[derive(Debug, Clone)]
pub struct ChatCoordinationTask {
    pub task_id: String,
    pub title: String,
    pub status: String,
    pub assignee_id: String,
    pub assignee: String,
    pub pending_handoff: bool,
    pub pending_handoff_to: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChatCoordinationMember {
    pub member_id: String,
    pub name: String,
    pub harness: String,
}

#[derive(Debug, Default)]
pub struct ChatCoordinationBatch {
    pub messages: Vec<ChatCoordinationMessage>,
    pub next_cursor: i64,
}

#[derive(Debug, Clone)]
pub struct ProposalPreview {
    pub id: String,
    pub set_name: String,
    pub kind: String,
    pub title: String,
    pub author: String,
    pub body: String,
    pub created_ms: i64,
}

pub fn pending_proposal_previews() -> anyhow::Result<Vec<ProposalPreview>> {
    let store = Store::open()?;
    let mut stmt = store.conn.prepare(
        "SELECT p.id,r.name,p.kind,p.title,m.name,p.body,p.created_ms FROM proposal p
         JOIN set_run r ON r.id=p.run_id JOIN set_member m ON m.id=p.author_id
         WHERE p.status='pending' ORDER BY p.created_ms,p.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(ProposalPreview {
            id: r.get(0)?,
            set_name: r.get(1)?,
            kind: r.get(2)?,
            title: r.get(3)?,
            author: r.get(4)?,
            body: r.get(5)?,
            created_ms: r.get(6)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Propuestas pendientes del set de una conversación, para revisión contextual
/// desde el chat central. La identidad se valida contra el registro durable.
pub fn chat_pending_proposal_previews(identity: &Identity) -> anyhow::Result<Vec<ProposalPreview>> {
    let store = Store::open()?;
    store.validate_chat_identity(identity)?;
    let mut stmt = store.conn.prepare(
        "SELECT p.id,r.name,p.kind,p.title,m.name,p.body,p.created_ms FROM proposal p
         JOIN set_run r ON r.id=p.run_id JOIN set_member m ON m.id=p.author_id
         WHERE p.run_id=?1 AND p.status='pending' ORDER BY p.created_ms,p.id",
    )?;
    let rows = stmt.query_map([&identity.run_id], |r| {
        Ok(ProposalPreview {
            id: r.get(0)?,
            set_name: r.get(1)?,
            kind: r.get(2)?,
            title: r.get(3)?,
            author: r.get(4)?,
            body: r.get(5)?,
            created_ms: r.get(6)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub fn map_links(since_ms: i64) -> Vec<MapLink> {
    let Ok(store) = Store::open() else {
        return Vec::new();
    };
    if let Err(error) = reconcile_failed_message_deliveries(&store.conn) {
        crate::warn_log!(
            "coordination: no se pudieron actualizar entregas sin respuesta: {error:#}"
        );
    }
    let Ok(mut stmt)=store.conn.prepare("SELECT from_member,COALESCE((SELECT parent_member FROM member_link WHERE child_member=routed_message.to_member AND kind='notification'),to_member),created_ms,CASE WHEN from_run<>to_run THEN 'cross_set' ELSE 'message' END AS kind,status,delivery_error,activity.state FROM routed_message LEFT JOIN member_activity activity ON activity.member_id=routed_message.to_member WHERE created_ms>?1 AND status IN ('pending','launching','delivered','answered','failed') UNION ALL SELECT parent_member,child_member,created_ms,kind,'linked',NULL,NULL FROM member_link WHERE created_ms>?1 ORDER BY 3 DESC LIMIT 200") else {return Vec::new()};
    stmt.query_map([since_ms], |r| {
        Ok(MapLink {
            from_member: r.get(0)?,
            to_member: r.get(1)?,
            created_ms: r.get(2)?,
            kind: r.get(3)?,
            status: r.get(4)?,
            delivery_error: r.get(5)?,
            target_state: r.get(6)?,
        })
    })
    .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    .unwrap_or_default()
}

/// Un subagente entregado que ya no tiene proceso supervisado y no respondió
/// dentro del margen queda explícitamente fallido; no se relanza a ciegas.
fn reconcile_failed_message_deliveries(conn: &Connection) -> anyhow::Result<()> {
    let cutoff = crate::util::now_ms().saturating_sub(30_000);
    let mut stmt = conn.prepare(
        "SELECT q.id,q.to_member FROM routed_message q
         JOIN set_member m ON m.id=q.to_member AND m.run_id=q.to_run
         WHERE q.status='delivered' AND q.created_ms<=?1 AND m.role='subagent'",
    )?;
    let candidates = stmt
        .query_map([cutoff], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    if candidates.is_empty() {
        return Ok(());
    }
    let live_members: std::collections::HashSet<String> =
        crate::data::live::scan_markers(&crate::data::live::markers_dir())
            .into_iter()
            .filter_map(|marker| marker.coordination_member_id)
            .collect();
    for (message_id, member_id) in candidates {
        if !live_members.contains(&member_id) {
            conn.execute(
                "UPDATE routed_message SET status='failed',
                   delivery_error='el proceso receptor terminó sin enviar respuesta'
                 WHERE id=?1 AND status='delivered'",
                [&message_id],
            )?;
        }
    }
    Ok(())
}

/// Publica un cambio de proceso observado en el buzón privado del miembro que
/// inició la sesión. El evento nunca incluye argv ni salida de herramientas.
pub fn publish_runtime_event(event: &ProcessEvent) -> anyhow::Result<bool> {
    let (Some(run_id), Some(member_id)) = (
        event.coordination_run_id.as_deref(),
        event.coordination_member_id.as_deref(),
    ) else {
        return Ok(false);
    };
    let store = Store::open()?;
    let exists: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM set_member WHERE id=?1 AND run_id=?2)",
        params![member_id, run_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let payload = serde_json::to_string(event)?;
    let inserted = store.conn.execute(
        "INSERT OR IGNORE INTO runtime_event(event_key,run_id,member_id,kind,payload,output_log_id,occurred_ms,observed_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            event.event_id,
            run_id,
            member_id,
            event.kind,
            payload,
            event.output_log_id,
            event.occurred_ms,
            event.observed_ms
        ],
    )?;
    Ok(inserted > 0)
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Sincroniza el estado de coordinación con el estado observado por el
    /// lector del arnés. Al detectar que un miembro pasa a inactivo, despacha
    /// su buzón pendiente aunque el agente haya omitido turn_finished.
    pub fn sync_member_activity(
        live: &std::collections::HashMap<String, crate::data::LiveSession>,
    ) -> anyhow::Result<usize> {
        let mut store = Self::open()?;
        // Puede haber varias conversaciones vinculadas al mismo miembro. Una
        // sesión inactiva no debe borrar el estado ocupado de otra.
        let mut observed: std::collections::HashMap<(String, String), (bool, bool, bool, bool)> =
            std::collections::HashMap::new();
        {
            let mut stmt = store.conn.prepare(
                "SELECT s.run_id,s.member_id FROM member_session s
                 JOIN set_run r ON r.id=s.run_id
                 WHERE r.status='active' AND s.harness=?1 AND s.session_id=?2",
            )?;
            for session in live.values() {
                let members = stmt
                    .query_map(params![session.harness.id(), session.session_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for key in members {
                    let flags = observed.entry(key).or_default();
                    match session.status.as_str() {
                        "busy" => flags.0 = true,
                        "waiting" => flags.1 = true,
                        "idle" => flags.2 = true,
                        _ => flags.3 = true,
                    }
                }
            }
        }
        let mut dispatched = 0;
        for ((run_id, member_id), (busy, waiting, idle, unknown)) in observed {
            let state = if busy {
                "busy"
            } else if waiting {
                "waiting"
            } else if idle && !unknown {
                "idle"
            } else {
                // No inferir disponibilidad si algún arnés no reportó estado.
                continue;
            };
            let changed = store.conn.execute(
                "INSERT INTO member_activity(member_id,state,updated_ms)
                 VALUES (?1,?2,?3)
                 ON CONFLICT(member_id) DO UPDATE SET state=excluded.state,
                   updated_ms=excluded.updated_ms
                 WHERE member_activity.state<>excluded.state",
                params![member_id, state, crate::util::now_ms()],
            )?;
            if changed > 0 && state == "idle" {
                let member = store.member_by_id(&run_id, &member_id)?;
                dispatched += store.dispatch_pending_for_member(&member)?;
            }
        }
        Ok(dispatched)
    }

    /// Avisa en su prompt a los miembros inactivos con mensajes `principal`
    /// pendientes que aún no se han avisado. Devuelve cuántos avisos se
    /// escribieron. No marca nada como leído ni respondido: solo que claunch
    /// escribió el aviso (`notified_ms`); el intento queda en `wake_status`.
    #[cfg(unix)]
    pub fn wake_idle_recipients() -> anyhow::Result<usize> {
        if std::env::var_os("CLAUNCH_NO_WAKE").is_some() {
            return Ok(0);
        }
        let has_bridges = std::fs::read_dir(paths::data_dir().join("wake"))
            .map(|d| d.flatten().next().is_some())
            .unwrap_or(false);
        if !has_bridges {
            return Ok(0);
        }
        let mut store = Self::open()?;
        let targets: Vec<(String, String)> = {
            let mut stmt = store.conn.prepare(
                "SELECT DISTINCT to_run,to_member FROM routed_message
                 WHERE status='pending' AND delivery_mode='principal'
                   AND notified_ms IS NULL AND delivery_error IS NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut sent = 0;
        for (run_id, member_id) in targets {
            let member = store.member_by_id(&run_id, &member_id)?;
            if store.wake_member(&member)? {
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// Escribe el aviso si el miembro está en reposo. `true` si se escribió.
    #[cfg(unix)]
    fn wake_member(&mut self, member: &Member) -> anyhow::Result<bool> {
        if std::env::var_os("CLAUNCH_NO_WAKE").is_some()
            || self.activity_state(&member.id)? != "idle"
        {
            return Ok(false);
        }
        let ids: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT q.id,s.name FROM routed_message q JOIN set_member s ON s.id=q.from_member
                 WHERE q.to_run=?1 AND q.to_member=?2 AND q.status='pending'
                   AND q.delivery_mode='principal' AND q.notified_ms IS NULL
                   AND q.delivery_error IS NULL ORDER BY q.created_ms LIMIT 20",
            )?;
            stmt.query_map(params![member.run_id, member.id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?
        };
        if ids.is_empty() {
            return Ok(false);
        }
        let mut senders: Vec<&str> = ids.iter().map(|(_, n)| n.as_str()).collect();
        senders.dedup();
        let text = format!(
            "[claunch] Tienes {} mensaje(s) de coordinación sin leer de: {}. Llama a coordination_messages_read, atiéndelos y responde con coordination_message_send (reply_to).",
            ids.len(),
            senders.join(", ")
        );
        let outcome = crate::runtime::wake::send(&member.id, &text);
        let status = match &outcome {
            crate::runtime::wake::Outcome::Sent => "sent".to_string(),
            crate::runtime::wake::Outcome::Busy => "busy".to_string(),
            crate::runtime::wake::Outcome::NoSession => "no_session".to_string(),
            crate::runtime::wake::Outcome::Error(e) => format!("error: {e}"),
        };
        let now = crate::util::now_ms();
        for (id, _) in &ids {
            if outcome == crate::runtime::wake::Outcome::Sent {
                self.conn.execute(
                    "UPDATE routed_message SET notified_ms=?1,wake_status=?2 WHERE id=?3 AND notified_ms IS NULL",
                    params![now, status, id],
                )?;
            } else {
                self.conn.execute(
                    "UPDATE routed_message SET wake_status=?1 WHERE id=?2 AND notified_ms IS NULL",
                    params![status, id],
                )?;
            }
        }
        Ok(outcome == crate::runtime::wake::Outcome::Sent)
    }

    #[cfg(not(unix))]
    pub fn wake_idle_recipients() -> anyhow::Result<usize> {
        Ok(0)
    }

    #[cfg(not(unix))]
    fn wake_member(&mut self, _member: &Member) -> anyhow::Result<bool> {
        Ok(false)
    }

    pub fn open() -> anyhow::Result<Self> {
        let dir = paths::data_dir().join("coordination");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("no se pudo crear {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join("coordination.sqlite3");
        let conn = Connection::open(&path)
            .with_context(|| format!("no se pudo abrir {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS set_run (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                status TEXT NOT NULL,
                created_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS set_member (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                token TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                harness TEXT NOT NULL,
                repo TEXT NOT NULL,
                session_id TEXT,
                role TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                UNIQUE(run_id, ordinal)
            );
            CREATE TABLE IF NOT EXISTS member_session (
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                member_id TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                harness TEXT NOT NULL,
                session_id TEXT NOT NULL,
                linked_ms INTEGER NOT NULL,
                PRIMARY KEY(run_id, harness, session_id)
            );
            CREATE INDEX IF NOT EXISTS member_session_member
                ON member_session(run_id, member_id, linked_ms);
            CREATE TABLE IF NOT EXISTS task (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                assignee_id TEXT NOT NULL REFERENCES set_member(id),
                created_by TEXT NOT NULL REFERENCES set_member(id),
                idempotency_key TEXT NOT NULL,
                title TEXT NOT NULL,
                instructions TEXT NOT NULL,
                status TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                updated_ms INTEGER NOT NULL,
                UNIQUE(run_id, idempotency_key)
            );
            CREATE TABLE IF NOT EXISTS task_event (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                task_id TEXT NOT NULL REFERENCES task(id) ON DELETE CASCADE,
                actor_kind TEXT NOT NULL CHECK(actor_kind IN ('user','agent')),
                actor_member_id TEXT,
                event_kind TEXT NOT NULL DEFAULT 'status',
                old_status TEXT,
                new_status TEXT,
                old_assignee_id TEXT,
                new_assignee_id TEXT,
                created_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS task_event_history ON task_event(run_id,task_id,id);
            CREATE TABLE IF NOT EXISTS task_handoff (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                task_id TEXT NOT NULL REFERENCES task(id),
                source_member TEXT NOT NULL REFERENCES set_member(id),
                destination_member TEXT NOT NULL REFERENCES set_member(id),
                source_session_id TEXT NOT NULL,
                checkpoint_path TEXT NOT NULL,
                generation INTEGER NOT NULL,
                idempotency_key TEXT NOT NULL,
                status TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                updated_ms INTEGER NOT NULL,
                confirmed_ms INTEGER,
                UNIQUE(run_id,task_id,idempotency_key),
                UNIQUE(run_id,task_id,generation)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS task_handoff_one_pending
                ON task_handoff(task_id) WHERE status IN ('awaiting_confirmation');
            CREATE TABLE IF NOT EXISTS proposal (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                author_id TEXT NOT NULL REFERENCES set_member(id),
                idempotency_key TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'change',
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                status TEXT NOT NULL,
                decided_by TEXT REFERENCES set_member(id),
                created_ms INTEGER NOT NULL,
                decided_ms INTEGER,
                UNIQUE(run_id, author_id, idempotency_key)
            );
            CREATE TABLE IF NOT EXISTS message (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                sender_id TEXT NOT NULL REFERENCES set_member(id),
                recipient_id TEXT REFERENCES set_member(id),
                idempotency_key TEXT NOT NULL,
                kind TEXT NOT NULL,
                body TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                UNIQUE(run_id, sender_id, idempotency_key)
            );
            CREATE TABLE IF NOT EXISTS runtime_event (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                event_key TEXT NOT NULL UNIQUE,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                member_id TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                output_log_id TEXT,
                occurred_ms INTEGER NOT NULL,
                observed_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS runtime_event_member_cursor ON runtime_event(run_id,member_id,id);
            CREATE TABLE IF NOT EXISTS routed_message (
                id TEXT PRIMARY KEY,
                from_run TEXT NOT NULL REFERENCES set_run(id),
                from_member TEXT NOT NULL REFERENCES set_member(id),
                to_run TEXT NOT NULL REFERENCES set_run(id),
                to_member TEXT NOT NULL REFERENCES set_member(id),
                reply_to TEXT REFERENCES routed_message(id),
                idempotency_key TEXT NOT NULL,
                body TEXT NOT NULL,
                status TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                delivery_mode TEXT NOT NULL DEFAULT 'principal',
                UNIQUE(from_run, from_member, idempotency_key)
            );
            CREATE TABLE IF NOT EXISTS member_activity (
                member_id TEXT PRIMARY KEY REFERENCES set_member(id) ON DELETE CASCADE,
                state TEXT NOT NULL DEFAULT 'idle',
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS delegation (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES set_run(id) ON DELETE CASCADE,
                parent_member TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                child_member TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                branch TEXT NOT NULL,
                instructions TEXT NOT NULL,
                idem_key TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                UNIQUE(run_id,parent_member,idem_key)
            );
            CREATE TABLE IF NOT EXISTS member_link (
                parent_member TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                child_member TEXT NOT NULL REFERENCES set_member(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                PRIMARY KEY(parent_member,child_member)
            );
            CREATE INDEX IF NOT EXISTS routed_inbox ON routed_message(to_run,to_member,status,created_ms);
            CREATE INDEX IF NOT EXISTS message_cursor ON message(run_id, id);
            CREATE INDEX IF NOT EXISTS task_member ON task(run_id, assignee_id, status);",
        )?;
        let has_output_log: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runtime_event') WHERE name='output_log_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_output_log {
            conn.execute(
                "ALTER TABLE runtime_event ADD COLUMN output_log_id TEXT",
                [],
            )?;
        }
        let has_kind: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('proposal') WHERE name='kind')",
            [],
            |r| r.get(0),
        )?;
        if !has_kind {
            conn.execute(
                "ALTER TABLE proposal ADD COLUMN kind TEXT NOT NULL DEFAULT 'change'",
                [],
            )?;
        }
        let has_session_id: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('set_member') WHERE name='session_id')",
            [],
            |r| r.get(0),
        )?;
        if !has_session_id {
            conn.execute("ALTER TABLE set_member ADD COLUMN session_id TEXT", [])?;
        }
        let has_delivery_error: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('routed_message') WHERE name='delivery_error')",
            [],
            |row| row.get(0),
        )?;
        if !has_delivery_error {
            conn.execute(
                "ALTER TABLE routed_message ADD COLUMN delivery_error TEXT",
                [],
            )?;
        }
        let has_delivery_mode: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('routed_message') WHERE name='delivery_mode')",
            [],
            |row| row.get(0),
        )?;
        if !has_delivery_mode {
            conn.execute(
                "ALTER TABLE routed_message ADD COLUMN delivery_mode TEXT NOT NULL DEFAULT 'principal'",
                [],
            )?;
        }
        for (column, definition) in [("notified_ms", "INTEGER"), ("wake_status", "TEXT")] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('routed_message') WHERE name=?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE routed_message ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        for (column, definition) in [
            ("event_kind", "TEXT NOT NULL DEFAULT 'status'"),
            ("old_assignee_id", "TEXT"),
            ("new_assignee_id", "TEXT"),
        ] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_event') WHERE name=?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE task_event ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        conn.execute(
            "INSERT OR IGNORE INTO member_session(run_id,member_id,harness,session_id,linked_ms)
             SELECT m.run_id,m.id,m.harness,m.session_id,r.created_ms
             FROM set_member m JOIN set_run r ON r.id=m.run_id
             WHERE m.session_id IS NOT NULL",
            [],
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self { conn })
    }

    fn validate_chat_identity(&self, identity: &Identity) -> anyhow::Result<()> {
        let valid: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_member
             WHERE run_id=?1 AND id=?2 AND token=?3)",
            params![identity.run_id, identity.member_id, identity.token],
            |row| row.get(0),
        )?;
        anyhow::ensure!(valid, "la identidad del chat ya no pertenece a este set");
        Ok(())
    }

    /// Cursor inicial antes de los 50 mensajes entrantes más recientes. Así la
    /// vista central recupera mensajes pendientes aunque el chat se abra tarde,
    /// sin volcar todo el historial del set.
    pub fn chat_message_cursor(identity: &Identity) -> anyhow::Result<i64> {
        let store = Self::open()?;
        store.validate_chat_identity(identity)?;
        store
            .conn
            .query_row(
                "SELECT COALESCE(
                    (SELECT MIN(id)-1 FROM (
                        SELECT id FROM message
                        WHERE run_id=?1 AND sender_id<>?2
                          AND (recipient_id IS NULL OR recipient_id=?2)
                        ORDER BY id DESC LIMIT 50
                    )),
                    (SELECT COALESCE(MAX(id),0) FROM message WHERE run_id=?1)
                 )",
                params![identity.run_id, identity.member_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Mensajes posteriores al cursor, restringidos a los destinados a este
    /// miembro o al set completo. El cursor avanza también sobre otros mensajes
    /// para no recorrer repetidamente actividad ajena del mismo set.
    pub fn chat_messages_after(
        identity: &Identity,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<ChatCoordinationBatch> {
        let store = Self::open()?;
        store.validate_chat_identity(identity)?;
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = store.conn.prepare(
            "SELECT msg.id,msg.sender_id,sender.name,msg.recipient_id,msg.kind,msg.body
             FROM message msg JOIN set_member sender ON sender.id=msg.sender_id
             WHERE msg.run_id=?1 AND msg.id>?2 ORDER BY msg.id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![identity.run_id, after_id.max(0), limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let rows = rows.collect::<Result<Vec<_>, _>>()?;
        let mut batch = ChatCoordinationBatch {
            next_cursor: after_id.max(0),
            ..Default::default()
        };
        for (id, sender_id, sender, recipient_id, kind, body) in rows {
            batch.next_cursor = batch.next_cursor.max(id);
            if sender_id != identity.member_id
                && (recipient_id.is_none()
                    || recipient_id.as_deref() == Some(identity.member_id.as_str()))
            {
                batch
                    .messages
                    .push(ChatCoordinationMessage { sender, kind, body });
            }
        }
        Ok(batch)
    }

    /// Fotografía breve del tablero del set para el chat integrado.
    pub fn chat_tasks(identity: &Identity) -> anyhow::Result<Vec<ChatCoordinationTask>> {
        let store = Self::open()?;
        store.validate_chat_identity(identity)?;
        let mut stmt = store.conn.prepare(
            "SELECT t.id,t.title,t.status,t.assignee_id,m.name,
                    EXISTS(SELECT 1 FROM task_handoff h WHERE h.task_id=t.id
                           AND h.status='awaiting_confirmation'),
                    (SELECT dest.name || ' · ' || dest.harness
                     FROM task_handoff h JOIN set_member dest ON dest.id=h.destination_member
                     WHERE h.task_id=t.id AND h.status='awaiting_confirmation'
                     ORDER BY h.created_ms DESC LIMIT 1)
             FROM task t JOIN set_member m ON m.id=t.assignee_id
             WHERE t.run_id=?1
             ORDER BY CASE t.status WHEN 'in_progress' THEN 0 WHEN 'blocked' THEN 1
                                   WHEN 'todo' THEN 2 ELSE 3 END,
                      t.updated_ms DESC,t.id LIMIT 50",
        )?;
        let tasks = stmt
            .query_map([&identity.run_id], |row| {
                Ok(ChatCoordinationTask {
                    task_id: row.get(0)?,
                    title: row.get(1)?,
                    status: row.get(2)?,
                    assignee_id: row.get(3)?,
                    assignee: row.get(4)?,
                    pending_handoff: row.get(5)?,
                    pending_handoff_to: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(tasks)
    }

    /// Miembros del set disponibles como responsables de una tarea.
    pub fn chat_task_members(identity: &Identity) -> anyhow::Result<Vec<ChatCoordinationMember>> {
        let store = Self::open()?;
        store.validate_chat_identity(identity)?;
        let mut stmt = store.conn.prepare(
            "SELECT id,name,harness FROM set_member WHERE run_id=?1 ORDER BY ordinal,id",
        )?;
        let members = stmt
            .query_map([&identity.run_id], |row| {
                Ok(ChatCoordinationMember {
                    member_id: row.get(0)?,
                    name: row.get(1)?,
                    harness: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(members)
    }

    /// Detalle bajo demanda, después de validar que quien consulta pertenece
    /// al set que posee esa tarea.
    pub fn chat_task_details(identity: &Identity, task_id: &str) -> anyhow::Result<Option<String>> {
        let store = Self::open()?;
        store.validate_chat_identity(identity)?;
        store
            .conn
            .query_row(
                "SELECT instructions FROM task WHERE id=?1 AND run_id=?2",
                params![task_id, identity.run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Cambio explícito iniciado por la persona en la TUI. Se guarda como
    /// evento de usuario, separado de las actualizaciones MCP de los agentes.
    pub fn user_update_chat_task(
        identity: &Identity,
        task_id: &str,
        status: &str,
    ) -> anyhow::Result<()> {
        if !["todo", "in_progress", "blocked", "done"].contains(&status) {
            bail!("estado de tarea no válido");
        }
        let mut store = Self::open()?;
        store.validate_chat_identity(identity)?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run_active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_run WHERE id=?1 AND status='active')",
            [&identity.run_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(run_active, "el set ya no está activo");
        let old_status: Option<String> = tx
            .query_row(
                "SELECT status FROM task WHERE id=?1 AND run_id=?2",
                params![task_id, identity.run_id],
                |row| row.get(0),
            )
            .optional()?;
        let old_status = old_status.ok_or_else(|| anyhow::anyhow!("tarea no encontrada"))?;
        let pending_handoff: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_handoff
             WHERE task_id=?1 AND status='awaiting_confirmation')",
            [task_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !pending_handoff,
            "la tarea está reservada para un traspaso pendiente"
        );
        if old_status != status {
            let now = crate::util::now_ms();
            tx.execute(
                "UPDATE task SET status=?1,updated_ms=?2 WHERE id=?3 AND run_id=?4",
                params![status, now, task_id, identity.run_id],
            )?;
            tx.execute(
                "INSERT INTO task_event(run_id,task_id,actor_kind,actor_member_id,event_kind,
                                        old_status,new_status,created_ms)
                 VALUES (?1,?2,'user',NULL,'status',?3,?4,?5)",
                params![identity.run_id, task_id, old_status, status, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Reasignación iniciada por la persona desde el chat central.
    pub fn user_assign_chat_task(
        identity: &Identity,
        task_id: &str,
        assignee_id: &str,
    ) -> anyhow::Result<()> {
        let mut store = Self::open()?;
        store.validate_chat_identity(identity)?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_run WHERE id=?1 AND status='active')",
            [&identity.run_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(active, "el set ya no está activo");
        let previous: Option<String> = tx
            .query_row(
                "SELECT assignee_id FROM task WHERE id=?1 AND run_id=?2",
                params![task_id, identity.run_id],
                |row| row.get(0),
            )
            .optional()?;
        let previous = previous.ok_or_else(|| anyhow::anyhow!("tarea no encontrada"))?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_handoff
             WHERE task_id=?1 AND status='awaiting_confirmation')",
            [task_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(!pending, "la tarea tiene un traspaso pendiente");
        let target_in_run: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_member WHERE id=?1 AND run_id=?2)",
            params![assignee_id, identity.run_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(target_in_run, "el responsable debe pertenecer a este set");
        if previous != assignee_id {
            let now = crate::util::now_ms();
            tx.execute(
                "UPDATE task SET assignee_id=?1,updated_ms=?2 WHERE id=?3 AND run_id=?4",
                params![assignee_id, now, task_id, identity.run_id],
            )?;
            tx.execute(
                "INSERT INTO task_event(run_id,task_id,actor_kind,actor_member_id,event_kind,
                                        old_assignee_id,new_assignee_id,created_ms)
                 VALUES (?1,?2,'user',NULL,'assignment',?3,?4,?5)",
                params![identity.run_id, task_id, previous, assignee_id, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn start_run(name: &str, members: &[MemberInput]) -> anyhow::Result<RunLaunch> {
        if members.is_empty() {
            bail!("un set necesita al menos un miembro");
        }
        let mut store = Self::open()?;
        let tx = store.conn.transaction()?;
        // Reabrir la misma definición de un set activo reutiliza sus tokens de
        // miembro. Así las sesiones que ya hablan por ese run no quedan
        // bloqueadas ni reciben una segunda identidad incompatible.
        let active_runs = {
            let mut stmt = tx.prepare(
                "SELECT id FROM set_run WHERE status='active' AND name=?1 ORDER BY created_ms DESC",
            )?;
            stmt.query_map([name], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for run_id in active_runs {
            let stored = {
                let mut stmt = tx.prepare(
                    "SELECT id,token,name,harness,repo,session_id,role
                     FROM set_member WHERE run_id=?1 ORDER BY ordinal",
                )?;
                stmt.query_map([&run_id], |row| {
                    Ok((
                        Identity {
                            run_id: run_id.clone(),
                            member_id: row.get(0)?,
                            token: row.get(1)?,
                        },
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            let same = stored.len() == members.len()
                && stored.iter().zip(members).all(
                    |((_, member_name, harness, repo, session_id, role), input)| {
                        member_name == &input.name
                            && harness == input.harness.id()
                            && paths::key(Path::new(repo)) == paths::key(&input.repo)
                            && (input.session_id.is_none()
                                || input.session_id.as_ref() == session_id.as_ref())
                            && role == if input.lead { "lead" } else { "member" }
                    },
                );
            if same {
                return Ok(RunLaunch {
                    run_id,
                    identities: stored.into_iter().map(|row| row.0).collect(),
                });
            }
        }
        for input in members {
            let Some(session_id) = input.session_id.as_deref() else {
                continue;
            };
            let already_active: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM member_session s
                    JOIN set_run r ON r.id=s.run_id
                    WHERE r.status='active' AND s.harness=?1 AND s.session_id=?2
                )",
                params![input.harness.id(), session_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !already_active,
                "la conversación {session_id} ya pertenece a un set activo"
            );
        }
        let run_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO set_run(id,name,status,created_ms) VALUES (?1,?2,'active',?3)",
            params![run_id, name, crate::util::now_ms()],
        )?;
        let mut identities = Vec::with_capacity(members.len());
        for (ordinal, input) in members.iter().enumerate() {
            let member_id = uuid::Uuid::new_v4().to_string();
            let token = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO set_member(id,run_id,token,name,harness,repo,session_id,role,ordinal)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    member_id,
                    run_id,
                    token,
                    input.name,
                    input.harness.id(),
                    input.repo.to_string_lossy(),
                    input.session_id,
                    if input.lead { "lead" } else { "member" },
                    ordinal as i64
                ],
            )?;
            if let Some(session_id) = &input.session_id {
                tx.execute(
                    "INSERT INTO member_session(run_id,member_id,harness,session_id,linked_ms)
                     VALUES (?1,?2,?3,?4,?5)",
                    params![
                        run_id,
                        member_id,
                        input.harness.id(),
                        session_id,
                        crate::util::now_ms()
                    ],
                )?;
            }
            identities.push(Identity {
                run_id: run_id.clone(),
                member_id,
                token,
            });
            tx.execute(
                "INSERT INTO member_activity(member_id,state,updated_ms) VALUES (?1,'busy',?2)",
                params![
                    identities
                        .last()
                        .map(|i| i.member_id.as_str())
                        .unwrap_or_default(),
                    crate::util::now_ms()
                ],
            )?;
        }
        tx.commit()?;
        Ok(RunLaunch { run_id, identities })
    }

    pub fn finish_run(run_id: &str, status: &str) {
        if let Ok(store) = Self::open() {
            let _ = store.conn.execute(
                "UPDATE set_run SET status=?1 WHERE id=?2",
                params![status, run_id],
            );
        }
    }

    /// Devuelve candidato solo si hay exactamente una tarea activa y un único
    /// miembro/sesión de este arnés. Las cuotas son por cuenta y no permiten
    /// inferir cuál conversación debe migrar si hay varias.
    pub fn task_handoff_candidate(
        harness: Harness,
    ) -> anyhow::Result<Option<TaskHandoffCandidate>> {
        let store = Self::open()?;
        let mut stmt = store.conn.prepare(
            "SELECT r.id,m.id,s.session_id,t.id,m.repo
             FROM set_run r
             JOIN set_member m ON m.run_id=r.id
             JOIN member_session s ON s.run_id=r.id AND s.member_id=m.id AND s.harness=m.harness
             JOIN task t ON t.run_id=r.id AND t.assignee_id=m.id
             WHERE r.status='active' AND m.harness=?1
               AND t.status='in_progress'
               AND NOT EXISTS(
                 SELECT 1 FROM task_handoff h WHERE h.task_id=t.id
                   AND h.status='awaiting_confirmation'
               )
             ORDER BY t.updated_ms DESC,t.id",
        )?;
        let candidates = stmt
            .query_map([harness.id()], |row| {
                Ok(TaskHandoffCandidate {
                    run_id: row.get(0)?,
                    member_id: row.get(1)?,
                    session_id: row.get(2)?,
                    task_id: row.get(3)?,
                    repo: PathBuf::from(row.get::<_, String>(4)?),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((candidates.len() == 1).then(|| candidates[0].clone()))
    }

    /// Añade una conversación al miembro que la lanzó sin reemplazar su sesión
    /// principal. El vínculo es idempotente y único dentro de los sets activos.
    pub fn link_member_session(
        run_id: &str,
        member_id: &str,
        harness: Harness,
        session_id: &str,
    ) -> anyhow::Result<()> {
        let store = Self::open()?;
        let tx = store.conn.unchecked_transaction()?;
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_member
             WHERE run_id=?1 AND id=?2 AND harness=?3)",
            params![run_id, member_id, harness.id()],
            |row| row.get(0),
        )?;
        anyhow::ensure!(valid, "no existe el miembro de coordinación indicado");
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT s.run_id,s.member_id FROM member_session s
                 JOIN set_run r ON r.id=s.run_id
                 WHERE r.status='active' AND s.harness=?1 AND s.session_id=?2",
                params![harness.id(), session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((existing_run, existing_member)) = existing {
            anyhow::ensure!(
                existing_run == run_id && existing_member == member_id,
                "la conversación ya está vinculada a otro miembro o set activo"
            );
            tx.commit()?;
            return Ok(());
        }
        tx.execute(
            "INSERT INTO member_session(run_id,member_id,harness,session_id,linked_ms)
             VALUES (?1,?2,?3,?4,?5)",
            params![
                run_id,
                member_id,
                harness.id(),
                session_id,
                crate::util::now_ms()
            ],
        )?;
        tx.execute(
            "UPDATE set_member SET session_id=COALESCE(session_id,?1)
             WHERE run_id=?2 AND id=?3",
            params![session_id, run_id, member_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Recupera la identidad vigente para reabrir desde claunch una conversación
    /// que ya pertenece a un miembro activo. No expone tokens de sets cerrados ni
    /// acepta un run/member suministrado por el agente.
    pub fn identity_for_session(
        harness: Harness,
        session_id: &str,
    ) -> anyhow::Result<Option<Identity>> {
        let store = Self::open()?;
        let mut stmt = store.conn.prepare(
            "SELECT m.run_id,m.id,m.token FROM member_session s
             JOIN set_member m ON m.id=s.member_id AND m.run_id=s.run_id
             JOIN set_run r ON r.id=m.run_id
             WHERE r.status='active' AND s.harness=?1 AND s.session_id=?2",
        )?;
        let rows = stmt
            .query_map(params![harness.id(), session_id], |row| {
                Ok(Identity {
                    run_id: row.get(0)?,
                    member_id: row.get(1)?,
                    token: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rows.len() == 1).then(|| rows[0].clone()))
    }

    /// Recupera una identidad activa desde un marcador administrado, sin
    /// aceptar ids del cliente MCP. El llamador solo puede pasar el run/member
    /// que encontró en un proceso ancestro vivo de claunch.
    pub fn token_for_active_member(
        run_id: &str,
        member_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let store = Self::open()?;
        let token = store
            .conn
            .query_row(
                "SELECT m.token FROM set_member m JOIN set_run r ON r.id=m.run_id
                 WHERE m.run_id=?1 AND m.id=?2 AND r.status='active'",
                params![run_id, member_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(token)
    }

    /// Resuelve el miembro activo para crear otra conversación en su mismo
    /// repositorio. Solo devuelve identidad si hay una única coincidencia; si
    /// varios sets cubren el mismo repo/arnés, el llamador debe pedir contexto.
    pub fn identity_for_active_repo(
        harness: Harness,
        repo: &Path,
    ) -> anyhow::Result<Option<Identity>> {
        let store = Self::open()?;
        let mut stmt = store.conn.prepare(
            "SELECT m.run_id,m.id,m.token,m.repo FROM set_member m
             JOIN set_run r ON r.id=m.run_id
             WHERE r.status='active' AND m.harness=?1",
        )?;
        let rows = stmt
            .query_map([harness.id()], |row| {
                Ok((
                    Identity {
                        run_id: row.get(0)?,
                        member_id: row.get(1)?,
                        token: row.get(2)?,
                    },
                    PathBuf::from(row.get::<_, String>(3)?),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let matches = rows
            .into_iter()
            .filter(|(_, member_repo)| {
                crate::paths::key_within(&crate::paths::key(repo), &crate::paths::key(member_repo))
            })
            .map(|(identity, _)| identity)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            matches.len() <= 1,
            "hay varios miembros activos para este repo y arnés; elige un set antes de abrir el chat"
        );
        Ok((matches.len() == 1).then(|| matches[0].clone()))
    }

    /// Vincula una conversación viva al único miembro activo de su arnés y
    /// carpeta. No selecciona entre sets o miembros ambiguos.
    pub fn link_live_session_to_active_repo(
        harness: Harness,
        repo: &Path,
        session_id: &str,
    ) -> anyhow::Result<Option<(Identity, String)>> {
        let Some(identity) = Self::identity_for_active_repo(harness, repo)? else {
            return Ok(None);
        };
        Self::link_member_session(&identity.run_id, &identity.member_id, harness, session_id)?;
        let store = Self::open()?;
        let set_name = store.run_name(&identity.run_id)?;
        Ok(Some((identity, set_name)))
    }

    /// Contexto de tareas del miembro vinculado inequívocamente a una sesión.
    /// No incluye conversaciones privadas ni datos de otros sets.
    pub fn checkpoint_for_session(session_id: &str) -> Option<Value> {
        let store = Self::open().ok()?;
        let mut stmt = store
            .conn
            .prepare(
                "SELECT r.id,r.name,m.id,m.name,m.role
                 FROM member_session s
                 JOIN set_run r ON r.id=s.run_id
                 JOIN set_member m ON m.run_id=r.id AND m.id=s.member_id
                 WHERE r.status='active' AND s.session_id=?1",
            )
            .ok()?;
        let members = stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .ok()?
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        drop(stmt);
        let [(run_id, run_name, member_id, member_name, role)] = members.as_slice() else {
            return None;
        };
        let mut stmt = store
            .conn
            .prepare(
                "SELECT id,title,instructions,status,created_ms,updated_ms
                 FROM task WHERE run_id=?1 AND assignee_id=?2 AND status!='done'
                 ORDER BY created_ms,id",
            )
            .ok()?;
        let tasks = stmt
            .query_map(params![run_id, member_id], |row| {
                Ok(json!({
                    "task_id": row.get::<_, String>(0)?,
                    "title": row.get::<_, String>(1)?,
                    "instructions": row.get::<_, String>(2)?,
                    "status": row.get::<_, String>(3)?,
                    "created_ms": row.get::<_, i64>(4)?,
                    "updated_ms": row.get::<_, i64>(5)?,
                }))
            })
            .ok()?
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Some(json!({
            "set_run_id": run_id,
            "set_name": run_name,
            "member_id": member_id,
            "member_name": member_name,
            "role": role,
            "open_tasks": tasks,
        }))
    }

    /// Reserva una sesión receptora para una tarea activa del miembro que
    /// corresponde exactamente a `source_session_id`. Quien llama debe haber
    /// comprobado antes que el proceso origen está detenido.
    pub fn prepare_task_handoff(
        source_session_id: &str,
        task_id: &str,
        destination: Harness,
        idempotency_key: &str,
        checkpoint_path: &std::path::Path,
        max_hops: u8,
    ) -> anyhow::Result<PreparedTaskHandoff> {
        anyhow::ensure!(
            destination != Harness::Pi,
            "Pi no admite handoff de coordinación"
        );
        anyhow::ensure!(
            !idempotency_key.is_empty() && idempotency_key.len() <= 120,
            "idempotency_key inválida"
        );
        let mut store = Self::open()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt = tx.prepare(
            "SELECT r.id,m.id,m.repo,m.harness
             FROM member_session s
             JOIN set_run r ON r.id=s.run_id
             JOIN set_member m ON m.run_id=r.id AND m.id=s.member_id
             WHERE r.status='active' AND s.session_id=?1",
        )?;
        let sources = stmt
            .query_map([source_session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let [(run_id, source_member, repo, source_harness)] = sources.as_slice() else {
            anyhow::bail!("la sesión no corresponde a un único miembro activo de set")
        };
        anyhow::ensure!(
            source_harness != destination.id(),
            "el arnés receptor debe ser distinto del origen"
        );
        let task: Option<(String, String, String)> = tx
            .query_row(
                "SELECT title,instructions,status FROM task
                 WHERE id=?1 AND run_id=?2 AND assignee_id=?3",
                params![task_id, run_id, source_member],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (task_title, task_instructions, task_status) =
            task.context("la tarea no está asignada al miembro origen")?;
        anyhow::ensure!(
            task_status == "in_progress",
            "solo se pueden derivar tareas en progreso"
        );
        if let Some((transfer_id, destination_member, checkpoint, status)) = tx
            .query_row(
                "SELECT id,destination_member,checkpoint_path,status FROM task_handoff
                 WHERE run_id=?1 AND task_id=?2 AND idempotency_key=?3",
                params![run_id, task_id, idempotency_key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            let (token, member_harness) = tx.query_row(
                "SELECT token,harness FROM set_member WHERE id=?1 AND run_id=?2",
                params![destination_member, run_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            anyhow::ensure!(
                member_harness == destination.id(),
                "la clave idempotente ya está reservada para otro destino"
            );
            let set_name: String =
                tx.query_row("SELECT name FROM set_run WHERE id=?1", [run_id], |row| {
                    row.get(0)
                })?;
            tx.commit()?;
            return Ok(PreparedTaskHandoff {
                transfer_id,
                identity: Identity {
                    run_id: run_id.clone(),
                    member_id: destination_member,
                    token,
                },
                checkpoint_path: PathBuf::from(checkpoint),
                source_session_id: source_session_id.to_string(),
                source_member_id: source_member.clone(),
                task_id: task_id.to_string(),
                destination,
                set_name,
                task_title,
                task_instructions,
                status,
            });
        }
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_handoff WHERE task_id=?1 AND status='awaiting_confirmation')",
            [task_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !active,
            "esta tarea ya tiene un handoff pendiente de confirmación"
        );
        let destination_member = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let ordinal: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal),-1)+1 FROM set_member WHERE run_id=?1",
            [run_id],
            |row| row.get(0),
        )?;
        let now = crate::util::now_ms();
        let name = format!("{} · continuidad", destination.tag());
        tx.execute(
            "INSERT INTO set_member(id,run_id,token,name,harness,repo,session_id,role,ordinal)
             VALUES (?1,?2,?3,?4,?5,?6,NULL,'member',?7)",
            params![
                destination_member,
                run_id,
                token,
                name,
                destination.id(),
                repo,
                ordinal
            ],
        )?;
        tx.execute(
            "INSERT INTO member_activity(member_id,state,updated_ms) VALUES (?1,'busy',?2)",
            params![destination_member, now],
        )?;
        tx.execute(
            "UPDATE member_activity SET state='handing_off',updated_ms=?1 WHERE member_id=?2",
            params![now, source_member],
        )?;
        tx.execute(
            "INSERT INTO member_link(parent_member,child_member,kind,created_ms)
             VALUES (?1,?2,'continuity',?3)",
            params![source_member, destination_member, now],
        )?;
        let confirmed_hops: i64 = tx.query_row(
            "SELECT COUNT(*) FROM task_handoff
             WHERE run_id=?1 AND task_id=?2 AND status='confirmed'",
            params![run_id, task_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            confirmed_hops < i64::from(max_hops),
            "la tarea alcanzó el máximo de {} derivaciones configurado",
            max_hops
        );
        let generation: i64 = tx.query_row(
            "SELECT COALESCE(MAX(generation),0)+1 FROM task_handoff WHERE run_id=?1 AND task_id=?2",
            params![run_id, task_id],
            |row| row.get(0),
        )?;
        let handoff_root = paths::handoff_dir();
        let handoff_root = std::fs::canonicalize(&handoff_root).with_context(|| {
            format!(
                "no se encuentra el directorio de traspasos: {}",
                handoff_root.display()
            )
        })?;
        let checkpoint = std::fs::canonicalize(checkpoint_path).with_context(|| {
            format!(
                "no se encuentra el checkpoint: {}",
                checkpoint_path.display()
            )
        })?;
        anyhow::ensure!(
            checkpoint.starts_with(&handoff_root)
                && checkpoint
                    .file_name()
                    .is_some_and(|name| name == "checkpoint.json"),
            "el checkpoint debe ser checkpoint.json dentro del directorio privado de traspasos"
        );
        let checkpoint_path = checkpoint.to_string_lossy().into_owned();
        tx.execute(
            "INSERT INTO task_handoff(id,run_id,task_id,source_member,destination_member,
             source_session_id,checkpoint_path,generation,idempotency_key,status,created_ms,updated_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'awaiting_confirmation',?10,?10)",
            params![transfer_id, run_id, task_id, source_member, destination_member,
                source_session_id, checkpoint_path, generation, idempotency_key, now],
        )?;
        let set_name: String =
            tx.query_row("SELECT name FROM set_run WHERE id=?1", [run_id], |row| {
                row.get(0)
            })?;
        tx.commit()?;
        Ok(PreparedTaskHandoff {
            transfer_id,
            identity: Identity {
                run_id: run_id.clone(),
                member_id: destination_member,
                token,
            },
            checkpoint_path: PathBuf::from(checkpoint_path),
            source_session_id: source_session_id.to_string(),
            source_member_id: source_member.clone(),
            task_id: task_id.to_string(),
            destination,
            set_name,
            task_title,
            task_instructions,
            status: "awaiting_confirmation".into(),
        })
    }

    /// Devuelve reservas que el supervisor debe reanudar después de reiniciar.
    pub fn pending_task_handoffs() -> anyhow::Result<Vec<PreparedTaskHandoff>> {
        let store = Self::open()?;
        let mut stmt = store.conn.prepare(
            "SELECT h.id,h.run_id,h.destination_member,m.token,m.harness,h.checkpoint_path,
                    h.source_session_id,h.source_member,h.task_id,r.name,t.title,t.instructions,h.status
             FROM task_handoff h
             JOIN set_member m ON m.id=h.destination_member
             JOIN set_run r ON r.id=h.run_id
             JOIN task t ON t.id=h.task_id
             WHERE h.status='awaiting_confirmation' AND r.status='active'
             ORDER BY h.created_ms,h.id",
        )?;
        stmt.query_map([], |row| {
            let harness_id: String = row.get(4)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                harness_id,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
                row.get::<_, String>(12)?,
            ))
        })?
        .map(|row| {
            let (
                transfer_id,
                run_id,
                member_id,
                token,
                harness_id,
                checkpoint_path,
                source_session_id,
                source_member_id,
                task_id,
                set_name,
                task_title,
                task_instructions,
                status,
            ) = row?;
            let destination = Harness::parse(&harness_id)
                .ok_or_else(|| anyhow::anyhow!("arnés receptor no reconocido: {harness_id}"))?;
            Ok(PreparedTaskHandoff {
                transfer_id,
                identity: Identity {
                    run_id,
                    member_id,
                    token,
                },
                checkpoint_path: PathBuf::from(checkpoint_path),
                source_session_id,
                source_member_id,
                task_id,
                destination,
                set_name,
                task_title,
                task_instructions,
                status,
            })
        })
        .collect()
    }

    /// Indica si el miembro receptor ya produjo algún evento de proceso.
    /// Handoff usa el resultado para no repetir un lanzamiento cuyo resultado
    /// quedó ambiguo al caer claunch.
    pub fn member_has_observed_processes(run_id: &str, member_id: &str) -> anyhow::Result<bool> {
        let store = Self::open()?;
        store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_event
                 WHERE run_id=?1 AND member_id=?2)",
                params![run_id, member_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Libera una reserva si el lanzamiento de la sesión receptora falla.
    pub fn cancel_task_handoff(transfer_id: &str) -> anyhow::Result<()> {
        let mut store = Self::open()?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let members: Option<(String, String)> = tx
            .query_row(
                "SELECT destination_member,source_member FROM task_handoff
                 WHERE id=?1 AND status='awaiting_confirmation'",
                [transfer_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((destination_member, source_member)) = members {
            tx.execute(
                "UPDATE task_handoff SET status='cancelled',updated_ms=?1
                 WHERE id=?2 AND status='awaiting_confirmation'",
                params![crate::util::now_ms(), transfer_id],
            )?;
            tx.execute(
                "UPDATE member_activity SET state='idle',updated_ms=?1 WHERE member_id=?2",
                params![crate::util::now_ms(), destination_member],
            )?;
            tx.execute(
                "UPDATE member_activity SET state='idle',updated_ms=?1 WHERE member_id=?2",
                params![crate::util::now_ms(), source_member],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn member(&self, token: &str) -> anyhow::Result<Member> {
        self.conn
            .query_row(
                "SELECT m.run_id,m.id,m.name,m.harness,m.repo,m.session_id,m.role,m.token
                 FROM set_member m JOIN set_run r ON r.id=m.run_id
                 WHERE m.token=?1 AND r.status='active'",
                [token],
                |r| {
                    Ok(Member {
                        run_id: r.get(0)?,
                        id: r.get(1)?,
                        token: r.get(7)?,
                        name: r.get(2)?,
                        harness: r.get(3)?,
                        repo: r.get(4)?,
                        session_id: r.get(5)?,
                        role: r.get(6)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("esta sesión no tiene una identidad de set válida"))
    }

    pub fn tool(&mut self, name: &str, args: &Value, token: &str) -> anyhow::Result<Value> {
        let member = self.member(token)?;
        if member.harness == "pi" {
            bail!("la coordinación automática de claunch aún no está habilitada para Pi");
        }
        if name != "coordination_turn_finished" {
            self.set_activity(&member.id, "busy")?;
        }
        match name {
            "coordination_context" => self.context(&member),
            "coordination_skills_list" => self.skills_list(&member),
            "coordination_skill_read" => self.skill_read(&member, args),
            "coordination_messages_read" => self.messages_read(&member, args),
            "coordination_message_retry" => self.message_retry(&member, args),
            "coordination_runtime_events_read" => self.runtime_events_read(&member, args),
            "coordination_execution_log_read" => self.execution_log_read(&member, args),
            "coordination_command_executions_list" => self.command_executions_list(&member, args),
            "coordination_command_execution_read" => self.command_execution_read(&member, args),
            "coordination_message_send" => self.message_send(&member, args),
            "coordination_tasks_list" => self.tasks_list(&member),
            "coordination_task_create" => self.task_create(&member, args),
            "coordination_task_update" => self.task_update(&member, args),
            "coordination_task_handoff_confirm" => self.task_handoff_confirm(&member, args),
            "coordination_proposal_create" => self.proposal_create(&member, args),
            "coordination_set_propose" => self.set_propose(&member, args),
            "coordination_proposals_list" => self.proposals_list(&member),
            "coordination_sets_list" => self.sets_list(&member),
            "coordination_cross_set_send" => self.cross_set_send(&member, args),
            "coordination_cross_set_inbox" => self.cross_set_inbox(&member),
            "coordination_cross_set_wait" => self.cross_set_wait(&member, args),
            "coordination_cross_set_reply" => self.cross_set_reply(&member, args),
            "coordination_turn_finished" => self.turn_finished(&member),
            "coordination_branches_list" => self.branches_list(&member, args),
            "coordination_delegate" => self.delegate(&member, args),
            _ => bail!("herramienta de coordinación desconocida"),
        }
    }

    fn set_activity(&self, member_id: &str, state: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO member_activity(member_id,state,updated_ms) VALUES (?1,?2,?3)
             ON CONFLICT(member_id) DO UPDATE SET state=excluded.state,updated_ms=excluded.updated_ms",
            params![member_id,state,crate::util::now_ms()],
        )?;
        Ok(())
    }

    fn skills_list(&self, member: &Member) -> anyhow::Result<Value> {
        let harness = Harness::parse(&member.harness)
            .ok_or_else(|| anyhow::anyhow!("arnés del miembro no reconocido"))?;
        let skills =
            crate::data::context_estimate::list_skills(harness, std::path::Path::new(&member.repo));
        Ok(json!({"skills":skills,"limit":500,"content_read_limit_bytes":48*1024}))
    }

    fn skill_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let id = required_text(args, "skill_id", 1024)?;
        let harness = Harness::parse(&member.harness)
            .ok_or_else(|| anyhow::anyhow!("arnés del miembro no reconocido"))?;
        let (content, truncated) = crate::data::context_estimate::read_skill(
            harness,
            std::path::Path::new(&member.repo),
            &id,
        )?;
        Ok(json!({"skill_id":id,"content":content,"truncated":truncated}))
    }

    fn run_name(&self, run_id: &str) -> anyhow::Result<String> {
        self.conn
            .query_row("SELECT name FROM set_run WHERE id=?1", [run_id], |r| {
                r.get(0)
            })
            .map_err(Into::into)
    }

    fn launch_child(
        &mut self,
        parent: &Member,
        harness: Harness,
        repo_name: &str,
        cwd: &std::path::Path,
        branch: &str,
        prompt: &str,
        delegation: Option<(&str, &str)>,
        subagent: bool,
    ) -> anyhow::Result<Value> {
        if !cwd.is_dir() {
            bail!("el directorio destino ya no existe");
        }
        let child_id = if subagent {
            uuid::Uuid::new_v4().to_string()
        } else {
            parent.id.clone()
        };
        let token = if subagent {
            uuid::Uuid::new_v4().to_string()
        } else {
            parent.token.clone()
        };
        let ordinal: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(ordinal),-1)+1 FROM set_member WHERE run_id=?1",
            [&parent.run_id],
            |r| r.get(0),
        )?;
        let set_name = self.run_name(&parent.run_id)?;
        let child_name = if subagent {
            format!(
                "{} · Subagentes · {} · {}",
                set_name,
                harness.tag(),
                repo_name
            )
        } else {
            format!("{} · {}", set_name, parent.name)
        };
        let cfg = crate::config::Config::load().0;
        let env = crate::launch::Env::resolve(&cfg)?;
        env.command(harness)?;
        let opts = crate::config::LaunchOptions {
            name: Some(format!("{} · {}", harness.tag(), repo_name)),
            // Un subagente trabaja en segundo plano en su propia rama: sin
            // aprobación automática se quedaría esperando un aviso que nadie ve.
            permission_mode: subagent
                .then(|| harness.background_permission().map(String::from))
                .flatten(),
            ..Default::default()
        };
        let mode = if subagent {
            crate::launch::Mode::New
        } else if let Some(session_id) = parent.session_id.as_deref() {
            crate::launch::Mode::Resume(session_id.to_string())
        } else {
            crate::launch::Mode::New
        };
        let (mut args, session_id) = harness.args(&mode, &opts, None);
        let token_prompt = uuid::Uuid::new_v4().simple().to_string();
        let dir = paths::handoff_dir()
            .join("coordination")
            .join(&token_prompt);
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let file = dir.join("task.md");
        crate::util::write_private(&file, b"")?;
        let fp = crate::handoff::FirstPrompt {
            text: prompt.to_string(),
            dir: dir.clone(),
            file,
            token: token_prompt,
            from: (
                Harness::parse(&parent.harness).unwrap_or(Harness::Claude),
                parent.id.clone(),
            ),
            template: crate::handoff::template::Template::PathOnly,
            coordination: None,
            set_name: None,
        };
        args.extend(crate::handoff::launch::prompt_args(harness, &opts, &fp));
        let item = crate::launch::LaunchItem {
            cwd: harness.launch_cwd(cwd),
            harness,
            args,
            title: child_name.clone(),
            // Conserva la identidad original para que el mapa del set incluya
            // al subagente; la etiqueta visible de tmux se deriva de `title`.
            set_name: Some(set_name.clone()),
            label: repo_name.to_string(),
            shell: cfg.general.default_shell,
            tab_color: None,
            fixed_title: false,
            session_id,
            first_prompt: true,
            coordination: Some(Identity {
                run_id: parent.run_id.clone(),
                member_id: child_id.clone(),
                token: token.clone(),
            }),
        };
        let tx = self.conn.transaction()?;
        if subagent {
            tx.execute("INSERT INTO set_member(id,run_id,token,name,harness,repo,role,ordinal) VALUES (?1,?2,?3,?4,?5,?6,'subagent',?7)",params![child_id,parent.run_id,token,child_name,harness.id(),cwd.to_string_lossy(),ordinal])?;
            tx.execute("INSERT INTO member_link(parent_member,child_member,kind,created_ms) VALUES (?1,?2,?3,?4)",params![parent.id,child_id,if delegation.is_some(){"delegation"}else{"notification"},crate::util::now_ms()])?;
        }
        if subagent && let Some((authorization, idem)) = delegation {
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute("INSERT INTO delegation(id,run_id,parent_member,child_member,branch,instructions,idem_key,created_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",params![id,parent.run_id,parent.id,child_id,branch,format!("authorization: {authorization}\n\n{prompt}"),idem,crate::util::now_ms()])?;
        }
        tx.commit()?;
        if let Err(error) = env.launch(&[item], crate::launch::Placement::Background) {
            if subagent {
                self.conn
                    .execute("DELETE FROM set_member WHERE id=?1", [&child_id])?;
            }
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        self.set_activity(&child_id, "busy")?;
        Ok(
            json!({"launched":true,"member_id":child_id,"harness":harness.id(),"repo":cwd,"branch":branch,"parent_member_id":parent.id}),
        )
    }

    fn dispatch_pending_for_member(&mut self, member: &Member) -> anyhow::Result<usize> {
        let mut stmt=self.conn.prepare("SELECT id,from_run,from_member,body,reply_to,delivery_mode FROM routed_message WHERE to_run=?1 AND to_member=?2 AND status='pending' ORDER BY created_ms")?;
        let rows = stmt.query_map(params![member.run_id, member.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let queued = rows.collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let principal_session_live = queued.iter().any(|row| row.5 == "principal")
            && self.member_has_live_session(member)?;
        let mut launched = 0;
        for (id, from_run, from_member, body, reply_to, delivery_mode) in queued {
            if delivery_mode == "principal" && principal_session_live {
                // No se puede inyectar un mensaje dentro de un turno externo.
                // Déjalo en el buzón del miembro; solo el modo explícito
                // `subagent` debe abrir otra conversación automáticamente.
                continue;
            }
            let (source_set,source_name):(String,String)=self.conn.query_row("SELECT r.name,m.name FROM set_run r JOIN set_member m ON m.run_id=r.id WHERE r.id=?1 AND m.id=?2",params![from_run,from_member],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let harness = Harness::parse(&member.harness)
                .ok_or_else(|| anyhow::anyhow!("arnés destino desconocido"))?;
            if harness == Harness::Pi {
                continue;
            }
            let claimed = self.conn.execute(
                "UPDATE routed_message SET status='launching',delivery_error=NULL WHERE id=?1 AND status='pending'",
                [&id],
            )?;
            if claimed == 0 {
                continue;
            }
            let cwd = std::path::PathBuf::from(&member.repo);
            let branch = crate::git::current_branch(&cwd).unwrap_or_default();
            let prompt = if let Some(request_id) = reply_to {
                format!(
                    "Hay una respuesta a tu consulta entre sets.\nrequest_id: {request_id}\nRespuesta de {source_name} ({source_set}):\n{body}\n\nInforma al agente principal con coordination_message_send. No cambies archivos por esta notificación."
                )
            } else if from_run == member.run_id {
                format!(
                    "Mensaje de coordinación de {source_name} del set {source_set}.\nnotification_id: {id}\n\n{body}\n\nAtiende el mensaje en este turno. Para responder usa coordination_message_send con to_member_id={from_member} y reply_to={id}; espera delivery_status=answered en coordination_messages_read si necesitas confirmar recepción. No cambies archivos salvo que el mensaje pida expresamente implementar trabajo."
                )
            } else {
                format!(
                    "Consulta recibida de {source_name} del set {source_set}.\nrequest_id: {id}\n\n{body}\n\nResponde desde tu conocimiento del proyecto, sin consultar historiales privados. Devuelve una respuesta breve y concreta mediante coordination_cross_set_reply con request_id={id}. No cambies archivos: esto es una consulta, salvo que el mensaje pida expresamente trabajo."
                )
            };
            let subagent = delivery_mode == "subagent";
            match self.launch_child(
                member,
                harness,
                &member.name,
                &cwd,
                &branch,
                &prompt,
                None,
                subagent,
            ) {
                Ok(child) => {
                    let child_id = child["member_id"].as_str().unwrap_or_default();
                    self.conn.execute(
                        "UPDATE routed_message SET status='delivered',to_member=?1,delivery_error=NULL WHERE id=?2",
                        params![child_id, id],
                    )?;
                    launched += 1;
                }
                Err(e) => {
                    let error = format!("{e:#}");
                    self.conn.execute(
                        "UPDATE routed_message SET status='pending',delivery_error=?1 WHERE id=?2",
                        params![error, id],
                    )?;
                    crate::warn_log!("coordination: no se pudo activar la consulta {id}: {e:#}");
                }
            }
        }
        Ok(launched)
    }

    fn turn_finished(&mut self, member: &Member) -> anyhow::Result<Value> {
        self.set_activity(&member.id, "idle")?;
        let delivered = self.dispatch_pending_for_member(member)?;
        // El aviso se escribe cuando el prompt esté en reposo; lo reintenta el
        // supervisor, así que un fallo aquí solo se registra.
        if let Err(error) = self.wake_member(member) {
            crate::warn_log!("coordination: no se pudo avisar a {}: {error:#}", member.id);
        }
        Ok(
            json!({"state":"idle","launched":delivered,"note":"las notificaciones explícitas `subagent` se abren como sub sesiones; las dirigidas a un principal con una sesión viva quedan en su buzón para su siguiente turno"}),
        )
    }

    fn member_has_live_session(&self, member: &Member) -> anyhow::Result<bool> {
        let sessions = self.member_session_ids(member)?;
        if crate::data::live::scan_markers(&crate::data::live::markers_dir())
            .iter()
            .any(|marker| {
                marker
                    .session_id
                    .as_ref()
                    .is_some_and(|id| sessions.contains(id))
            })
        {
            return Ok(true);
        }
        let harness = Harness::parse(&member.harness)
            .ok_or_else(|| anyhow::anyhow!("arnés del miembro desconocido"))?;
        if crate::data::active_harness_in_repo(harness, Path::new(&member.repo)) {
            return Ok(true);
        }
        if harness == Harness::Claude {
            let home = crate::config::Config::load()
                .0
                .harness_home(Harness::Claude);
            let repo = Path::new(&member.repo);
            return Ok(crate::data::live::scan(&home).values().any(|session| {
                sessions.contains(&session.session_id)
                    || paths::key(Path::new(&session.cwd)) == paths::key(repo)
            }));
        }
        Ok(false)
    }

    fn branches_list(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let repo_member = required_text(args, "repo_member_id", 80)?;
        let repo: String = self
            .conn
            .query_row(
                "SELECT repo FROM set_member WHERE id=?1 AND run_id=?2",
                params![repo_member, member.run_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("repo fuera del set actual"))?;
        let branches = crate::git::local_branches(std::path::Path::new(&repo))?;
        let current = crate::git::current_branch(std::path::Path::new(&repo));
        Ok(
            json!({"repo_member_id":repo_member,"repo":repo,"current_branch":current,"branches":branches}),
        )
    }

    fn delegate(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let authorization = required_text(args, "user_authorization", 500)?;
        if authorization.trim().len() < 12 {
            bail!(
                "describe brevemente la instrucción explícita del usuario que autorizó esta delegación"
            );
        }
        let harness_name = required_text(args, "harness", 40)?;
        let harness =
            Harness::parse(&harness_name).ok_or_else(|| anyhow::anyhow!("arnés desconocido"))?;
        if harness == Harness::Pi {
            bail!("Pi está excluido de la delegación automática");
        }
        let repo_member = required_text(args, "repo_member_id", 80)?;
        let branch = required_text(args, "branch", 300)?;
        let instructions = required_text(args, "instructions", MAX_TASK)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        if let Some(child_id) = self.conn.query_row("SELECT child_member FROM delegation WHERE run_id=?1 AND parent_member=?2 AND idem_key=?3",params![member.run_id,member.id,idem],|r|r.get::<_,String>(0)).optional()? {
            return Ok(json!({"launched":true,"existing":true,"member_id":child_id,"idempotency_key":idem}));
        }
        let (repo, name): (String, String) = self
            .conn
            .query_row(
                "SELECT repo,name FROM set_member WHERE id=?1 AND run_id=?2",
                params![repo_member, member.run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("el repo debe pertenecer a un miembro de este set"))?;
        if !crate::git::local_branches(std::path::Path::new(&repo))?
            .iter()
            .any(|b| b == &branch)
        {
            bail!("rama local no disponible en ese repo; lista las ramas antes de delegar")
        }
        let wt = crate::git::ensure_branch_worktree(std::path::Path::new(&repo), &branch)?;
        let prompt = format!(
            "Tarea delegada explícitamente por el usuario a {harness_name} desde {}.\nSet: {}. Agente solicitante: {} (member_id {}).\nRepo autorizado: {}\nRama seleccionada: {}\n\nInstrucciones:\n{}\n\nTrabaja solo en este repositorio/rama. Al terminar informa al solicitante mediante coordination_message_send dirigido a su member_id, con decisiones, archivos cambiados y verificaciones. No expandas el alcance ni cambies a otros repositorios.",
            member.harness,
            self.run_name(&member.run_id)?,
            member.name,
            member.id,
            wt.display(),
            branch,
            instructions
        );
        let prompt = format!("Agente padre member_id: {}\n{}", member.id, prompt);
        self.launch_child(
            member,
            harness,
            &name,
            &wt,
            &branch,
            &prompt,
            Some((&authorization, &idem)),
            true,
        )
    }

    fn context(&self, member: &Member) -> anyhow::Result<Value> {
        let members = self.members(member)?;
        let subagents = self.subagents(member)?;
        let tasks = self.tasks(member)?;
        let mut session_stmt = self.conn.prepare(
            "SELECT session_id FROM member_session
             WHERE run_id=?1 AND member_id=?2 ORDER BY linked_ms,session_id",
        )?;
        let sessions = session_stmt
            .query_map(params![member.run_id, member.id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let parent:Option<String>=self.conn.query_row("SELECT parent_member FROM member_link WHERE child_member=?1 ORDER BY created_ms LIMIT 1",[&member.id],|r|r.get(0)).optional()?;
        Ok(json!({
            "run_id": member.run_id,
            "member_id": member.id,
            "parent_member_id": parent,
            "member": {"name":member.name,"harness":member.harness,"repo":member.repo,"session_id":member.session_id,"session_ids":sessions,"role":member.role},
            "members": members,
            "subagents": subagents,
            "tasks": tasks,
            "instructions": "Coordina con los miembros de este set. Las sesiones auxiliares aparecen en subagents y no son miembros principales; en tmux corren en segundo plano. coordination_message_send usa delivery=principal por defecto: conserva el mensaje en el buzón del miembro, no crea otra sesión y se lee en el siguiente turno; si el miembro no tiene conversación, claunch puede iniciar su principal. Usa delivery=subagent solo cuando quieras abrir explícitamente una sub sesión auxiliar. coordination_message_retry permite elegir ese modo para una entrega pendiente o fallida. coordination_cross_set_send también acepta delivery=principal o delivery=subagent. La entrega pendiente no significa que el agente haya respondido; lee coordination_messages_read y comprueba delivery_error/pending_reason. Si una tarea tiene pending_handoff_id, no la edites ni actualices: el receptor debe leer su checkpoint y confirmarla con coordination_task_handoff_confirm. Si el destinatario está en reposo, claunch escribe un aviso fijo en su prompt (response_status=notified_no_reply_yet; solo indica que el aviso se escribió, no que lo leyera). Al terminar tu turno llama coordination_turn_finished para liberar la cola. Para delegar implementación, lista ramas con coordination_branches_list y usa coordination_delegate solo cuando el usuario haya pedido explícitamente que uses ese arnés. Comparte solo el contexto escrito para coordinación, nunca historiales privados."
        }))
    }

    fn sets_list(&self, member: &Member) -> anyhow::Result<Value> {
        let mut stmt = self.conn.prepare(
            "SELECT r.id,r.name,sum(CASE WHEN m.role!='subagent' THEN 1 ELSE 0 END),sum(CASE WHEN m.role='lead' THEN 1 ELSE 0 END)
             FROM set_run r JOIN set_member m ON m.run_id=r.id
             WHERE r.status='active' AND r.id<>?1 GROUP BY r.id,r.name ORDER BY r.name,r.created_ms DESC",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            let run_id: String = r.get(0)?;
            let set_name: String = r.get(1)?;
            let members: i64 = r.get(2)?;
            let leads: i64 = r.get(3)?;
            Ok(json!({"run_id":run_id,"set_name":set_name,"members":members,"leads":leads}))
        })?;
        Ok(json!({"sets":rows.collect::<Result<Vec<_>,_>>()?}))
    }

    fn cross_set_send(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let target_run = required_text(args, "target_run_id", 80)?;
        let body = required_text(args, "message", MAX_MESSAGE)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let delivery_mode = args
            .get("delivery")
            .and_then(Value::as_str)
            .unwrap_or("principal");
        if !["principal", "subagent"].contains(&delivery_mode) {
            bail!("delivery debe ser principal o subagent");
        }
        if target_run == member.run_id {
            bail!("usa el buzón normal para comunicarte dentro del mismo set");
        }
        let recipient: String = self.conn.query_row(
            "SELECT id FROM set_member WHERE run_id=?1 AND role='lead' ORDER BY ordinal LIMIT 1", [&target_run], |r| r.get(0)
        ).optional()?.ok_or_else(|| anyhow::anyhow!("el set destino no existe o no tiene principal activo"))?;
        let active: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_run WHERE id=?1 AND status='active')",
            [&target_run],
            |r| r.get(0),
        )?;
        if !active {
            bail!("el set destino ya no está activo");
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,idempotency_key,body,status,created_ms,delivery_mode) VALUES (?1,?2,?3,?4,?5,?6,?7,'pending',?8,?9)",
            params![uuid::Uuid::new_v4().to_string(),member.run_id,member.id,target_run,recipient,idem,body,crate::util::now_ms(),delivery_mode],
        )?;
        let (id, stored_mode): (String, String) = self.conn.query_row("SELECT id,delivery_mode FROM routed_message WHERE from_run=?1 AND from_member=?2 AND idempotency_key=?3",params![member.run_id,member.id,idem],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let target = self.member_by_id(&target_run, &recipient)?;
        let state = self.activity_state(&recipient)?;
        let launched = if state == "idle" {
            self.dispatch_pending_for_member(&target)?
        } else {
            0
        };
        Ok(json!({
            "request_id":id,
            "status":if launched>0{"dispatched"}else{"pending"},
            "delivery_mode":stored_mode,
            "delivery":if launched>0{"launched_as_requested"}else if stored_mode=="principal" {"queued_for_principal_turn"} else {"queued_until_target_turn_finishes"},
            "target_state":state
        }))
    }

    fn member_by_id(&self, run_id: &str, id: &str) -> anyhow::Result<Member> {
        self.conn
            .query_row(
                "SELECT run_id,id,name,harness,repo,session_id,role,token FROM set_member WHERE run_id=?1 AND id=?2",
                params![run_id, id],
                |r| {
                    Ok(Member {
                        run_id: r.get(0)?,
                        id: r.get(1)?,
                        token: r.get(7)?,
                        name: r.get(2)?,
                        harness: r.get(3)?,
                        repo: r.get(4)?,
                        session_id: r.get(5)?,
                        role: r.get(6)?,
                    })
                },
            )
            .map_err(Into::into)
    }

    fn activity_state(&self, id: &str) -> anyhow::Result<String> {
        let state: String = self
            .conn
            .query_row(
                "SELECT state FROM member_activity WHERE member_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map(|s| s.unwrap_or_else(|| "idle".into()))?;
        if state == "busy"
            && !crate::data::live::scan_markers(&crate::data::live::markers_dir())
                .iter()
                .any(|marker| marker.coordination_member_id.as_deref() == Some(id))
        {
            self.set_activity(id, "idle")?;
            return Ok("idle".into());
        }
        Ok(state)
    }

    fn cross_set_inbox(&self, member: &Member) -> anyhow::Result<Value> {
        let mut stmt=self.conn.prepare("SELECT q.id,r.name,m.name,q.from_member,q.body,q.created_ms FROM routed_message q JOIN set_run r ON r.id=q.from_run JOIN set_member m ON m.id=q.from_member WHERE q.to_run=?1 AND q.to_member=?2 AND q.status IN ('pending','delivered') AND q.reply_to IS NULL ORDER BY q.created_ms")?;
        let rows=stmt.query_map(params![member.run_id,member.id],|r|Ok(json!({"request_id":r.get::<_,String>(0)?,"from_set":r.get::<_,String>(1)?,"from_member":r.get::<_,String>(2)?,"from_member_id":r.get::<_,String>(3)?,"message":r.get::<_,String>(4)?,"created_ms":r.get::<_,i64>(5)?})))?;
        let requests = rows.collect::<Result<Vec<_>, _>>()?;
        let mut stmt=self.conn.prepare("SELECT q.id,r.name,m.name,q.reply_to,q.body,q.created_ms FROM routed_message q JOIN set_run r ON r.id=q.from_run JOIN set_member m ON m.id=q.from_member WHERE q.to_run=?1 AND q.to_member=?2 AND q.reply_to IS NOT NULL ORDER BY q.created_ms DESC")?;
        let replies=stmt.query_map(params![member.run_id,member.id],|r|Ok(json!({"reply_id":r.get::<_,String>(0)?,"from_set":r.get::<_,String>(1)?,"from_member":r.get::<_,String>(2)?,"request_id":r.get::<_,String>(3)?,"message":r.get::<_,String>(4)?,"created_ms":r.get::<_,i64>(5)?})))?.collect::<Result<Vec<_>,_>>()?;
        Ok(json!({"requests":requests,"replies":replies}))
    }

    fn cross_set_wait(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let request_id = required_text(args, "request_id", 80)?;
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(30_000)
            .clamp(1_000, 120_000);
        let request_exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM routed_message
             WHERE id=?1 AND from_run=?2 AND from_member=?3 AND reply_to IS NULL)",
            params![request_id, member.run_id, member.id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(request_exists, "la consulta no pertenece a este miembro");

        let started = std::time::Instant::now();
        loop {
            let reply = self
                .conn
                .query_row(
                    "SELECT response.body,source.name,run.name
                     FROM routed_message response
                     JOIN set_member source ON source.run_id=response.from_run
                       AND source.id=response.from_member
                     JOIN set_run run ON run.id=response.from_run
                     WHERE response.reply_to=?1 AND response.to_run=?2
                       AND response.to_member=?3
                     ORDER BY response.created_ms DESC LIMIT 1",
                    params![request_id, member.run_id, member.id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((message, from_member, from_set)) = reply {
                return Ok(json!({
                    "status":"answered",
                    "request_id":request_id,
                    "from_set":from_set,
                    "from_member":from_member,
                    "message":message
                }));
            }
            if started.elapsed() >= Duration::from_millis(timeout_ms) {
                return Ok(json!({
                    "status":"pending",
                    "request_id":request_id,
                    "timeout_ms":timeout_ms,
                    "note":"No llegó respuesta dentro del tiempo de espera. La consulta sigue en la bandeja; vuelve a consultar coordination_cross_set_inbox o espera otro turno."
                }));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn cross_set_reply(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let request = required_text(args, "request_id", 80)?;
        let body = required_text(args, "message", MAX_MESSAGE)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let (from_run, from_member, request_status): (String, String, String) = self
            .conn
            .query_row(
                "SELECT from_run,from_member,status FROM routed_message
                 WHERE id=?1 AND to_run=?2 AND to_member=?3 AND reply_to IS NULL",
                params![request, member.run_id, member.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("consulta no encontrada o fuera de tu buzón"))?;
        if request_status == "answered" {
            let replay: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM routed_message
                 WHERE reply_to=?1 AND from_run=?2 AND from_member=?3 AND idempotency_key=?4)",
                params![request, member.run_id, member.id, idem],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                replay,
                "la consulta ya fue respondida con otra clave idempotente"
            );
        } else {
            anyhow::ensure!(
                matches!(request_status.as_str(), "pending" | "delivered"),
                "la consulta no está disponible para responder: {request_status}"
            );
        }
        let generated_reply_id = uuid::Uuid::new_v4().to_string();
        self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,reply_to,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'pending',?9)",params![generated_reply_id,member.run_id,member.id,from_run,from_member,request,idem,body,crate::util::now_ms()])?;
        let (reply_id, stored_body): (String, String) = self.conn.query_row(
            "SELECT id,body FROM routed_message WHERE from_run=?1 AND from_member=?2 AND idempotency_key=?3",
            params![member.run_id, member.id, idem],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        anyhow::ensure!(
            stored_body == body,
            "idempotency_key ya se usó con otra respuesta"
        );
        self.conn.execute(
            "UPDATE routed_message SET status='answered' WHERE id=?1",
            [&request],
        )?;
        let target = self.member_by_id(&from_run, &from_member)?;
        let state = self.activity_state(&from_member)?;
        let launched = if state == "idle" {
            self.dispatch_pending_for_member(&target)?
        } else {
            0
        };
        let (delivery_status, delivery_error, delivery_mode): (String, Option<String>, String) =
            self.conn.query_row(
                "SELECT status,delivery_error,delivery_mode FROM routed_message WHERE id=?1",
                [&reply_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
        let delivery_state = match delivery_status.as_str() {
            "delivered" | "launching" | "answered" => "dispatched",
            "failed" => "failed",
            _ => "pending",
        };
        let reason = if delivery_state == "dispatched" {
            None
        } else if state == "busy" {
            Some("la respuesta está guardada; el principal solicitante está ocupado")
        } else if state == "waiting" {
            Some("la respuesta está guardada en el buzón del principal solicitante")
        } else {
            Some(
                "la respuesta está guardada, pero la notificación no se inició; consulta delivery_error",
            )
        };
        Ok(json!({
            "request_id":request,
            "reply_id":reply_id,
            "request_status":"answered",
            "delivery":{
                "state":delivery_state,
                "delivery_mode":delivery_mode,
                "target_state":state,
                "launched_count":launched,
                "reason":reason,
                "delivery_error":delivery_error
            }
        }))
    }

    fn members(&self, member: &Member) -> anyhow::Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,name,harness,repo,session_id,role FROM set_member WHERE run_id=?1 AND role!='subagent' ORDER BY ordinal",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            Ok(json!({"member_id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"harness":r.get::<_,String>(2)?,"repo":r.get::<_,String>(3)?,"session_id":r.get::<_,Option<String>>(4)?,"role":r.get::<_,String>(5)?}))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn subagents(&self, member: &Member) -> anyhow::Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id,m.name,m.harness,m.repo,m.session_id,m.role,l.parent_member
             FROM set_member m LEFT JOIN member_link l ON l.child_member=m.id
             WHERE m.run_id=?1 AND m.role='subagent' ORDER BY m.ordinal",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            Ok(json!({"member_id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"harness":r.get::<_,String>(2)?,"repo":r.get::<_,String>(3)?,"session_id":r.get::<_,Option<String>>(4)?,"role":r.get::<_,String>(5)?,"parent_member_id":r.get::<_,Option<String>>(6)?}))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn tasks(&self, member: &Member) -> anyhow::Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id,t.title,t.instructions,t.status,t.assignee_id,m.name,t.created_by,t.created_ms,t.updated_ms
                    ,(SELECT h.id FROM task_handoff h WHERE h.task_id=t.id
                       AND h.status='awaiting_confirmation' ORDER BY h.created_ms DESC LIMIT 1)
             FROM task t JOIN set_member m ON m.id=t.assignee_id WHERE t.run_id=?1
             ORDER BY t.created_ms,t.id",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            Ok(json!({"task_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"instructions":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?,"assignee_id":r.get::<_,String>(4)?,"assignee":r.get::<_,String>(5)?,"created_by":r.get::<_,String>(6)?,"created_ms":r.get::<_,i64>(7)?,"updated_ms":r.get::<_,i64>(8)?,"pending_handoff_id":r.get::<_,Option<String>>(9)?}))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn messages_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        reconcile_failed_message_deliveries(&self.conn)?;
        let after = args
            .get("after_id")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT m.id,m.sender_id,m.recipient_id,m.kind,m.body,m.created_ms,
                    q.id,q.status,q.delivery_error,
                    (SELECT response.body FROM routed_message response
                     WHERE response.reply_to=q.id ORDER BY response.created_ms DESC LIMIT 1),
                    activity.state,q.delivery_mode,q.notified_ms,q.wake_status
             FROM message m
             LEFT JOIN routed_message q ON q.from_run=m.run_id AND q.from_member=m.sender_id
               AND q.idempotency_key='message:'||m.idempotency_key
             LEFT JOIN member_activity activity ON activity.member_id=q.to_member
             WHERE m.run_id=?1 AND m.id>?2
               AND (m.recipient_id IS NULL OR m.recipient_id=?3 OR m.sender_id=?3)
             ORDER BY m.id LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![member.run_id, after, member.id, limit], |r| {
            let status: Option<String> = r.get(7)?;
            let delivery_error: Option<String> = r.get(8)?;
            let target_state: Option<String> = r.get(10)?;
            let delivery_mode: Option<String> = r.get(11)?;
            let notified_ms: Option<i64> = r.get(12)?;
            let wake_status: Option<String> = r.get(13)?;
            let response_status = match status.as_deref() {
                None => "broadcast",
                Some("pending") if delivery_error.is_some() => "launch_error",
                Some("pending") if notified_ms.is_some() => "notified_no_reply_yet",
                Some("pending") => "queued",
                Some("launching") => "launching",
                Some("delivered") => "delivered_no_reply_yet",
                Some("answered") => "answered",
                Some("failed") => "failed",
                Some(other) => other,
            };
            let pending_reason = if status.as_deref() == Some("pending") && notified_ms.is_some() {
                Some("claunch escribió un aviso en el prompt del destinatario; no implica que lo haya leído o respondido")
            } else if status.as_deref() == Some("pending")
                && target_state.as_deref() == Some("busy")
            {
                Some("el miembro sigue ocupado; claunch lo despachará al detectar reposo o al recibir coordination_turn_finished")
            } else if status.as_deref() == Some("pending")
                && target_state.as_deref() == Some("waiting")
            {
                Some("el miembro espera entrada; claunch conserva el mensaje hasta detectar reposo")
            } else if status.as_deref() == Some("pending") && delivery_error.is_none() {
                Some(if delivery_mode.as_deref() == Some("principal") {
                    "delivery=principal no inicia un subagente; el mensaje queda en el buzón para el siguiente turno. Usa coordination_message_retry con delivery=subagent para abrir una sub sesión"
                } else {
                    "la entrega aún no se ha iniciado"
                })
            } else if status.as_deref() == Some("pending") {
                Some("el último intento de entrega falló; consulta delivery_error antes de reintentar")
            } else {
                None
            };
            Ok(json!({
                "id":r.get::<_,i64>(0)?,
                "sender_id":r.get::<_,String>(1)?,
                "recipient_id":r.get::<_,Option<String>>(2)?,
                "kind":r.get::<_,String>(3)?,
                "message":r.get::<_,String>(4)?,
                "created_ms":r.get::<_,i64>(5)?,
                "notification_id":r.get::<_,Option<String>>(6)?,
                "delivery_status":status,
                "delivery_mode":delivery_mode,
                "response_status":response_status,
                "target_state":target_state,
                "pending_reason":pending_reason,
                "delivery_error":delivery_error,
                "notified_ms":notified_ms,
                "wake_status":wake_status,
                "reply":r.get::<_,Option<String>>(9)?
            }))
        })?;
        let messages = rows.collect::<Result<Vec<_>, _>>()?;
        let next = messages
            .last()
            .and_then(|m| m.get("id").and_then(Value::as_i64))
            .unwrap_or(after);
        Ok(json!({"messages":messages,"next_after_id":next}))
    }

    /// Reintento explícito de una entrega fallida o cambio de modo de una
    /// entrega principal pendiente. No se lanza nada mientras siga ocupado.
    fn message_retry(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        reconcile_failed_message_deliveries(&self.conn)?;
        let notification_id = required_text(args, "notification_id", 80)?;
        let delivery_override = args.get("delivery").and_then(Value::as_str);
        if delivery_override.is_some_and(|mode| !["principal", "subagent"].contains(&mode)) {
            bail!("delivery debe ser principal o subagent");
        }
        let route: Option<(String, String, String, String, String)> = self
            .conn
            .query_row(
                "SELECT q.from_member,q.to_member,
                        COALESCE((SELECT parent_member FROM member_link
                                  WHERE child_member=q.to_member AND kind='notification'),q.to_member),
                        q.status,q.delivery_mode
                 FROM routed_message q
                 WHERE q.id=?1 AND q.from_run=?2 AND q.to_run=?2
                   AND (q.from_member=?3 OR ?4='lead')
                   AND (q.status='failed' OR (q.status='pending' AND (q.delivery_error IS NOT NULL OR ?5=1)))",
                params![notification_id, member.run_id, member.id, member.role, delivery_override.is_some()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let Some((_sender, _old_target, target_id, prior_status, prior_mode)) = route else {
            bail!("no hay una entrega fallida de este set que puedas reintentar")
        };
        let state = self.activity_state(&target_id)?;
        if state != "idle" {
            return Ok(json!({
                "notification_id":notification_id,
                "status":prior_status,
                "delivery_mode":delivery_override.unwrap_or(&prior_mode),
                "target_state":state,
                "retried":false,
                "reason":"el destino no está inactivo; no se inició otro proceso"
            }));
        }
        self.conn.execute(
            "UPDATE routed_message SET status='pending',to_member=?1,delivery_error=NULL,
                 delivery_mode=COALESCE(?2,delivery_mode)
             WHERE id=?3 AND (status='failed' OR (status='pending' AND (delivery_error IS NOT NULL OR ?4=1)))",
            params![target_id, delivery_override, notification_id, delivery_override.is_some()],
        )?;
        let target = self.member_by_id(&member.run_id, &target_id)?;
        let launched = self.dispatch_pending_for_member(&target)?;
        let (status, error): (String, Option<String>) = self.conn.query_row(
            "SELECT status,delivery_error FROM routed_message WHERE id=?1",
            [&notification_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let retry_started = matches!(status.as_str(), "delivered" | "launching" | "answered");
        Ok(json!({
            "notification_id":notification_id,
            "status":status,
            "delivery_mode":delivery_override.unwrap_or(&prior_mode),
            "delivery_error":error,
            "retried":retry_started,
            "launched_count":launched,
            "target_state":state,
            "reason":if retry_started { None } else if delivery_override == Some("principal") { Some("la sesión principal conserva el mensaje en el buzón; no se abrió un subagente") } else { Some("el destino sigue disponible en el modo seleccionado; consulta el estado y delivery_error") }
        }))
    }

    fn runtime_events_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let after = args
            .get("after_id")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id,payload FROM runtime_event WHERE run_id=?1 AND member_id=?2 AND id>?3 ORDER BY id LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![member.run_id, member.id, after, limit], |row| {
            let payload: String = row.get(1)?;
            Ok(json!({"id":row.get::<_,i64>(0)?,"event":serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null)}))
        })?;
        let events = rows.collect::<Result<Vec<_>, _>>()?;
        let next = events
            .last()
            .and_then(|value| value.get("id").and_then(Value::as_i64))
            .unwrap_or(after);
        Ok(json!({"events":events,"next_after_id":next}))
    }

    fn execution_log_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let log_id = required_text(args, "log_id", 64)?;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(16 * 1024)
            .clamp(1, 32 * 1024) as usize;
        let allowed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM runtime_event WHERE run_id=?1 AND member_id=?2 AND output_log_id=?3)",
            params![member.run_id, member.id, log_id],
            |row| row.get(0),
        )?;
        if !allowed {
            bail!("el log no pertenece a una ejecución de este miembro");
        }
        #[cfg(unix)]
        {
            let (content, next_offset, eof, total_bytes) =
                crate::runtime::pty::read_log(&log_id, offset, limit)?;
            return Ok(json!({
                "log_id":log_id,
                "offset":offset,
                "next_offset":next_offset,
                "eof":eof,
                "total_bytes":total_bytes,
                "capped":total_bytes >= crate::runtime::pty::MAX_LOG_BYTES,
                "content":content
            }));
        }
        #[cfg(not(unix))]
        bail!("los logs de PTY aún no están disponibles en esta plataforma")
    }

    fn member_session_ids(&self, member: &Member) -> anyhow::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id FROM member_session WHERE run_id=?1 AND member_id=?2
             UNION SELECT session_id FROM set_member WHERE run_id=?1 AND id=?2 AND session_id IS NOT NULL
             ORDER BY session_id",
        )?;
        let rows = stmt.query_map(params![member.run_id, member.id], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn command_executions_list(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let allowed = self.member_session_ids(member)?;
        let selected = if let Some(session_id) = args.get("session_id") {
            let session_id = session_id
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 256)
                .context("session_id debe ser texto válido")?;
            anyhow::ensure!(
                allowed.iter().any(|allowed_id| allowed_id == session_id),
                "la sesión no pertenece a este miembro"
            );
            vec![session_id.to_string()]
        } else {
            allowed
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        let mut executions = Vec::new();
        for session_id in selected {
            for execution in crate::runtime::client::try_list_executions(&session_id)? {
                executions.push(json!({
                    "session_id":execution.session_id,
                    "set_run_id":execution.set_run_id,
                    "member_id":execution.member_id,
                    "task_id":execution.task_id,
                    "task_link_kind":execution.task_link_kind,
                    "execution_id":execution.id,
                    "command":execution.command,
                    "cwd":execution.cwd,
                    "status":execution.status,
                    "exit_code":execution.exit_code,
                    "duration_ms":execution.duration_ms,
                    "started_ms":execution.started_ms,
                    "ended_ms":execution.ended_ms,
                    "output_bytes":execution.output.len(),
                    "output_truncated":execution.output_truncated,
                    "updated_ms":execution.updated_ms
                }));
            }
        }
        executions.sort_by_key(|value| {
            std::cmp::Reverse(value.get("updated_ms").and_then(Value::as_i64).unwrap_or(0))
        });
        executions.truncate(limit);
        Ok(json!({"executions":executions,"limit":limit}))
    }

    fn command_execution_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let session_id = required_text(args, "session_id", 256)?;
        let execution_id = required_text(args, "execution_id", 256)?;
        anyhow::ensure!(
            self.member_session_ids(member)?
                .iter()
                .any(|id| id == &session_id),
            "la sesión no pertenece a este miembro"
        );
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(16 * 1024)
            .clamp(4, 32 * 1024) as usize;
        let execution = crate::runtime::client::try_list_executions(&session_id)?
            .into_iter()
            .find(|execution| execution.id == execution_id)
            .ok_or_else(|| anyhow::anyhow!("la ejecución no está disponible para esa sesión"))?;
        let mut start = offset.min(execution.output.len());
        while start < execution.output.len() && !execution.output.is_char_boundary(start) {
            start += 1;
        }
        let mut end = start.saturating_add(limit).min(execution.output.len());
        while end > start && !execution.output.is_char_boundary(end) {
            end -= 1;
        }
        if end == start && start < execution.output.len() {
            end = start
                + execution.output[start..]
                    .chars()
                    .next()
                    .expect("hay salida después del cursor")
                    .len_utf8();
        }
        Ok(json!({
            "session_id":session_id,
            "set_run_id":execution.set_run_id,
            "member_id":execution.member_id,
            "task_id":execution.task_id,
            "task_link_kind":execution.task_link_kind,
            "execution_id":execution.id,
            "command":execution.command,
            "status":execution.status,
            "exit_code":execution.exit_code,
            "offset":start,
            "next_offset":end,
            "eof":end >= execution.output.len(),
            "output_truncated":execution.output_truncated,
            "content":&execution.output[start..end]
        }))
    }

    fn message_send(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let body = required_text(args, "message", MAX_MESSAGE)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let reply_to = args.get("reply_to").and_then(Value::as_str);
        let reply_target = if let Some(request_id) = reply_to {
            let target: Option<(String, String)> = self
                .conn
                .query_row(
                    "SELECT from_run,from_member FROM routed_message
                 WHERE id=?1 AND to_run=?2 AND to_member=?3
                   AND status IN ('pending','delivered') AND reply_to IS NULL",
                    params![request_id, member.run_id, member.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (run_id, member_id) = target.ok_or_else(|| {
                anyhow::anyhow!("notification_id no pertenece a este miembro o ya fue respondido")
            })?;
            anyhow::ensure!(
                run_id == member.run_id,
                "la respuesta debe dirigirse al miembro del mismo set"
            );
            Some(member_id)
        } else {
            None
        };
        let recipient = args
            .get("to_member_id")
            .and_then(Value::as_str)
            .or(reply_target.as_deref());
        if let (Some(explicit), Some(reply_target)) = (
            args.get("to_member_id").and_then(Value::as_str),
            reply_target.as_deref(),
        ) {
            anyhow::ensure!(
                explicit == reply_target,
                "to_member_id no coincide con el emisor del mensaje respondido"
            );
        }
        if let Some(id) = recipient {
            let exists: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM set_member WHERE id=?1 AND run_id=?2)",
                params![id, member.run_id],
                |r| r.get(0),
            )?;
            if !exists {
                bail!("destinatario fuera de este set");
            }
        }
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("message");
        if !["message", "decision", "blocker", "result"].contains(&kind) {
            bail!("kind debe ser message, decision, blocker o result");
        }
        let delivery_mode = args
            .get("delivery")
            .and_then(Value::as_str)
            .unwrap_or("principal");
        if !["principal", "subagent"].contains(&delivery_mode) {
            bail!("delivery debe ser principal o subagent");
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO message(run_id,sender_id,recipient_id,idempotency_key,kind,body,created_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![member.run_id, member.id, recipient, idem, kind, body, crate::util::now_ms()],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM message WHERE run_id=?1 AND sender_id=?2 AND idempotency_key=?3",
            params![member.run_id, member.id, idem],
            |r| r.get(0),
        )?;
        let mut delivery = json!("broadcast");
        if let Some(recipient_id) = recipient {
            let route_key = format!("message:{idem}");
            let notification_id = uuid::Uuid::new_v4().to_string();
            self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,reply_to,idempotency_key,body,status,created_ms,delivery_mode) VALUES (?1,?2,?3,?2,?4,?5,?6,?7,'pending',?8,?9)",params![notification_id,member.run_id,member.id,recipient_id,reply_to,route_key,body,crate::util::now_ms(),delivery_mode])?;
            let notification_id: String = self.conn.query_row(
                "SELECT id FROM routed_message WHERE from_run=?1 AND from_member=?2 AND idempotency_key=?3",
                params![member.run_id, member.id, route_key],
                |row| row.get(0),
            )?;
            if let Some(request_id) = reply_to {
                self.conn.execute(
                    "UPDATE routed_message SET status='answered',delivery_error=NULL WHERE id=?1",
                    [request_id],
                )?;
            }
            let target = self.member_by_id(&member.run_id, recipient_id)?;
            let state = self.activity_state(recipient_id)?;
            let launched = if state == "idle" {
                self.dispatch_pending_for_member(&target)?
            } else {
                0
            };
            if delivery_mode == "principal" && state == "idle" {
                if let Err(error) = self.wake_member(&target) {
                    crate::warn_log!("coordination: no se pudo avisar a {}: {error:#}", target.id);
                }
            }
            let (route_status, delivery_error, stored_mode): (String, Option<String>, String) =
                self.conn.query_row(
                    "SELECT status,delivery_error,delivery_mode FROM routed_message WHERE id=?1",
                    [&notification_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            let state_name = match route_status.as_str() {
                "delivered" | "launching" | "answered" => "dispatched",
                "failed" => "failed",
                _ => "pending",
            };
            let reason = if state_name == "dispatched" {
                None
            } else if state == "busy" {
                Some(
                    "destinatario marcado ocupado; se despachará al detectar reposo o recibir coordination_turn_finished",
                )
            } else if state == "waiting" {
                Some(
                    "destinatario espera entrada; claunch conserva el mensaje hasta detectar reposo",
                )
            } else {
                delivery_error.as_deref().or(Some(if delivery_mode == "principal" {
                    "delivery=principal no abre otro agente: el mensaje queda en el buzón para el siguiente turno del miembro; usa delivery=subagent si quieres iniciar una sub sesión"
                } else {
                    "el último intento no inició el subagente; consulta delivery_error antes de reintentar"
                }))
            };
            delivery = json!({
                "state":state_name,
                "delivery_mode":stored_mode,
                "target_state":state,
                "notification_id":notification_id,
                "reason":reason,
                "delivery_error":delivery_error,
                "launched_count":launched
            });
        }
        Ok(json!({"message_id":id,"stored":true,"delivery":delivery}))
    }

    fn tasks_list(&self, member: &Member) -> anyhow::Result<Value> {
        Ok(json!({"tasks":self.tasks(member)?}))
    }

    fn task_create(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        if member.role != "lead" {
            bail!("solo el principal puede asignar tareas");
        }
        let title = required_text(args, "title", 200)?;
        let instructions = required_text(args, "instructions", MAX_TASK)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let assignee = required_text(args, "assignee_member_id", 80)?;
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM set_member WHERE id=?1 AND run_id=?2)",
            params![assignee, member.run_id],
            |r| r.get(0),
        )?;
        if !exists {
            bail!("responsable fuera de este set");
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO task(id,run_id,assignee_id,created_by,idempotency_key,title,instructions,status,created_ms,updated_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'todo',?8,?8)",
            params![uuid::Uuid::new_v4().to_string(), member.run_id, assignee, member.id, idem, title, instructions, crate::util::now_ms()],
        )?;
        let id: String = self.conn.query_row(
            "SELECT id FROM task WHERE run_id=?1 AND idempotency_key=?2",
            params![member.run_id, idem],
            |r| r.get(0),
        )?;
        let route_key = format!("task:{id}");
        self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?2,?4,?5,?6,'pending',?7)",params![uuid::Uuid::new_v4().to_string(),member.run_id,member.id,assignee,route_key,format!("Tarea asignada {id}: {title}\n\n{instructions}"),crate::util::now_ms()])?;
        let notification_id: String = self.conn.query_row(
            "SELECT id FROM routed_message WHERE from_run=?1 AND from_member=?2 AND idempotency_key=?3",
            params![member.run_id, member.id, route_key],
            |row| row.get(0),
        )?;
        let target = self.member_by_id(&member.run_id, &assignee)?;
        let state = self.activity_state(&assignee)?;
        let launched = if state == "idle" {
            self.dispatch_pending_for_member(&target)?
        } else {
            0
        };
        let (route_status, delivery_error, delivery_mode): (String, Option<String>, String) =
            self.conn.query_row(
                "SELECT status,delivery_error,delivery_mode FROM routed_message WHERE id=?1",
                [&notification_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
        let delivery_state = match route_status.as_str() {
            "delivered" | "launching" | "answered" => "dispatched",
            "failed" => "failed",
            _ => "pending",
        };
        let reason = if delivery_state == "dispatched" {
            None
        } else if state == "busy" {
            Some("el miembro está ocupado; la tarea queda en cola hasta que termine su turno")
        } else if state == "waiting" {
            Some("el miembro espera entrada; la tarea queda en cola hasta detectar reposo")
        } else if delivery_mode == "principal" {
            Some(
                "la tarea está en el buzón principal para su siguiente turno; no se abrió un subagente",
            )
        } else {
            Some("la tarea sigue pendiente; consulta delivery_error para ver el fallo de inicio")
        };
        Ok(json!({
            "task_id":id,
            "created_or_existing":true,
            "delivery":{
                "state":delivery_state,
                "delivery_mode":delivery_mode,
                "notification_id":notification_id,
                "target_state":state,
                "launched_count":launched,
                "reason":reason,
                "delivery_error":delivery_error
            }
        }))
    }

    fn task_handoff_confirm(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let transfer_id = required_text(args, "transfer_id", 80)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let handoff: Option<(String, String, String, i64, String)> = tx
            .query_row(
                "SELECT run_id,task_id,source_member,generation,status
                 FROM task_handoff WHERE id=?1 AND destination_member=?2",
                params![transfer_id, member.id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let (run_id, task_id, source_member, generation, status) =
            handoff.context("el traspaso no está dirigido a este miembro")?;
        anyhow::ensure!(run_id == member.run_id, "el traspaso pertenece a otro set");
        if status == "confirmed" {
            let owner: String = tx.query_row(
                "SELECT assignee_id FROM task WHERE id=?1 AND run_id=?2",
                params![task_id, run_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(owner == member.id, "la tarea ya cambió de responsable");
            tx.commit()?;
            return Ok(json!({
                "transfer_id":transfer_id,
                "task_id":task_id,
                "generation":generation,
                "status":"confirmed",
                "already_confirmed":true
            }));
        }
        anyhow::ensure!(
            status == "awaiting_confirmation",
            "el traspaso no está listo para confirmarse"
        );
        let now = crate::util::now_ms();
        let moved = tx.execute(
            "UPDATE task SET assignee_id=?1,updated_ms=?2
             WHERE id=?3 AND run_id=?4 AND assignee_id=?5 AND status='in_progress'",
            params![member.id, now, task_id, run_id, source_member],
        )?;
        anyhow::ensure!(
            moved == 1,
            "la tarea dejó de pertenecer al origen o ya terminó"
        );
        let confirmed = tx.execute(
            "UPDATE task_handoff SET status='confirmed',updated_ms=?1,confirmed_ms=?1
             WHERE id=?2 AND destination_member=?3 AND status='awaiting_confirmation'",
            params![now, transfer_id, member.id],
        )?;
        anyhow::ensure!(confirmed == 1, "el traspaso ya fue procesado");
        tx.execute(
            "UPDATE member_activity SET state='handed_off',updated_ms=?1 WHERE member_id=?2",
            params![now, source_member],
        )?;
        tx.execute(
            "UPDATE member_activity SET state='busy',updated_ms=?1 WHERE member_id=?2",
            params![now, member.id],
        )?;
        tx.commit()?;
        Ok(json!({
            "transfer_id":transfer_id,
            "task_id":task_id,
            "generation":generation,
            "status":"confirmed",
            "already_confirmed":false
        }))
    }

    fn task_update(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let id = required_text(args, "task_id", 80)?;
        let status = required_text(args, "status", 20)?;
        if !["todo", "in_progress", "blocked", "done"].contains(&status.as_str()) {
            bail!("status debe ser todo, in_progress, blocked o done");
        }
        let note = args.get("note").and_then(Value::as_str).unwrap_or("");
        if note.len() > MAX_MESSAGE {
            bail!("note supera el límite de tamaño");
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending_handoff: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_handoff WHERE task_id=?1 AND status='awaiting_confirmation')",
            [&id],
            |row| row.get(0),
        )?;
        if pending_handoff {
            bail!("la tarea está reservada para un traspaso; espera la confirmación o cancelación");
        }
        let old_status: Option<String> = tx
            .query_row(
                "SELECT status FROM task WHERE id=?1 AND run_id=?2",
                params![id, member.run_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(old_status) = old_status else {
            bail!("la tarea no pertenece a este set");
        };
        let allowed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task WHERE id=?1 AND run_id=?2 AND (assignee_id=?3 OR assignee_id IN (SELECT parent_member FROM member_link WHERE child_member=?3 AND kind='delegation'))) ",
            params![id, member.run_id,member.id],
            |r| r.get(0),
        )?;
        if !allowed {
            bail!("solo el responsable puede actualizar esta tarea");
        }
        let now = crate::util::now_ms();
        tx.execute(
            "UPDATE task SET status=?1,updated_ms=?2 WHERE id=?3 AND run_id=?4",
            params![status, now, id, member.run_id],
        )?;
        if old_status != status {
            tx.execute(
                "INSERT INTO task_event(run_id,task_id,actor_kind,actor_member_id,event_kind,
                                        old_status,new_status,created_ms)
                 VALUES (?1,?2,'agent',?3,?4,?5,?6)",
                params![
                    member.run_id,
                    id,
                    member.id,
                    "status",
                    old_status,
                    status,
                    now
                ],
            )?;
        }
        if !note.trim().is_empty() {
            tx.execute(
                "INSERT INTO message(run_id,sender_id,idempotency_key,kind,body,created_ms)
                 VALUES (?1,?2,?3,'task_update',?4,?5)",
                params![
                    member.run_id,
                    member.id,
                    format!("task:{id}:{status}:{now}"),
                    note,
                    now
                ],
            )?;
        }
        tx.commit()?;
        Ok(json!({"task_id":id,"status":status,"updated":true}))
    }

    fn proposal_create(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let title = required_text(args, "title", 200)?;
        let body = required_text(args, "proposal", MAX_TASK)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO proposal(id,run_id,author_id,idempotency_key,kind,title,body,status,created_ms)
             VALUES (?1,?2,?3,?4,'change',?5,?6,'pending',?7)",
            params![uuid::Uuid::new_v4().to_string(), member.run_id, member.id, idem, title, body, crate::util::now_ms()],
        )?;
        let id: String = self.conn.query_row(
            "SELECT id FROM proposal WHERE run_id=?1 AND author_id=?2 AND idempotency_key=?3",
            params![member.run_id, member.id, idem],
            |r| r.get(0),
        )?;
        Ok(json!({"proposal_id":id,"status":"pending"}))
    }

    fn set_propose(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        if member.role != "lead" {
            bail!("solo el principal puede proponer un set nuevo");
        }
        let name = required_text(args, "name", 100)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let entries = args
            .get("members")
            .and_then(Value::as_array)
            .filter(|xs| !xs.is_empty() && xs.len() <= 12)
            .ok_or_else(|| anyhow::anyhow!("members debe contener entre 1 y 12 miembros"))?;
        let mut set_entries = Vec::with_capacity(entries.len());
        let mut occupied = std::collections::HashSet::new();
        for (index, value) in entries.iter().enumerate() {
            let Some(object) = value.as_object() else {
                bail!("members[{index}] debe ser un objeto");
            };
            let repo = object
                .get("repo")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 4096)
                .ok_or_else(|| anyhow::anyhow!("members[{index}].repo inválido"))?;
            let path = std::fs::canonicalize(repo)
                .with_context(|| format!("no se encuentra el repo propuesto: {repo}"))?;
            if !path.is_dir() || !path.join(".git").exists() {
                bail!(
                    "{} no parece ser la raíz de un repositorio Git",
                    path.display()
                );
            }
            let harness_id = object
                .get("harness")
                .and_then(Value::as_str)
                .unwrap_or("claude");
            let harness = Harness::parse(harness_id)
                .ok_or_else(|| anyhow::anyhow!("arnés desconocido en members[{index}]"))?;
            let branch = object
                .get("branch")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(branch) = &branch {
                let branches = crate::git::local_branches(&path)?;
                if !branches.iter().any(|b| b == branch) {
                    bail!(
                        "la rama `{branch}` no existe localmente en {}",
                        path.display()
                    );
                }
            }
            let key = format!(
                "{}\0{}",
                crate::paths::key(&path),
                branch.as_deref().unwrap_or("")
            );
            if !occupied.insert(key) {
                bail!(
                    "el set repite el mismo repo y rama; usa ramas distintas para aislar miembros"
                );
            }
            let title = object
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "{} · {}",
                        harness.tag(),
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                });
            if title.len() > 200 {
                bail!("members[{index}].title supera 200 bytes");
            }
            set_entries.push(crate::config::SetEntry {
                repo: path.to_string_lossy().into_owned(),
                cwd: None,
                branch,
                session: crate::config::SessionRef::New,
                lead: index == 0,
                harness,
                title: Some(title),
                tab_color: None,
                options: Default::default(),
            });
        }
        let set = crate::config::SessionSet {
            name: name.clone(),
            entries: set_entries,
            ..Default::default()
        };
        let body = serde_json::to_string(&set)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO proposal(id,run_id,author_id,idempotency_key,kind,title,body,status,created_ms)
             VALUES (?1,?2,?3,?4,'set',?5,?6,'pending',?7)",
            params![uuid::Uuid::new_v4().to_string(), member.run_id, member.id, idem, format!("Crear set: {name}"), body, crate::util::now_ms()],
        )?;
        let id: String = self.conn.query_row(
            "SELECT id FROM proposal WHERE run_id=?1 AND author_id=?2 AND idempotency_key=?3",
            params![member.run_id, member.id, idem],
            |r| r.get(0),
        )?;
        Ok(json!({"proposal_id":id,"status":"pending","set_name":name,"members":set.entries.len()}))
    }

    fn proposals_list(&self, member: &Member) -> anyhow::Result<Value> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id,p.title,p.body,p.status,p.author_id,m.name,p.decided_by,p.created_ms,p.decided_ms,p.kind
             FROM proposal p JOIN set_member m ON m.id=p.author_id WHERE p.run_id=?1 ORDER BY p.created_ms,p.id",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| Ok(json!({
            "proposal_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"proposal":r.get::<_,String>(2)?,"kind":r.get::<_,String>(9)?,
            "status":r.get::<_,String>(3)?,"author_member_id":r.get::<_,String>(4)?,"author":r.get::<_,String>(5)?,
            "decided_by":r.get::<_,Option<String>>(6)?,"created_ms":r.get::<_,i64>(7)?,"decided_ms":r.get::<_,Option<i64>>(8)?
        })))?;
        Ok(json!({"proposals":rows.collect::<Result<Vec<_>,_>>()?}))
    }
}

pub fn cli(args: &[String]) -> std::process::ExitCode {
    let result = match args.first().map(String::as_str) {
        Some("proposals") if args.len() == 1 => pending_proposals(),
        Some(decision @ ("approve" | "reject")) if args.len() == 2 => human_decide(
            &args[1],
            if decision == "approve" {
                "approved"
            } else {
                "rejected"
            },
        ),
        _ => Err(anyhow::anyhow!(
            "uso: claunch coordination proposals | approve <proposal_id> | reject <proposal_id>"
        )),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch coordination: {e:#}");
            std::process::ExitCode::from(1)
        }
    }
}

fn pending_proposals() -> anyhow::Result<()> {
    let store = Store::open()?;
    let mut stmt = store.conn.prepare(
        "SELECT p.id,r.name,p.title,m.name,p.body,p.created_ms,p.kind FROM proposal p
         JOIN set_run r ON r.id=p.run_id JOIN set_member m ON m.id=p.author_id
         WHERE p.status='pending' ORDER BY p.created_ms,p.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    let mut count = 0;
    for row in rows {
        let (id, set, title, author, body, created, kind) = row?;
        println!("{id}\t{set}\t{kind}\t{title}\t{author}\t{created}\n{body}\n");
        count += 1;
    }
    if count == 0 {
        println!("No hay propuestas pendientes.");
    }
    Ok(())
}

fn human_decide(id: &str, decision: &str) -> anyhow::Result<()> {
    let approved_set = decide_proposal(id, decision)?;
    println!("Propuesta {id}: {decision}.");
    if let Some(name) = approved_set {
        let (config, error) = crate::config::Config::load();
        if let Some(error) = error {
            bail!("el set «{name}» quedó aprobado, pero no se pudo leer la configuración: {error}");
        }
        let index = config
            .sets
            .iter()
            .position(|set| set.name == name)
            .context("el set aprobado no aparece en la configuración")?;
        crate::ui::open_set_headless(config, index).with_context(|| {
            format!(
                "el set «{name}» quedó aprobado y guardado, pero no pudo abrirse; puedes reintentarlo con `claunch open {name}`"
            )
        })?;
    }
    Ok(())
}

/// Aplica una decisión humana a una propuesta pendiente. Devuelve el nombre de
/// un set aprobado para que la interfaz activa pueda abrirlo en su propio TUI.
pub fn decide_proposal(id: &str, decision: &str) -> anyhow::Result<Option<String>> {
    if !matches!(decision, "approved" | "rejected") {
        bail!("decisión inválida: {decision}");
    }
    let store = Store::open()?;
    let mut approved_set = None;
    if decision == "approved" {
        let proposal: Option<(String, String)> = store
            .conn
            .query_row(
                "SELECT kind,body FROM proposal WHERE id=?1 AND status='pending'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((kind, body)) = proposal
            && kind == "set"
        {
            let set: crate::config::SessionSet = serde_json::from_str(&body)
                .context("el plan de set guardado en la propuesta es inválido")?;
            validate_proposed_set(&set)?;
            let (mut config, error) = crate::config::Config::load();
            if let Some(error) = error {
                bail!(
                    "no se puede aprobar el set porque la configuración no se pudo leer: {error}"
                );
            }
            if let Some(existing) = config.sets.iter().find(|s| s.name == set.name) {
                if existing != &set {
                    bail!(
                        "ya existe un set llamado `{}` con otra definición",
                        set.name
                    );
                }
                approved_set = Some(set.name.clone());
            } else {
                config.sets.push(set.clone());
                config.save()?;
                approved_set = Some(set.name.clone());
            }
        }
    }
    let changed = store.conn.execute(
        "UPDATE proposal SET status=?1,decided_ms=?2 WHERE id=?3 AND status='pending'",
        params![decision, crate::util::now_ms(), id],
    )?;
    if changed == 0 {
        bail!("propuesta inexistente o ya decidida: {id}");
    }
    Ok(approved_set)
}

fn validate_proposed_set(set: &crate::config::SessionSet) -> anyhow::Result<()> {
    if set.name.trim().is_empty()
        || set.name.len() > 100
        || set.entries.is_empty()
        || set.entries.len() > 12
    {
        bail!("el set aprobado debe tener un nombre y entre 1 y 12 miembros");
    }
    let mut occupied = std::collections::HashSet::new();
    for entry in &set.entries {
        let repo = std::fs::canonicalize(&entry.repo)
            .with_context(|| format!("no se encuentra el repo: {}", entry.repo))?;
        if !repo.is_dir() || !repo.join(".git").exists() {
            bail!("{} ya no es una raíz de repositorio Git", repo.display());
        }
        if entry.session != crate::config::SessionRef::New {
            bail!("los sets propuestos solo pueden crear conversaciones nuevas");
        }
        if let Some(branch) = &entry.branch {
            let branches = crate::git::local_branches(&repo)?;
            if !branches.iter().any(|candidate| candidate == branch) {
                bail!("la rama `{branch}` ya no existe en {}", repo.display());
            }
        }
        let key = format!(
            "{}\0{}",
            crate::paths::key(&repo),
            entry.branch.as_deref().unwrap_or("")
        );
        if !occupied.insert(key) {
            bail!("dos miembros compartirían el mismo repo y rama");
        }
    }
    Ok(())
}

fn required_text(args: &Value, field: &str, limit: usize) -> anyhow::Result<String> {
    let value = args
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("falta {field}"))?;
    if value.len() > limit {
        bail!("{field} supera el límite de {limit} bytes");
    }
    Ok(value.to_string())
}

pub fn mcp_token() -> Option<String> {
    std::env::var("CLAUNCH_COORDINATION_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| token_from_managed_ancestor().ok().flatten())
        .or_else(|| token_from_active_repo_session().ok().flatten())
}

fn token_from_managed_ancestor() -> anyhow::Result<Option<String>> {
    let parents = crate::data::process_parent_map();
    if parents.is_empty() {
        return Ok(None);
    }
    let mut ancestor_depth = std::collections::HashMap::new();
    let mut pid = std::process::id();
    for depth in 0..64 {
        if ancestor_depth.insert(pid, depth).is_some() {
            break;
        }
        let Some(parent) = parents.get(&pid).copied() else {
            break;
        };
        if parent == 0 || parent == pid {
            break;
        }
        pid = parent;
    }
    if ancestor_depth.is_empty() {
        return Ok(None);
    }
    let marker = crate::data::live::scan_markers(&crate::data::live::markers_dir())
        .into_iter()
        .filter(|marker| {
            ancestor_depth.contains_key(&marker.pid)
                && marker.coordination_run_id.is_some()
                && marker.coordination_member_id.is_some()
        })
        .min_by_key(|marker| {
            ancestor_depth
                .get(&marker.pid)
                .copied()
                .unwrap_or(usize::MAX)
        });
    let Some(marker) = marker else {
        return Ok(None);
    };
    let (Some(run_id), Some(member_id)) = (
        marker.coordination_run_id.as_deref(),
        marker.coordination_member_id.as_deref(),
    ) else {
        return Ok(None);
    };
    Store::token_for_active_member(run_id, member_id)
}

/// Vincula una sesión externa solo si el proceso MCP puede identificarse como
/// hijo de un arnés y hay exactamente un miembro activo para ese arnés y repo.
/// Así el MCP ya abierto puede entrar al set sin inventar una identidad.
fn token_from_active_repo_session() -> anyhow::Result<Option<String>> {
    let processes = crate::data::process_snapshot_all();
    if processes.is_empty() {
        return Ok(None);
    }
    let by_pid: std::collections::HashMap<u32, &crate::data::RawProc> = processes
        .iter()
        .map(|process| (process.pid, process))
        .collect();
    let mut ancestors = Vec::new();
    let mut pid = std::process::id();
    for _ in 0..64 {
        let Some(process) = by_pid.get(&pid).copied() else {
            break;
        };
        ancestors.push(process);
        if process.ppid == 0 || process.ppid == pid {
            break;
        }
        pid = process.ppid;
    }
    let harness = ancestors.iter().find_map(|process| {
        let name = process
            .name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&process.name)
            .trim_end_matches(".exe")
            .to_ascii_lowercase();
        Harness::ALL.into_iter().find(|harness| {
            let info = harness.info();
            name == info.id
                || name == info.tag
                || name == info.program
                || name.starts_with(&format!("{}-", info.program))
        })
    });
    let Some(harness) = harness else {
        return Ok(None);
    };
    let mut cwd_candidates: Vec<PathBuf> = ancestors
        .iter()
        .filter_map(|process| crate::data::process_detail(process).and_then(|detail| detail.cwd))
        .collect();
    if let Ok(cwd) = std::env::current_dir() {
        cwd_candidates.push(cwd);
    }
    let mut identity = None;
    for cwd in cwd_candidates {
        if let Some(found) = Store::identity_for_active_repo(harness, &cwd)? {
            identity = Some(found);
            break;
        }
    }
    let Some(identity) = identity else {
        return Ok(None);
    };

    if harness == Harness::Claude {
        let ancestor_pids: std::collections::HashSet<u32> =
            ancestors.iter().map(|process| process.pid).collect();
        let live = crate::data::live::scan(&harness.home());
        if let Some(session) = live
            .values()
            .find(|session| ancestor_pids.contains(&session.pid))
            && let Err(error) = Store::link_member_session(
                &identity.run_id,
                &identity.member_id,
                harness,
                &session.session_id,
            )
        {
            crate::warn_log!(
                "coordination: no se pudo vincular la sesión Claude activa: {error:#}"
            );
        }
    }
    Ok(Some(identity.token))
}
