use anyhow::{Context, ensure};
use rusqlite::{Connection, params};

use crate::data::process_history::ProcessEvent;

const MAX_EVENTS_PER_SESSION: i64 = 2_000;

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
}

fn migrate(conn: &Connection) -> anyhow::Result<()> {
    const CURRENT: i64 = 1;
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
    Ok(())
}
