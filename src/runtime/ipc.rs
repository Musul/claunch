use std::io::{BufRead, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::process_history::ProcessEvent;

const MAX_REQUEST: u64 = 2 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    AppendEvents {
        events: Vec<ProcessEvent>,
    },
    ListEvents {
        session_id: String,
        after_sequence: u64,
        limit: usize,
    },
    Shutdown,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    protocol_version: u16,
    request: Request,
}

#[derive(Serialize, Deserialize)]
struct Response {
    protocol_version: u16,
    result: Option<Value>,
    error: Option<String>,
}

fn socket_path() -> PathBuf {
    crate::paths::data_dir()
        .join("runtime")
        .join("supervisor.sock")
}

fn lock_path() -> PathBuf {
    crate::paths::data_dir()
        .join("runtime")
        .join("supervisor.lock")
}

/// El listener es único por almacén incluso si varias TUI/MCP intentan
/// iniciarlo a la vez. El archivo no se borra: el lock del kernel está unido a
/// su inode y borrar/recrear la ruta permitiría adquirir un segundo lock.
fn acquire_supervisor_lock() -> anyhow::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let path = lock_path();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("no se pudo abrir el lock {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    // SAFETY: flock solo recibe el descriptor válido del archivo mantenido por
    // `file`; el kernel libera el lock al cerrarlo o terminar el proceso.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            bail!("ya hay un supervisor activo para este directorio de datos");
        }
        return Err(error).context("no se pudo adquirir el lock del supervisor");
    }
    Ok(file)
}

