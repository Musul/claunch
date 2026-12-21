//! Aviso a una sesión interactiva inactiva desde una fuente local.
//!
//! claunch no embebe un sistema de mensajería: Agent Intercom entrega sus
//! propios avisos mediante sus hooks, su canal y su vigilante. Este puente PTY
//! queda disponible para una fuente local que quiera escribir un aviso fijo en
//! el prompt de una sesión en reposo: cada sesión habilitada escucha en un
//! socket privado (0600) bajo `<datos>/wake/<clave>.sock` y, si el arnés está
//! inactivo, escribe una línea corta como si la tecleara el usuario. El opt-in
//! `[opt_in] wake_inactive = true` (modal Integraciones) activa el puente en
//! las sesiones que lanza claunch; `CLAUNCH_NO_WAKE=1` lo desactiva.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use crate::config::Config;

/// Longitud máxima del texto de un aviso.
pub const MAX_TEXT: usize = 1_000;
/// Sin entrada del usuario durante este tiempo antes de escribir en su prompt.
pub const USER_QUIET: Duration = Duration::from_secs(8);
/// Sin salida del arnés durante este tiempo (un turno en curso la produce).
pub const OUTPUT_QUIET: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// El texto se escribió en el prompt. No significa que el agente lo haya leído.
    Sent,
    /// Hay entrada del usuario o salida reciente: se reintentará.
    Busy,
    /// No hay un puente escuchando (sesión cerrada, sin PTY o anterior a esta versión).
    NoSession,
    Error(String),
}

/// El puente PTY solo se activa con el opt-in explícito y sin `CLAUNCH_NO_WAKE`.
pub fn enabled(cfg: &Config) -> bool {
    enabled_with(cfg, std::env::var_os("CLAUNCH_NO_WAKE").is_some())
}

/// Variante pura de [`enabled`] para probar el interruptor sin tocar el entorno.
pub fn enabled_with(cfg: &Config, no_wake: bool) -> bool {
    cfg.opt_in.wake_inactive && !no_wake
}

/// Hook periódico del supervisor (cada 2 s) para fuentes locales de avisos.
/// claunch no incluye un origen de mensajes propio: Agent Intercom despierta
/// sus sesiones por sus propios hooks/canal/vigilante. El puente queda listo
/// para que una fuente local llame a [`send`] con la clave de sesión.
pub fn tick() {}

fn dir() -> PathBuf {
    crate::paths::data_dir().join("wake")
}

fn socket_path(key: &str) -> Option<PathBuf> {
    let valid = !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let path = dir().join(format!("{key}.sock"));
    // Límite de `sun_path` (108 bytes con el terminador).
    (valid && path.as_os_str().len() < 100).then_some(path)
}

/// Una línea, sin controles (ni ESC ni saltos): evita que un texto ajeno actúe
/// como teclas de control del arnés.
pub fn sanitize(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if c == ' ' && out.ends_with(' ') {
            continue;
        }
        out.push(c);
    }
    out.trim().chars().take(MAX_TEXT).collect()
}

pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn bind(key: &str) -> anyhow::Result<Self> {
        let path = socket_path(key).ok_or_else(|| anyhow::anyhow!("clave de aviso no válida"))?;
        Self::bind_at(path)
    }

    fn bind_at(path: PathBuf) -> anyhow::Result<Self> {
        let dir = path.parent().expect("el socket tiene carpeta");
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        if path.exists() {
            // Un puente anterior de esta clave (sesión reanudada): si ya no
            // contesta, el socket es huérfano.
            if UnixStream::connect(&path).is_ok() {
                anyhow::bail!("ya hay un puente escuchando para esta sesión");
            }
            std::fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, path })
    }

    /// Siguiente petición pendiente, ya leída: (texto saneado, conexión).
    pub fn next(&self) -> Option<(String, UnixStream)> {
        let (stream, _) = self.listener.accept().ok()?;
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let mut line = String::new();
        let read = BufReader::new((&stream).take(4 * MAX_TEXT as u64)).read_line(&mut line);
        match read {
            Ok(n) if n > 0 => Some((sanitize(&line), stream)),
            _ => None,
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn reply(mut stream: UnixStream, outcome: &Outcome) {
    let line = match outcome {
        Outcome::Sent => "ok".to_string(),
        Outcome::Busy => "busy".to_string(),
        Outcome::NoSession => "no_session".to_string(),
        Outcome::Error(e) => format!("error: {e}"),
    };
    let _ = writeln!(stream, "{line}");
}

/// Pide al puente de `key` (la clave de sesión que el lanzador pasó a
/// `Session::enable_wake`) que escriba `text` en su prompt.
#[allow(dead_code)]
pub fn send(key: &str, text: &str) -> Outcome {
    let Some(path) = socket_path(key) else {
        return Outcome::Error("clave de aviso no válida".into());
    };
    let text = sanitize(text);
    if text.is_empty() {
        return Outcome::Error("texto vacío".into());
    }
    send_at(&path, &text)
}

fn send_at(path: &std::path::Path, text: &str) -> Outcome {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return Outcome::NoSession;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if writeln!(stream, "{text}").is_err() {
        return Outcome::Error("no se pudo escribir en el puente".into());
    }
    let mut answer = String::new();
    if BufReader::new(stream).read_line(&mut answer).is_err() {
        return Outcome::Error("el puente no respondió".into());
    }
    match answer.trim() {
        "ok" => Outcome::Sent,
        "busy" => Outcome::Busy,
        "no_session" => Outcome::NoSession,
        other => Outcome::Error(other.trim_start_matches("error: ").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_controls_and_collapses_lines() {
        assert_eq!(sanitize("a\x1b[31m b\r\nc\u{7f}  d"), "a [31m b c d");
        assert_eq!(sanitize("\n\n"), "");
        assert_eq!(sanitize(&"x".repeat(5_000)).len(), MAX_TEXT);
    }

    #[test]
    fn roundtrip_over_a_private_socket_and_missing_bridge() {
        let dir = std::env::temp_dir().join(format!("claunch-wake-{}", std::process::id()));
        let path = dir.join("m.sock");
        assert_eq!(send_at(&path, "hola"), Outcome::NoSession);
        let listener = Listener::bind_at(path.clone()).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let client = {
            let path = path.clone();
            std::thread::spawn(move || send_at(&path, "aviso\x1b[2J ok"))
        };
        let (text, stream) = loop {
            if let Some(found) = listener.next() {
                break found;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(text, "aviso [2J ok");
        reply(stream, &Outcome::Busy);
        assert_eq!(client.join().unwrap(), Outcome::Busy);
        drop(listener);
        assert!(!path.exists(), "el socket se retira al cerrar la sesión");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_keys_that_could_escape_the_directory() {
        assert!(socket_path("../x").is_none());
        assert!(socket_path("").is_none());
        assert!(socket_path("a/b").is_none());
        assert!(socket_path("1d8976ca-946d-4ac5-8b49-ec09cad7ad21").is_some());
    }

    #[test]
    fn wake_is_opt_in_and_disabled_by_env() {
        let mut cfg = Config::default();
        assert!(!cfg.opt_in.wake_inactive);
        assert!(!enabled_with(&cfg, false));
        cfg.opt_in.wake_inactive = true;
        assert!(enabled_with(&cfg, false));
        assert!(!enabled_with(&cfg, true));
    }
}
