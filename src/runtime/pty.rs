//! Puente de PTY Unix para retransmitir la sesión interactiva y conservar una
//! copia privada, acotada y consultable de la salida del arnés.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context;

pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const LOG_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const COPY_BUFFER: usize = 16 * 1024;

pub struct Session {
    master: OwnedFd,
    raw_terminal: Option<RawTerminal>,
    log: File,
    log_id: String,
    written: u64,
    /// Aviso a la sesión inactiva (solo si el opt-in de wake está activo).
    wake: Option<super::wake::Listener>,
    last_user_input: Instant,
    last_output: Instant,
    /// Enter diferido tras escribir un aviso (los TUI lo toman como pegado si va junto).
    deferred_enter: Option<Instant>,
}

struct RawTerminal {
    fd: RawFd,
    original: libc::termios,
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        // SAFETY: `original` fue leído de este fd y la guarda vive mientras
        // el fd siga siendo el stdin de este proceso.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
        }
    }
}

impl Session {
    pub fn log_id(&self) -> &str {
        &self.log_id
    }

    /// Activa el aviso a esta sesión con la clave de sesión del lanzamiento.
    pub fn enable_wake(&mut self, key: &str) {
        match super::wake::Listener::bind(key) {
            Ok(listener) => self.wake = Some(listener),
            Err(err) => crate::warn_log!("pty: no se pudo activar el aviso de la sesión: {err:#}"),
        }
    }

    /// Atiende un aviso pendiente. Solo escribe si el prompt está en reposo:
    /// sin entrada reciente del usuario ni salida reciente del arnés, y sin
    /// bytes pendientes de entrega.
    fn serve_wake(&mut self, pending_input: &mut Vec<u8>, input_offset: &mut usize) {
        let Some(listener) = &self.wake else { return };
        let Some((text, stream)) = listener.next() else {
            return;
        };
        let idle = self.last_user_input.elapsed() >= super::wake::USER_QUIET
            && self.last_output.elapsed() >= super::wake::OUTPUT_QUIET
            && pending_input.is_empty()
            && self.deferred_enter.is_none();
        let outcome = if text.is_empty() {
            super::wake::Outcome::Error("texto vacío".into())
        } else if idle {
            pending_input.extend_from_slice(text.as_bytes());
            *input_offset = 0;
            self.deferred_enter = Some(Instant::now() + Duration::from_millis(400));
            super::wake::Outcome::Sent
        } else {
            super::wake::Outcome::Busy
        };
        super::wake::reply(stream, &outcome);
    }

