//! Integraciones opt-in de claunch.
//!
//! Todo lo que toque la configuración de los agentes o requiera credenciales
//! vive detrás de un comando explícito o del modal «Integraciones» de la TUI.
//! `claunch setup` no instala nada aquí: este módulo solo actúa cuando la
//! persona lo confirma.
//!
//! La primera integración es Agent Intercom (`agent-intercom-hub`), un proyecto
//! aparte. claunch puede conectarse a un hub ya existente o ejecutar uno local,
//! y usa su instalador oficial para configurar los clientes seleccionados. Antes
//! de tocar archivos guarda una instantánea para poder revertir exactamente esos
//! cambios.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{SessionSet, SetEntry};
use crate::harness::Harness;

pub const AGENT_INTERCOM_REPO_URL: &str = "https://github.com/Musul/agent-intercom-hub.git";
const REPO_ENV: &str = "CLAUNCH_AGENT_INTERCOM_REPO";
const LOCAL_AGENT_ID: &str = "claunch-local";
const LOCAL_SCOPE: &str = "claunch";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    hub_url: Option<String>,
    #[serde(default)]
    local_port: Option<u16>,
    #[serde(default)]
    local_pid: Option<u32>,
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    installed: Option<Installed>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Installed {
    clients: Vec<String>,
    snapshot: String,
    installed_ms: i64,
}

#[derive(Debug, Clone)]
pub struct AgentIntercomStatus {
    pub configured: bool,
    pub has_hub: bool,
    pub hub_url: Option<String>,
    pub local_running: bool,
    pub local_port: Option<u16>,
    pub repo_ready: bool,
    pub repo_path: PathBuf,
    pub node_version: Option<String>,
    pub node_ok: bool,
    pub installed_clients: Vec<String>,
    pub snapshot_available: bool,
    pub key_present: bool,
    pub available_clients: Vec<Harness>,
}

fn base_dir() -> PathBuf {
    crate::paths::data_dir()
        .join("integrations")
        .join("agent-intercom")
}

fn state_path() -> PathBuf {
    base_dir().join("state.json")
}

fn key_path() -> PathBuf {
    base_dir().join("agent.key")
}

fn default_repo_path() -> PathBuf {
    base_dir().join("repo")
}

fn db_path() -> PathBuf {
    base_dir().join("intercom.db")
}

fn log_path() -> PathBuf {
    base_dir().join("hub.log")
}

fn provisioned_sets_path() -> PathBuf {
    base_dir().join("provisioned_sets.json")
}

/// Mapa privado (0600) de sets que claunch creó en el hub local: nombre del
/// set de claunch → id/nombre del set del hub. Los tokens de miembro son de un
/// solo uso y no se guardan aquí.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct ProvisionedSets {
    #[serde(default)]
    sets: BTreeMap<String, ProvisionedSet>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ProvisionedSet {
    set_id: String,
    #[serde(default)]
    set_name: String,
    #[serde(default)]
    created_ms: i64,
}

fn load_provisioned_sets() -> ProvisionedSets {
    let path = provisioned_sets_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return ProvisionedSets::default();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        crate::warn_log!(
            "integraciones: sets provisionados ilegibles en {}: {e}",
            path.display()
        );
        ProvisionedSets::default()
    })
}

fn save_provisioned_sets(sets: &ProvisionedSets) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(sets)?;
    write_private(&provisioned_sets_path(), &bytes)
}

fn load_state() -> State {
    let path = state_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return State::default();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        crate::warn_log!("integraciones: estado ilegible en {}: {e}", path.display());
        State::default()
    })
}

fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true).mode(0o600);
        let mut file = opts
            .open(path)
            .with_context(|| format!("no se pudo escribir {}", path.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        return Ok(());
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes).with_context(|| format!("no se pudo escribir {}", path.display()))
    }
}

fn save_state(state: &State) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    write_private(&state_path(), &bytes)
}

fn load_key() -> Option<String> {
    let text = fs::read_to_string(key_path()).ok()?;
    let key = text.trim().to_string();
    (!key.is_empty()).then_some(key)
}

fn save_key(key: &str) -> anyhow::Result<()> {
    write_private(&key_path(), key.trim().as_bytes())
}

fn repo_ready(path: &Path) -> bool {
    path.join("src/server.ts").is_file()
        && path
            .join("skill/agent-intercom/scripts/install.mjs")
            .is_file()
}

fn repo_path(state: &State) -> PathBuf {
    if let Some(value) = std::env::var_os(REPO_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(value);
    }
    state
        .repo_path
        .as_deref()
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_repo_path)
}

fn normalize_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("falta la URL del hub");
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        bail!("la URL del hub debe empezar por http:// o https://");
    }
    let mut url = trimmed.trim_end_matches('/').to_string();
    if url.len() > 4 && url.to_ascii_lowercase().ends_with("/mcp") {
        url.truncate(url.len() - 4);
    }
    url = url.trim_end_matches('/').to_string();
    if url.is_empty() || url == "http:/" || url == "https:/" || url.ends_with("://") {
        bail!("la URL del hub no es válida");
    }
    Ok(url)
}

pub fn normalize_hub_url(raw: &str) -> anyhow::Result<String> {
    normalize_url(raw)
}

