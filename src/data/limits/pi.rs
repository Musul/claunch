//! Pi: no tiene límites propios (gasta de los planes de cada proveedor); solo
//! el consumo de hoy, de `message.usage` de sus JSONL. Su coste es una
//! estimación a precio de lista que Pi calcula siempre, también con suscripción.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{AgentState, AgentUsage, Source, Today, Tokens};
use crate::harness::Harness;

/// Líneas más largas que esto (imágenes, salidas enormes) se saltan.
const MAX_LINE: usize = 8 << 20;

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<serde_json::Value>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    timestamp: Option<serde_json::Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    input: Option<f64>,
    output: Option<f64>,
    #[serde(rename = "cacheRead")]
    cache_read: Option<f64>,
    #[serde(rename = "cacheWrite")]
    cache_write: Option<f64>,
    /// Subconjunto de `output` (lo dice el propio tipo de Pi).
    reasoning: Option<f64>,
    cost: Option<Cost>,
}

#[derive(Deserialize)]
struct Cost {
    total: Option<f64>,
}

/// Marca de tiempo en ms: ISO (la de la entrada) o número (la del mensaje).
fn ms(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64().map(|f| f as i64),
        serde_json::Value::String(s) => s
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|t| t.as_millisecond()),
        _ => None,
    }
}

fn count(v: Option<f64>) -> u64 {
    v.filter(|x| x.is_finite() && *x > 0.0)
        .map(|x| x as u64)
        .unwrap_or(0)
}

/// Tokens y coste de una respuesta del asistente de hoy (desde `since`), si lo es.
pub(super) fn pi_line(line: &[u8], since: i64) -> Option<(Tokens, f64)> {
    if line.len() > MAX_LINE || memchr::memmem::find(line, b"\"usage\"").is_none() {
        return None;
    }
    let e: Entry = serde_json::from_slice(line).ok()?;
    let m = e.message.filter(|m| {
        e.kind.as_deref() == Some("message") && m.role.as_deref() == Some("assistant")
    })?;
    let at = e
        .timestamp
        .as_ref()
        .and_then(ms)
        .or_else(|| m.timestamp.as_ref().and_then(ms))?;
    if at < since {
        return None;
    }
    let u = m.usage?;
    // `cacheWrite1h` no se suma: no se sabe si es parte de `cacheWrite`.
    let output = count(u.output);
    let tokens = Tokens {
        fresh_in: count(u.input),
        cache_read: count(u.cache_read),
        cache_write: count(u.cache_write),
        output,
        reasoning: count(u.reasoning).min(output),
    };
    Some((
        tokens,
        u.cost
            .and_then(|c| c.total)
            .filter(|c| c.is_finite())
            .unwrap_or(0.0),
    ))
}

/// Suma las líneas completas de `buf` y devuelve cuántos bytes consumió.
fn sum_lines(buf: &[u8], since: i64, tokens: &mut Tokens, cost: &mut f64) -> usize {
    let mut consumed = 0;
    for nl in memchr::memchr_iter(b'\n', buf) {
        if let Some((t, c)) = pi_line(&buf[consumed..nl], since) {
            tokens.add(&t);
            *cost += c;
        }
        consumed = nl + 1;
    }
    consumed
}

#[derive(Default, Clone)]
struct FileState {
    offset: u64,
    tokens: Tokens,
    cost: f64,
}

/// Lectura incremental: de cada archivo solo lo añadido desde la pasada anterior.
#[derive(Default)]
pub(super) struct Scanner {
    since: i64,
    files: HashMap<PathBuf, FileState>,
}

