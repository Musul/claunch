//! Rutas del sistema y normalización de rutas.
//!
//! Windows. Regla clave: Claude Code compara el `cwd` como texto. La extensión
//! de VS Code guarda `c:\...` (unidad en minúscula) y la CLI desde Git Bash
//! `C:\...`. claunch arranca siempre con la unidad en minúscula para que
//! `/resume` vea las sesiones de ambas superficies (ver
//! docs/diagnostico-resume-mayusculas.md). Las rutas se comparan sin distinguir
//! mayúsculas, como el sistema de archivos.
//!
//! Linux. Las rutas se usan tal cual (solo sin `/` final) y se comparan
//! distinguiendo mayúsculas.

use std::path::{Path, PathBuf};

/// Separador de rutas del sistema: `\` en Windows, `/` en Linux.
pub const SEP: char = std::path::MAIN_SEPARATOR;

/// Carpeta de datos de Claude Code (`CLAUDE_CONFIG_DIR` o `~/.claude`).
pub fn claude_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    home().join(".claude")
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Configuración y sets: `%APPDATA%\claunch` (Windows, roaming) o
/// `~/.config/claunch` (Linux, `XDG_CONFIG_HOME`).
pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(home).join("claunch")
}

/// Índice, log y archivos de arranque: `%LOCALAPPDATA%\claunch` (Windows) o
/// `~/.local/share/claunch` (Linux, `XDG_DATA_HOME`). `CLAUNCH_DATA_DIR`
/// permite otra carpeta (pruebas, como `CLAUNCH_CONFIG`).
pub fn data_dir() -> PathBuf {
    match std::env::var_os("CLAUNCH_DATA_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs::data_local_dir().unwrap_or_else(home).join("claunch"),
    }
}

pub fn launch_dir() -> PathBuf {
    data_dir().join("launch")
}

/// Últimos datos de uso de cada agente (`<agente>.json`). El `usage.json` de
/// Claude sigue en `data_dir()`: lo comparten las ventanas de la 0.4.
pub fn usage_dir() -> PathBuf {
    data_dir().join("usage")
}

/// Traspasos: una subcarpeta `<token>` por traspaso y el registro `links.json`.
pub fn handoff_dir() -> PathBuf {
    data_dir().join("handoff")
}

/// Índice de los prompts del usuario para el filtro (`data::prompt_index`).
/// Aparte de `index.json`, que se reescribe entero cada 20 s.
pub fn prompt_index_path() -> PathBuf {
    data_dir().join("prompt-index.json")
}

/// Programa real detrás de un shim `.cmd` de npm, con sus argumentos previos
/// (`opencode.cmd` → `[…\opencode.exe]`; `pi.cmd` → `[node, …\dist\cli.js]`).
/// `None` si no es un shim que se sepa resolver: se lanza tal cual.
///
/// Hace falta para pasar un primer prompt: hacia un `.cmd`, Rust se niega a
/// lanzar argumentos con saltos de línea y cmd.exe corta la línea hacia los
/// 8 000 caracteres. El shim de npm no fija nada más que el programa, así que
/// lanzar este directamente es equivalente. En Linux npm crea enlaces a
/// scripts con shebang, que no tienen ese problema: siempre `None`.
#[cfg(windows)]
pub fn resolve_npm_shim(program: &Path) -> Option<Vec<String>> {
    let ext = program.extension()?.to_string_lossy().to_ascii_lowercase();
    if ext != "cmd" {
        return None;
    }
    let dir = program.parent()?;
    // Un shim de npm ocupa unos cientos de bytes: uno grande no es suyo.
    if std::fs::metadata(program).ok()?.len() > 64 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(program).ok()?;
    parse_npm_shim(&text, dir, &|p| p.is_file(), &|| {
        which("node.exe").map(|n| n.to_string_lossy().into_owned())
    })
}

#[cfg(not(windows))]
pub fn resolve_npm_shim(_program: &Path) -> Option<Vec<String>> {
    None
}