    pub fn wait(&mut self, child: &mut Child) -> anyhow::Result<ExitStatus> {
        let master = self.master.as_raw_fd();
        let mut input_open = true;
        let mut master_open = true;
        let mut status = None;
        let mut last_resize = Instant::now() - Duration::from_secs(1);
        let mut buffer = [0u8; COPY_BUFFER];
        let mut pending_input: Vec<u8> = Vec::new();
        let mut input_offset = 0usize;

        loop {
            if status.is_none() {
                status = child.try_wait().context("no se pudo consultar el arnés")?;
                self.serve_wake(&mut pending_input, &mut input_offset);
                if self.deferred_enter.is_some_and(|at| Instant::now() >= at)
                    && input_offset >= pending_input.len()
                {
                    self.deferred_enter = None;
                    pending_input.push(b'\r');
                }
            }
            let mut fds = [
                libc::pollfd {
                    fd: if master_open { master } else { -1 },
                    events: libc::POLLIN
                        | libc::POLLHUP
                        | if input_offset < pending_input.len() {
                            libc::POLLOUT
                        } else {
                            0
                        },
                    revents: 0,
                },
                libc::pollfd {
                    fd: if input_open && status.is_none() && input_offset >= pending_input.len() {
                        libc::STDIN_FILENO
                    } else {
                        -1
                    },
                    events: libc::POLLIN | libc::POLLHUP,
                    revents: 0,
                },
            ];
            // La ventana puede cambiar mientras el harness esté en primer plano.
            if last_resize.elapsed() >= Duration::from_millis(200) {
                resize_from_stdin(master);
                last_resize = Instant::now();
            }
            // Después de terminar el arnés drenamos lo ya escrito y transferimos
            // el master al recolector si quedaron hijos con el slave abierto.
            if status.is_some() && master_open {
                drain_available(master, &mut buffer, &mut self.log, &mut self.written)?;
                break;
            }
            if !master_open {
                if status.is_some() {
                    break;
                }
            }
            // SAFETY: `fds` apunta a dos pollfd válidos y el timeout es finito.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 100) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err).context("falló poll del PTY");
            }
            if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                self.last_output = Instant::now();
                master_open =
                    read_available(master, &mut buffer, &mut self.log, &mut self.written)?;
                if !master_open {
                    input_open = false;
                    pending_input.clear();
                    input_offset = 0;
                }
            }
            if fds[0].revents & libc::POLLOUT != 0 && input_offset < pending_input.len() {
                let n = unsafe {
                    libc::write(
                        master,
                        pending_input[input_offset..].as_ptr().cast(),
                        pending_input.len() - input_offset,
                    )
                };
                if n > 0 {
                    input_offset += n as usize;
                    if input_offset == pending_input.len() {
                        pending_input.clear();
                        input_offset = 0;
                    }
                } else if n < 0 {
                    let err = io::Error::last_os_error();
                    if !matches!(
                        err.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        input_open = false;
                        pending_input.clear();
                        input_offset = 0;
                    }
                }
            }
            if fds[1].revents & libc::POLLIN != 0 {
                let n = unsafe {
                    libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len())
                };
                if n == 0 {
                    input_open = false;
                } else if n > 0 {
                    self.last_user_input = Instant::now();
                    pending_input.extend_from_slice(&buffer[..n as usize]);
                    input_offset = 0;
                } else {
                    let err = io::Error::last_os_error();
                    if !matches!(
                        err.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        input_open = false;
                    }
                }
            }
            if fds[1].revents & libc::POLLHUP != 0 {
                input_open = false;
            }
            if let Some(exit) = child.try_wait().context("no se pudo esperar el arnés")? {
                status = Some(exit);
            }
        }

        self.log.flush()?;
        let _ = self.log.sync_data();
        // El arnés puede haber dejado procesos desacoplados que aún escriben al
        // mismo PTY. Un recolector sin TUI conserva la salida y evita colgarlos
        // al cerrar este proceso lanzador.
        self.raw_terminal.take();
        if master_open {
            if let Err(err) = spawn_tail_collector(self.master.as_raw_fd(), &self.log_id) {
                crate::warn_log!(
                    "pty: no se pudo transferir el log de procesos separados: {err:#}"
                );
            } else {
                // El fd ya está heredado por el recolector; el padre puede salir.
                return status.context("el arnés terminó sin estado");
            }
        }
        status.context("el arnés terminó sin estado")
    }
}

/// Arranca `command` en un PTY cuando stdin es terminal. Si no hay terminal o
/// el PTY/log no se puede preparar, conserva el lanzamiento directo habitual.
pub fn spawn(command: &mut Command, log_id: &str) -> anyhow::Result<(Child, Option<Session>)> {
    if !valid_log_id(log_id) || unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return command
            .spawn()
            .map(|child| (child, None))
            .context("no se pudo lanzar el arnés");
    }
    let Some((master, slave, raw, winsize)) = open_terminal_pair()? else {
        return command
            .spawn()
            .map(|child| (child, None))
            .context("no se pudo lanzar el arnés");
    };
    let log = match create_log(log_id) {
        Ok(file) => file,
        Err(err) => {
            crate::warn_log!(
                "pty: no se pudo crear log privado; se usará el terminal directo: {err:#}"
            );
            return command
                .spawn()
                .map(|child| (child, None))
                .context("no se pudo lanzar el arnés");
        }
    };
    let (stdin_fd, stdout_fd, stderr_fd) = match (
        duplicate(slave.as_raw_fd()),
        duplicate(slave.as_raw_fd()),
        duplicate(slave.as_raw_fd()),
    ) {
        (Ok(stdin), Ok(stdout), Ok(stderr)) => (stdin, stdout, stderr),
        (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => {
            crate::warn_log!("pty: no se pudieron preparar los descriptores: {err}");
            return command
                .spawn()
                .map(|child| (child, None))
                .context("no se pudo lanzar el arnés");
        }
    };
    command
        .stdin(Stdio::from(stdin_fd))
        .stdout(Stdio::from(stdout_fd))
        .stderr(Stdio::from(stderr_fd));
    use std::os::unix::process::CommandExt;
    // El proceso recibe un PTY controlador con sesión/grupo propios. El signal
    // handler del lanzador reenvía Ctrl+C como byte y el PTY genera SIGINT.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .context("no se pudo iniciar el arnés en el PTY")?;
    drop(slave);
    if let Some(winsize) = winsize {
        // SAFETY: winsize es la estructura obtenida de stdin antes del spawn.
        unsafe {
            libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &winsize);
        }
    }
    let session = Session {
        master,
        raw_terminal: Some(raw),
        log,
        log_id: log_id.to_string(),
        written: 0,
        wake: None,
        last_user_input: Instant::now(),
        last_output: Instant::now(),
        deferred_enter: None,
    };
    Ok((child, Some(session)))
}