impl Scanner {
    /// Consumo desde `since` (las 00:00 locales) en estos archivos.
    pub(super) fn today(&mut self, files: &[PathBuf], since: i64) -> Today {
        if since != self.since {
            // Día nuevo: se empieza de cero.
            self.files.clear();
            self.since = since;
        }
        let mut seen = HashMap::new();
        for path in files {
            let Ok(md) = std::fs::metadata(path) else {
                continue;
            };
            // Solo se añaden líneas: un archivo sin tocar desde ayer no tiene nada de hoy.
            if crate::data::sessions::mtime_ms(&md) < since {
                continue;
            }
            let mut st = self
                .files
                .remove(path)
                .filter(|s| s.offset <= md.len())
                .unwrap_or_default();
            if st.offset < md.len()
                && let Ok(mut f) = std::fs::File::open(path)
                && f.seek(SeekFrom::Start(st.offset)).is_ok()
            {
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_ok() {
                    let FileState {
                        offset,
                        tokens,
                        cost,
                    } = &mut st;
                    *offset += sum_lines(&buf, since, tokens, cost) as u64;
                }
            }
            seen.insert(path.clone(), st);
        }
        self.files = seen;
        let mut tokens = Tokens::default();
        let mut cost = 0.0;
        for s in self.files.values() {
            tokens.add(&s.tokens);
            cost += s.cost;
        }
        Today {
            tokens,
            cost_usd: Some(cost),
            cost_estimated: true,
            since_ms: since,
        }
    }

    pub(super) fn state(&mut self, home: &Path, now: i64, since: i64) -> AgentState {
        let today = self.today(&Harness::Pi.units(home), since);
        AgentState::Ready(AgentUsage {
            today: Some(today),
            ..AgentUsage::empty(Harness::Pi, Source::LocalLog, now)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SINCE: i64 = 1_795_000_000_000;

    fn assistant(
        at: serde_json::Value,
        input: u64,
        output: u64,
        reasoning: u64,
        cost: f64,
    ) -> String {
        json!({"type": "message", "id": "m", "timestamp": at, "message": {"role": "assistant", "provider": "demo", "model": "modelo-demo",
            "usage": {"input": input, "output": output, "cacheRead": 1000, "cacheWrite": 10, "reasoning": reasoning,
                "totalTokens": input + output + 1010, "cost": {"input": 0.0, "output": 0.0, "total": cost}}}})
        .to_string()
    }

    fn iso(ms: i64) -> String {
        jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
    }

    #[test]
    fn sums_today_only_with_reasoning_inside_output() {
        let today = assistant(json!(iso(SINCE + 60_000)), 300, 50, 20, 0.25);
        let (t, c) = pi_line(today.as_bytes(), SINCE).unwrap();
        assert_eq!(
            t,
            Tokens {
                fresh_in: 300,
                cache_read: 1000,
                cache_write: 10,
                output: 50,
                reasoning: 20
            }
        );
        assert_eq!((t.fresh(), t.total(), c), (350, 1360, 0.25));
        // Ayer no cuenta; sin marca en la entrada vale la del mensaje (ms).
        assert!(
            pi_line(
                assistant(json!(iso(SINCE - 1)), 1, 1, 0, 0.0).as_bytes(),
                SINCE
            )
            .is_none()
        );
        let by_message = json!({"type": "message", "message": {"role": "assistant", "timestamp": SINCE + 5, "usage": {"input": 7, "output": 1}}}).to_string();
        assert_eq!(pi_line(by_message.as_bytes(), SINCE).unwrap().0.fresh(), 8);
        // Ni el usuario ni otras entradas.
        let user = json!({"type": "message", "timestamp": iso(SINCE + 1), "message": {"role": "user", "usage": {"input": 9}}}).to_string();
        assert!(pi_line(user.as_bytes(), SINCE).is_none());
    }

    #[test]
    fn reads_only_what_was_added() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-pi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sesion.jsonl");
        let a = assistant(json!(iso(SINCE + 1)), 100, 10, 0, 0.5);
        // La última línea, sin terminar, espera a la siguiente pasada.
        std::fs::write(
            &f,
            format!("{}\n{}\n{}", json!({"type": "session"}), a, &a[..30]),
        )
        .unwrap();
        let mut sc = Scanner::default();
        let t = sc.today(std::slice::from_ref(&f), SINCE);
        assert_eq!(
            (t.tokens.fresh(), t.cost_usd, t.cost_estimated, t.since_ms),
            (110, Some(0.5), true, SINCE)
        );
        std::fs::write(
            &f,
            format!("{}\n{}\n{}\n", json!({"type": "session"}), a, a),
        )
        .unwrap();
        assert_eq!(
            sc.today(std::slice::from_ref(&f), SINCE).tokens.fresh(),
            220
        );
        // Otro día: de cero (y este archivo ya no es de hoy).
        assert_eq!(
            sc.today(std::slice::from_ref(&f), SINCE + 400 * 86_400_000)
                .tokens,
            Tokens::default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