/// Lee un shim de `cmd-shim` (el que genera npm): la línea que termina en `%*`
/// lleva entre comillas el programa y sus argumentos previos, con rutas
/// relativas a la carpeta del shim (`%dp0%` o `%~dp0`). `"%_prog%"` es
/// `<carpeta>\node.exe` si existe y, si no, `node` del PATH (`which_node`).
/// Todo lo que no encaje con esa forma da `None`. `exists` y `which_node` se
/// reciben para poder probarlo en cualquier sistema.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_npm_shim(
    text: &str,
    dir: &Path,
    exists: &dyn Fn(&Path) -> bool,
    which_node: &dyn Fn() -> Option<String>,
) -> Option<Vec<String>> {
    let line = text.lines().rev().find(|l| l.trim_end().ends_with("%*"))?;
    let line = &line[..line.rfind("%*")?];
    let local = |raw: &str| -> Option<PathBuf> {
        let rest = raw
            .strip_prefix("%dp0%")
            .or_else(|| raw.strip_prefix("%~dp0"))?;
        let parts: Vec<&str> = rest.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        (!parts.is_empty() && !rest.contains('%') && !parts.contains(&".."))
            .then(|| parts.iter().fold(dir.to_path_buf(), |p, s| p.join(s)))
    };
    let node = || {
        let local = dir.join("node.exe");
        if exists(&local) {
            Some(local.to_string_lossy().into_owned())
        } else {
            which_node()
        }
    };
    let mut out = Vec::new();
    // Solo cuenta lo que va entre comillas (`title %COMSPEC%` no lo está),
    // salvo el `node` suelto de los shims antiguos (`node  "%~dp0\…\cli.js" %*`).
    for (i, part) in line.split('"').enumerate() {
        if i % 2 == 0 {
            if i == 0
                && part
                    .split_whitespace()
                    .last()
                    .is_some_and(|w| w.eq_ignore_ascii_case("node"))
            {
                out.push(node()?);
            }
            continue;
        }
        let quoted = part;
        if quoted == "%_prog%" {
            out.push(node()?);
        } else {
            let p = local(quoted)?;
            if !exists(&p) {
                return None;
            }
            out.push(p.to_string_lossy().into_owned());
        }
    }
    // Otro `.cmd` detrás no arregla nada: mejor lanzar el original.
    let batch = |s: &String| {
        Path::new(s)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    };
    (!out.is_empty() && !batch(&out[0])).then_some(out)
}

/// Expande `~` y variables `%VAR%` simples.
pub fn expand(raw: &str) -> PathBuf {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s.strip_prefix('~') {
        s = format!("{}{}", home().display(), rest);
    }
    while let Some(start) = s.find('%') {
        let Some(len) = s[start + 1..].find('%') else {
            break;
        };
        let name = &s[start + 1..start + 1 + len];
        let value = std::env::var(name).unwrap_or_default();
        s.replace_range(start..start + len + 2, &value);
    }
    PathBuf::from(s)
}

/// Normaliza a la forma con la que claunch arranca Claude:
/// separadores `\`, sin prefijo `\\?\`, sin `\` final y unidad en minúscula.
#[cfg(windows)]
pub fn normalize(path: &Path) -> PathBuf {
    let mut s = path.to_string_lossy().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    // Rutas MSYS (/c/Users/...) a Windows.
    let b = s.as_bytes();
    if b.len() >= 3 && b[0] == b'\\' && b[1].is_ascii_alphabetic() && b[2] == b'\\' {
        s = format!("{}:{}", &s[1..2], &s[2..]);
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = (b[0] as char).to_ascii_lowercase();
        s.replace_range(0..1, &drive.to_string());
    }
    PathBuf::from(s)
}

/// Normaliza a la forma con la que claunch arranca Claude: sin `/` final.
#[cfg(not(windows))]
pub fn normalize(path: &Path) -> PathBuf {
    let mut s = path.to_string_lossy().into_owned();
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    PathBuf::from(s)
}

