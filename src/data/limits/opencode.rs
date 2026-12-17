//! opencode: el porcentaje exacto del plan Go se lo pregunta claunch al propio
//! opencode (`opencode api experimental.usage.limits`: lo resuelve su servicio
//! con sus credenciales; exige haber iniciado sesión en OpenCode Console). De
//! su base local salen el consumo de hoy y el aviso exacto de «límite
//! alcanzado» (errores `provider.go-limit`). Sin estimaciones: sin Console no
//! hay porcentaje.
//!
//! Privacidad: de la respuesta solo se usan las ventanas y los presupuestos.
//! El workspace (id de organización, nombre, URL) no se guarda ni se registra.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value;

use super::{AgentState, AgentUsage, Source, Today, Tokens, Window, child, fmt, store};
use crate::harness::{Harness, sqlite};

pub(super) const API_TIMEOUT: Duration = Duration::from_secs(20);
const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
/// Hasta dónde se buscan avisos de límite (un mes de plan).
const LIMIT_LOOKBACK: i64 = 31 * DAY;
/// Lo mismo en los mensajes `assistant` (más que la ventana de 5 h, la habitual).
const ASSISTANT_LOOKBACK: i64 = DAY;
/// Solape entre búsquedas: un aviso puede escribirse poco después de crear el mensaje.
const LIMIT_OVERLAP: i64 = 10 * MIN;
/// Espera máxima creíble de un `provider.go-limit` (algo más que un mes de plan).
const MAX_RETRY: i64 = 40 * DAY;

pub(super) const NO_SESSION: &str =
    "sin sesión en OpenCode Console: inicia sesión con «opencode auth login»";

/// Lo que respondió `opencode api experimental.usage.limits`.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Api {
    /// `data: null`: no hay sesión en OpenCode Console.
    NoSession,
    /// `go` puede faltar (Console sin plan Go): entonces no hay ventanas.
    Data {
        windows: Vec<Window>,
        budgets: Vec<String>,
    },
}