fn parse_join_link(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let (base, fragment) = trimmed.split_once('#')?;
    let token = fragment.trim();
    if !token.starts_with("aii_") {
        return None;
    }
    let base = base.trim_end_matches('/');
    let origin = base.strip_suffix("/join").unwrap_or(base);
    let origin = normalize_url(origin).ok()?;
    Some((origin, token.to_string()))
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("claunch/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn health_ok(url: &str) -> bool {
    let agent = http_agent(Duration::from_millis(700));
    match agent.get(&format!("{url}/healthz")).call() {
        Ok(response) => response.status().as_u16() == 200,
        Err(_) => false,
    }
}

fn verify_key(url: &str, key: &str) -> anyhow::Result<()> {
    let agent = http_agent(Duration::from_secs(8));
    let response = agent
        .get(&format!("{url}/v1/tools"))
        .header("Authorization", &format!("Bearer {key}"))
        .header("Accept", "application/json")
        .call()
        .map_err(|_| anyhow!("no se pudo conectar con el hub en {url}"))?;
    match response.status().as_u16() {
        200 => Ok(()),
        401 | 403 => bail!(
            "el hub rechazó la clave (HTTP {})",
            response.status().as_u16()
        ),
        code => bail!("el hub respondió HTTP {code} al comprobar la clave"),
    }
}

fn exchange_invite(origin: &str, token: &str) -> anyhow::Result<String> {
    let agent = http_agent(Duration::from_secs(15));
    let body = serde_json::to_vec(&serde_json::json!({ "token": token }))?;
    let mut response = agent
        .post(&format!("{origin}/v1/join"))
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|_| anyhow!("no se pudo contactar con {origin} para canjear la invitación"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status != 200 || value.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("respuesta inesperada");
        bail!("la invitación no sirvió: {message}");
    }
    let key = value
        .pointer("/result/key")
        .and_then(Value::as_str)
        .filter(|k| k.starts_with("aik_"))
        .context("el hub no devolvió una clave válida al canjear la invitación")?;
    Ok(key.to_string())
}

fn node_version() -> Option<(String, u32)> {
    let output = Command::new("node").arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let clean = text.trim_start_matches('v');
    let major = clean.split('.').next()?.parse::<u32>().ok()?;
    Some((text, major))
}

fn available_clients() -> Vec<Harness> {
    Harness::ALL
        .into_iter()
        .filter(|h| crate::paths::which(h.info().program).is_some())
        .collect()
}

pub fn agent_intercom_status() -> AgentIntercomStatus {
    let state = load_state();
    let repo = repo_path(&state);
    let node = node_version();
    let local_url = state
        .local_port
        .map(|port| format!("http://127.0.0.1:{port}"));
    let local_running = local_url.as_deref().is_some_and(health_ok);
    let hub_url = state.hub_url.clone();
    let key_present = load_key().is_some();
    let points_to_stopped_local = !local_running
        && hub_url
            .as_deref()
            .zip(state.local_port)
            .is_some_and(|(url, port)| url == format!("http://127.0.0.1:{port}"));
    let configured = hub_url.is_some() && key_present && !points_to_stopped_local;
    let has_hub = hub_url.is_some() && key_present;
    let snapshot_available = state
        .installed
        .as_ref()
        .is_some_and(|installed| Path::new(&installed.snapshot).is_dir());
    AgentIntercomStatus {
        configured,
        hub_url,
        local_running,
        local_port: state.local_port,
        repo_ready: repo_ready(&repo),
        repo_path: repo,
        node_ok: node.as_ref().is_some_and(|(_, major)| *major >= 24),
        node_version: node.map(|(version, _)| version),
        installed_clients: state
            .installed
            .as_ref()
            .map(|installed| installed.clients.clone())
            .unwrap_or_default(),
        snapshot_available,
        key_present,
        has_hub,
        available_clients: available_clients(),
    }
}

/// Conecta con un hub existente usando una invitación (`https://.../join#aii_…`)
/// o una clave `aik_…`. Guarda la clave solo en la carpeta privada de claunch.
pub fn connect_existing(url_input: &str, secret_input: &str) -> anyhow::Result<String> {
    let mut state = load_state();
    if state.installed.is_some() {
        bail!("revierta primero la integración en los agentes antes de cambiar de hub");
    }
    let secret = secret_input.trim();
    if secret.is_empty() {
        bail!("falta la invitación o la clave del hub");
    }
    let (url, key) = if let Some((origin, token)) = parse_join_link(secret) {
        let key = exchange_invite(&origin, &token)?;
        (origin, key)
    } else if secret.starts_with("aii_") {
        let origin = normalize_url(url_input)?;
        let key = exchange_invite(&origin, secret)?;
        (origin, key)
    } else {
        if !secret.starts_with("aik_") {
            bail!("pega una invitación (/join#aii_…) o una clave que empiece por aik_");
        }
        let origin = normalize_url(url_input)?;
        verify_key(&origin, secret)?;
        (origin, secret.to_string())
    };
    save_key(&key)?;
    state.hub_url = Some(url.clone());
    save_state(&state)?;
    Ok(url)
}

/// Clona agent-intercom-hub en la carpeta de datos de claunch si todavía no
/// está. Requiere git y red; no toca la configuración de ningún agente.
pub fn clone_repo() -> anyhow::Result<PathBuf> {
    let mut state = load_state();
    let path = repo_path(&state);
    if repo_ready(&path) {
        state.repo_path = Some(path.to_string_lossy().into_owned());
        save_state(&state)?;
        return Ok(path);
    }
    if crate::paths::which("git").is_none() {
        bail!("falta git en el PATH para clonar Agent Intercom");
    }
    if path.exists() {
        let empty = fs::read_dir(&path)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if !empty {
            bail!(
                "{} ya existe y no parece agent-intercom-hub; muévelo o borra esa carpeta",
                path.display()
            );
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let output = Command::new("git")
        .args(["clone", "--depth", "1", AGENT_INTERCOM_REPO_URL])
        .arg(&path)
        .stdin(Stdio::null())
        .output()
        .context("no se pudo ejecutar git clone")?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git clone falló: {}",
            crate::util::truncate(err.trim(), 300)
        );
    }
    if !repo_ready(&path) {
        bail!("el repositorio clonado no contiene agent-intercom-hub");
    }
    state.repo_path = Some(path.to_string_lossy().into_owned());
    save_state(&state)?;
    Ok(path)
}

fn free_port() -> anyhow::Result<u16> {
    for port in 8787..8820u16 {
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            drop(listener);
            return Ok(port);
        }
    }
    bail!("no encontré un puerto libre entre 8787 y 8819")
}

fn run_node_cli_owned(repo: &Path, args: &[String]) -> anyhow::Result<std::process::Output> {
    let mut cmd = Command::new("node");
    cmd.arg("--disable-warning=ExperimentalWarning")
        .arg("src/cli.ts")
        .args(args)
        .current_dir(repo)
        .env("INTERCOM_DB", db_path())
        .env("INTERCOM_SCOPE", LOCAL_SCOPE)
        .stdin(Stdio::null());
    cmd.output()
        .context("no se pudo ejecutar el CLI de Agent Intercom")
}