/// La ruta como la da Windows: igual que [`normalize`] pero con la unidad en
/// mayúscula (`C:\Users\x`). Es la grafía con la que arrancan los harness que
/// no son Claude. En Linux equivale a `normalize`.
pub fn natural(path: &Path) -> PathBuf {
    let p = normalize(path);
    if cfg!(windows) {
        let s = p.to_string_lossy();
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_lowercase() {
            return PathBuf::from(format!(
                "{}{}",
                (b[0] as char).to_ascii_uppercase(),
                &s[1..]
            ));
        }
    }
    p
}

/// Clave para comparar rutas como lo hace el sistema de archivos: sin
/// distinguir mayúsculas en Windows, distinguiéndolas en Linux.
pub fn key(path: &Path) -> String {
    let s = normalize(path).to_string_lossy().into_owned();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

/// `true` si la clave `k` es `root` o una ruta dentro de `root` (ambas de [`key`]).
pub fn key_within(k: &str, root: &str) -> bool {
    match k.strip_prefix(root) {
        Some("") => true,
        Some(rest) => rest.starts_with(SEP) || root.ends_with(SEP),
        None => false,
    }
}

/// `c:\Users\x` → `/c/Users/x` (para scripts de Git Bash).
#[cfg(windows)]
pub fn to_msys(path: &Path) -> String {
    let s = normalize(path).to_string_lossy().replace('\\', "/");
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        format!("/{}{}", (b[0] as char).to_ascii_lowercase(), &s[2..])
    } else {
        s
    }
}

/// Ruta corta para mostrar: `~\Desktop\Github` (Windows) o `~/projects/app` (Linux).
pub fn display(path: &Path) -> String {
    let p = normalize(path);
    let h = normalize(&home());
    let ps = p.to_string_lossy();
    let hs = h.to_string_lossy();
    let same = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    if ps.len() >= hs.len() && ps.is_char_boundary(hs.len()) && same(&ps[..hs.len()], &hs) {
        let rest = &ps[hs.len()..];
        if rest.is_empty() || rest.starts_with(SEP) {
            return format!("~{rest}");
        }
    }
    ps.into_owned()
}

/// Busca un ejecutable en el PATH. Las entradas vacías o relativas no
/// cuentan: la ruta que salga se usa después desde otra carpeta.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| which_in(&dir, name))
}

/// Ejecutable de claunch que puede volver a invocarse desde procesos hijos.
/// Al actualizar un binario mientras claunch sigue abierto, Linux deja
/// `/proc/self/exe` apuntando a `... (deleted)`. En ese caso usamos la versión
/// instalada que resuelve el `PATH`, para que las nuevas sesiones no hereden
/// una ruta que ya no existe.
pub fn claunch_executable() -> anyhow::Result<PathBuf> {
    if let Ok(path) = std::env::current_exe()
        && path.is_file()
        && !path.to_string_lossy().ends_with(" (deleted)")
    {
        return Ok(path);
    }
    which("claunch")
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "el ejecutable activo fue reemplazado y no se encontró otro `claunch` en PATH"
            )
        })
}

/// El ejecutable `name` de una carpeta, si está (prueba .exe, .cmd y .bat).
#[cfg(windows)]
pub fn which_in(dir: &Path, name: &str) -> Option<PathBuf> {
    if Path::new(name).extension().is_some() {
        return Some(dir.join(name)).filter(|c| c.is_file());
    }
    ["exe", "cmd", "bat"]
        .into_iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|c| c.is_file())
}