/// Primer valor JSON del texto: opencode podría escribir algo antes.
fn first_json(text: &str) -> Option<Value> {
    let at = text.find('{')?;
    serde_json::Deserializer::from_str(&text[at..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

fn meter(go: &Value, key: &str, label: &str, rank: u8) -> Option<Window> {
    let m = go.get(key)?;
    // `percent` es el porcentaje USADO (comprobado con una respuesta real).
    let pct = m.get("percent")?.as_f64()?;
    Some(Window {
        label: label.into(),
        short: label.into(),
        pct: Some(pct),
        resets_ms: m.get("resetsAt").and_then(Value::as_f64).map(|v| v as i64),
        active: true,
        limited: m.get("limited").and_then(Value::as_bool).unwrap_or(false) || pct >= 100.0,
        rank,
    })
}

pub(super) fn parse_opencode_limits(text: &str) -> Result<Api, String> {
    let v = first_json(text).ok_or("opencode api no devolvió JSON")?;
    let data = v
        .get("data")
        .ok_or("respuesta de opencode api inesperada (sin «data»)")?;
    if data.is_null() {
        return Ok(Api::NoSession);
    }
    // `rolling` empieza con el primer uso y dura 5 h; `weekly` reinicia el lunes
    // a las 00:00 UTC; `monthly`, con el periodo de pago.
    let windows = data
        .get("go")
        .filter(|g| g.is_object())
        .map(|go| {
            [
                meter(go, "rolling", "5 h", 0),
                meter(go, "weekly", "semana", 1),
                meter(go, "monthly", "mes", 3),
            ]
            .into_iter()
            .flatten()
            .collect()
        })
        .unwrap_or_default();
    let budgets = data
        .get("budgets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|b| {
                    let spent = b.get("spent")?.as_f64()?;
                    let limit = b.get("limit")?.as_f64()?;
                    Some(format!(
                        "presupuesto: {} de {}",
                        fmt::cost(spent),
                        fmt::cost(limit)
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Api::Data { windows, budgets })
}

/// Consulta `opencode api` con el comando de `Env`. `cwd`: carpeta desde la que
/// se pregunta (la del usuario, como en la prueba real); `scratch`: dónde
/// dejar la salida un momento.
pub(super) fn query(cmd: &[String], cwd: &Path, scratch: &Path) -> Result<Api, String> {
    let (program, mut args) = child::program(cmd).ok_or("sin comando de opencode")?;
    args.extend(["api".to_string(), "experimental.usage.limits".to_string()]);
    let out = child::run(&program, &args, cwd, scratch, API_TIMEOUT)
        .map_err(|e| e.describe("opencode api", API_TIMEOUT))?;
    match out.code {
        Some(0) => parse_opencode_limits(&out.stdout),
        Some(c) => Err(format!("opencode api terminó con código {c}")),
        None => Err("opencode api terminó sin código de salida".into()),
    }
}

/// Consumo desde `since` (las 00:00 locales), subagentes incluidos (son
/// sesiones hijas con sus propios mensajes). Se repite el día entero en cada
/// pasada: hay respuestas que se completan mucho después de crearse.
pub(super) fn today(conn: &Connection, since: i64) -> rusqlite::Result<Today> {
    // `json_valid` primero: un `data` cortado haría fallar toda la consulta.
    let sql = "SELECT TOTAL(json_extract(data, '$.tokens.input')), TOTAL(json_extract(data, '$.tokens.output')),
                      TOTAL(json_extract(data, '$.tokens.reasoning')), TOTAL(json_extract(data, '$.tokens.cache.read')),
                      TOTAL(json_extract(data, '$.tokens.cache.write')), TOTAL(json_extract(data, '$.cost'))
               FROM session_message WHERE type = 'assistant' AND time_created >= ?1 AND json_valid(data)";
    let v: [f64; 6] = conn.query_row(sql, [since], |r| {
        Ok([
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ])
    })?;
    let n = |x: f64| {
        if x.is_finite() && x > 0.0 {
            x as u64
        } else {
            0
        }
    };
    // En opencode el razonamiento va aparte de la salida: se suma para normalizar.
    let tokens = Tokens {
        fresh_in: n(v[0]),
        cache_read: n(v[3]),
        cache_write: n(v[4]),
        output: n(v[1]) + n(v[2]),
        reasoning: n(v[2]),
    };
    Ok(Today {
        tokens,
        cost_usd: Some(v[5].max(0.0)),
        cost_estimated: false,
        since_ms: since,
    })
}

/// Un `provider.go-limit`: cuándo se puede volver y de qué ventana es.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct GoLimit {
    pub created_ms: i64,
    pub reset_ms: i64,
    pub limit_name: Option<String>,
}

/// El aviso de límite más reciente: en mensajes `idle` desde `from` y en
/// `assistant` desde `assistant_from`. El error queda en los dos (el `idle`,
/// un instante después), pero los `assistant` llevan toda la respuesta y
/// recorrer un mes de ellos cuesta segundos: basta con mirarlos de cerca.
pub(super) fn go_limit(
    conn: &Connection,
    from: i64,
    assistant_from: i64,
) -> rusqlite::Result<Option<GoLimit>> {
    // `instr` descarta casi todas las filas sin analizar su JSON.
    let sql = "SELECT time_created, json_extract(data, '$.error.retryAfterMs'), json_extract(data, '$.error.response.body')
               FROM session_message
               WHERE time_created >= ?1 AND (type = 'idle' OR (type = 'assistant' AND time_created >= ?2))
                 AND instr(data, 'provider.go-limit') > 0 AND json_valid(data) AND json_extract(data, '$.error.type') = 'provider.go-limit'
               ORDER BY time_created DESC LIMIT 1";
    // El primer filtro va por el índice de `time_created`.
    let row = conn.query_row(sql, [from, assistant_from.max(from)], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<f64>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    });
    let (created, retry, body) = match row {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => return Err(e),
    };
    // Ninguna ventana dura más que el mes del plan: una espera mayor es un dato roto
    // (y sumarla tal cual desbordaría y tumbaría el hilo de límites).
    let Some(retry) = retry.filter(|r| r.is_finite() && (0.0..=MAX_RETRY as f64).contains(r))
    else {
        return Ok(None);
    };
    // Del cuerpo del error solo interesa el nombre de la ventana (no el workspace).
    let limit_name = body
        .and_then(|b| serde_json::from_str::<Value>(&b).ok())
        .and_then(|v| {
            v.pointer("/metadata/limitName")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    Ok(Some(GoLimit {
        created_ms: created,
        reset_ms: created.saturating_add(retry as i64),
        limit_name,
    }))
}

/// Rango de la ventana de un `limitName`. Solo «5 hour» está visto en un caso
/// real; con otro nombre solo se muestra el aviso.
fn limit_rank(name: &str) -> Option<u8> {
    let n = name.trim().to_ascii_lowercase();
    (n == "5 hour" || n == "5 hours" || n == "5h").then_some(0)
}

/// Lo que se sabe de opencode entre pasadas: el último resultado bueno de
/// `opencode api` (también el guardado en disco) y lo leído de la base local.
pub(super) struct Tracker {
    dir: PathBuf,
    api: Option<AgentUsage>,
    api_note: Option<String>,
    pub running: bool,
    today: Option<Today>,
    local_note: Option<String>,
    limit: Option<GoLimit>,
    /// Hasta dónde se buscaron avisos de límite.
    scanned_to: Option<i64>,
}

impl Tracker {
    pub(super) fn new(dir: &Path) -> Tracker {
        Tracker {
            dir: dir.to_path_buf(),
            api: store::load(dir, Harness::Opencode),
            api_note: None,
            running: false,
            today: None,
            local_note: None,
            limit: None,
            scanned_to: None,
        }
    }

    /// Relee la base (`db`, la de `Harness::Opencode.units`; `None` si no
    /// existe): consumo de hoy y avisos de límite nuevos. Devuelve el fallo
    /// para el log cuando es nuevo: lo registra quien llama (así las pruebas
    /// no escriben en el log real).
    #[must_use]
    pub(super) fn refresh_local(
        &mut self,
        db: Option<&Path>,
        now: i64,
        since: i64,
    ) -> Option<String> {
        let Some(db) = db else {
            self.today = None;
            self.local_note = None;
            return None;
        };
        let read = sqlite::open_readonly(db).and_then(|conn| {
            let today = today(&conn, since)?;
            let from = self
                .scanned_to
                .map_or(now - LIMIT_LOOKBACK, |t| t - LIMIT_OVERLAP);
            let found = go_limit(&conn, from, from.max(now - ASSISTANT_LOOKBACK))?;
            Ok((today, found))
        });
        match read {
            Ok((today, found)) => {
                self.today = Some(today);
                self.local_note = None;
                self.scanned_to = Some(now);
                if let Some(f) = found
                    && self
                        .limit
                        .as_ref()
                        .is_none_or(|l| l.created_ms <= f.created_ms)
                {
                    self.limit = Some(f);
                }
                None
            }
            Err(e) => {
                // `e` es de SQLite: no lleva contenido de mensajes.
                let note = format!("no se pudo leer la base de opencode ({e})");
                let new = self.local_note.as_ref() != Some(&note);
                self.local_note = Some(note.clone());
                new.then_some(note)
            }
        }
    }

    /// Resultado de `opencode api`. El bueno se guarda (solo ventanas y
    /// presupuestos); un fallo conserva el último dato y explica el motivo.
    /// Devuelve el fallo para el log cuando es nuevo (lo registra quien llama).
    #[must_use]
    pub(super) fn api_done(&mut self, result: Result<Api, String>, now: i64) -> Option<String> {
        self.running = false;
        match result {
            Ok(Api::Data { windows, budgets }) => {
                let u = AgentUsage {
                    plan: (!windows.is_empty()).then(|| "Go".to_string()),
                    windows,
                    budgets,
                    ..AgentUsage::empty(Harness::Opencode, Source::AgentCli, now)
                };
                store::save(&self.dir, &u, now);
                self.api_note = u
                    .windows
                    .is_empty()
                    .then(|| "OpenCode Console sin plan Go: no hay ventanas de uso".to_string());
                self.api = Some(u);
                None
            }
            Ok(Api::NoSession) => {
                // Sin sesión, las ventanas guardadas ya no son de nadie.
                store::clear(&self.dir, Harness::Opencode);
                self.api = None;
                self.api_note = Some(NO_SESSION.into());
                None
            }
            Err(reason) => {
                let new = self.api_note.as_ref() != Some(&reason);
                self.api_note = Some(reason.clone());
                new.then_some(reason)
            }
        }
    }

    /// El estado que se muestra: ventanas de la API, consumo y aviso de la base.
    pub(super) fn state(&self, now: i64) -> AgentState {
        let api = self
            .api
            .clone()
            .unwrap_or_else(|| AgentUsage::empty(Harness::Opencode, Source::LocalDb, now));
        let mut u = AgentUsage {
            today: self.today.clone(),
            fetched_ms: now,
            ..api
        };
        if let Some(l) = self.limit.as_ref().filter(|l| l.reset_ms > now) {
            u.notice = Some(format!(
                "límite alcanzado · {}",
                fmt::back_at(l.reset_ms, now)
            ));
            u.limit_until = Some(l.reset_ms);
            if let Some(rank) = l.limit_name.as_deref().and_then(limit_rank)
                && let Some(w) = u.windows.iter_mut().find(|w| w.rank == rank)
            {
                w.limited = true;
            }
        }
        u.notes
            .extend(self.api_note.iter().chain(&self.local_note).cloned());
        let has_data = !u.windows.is_empty() || u.today.is_some() || u.notice.is_some();
        if self.running {
            AgentState::Loading {
                last: has_data.then_some(u),
            }
        } else if has_data {
            AgentState::Ready(u)
        } else {
            let reason = self
                .api_note
                .clone()
                .or_else(|| self.local_note.clone())
                .unwrap_or_else(|| "opencode no tiene datos de uso".into());
            AgentState::NoData { reason, last: None }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_000_000_000;

    #[test]
    fn limits_answer_without_session_with_go_and_garbage() {
        let none = r#"{"location":{"directory":"C:\\Users\\demo"},"data":null}"#;
        assert_eq!(parse_opencode_limits(none), Ok(Api::NoSession));
        // Identificadores inventados: el workspace no se usa para nada.
        let go = r#"aviso previo {"location":{"directory":"/home/demo"},
            "data":{"workspace":{"id":"org_INVENTADO0000","name":"Demo","usageURL":"https://example.invalid/org_INVENTADO0000"},
                    "go":{"rolling":{"percent":1,"limited":false,"resetsAt":1795127578000},
                          "weekly":{"percent":78,"limited":false,"resetsAt":1795392000000},
                          "monthly":{"percent":100,"limited":true,"resetsAt":1796081080000}},
                    "budgets":[{"id":"b1","limit":20,"spent":3.5,"scope":"each","per":"set"}]}} y algo detrás"#;
        let Ok(Api::Data { windows, budgets }) = parse_opencode_limits(go) else {
            panic!()
        };
        let got: Vec<(&str, Option<f64>, u8, bool)> = windows
            .iter()
            .map(|w| (w.label.as_str(), w.pct, w.rank, w.limited))
            .collect();
        assert_eq!(
            got,
            [
                ("5 h", Some(1.0), 0, false),
                ("semana", Some(78.0), 1, false),
                ("mes", Some(100.0), 3, true)
            ]
        );
        assert_eq!(windows[0].resets_ms, Some(1795127578000));
        assert_eq!(budgets, ["presupuesto: $3,50 de $20"]);
        // Console sin Go: sin ventanas.
        assert_eq!(
            parse_opencode_limits(r#"{"data":{"workspace":{},"budgets":[]}}"#),
            Ok(Api::Data {
                windows: vec![],
                budgets: vec![]
            })
        );
        assert!(parse_opencode_limits("Error: no hay servicio").is_err());
        assert!(parse_opencode_limits(r#"{"otra":1}"#).is_err());
        assert!(parse_opencode_limits("{roto").is_err());
    }

    #[test]
    fn the_saved_answer_never_carries_the_workspace() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-opencode-guardado-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let go = r#"{"data":{"workspace":{"id":"org_INVENTADO0000","name":"Demo","usageURL":"https://example.invalid/org_INVENTADO0000"},
            "go":{"rolling":{"percent":40,"limited":false,"resetsAt":1795127578000}},"budgets":[]}}"#;
        let mut t = Tracker::new(&dir);
        assert_eq!(t.api_done(parse_opencode_limits(go), NOW), None);
        let saved = std::fs::read_to_string(dir.join("opencode.json")).unwrap();
        assert!(
            !saved.contains("workspace") && !saved.contains("org_") && !saved.contains("Demo"),
            "{saved}"
        );
        // Otra ventana de claunch lo lee al arrancar.
        let t2 = Tracker::new(&dir);
        let AgentState::Ready(u) = t2.state(NOW) else {
            panic!()
        };
        assert_eq!(u.windows[0].pct, Some(40.0));
        // Un fallo conserva el dato y explica el motivo (al log, solo la primera vez); sin sesión lo quita.
        let slow = "opencode api no respondió en 20 s";
        assert_eq!(t.api_done(Err(slow.into()), NOW).as_deref(), Some(slow));
        assert_eq!(t.api_done(Err(slow.into()), NOW), None);
        let AgentState::Ready(u) = t.state(NOW) else {
            panic!()
        };
        assert_eq!(
            (u.windows.len(), u.notes.as_slice()),
            (1, &[slow.to_string()][..])
        );
        assert_eq!(t.api_done(Ok(Api::NoSession), NOW), None);
        assert_eq!(
            t.state(NOW),
            AgentState::NoData {
                reason: NO_SESSION.into(),
                last: None
            }
        );
        assert!(Tracker::new(&dir).api.is_none(), "ni tras reiniciar");
        t.running = true;
        assert_eq!(t.state(NOW), AgentState::Loading { last: None });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Base temporal con el esquema de `session_message` (contenido inventado).
    fn db(name: &str) -> (PathBuf, Connection) {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-opencode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = Connection::open(dir.join("opencode.db")).unwrap();
        c.execute_batch(
            "CREATE TABLE `session_message` (`id` text PRIMARY KEY, `session_id` text NOT NULL, `type` text NOT NULL, `seq` integer NOT NULL,
               `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `data` text NOT NULL);
             CREATE INDEX `session_message_time_created_idx` ON `session_message` (`time_created`);",
        )
        .unwrap();
        (dir, c)
    }

    fn insert(c: &Connection, id: &str, kind: &str, at: i64, data: &str) {
        c.execute(
            "INSERT INTO session_message VALUES (?1, 's', ?2, 1, ?3, ?3, ?4)",
            rusqlite::params![id, kind, at, data],
        )
        .unwrap();
    }

    fn reply(input: u64, output: u64, reasoning: u64, read: u64, cost: f64) -> String {
        format!(
            r#"{{"agent":"build","model":{{"id":"modelo-demo","providerID":"demo"}},"cost":{cost},"tokens":{{"input":{input},"output":{output},"reasoning":{reasoning},"cache":{{"read":{read},"write":0}}}}}}"#
        )
    }

    fn limit_error(retry_ms: i64) -> String {
        format!(
            r#"{{"error":{{"type":"provider.go-limit","status":429,"message":"límite","retryAfterMs":{retry_ms},
                "response":{{"body":"{{\"type\":\"error\",\"error\":{{\"type\":\"GoUsageLimitError\"}},\"metadata\":{{\"workspace\":\"wrk_INVENTADO\",\"limitName\":\"5 hour\"}}}}"}}}}}}"#
        )
    }

    #[test]
    fn local_base_gives_today_and_the_limit_notice() {
        let (dir, c) = db("local");
        let since = NOW - 3_600_000;
        insert(
            &c,
            "a1",
            "assistant",
            since + 10,
            &reply(100, 20, 30, 5000, 0.10),
        );
        insert(
            &c,
            "a2",
            "assistant",
            since + 20,
            &reply(50, 10, 0, 1000, 0.0),
        );
        insert(
            &c,
            "a0",
            "assistant",
            since - 10,
            &reply(9999, 9999, 0, 0, 9.0),
        ); // de ayer
        insert(&c, "u1", "user", since + 30, r#"{"text":"hola"}"#);
        insert(&c, "x1", "assistant", since + 40, "{roto");
        // Un aviso ya vencido (de hace dos días) y uno vigente.
        insert(&c, "e0", "idle", NOW - 2 * DAY, &limit_error(3_600_000));
        insert(
            &c,
            "e1",
            "assistant",
            NOW - 60_000,
            &limit_error(2 * 3_600_000),
        );
        let t = today(&c, since).unwrap();
        assert_eq!(
            t.tokens,
            Tokens {
                fresh_in: 150,
                cache_read: 6000,
                cache_write: 0,
                output: 60,
                reasoning: 30
            }
        );
        assert!((t.cost_usd.unwrap() - 0.10).abs() < 1e-9 && !t.cost_estimated);
        let l = go_limit(&c, NOW - LIMIT_LOOKBACK, NOW - DAY)
            .unwrap()
            .unwrap();
        assert_eq!(
            (l.created_ms, l.reset_ms, l.limit_name.as_deref()),
            (NOW - 60_000, NOW - 60_000 + 2 * 3_600_000, Some("5 hour"))
        );
        assert_eq!(go_limit(&c, NOW, NOW).unwrap(), None);
        // Los `idle` se miran más atrás que los `assistant`.
        assert_eq!(
            go_limit(&c, NOW - LIMIT_LOOKBACK, NOW)
                .unwrap()
                .map(|l| l.created_ms),
            Some(NOW - 2 * DAY)
        );
        assert_eq!(go_limit(&c, NOW - DAY, NOW).unwrap(), None);

        let mut tr = Tracker::new(&dir.join("usage"));
        assert_eq!(
            tr.refresh_local(Some(&dir.join("opencode.db")), NOW, since),
            None
        );
        let window = Window {
            label: "5 h".into(),
            short: "5 h".into(),
            pct: Some(99.0),
            resets_ms: Some(NOW + DAY),
            active: true,
            limited: false,
            rank: 0,
        };
        assert_eq!(
            tr.api_done(
                Ok(Api::Data {
                    windows: vec![window],
                    budgets: vec![]
                }),
                NOW
            ),
            None
        );
        let AgentState::Ready(u) = tr.state(NOW) else {
            panic!()
        };
        assert_eq!(u.limit_until, Some(NOW - 60_000 + 2 * 3_600_000));
        assert!(
            u.notice
                .as_deref()
                .unwrap()
                .starts_with("límite alcanzado · vuelve a las ")
        );
        assert!(u.windows[0].limited, "el aviso marca la ventana de 5 h");
        assert_eq!(u.today.as_ref().unwrap().tokens.fresh(), 210);
        // Vencido el aviso, desaparece.
        let AgentState::Ready(u) = tr.state(NOW + 3 * 3_600_000) else {
            panic!()
        };
        assert!(u.notice.is_none() && u.limit_until.is_none());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_absurd_wait_is_ignored_without_overflowing() {
        let (dir, c) = db("absurdo");
        insert(
            &c,
            "e1",
            "idle",
            NOW - MIN,
            r#"{"error":{"type":"provider.go-limit","retryAfterMs":1e300}}"#,
        );
        assert_eq!(go_limit(&c, NOW - DAY, NOW - DAY).unwrap(), None);
        // Más de un mes de plan tampoco es creíble.
        insert(&c, "e2", "idle", NOW, &limit_error(41 * DAY));
        assert_eq!(go_limit(&c, NOW - DAY, NOW - DAY).unwrap(), None);
        insert(&c, "e3", "idle", NOW + 1, &limit_error(30 * DAY));
        assert_eq!(
            go_limit(&c, NOW - DAY, NOW - DAY)
                .unwrap()
                .map(|l| l.reset_ms),
            Some(NOW + 1 + 30 * DAY)
        );
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
