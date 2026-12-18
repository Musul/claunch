//! Procesos hijos de las consultas de límites (`opencode api`, `agy -p`).
//!
//! Siempre fuera del hilo de la interfaz y con un plazo hecho a mano. La salida
//! va a un archivo nuevo y no a una tubería: si el hijo deja algo en segundo
//! plano con la salida heredada (el actualizador de agy, o un servicio que
//! arranque opencode), una tubería no llega nunca al final y el lector se
//! quedaría colgado aunque el hijo ya haya salido. `stderr` va a la nada (no a
//! otro archivo, como pedía el diseño): tampoco es una tubería, claunch no la
//! lee ni la registra y así no hay un segundo archivo con lo que escriba el
//! agente. Al vencer el plazo solo se mata al hijo directo: lo que él lance es
//! suyo.
//!
//! El archivo de salida no se queda en disco aunque claunch termine a mitad de
//! la consulta (la respuesta de opencode lleva el workspace): ver [`output_file`].
//! Y el hijo tampoco: al salir de la interfaz se matan los que sigan en curso
//! ([`stop_all`]).

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

const PREFIX: &str = "consulta-";
const SUFFIX: &str = ".out";
/// Mucho más que el plazo más largo: un archivo así ya no es de ninguna consulta en curso.
const STALE: Duration = Duration::from_secs(10 * 60);

pub(super) struct Output {
    pub code: Option<i32>,
    pub stdout: String,
}

#[derive(Debug)]
pub(super) enum Error {
    /// No se pudo crear el archivo de salida.
    Io(std::io::Error),
    /// No arrancó (no existe, sin permiso…).
    Spawn(std::io::Error),
    Timeout,
    /// Se mató al salir de la interfaz ([`stop_all`]).
    Stopped,
}

impl Error {
    /// Motivo para el panel y el log (nunca lleva la salida del programa).
    pub fn describe(&self, what: &str, timeout: Duration) -> String {
        match self {
            Error::Io(e) => format!("no se pudo preparar la consulta de {what} ({})", e.kind()),
            Error::Spawn(e) => format!("no se pudo ejecutar {what} ({})", e.kind()),
            Error::Timeout => format!("{what} no respondió en {} s", timeout.as_secs()),
            Error::Stopped => format!("la consulta de {what} se canceló al cerrar claunch"),
        }
    }
}

/// Consultas en curso. El plazo de cada una lo vigila el hilo de límites, que
/// muere con claunch sin matar a nadie (`Child` no mata al hijo al soltarse):
/// sin este registro, un agy colgado (su actualizador) seguiría vivo y sin
/// plazo tras salir, en Unix además en otra sesión.
struct Running {
    next: AtomicU32,
    children: Mutex<Vec<(u32, Child)>>,
}

static RUNNING: Running = Running::new();

impl Running {
    const fn new() -> Running {
        Running {
            next: AtomicU32::new(0),
            children: Mutex::new(Vec::new()),
        }
    }