fn run_node_cli(repo: &Path, args: &[&str]) -> anyhow::Result<std::process::Output> {
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    run_node_cli_owned(repo, &args)
}

fn extract_key(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("aik_") {
            let token: String = line
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            if token.len() > 10 {
                return Some(token);
            }
        }
    }
    None
}

fn ensure_local_key(repo: &Path, url: &str) -> anyhow::Result<String> {
    if let Some(key) = load_key()
        && verify_key(url, &key).is_ok()
    {
        return Ok(key);
    }
    let out = run_node_cli(
        repo,
        &["agent:add", LOCAL_AGENT_ID, "--name", "claunch local"],
    )?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.contains("Ya existe") && !err.contains("already") {
            // Puede que la tabla exista de una ejecución anterior; probamos key:add igualmente.
        }
    }
    let out = run_node_cli(
        repo,
        &["key:add", LOCAL_AGENT_ID, "--label", "claunch-local"],
    )?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let key = extract_key(&combined).with_context(|| {
        format!(
            "no se pudo crear la clave local de Agent Intercom: {}",
            crate::util::truncate(combined.trim(), 300)
        )
    })?;
    save_key(&key)?;
    Ok(key)
}

// ------------------------------------------------------ sets en hub local

/// Limpia un nombre para el hub: sin controles y con espacios colapsados.
fn clean_label(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Recorta por unidades UTF-16 (el límite de Agent Intercom es `String.length`
/// de JavaScript) para que nunca supere `max` ni en caracteres ni en bytes de
/// nombre visible.
fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for c in s.chars() {
        let width = c.len_utf16();
        if units + width > max {
            break;
        }
        out.push(c);
        units += width;
    }
    out
}

fn repo_basename(repo: &str) -> String {
    repo.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// Nombre único para el set del hub: `claunch:<nombre>:<timestamp>`, sin
/// controles y con un máximo de 100 caracteres (límite de Agent Intercom).
pub fn provisioned_set_name(set_name: &str, timestamp_ms: i64) -> String {
    let prefix = "claunch:";
    let suffix = format!(":{timestamp_ms}");
    let clean = clean_label(set_name);
    let budget = 100usize.saturating_sub(prefix.len() + suffix.len());
    let mut base = truncate_chars(&clean, budget).trim().to_string();
    if base.is_empty() {
        base = truncate_chars("set", budget.max(1));
    }
    format!("{prefix}{base}{suffix}")
}

/// Extrae el id `set_…` de la salida de `set:create`:
/// `Set creado: set_xxx (nombre).`
pub fn parse_set_created(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Set creado:") else {
            continue;
        };
        let id: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if id.starts_with("set_") && id.len() > 4 {
            return Some(id);
        }
    }
    None
}

/// Extrae el token one-time `aim_…` de la salida de `member:add`. El token va
/// en su propia línea tras el mensaje de confirmación; nunca se registra.
pub fn parse_member_token(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with("aim_") {
            continue;
        }
        let token: String = line
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if (24..=204).contains(&token.len())
            && token[4..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Some(token);
        }
    }
    None
}

fn unique_member_name(stem: &str, used: &mut HashSet<String>) -> String {
    let mut candidate = truncate_chars(stem, 100);
    if candidate.trim().is_empty() {
        candidate = "miembro".into();
    }
    if used.insert(candidate.clone()) {
        return candidate;
    }
    for n in 2..=9_999usize {
        let suffix = format!("-{n}");
        let keep = 100usize.saturating_sub(suffix.len());
        let mut base = truncate_chars(stem, keep).trim_end().to_string();
        if base.is_empty() {
            base = "miembro".into();
        }
        let next = format!("{base}{suffix}");
        if used.insert(next.clone()) {
            return next;
        }
    }
    // Inalcanzable en la práctica; mantiene el contrato de unicidad.
    let suffix = format!("-{}", used.len());
    let keep = 100usize.saturating_sub(suffix.len());
    let base = truncate_chars(stem, keep).trim_end().to_string();
    let fallback = format!(
        "{}{suffix}",
        if base.is_empty() { "miembro" } else { &base }
    );
    used.insert(fallback.clone());
    fallback
}

/// Nombre de miembro único y determinista para una entrada del set:
/// título (o carpeta del repo) + harness + índice, sin controles y ≤ 100.
pub fn member_name(entry: &SetEntry, index: usize, used: &mut HashSet<String>) -> String {
    let raw_title = entry
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| repo_basename(&entry.repo));
    let clean = clean_label(&raw_title);
    let tail = format!(" · {} · {}", entry.harness.id(), index + 1);
    let budget = 100usize.saturating_sub(tail.len());
    let base = truncate_chars(&clean, budget).trim().to_string();
    let base = if base.is_empty() {
        "miembro".to_string()
    } else {
        base
    };
    unique_member_name(&format!("{base}{tail}"), used)
}

fn cli_error_detail(out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        "sin detalle".into()
    } else {
        crate::util::truncate(stderr, 300)
    }
}

fn active_local_hub(status: &AgentIntercomStatus) -> Option<String> {
    let port = status.local_port?;
    let expected = format!("http://127.0.0.1:{port}");
    (status.local_running
        && status.configured
        && status.hub_url.as_deref() == Some(expected.as_str()))
    .then_some(expected)
}

fn close_hub_set(repo: &Path, set_ref: &str) -> anyhow::Result<()> {
    let args = vec!["set:close".to_string(), set_ref.to_string()];
    let out = run_node_cli_owned(repo, &args)?;
    if !out.status.success() {
        bail!(
            "no se pudo cerrar el set de Agent Intercom: {}",
            cli_error_detail(&out)
        );
    }
    Ok(())
}

