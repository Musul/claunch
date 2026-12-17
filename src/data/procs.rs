//! Procesos del sistema, para ver las sesiones abiertas fuera de claunch
//! (ver `external`).
//!
//! Sin crates nuevos. En Windows, `ntdll` (`NtQuerySystemInformation`,
//! `NtQueryInformationProcess`, `NtQueryInformationFile`) y la memoria del
//! proceso (PEB) para su carpeta; en Linux, `/proc`. Las clases y los
//! desplazamientos de Windows no son API estable: cualquier error se toma por
//! «sin datos» (lista vacía o `None`), nunca se cae.
//!
//! El argv que devuelve [`inspect`] puede llevar prompts y claves (`pi
//! --api-key`): solo lo clasifica `external`, y no se guarda ni se registra.

use std::path::{Path, PathBuf};

/// Un proceso del sistema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProc {
    pub pid: u32,
    pub ppid: u32,
    /// Nombre de la imagen en Windows (`codex.exe`); `comm` en Linux.
    pub name: String,
    pub started_ms: i64,
    /// Identidad del proceso en el formato de `live::process_started`, para
    /// compararlo con los avisos de claunch y no confundir pids reciclados.
    pub proc_start: String,
}

/// Lo que se lee de un proceso candidato.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcDetail {
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    /// Entrada y salida estándar son una terminal. Solo en Linux: en Windows
    /// no hay forma barata de saberlo.
    pub tty: Option<bool>,
}

/// Todos los procesos visibles, con su padre y su hora de creación.
pub fn list() -> Vec<RawProc> {
    sys::list()
}

/// argv, carpeta y ejecutable de un proceso de [`list`]. `None` si ya no es
/// el mismo proceso (pid reciclado) o no se deja leer.
pub fn inspect(p: &RawProc) -> Option<ProcDetail> {
    sys::inspect(p)
}

/// Solo el ejecutable de un proceso de [`list`], sin leer su argv. En Linux
/// reconoce a un agente lanzado por un enlace con otro nombre (su `comm` es
/// ese nombre).
pub fn exe(p: &RawProc) -> Option<PathBuf> {
    sys::exe(p)
}

/// `Some(true)` si otro proceso tiene bloqueado el archivo. No toma ningún
/// lock: probarlo con uno haría fallar al agente que fuera a tomarlo.
pub fn locked(file: &Path) -> Option<bool> {
    sys::locked(file)
}