/// Subcomando interno: conserva el PTY de hijos separados después de que el
/// arnés raíz termina.
pub fn collect_detached(fd: RawFd, log_id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        fd >= 3 && valid_log_id(log_id),
        "parámetros internos de PTY inválidos"
    );
    // El fd se hereda con CLOEXEC apagado. Se restaura a bloqueante en el helper.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    anyhow::ensure!(flags >= 0, "no se pudo consultar el descriptor PTY");
    unsafe {
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
    }
    // SAFETY: el proceso interno recibió ownership exclusivo de este fd.
    let master = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut log = OpenOptions::new()
        .append(true)
        .open(log_path(log_id)?)
        .context("no se pudo reabrir el log de PTY")?;
    let mut written = log.metadata()?.len().min(MAX_LOG_BYTES);
    let mut buffer = [0u8; COPY_BUFFER];
    loop {
        let n = unsafe { libc::read(master.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if n > 0 {
            capture(&mut log, &buffer[..n as usize], &mut written)?;
            continue;
        }
        if n == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EIO) {
            break;
        }
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err).context("falló la lectura del PTY separado");
    }
    log.flush()?;
    let _ = log.sync_data();
    Ok(())
}

fn open_terminal_pair()
-> anyhow::Result<Option<(OwnedFd, OwnedFd, RawTerminal, Option<libc::winsize>)>> {
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: stdin es una terminal según isatty y original es una salida válida.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } == -1 {
        return Ok(None);
    }
    let mut raw = original;
    unsafe {
        libc::cfmakeraw(&mut raw);
    }
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    let mut winsize: libc::winsize = unsafe { std::mem::zeroed() };
    let has_winsize =
        unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ as _, &mut winsize) } == 0;
    let (term_ptr, win_ptr) = (
        &original as *const libc::termios as *mut _,
        if has_winsize {
            &winsize as *const libc::winsize as *mut _
        } else {
            std::ptr::null_mut()
        },
    );
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty inicializa ambos fds y copia estructuras opcionales.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            term_ptr,
            win_ptr,
        )
    } == -1
    {
        return Ok(None);
    }
    // SAFETY: openpty devolvió ownership de ambos descriptores.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    if let Err(err) =
        set_cloexec(master.as_raw_fd(), true).and_then(|()| set_cloexec(slave.as_raw_fd(), true))
    {
        crate::warn_log!("pty: no se pudieron proteger los descriptores: {err}");
        return Ok(None);
    }
    if let Err(err) = set_nonblocking(master.as_raw_fd()) {
        crate::warn_log!("pty: no se pudo activar lectura no bloqueante: {err}");
        return Ok(None);
    }
    // Instala modo raw después de crear correctamente los recursos y antes del spawn.
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } == -1 {
        return Ok(None);
    }
    Ok(Some((
        master,
        slave,
        RawTerminal {
            fd: libc::STDIN_FILENO,
            original,
        },
        has_winsize.then_some(winsize),
    )))
}

fn duplicate(fd: RawFd) -> io::Result<OwnedFd> {
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl devolvió un descriptor nuevo con ownership transferible.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

fn set_cloexec(fd: RawFd, enabled: bool) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let next = if enabled {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, next) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn create_log(id: &str) -> anyhow::Result<File> {
    let path = log_path(id)?;
    let dir = path.parent().context("ruta de log sin directorio")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    cleanup_expired_logs(dir);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    Ok(file)
}

fn cleanup_expired_logs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "log")
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age > LOG_RETENTION)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub fn cleanup_expired() {
    let dir = crate::paths::data_dir().join("runtime").join("output");
    cleanup_expired_logs(&dir);
}

pub fn log_path(id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(valid_log_id(id), "id de log inválido");
    Ok(crate::paths::data_dir()
        .join("runtime")
        .join("output")
        .join(format!("{id}.log")))
}

/// Lee un fragmento UTF-8 seguro de un log local. Los offsets y límites se
/// expresan en bytes; no conserva escapes ANSI ni otros controles de terminal.
#[allow(dead_code)]
pub fn read_log(id: &str, offset: u64, limit: usize) -> anyhow::Result<(String, u64, bool, u64)> {
    let path = log_path(id)?;
    read_log_file(&path, offset, limit)
}

#[allow(dead_code)]
fn read_log_file(
    path: &std::path::Path,
    offset: u64,
    limit: usize,
) -> anyhow::Result<(String, u64, bool, u64)> {
    let mut file =
        File::open(path).with_context(|| format!("no se encontró el log {}", path.display()))?;
    let total = file.metadata()?.len();
    anyhow::ensure!(offset <= total, "offset excede el tamaño actual del log");
    let size = limit.clamp(1, 32 * 1024).min((total - offset) as usize);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes)?;
    let next = offset.saturating_add(size as u64);
    Ok((
        strip_terminal_controls(&String::from_utf8_lossy(&bytes)),
        next,
        next >= total,
        total,
    ))
}

