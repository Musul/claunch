//! Buzón y tareas durables para coordinar miembros de una ejecución de set.
//!
//! Cada proceso MCP recibe una credencial opaca vinculada a un miembro concreto.
//! Las llamadas nunca aceptan identidad, set ni ruta desde argumentos del modelo.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data::process_history::ProcessEvent;
use crate::harness::Harness;
use crate::paths;

const MAX_MESSAGE: usize = 12_000;
const MAX_TASK: usize = 16_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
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
struct Member {
    run_id: String,
    id: String,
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
}

pub fn map_links(since_ms: i64) -> Vec<MapLink> {
    let Ok(store) = Store::open() else {
        return Vec::new();
    };
    let Ok(mut stmt)=store.conn.prepare("SELECT from_member,to_member,created_ms,CASE WHEN from_run<>to_run THEN 'cross_set' ELSE 'message' END AS kind FROM routed_message WHERE created_ms>?1 AND status IN ('pending','delivered','answered') UNION ALL SELECT parent_member,child_member,created_ms,kind FROM member_link WHERE created_ms>?1 ORDER BY 3 DESC LIMIT 200") else {return Vec::new()};
    stmt.query_map([since_ms], |r| {
        Ok(MapLink {
            from_member: r.get(0)?,
            to_member: r.get(1)?,
            created_ms: r.get(2)?,
            kind: r.get(3)?,
        })
    })
    .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    .unwrap_or_default()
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self { conn })
    }

    pub fn start_run(name: &str, members: &[MemberInput]) -> anyhow::Result<RunLaunch> {
        if members.is_empty() {
            bail!("un set necesita al menos un miembro");
        }
        let mut store = Self::open()?;
        let tx = store.conn.transaction()?;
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

    fn member(&self, token: &str) -> anyhow::Result<Member> {
        self.conn
            .query_row(
                "SELECT run_id,id,name,harness,repo,session_id,role FROM set_member WHERE token=?1",
                [token],
                |r| {
                    Ok(Member {
                        run_id: r.get(0)?,
                        id: r.get(1)?,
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
            "coordination_runtime_events_read" => self.runtime_events_read(&member, args),
            "coordination_execution_log_read" => self.execution_log_read(&member, args),
            "coordination_message_send" => self.message_send(&member, args),
            "coordination_tasks_list" => self.tasks_list(&member),
            "coordination_task_create" => self.task_create(&member, args),
            "coordination_task_update" => self.task_update(&member, args),
            "coordination_proposal_create" => self.proposal_create(&member, args),
            "coordination_set_propose" => self.set_propose(&member, args),
            "coordination_proposals_list" => self.proposals_list(&member),
            "coordination_sets_list" => self.sets_list(&member),
            "coordination_cross_set_send" => self.cross_set_send(&member, args),
            "coordination_cross_set_inbox" => self.cross_set_inbox(&member),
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
    ) -> anyhow::Result<Value> {
        if !cwd.is_dir() {
            bail!("el directorio destino ya no existe");
        }
        let child_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        let ordinal: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(ordinal),-1)+1 FROM set_member WHERE run_id=?1",
            [&parent.run_id],
            |r| r.get(0),
        )?;
        let child_name = format!("{} · {}", harness.tag(), repo_name);
        let cfg = crate::config::Config::load().0;
        let env = crate::launch::Env::resolve(&cfg)?;
        env.command(harness)?;
        let opts = crate::config::LaunchOptions {
            name: Some(format!("{} · {}", harness.tag(), repo_name)),
            ..Default::default()
        };
        let (mut args, session_id) = harness.args(&crate::launch::Mode::New, &opts, None);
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
        };
        args.extend(crate::handoff::launch::prompt_args(harness, &opts, &fp));
        let item = crate::launch::LaunchItem {
            cwd: harness.launch_cwd(cwd),
            harness,
            args,
            title: child_name.clone(),
            set_name: Some(self.run_name(&parent.run_id)?),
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
        tx.execute("INSERT INTO set_member(id,run_id,token,name,harness,repo,role,ordinal) VALUES (?1,?2,?3,?4,?5,?6,'member',?7)",params![child_id,parent.run_id,token,child_name,harness.id(),cwd.to_string_lossy(),ordinal])?;
        tx.execute("INSERT INTO member_link(parent_member,child_member,kind,created_ms) VALUES (?1,?2,?3,?4)",params![parent.id,child_id,if delegation.is_some(){"delegation"}else{"notification"},crate::util::now_ms()])?;
        if let Some((authorization, idem)) = delegation {
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute("INSERT INTO delegation(id,run_id,parent_member,child_member,branch,instructions,idem_key,created_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",params![id,parent.run_id,parent.id,child_id,branch,format!("authorization: {authorization}\n\n{prompt}"),idem,crate::util::now_ms()])?;
        }
        tx.commit()?;
        if let Err(error) = env.launch(&[item], crate::launch::Placement::NewWindow) {
            self.conn
                .execute("DELETE FROM set_member WHERE id=?1", [&child_id])?;
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        self.set_activity(&child_id, "busy")?;
        Ok(
            json!({"launched":true,"member_id":child_id,"harness":harness.id(),"repo":cwd,"branch":branch,"parent_member_id":parent.id}),
        )
    }

    fn dispatch_pending_for_member(&mut self, member: &Member) -> anyhow::Result<usize> {
        let mut stmt=self.conn.prepare("SELECT id,from_run,from_member,body,reply_to FROM routed_message WHERE to_run=?1 AND to_member=?2 AND status='pending' ORDER BY created_ms")?;
        let rows = stmt.query_map(params![member.run_id, member.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        let queued = rows.collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut launched = 0;
        for (id, from_run, from_member, body, reply_to) in queued {
            let (source_set,source_name):(String,String)=self.conn.query_row("SELECT r.name,m.name FROM set_run r JOIN set_member m ON m.run_id=r.id WHERE r.id=?1 AND m.id=?2",params![from_run,from_member],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let harness = Harness::parse(&member.harness)
                .ok_or_else(|| anyhow::anyhow!("arnés destino desconocido"))?;
            if harness == Harness::Pi {
                continue;
            }
            let claimed = self.conn.execute(
                "UPDATE routed_message SET status='launching' WHERE id=?1 AND status='pending'",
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
                    "Mensaje de coordinación de {source_name} del set {source_set}.\nnotification_id: {id}\n\n{body}\n\nAtiende el mensaje en este turno. Para responder usa coordination_message_send dirigido al miembro {from_member}. No cambies archivos salvo que el mensaje pida expresamente implementar trabajo."
                )
            } else {
                format!(
                    "Consulta recibida de {source_name} del set {source_set}.\nrequest_id: {id}\n\n{body}\n\nResponde desde tu conocimiento del proyecto, sin consultar historiales privados. Devuelve una respuesta breve y concreta mediante coordination_cross_set_reply con request_id={id}. No cambies archivos: esto es una consulta, salvo que el mensaje pida expresamente trabajo."
                )
            };
            match self.launch_child(member, harness, &member.name, &cwd, &branch, &prompt, None) {
                Ok(child) => {
                    let child_id = child["member_id"].as_str().unwrap_or_default();
                    self.conn.execute(
                        "UPDATE routed_message SET status='delivered',to_member=?1 WHERE id=?2",
                        params![child_id, id],
                    )?;
                    launched += 1;
                }
                Err(e) => {
                    self.conn.execute(
                        "UPDATE routed_message SET status='pending' WHERE id=?1",
                        [&id],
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
        Ok(
            json!({"state":"idle","launched":delivered,"note":"las consultas pendientes se abrieron como sub sesiones vinculadas a este agente"}),
        )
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
        )
    }

    fn context(&self, member: &Member) -> anyhow::Result<Value> {
        let members = self.members(member)?;
        let tasks = self.tasks(member)?;
        let parent:Option<String>=self.conn.query_row("SELECT parent_member FROM member_link WHERE child_member=?1 ORDER BY created_ms LIMIT 1",[&member.id],|r|r.get(0)).optional()?;
        Ok(json!({
            "run_id": member.run_id,
            "member_id": member.id,
            "parent_member_id": parent,
            "member": {"name":member.name,"harness":member.harness,"repo":member.repo,"session_id":member.session_id,"role":member.role},
            "members": members,
            "tasks": tasks,
            "instructions": "Coordina con los miembros de este set. Para consultar otro set, lista coordination_sets_list y envía una pregunta concreta con coordination_cross_set_send; claunch abre una sub sesión del arnés destino cuando está libre y la pone en cola mientras trabaja. Al terminar tu turno llama coordination_turn_finished para liberar la cola. Para delegar implementación, lista ramas con coordination_branches_list y usa coordination_delegate solo cuando el usuario haya pedido explícitamente que uses ese arnés. Comparte solo el contexto escrito para coordinación, nunca historiales privados."
        }))
    }

    fn sets_list(&self, member: &Member) -> anyhow::Result<Value> {
        let mut stmt = self.conn.prepare(
            "SELECT r.id,r.name,count(m.id),sum(CASE WHEN m.role='lead' THEN 1 ELSE 0 END)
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
            "INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,'pending',?8)",
            params![uuid::Uuid::new_v4().to_string(),member.run_id,member.id,target_run,recipient,idem,body,crate::util::now_ms()],
        )?;
        let id: String=self.conn.query_row("SELECT id FROM routed_message WHERE from_run=?1 AND from_member=?2 AND idempotency_key=?3",params![member.run_id,member.id,idem],|r|r.get(0))?;
        let target = self.member_by_id(&target_run, &recipient)?;
        let state = self.activity_state(&recipient)?;
        let launched = if state == "idle" {
            self.dispatch_pending_for_member(&target)?
        } else {
            0
        };
        Ok(
            json!({"request_id":id,"status":if launched>0{"dispatched"}else{"pending"},"delivery":if launched>0{"launched_as_linked_subsession"}else{"queued_until_target_turn_finishes"},"target_state":state}),
        )
    }

    fn member_by_id(&self, run_id: &str, id: &str) -> anyhow::Result<Member> {
        self.conn
            .query_row(
                "SELECT run_id,id,name,harness,repo,session_id,role FROM set_member WHERE run_id=?1 AND id=?2",
                params![run_id, id],
                |r| {
                    Ok(Member {
                        run_id: r.get(0)?,
                        id: r.get(1)?,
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

    fn cross_set_reply(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let request = required_text(args, "request_id", 80)?;
        let body = required_text(args, "message", MAX_MESSAGE)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let (from_run,from_member):(String,String)=self.conn.query_row("SELECT from_run,from_member FROM routed_message WHERE id=?1 AND to_run=?2 AND to_member=?3 AND status IN ('pending','delivered') AND reply_to IS NULL",params![request,member.run_id,member.id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||anyhow::anyhow!("consulta no encontrada, ya respondida o fuera de tu buzón"))?;
        let reply_id = uuid::Uuid::new_v4().to_string();
        self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,reply_to,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'pending',?9)",params![reply_id,member.run_id,member.id,from_run,from_member,request,idem,body,crate::util::now_ms()])?;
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
        Ok(
            json!({"request_id":request,"reply_id":reply_id,"status":"answered","source_state":state,"notified":launched>0}),
        )
    }

    fn members(&self, member: &Member) -> anyhow::Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,name,harness,repo,session_id,role FROM set_member WHERE run_id=?1 ORDER BY ordinal",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            Ok(json!({"member_id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"harness":r.get::<_,String>(2)?,"repo":r.get::<_,String>(3)?,"session_id":r.get::<_,Option<String>>(4)?,"role":r.get::<_,String>(5)?}))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn tasks(&self, member: &Member) -> anyhow::Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id,t.title,t.instructions,t.status,t.assignee_id,m.name,t.created_by,t.created_ms,t.updated_ms
             FROM task t JOIN set_member m ON m.id=t.assignee_id WHERE t.run_id=?1
             ORDER BY t.created_ms,t.id",
        )?;
        let rows = stmt.query_map([&member.run_id], |r| {
            Ok(json!({"task_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"instructions":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?,"assignee_id":r.get::<_,String>(4)?,"assignee":r.get::<_,String>(5)?,"created_by":r.get::<_,String>(6)?,"created_ms":r.get::<_,i64>(7)?,"updated_ms":r.get::<_,i64>(8)?}))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn messages_read(&self, member: &Member, args: &Value) -> anyhow::Result<Value> {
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
            "SELECT id,sender_id,recipient_id,kind,body,created_ms FROM message
             WHERE run_id=?1 AND id>?2 AND (recipient_id IS NULL OR recipient_id=?3 OR sender_id=?3)
             ORDER BY id LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![member.run_id, after, member.id, limit], |r| {
            Ok(json!({"id":r.get::<_,i64>(0)?,"sender_id":r.get::<_,String>(1)?,"recipient_id":r.get::<_,Option<String>>(2)?,"kind":r.get::<_,String>(3)?,"message":r.get::<_,String>(4)?,"created_ms":r.get::<_,i64>(5)?}))
        })?;
        let messages = rows.collect::<Result<Vec<_>, _>>()?;
        let next = messages
            .last()
            .and_then(|m| m.get("id").and_then(Value::as_i64))
            .unwrap_or(after);
        Ok(json!({"messages":messages,"next_after_id":next}))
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

    fn message_send(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let body = required_text(args, "message", MAX_MESSAGE)?;
        let idem = required_text(args, "idempotency_key", 120)?;
        let recipient = args.get("to_member_id").and_then(Value::as_str);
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
            self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?2,?4,?5,?6,'pending',?7)",params![uuid::Uuid::new_v4().to_string(),member.run_id,member.id,recipient_id,route_key,body,crate::util::now_ms()])?;
            let target = self.member_by_id(&member.run_id, recipient_id)?;
            let state = self.activity_state(recipient_id)?;
            let launched = if state == "idle" {
                self.dispatch_pending_for_member(&target)?
            } else {
                0
            };
            delivery =
                json!({"state":if launched>0{"dispatched"}else{"pending"},"target_state":state});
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
        self.conn.execute("INSERT OR IGNORE INTO routed_message(id,from_run,from_member,to_run,to_member,idempotency_key,body,status,created_ms) VALUES (?1,?2,?3,?2,?4,?5,?6,'pending',?7)",params![uuid::Uuid::new_v4().to_string(),member.run_id,member.id,assignee,format!("task:{id}"),format!("Tarea asignada {id}: {title}\n\n{instructions}"),crate::util::now_ms()])?;
        let target = self.member_by_id(&member.run_id, &assignee)?;
        let state = self.activity_state(&assignee)?;
        let launched = if state == "idle" {
            self.dispatch_pending_for_member(&target)?
        } else {
            0
        };
        Ok(
            json!({"task_id":id,"created_or_existing":true,"delivery":if launched>0{"dispatched"}else{"queued"},"assignee_state":state}),
        )
    }

    fn task_update(&mut self, member: &Member, args: &Value) -> anyhow::Result<Value> {
        let id = required_text(args, "task_id", 80)?;
        let status = required_text(args, "status", 20)?;
        if !["todo", "in_progress", "blocked", "done"].contains(&status.as_str()) {
            bail!("status debe ser todo, in_progress, blocked o done");
        }
        let allowed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM task WHERE id=?1 AND run_id=?2 AND (assignee_id=?3 OR assignee_id IN (SELECT parent_member FROM member_link WHERE child_member=?3)))",
            params![id, member.run_id,member.id],
            |r| r.get(0),
        )?;
        if !allowed {
            bail!("solo el responsable puede actualizar esta tarea");
        }
        let note = args.get("note").and_then(Value::as_str).unwrap_or("");
        if note.len() > MAX_MESSAGE {
            bail!("note supera el límite de tamaño");
        }
        let tx = self.conn.transaction()?;
        let now = crate::util::now_ms();
        tx.execute(
            "UPDATE task SET status=?1,updated_ms=?2 WHERE id=?3",
            params![status, now, id],
        )?;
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
    let store = Store::open()?;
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
            } else {
                config.sets.push(set.clone());
                config.save()?;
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
    println!("Propuesta {id}: {decision}.");
    Ok(())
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
}