    /// Sin envenenamiento: un pánico en otro sitio no debe dejar hijos sueltos.
    fn lock(&self) -> MutexGuard<'_, Vec<(u32, Child)>> {
        self.children.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, child: Child) -> u32 {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().push((key, child));
        key
    }

    /// Mata y recoge todos los hijos; quien los esperaba recibe [`Error::Stopped`].
    fn stop(&self) {
        let children = std::mem::take(&mut *self.lock());
        for (_, mut child) in children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Mata las consultas que sigan en curso. Lo llama la interfaz al salir (también
/// por un pánico), después de restaurar la terminal.
pub fn stop_all() {
    RUNNING.stop();
}

/// Programa y argumentos previos de un comando de `Env`. Un shim `.cmd` de npm
/// se resuelve al programa real cuando se sabe (`paths::resolve_npm_shim`); si
/// no, se lanza tal cual (los argumentos de las consultas no llevan nada que
/// `cmd.exe` interprete).
pub(super) fn program(cmd: &[String]) -> Option<(PathBuf, Vec<String>)> {
    let first = cmd.first()?;
    match crate::paths::resolve_npm_shim(Path::new(first)).filter(|v| !v.is_empty()) {
        Some(real) => Some((
            PathBuf::from(&real[0]),
            real[1..].iter().chain(&cmd[1..]).cloned().collect(),
        )),
        None => Some((PathBuf::from(first), cmd[1..].to_vec())),
    }
}

/// Archivo nuevo en `scratch` para la salida del hijo, abierto para leer y
/// escribir. Se borra solo aunque claunch termine a mitad de la consulta y el
/// hijo siga escribiendo: en Unix se le quita el nombre nada más crearlo (0600
/// mientras tanto) y se lee por el descriptor; en Windows se abre con
/// `FILE_FLAG_DELETE_ON_CLOSE`, así que desaparece cuando lo cierran todos
/// (claunch y el hijo, que hereda un duplicado).
fn output_file(scratch: &Path) -> std::io::Result<File> {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    let path = scratch.join(format!("{PREFIX}{}-{n}{SUFFIX}", std::process::id()));
    std::fs::create_dir_all(scratch)?;
    let mut opts = OpenOptions::new();
    // `create_new`: nunca se escribe sobre un archivo que ya exista (podría ser un enlace).
    opts.read(true).write(true).create_new(true);
    private(&mut opts);
    let file = opts.open(&path)?;
    #[cfg(unix)]
    let _ = std::fs::remove_file(&path);
    Ok(file)
}

#[cfg(unix)]
fn private(opts: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    opts.mode(0o600);
}

#[cfg(windows)]
fn private(opts: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    opts.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
}

#[cfg(not(any(unix, windows)))]
fn private(_opts: &mut OpenOptions) {}

/// Borra las salidas viejas que pudieran quedar de un corte a media consulta
/// (en Windows, un apagado brusco antes de que se cerrara el archivo).
fn sweep(scratch: &Path) {
    let Ok(rd) = std::fs::read_dir(scratch) else {
        return;
    };
    let now = SystemTime::now();
    for e in rd.flatten() {
        let name = e.file_name();
        if !name
            .to_str()
            .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
        {
            continue;
        }
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d > STALE));
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Ejecuta `program args` en `cwd` con `stdin` nulo y espera como mucho
/// `timeout`. La salida pasa por un archivo de `scratch` (una carpeta de
/// claunch) que no se queda en disco.
pub(super) fn run(
    program: &Path,
    args: &[String],
    cwd: &Path,
    scratch: &Path,
    timeout: Duration,
) -> Result<Output, Error> {
    run_in(&RUNNING, program, args, cwd, scratch, timeout)
}

/// [`run`] apuntando el hijo en `running` (las pruebas usan uno propio).
fn run_in(
    running: &Running,
    program: &Path,
    args: &[String],
    cwd: &Path,
    scratch: &Path,
    timeout: Duration,
) -> Result<Output, Error> {
    sweep(scratch);
    let mut file = output_file(scratch).map_err(Error::Io)?;
    let out = file.try_clone().map_err(Error::Io)?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null());
    detach(&mut cmd);
    let result = match cmd.spawn() {
        Ok(child) => {
            // `cmd` guarda su copia del archivo hasta soltarlo: que solo la tenga el hijo.
            drop(cmd);
            wait(running, child, timeout)
        }
        Err(e) => Err(Error::Spawn(e)),
    };
    // El hijo escribió por un duplicado que comparte la posición: se lee desde el principio.
    let mut text = Vec::new();
    let _ = file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.read_to_end(&mut text));
    drop(file);
    let status = result?;
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&text).into_owned(),
    })
}

/// Espera al hijo mirando cada 50 ms; al vencer el plazo lo mata y lo recoge.
/// Mientras tanto vive en `running`, que lo mata si claunch sale antes. Se mira
/// con el registro tomado: así nunca se mata un pid ya recogido y reutilizado.
fn wait(running: &Running, child: Child, timeout: Duration) -> Result<ExitStatus, Error> {
    let key = running.add(child);
    let deadline = Instant::now() + timeout;
    loop {
        let mut children = running.lock();
        let Some(i) = children.iter().position(|(k, _)| *k == key) else {
            return Err(Error::Stopped);
        };
        match children[i].1.try_wait() {
            Ok(Some(status)) => {
                children.swap_remove(i);
                return Ok(status);
            }
            Ok(None) if Instant::now() < deadline => {}
            other => {
                let (_, mut child) = children.swap_remove(i);
                drop(children);
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Err(e) => Error::Io(e),
                    _ => Error::Timeout,
                });
            }
        }
        drop(children);
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Windows: `CREATE_NO_WINDOW` no abre ventana y, sobre todo, impide que el hijo
/// comparta la consola de la TUI y la ensucie.
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Unix: sesión propia, para que no lea de la terminal de la TUI ni reciba sus señales.
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    fn new_session() -> std::io::Result<()> {
        // SAFETY: `setsid` no toca memoria del proceso; si falla, la consulta sigue igual.
        unsafe { libc::setsid() };
        Ok(())
    }
    // SAFETY: entre `fork` y `exec` solo corre `new_session`, que llama a
    // `setsid` (async-signal-safe) y no reserva memoria ni toma cerrojos.
    unsafe { cmd.pre_exec(new_session) };
}

