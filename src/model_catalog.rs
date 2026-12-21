//! Descubrimiento acotado de modelos disponibles en cada arnés.
//!
//! Se ejecuta fuera del hilo de la TUI. Si el arnés no responde, la vista
//! conserva los modelos vistos en sesiones y los predeterminados locales.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::{Value, json};

use crate::harness::Harness;

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub value: String,
    pub label: String,
}

pub type ModelCatalogResult = Result<Vec<ModelChoice>, String>;

pub fn spawn(harness: Harness, cwd: &Path) -> Receiver<ModelCatalogResult> {
    let (tx, rx) = mpsc::channel();
    let cwd = cwd.to_path_buf();
    let _ = thread::Builder::new()
        .name(format!("claunch-model-catalog-{}", harness.id()))
        .spawn(move || {
            let result = discover(harness, &cwd).map_err(|error| format!("{error:#}"));
            let _ = tx.send(result);
        });
    rx
}

fn discover(harness: Harness, cwd: &Path) -> anyhow::Result<Vec<ModelChoice>> {
    let program = harness
        .locate()
        .with_context(|| format!("no se encontró {}", harness.info().program))?;
    let choices = match harness {
        Harness::Codex => codex_models(&program, cwd)?,
        Harness::Opencode => {
            let output = run_bounded(&program, &["models"], cwd)?;
            parse_text_models(&output, false)
        }
        Harness::Pi => {
            let output = run_bounded(&program, &["--list-models"], cwd)?;
            parse_text_models(&output, false)
        }
        Harness::Antigravity => {
            let output = run_bounded(&program, &["models"], cwd)?;
            parse_antigravity_models(&output)
        }
        Harness::Claude => Vec::new(),
    };
    if choices.is_empty() {
        bail!("el arnés no devolvió modelos disponibles");
    }
    Ok(choices)
}

fn resolve(program: &Path, args: &[String]) -> (std::path::PathBuf, Vec<String>) {
    if let Some(real) = crate::paths::resolve_npm_shim(program)
        && let Some((first, prefix)) = real.split_first()
    {
        let mut resolved = prefix.to_vec();
        resolved.extend(args.iter().cloned());
        return (std::path::PathBuf::from(first), resolved);
    }
    (program.to_path_buf(), args.to_vec())
}

fn run_bounded(program: &Path, args: &[&str], cwd: &Path) -> anyhow::Result<String> {
    let base: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let (program, args) = resolve(program, &base);
    let mut child = Command::new(&program)
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("no se pudo ejecutar {}", program.display()))?;
    let stdout = child.stdout.take().context("stdout no disponible")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take((MAX_OUTPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timeout consultando modelos de {}", program.display());
        }
        thread::sleep(Duration::from_millis(25));
    }
    let status = child.wait()?;
    anyhow::ensure!(
        status.success(),
        "{} terminó con {status}",
        program.display()
    );
    let bytes = rx
        .recv_timeout(Duration::from_millis(500))
        .context("timeout leyendo el catálogo de modelos")??;
    anyhow::ensure!(
        bytes.len() <= MAX_OUTPUT,
        "catálogo de modelos demasiado grande"
    );
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn codex_models(program: &Path, cwd: &Path) -> anyhow::Result<Vec<ModelChoice>> {
    let base = vec![
        "app-server".to_string(),
        "--listen".to_string(),
        "stdio://".to_string(),
    ];
    let (program, args) = resolve(program, &base);
    let mut child = Command::new(&program)
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("no se pudo iniciar {} app-server", program.display()))?;
    let mut input = child.stdin.take().context("stdin no disponible")?;
    let stdout = child.stdout.take().context("stdout no disponible")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let result = (|| {
        write_rpc(
            &mut input,
            json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": {"name": "claunch-model-picker", "version": env!("CARGO_PKG_VERSION")},
                    "capabilities": {"experimentalApi": true}
                }
            }),
        )?;
        let _ = rpc_result(&rx, 1)?;
        write_rpc(&mut input, json!({"method":"initialized","params":{}}))?;
        write_rpc(
            &mut input,
            json!({
                "id": 2,
                "method": "model/list",
                "params": {"limit": 100, "includeHidden": false}
            }),
        )?;
        let response = rpc_result(&rx, 2)?;
        let models = response
            .pointer("/result/data")
            .and_then(Value::as_array)
            .context("model/list no devolvió result.data")?;
        Ok(models
            .iter()
            .filter(|model| model.get("hidden").and_then(Value::as_bool) != Some(true))
            .filter_map(|model| {
                let value = model
                    .get("id")
                    .or_else(|| model.get("model"))
                    .and_then(Value::as_str)?
                    .trim();
                if value.is_empty() {
                    return None;
                }
                let label = model
                    .get("displayName")
                    .and_then(Value::as_str)
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or(value);
                Some(ModelChoice {
                    value: value.to_string(),
                    label: label.to_string(),
                })
            })
            .collect())
    })();
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn write_rpc(input: &mut impl Write, request: Value) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *input, &request)?;
    input.write_all(b"\n")?;
    input.flush()?;
    Ok(())
}