/// Procesos que tienen el archivo abierto (Windows) o bloqueado (Linux).
pub fn holders(file: &Path) -> Vec<u32> {
    sys::holders(file)
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows_sys::Wdk::Storage::FileSystem::{
        FileProcessIdsUsingFileInformation, NtQueryInformationFile,
    };
    use windows_sys::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
        ProcessWow64Information,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, FILETIME, HANDLE,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_BASIC_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_VM_READ, QueryFullProcessImageNameW,
    };

    use super::{ProcDetail, RawProc, le, parse_process_list, split_cmdline, utf16_in};

    /// Las estructuras de ntdll se leen por desplazamientos, y los que se usan
    /// son los de 64 bits.
    const SUPPORTED: bool = cfg!(target_pointer_width = "64");
    /// Tope de los búferes que crecen (la lista de procesos ronda los 300 KB).
    const MAX_LIST: usize = 64 << 20;
    /// Una línea de comandos de Windows no pasa de 32 767 caracteres.
    const MAX_CMDLINE: usize = 1 << 20;
    /// `FILE_READ_ATTRIBUTES`: basta para preguntar quién tiene abierto un archivo.
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    /// Compartido para leer, escribir y borrar: no estorba a quien lo tenga abierto.
    const SHARE_ALL: u32 = 7;

    /// Último tamaño con el que cupo la lista: evita repetir la llamada en cada pasada.
    static LIST_SIZE: AtomicUsize = AtomicUsize::new(512 << 10);

    /// El búfer no basta: `STATUS_INFO_LENGTH_MISMATCH`, `STATUS_BUFFER_OVERFLOW`
    /// o `STATUS_BUFFER_TOO_SMALL`.
    fn too_small(status: i32) -> bool {
        matches!(status as u32, 0xC000_0004 | 0x8000_0005 | 0xC000_0023)
    }

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: el handle es nuestro y se cierra una sola vez.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        // SAFETY: OpenProcess no toca memoria nuestra; un handle nulo es un error.
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    /// Hora de creación (FILETIME) del proceso abierto.
    fn created(h: &Handle) -> Option<u64> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: las cuatro salidas son variables locales.
        let ok = unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) } != 0;
        ok.then(|| (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
    }

    /// Bytes de un búfer de `u64`: ntdll escribe estructuras alineadas a 8.
    fn bytes(buf: &[u64]) -> &[u8] {
        // SAFETY: la misma memoria vista como bytes; `u8` no tiene requisitos
        // de alineación ni de valor.
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 8) }
    }

    pub fn list() -> Vec<RawProc> {
        if !SUPPORTED {
            return Vec::new();
        }
        let mut size = LIST_SIZE.load(Ordering::Relaxed);
        loop {
            let mut buf = vec![0u64; size / 8];
            let mut need = 0u32;
            // SAFETY: ntdll escribe como mucho el tamaño indicado en un búfer nuestro.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    &mut need,
                )
            };
            if status >= 0 {
                LIST_SIZE.store(size, Ordering::Relaxed);
                let b = bytes(&buf);
                return parse_process_list(b, b.as_ptr() as usize);
            }
            // Con margen para los procesos que nazcan antes de la llamada siguiente.
            size = ((need as usize).max(size) + (64 << 10)).next_multiple_of(8);
            if !too_small(status) || size > MAX_LIST {
                return Vec::new();
            }
        }
    }

    pub fn inspect(p: &RawProc) -> Option<ProcDetail> {
        if !SUPPORTED {
            return None;
        }
        let born: u64 = p.proc_start.parse().ok()?;
        // Tiene que ser el proceso de `list`: el pid pudo reciclarse entre medias.
        let same = |h: &Handle| created(h) == Some(born);
        let h = open(p.pid, PROCESS_QUERY_LIMITED_INFORMATION).filter(|h| same(h))?;
        let argv = split_cmdline(&command_line(&h)?);
        let exe = image_path(&h);
        drop(h);
        // La carpeta está en la memoria del proceso: uno elevado no deja leerla
        // (el argv sí) y se queda sin ella.
        let cwd = open(p.pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)
            .filter(|h| same(h))
            .and_then(|h| current_dir(&h));
        Some(ProcDetail {
            argv,
            cwd,
            exe,
            tty: None,
        })
    }

    pub fn exe(p: &RawProc) -> Option<PathBuf> {
        if !SUPPORTED {
            return None;
        }
        let born: u64 = p.proc_start.parse().ok()?;
        let h =
            open(p.pid, PROCESS_QUERY_LIMITED_INFORMATION).filter(|h| created(h) == Some(born))?;
        image_path(&h)
    }

    /// Línea de comandos (`ProcessCommandLineInformation`, clase 60).
    fn command_line(h: &Handle) -> Option<String> {
        let mut size = 4096usize;
        loop {
            let mut buf = vec![0u64; size / 8];
            let mut need = 0u32;
            // SAFETY: ntdll escribe como mucho el tamaño indicado en un búfer nuestro.
            let status = unsafe {
                NtQueryInformationProcess(
                    h.0,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    &mut need,
                )
            };
            if status >= 0 {
                let b = bytes(&buf);
                // UNICODE_STRING de 64 bits (Length@0, Buffer@8); el texto va en el mismo búfer.
                let len = u16::from_le_bytes(le(b, 0)) as usize;
                return utf16_in(
                    b,
                    b.as_ptr() as usize,
                    u64::from_le_bytes(le(b, 8)) as usize,
                    len,
                );
            }
            let need = need as usize;
            if !too_small(status) || need <= size || need > MAX_CMDLINE {
                return None;
            }
            size = need.next_multiple_of(8);
        }
    }

    fn image_path(h: &Handle) -> Option<PathBuf> {
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `len` es la capacidad del búfer en caracteres; no se escribe más.
        let ok = unsafe { QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut len) } != 0;
        ok.then(|| {
            PathBuf::from(String::from_utf16_lossy(
                &buf[..(len as usize).min(buf.len())],
            ))
        })
    }

    /// Carpeta de trabajo, tal como la ve el proceso (también tras un `chdir`).
    fn current_dir(h: &Handle) -> Option<PathBuf> {
        let mut peb32 = 0usize;
        // SAFETY: la salida es una variable local del tamaño indicado.
        let status = unsafe {
            NtQueryInformationProcess(
                h.0,
                ProcessWow64Information,
                std::ptr::from_mut(&mut peb32).cast(),
                size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status < 0 {
            return None;
        }
        let text = if peb32 != 0 {
            // Proceso de 32 bits: PEB32 → ProcessParameters (+0x10) →
            // CurrentDirectory.DosPath (UNICODE_STRING32: Length +0x24, Buffer +0x28).
            let params = remote_u32(h, peb32.checked_add(0x10)?)? as usize;
            let len = remote_u16(h, params.checked_add(0x24)?)? as usize;
            remote_text(h, remote_u32(h, params.checked_add(0x28)?)? as usize, len)?
        } else {
            let mut pbi = PROCESS_BASIC_INFORMATION::default();
            // SAFETY: la salida es una estructura local del tamaño indicado.
            let status = unsafe {
                NtQueryInformationProcess(
                    h.0,
                    ProcessBasicInformation,
                    std::ptr::from_mut(&mut pbi).cast(),
                    size_of::<PROCESS_BASIC_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if status < 0 {
                return None;
            }
            // PEB → ProcessParameters (+0x20) → CurrentDirectory.DosPath (Length +0x38, Buffer +0x40).
            let params = remote_u64(h, (pbi.PebBaseAddress as usize).checked_add(0x20)?)? as usize;
            let len = remote_u16(h, params.checked_add(0x38)?)? as usize;
            remote_text(h, remote_u64(h, params.checked_add(0x40)?)? as usize, len)?
        };
        // El PEB la guarda con barra final (`C:\repo\`).
        Some(crate::paths::natural(Path::new(&text)))
    }

    /// Copia `out.len()` bytes de la memoria del proceso; `false` si no se puede entera.
    fn remote(h: &Handle, addr: usize, out: &mut [u8]) -> bool {
        let mut got = 0usize;
        // SAFETY: solo se escribe en `out`, de `out.len()` bytes. La dirección
        // es del otro proceso y la valida el sistema (falla si no es legible).
        addr != 0
            && unsafe {
                ReadProcessMemory(
                    h.0,
                    addr as *const c_void,
                    out.as_mut_ptr().cast(),
                    out.len(),
                    &mut got,
                )
            } != 0
            && got == out.len()
    }

    fn remote_u16(h: &Handle, addr: usize) -> Option<u16> {
        let mut b = [0u8; 2];
        remote(h, addr, &mut b).then(|| u16::from_le_bytes(b))
    }

    fn remote_u32(h: &Handle, addr: usize) -> Option<u32> {
        let mut b = [0u8; 4];
        remote(h, addr, &mut b).then(|| u32::from_le_bytes(b))
    }

    fn remote_u64(h: &Handle, addr: usize) -> Option<u64> {
        let mut b = [0u8; 8];
        remote(h, addr, &mut b).then(|| u64::from_le_bytes(b))
    }

    /// Texto UTF-16 de `len` bytes en la memoria del proceso.
    fn remote_text(h: &Handle, addr: usize, len: usize) -> Option<String> {
        if len == 0 || len % 2 != 0 || len > 65_534 {
            return None;
        }
        let mut b = vec![0u8; len];
        remote(h, addr, &mut b)
            .then(|| utf16_in(&b, b.as_ptr() as usize, b.as_ptr() as usize, len))
            .flatten()
    }

    pub fn locked(file: &Path) -> Option<bool> {
        use std::io::Read;
        use std::os::windows::fs::OpenOptionsExt;
        let mut f = match std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .open(file)
        {
            Ok(f) => f,
            // Abierto por otro sin compartir: también está retenido.
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                return Some(true);
            }
            Err(_) => return None,
        };
        // Un lock de rango (`LockFileEx`, el de `File::try_lock`) que cubre el
        // byte 0 hace fallar la lectura aunque el archivo esté vacío. Leer no
        // toma ningún lock: no puede estorbar a quien vaya a tomarlo.
        match f.read(&mut [0u8; 1]) {
            Ok(_) => Some(false),
            Err(e) if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => Some(true),
            Err(_) => None,
        }
    }

    pub fn holders(file: &Path) -> Vec<u32> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        let Ok(f) = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .open(file)
        else {
            return Vec::new();
        };
        let mut words = 64usize;
        while words <= 1 << 16 {
            let mut buf = vec![0usize; words];
            let mut io = IO_STATUS_BLOCK::default();
            // SAFETY: ntdll escribe como mucho el tamaño indicado en un búfer nuestro;
            // el handle es del archivo abierto arriba, que sigue vivo.
            let status = unsafe {
                NtQueryInformationFile(
                    f.as_raw_handle() as HANDLE,
                    &mut io,
                    buf.as_mut_ptr().cast(),
                    (words * size_of::<usize>()) as u32,
                    FileProcessIdsUsingFileInformation,
                )
            };
            if status >= 0 {
                // FILE_PROCESS_IDS_USING_FILE_INFORMATION: el número (un ULONG
                // alineado como un puntero) y la lista de pids.
                let n = (buf[0] as u32 as usize).min(words - 1);
                return buf[1..=n].iter().map(|&pid| pid as u32).collect();
            }
            if !too_small(status) {
                break;
            }
            words *= 8;
        }
        Vec::new()
    }
}

/// `N` bytes de `b` desde `at`, o ceros si no los hay (nunca se cae por un
/// dato corrupto).
#[cfg(any(windows, test))]
fn le<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    b.get(at..at.saturating_add(N))
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; N])
}