/// Crea en el hub local de Agent Intercom un set para `set` y un miembro por
/// entrada, devolviendo sus tokens one-time en el mismo orden que
/// `set.entries` (o `None` para las entradas sin token).
///
/// Solo actúa si el hub activo es el local (en marcha, configurado, con
/// repositorio listo, Node ≥ 24 y clientes instalados). En un hub remoto no
/// hay superficie HTTP de administración: devuelve `None` y el operador debe
/// provisionar los sets/tokens. El llamador debe omitirla en modo demo o solo
/// lectura. Un fallo cierra el set recién creado y devuelve el error; los
/// tokens nunca se registran ni se guardan en disco.
pub fn provision_agent_intercom_set(set: &SessionSet) -> anyhow::Result<Vec<Option<String>>> {
    let none = vec![None; set.entries.len()];
    if set.entries.is_empty() {
        return Ok(none);
    }
    let status = agent_intercom_status();
    let Some(local_url) = active_local_hub(&status) else {
        return Ok(none);
    };
    if !status.repo_ready || !status.node_ok || status.installed_clients.is_empty() {
        return Ok(none);
    }
    let repo = status.repo_path.clone();
    ensure_local_key(&repo, &local_url)?;

    let mut mapping = load_provisioned_sets();
    if let Some(previous) = mapping.sets.remove(&set.name) {
        if let Err(err) = close_hub_set(&repo, &previous.set_id) {
            crate::warn_log!(
                "integraciones: no se pudo cerrar el set anterior de Agent Intercom: {err:#}"
            );
        }
    }

    let created_ms = crate::util::now_ms();
    let hub_set_name = provisioned_set_name(&set.name, created_ms);
    let create_args = vec!["set:create".to_string(), hub_set_name.clone()];
    let out = run_node_cli_owned(&repo, &create_args)?;
    if !out.status.success() {
        bail!(
            "no se pudo crear el set en Agent Intercom: {}",
            cli_error_detail(&out)
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let set_id =
        parse_set_created(&stdout).context("Agent Intercom no devolvió el id del set creado")?;

    let result = (|| -> anyhow::Result<Vec<Option<String>>> {
        let mut tokens = Vec::with_capacity(set.entries.len());
        let mut used_names = HashSet::new();
        for (index, entry) in set.entries.iter().enumerate() {
            let name = member_name(entry, index, &mut used_names);
            let role = if entry.lead { "lead" } else { "member" };
            let repo_path = crate::paths::expand(&entry.repo)
                .to_string_lossy()
                .into_owned();
            let args = vec![
                "member:add".to_string(),
                set_id.clone(),
                LOCAL_AGENT_ID.to_string(),
                format!("--name={name}"),
                format!("--role={role}"),
                format!("--harness={}", entry.harness.id()),
                format!("--repo={repo_path}"),
            ];
            let out = run_node_cli_owned(&repo, &args)?;
            if !out.status.success() {
                bail!(
                    "no se pudo añadir el miembro «{name}» a Agent Intercom: {}",
                    cli_error_detail(&out)
                );
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let token = parse_member_token(&stdout)
                .with_context(|| format!("respuesta sin token al añadir el miembro «{name}»"))?;
            tokens.push(Some(token));
        }
        Ok(tokens)
    })();

    match result {
        Ok(tokens) => {
            mapping.sets.insert(
                set.name.clone(),
                ProvisionedSet {
                    set_id: set_id.clone(),
                    set_name: hub_set_name,
                    created_ms,
                },
            );
            if let Err(err) = save_provisioned_sets(&mapping) {
                let _ = close_hub_set(&repo, &set_id);
                return Err(err);
            }
            Ok(tokens)
        }
        Err(err) => {
            let _ = close_hub_set(&repo, &set_id);
            Err(err)
        }
    }
}

fn tail_file(path: &Path, max: usize) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    let text = text.trim();
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().skip(text.chars().count() - max).collect()
    }
}

/// Inicia el hub local de Agent Intercom con Node ≥ 24 y una base SQLite
/// dentro de la carpeta de datos de claunch. No modifica agentes.
pub fn start_local_hub() -> anyhow::Result<String> {
    let mut state = load_state();
    if state.installed.is_some() {
        bail!("revierta primero la integración en los agentes antes de cambiar el hub local");
    }
    let repo = repo_path(&state);
    if !repo_ready(&repo) {
        bail!("falta el repositorio de Agent Intercom; clónalo primero desde el modal");
    }
    let (version, major) =
        node_version().context("falta Node.js en el PATH (requiere Node ≥ 24)")?;
    if major < 24 {
        bail!("Agent Intercom requiere Node ≥ 24 (encontrado {version})");
    }
    if let Some(port) = state.local_port {
        let url = format!("http://127.0.0.1:{port}");
        if health_ok(&url) {
            state.hub_url = Some(url.clone());
            let _ = ensure_local_key(&repo, &url)?;
            save_state(&state)?;
            return Ok(url);
        }
    }
    fs::create_dir_all(base_dir())
        .with_context(|| format!("no se pudo crear {}", base_dir().display()))?;
    let port = free_port()?;
    let url = format!("http://127.0.0.1:{port}");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
        .with_context(|| format!("no se pudo abrir {}", log_path().display()))?;
    let log_err = log.try_clone()?;
    let mut cmd = Command::new("node");
    cmd.arg("--disable-warning=ExperimentalWarning")
        .arg("src/server.ts")
        .current_dir(&repo)
        .env("HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .env("INTERCOM_DB", db_path())
        .env("INTERCOM_SCOPE", LOCAL_SCOPE)
        .env("BACKUP_DIR", base_dir().join("backups"))
        .env("BACKUP_EVERY_HOURS", "24")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Sesión propia para que cerrar claunch no se lleve el hub.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = cmd
        .spawn()
        .context("no se pudo iniciar el hub local de Agent Intercom")?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if health_ok(&url) {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            let tail = tail_file(&log_path(), 400);
            bail!(
                "el hub local terminó antes de arrancar ({status}){}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!(": {tail}")
                }
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if !health_ok(&url) {
        let _ = child.kill();
        let tail = tail_file(&log_path(), 400);
        bail!(
            "el hub local no respondió en 10 s{}",
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        );
    }
    state.local_port = Some(port);
    state.local_pid = Some(pid);
    state.hub_url = Some(url.clone());
    save_state(&state)?;
    if let Err(error) = ensure_local_key(&repo, &url) {
        let _ = stop_local_hub();
        return Err(error);
    }
    Ok(url)
}

pub fn stop_local_hub() -> anyhow::Result<bool> {
    let mut state = load_state();
    let Some(pid) = state.local_pid else {
        return Ok(false);
    };
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let alive = unsafe { libc::kill(pid as i32, 0) == 0 };
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    state.local_pid = None;
    save_state(&state)?;
    Ok(true)
}

/// Olvida la URL y la clave guardadas por claunch. No toca configuraciones de
/// agentes; si hay una instalación activa hay que revertirla primero.
pub fn forget_connection() -> anyhow::Result<()> {
    let mut state = load_state();
    if state.installed.is_some() {
        bail!("revierta primero la integración en los agentes");
    }
    state.hub_url = None;
    save_state(&state)?;
    let _ = fs::remove_file(key_path());
    Ok(())
}

// --------------------------------------------------------------- snapshot/revert

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotEntry {
    path: String,
    existed: bool,
    is_dir: bool,
    backup: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Snapshot {
    entries: Vec<SnapshotEntry>,
    clients: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EnvRestore {
    existed: bool,
    old: Option<String>,
}

fn needs_env_key(clients: &[Harness]) -> bool {
    clients
        .iter()
        .any(|h| matches!(h, Harness::Codex | Harness::Opencode))
}

#[cfg(windows)]
fn read_windows_user_env(name: &str) -> anyhow::Result<Option<String>> {
    let script = format!(
        "$v=[Environment]::GetEnvironmentVariable('{}','User'); if ($null -eq $v) {{ '<<UNSET>>' }} else {{ '<<SET>>' + $v }}",
        name
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .output()
        .context("no se pudo leer la variable de usuario")?;
    if !output.status.success() {
        bail!("no se pudo leer la variable de usuario {name}");
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text == "<<UNSET>>" {
        Ok(None)
    } else if let Some(value) = text.strip_prefix("<<SET>>") {
        Ok(Some(value.to_string()))
    } else {
        Ok(None)
    }
}

#[cfg(windows)]
fn write_windows_user_env(name: &str, value: Option<&str>) -> anyhow::Result<()> {
    let script = format!(
        "$v=$env:CLAUNCH_INTERCOM_ENV_VALUE; if ($v -eq '') {{ [Environment]::SetEnvironmentVariable('{}',$null,'User') }} else {{ [Environment]::SetEnvironmentVariable('{}',$v,'User') }}",
        name, name
    );
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env("CLAUNCH_INTERCOM_ENV_VALUE", value.unwrap_or(""))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = cmd
        .status()
        .context("no se pudo actualizar la variable de usuario AGENT_INTERCOM_KEY")?;
    if !status.success() {
        bail!("no se pudo actualizar la variable de usuario AGENT_INTERCOM_KEY");
    }
    Ok(())
}

#[cfg(not(windows))]
fn add_shell_env_block(home: &Path) -> anyhow::Result<()> {
    let begin = "# >>> claunch agent-intercom >>>";
    let end = "# <<< claunch agent-intercom <<<";
    let body = "if [ -f \"$HOME/.agentintercom/agent.key\" ]; then export AGENT_INTERCOM_KEY=\"$(cat \"$HOME/.agentintercom/agent.key\")\"; fi";
    let block = format!("{begin}\n{body}\n{end}");
    let rcs = [home.join(".bashrc"), home.join(".zshrc")];
    let any = rcs.iter().any(|p| p.exists());
    let targets: Vec<PathBuf> = if any {
        rcs.into_iter().filter(|p| p.exists()).collect()
    } else {
        vec![home.join(".bashrc")]
    };
    for path in targets {
        let current = fs::read_to_string(&path).unwrap_or_default();
        let next = if let Some(start) = current.find(begin) {
            if let Some(rel_end) = current[start..].find(end) {
                let end_idx = start + rel_end + end.len();
                format!("{}{}{}", &current[..start], block, &current[end_idx..])
            } else {
                format!("{}\n{block}\n", current.trim_end())
            }
        } else {
            let mut next = current.trim_end().to_string();
            if !next.is_empty() {
                next.push_str("\n\n");
            }
            next.push_str(&block);
            next.push('\n');
            next
        };
        fs::write(&path, next.as_bytes())
            .with_context(|| format!("no se pudo escribir {}", path.display()))?;
    }
    Ok(())
}

fn client_config_paths(home: &Path, clients: &[Harness]) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".agentintercom")];
    for client in clients {
        match client {
            Harness::Claude => {
                paths.push(home.join(".claude.json"));
                paths.push(home.join(".claude").join("settings.json"));
                paths.push(home.join(".claude").join("skills").join("agent-intercom"));
            }
            Harness::Codex => {
                paths.push(home.join(".codex").join("config.toml"));
                paths.push(home.join(".codex").join("hooks.json"));
                paths.push(home.join(".codex").join("skills").join("agent-intercom"));
            }
            Harness::Opencode => {
                paths.push(home.join(".config").join("opencode").join("opencode.json"));
                paths.push(
                    home.join(".config")
                        .join("opencode")
                        .join("plugins")
                        .join("agent-intercom.js"),
                );
            }
            Harness::Antigravity => {
                paths.push(home.join(".gemini").join("config").join("mcp_config.json"));
                paths.push(home.join(".gemini").join("config").join("hooks.json"));
            }
            Harness::Pi => {
                paths.push(
                    home.join(".pi")
                        .join("agent")
                        .join("extensions")
                        .join("agent-intercom.ts"),
                );
            }
        }
    }
    #[cfg(not(windows))]
    if needs_env_key(clients) {
        paths.push(home.join(".bashrc"));
        paths.push(home.join(".zshrc"));
    }
    let mut seen = HashSet::new();
    paths.retain(|p| seen.insert(crate::paths::key(p)));
    paths
}

fn copy_recursive(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> anyhow::Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn create_snapshot(home: &Path, clients: &[Harness], dest: &Path) -> anyhow::Result<Snapshot> {
    fs::create_dir_all(dest.join("files"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(0o700));
        let _ = fs::set_permissions(dest.join("files"), fs::Permissions::from_mode(0o700));
    }
    let mut snapshot = Snapshot {
        clients: clients.iter().map(|h| h.id().to_string()).collect(),
        entries: Vec::new(),
    };
    for (index, path) in client_config_paths(home, clients).into_iter().enumerate() {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            snapshot.entries.push(SnapshotEntry {
                path: path.to_string_lossy().into_owned(),
                existed: false,
                is_dir: false,
                backup: None,
            });
            continue;
        };
        let backup_name = format!("files/{index}");
        copy_recursive(&path, &dest.join(&backup_name))?;
        snapshot.entries.push(SnapshotEntry {
            path: path.to_string_lossy().into_owned(),
            existed: true,
            is_dir: meta.is_dir(),
            backup: Some(backup_name),
        });
    }
    write_private(
        &dest.join("snapshot.json"),
        &serde_json::to_vec_pretty(&snapshot)?,
    )?;
    Ok(snapshot)
}

fn restore_snapshot(dest: &Path, snapshot: &Snapshot) -> anyhow::Result<()> {
    for entry in snapshot.entries.iter().rev() {
        let target = Path::new(&entry.path);
        if entry.existed {
            remove_path(target)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Some(backup) = &entry.backup {
                copy_recursive(&dest.join(backup), target)?;
            }
        } else {
            remove_path(target)?;
        }
    }
    Ok(())
}

fn installer_path(repo: &Path) -> PathBuf {
    repo.join("skill")
        .join("agent-intercom")
        .join("scripts")
        .join("install.mjs")
}

/// Instala la integración Agent Intercom en los agentes seleccionados usando
/// el instalador oficial del proyecto externo. Antes guarda una instantánea de
/// todos los archivos que puede tocar; si algo falla la restaura y no deja la
/// instalación a medias.
pub fn install_clients(clients: &[Harness]) -> anyhow::Result<String> {
    if clients.is_empty() {
        bail!("no seleccionaste ningún agente");
    }
    let state = load_state();
    if state.installed.is_some() {
        bail!("ya hay una instalación de Agent Intercom; reviértela antes de volver a instalar");
    }
    let hub_url = state
        .hub_url
        .clone()
        .context("conecta un hub existente o inicia el hub local primero")?;
    let key = load_key().context("falta la clave de Agent Intercom; vuelve a conectar el hub")?;
    let repo = repo_path(&state);
    if !repo_ready(&repo) {
        bail!("falta el repositorio de Agent Intercom; clónalo primero");
    }
    if node_version().is_none() {
        bail!("falta Node.js en el PATH para ejecutar el instalador de Agent Intercom");
    }
    let installer = installer_path(&repo);
    if !installer.is_file() {
        bail!(
            "no encontré el instalador de Agent Intercom en {}",
            installer.display()
        );
    }
    let home = crate::paths::home();
    let stamp = crate::util::now_ms();
    let snapshot_dir = base_dir().join("snapshots").join(stamp.to_string());
    let snapshot = create_snapshot(&home, clients, &snapshot_dir)?;
    let mut restored = false;

    // Codex y OpenCode leen AGENT_INTERCOM_KEY; se guarda cómo estaba para revertir.
    let env_restore: Option<EnvRestore> = if needs_env_key(clients) {
        #[cfg(windows)]
        {
            let old = read_windows_user_env("AGENT_INTERCOM_KEY")?;
            Some(EnvRestore {
                existed: old.is_some(),
                old,
            })
        }
        #[cfg(not(windows))]
        {
            Some(EnvRestore {
                existed: true,
                old: None,
            })
        }
    } else {
        None
    };
    if let Some(env_restore) = &env_restore {
        write_private(
            &snapshot_dir.join("env.json"),
            &serde_json::to_vec_pretty(env_restore).unwrap_or_default(),
        )?;
    }

    let result = (|| -> anyhow::Result<()> {
        // El headersHelper de Agent Intercom lee la clave de ~/.agentintercom/agent.key.
        let ih = home.join(".agentintercom");
        fs::create_dir_all(&ih)?;
        write_private(&ih.join("agent.key"), key.as_bytes())?;
        #[cfg(windows)]
        if needs_env_key(clients) {
            write_windows_user_env("AGENT_INTERCOM_KEY", Some(&key))?;
        }
        #[cfg(not(windows))]
        if needs_env_key(clients) {
            add_shell_env_block(&home)?;
        }
        for client in clients {
            let mut cmd = Command::new("node");
            cmd.arg(&installer)
                .args(["--client", client.id(), "--url", &hub_url, "--no-alias"])
                .env("AGENT_INTERCOM_KEY", &key)
                .stdin(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let output = cmd.output().with_context(|| {
                format!(
                    "no se pudo ejecutar el instalador de Agent Intercom para {}",
                    client.label()
                )
            })?;
            if !output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let detail = format!("{}\n{}", stderr.trim(), stdout.trim());
                bail!(
                    "el instalador de Agent Intercom falló para {}: {}",
                    client.label(),
                    crate::util::truncate(detail.trim(), 400)
                );
            }
        }
        Ok(())
    })();

    if let Err(error) = result {
        if restore_snapshot(&snapshot_dir, &snapshot).is_ok() {
            restored = true;
        }
        if let Some(env_restore) = &env_restore {
            let _ = restore_env(env_restore);
        }
        let _ = remove_path(&snapshot_dir);
        if !restored {
            crate::warn_log!(
                "integraciones: no se pudo restaurar la instantánea {}",
                snapshot_dir.display()
            );
        }
        return Err(error);
    }

    let mut state = state;
    state.installed = Some(Installed {
        clients: snapshot.clients.clone(),
        snapshot: snapshot_dir.to_string_lossy().into_owned(),
        installed_ms: stamp,
    });
    save_state(&state)?;
    Ok(format!(
        "Agent Intercom instalado en: {}. Reinicia los agentes abiertos (en Codex aprueba los hooks con /hooks).",
        snapshot.clients.join(", ")
    ))
}

fn restore_env(env_restore: &EnvRestore) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        write_windows_user_env(
            "AGENT_INTERCOM_KEY",
            if env_restore.existed {
                env_restore.old.as_deref()
            } else {
                None
            },
        )?;
    }
    #[cfg(not(windows))]
    {
        let _ = env_restore;
    }
    Ok(())
}

/// Restaura exactamente los archivos que existían antes de la última
/// instalación y elimina los que creó el instalador.
pub fn revert_clients() -> anyhow::Result<String> {
    let mut state = load_state();
    let Some(installed) = state.installed.clone() else {
        bail!("no hay una integración de Agent Intercom para revertir");
    };
    let snapshot_dir = PathBuf::from(&installed.snapshot);
    let snapshot_path = snapshot_dir.join("snapshot.json");
    let text = fs::read_to_string(&snapshot_path)
        .with_context(|| format!("no se pudo leer la instantánea {}", snapshot_path.display()))?;
    let snapshot: Snapshot =
        serde_json::from_str(&text).context("instantánea de integración inválida")?;
    restore_snapshot(&snapshot_dir, &snapshot)?;
    if let Ok(env_text) = fs::read_to_string(snapshot_dir.join("env.json"))
        && let Ok(env_restore) = serde_json::from_str::<EnvRestore>(&env_text)
    {
        restore_env(&env_restore)?;
    }
    state.installed = None;
    save_state(&state)?;
    let _ = remove_path(&snapshot_dir);
    Ok(format!(
        "Integración revertida en: {}. Reinicia los agentes abiertos.",
        snapshot.clients.join(", ")
    ))
}

// ------------------------------------------------------------------------ CLI

fn print_status(status: &AgentIntercomStatus) {
    println!("Agent Intercom:");
    println!(
        "  conexión: {}",
        if status.configured {
            status.hub_url.as_deref().unwrap_or("(sin URL)")
        } else {
            "no configurada"
        }
    );
    println!(
        "  hub local: {}",
        match (&status.local_port, status.local_running) {
            (Some(port), true) => format!("activo en http://127.0.0.1:{port}"),
            (Some(port), false) => format!("detenido (último puerto {port})"),
            (None, _) => "no iniciado".into(),
        }
    );
    println!(
        "  repo: {} ({})",
        status.repo_path.display(),
        if status.repo_ready {
            "listo"
        } else {
            "falta clonar"
        }
    );
    println!(
        "  Node: {}",
        match &status.node_version {
            Some(v) if status.node_ok => format!("{v} (OK, requiere ≥ 24)"),
            Some(v) => format!("{v} (requiere ≥ 24)"),
            None => "no encontrado (requiere Node ≥ 24)".into(),
        }
    );
    if status.installed_clients.is_empty() {
        println!("  agentes configurados: ninguno");
    } else {
        println!(
            "  agentes configurados: {} (revertible: {})",
            status.installed_clients.join(", "),
            if status.snapshot_available {
                "sí"
            } else {
                "instantánea ausente"
            }
        );
    }
    println!(
        "  agentes detectados: {}",
        if status.available_clients.is_empty() {
            "ninguno".into()
        } else {
            status
                .available_clients
                .iter()
                .map(|h| h.id())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "  clave guardada por claunch: {}",
        if status.key_present {
            "sí (0600)"
        } else {
            "no"
        }
    );
}

pub fn cli(args: &[String]) -> std::process::ExitCode {
    let result = match args.first().map(String::as_str).unwrap_or("status") {
        "status" => {
            let status = agent_intercom_status();
            if args.iter().any(|a| a == "--json") {
                let value = serde_json::json!({
                    "configured": status.configured,
                    "hub_url": status.hub_url,
                    "local_running": status.local_running,
                    "local_port": status.local_port,
                    "repo_path": status.repo_path,
                    "repo_ready": status.repo_ready,
                    "node_version": status.node_version,
                    "node_ok": status.node_ok,
                    "installed_clients": status.installed_clients,
                    "snapshot_available": status.snapshot_available,
                    "key_present": status.key_present,
                    "available_clients": status.available_clients.iter().map(|h| h.id()).collect::<Vec<_>>(),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
            } else {
                print_status(&status);
            }
            Ok(())
        }
        "connect" => {
            let url = arg_value(args, "--url").unwrap_or_default();
            let secret = arg_value(args, "--key")
                .or_else(|| arg_value(args, "--invite"))
                .or_else(|| std::env::var("AGENT_INTERCOM_KEY").ok())
                .or_else(|| std::env::var("AGENT_INTERCOM_INVITE").ok())
                .unwrap_or_default();
            connect_existing(&url, &secret)
                .map(|url| println!("Conectado a Agent Intercom en {url}"))
        }
        "clone" => clone_repo().map(|path| println!("Agent Intercom listo en {}", path.display())),
        "hub" => match args.get(1).map(String::as_str).unwrap_or("status") {
            "start" => {
                start_local_hub().map(|url| println!("Hub local de Agent Intercom activo en {url}"))
            }
            "stop" => stop_local_hub().map(|stopped| {
                println!(
                    "{}",
                    if stopped {
                        "Hub local detenido."
                    } else {
                        "El hub local no estaba activo."
                    }
                )
            }),
            "status" => {
                let status = agent_intercom_status();
                println!(
                    "Hub local: {}",
                    if status.local_running {
                        format!(
                            "activo en http://127.0.0.1:{}",
                            status.local_port.unwrap_or(0)
                        )
                    } else {
                        "detenido".into()
                    }
                );
                Ok(())
            }
            other => Err(anyhow!(
                "subcomando de hub desconocido: {other} (usa start|stop|status)"
            )),
        },
        "install" => install_from_args(args).map(|msg| println!("{msg}")),
        "revert" => revert_clients().map(|msg| println!("{msg}")),
        "forget" => forget_connection()
            .map(|()| println!("Conexión de Agent Intercom olvidada en claunch.")),
        other => Err(anyhow!(
            "subcomando desconocido: {other}\nuso: claunch integrations [status [--json]|connect|clone|hub start|hub stop|install --client ID...|revert|forget]"
        )),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("claunch integrations: {error:#}");
            std::process::ExitCode::from(1)
        }
    }
}

fn install_from_args(args: &[String]) -> anyhow::Result<String> {
    let mut clients = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let raw = if args[i] == "--client" {
            i += 1;
            args.get(i).map(String::as_str)
        } else {
            args[i].strip_prefix("--client=")
        };
        let Some(raw) = raw else {
            bail!(
                "uso: claunch integrations install --client <claude|codex|opencode|antigravity|pi>..."
            )
        };
        let harness = Harness::parse(raw).ok_or_else(|| anyhow!("agente desconocido: {raw}"))?;
        if !clients.contains(&harness) {
            clients.push(harness);
        }
        i += 1;
    }
    install_clients(&clients)
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            return args.get(i + 1).cloned();
        }
        if let Some(value) = args[i].strip_prefix(&format!("{flag}=")) {
            return Some(value.to_string());
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("integrations-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn urls_are_normalized_and_join_links_parsed() {
        assert_eq!(
            normalize_url(" https://hub.example.com/mcp/ ").unwrap(),
            "https://hub.example.com"
        );
        assert_eq!(
            normalize_url("http://127.0.0.1:8787").unwrap(),
            "http://127.0.0.1:8787"
        );
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("").is_err());
        let (origin, token) = parse_join_link("https://hub.example.com/join#aii_abcdef").unwrap();
        assert_eq!(origin, "https://hub.example.com");
        assert_eq!(token, "aii_abcdef");
        assert!(parse_join_link("https://hub.example.com/join#otro").is_none());
    }

    #[test]
    fn key_is_extracted_from_cli_output() {
        let text = "Clave creada (key_123). Guárdala ahora:\n\naik_abcdEFGH_12345\n";
        assert_eq!(extract_key(text).as_deref(), Some("aik_abcdEFGH_12345"));
        assert_eq!(extract_key("no hay clave"), None);
    }

    #[test]
    fn set_and_member_cli_output_are_parsed() {
        assert_eq!(
            parse_set_created("Set creado: set_0123456789abcdef01234567 (claunch:Mi set:123).\n"),
            Some("set_0123456789abcdef01234567".into())
        );
        assert_eq!(parse_set_created("otra cosa"), None);
        assert_eq!(parse_set_created("Set creado: set_\n"), None);

        let token = "aim_abcdefghijklmnopqrstuvwxyz012345";
        let out = format!(
            "Miembro creado (mem_123) en set set_456 (claunch:x:1) como lead. Guárdalo ahora: el token no se puede volver a ver.\n\n{token}\n\n"
        );
        assert_eq!(parse_member_token(&out).as_deref(), Some(token));
        assert_eq!(parse_member_token("Miembro creado sin token\n\n"), None);
        // Un texto con prefijo parecido pero demasiado corto no es token.
        assert_eq!(parse_member_token("aim_corto"), None);
    }

    #[test]
    fn provisioned_set_names_are_bounded_and_unique() {
        let long = format!("Set {} con\ncontroles\x1b", "muy largo ".repeat(20));
        let name = provisioned_set_name(&long, 1_700_000_000_000);
        assert!(name.len() <= 100, "{}: {}", name.len(), name);
        assert!(name.starts_with("claunch:"), "{name}");
        assert!(name.ends_with(":1700000000000"), "{name}");
        assert!(!name.chars().any(char::is_control), "{name:?}");
        assert_ne!(
            provisioned_set_name("Mi set", 1),
            provisioned_set_name("Mi set", 2)
        );
        let empty = provisioned_set_name("\n\t", 42);
        assert!(
            empty.starts_with("claunch:") && empty.ends_with(":42"),
            "{empty}"
        );
    }

    #[test]
    fn member_names_are_unique_deterministic_and_sanitized() {
        let entry = |title: Option<&str>, harness: Harness| SetEntry {
            repo: r"c:\r\app".into(),
            cwd: None,
            branch: None,
            session: crate::config::SessionRef::New,
            lead: false,
            harness,
            title: title.map(str::to_string),
            tab_color: None,
            options: Default::default(),
        };
        let mut used = HashSet::new();
        let a = member_name(&entry(Some("App\n\x1b"), Harness::Codex), 0, &mut used);
        let b = member_name(&entry(Some("App"), Harness::Claude), 1, &mut used);
        assert!(a.contains("Codex") || a.contains("codex"), "{a}");
        assert!(a.contains(" · 1"), "{a}");
        assert!(b.contains(" · 2"), "{b}");
        assert_ne!(a, b);
        assert!(!a.chars().any(char::is_control), "{a:?}");
        assert!(a.chars().count() <= 100 && b.chars().count() <= 100);
        // Mismo título con distinto índice: deterministas y distintos.
        let mut used2 = HashSet::new();
        let first = member_name(&entry(Some("App"), Harness::Claude), 0, &mut used2);
        let second = member_name(&entry(Some("App"), Harness::Claude), 0, &mut used2);
        assert_ne!(first, second, "una colisión recibe sufijo determinista");
        let mut used3 = HashSet::new();
        let fresh = member_name(&entry(Some("App"), Harness::Claude), 0, &mut used3);
        let mut used4 = HashSet::new();
        assert_eq!(
            fresh,
            member_name(&entry(Some("App"), Harness::Claude), 0, &mut used4)
        );
        assert_eq!(fresh, first);
        // Repo sin título usa la carpeta; una colisión recibe sufijo.
        let from_repo = member_name(&entry(None, Harness::Pi), 2, &mut used);
        assert!(from_repo.starts_with("app"), "{from_repo}");
        let mut collisions = HashSet::new();
        collisions.insert("dup · claude · 1".to_string());
        let resolved = member_name(&entry(Some("dup"), Harness::Claude), 0, &mut collisions);
        assert!(resolved.starts_with("dup · claude · 1-"), "{resolved}");
        assert!(resolved.chars().count() <= 100);
    }

    #[test]
    fn snapshot_restores_modified_created_and_removed_files() {
        let home = temp_home("snapshot");
        let existing = home.join(".codex").join("config.toml");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, "original").unwrap();
        let skill_dir = home.join(".codex").join("skills").join("agent-intercom");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "skill original").unwrap();
        let dest = home.join("snapshot");
        let snapshot = create_snapshot(&home, &[Harness::Codex], &dest).unwrap();
        // Simula lo que haría el instalador: modifica, crea y borra.
        fs::write(&existing, "modificado").unwrap();
        fs::remove_dir_all(&skill_dir).unwrap();
        let created = home.join(".agentintercom").join("config.json");
        fs::create_dir_all(created.parent().unwrap()).unwrap();
        fs::write(&created, "{}").unwrap();
        fs::write(home.join(".codex").join("hooks.json"), "{}").unwrap();
        restore_snapshot(&dest, &snapshot).unwrap();
        assert_eq!(fs::read_to_string(&existing).unwrap(), "original");
        assert_eq!(
            fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            "skill original"
        );
        assert!(!created.exists());
        assert!(!home.join(".codex").join("hooks.json").exists());
        let _ = fs::remove_dir_all(&home);
    }
}