fn rpc_result(rx: &Receiver<String>, id: u64) -> anyhow::Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("timeout esperando model/list de Codex");
        }
        let line = match rx.recv_timeout(remaining) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => bail!("timeout esperando model/list de Codex"),
            Err(RecvTimeoutError::Disconnected) => bail!("Codex app-server cerró stdout"),
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("id").and_then(Value::as_u64) == Some(id) {
            if let Some(error) = value.get("error") {
                bail!("app-server rechazó model/list: {error}");
            }
            return Ok(value);
        }
    }
}

fn parse_text_models(output: &str, allow_unqualified: bool) -> Vec<ModelChoice> {
    let mut found = Vec::<ModelChoice>::new();
    for line in output.lines() {
        let clean = strip_ansi(line);
        for token in clean.split_whitespace() {
            let token = token
                .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && !"._:/#-".contains(ch));
            let candidate = token.contains('/')
                || (allow_unqualified
                    && token.len() > 3
                    && token.chars().any(|ch| ch.is_ascii_digit())
                    && token
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || "._:-".contains(ch)));
            if !candidate || token.is_empty() || token.len() > 200 {
                continue;
            }
            if !found.iter().any(|choice| choice.value == token) {
                found.push(ModelChoice {
                    value: token.to_string(),
                    label: token.to_string(),
                });
            }
        }
    }
    found
}

/// `agy models` prints a stable two-column list: model slug, then display
/// label. Keep the full slug as the selectable value and the account-facing
/// label for the picker (notably for Orchestrator models, whose ids need not
/// contain a version number).
fn parse_antigravity_models(output: &str) -> Vec<ModelChoice> {
    let mut found = Vec::new();
    for line in output.lines() {
        let clean = strip_ansi(line);
        let Some((raw_value, raw_label)) = clean.split_once("  ") else {
            continue;
        };
        let value = raw_value.trim();
        let label = raw_label.trim();
        if value.is_empty()
            || label.is_empty()
            || value.len() > 200
            || !value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
        {
            continue;
        }
        if !found
            .iter()
            .any(|choice: &ModelChoice| choice.value == value)
        {
            found.push(ModelChoice {
                value: value.to_string(),
                label: label.to_string(),
            });
        }
    }
    found
}

fn strip_ansi(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.next_if_eq(&'[').is_some() {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else {
            result.push(ch);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_models_and_ignores_noise() {
        let output = "\x1b[32mopenai/gpt-5.5\x1b[0m  anthropic/claude-sonnet-5-5\n\
                      proveedor/modelo#alta  short  version-1.2\n(sin modelos)";
        let models = parse_text_models(output, false);
        let values: Vec<_> = models.iter().map(|m| m.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "openai/gpt-5.5",
                "anthropic/claude-sonnet-5-5",
                "proveedor/modelo#alta"
            ]
        );
        assert_eq!(models[1].label, "anthropic/claude-sonnet-5-5");
    }

    #[test]
    fn parses_antigravity_two_column_list() {
        let output = "gemini-3.8-flash-high  Gemini 3.8 Flash High\ngemini-3.8-pro   Gemini 3.8 Pro\n";
        let models = parse_antigravity_models(output);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].value, "gemini-3.8-flash-high");
        assert_eq!(models[0].label, "Gemini 3.8 Flash High");
        // Repetidos y ruido se descartan.
        let dup = parse_antigravity_models("modelo  Etiqueta\nmodelo  Otra\nsin etiqueta\n");
        assert_eq!(dup.len(), 1);
        assert_eq!(dup[0].label, "Etiqueta");
    }
}