/// Texto UTF-16 de `len` bytes que empieza en la dirección `ptr`, si cae
/// dentro de `buf` (que empieza en la dirección `base`).
#[cfg(any(windows, test))]
fn utf16_in(buf: &[u8], base: usize, ptr: usize, len: usize) -> Option<String> {
    if len == 0 {
        return Some(String::new());
    }
    let start = ptr.checked_sub(base)?;
    let bytes = buf.get(start..start.checked_add(len)?)?;
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// FILETIME (100 ns desde 1601) → ms Unix.
#[cfg(any(windows, test))]
fn filetime_ms(ft: u64) -> i64 {
    (ft / 10_000) as i64 - 11_644_473_600_000
}

/// Entradas `SYSTEM_PROCESS_INFORMATION` de 64 bits de `buf`, que empieza en
/// la dirección `base`: los nombres apuntan dentro del propio búfer.
#[cfg(any(windows, test))]
fn parse_process_list(buf: &[u8], base: usize) -> Vec<RawProc> {
    // Desplazamientos x64: NextEntryOffset@0, CreateTime@0x20, ImageName
    // (UNICODE_STRING: Length@0x38, Buffer@0x40), UniqueProcessId@0x50,
    // InheritedFromUniqueProcessId@0x58.
    const MIN_ENTRY: usize = 0x60;
    let mut out = Vec::new();
    let mut off = 0usize;
    while let Some(e) = buf.get(off..).filter(|e| e.len() >= MIN_ENTRY) {
        let next = u32::from_le_bytes(le(e, 0)) as usize;
        let created = u64::from_le_bytes(le(e, 0x20));
        let pid = u64::from_le_bytes(le(e, 0x50)) as u32;
        // El proceso inactivo (pid 0) no tiene nombre ni hora.
        if pid != 0 && created != 0 {
            let name_len = u16::from_le_bytes(le(e, 0x38)) as usize;
            let name = utf16_in(
                buf,
                base,
                u64::from_le_bytes(le(e, 0x40)) as usize,
                name_len,
            )
            .unwrap_or_default();
            out.push(RawProc {
                pid,
                ppid: u64::from_le_bytes(le(e, 0x58)) as u32,
                name,
                started_ms: filetime_ms(created),
                // Igual que `live::process_started` en Windows.
                proc_start: created.to_string(),
            });
        }
        if next == 0 {
            break;
        }
        off += next;
    }
    out
}

/// Divide una línea de comandos de Windows como `CommandLineToArgvW` (las
/// reglas que sigue también la biblioteca estándar de Rust).
#[cfg(any(windows, test))]
fn split_cmdline(line: &str) -> Vec<String> {
    let blank = |c: &char| *c == ' ' || *c == '\t';
    let mut chars = line.chars().peekable();
    // El programa: las comillas solo agrupan; una ruta no lleva escapes.
    let mut program = String::new();
    let mut quoted = false;
    for c in chars.by_ref() {
        match c {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => break,
            _ => program.push(c),
        }
    }
    let mut out = vec![program];
    while chars.next_if(blank).is_some() {}
    // El resto: N barras seguidas de comillas son N/2 barras (y una comilla
    // literal si N es impar); dentro de comillas, `""` es una comilla.
    let mut cur = String::new();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' if !quoted => {
                out.push(std::mem::take(&mut cur));
                while chars.next_if(blank).is_some() {}
            }
            '\\' => {
                let mut n = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    n += 1;
                }
                if chars.peek() == Some(&'"') {
                    cur.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', n));
                }
            }
            '"' if quoted => match chars.peek() {
                Some('"') => {
                    cur.push('"');
                    chars.next();
                }
                Some(_) => quoted = false,
                // Un `""` al final también es un argumento (vacío).
                None => break,
            },
            '"' => quoted = true,
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() || quoted {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
mod sys {
    use std::path::{Path, PathBuf};

    use super::{ProcDetail, RawProc, dev_numbers, lock_holders, parse_stat, split_nul};
    use crate::data::live;

    pub fn list() -> Vec<RawProc> {
        // Sin la hora de arranque del sistema no hay hora de los procesos.
        let (Some(btime), Some(hz)) = (live::boot_time_secs(), live::clock_ticks()) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            // Pudo salir entre el listado y la lectura.
            let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(st) = parse_stat(&text) else {
                continue;
            };
            if matches!(st.state, 'Z' | 'X' | 'x') {
                continue;
            }
            out.push(RawProc {
                pid,
                ppid: st.ppid,
                name: st.comm,
                started_ms: btime * 1000 + (st.start_ticks * 1000 / hz) as i64,
                proc_start: live::ticks_identity(st.start_ticks),
            });
        }
        out
    }

    pub fn inspect(p: &RawProc) -> Option<ProcDetail> {
        // Tiene que ser el proceso de `list`: el pid pudo reciclarse entre medias.
        if live::process_started(p.pid).as_deref() != Some(p.proc_start.as_str()) {
            return None;
        }
        let dir = PathBuf::from(format!("/proc/{}", p.pid));
        let argv = split_nul(&std::fs::read(dir.join("cmdline")).ok()?);
        // `exe`, `cwd` y `fd` solo los ve el mismo usuario.
        let exe = std::fs::read_link(dir.join("exe")).ok();
        let cwd = std::fs::read_link(dir.join("cwd")).ok();
        let tty = match (
            is_tty(&dir.join("fd").join("0")),
            is_tty(&dir.join("fd").join("1")),
        ) {
            (Some(input), Some(output)) => Some(input && output),
            _ => None,
        };
        Some(ProcDetail {
            argv,
            cwd,
            exe,
            tty,
        })
    }

    pub fn exe(p: &RawProc) -> Option<PathBuf> {
        // Si el pid se recicló entre medias, es el de otro proceso: la caché
        // va por `procStart` y lo olvida en cuanto el proceso de `list` no está.
        std::fs::read_link(format!("/proc/{}/exe", p.pid)).ok()
    }

    fn is_tty(fd: &Path) -> Option<bool> {
        let target = std::fs::read_link(fd).ok()?;
        let t = target.to_string_lossy();
        Some(t.starts_with("/dev/pts/") || t.starts_with("/dev/tty") || t == "/dev/console")
    }

    /// Dispositivo (mayor, menor) e inodo del archivo, para buscarlo en `/proc/locks`.
    fn lock_key(file: &Path) -> Option<(u64, u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::metadata(file).ok()?;
        let (major, minor) = dev_numbers(md.dev());
        Some((major, minor, md.ino()))
    }

    pub fn locked(file: &Path) -> Option<bool> {
        let key = lock_key(file)?;
        let locks = std::fs::read_to_string("/proc/locks").ok()?;
        Some(lock_holders(&locks, key).0)
    }

    pub fn holders(file: &Path) -> Vec<u32> {
        let Some(key) = lock_key(file) else {
            return Vec::new();
        };
        std::fs::read_to_string("/proc/locks")
            .map(|l| lock_holders(&l, key).1)
            .unwrap_or_default()
    }
}