/// El ejecutable `name` de una carpeta, si está (archivo con permiso de ejecución).
#[cfg(not(windows))]
pub fn which_in(dir: &Path, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    Some(dir.join(name)).filter(|c| {
        std::fs::metadata(c).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Ubicación de Git Bash (`bin\bash.exe`, que prepara el entorno MSYS).
#[cfg(windows)]
pub fn find_git_bash(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(c) = configured.filter(|c| !c.trim().is_empty()) {
        let p = expand(c);
        return p.is_file().then_some(p);
    }
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Git\bin\bash.exe"),
    ];
    if let Some(local) = dirs::data_local_dir() {
        candidates.push(local.join(r"Programs\Git\bin\bash.exe"));
    }
    // git.exe en Git\cmd\ → Git\bin\bash.exe
    if let Some(git) = which("git.exe")
        && let Some(root) = git.parent().and_then(Path::parent)
    {
        candidates.insert(0, root.join(r"bin\bash.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// `wt.exe` (alias de ejecución de la app de Windows Terminal).
#[cfg(windows)]
pub fn find_wt() -> Option<PathBuf> {
    if let Some(local) = dirs::data_local_dir() {
        let alias = local.join(r"Microsoft\WindowsApps\wt.exe");
        // El alias es un reparse point: exists() puede fallar, symlink_metadata no.
        if std::fs::symlink_metadata(&alias).is_ok() {
            return Some(alias);
        }
    }
    which("wt.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn normalize_lowercases_drive_and_trims() {
        assert_eq!(
            normalize(Path::new(r"C:\Users\X\repo\")),
            PathBuf::from(r"c:\Users\X\repo")
        );
        assert_eq!(
            normalize(Path::new("C:/Users/X")),
            PathBuf::from(r"c:\Users\X")
        );
        assert_eq!(normalize(Path::new(r"\\?\C:\a")), PathBuf::from(r"c:\a"));
        assert_eq!(
            normalize(Path::new("/c/Users/X")),
            PathBuf::from(r"c:\Users\X")
        );
        assert_eq!(normalize(Path::new(r"C:\")), PathBuf::from(r"c:\"));
    }

    #[cfg(windows)]
    #[test]
    fn natural_uppercases_drive() {
        assert_eq!(
            natural(Path::new(r"c:\Users\X\repo\")),
            PathBuf::from(r"C:\Users\X\repo")
        );
        assert_eq!(
            natural(Path::new("c:/Users/X")),
            PathBuf::from(r"C:\Users\X")
        );
        assert_eq!(
            natural(Path::new("C:/Users/X/")),
            PathBuf::from(r"C:\Users\X")
        );
        assert_eq!(natural(Path::new(r"c:\")), PathBuf::from(r"C:\"));
        assert_eq!(
            natural(Path::new(r"\\servidor\recurso")),
            PathBuf::from(r"\\servidor\recurso")
        );
        // Misma carpeta para el sistema de archivos, se escriba como se escriba.
        assert_eq!(
            key(&natural(Path::new(r"c:\r\app"))),
            key(Path::new("C:/r/app/"))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn natural_keeps_unix_paths() {
        assert_eq!(
            natural(Path::new("/home/ana/Repo/")),
            PathBuf::from("/home/ana/Repo")
        );
        assert_eq!(natural(Path::new("/")), PathBuf::from("/"));
    }

    #[cfg(windows)]
    #[test]
    fn key_ignores_case() {
        assert_eq!(
            key(Path::new(r"C:\Users\X")),
            key(Path::new(r"c:\users\x\"))
        );
        assert!(key_within(
            &key(Path::new(r"C:\R\App\sub")),
            &key(Path::new(r"c:\r\app"))
        ));
        assert!(!key_within(
            &key(Path::new(r"c:\r\app2")),
            &key(Path::new(r"c:\r\app"))
        ));
        assert!(key_within(
            &key(Path::new(r"c:\r")),
            &key(Path::new(r"c:\"))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn msys_form() {
        assert_eq!(to_msys(Path::new(r"C:\Users\X Y\r")), "/c/Users/X Y/r");
    }

    #[cfg(not(windows))]
    #[test]
    fn normalize_keeps_unix_paths() {
        assert_eq!(
            normalize(Path::new("/home/ana/repo/")),
            PathBuf::from("/home/ana/repo")
        );
        assert_eq!(
            normalize(Path::new("/home/ana/Repo")),
            PathBuf::from("/home/ana/Repo")
        );
        assert_eq!(normalize(Path::new("/")), PathBuf::from("/"));
    }

    #[cfg(not(windows))]
    #[test]
    fn key_is_case_sensitive() {
        assert_ne!(
            key(Path::new("/home/ana/Repo")),
            key(Path::new("/home/ana/repo"))
        );
        assert_eq!(
            key(Path::new("/home/ana/repo/")),
            key(Path::new("/home/ana/repo"))
        );
        assert!(key_within("/home/ana/repo/sub", "/home/ana/repo"));
        assert!(key_within("/home/ana/repo", "/home/ana/repo"));
        assert!(!key_within("/home/ana/repo2", "/home/ana/repo"));
        assert!(key_within("/home", "/"));
    }

    #[test]
    fn display_shortens_home() {
        let inside = home().join("proyectos").join("app");
        assert_eq!(display(&inside), format!("~{SEP}proyectos{SEP}app"));
        assert_eq!(display(&home()), "~");
    }

    /// Shims inventados con la forma de los que genera npm (`cmd-shim`).
    const SHIM_EXE: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@demo\\cli\\bin\\demo.exe\"   %*\r\n";
    const SHIM_JS: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@demo\\agente\\dist\\cli.js\" %*\r\n";
    const SHIM_OLD: &str = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\node_modules\\demo\\cli.js\" %*\r\n) ELSE (\r\n  @SETLOCAL\r\n  node  \"%~dp0\\node_modules\\demo\\cli.js\" %*\r\n)\r\n";

    #[test]
    fn npm_shims_are_resolved_to_their_program() {
        let tmp = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("shims-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let exe = tmp
            .join("node_modules")
            .join("@demo")
            .join("cli")
            .join("bin")
            .join("demo.exe");
        let js = tmp
            .join("node_modules")
            .join("@demo")
            .join("agente")
            .join("dist")
            .join("cli.js");
        let old = tmp.join("node_modules").join("demo").join("cli.js");
        for f in [&exe, &js, &old] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "").unwrap();
        }
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let node = || Some("C:\\node\\node.exe".to_string());
        let exists = |p: &Path| p.is_file();
        assert_eq!(
            parse_npm_shim(SHIM_EXE, &tmp, &exists, &node),
            Some(vec![s(&exe)])
        );
        // Sin node.exe junto al shim: el del PATH.
        assert_eq!(
            parse_npm_shim(SHIM_JS, &tmp, &exists, &node),
            Some(vec!["C:\\node\\node.exe".to_string(), s(&js)])
        );
        assert_eq!(
            parse_npm_shim(SHIM_OLD, &tmp, &exists, &node),
            Some(vec!["C:\\node\\node.exe".to_string(), s(&old)])
        );
        // Con node.exe junto al shim, ese.
        std::fs::write(tmp.join("node.exe"), "").unwrap();
        assert_eq!(
            parse_npm_shim(SHIM_JS, &tmp, &exists, &node).unwrap()[0],
            s(&tmp.join("node.exe"))
        );
        // Sin node en ningún sitio, o con el programa borrado, o con otra forma: tal cual.
        std::fs::remove_file(tmp.join("node.exe")).unwrap();
        assert_eq!(parse_npm_shim(SHIM_JS, &tmp, &exists, &|| None), None);
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(parse_npm_shim(SHIM_EXE, &tmp, &exists, &node), None);
        assert_eq!(
            parse_npm_shim("@echo off\r\nnpx demo %*\r\n", &tmp, &exists, &node),
            None
        );
        assert_eq!(
            parse_npm_shim("\"%dp0%\\otro.cmd\" %*", &tmp, &|_: &Path| true, &node),
            None
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(not(windows))]
    #[test]
    fn npm_shims_only_exist_on_windows() {
        assert_eq!(resolve_npm_shim(Path::new("/usr/bin/opencode.cmd")), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn which_needs_exec_bit() {
        assert!(which("sh").is_some());
        assert!(which("claunch-no-existe-xyz").is_none());
    }
}