#[cfg(not(any(windows, unix)))]
fn detach(_cmd: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-hijo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    // Programas inofensivos del sistema; nunca un agente.
    #[cfg(windows)]
    fn slow() -> (&'static str, Vec<String>) {
        ("ping", vec!["-n".into(), "4".into(), "127.0.0.1".into()])
    }
    #[cfg(not(windows))]
    fn slow() -> (&'static str, Vec<String>) {
        ("sleep", vec!["3".into()])
    }
    #[cfg(windows)]
    fn echo() -> (&'static str, Vec<String>) {
        ("cmd", vec!["/c".into(), "echo".into(), "hola".into()])
    }
    #[cfg(not(windows))]
    fn echo() -> (&'static str, Vec<String>) {
        ("sh", vec!["-c".into(), "echo hola".into()])
    }

    #[test]
    fn the_deadline_cuts_a_slow_child_and_output_goes_through_a_file() {
        let dir = scratch("plazo");
        let (p, a) = slow();
        let t = Instant::now();
        let r = run(
            Path::new(p),
            &a,
            &std::env::temp_dir(),
            &dir,
            Duration::from_secs(1),
        );
        assert!(matches!(r, Err(Error::Timeout)), "{:?}", r.err());
        assert!(
            t.elapsed() < Duration::from_millis(2_800),
            "{:?}",
            t.elapsed()
        );
        let (p, a) = echo();
        let out = run(
            Path::new(p),
            &a,
            &std::env::temp_dir(),
            &dir,
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!((out.code, out.stdout.trim()), (Some(0), "hola"));
        // Los archivos de salida no se quedan.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(matches!(
            run(
                Path::new("no-existe-claunch-xyz"),
                &[],
                &std::env::temp_dir(),
                &dir,
                Duration::from_secs(1)
            ),
            Err(Error::Spawn(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaving_claunch_kills_the_queries_still_running() {
        let dir = scratch("salida");
        // Un registro propio: el global es de las consultas de verdad, y
        // vaciarlo aquí mataría las de las pruebas que corren a la vez.
        let running = Running::new();
        let (p, a) = slow();
        let t = Instant::now();
        std::thread::scope(|s| {
            let query = s.spawn(|| {
                run_in(
                    &running,
                    Path::new(p),
                    &a,
                    &std::env::temp_dir(),
                    &dir,
                    Duration::from_secs(60),
                )
            });
            while running.lock().is_empty() {
                assert!(t.elapsed() < Duration::from_secs(10), "el hijo no arrancó");
                std::thread::sleep(Duration::from_millis(10));
            }
            running.stop();
            assert!(matches!(query.join().unwrap(), Err(Error::Stopped)));
        });
        assert!(
            t.elapsed() < Duration::from_millis(2_800),
            "{:?}",
            t.elapsed()
        );
        assert!(running.lock().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_output_does_not_stay_on_disk_if_claunch_quits_mid_query() {
        let dir = scratch("huerfano");
        let file = output_file(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        // claunch suelta su archivo (como si saliera) y el hijo sigue escribiendo un rato.
        let (p, a) = slow();
        let mut child = Command::new(p)
            .args(&a)
            .stdin(Stdio::null())
            .stdout(file.try_clone().unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        drop(file);
        child.wait().unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_leftovers_are_swept_and_nothing_else() {
        let dir = scratch("barrido");
        std::fs::create_dir_all(&dir).unwrap();
        let (old, fresh, other) = (
            dir.join("consulta-1-0.out"),
            dir.join("consulta-2-0.out"),
            dir.join("opencode.json"),
        );
        let an_hour_ago = SystemTime::now() - Duration::from_secs(3600);
        for p in [&old, &fresh, &other] {
            std::fs::write(p, "x").unwrap();
        }
        for p in [&old, &other] {
            File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(an_hour_ago)
                .unwrap();
        }
        sweep(&dir);
        assert!(!old.exists() && fresh.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shims_fall_back_to_the_command_as_is() {
        let cmd = vec!["opencode".to_string(), "--print-logs".to_string()];
        let (p, a) = program(&cmd).unwrap();
        assert_eq!(
            (p, a),
            (PathBuf::from("opencode"), vec!["--print-logs".to_string()])
        );
        assert!(program(&[]).is_none());
    }
}