/// Campos de `/proc/<pid>/stat` que hacen falta.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq)]
struct Stat {
    comm: String,
    state: char,
    ppid: u32,
    /// `starttime`: ticks desde el arranque del sistema.
    start_ticks: u64,
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(text: &str) -> Option<Stat> {
    // `pid (comm) estado ppid …`: el nombre va entre paréntesis y puede llevar
    // espacios y paréntesis, así que se corta por el último.
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_string();
    let mut fields = text.get(close + 1..)?.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse().ok()?;
    // `starttime` es el campo 22; el siguiente por leer es el 5.
    let start_ticks = fields.nth(22 - 5)?.parse().ok()?;
    Some(Stat {
        comm,
        state,
        ppid,
        start_ticks,
    })
}

/// argv de `/proc/<pid>/cmdline`, separado por NUL.
#[cfg(any(target_os = "linux", test))]
fn split_nul(raw: &[u8]) -> Vec<String> {
    let mut argv: Vec<String> = raw
        .split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    // Acaba en NUL, y quien reescribe su título (Pi) deja el resto relleno de NUL.
    while argv.last().is_some_and(String::is_empty) {
        argv.pop();
    }
    argv
}

/// Número mayor y menor de un `st_dev`, con la codificación de glibc (la del
/// kernel al escribir `/proc/locks`).
#[cfg(any(target_os = "linux", test))]
fn dev_numbers(dev: u64) -> (u64, u64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000);
    let minor = (dev & 0xff) | ((dev >> 12) & 0xffff_ff00);
    (major, minor)
}