pub fn ping() -> anyhow::Result<Option<u32>> {
    match request_once(&Request::Ping) {
        Ok(Some(v)) => Ok(v.get("pid").and_then(Value::as_u64).map(|p| p as u32)),
        Ok(None) => Ok(None),
        Err(err)
            if err.chain().any(|cause| {
                cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    )
                })
            }) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub fn start() -> anyhow::Result<()> {
    if ping()?.is_some() {
        return Ok(());
    }
    let exe = crate::paths::claunch_executable()
        .context("no se pudo resolver el ejecutable de claunch para iniciar el supervisor")?;
    let mut command = Command::new(exe);
    command
        .args(["supervisor", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear();
    for key in ["HOME", "PATH", "XDG_DATA_HOME", "CLAUNCH_DATA_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    use std::os::unix::process::CommandExt;
    // El supervisor no debe heredar el terminal ni recibir SIGHUP al cerrar la TUI.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _child = command
        .spawn()
        .context("no se pudo iniciar el supervisor")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if ping()?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("el supervisor no respondió después de iniciarlo");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn stop() -> anyhow::Result<bool> {
    if ping()?.is_none() {
        return Ok(false);
    }
    request_once(&Request::Shutdown)?;
    Ok(true)
}

pub fn serve() -> anyhow::Result<()> {
    let path = socket_path();
    let dir = path.parent().context("ruta IPC sin directorio")?;
    std::fs::create_dir_all(dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    // Mantener el descriptor abierto durante toda la vida del daemon evita que
    // carreras de `start` creen dos monitores para la misma SQLite.
    let _lock = acquire_supervisor_lock()?;
    // Verifica migraciones antes de aceptar peticiones.
    super::store::Store::open()?;
    if let Ok(meta) = std::fs::symlink_metadata(&path)
        && meta.file_type().is_socket()
    {
        match UnixStream::connect(&path) {
            Ok(_) => bail!("ya hay un supervisor escuchando en {}", path.display()),
            Err(_) => std::fs::remove_file(&path)?,
        }
    }
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("no se pudo abrir el socket {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    super::pty::cleanup_expired();
    let stopping = Arc::new(AtomicBool::new(false));
    let monitor_stopping = Arc::clone(&stopping);
    let monitor = std::thread::spawn(move || {
        let mut last_log_cleanup = Instant::now();
        let mut last_wake = Instant::now();
        while !monitor_stopping.load(Ordering::Acquire) {
            crate::data::monitor_processes_once();
            if last_wake.elapsed() >= Duration::from_secs(2) {
                last_wake = Instant::now();
                if let Err(err) = crate::coordination::Store::wake_idle_recipients() {
                    crate::warn_log!("supervisor: no se pudo avisar a miembros inactivos: {err:#}");
                }
            }
            if last_log_cleanup.elapsed() >= Duration::from_secs(24 * 60 * 60) {
                super::pty::cleanup_expired();
                last_log_cleanup = Instant::now();
            }
            let until = Instant::now() + Duration::from_millis(500);
            while !monitor_stopping.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    while !stopping.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let stopping = Arc::clone(&stopping);
                std::thread::spawn(move || {
                    if let Err(err) = handle(stream, stopping) {
                        crate::warn_log!("supervisor IPC: {err:#}");
                    }
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(err) => crate::warn_log!("supervisor IPC accept: {err}"),
        }
    }
    let _ = monitor.join();
    let _ = std::fs::remove_file(path);
    Ok(())
}

pub fn request(request: &Request) -> anyhow::Result<Option<Value>> {
    start()?;
    request_once(request)
}

fn request_once(request: &Request) -> anyhow::Result<Option<Value>> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path).with_context(|| {
        format!(
            "no se pudo conectar con el supervisor en {}",
            path.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    serde_json::to_writer(
        &mut stream,
        &Envelope {
            protocol_version: 1,
            request: request.clone(),
        },
    )?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut line = String::new();
    let read = stream.take(MAX_REQUEST).read_to_string(&mut line)?;
    anyhow::ensure!(
        read as u64 <= MAX_REQUEST,
        "respuesta IPC supera el límite permitido"
    );
    let response: Response = serde_json::from_str(line.trim()).context("respuesta IPC inválida")?;
    anyhow::ensure!(response.protocol_version == 1, "versión IPC incompatible");
    if let Some(error) = response.error {
        bail!("{error}");
    }
    Ok(response.result)
}

fn handle(mut stream: UnixStream, stopping: Arc<AtomicBool>) -> anyhow::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let reader = std::io::BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let read = reader.take(MAX_REQUEST).read_line(&mut line)?;
    anyhow::ensure!(read as u64 <= MAX_REQUEST, "solicitud IPC demasiado grande");
    let envelope: Envelope = serde_json::from_str(line.trim()).context("solicitud IPC inválida")?;
    if envelope.protocol_version != 1 {
        bail!("versión IPC no soportada: {}", envelope.protocol_version);
    }
    let mut stop_after_response = false;
    let response = match envelope.request {
        Request::Ping => Response {
            protocol_version: 1,
            result: Some(serde_json::json!({"pid":std::process::id(),"schema_version":1})),
            error: None,
        },
        Request::AppendEvents { events } => {
            match super::store::Store::open().and_then(|mut store| store.append_events(&events)) {
                Ok(inserted) => Response {
                    protocol_version: 1,
                    result: Some(serde_json::json!({"inserted":inserted})),
                    error: None,
                },
                Err(err) => Response {
                    protocol_version: 1,
                    result: None,
                    error: Some(format!("{err:#}")),
                },
            }
        }
        Request::ListEvents {
            session_id,
            after_sequence,
            limit,
        } => match super::store::Store::open()
            .and_then(|store| store.list_events(&session_id, after_sequence, limit))
        {
            Ok(events) => Response {
                protocol_version: 1,
                result: Some(serde_json::to_value(events)?),
                error: None,
            },
            Err(err) => Response {
                protocol_version: 1,
                result: None,
                error: Some(format!("{err:#}")),
            },
        },
        Request::Shutdown => {
            stop_after_response = true;
            Response {
                protocol_version: 1,
                result: Some(serde_json::json!({"stopping":true})),
                error: None,
            }
        }
    };
    serde_json::to_writer(&mut stream, &response)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    if stop_after_response {
        stopping.store(true, Ordering::Release);
    }
    Ok(())
}
