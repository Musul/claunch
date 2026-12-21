use anyhow::{Context, ensure};
use rusqlite::{Connection, params};

use crate::data::process_history::ProcessEvent;

const MAX_EVENTS_PER_SESSION: i64 = 2_000;
const MAX_EXECUTIONS_PER_SESSION: i64 = 100;
const MAX_EXECUTIONS_GLOBAL: i64 = 1_000;
const EXECUTION_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Ids de conversación con eventos replicados. Lectura de solo lectura, sin
    /// migrar ni pasar por el supervisor: sirve para no hacer una petición IPC
    /// por cada sesión del catálogo. Sin base de datos devuelve el conjunto vacío.
    pub fn event_session_ids() -> anyhow::Result<std::collections::HashSet<String>> {
        let path = crate::paths::data_dir()
            .join("runtime")
            .join("supervisor.sqlite3");
        if !path.exists() {
            return Ok(Default::default());
        }
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let mut stmt = conn.prepare("SELECT DISTINCT session_id FROM process_event")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    pub fn open() -> anyhow::Result<Self> {
        let dir = crate::paths::data_dir().join("runtime");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("no se pudo crear {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join("supervisor.sqlite3");
        let conn = Connection::open(&path)
            .with_context(|| format!("no se pudo abrir {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&conn)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self { conn })
    }

    pub fn append_events(&mut self, events: &[ProcessEvent]) -> anyhow::Result<usize> {
        let tx = self.conn.transaction()?;
        let mut inserted = 0;
        let mut sessions = std::collections::BTreeSet::new();
        for event in events {
            let sequence = i64::try_from(event.sequence).context("secuencia fuera de rango")?;
            let payload = serde_json::to_string(event)?;
            inserted += tx.execute(
                "INSERT OR IGNORE INTO process_event(event_id,session_id,sequence,kind,payload,created_ms)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![event.event_id,event.session_id,sequence,event.kind,payload,event.observed_ms],
            )?;
            sessions.insert(event.session_id.as_str());
        }
        // El archivo local conserva las últimas 2.000 transiciones por
        // conversación. Mantén el mismo límite en SQLite para que el daemon
        // no convierta su réplica durable en un historial sin cota.
        for session_id in sessions {
            tx.execute(
                "DELETE FROM process_event
                 WHERE session_id=?1 AND sequence NOT IN (
                     SELECT sequence FROM process_event
                     WHERE session_id=?1 ORDER BY sequence DESC LIMIT ?2
                 )",
                params![session_id, MAX_EVENTS_PER_SESSION],
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    pub fn list_events(
        &self,
        session_id: &str,
        after_sequence: u64,
        limit: usize,
    ) -> anyhow::Result<Vec<ProcessEvent>> {
        let after = i64::try_from(after_sequence).context("cursor fuera de rango")?;
        let limit = limit.clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT payload FROM process_event WHERE session_id=?1 AND sequence>?2
             ORDER BY sequence DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session_id, after, limit], |r| r.get::<_, String>(0))?;
        let mut events = rows
            .map(|row| {
                row.map_err(anyhow::Error::from)
                    .and_then(|s| serde_json::from_str(&s).map_err(Into::into))
            })
            .collect::<anyhow::Result<Vec<ProcessEvent>>>()?;
        events.reverse();
        Ok(events)
    }

    pub fn save_execution(&mut self, execution: &super::PersistedExecution) -> anyhow::Result<()> {
        let output = tail(&execution.output, 64 * 1024);
        let duration_ms = execution
            .duration_ms
            .and_then(|value| i64::try_from(value).ok());
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO chat_execution
                (session_id,execution_id,command,cwd,status,exit_code,duration_ms,started_ms,ended_ms,output,output_truncated,updated_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(session_id,execution_id) DO UPDATE SET
                command=excluded.command,
                cwd=excluded.cwd,
                status=excluded.status,
                exit_code=excluded.exit_code,
                duration_ms=excluded.duration_ms,
                started_ms=COALESCE(excluded.started_ms,chat_execution.started_ms),
                ended_ms=COALESCE(excluded.ended_ms,chat_execution.ended_ms),
                output=excluded.output,
                output_truncated=excluded.output_truncated,
                updated_ms=excluded.updated_ms",
            params![
                execution.session_id,
                execution.id,
                execution.command,
                execution.cwd,
                execution.status,
                execution.exit_code,
                duration_ms,
                execution.started_ms,
                execution.ended_ms,
                output,
                execution.output_truncated,
                execution.updated_ms,
            ],
        )?;
        tx.execute(
            "DELETE FROM chat_execution WHERE session_id=?1 AND execution_id NOT IN (
                SELECT execution_id FROM chat_execution WHERE session_id=?1
                ORDER BY updated_ms DESC LIMIT ?2
             )",
            params![execution.session_id, MAX_EXECUTIONS_PER_SESSION],
        )?;
        tx.execute(
            "DELETE FROM chat_execution WHERE updated_ms < ?1",
            params![execution.updated_ms.saturating_sub(EXECUTION_RETENTION_MS)],
        )?;
        tx.execute(
            "DELETE FROM chat_execution WHERE rowid NOT IN (
                SELECT rowid FROM chat_execution ORDER BY updated_ms DESC LIMIT ?1
             )",
            params![MAX_EXECUTIONS_GLOBAL],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_executions(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<super::PersistedExecution>> {
        let mut stmt = self.conn.prepare(
            "SELECT execution_id,session_id,command,cwd,status,exit_code,duration_ms,started_ms,ended_ms,output,output_truncated,updated_ms
             FROM chat_execution WHERE session_id=?1 ORDER BY updated_ms,execution_id",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            let duration: Option<i64> = row.get(6)?;
            Ok(super::PersistedExecution {
                id: row.get(0)?,
                session_id: row.get(1)?,
                command: row.get(2)?,
                cwd: row.get(3)?,
                status: row.get(4)?,
                exit_code: row.get(5)?,
                duration_ms: duration.and_then(|value| u64::try_from(value).ok()),
                started_ms: row.get(7)?,
                ended_ms: row.get(8)?,
                output: row.get(9)?,
                output_truncated: row.get(10)?,
                updated_ms: row.get(11)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
}

fn tail(value: &str, max_bytes: usize) -> String {
    let mut start = value.len().saturating_sub(max_bytes);
    while !value.is_char_boundary(start) {
        start += 1;
    }
    value[start..].to_string()
}

fn migrate(conn: &Connection) -> anyhow::Result<()> {
    const CURRENT: i64 = 4;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        version <= CURRENT,
        "la base del supervisor requiere una versión más nueva"
    );
    if version == 0 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE process_event (
                event_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                sequence INTEGER NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                UNIQUE(session_id, sequence)
            );
            CREATE INDEX process_event_session ON process_event(session_id, sequence);
            PRAGMA user_version=1;",
        )?;
        tx.commit()?;
    }
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 2 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE chat_execution (
                session_id TEXT NOT NULL,
                execution_id TEXT NOT NULL,
                command TEXT NOT NULL,
                cwd TEXT,
                status TEXT NOT NULL,
                exit_code INTEGER,
                duration_ms INTEGER,
                output TEXT NOT NULL,
                output_truncated INTEGER NOT NULL,
                updated_ms INTEGER NOT NULL,
                PRIMARY KEY(session_id, execution_id)
            );
            CREATE INDEX chat_execution_recent ON chat_execution(session_id, updated_ms);
            PRAGMA user_version=2;",
        )?;
        tx.commit()?;
    }
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 3 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "ALTER TABLE chat_execution ADD COLUMN started_ms INTEGER;
             ALTER TABLE chat_execution ADD COLUMN ended_ms INTEGER;
             PRAGMA user_version=3;",
        )?;
        tx.commit()?;
    }
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 4 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "ALTER TABLE chat_execution ADD COLUMN set_run_id TEXT;
             ALTER TABLE chat_execution ADD COLUMN member_id TEXT;
             ALTER TABLE chat_execution ADD COLUMN task_id TEXT;
             ALTER TABLE chat_execution ADD COLUMN task_link_kind TEXT;
             PRAGMA user_version=4;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn migrations_advance_from_v1_to_v4_and_preserve_events() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE process_event (
                event_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                sequence INTEGER NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                UNIQUE(session_id, sequence)
            );
            CREATE INDEX process_event_session ON process_event(session_id, sequence);
            PRAGMA user_version=1;",
        )
        .unwrap();
        migrate(&conn).unwrap();
        assert_eq!(version(&conn), 4);
        let columns = |table: &str| {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
            stmt.query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let exec = columns("chat_execution");
        for expected in [
            "started_ms",
            "ended_ms",
            "command",
            "output",
            "updated_ms",
        ] {
            assert!(exec.iter().any(|c| c == expected), "{exec:?}");
        }
        // Una base vacía también acaba en la última versión.
        let fresh = Connection::open_in_memory().unwrap();
        migrate(&fresh).unwrap();
        assert_eq!(version(&fresh), 4);
        assert!(migrate(&fresh).is_ok());
    }

    #[test]
    fn tail_keeps_utf8_boundaries_and_recent_bytes() {
        let text = "añbñc";
        let tailed = tail(text, 4);
        assert!(text.ends_with(&tailed));
        assert!(tailed.chars().all(|c| text.contains(c)));
        assert!(tailed.len() <= 4);
        assert_eq!(tailed, "bñc");
        assert_eq!(tail("corto", 64), "corto");
    }
}