/// Si hay algún lock sobre el archivo `(mayor, menor, inodo)` en el texto de
/// `/proc/locks`, y los pids que lo tienen.
#[cfg(any(target_os = "linux", test))]
fn lock_holders(text: &str, (major, minor, inode): (u64, u64, u64)) -> (bool, Vec<u32>) {
    let mut any = false;
    let mut pids = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // `N: -> …` es un proceso que espera el lock, no quien lo tiene.
        if fields.get(1) == Some(&"->") {
            continue;
        }
        // `… pid mayor:menor:inodo …`: mayor y menor en hexadecimal, el inodo en decimal.
        let Some(at) = fields.iter().position(|f| f.matches(':').count() == 2) else {
            continue;
        };
        let mut id = fields[at].split(':');
        let (Some(maj), Some(min), Some(ino)) = (id.next(), id.next(), id.next()) else {
            continue;
        };
        let same = u64::from_str_radix(maj, 16).ok() == Some(major)
            && u64::from_str_radix(min, 16).ok() == Some(minor)
            && ino.parse::<u64>().ok() == Some(inode);
        if !same {
            continue;
        }
        any = true;
        // Los locks de descripción abierta (OFD) no tienen pid: valen -1.
        let pid = at
            .checked_sub(1)
            .and_then(|i| fields[i].parse::<i64>().ok())
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| *p > 0);
        if let Some(pid) = pid
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    (any, pids)
}