fn valid_log_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[allow(dead_code)]
fn strip_terminal_controls(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    for code in chars.by_ref() {
                        if ('@'..='~').contains(&code) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(code) = chars.next() {
                        if code == '\u{7}' {
                            break;
                        }
                        if code == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) | None => {}
            }
        } else if ch == '\r' {
            output.push('\n');
        } else if ch == '\n' || ch == '\t' || !ch.is_control() {
            output.push(ch);
        }
    }
    output
}

fn read_available(
    fd: RawFd,
    buffer: &mut [u8],
    log: &mut File,
    written: &mut u64,
) -> io::Result<bool> {
    loop {
        let n = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if n > 0 {
            let bytes = &buffer[..n as usize];
            let _ = write_fd(libc::STDOUT_FILENO, bytes);
            capture(log, bytes, written)?;
            continue;
        }
        if n == 0 {
            return Ok(false);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EIO) {
            return Ok(false);
        }
        if matches!(
            err.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        ) {
            return Ok(true);
        }
        return Err(err);
    }
}

fn drain_available(
    fd: RawFd,
    buffer: &mut [u8],
    log: &mut File,
    written: &mut u64,
) -> anyhow::Result<()> {
    let _ = read_available(fd, buffer, log, written)?;
    Ok(())
}

fn capture(log: &mut File, bytes: &[u8], written: &mut u64) -> io::Result<()> {
    let available = MAX_LOG_BYTES.saturating_sub(*written) as usize;
    let take = available.min(bytes.len());
    if take > 0 {
        log.write_all(&bytes[..take])?;
        *written += take as u64;
    }
    Ok(())
}

fn write_fd(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < bytes.len() {
        let n = unsafe { libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset) };
        if n > 0 {
            offset += n as usize;
        } else if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        } else {
            return Err(io::Error::other("escritura PTY sin progreso"));
        }
    }
    Ok(())
}

fn resize_from_stdin(master: RawFd) {
    let mut winsize: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ as _, &mut winsize) } == 0 {
        unsafe {
            libc::ioctl(master, libc::TIOCSWINSZ as _, &winsize);
        }
    }
}

fn spawn_tail_collector(master: RawFd, log_id: &str) -> anyhow::Result<()> {
    let old_flags = unsafe { libc::fcntl(master, libc::F_GETFD) };
    anyhow::ensure!(
        old_flags >= 0,
        "no se pudo consultar el PTY para transferirlo"
    );
    set_cloexec(master, false)?;
    let exe = crate::paths::claunch_executable()
        .context("no se pudo resolver claunch para conservar PTY")?;
    let mut command = Command::new(exe);
    command
        .args(["__capture-pty", &master.to_string(), log_id])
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
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let result = command
        .spawn()
        .context("no se pudo iniciar recolector PTY separado");
    let _ = set_cloexec(master, true);
    result?;
    Ok(())
}

pub fn cli(args: &[String]) -> std::process::ExitCode {
    let result = (|| -> anyhow::Result<()> {
        let fd: RawFd = args
            .first()
            .context("falta fd")?
            .parse()
            .context("fd inválido")?;
        let log_id = args.get(1).context("falta id del log")?;
        collect_detached(fd, log_id)
    })();
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            crate::warn_log!("recolector PTY: {err:#}");
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_terminal_controls_and_normalizes_newlines() {
        let raw = "\x1b[31mhola\x1b[0m\r\nmundo\x07\x1b]0;título\x07 fin";
        assert_eq!(strip_terminal_controls(raw), "hola\n\nmundo fin");
        assert!(valid_log_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_log_id("../secreto"));
        assert!(!valid_log_id("abc"));
    }

    #[test]
    fn read_log_file_paginates_utf8_safely() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("pty-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.txt");
        std::fs::write(&path, b"\x1b[32mabc\x1b[0m\r\ndef").unwrap();
        let (text, next, done, total) = read_log_file(&path, 0, 5).unwrap();
        assert_eq!(next, 5);
        assert!(!done);
        assert_eq!(total, 17);
        assert_eq!(text, "");
        let (rest, next2, done2, _) = read_log_file(&path, next, 32 * 1024).unwrap();
        assert_eq!(next2, total);
        assert!(done2);
        assert_eq!(format!("{text}{rest}"), "abc\n\ndef");
        assert!(read_log_file(&path, total + 1, 10).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