// ---------------------------------------------------------------- resto

/// Ni Windows ni Linux: sin datos, pero compila.
#[cfg(not(any(windows, target_os = "linux")))]
mod sys {
    use std::path::{Path, PathBuf};

    use super::{ProcDetail, RawProc};

    pub fn list() -> Vec<RawProc> {
        Vec::new()
    }

    pub fn inspect(_p: &RawProc) -> Option<ProcDetail> {
        None
    }

    pub fn exe(_p: &RawProc) -> Option<PathBuf> {
        None
    }

    pub fn locked(_file: &Path) -> Option<bool> {
        None
    }

    pub fn holders(_file: &Path) -> Vec<u32> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_windows_command_lines_like_the_system() {
        let s = |line: &str| split_cmdline(line);
        // El shim de npm: el programa entre comillas y la ruta con `\\` (es literal).
        assert_eq!(
            s(r#""node"  "C:\npm\\node_modules\@x\pi-coding-agent\dist\cli.js" --session-id abc"#),
            [
                "node",
                r"C:\npm\\node_modules\@x\pi-coding-agent\dist\cli.js",
                "--session-id",
                "abc"
            ]
        );
        assert_eq!(
            s(r#""C:\Program Files\codex\codex.exe" resume 019f"#),
            [r"C:\Program Files\codex\codex.exe", "resume", "019f"]
        );
        assert_eq!(s("codex.exe"), ["codex.exe"]);
        // Barras ante comillas: se reducen a la mitad y una impar escapa la comilla.
        assert_eq!(s(r#"p a\\\"b "c\\" d\e"#), ["p", r#"a\"b"#, r"c\", r"d\e"]);
        // Comillas dobladas dentro de comillas, y argumentos vacíos.
        assert_eq!(s(r#"p "a""b" "" x"#), ["p", r#"a"b"#, "", "x"]);
        assert_eq!(s("p \t uno   dos  "), ["p", "uno", "dos"]);
        assert_eq!(s(r#"p """#), ["p", ""]);
    }

    /// Escribe `v` en `buf[at..]` en little endian.
    fn put(buf: &mut [u8], at: usize, v: &[u8]) {
        buf[at..at + v.len()].copy_from_slice(v);
    }

    #[test]
    fn reads_the_process_list_by_offsets() {
        let mut buf = vec![0u8; 0x200];
        let base = buf.as_ptr() as usize;
        let name: Vec<u8> = "codex.exe"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        put(&mut buf, 0x140, &name);
        // Proceso inactivo (pid 0): se salta.
        put(&mut buf, 0, &0x60u32.to_le_bytes());
        // Un proceso con nombre.
        let e = 0x60;
        put(&mut buf, e, &0x60u32.to_le_bytes());
        put(
            &mut buf,
            e + 0x20,
            &133_000_000_000_000_000u64.to_le_bytes(),
        );
        put(&mut buf, e + 0x38, &(name.len() as u16).to_le_bytes());
        put(&mut buf, e + 0x40, &((base + 0x140) as u64).to_le_bytes());
        put(&mut buf, e + 0x50, &1234u64.to_le_bytes());
        put(&mut buf, e + 0x58, &4u64.to_le_bytes());
        // El último, con el nombre fuera del búfer: sin nombre, pero no se cae.
        let e = 0xC0;
        put(
            &mut buf,
            e + 0x20,
            &133_000_000_000_000_001u64.to_le_bytes(),
        );
        put(&mut buf, e + 0x38, &8u16.to_le_bytes());
        put(&mut buf, e + 0x40, &(base as u64 + 0x10_000).to_le_bytes());
        put(&mut buf, e + 0x50, &99u64.to_le_bytes());
        let procs = parse_process_list(&buf, base);
        assert_eq!(procs.len(), 2);
        assert_eq!(
            procs[0],
            RawProc {
                pid: 1234,
                ppid: 4,
                name: "codex.exe".into(),
                started_ms: 1_655_526_400_000,
                proc_start: "133000000000000000".into()
            }
        );
        assert_eq!((procs[1].pid, procs[1].name.as_str()), (99, ""));
        // Un búfer corto o vacío no da nada (ni se cae).
        assert!(parse_process_list(&buf[..0x40], base).is_empty());
        assert!(parse_process_list(&[], base).is_empty());
    }

    #[test]
    fn parses_proc_stat_with_odd_names() {
        let stat = "4242 (node (pi) x) S 17 4242 4242 34816 4242 4194304 1 0 0 0 5 2 0 0 20 0 11 0 987654 0 0";
        let st = parse_stat(stat).unwrap();
        assert_eq!(
            (st.comm.as_str(), st.state, st.ppid, st.start_ticks),
            ("node (pi) x", 'S', 17, 987654)
        );
        assert_eq!(parse_stat("1 (x) Z 0"), None);
        assert_eq!(parse_stat("basura"), None);
    }

    #[test]
    fn argv_from_proc_cmdline() {
        assert_eq!(
            split_nul(b"codex\0resume\0abc\0"),
            ["codex", "resume", "abc"]
        );
        // Pi reescribe su título: queda «pi» y el resto en NUL.
        let mut pi = b"pi".to_vec();
        pi.extend([0u8; 100]);
        assert_eq!(split_nul(&pi), ["pi"]);
        assert!(split_nul(b"").is_empty());
    }

    #[test]
    fn device_numbers_as_proc_locks_writes_them() {
        // `stat -c %D` = 52 ↔ `00:52`; sda1 = 8:1; un menor grande (> 255).
        assert_eq!(dev_numbers(0x52), (0, 0x52));
        assert_eq!(dev_numbers(0x801), (8, 1));
        assert_eq!(
            dev_numbers((259 << 8) | (0x12345 & 0xff) | ((0x12345 & !0xff) << 12)),
            (259, 0x12345)
        );
    }

    #[test]
    fn finds_lock_holders_in_proc_locks() {
        let text = "\
1: FLOCK  ADVISORY  WRITE 1234 00:52:1288439 0 EOF
1: -> FLOCK  ADVISORY  WRITE 999 00:52:1288439 0 EOF
2: POSIX  ADVISORY  WRITE 77 08:01:1288439 0 EOF
3: OFDLCK ADVISORY  WRITE -1 08:01:42 0 EOF
4: FLOCK  ADVISORY  WRITE 1234 00:52:1288439 0 EOF
5: LEASE  ACTIVE    READ  55 <none>:0 0 EOF
";
        // El inodo es el mismo en dos dispositivos: solo cuenta el del archivo.
        assert_eq!(lock_holders(text, (0, 0x52, 1_288_439)), (true, vec![1234]));
        assert_eq!(lock_holders(text, (8, 1, 1_288_439)), (true, vec![77]));
        // Un lock OFD bloquea, aunque no diga de quién es.
        assert_eq!(lock_holders(text, (8, 1, 42)), (true, vec![]));
        assert_eq!(lock_holders(text, (8, 1, 43)), (false, vec![]));
        assert_eq!(lock_holders("", (0, 0x52, 1_288_439)), (false, vec![]));
    }

    /// El propio proceso de las pruebas: el sistema real, sin agentes.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn sees_its_own_process() {
        let me = std::process::id();
        let procs = list();
        let own = procs
            .iter()
            .find(|p| p.pid == me)
            .expect("el propio proceso está en la lista");
        assert_eq!(
            Some(own.proc_start.clone()),
            crate::data::live::process_started(me)
        );
        assert!(
            (crate::util::now_ms() - own.started_ms).abs() < 24 * 3_600_000,
            "{}",
            own.started_ms
        );
        // Su padre (cargo) también, y de otro proceso se leen argv y carpeta.
        let parent = procs
            .iter()
            .find(|p| p.pid == own.ppid)
            .expect("el padre está en la lista");
        assert!(parent.started_ms <= own.started_ms);
        let pd = inspect(parent).expect("detalle del padre");
        assert!(!pd.argv.is_empty() && pd.cwd.is_some());
        let d = inspect(own).expect("detalle del propio proceso");
        // El argv no se imprime: basta con que exista.
        assert!(!d.argv.is_empty());
        let key = |p: &Path| crate::paths::key(p);
        assert_eq!(
            d.cwd.as_deref().map(key),
            Some(key(&std::env::current_dir().unwrap()))
        );
        assert_eq!(
            d.exe.as_deref().map(key),
            Some(key(&std::env::current_exe().unwrap()))
        );
        assert_eq!(exe(own).as_deref().map(key), d.exe.as_deref().map(key));
        // Con otra hora de creación es otro proceso (pid reciclado).
        assert_eq!(
            inspect(&RawProc {
                proc_start: "1".into(),
                ..own.clone()
            }),
            None
        );
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn knows_who_locks_a_file() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("procs-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hilo.lock");
        let f = std::fs::File::create(&path).unwrap();
        assert_eq!(locked(&path), Some(false));
        // Como Codex: `File::try_lock` sobre el archivo entero.
        f.try_lock().unwrap();
        assert_eq!(locked(&path), Some(true));
        assert!(holders(&path).contains(&std::process::id()));
        f.unlock().unwrap();
        assert_eq!(locked(&path), Some(false));
        drop(f);
        assert_eq!(locked(&dir.join("no-existe.lock")), None);
        assert!(holders(&dir.join("no-existe.lock")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
