//! `claunch setup`: instala el ejecutable en `~/.local/bin`. En Windows añade
//! además perfiles a Windows Terminal mediante un fragmento JSON y, en
//! instalaciones de la 0.4, renombra en su settings.json el perfil «Claude ·
//! Git Bash» (con copia de seguridad, tocando solo ese nombre);
//! `claunch setup --uninstall` borra el fragmento.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;

use crate::paths;

/// GUIDs fijos para que reinstalar actualice los mismos perfiles.
#[cfg_attr(not(windows), allow(dead_code))]
pub const GIT_BASH_PROFILE: &str = "{3c7d5a1e-8f42-4b6c-9d13-0a5e7c2b9f41}";
#[cfg_attr(not(windows), allow(dead_code))]
const LAUNCHER_PROFILE: &str = "{9b2e4f6a-1c3d-4e5f-8a7b-6c5d4e3f2a10}";
/// Nombre del perfil de Git Bash. Hasta la 0.4 era «Claude · Git Bash».
#[cfg_attr(not(windows), allow(dead_code))]
const GIT_BASH_NAME: &str = "claunch · Git Bash";
#[cfg_attr(not(windows), allow(dead_code))]
const SCHEME: &str = "claunch";
/// Esquema de la 0.4: se sigue definiendo, igual que «claunch», para quien lo
/// nombre a mano en su settings.json (si desapareciera, WT avisaría de un
/// esquema desconocido).
#[cfg_attr(not(windows), allow(dead_code))]
const LEGACY_SCHEME: &str = "Claude Warm";

const EXE: &str = if cfg!(windows) {
    "claunch.exe"
} else {
    "claunch"
};

#[cfg(windows)]
fn fragment_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(paths::home)
        .join(r"Microsoft\Windows Terminal\Fragments\claunch")
}

fn install_dir() -> PathBuf {
    paths::home().join(".local").join("bin")
}

pub fn main(args: &[String]) -> ExitCode {
    let result = if args.iter().any(|a| a == "--uninstall") {
        uninstall()
    } else {
        install()
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch setup: {e:#}");
            ExitCode::from(1)
        }
    }
}

#[cfg(windows)]
fn uninstall() -> anyhow::Result<()> {
    let dir = fragment_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("no se pudo borrar {}", dir.display()))?;
        println!("✓ fragmento de Windows Terminal borrado: {}", dir.display());
    } else {
        println!("· no había fragmento en {}", dir.display());
    }
    println!(
        "  El ejecutable en {} se conserva; bórralo a mano si quieres.",
        install_dir().display()
    );
    Ok(())
}

#[cfg(not(windows))]
fn uninstall() -> anyhow::Result<()> {
    println!("· en Linux claunch no crea perfiles: no hay nada más que borrar.");
    println!(
        "  El ejecutable {} se conserva; bórralo a mano si quieres.",
        install_dir().join(EXE).display()
    );
    Ok(())
}

fn install() -> anyhow::Result<()> {
    let dst = install_binary()?;
    crate::integrations::install_for(&dst).context(
        "ejecutable instalado, pero no se pudo completar la integración con los arneses",
    )?;
    #[cfg(windows)]
    wt_profiles(&dst)?;
    #[cfg(not(windows))]
    {
        let _ = dst;
        println!("\nListo: escribe «claunch» en cualquier terminal.");
    }
    Ok(())
}

/// Copia el ejecutable actual a `~/.local/bin` (si no se ejecuta ya desde ahí).
fn install_binary() -> anyhow::Result<PathBuf> {
    let src = paths::claunch_executable()
        .context("no se pudo resolver un ejecutable vigente de claunch")?;
    let dir = install_dir();
    let dst = dir.join(EXE);
    std::fs::create_dir_all(&dir)?;
    if paths::key(&src) != paths::key(&dst) {
        replace_binary(&src, &dst)?;
        let a = std::fs::metadata(&src)?.len();
        let b = std::fs::metadata(&dst)?.len();
        anyhow::ensure!(a == b, "la copia no coincide en tamaño ({a} vs {b} bytes)");
        println!("✓ instalado {} ({} KB)", dst.display(), b / 1024);
    } else {
        println!("· ya se ejecuta desde {}", dst.display());
    }
    if paths::which(EXE).is_none_or(|p| paths::key(&p) != paths::key(&dst)) {
        println!("  ⚠ {} no está primero en el PATH", dir.display());
        #[cfg(not(windows))]
        println!("    Añade a tu ~/.bashrc o ~/.zshrc:  export PATH=\"$HOME/.local/bin:$PATH\"");
    }
    Ok(dst)
}

/// Un .exe en uso no se puede sobrescribir, pero sí renombrar.
#[cfg(windows)]
fn replace_binary(src: &std::path::Path, dst: &std::path::Path) -> anyhow::Result<()> {
    if dst.exists() {
        let old = dst.with_extension("old.exe");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(dst, &old)
            .with_context(|| format!("no se pudo apartar {}", dst.display()))?;
    }
    std::fs::copy(src, dst).with_context(|| format!("no se pudo copiar a {}", dst.display()))?;
    Ok(())
}

/// Copia a un temporal y lo renombra encima: un binario en ejecución no se
/// puede sobrescribir («Text file busy»), pero sí reemplazar.
#[cfg(not(windows))]
fn replace_binary(src: &std::path::Path, dst: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = dst.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::copy(src, &tmp).with_context(|| format!("no se pudo copiar a {}", tmp.display()))?;
    let result = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .and_then(|()| std::fs::rename(&tmp, dst))
        .with_context(|| format!("no se pudo instalar {}", dst.display()));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Fragmento de Windows Terminal: perfiles «claunch · Git Bash» (con el que se
/// abren todas las sesiones) y «claunch» (la propia TUI), y el esquema neutro.
/// Los 16 colores ANSI siguen siendo distinguibles: los usan los agentes para
/// pintar su interfaz dentro de cada pestaña; lo neutro es fondo, texto,
/// cursor y selección.
#[cfg_attr(not(windows), allow(dead_code))]
fn fragment(bash: &Path, git_icon: Option<&Path>, exe: &Path) -> serde_json::Value {
    use serde_json::json;
    let mut git_profile = json!({
        "guid": GIT_BASH_PROFILE,
        "name": GIT_BASH_NAME,
        "commandline": format!("\"{}\" --login -i", bash.display()),
        "startingDirectory": "%USERPROFILE%",
        "colorScheme": SCHEME,
    });
    if let Some(icon) = git_icon {
        git_profile["icon"] = json!(icon.to_string_lossy());
    }
    let scheme = |name: &str| {
        json!({
            "name": name,
            "background": "#141414", "foreground": "#EEEAE0", "cursorColor": "#F2EEE4", "selectionBackground": "#303030",
            "black": "#141414", "red": "#E8655A", "green": "#93C480", "yellow": "#E8B94F",
            "blue": "#7AAAE0", "purple": "#B997E0", "cyan": "#7FC4C0", "white": "#EEEAE0",
            "brightBlack": "#6A6A6A", "brightRed": "#F08A80", "brightGreen": "#ABD69A", "brightYellow": "#F2CE7A",
            "brightBlue": "#9CC2EC", "brightPurple": "#CDB3EC", "brightCyan": "#A0D8D4", "brightWhite": "#FFFFFF"
        })
    };
    json!({
        "profiles": [
            git_profile,
            {
                "guid": LAUNCHER_PROFILE,
                "name": "claunch",
                "commandline": format!("\"{}\"", exe.display()),
                "icon": "❯",
                "startingDirectory": "%USERPROFILE%",
                "colorScheme": SCHEME,
                "tabColor": "#F2EEE4",
            }
        ],
        "schemes": [scheme(SCHEME), scheme(LEGACY_SCHEME)]
    })
}

/// Perfiles «claunch» y «claunch · Git Bash» de Windows Terminal.
#[cfg(windows)]
fn wt_profiles(dst: &std::path::Path) -> anyhow::Result<()> {
    use crate::config::Config;

    let bash = paths::find_git_bash(None).context("no encuentro Git Bash")?;
    let git_root = bash
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or_default();
    let icon = git_root.join(r"mingw64\share\git\git-for-windows.ico");
    let fragment = fragment(&bash, icon.is_file().then_some(icon.as_path()), dst);
    let path = fragment_dir().join("claunch.json");
    crate::util::write_atomic(&path, serde_json::to_string_pretty(&fragment)?.as_bytes())?;
    println!("✓ perfiles de Windows Terminal: {}", path.display());
    rename_old_profile();

    // Que las pestañas hereden icono y colores del perfil nuevo.
    let (mut cfg, err) = Config::load();
    match err {
        Some(e) => println!("  ⚠ no toco config.toml: {e}"),
        None if wt_profile_wants_guid(&cfg.general.wt_profile) => {
            let old = std::mem::replace(&mut cfg.general.wt_profile, GIT_BASH_PROFILE.into());
            cfg.save()?;
            if old.is_empty() {
                println!("✓ config.toml: general.wt_profile = perfil «{GIT_BASH_NAME}»");
            } else {
                println!(
                    "✓ config.toml: general.wt_profile pasa del nombre «{old}» al GUID del perfil «{GIT_BASH_NAME}»"
                );
            }
        }
        None => println!("· config.toml ya usa el perfil {}", cfg.general.wt_profile),
    }
    println!("\nReinicia Windows Terminal para ver los perfiles «claunch» y «{GIT_BASH_NAME}».");
    Ok(())
}

/// WT copió el nombre del perfil a su settings.json al verlo por primera vez,
/// y ese valor gana al del fragmento: en instalaciones de la 0.4 hay que
/// cambiarlo allí. Paquete estable, Preview e instalación sin paquete.
#[cfg(windows)]
fn rename_old_profile() {
    let Some(local) = dirs::data_local_dir() else {
        return;
    };
    let candidates = [
        local.join(r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json"),
        local.join(
            r"Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json",
        ),
        local.join(r"Microsoft\Windows Terminal\settings.json"),
    ];
    for path in candidates {
        match rename_wt_settings(&path) {
            Ok(Some(done)) => {
                println!(
                    "✓ Windows Terminal: perfil «Claude · Git Bash» renombrado a «{GIT_BASH_NAME}» (respaldo: {})",
                    done.backup.display()
                );
                // `wt -p` y WT buscan por nombre o por GUID: lo que nombraba el perfil viejo ya no lo encuentra.
                if done.stale_refs > 0 {
                    println!(
                        "  ⚠ {} sigue nombrando «Claude · Git Bash» en defaultProfile o en acciones ({}): cámbialo a mano por «{GIT_BASH_NAME}» o por {GIT_BASH_PROFILE}",
                        path.display(),
                        done.stale_refs
                    );
                }
            }
            Ok(None) => {}
            // Con el archivo en uso u otro fallo no se reintenta: el perfil sigue funcionando con su nombre viejo.
            Err(e) => println!(
                "  ⚠ Windows Terminal: no se pudo renombrar el perfil en {}: {e:#}",
                path.display()
            ),
        }
    }
}

/// `general.wt_profile` vacío o con el nombre de la 0.4 escrito a mano: tras el
/// renombrado ese nombre ya no encuentra el perfil, el GUID sí.
#[cfg_attr(not(windows), allow(dead_code))]
fn wt_profile_wants_guid(current: &str) -> bool {
    let current = current.trim();
    current.is_empty()
        || OLD_NAME_LITERALS
            .iter()
            .any(|l| l.trim_matches('"') == current)
}

/// Perfil renombrado en un settings.json.
#[cfg_attr(not(windows), allow(dead_code))]
struct Renamed {
    backup: PathBuf,
    /// Referencias por nombre al perfil viejo (`defaultProfile`, acciones) que quedan sin cambiar.
    stale_refs: usize,
}

/// Renombra el perfil en un settings.json de WT. `Ok(Some(_))` si lo cambió;
/// `Ok(None)` si no existe o no hay nada que cambiar; error si no se pudo, y
/// también si nombra el perfil viejo en un formato que no se reconoce (WT
/// admite cosas que el escáner no): así se avisa de que hay que hacerlo a mano.
#[cfg_attr(not(windows), allow(dead_code))]
fn rename_wt_settings(path: &Path) -> anyhow::Result<Option<Renamed>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("no se pudo leer {}", path.display())),
    };
    // Si es un enlace (hay quien lo tiene en sus dotfiles), escribir sobre él lo
    // cambiaría por un archivo normal: se trabaja con el archivo real.
    let real = if meta.file_type().is_symlink() {
        strip_verbatim(std::fs::canonicalize(path)?)
    } else {
        path.to_path_buf()
    };
    let bytes = std::fs::read(&real)?;
    let (renamed, stale_refs) = match std::str::from_utf8(&bytes)
        .map_or(Rename::Unknown, rename_wt_profile)
    {
        Rename::Done(text, refs) => (text, refs),
        Rename::Nothing => return Ok(None),
        Rename::Unknown if !mentions_old_profile(&String::from_utf8_lossy(&bytes)) => {
            return Ok(None);
        }
        Rename::Unknown => anyhow::bail!(
            "no reconozco su formato; cambia a mano el nombre «Claude · Git Bash» por «{GIT_BASH_NAME}»"
        ),
    };
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".into());
    let date = jiff::Zoned::now().strftime("%Y%m%d").to_string();
    let mut backup = real.with_file_name(format!("{name}.bak-claunch-perfil-{date}"));
    if backup.exists() {
        let time = jiff::Zoned::now().strftime("%H%M%S").to_string();
        backup = real.with_file_name(format!("{name}.bak-claunch-perfil-{date}-{time}"));
    }
    std::fs::copy(&real, &backup)
        .with_context(|| format!("no se pudo respaldar en {}", backup.display()))?;
    crate::util::write_atomic(&real, renamed.as_bytes())?;
    Ok(Some(Renamed { backup, stale_refs }))
}

/// Si un texto que no se entiende parece tener el perfil de la 0.4: su GUID y
/// el nombre viejo en cualquier sitio. Sin eso no hay nada que avisar.
#[cfg_attr(not(windows), allow(dead_code))]
fn mentions_old_profile(text: &str) -> bool {
    text.to_ascii_lowercase()
        .contains(&GIT_BASH_PROFILE.to_ascii_lowercase())
        && OLD_NAME_LITERALS
            .iter()
            .any(|l| text.contains(l.trim_matches('"')))
}

/// `canonicalize` devuelve en Windows rutas `\\?\C:\…`: se dejan como las
/// escribe el usuario (salvo las UNC, que necesitan el prefijo).
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

/// El nombre de la 0.4 tal como puede estar escrito: WT guarda el punto medio
/// escapado (`\u00b7`), pero quien edita a mano lo escribe tal cual.
const OLD_NAME_LITERALS: [&str; 3] = [
    "\"Claude · Git Bash\"",
    "\"Claude \\u00b7 Git Bash\"",
    "\"Claude \\u00B7 Git Bash\"",
];

/// Qué hay que hacer con el texto de un settings.json.
#[derive(Debug, PartialEq, Eq)]
enum Rename {
    /// El texto con el nombre cambiado y cuántas referencias por nombre al perfil
    /// viejo (`defaultProfile`, `"profile"` de acciones) quedan sin cambiar.
    Done(String, usize),
    /// Se entiende y no hay nada que cambiar: ya renombrado, otro nombre o sin el perfil.
    Nothing,
    /// No se entiende: no se toca (mejor no tocar lo que no se reconoce).
    Unknown,
}

/// Cambia «Claude · Git Bash» por «claunch · Git Bash» en el `name` del objeto
/// que tiene el GUID del perfil de Git Bash. Es JSON con comentarios: no se
/// reserializa, se sustituye solo ese literal y el resto de los bytes (BOM,
/// CRLF, comentarios, comas finales) queda igual. Las referencias por nombre
/// se cuentan pero no se tocan (dec §1: solo ese `name`).
#[cfg_attr(not(windows), allow(dead_code))]
fn rename_wt_profile(text: &str) -> Rename {
    let mut p = Jsonc {
        s: text.as_bytes(),
        i: 0,
        hits: Vec::new(),
        refs: 0,
    };
    if text.starts_with('\u{feff}') {
        p.i = '\u{feff}'.len_utf8();
    }
    let parsed = p.ws().and_then(|()| p.value()).and_then(|()| p.ws());
    if parsed.is_none() || p.i != p.s.len() {
        return Rename::Unknown;
    }
    if p.hits.is_empty() {
        return Rename::Nothing;
    }
    let mut out = text.to_string();
    for (a, b) in p.hits.into_iter().rev() {
        // Se conserva la forma del literal (escapado o no): solo cambia la primera palabra.
        let rest = &text[a + "\"Claude".len()..b];
        out.replace_range(a..b, &format!("\"claunch{rest}"));
    }
    Rename::Done(out, p.refs)
}

/// Analizador mínimo de JSON con comentarios que solo anota dónde están los
/// literales a cambiar.
struct Jsonc<'a> {
    s: &'a [u8],
    i: usize,
    /// Tramos (con comillas) de los `name` a renombrar.
    hits: Vec<(usize, usize)>,
    /// `defaultProfile` o `profile` con el nombre viejo.
    refs: usize,
}

impl Jsonc<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    /// Espacios y comentarios `//` y `/* */`.
    fn ws(&mut self) -> Option<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.i += 1,
                Some(b'/') => match self.s.get(self.i + 1) {
                    Some(b'/') => {
                        while self.peek().is_some_and(|c| c != b'\n') {
                            self.i += 1;
                        }
                    }
                    Some(b'*') => {
                        let end = self.s[self.i + 2..].windows(2).position(|w| w == b"*/")?;
                        self.i += 2 + end + 2;
                    }
                    _ => return None,
                },
                _ => return Some(()),
            }
        }
    }

    /// Cadena que empieza en `self.i`; devuelve su tramo con las comillas.
    fn string(&mut self) -> Option<(usize, usize)> {
        if self.peek()? != b'"' {
            return None;
        }
        let start = self.i;
        self.i += 1;
        loop {
            match self.peek()? {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    return Some((start, self.i));
                }
                b'\n' => return None,
                _ => self.i += 1,
            }
        }
    }

    fn value(&mut self) -> Option<()> {
        match self.peek()? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(|_| ()),
            // Número, true, false o null: hasta el siguiente separador.
            _ => {
                let start = self.i;
                while self.peek().is_some_and(|c| {
                    !matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
                }) {
                    self.i += 1;
                }
                (self.i > start).then_some(())
            }
        }
    }

    fn array(&mut self) -> Option<()> {
        self.i += 1;
        loop {
            self.ws()?;
            if self.peek()? == b']' {
                self.i += 1;
                return Some(());
            }
            self.value()?;
            self.ws()?;
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self) -> Option<()> {
        self.i += 1;
        let s = self.s;
        let (mut ours, mut names) = (false, Vec::new());
        loop {
            self.ws()?;
            if self.peek()? == b'}' {
                self.i += 1;
                break;
            }
            let (ka, kb) = self.string()?;
            self.ws()?;
            if self.peek()? != b':' {
                return None;
            }
            self.i += 1;
            self.ws()?;
            let start = self.i;
            self.value()?;
            let (va, vb) = (start, self.i);
            // Solo las claves de este objeto: las de objetos anidados se miran en su propia llamada.
            match &s[ka + 1..kb - 1] {
                b"guid" => {
                    ours |= vb - va >= 2
                        && s[va] == b'"'
                        && s[va + 1..vb - 1].eq_ignore_ascii_case(GIT_BASH_PROFILE.as_bytes())
                }
                b"name" => names.push((va, vb)),
                b"defaultProfile" | b"profile" if is_old_name(&s[va..vb]) => self.refs += 1,
                _ => {}
            }
            self.ws()?;
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    break;
                }
                _ => return None,
            }
        }
        if ours {
            self.hits
                .extend(names.into_iter().filter(|&(a, b)| is_old_name(&s[a..b])));
        }
        Some(())
    }
}

/// Un valor JSON (con comillas) que es el nombre de la 0.4.
fn is_old_name(value: &[u8]) -> bool {
    OLD_NAME_LITERALS.iter().any(|l| l.as_bytes() == value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: &str = "{3c7d5a1e-8f42-4b6c-9d13-0a5e7c2b9f41}";

    /// settings.json inventado con lo que se encuentra en la práctica: BOM,
    /// CRLF, comentarios, comas finales y el punto medio escapado.
    fn settings(name: &str) -> String {
        format!(
            "\u{feff}// Ajustes de Windows Terminal\r\n{{\r\n    \"$schema\": \"https://aka.ms/terminal-profiles-schema\",\r\n    \
             \"defaultProfile\": \"{{61c54bbd-c2c6-5271-a7cd-47d7fbbfdb42}}\",\r\n    \"profiles\": {{\r\n        \
             \"defaults\": {{ \"colorScheme\": \"Campbell\", }},\r\n        \"list\": [\r\n            {{\r\n                \
             \"guid\": \"{OURS}\", /* el de claunch */\r\n                \"hidden\": false,\r\n                \
             \"name\": {name},\r\n                \"font\": {{ \"name\": \"Cascadia Mono\", \"size\": 11 }},\r\n                \
             \"source\": \"claunch\",\r\n            }},\r\n            {{\r\n                \
             \"guid\": \"{{0caa0dad-35be-5f56-a8ff-afceeeaa6101}}\",\r\n                \"name\": \"Claude · Git Bash\" // otro perfil, mismo nombre\r\n            }}\r\n        ]\r\n    }},\r\n}}\r\n"
        )
    }

    #[test]
    fn renames_only_our_profile_and_keeps_every_other_byte() {
        for (old, new) in [
            (
                "\"Claude \\u00b7 Git Bash\"",
                "\"claunch \\u00b7 Git Bash\"",
            ),
            ("\"Claude · Git Bash\"", "\"claunch · Git Bash\""),
        ] {
            let before = settings(old);
            let Rename::Done(after, 0) = rename_wt_profile(&before) else {
                panic!("debe renombrar")
            };
            assert_eq!(after, settings(new));
            // El otro perfil con el mismo nombre no se toca.
            assert!(after.contains("\"name\": \"Claude · Git Bash\" // otro perfil"));
            assert!(after.starts_with('\u{feff}') && after.contains("\r\n"));
            // Ya renombrado: nada que hacer.
            assert_eq!(rename_wt_profile(&after), Rename::Nothing);
        }
    }

    #[test]
    fn leaves_alone_what_is_not_ours_or_not_understood() {
        // Otro nombre puesto por el usuario: se respeta.
        assert_eq!(
            rename_wt_profile(&settings("\"Mi Git Bash\"")),
            Rename::Nothing
        );
        // Sin el GUID (solo en un comentario) no hay nada que renombrar.
        let commented = format!(
            "{{ \"profiles\": [ {{ // \"guid\": \"{OURS}\"\n \"name\": \"Claude · Git Bash\" }} ] }}"
        );
        assert_eq!(rename_wt_profile(&commented), Rename::Nothing);
        let block = format!(
            "{{ \"list\": [ {{ /* \"guid\": \"{OURS}\", */ \"name\": \"Claude · Git Bash\" }} ] }}"
        );
        assert_eq!(rename_wt_profile(&block), Rename::Nothing);
        // El GUID en un objeto anidado no cuenta para el nombre del de fuera.
        let nested =
            format!("{{ \"name\": \"Claude · Git Bash\", \"x\": {{ \"guid\": \"{OURS}\" }} }}");
        assert_eq!(rename_wt_profile(&nested), Rename::Nothing);
        // Texto roto o cortado: no se toca, pero se distingue de «nada que cambiar».
        let broken = settings("\"Claude · Git Bash\"");
        assert_eq!(
            rename_wt_profile(&broken[..broken.len() - 6]),
            Rename::Unknown
        );
        assert_eq!(
            rename_wt_profile(&format!("{broken} basura")),
            Rename::Unknown
        );
        assert_eq!(
            rename_wt_profile(&format!("{broken}/* fin")),
            Rename::Unknown
        );
        assert_eq!(rename_wt_profile(""), Rename::Unknown);
        // El GUID se compara sin distinguir mayúsculas.
        let upper = format!(
            "{{\"guid\":\"{}\",\"name\":\"Claude · Git Bash\"}}",
            OURS.to_uppercase()
        );
        let expected = format!(
            "{{\"guid\":\"{}\",\"name\":\"claunch · Git Bash\"}}",
            OURS.to_uppercase()
        );
        assert_eq!(rename_wt_profile(&upper), Rename::Done(expected, 0));
    }

    #[test]
    fn references_by_the_old_name_are_counted_but_not_touched() {
        let before = format!(
            "{{ \"defaultProfile\": \"Claude · Git Bash\", \"profiles\": [ {{ \"guid\": \"{OURS}\", \"name\": \"Claude · Git Bash\" }} ],\n  \
             \"actions\": [ {{ \"command\": {{ \"action\": \"newTab\", \"profile\": \"Claude \\u00b7 Git Bash\" }}, \"keys\": \"ctrl+shift+1\" }},\n  \
             {{ \"command\": {{ \"action\": \"newTab\", \"profile\": \"{OURS}\" }} }} ] }}"
        );
        let Rename::Done(after, refs) = rename_wt_profile(&before) else {
            panic!("debe renombrar")
        };
        assert_eq!(refs, 2);
        assert_eq!(
            after,
            before.replacen(
                &format!("\"guid\": \"{OURS}\", \"name\": \"Claude"),
                &format!("\"guid\": \"{OURS}\", \"name\": \"claunch"),
                1
            )
        );
    }

    #[test]
    fn config_profile_by_old_name_moves_to_the_guid() {
        assert!(wt_profile_wants_guid(""));
        assert!(wt_profile_wants_guid("Claude · Git Bash"));
        assert!(wt_profile_wants_guid(" Claude · Git Bash "));
        // Un GUID o un perfil propio se respetan.
        assert!(!wt_profile_wants_guid(GIT_BASH_PROFILE));
        assert!(!wt_profile_wants_guid("claunch · Git Bash"));
        assert!(!wt_profile_wants_guid("Mi Git Bash"));
    }

    #[test]
    fn a_settings_file_that_is_not_understood_is_reported_not_skipped() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("wt-unknown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        // Comentario sin cerrar al final: WT lo lee, el escáner no.
        let unclosed = format!("{}/* fin", settings("\"Claude · Git Bash\""));
        std::fs::write(&path, &unclosed).unwrap();
        let err = rename_wt_settings(&path)
            .err()
            .expect("debe avisar")
            .to_string();
        assert!(
            err.contains("a mano") && err.contains("claunch · Git Bash"),
            "{err}"
        );
        // No se toca ni se respalda.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), unclosed);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Tampoco si no es UTF-8.
        let mut latin1 = unclosed.into_bytes();
        latin1.push(0xff);
        std::fs::write(&path, &latin1).unwrap();
        assert!(rename_wt_settings(&path).is_err());
        // Un archivo que no se entiende pero sin el perfil viejo: nada que avisar.
        std::fs::write(&path, "{ \"profiles\": [ /* sin cerrar").unwrap();
        assert!(rename_wt_settings(&path).unwrap().is_none());
        std::fs::write(
            &path,
            format!("{{ \"guid\": \"{OURS}\", \"name\": \"Mi Git Bash\" /*"),
        )
        .unwrap();
        assert!(rename_wt_settings(&path).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_file_is_backed_up_and_rewritten_once() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("wt-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        assert!(
            rename_wt_settings(&path).unwrap().is_none(),
            "sin archivo no hace nada"
        );
        let before = settings("\"Claude \\u00b7 Git Bash\"");
        std::fs::write(&path, &before).unwrap();
        let done = rename_wt_settings(&path).unwrap().expect("respaldo");
        let backup = done.backup;
        assert_eq!(done.stale_refs, 0);
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("settings.json.bak-claunch-perfil-")
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            settings("\"claunch \\u00b7 Git Bash\"")
        );
        // Idempotente: la segunda vez no cambia nada ni deja otro respaldo.
        assert!(rename_wt_settings(&path).unwrap().is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_settings_file_stays_a_link() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("wt-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let real = dir.join("dotfiles").join("wt.json");
        std::fs::write(&real, settings("\"Claude · Git Bash\"")).unwrap();
        let link = dir.join("settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let backup = rename_wt_settings(&link).unwrap().expect("respaldo").backup;
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(backup.parent(), real.canonicalize().unwrap().parent());
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            settings("\"claunch · Git Bash\"")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un `.res` mal formado no da un aviso: rompe el enlace en Windows (en la CI
    /// y en el `cargo install` del instalador). Esta prueba lo detecta también
    /// en Linux, donde `build.rs` no lo usa.
    #[test]
    fn icon_resource_is_well_formed_and_matches_the_ico() {
        let res: &[u8] = include_bytes!("../assets/claunch.res");
        let ico: &[u8] = include_bytes!("../assets/claunch.ico");
        let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);

        // .ico: una imagen por tamaño (256 se escribe como 0).
        assert_eq!((u16_at(ico, 0), u16_at(ico, 2)), (0, 1));
        let n = u16_at(ico, 4) as usize;
        let images: Vec<(u8, &[u8])> = (0..n)
            .map(|k| {
                let e = 6 + 16 * k;
                let (len, off) = (u32_at(ico, e + 8) as usize, u32_at(ico, e + 12) as usize);
                (ico[e], &ico[off..off + len])
            })
            .collect();
        let sizes: Vec<u32> = images
            .iter()
            .map(|(w, _)| if *w == 0 { 256 } else { u32::from(*w) })
            .collect();
        assert_eq!(sizes, [16, 24, 32, 48, 64, 256]);

        // .res: primero la entrada vacía de 32 bytes que marca el formato.
        let mut empty = vec![0u8; 32];
        empty[4] = 32;
        empty[8..10].copy_from_slice(&[0xff, 0xff]);
        empty[12..14].copy_from_slice(&[0xff, 0xff]);
        assert_eq!(&res[..32], empty.as_slice());
        // Luego cabeceras de 32 bytes con tipo e id ordinales y datos alineados a 4.
        let mut icons = std::collections::BTreeMap::new();
        let mut group = None;
        let mut i = 32;
        while i < res.len() {
            assert_eq!(i % 4, 0, "entrada desalineada en {i}");
            let (size, header) = (u32_at(res, i) as usize, u32_at(res, i + 4) as usize);
            assert_eq!(header, 32, "cabecera en {i}");
            assert_eq!(
                (u16_at(res, i + 8), u16_at(res, i + 12)),
                (0xffff, 0xffff),
                "tipo e id ordinales en {i}"
            );
            let (kind, id) = (u16_at(res, i + 10), u16_at(res, i + 14));
            let data = &res[i + header..i + header + size];
            match kind {
                3 => assert!(icons.insert(id, data).is_none(), "RT_ICON {id} repetido"),
                14 => {
                    assert_eq!(id, 1, "RT_GROUP_ICON con id 1");
                    assert!(group.replace(data).is_none(), "un solo grupo");
                }
                other => panic!("tipo de recurso inesperado {other}"),
            }
            i += (header + size).next_multiple_of(4);
        }
        assert_eq!(i, res.len());
        // Un RT_ICON por imagen del .ico, con los mismos bytes.
        assert_eq!(icons.len(), n);
        for (k, (_, img)) in images.iter().enumerate() {
            assert_eq!(icons[&(k as u16 + 1)], *img, "imagen {k}");
        }
        // El grupo apunta a esos ids con sus tamaños.
        let g = group.expect("falta el RT_GROUP_ICON");
        assert_eq!(
            (u16_at(g, 0), u16_at(g, 2), u16_at(g, 4) as usize),
            (0, 1, n)
        );
        assert_eq!(g.len(), 6 + 14 * n);
        for k in 0..n {
            let e = 6 + 14 * k;
            let id = u16_at(g, e + 12);
            assert_eq!(g[e], images[k].0, "ancho de la entrada {k}");
            assert_eq!(
                u32_at(g, e + 8) as usize,
                icons.get(&id).expect("id del grupo sin RT_ICON").len()
            );
        }
    }

    #[test]
    fn fragment_names_profiles_and_schemes_without_claude() {
        let f = fragment(
            Path::new(r"C:\Git\bin\bash.exe"),
            None,
            Path::new(r"C:\u\.local\bin\claunch.exe"),
        );
        let profiles = f["profiles"].as_array().unwrap();
        assert_eq!(profiles[0]["guid"], OURS);
        assert_eq!(profiles[0]["name"], "claunch · Git Bash");
        assert_eq!(profiles[1]["icon"], "❯");
        assert_eq!(profiles[1]["tabColor"], "#F2EEE4");
        assert!(profiles.iter().all(|p| p["colorScheme"] == "claunch"));
        let schemes = f["schemes"].as_array().unwrap();
        assert_eq!(
            schemes
                .iter()
                .map(|s| s["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["claunch", "Claude Warm"]
        );
        // El alias heredado es el mismo esquema con otro nombre.
        let strip = |s: &serde_json::Value| {
            let mut s = s.clone();
            s.as_object_mut().unwrap().remove("name");
            s
        };
        assert_eq!(strip(&schemes[0]), strip(&schemes[1]));
        assert_eq!(schemes[0]["background"], "#141414");
        // Los 16 colores ANSI siguen siendo distintos entre sí.
        let ansi = [
            "black", "red", "green", "yellow", "blue", "purple", "cyan", "white",
        ];
        let mut colors: Vec<String> = ansi
            .iter()
            .flat_map(|c| {
                [
                    c.to_string(),
                    format!("bright{}{}", c[..1].to_uppercase(), &c[1..]),
                ]
            })
            .map(|k| {
                schemes[0][&k]
                    .as_str()
                    .unwrap_or_else(|| panic!("falta {k}"))
                    .to_string()
            })
            .collect();
        colors.sort();
        colors.dedup();
        assert_eq!(colors.len(), 16);
        // Nada del coral de la 0.4 en el cromo (el rojo ANSI es otro tono).
        assert!(!f.to_string().to_uppercase().contains("#D97757"), "{f}");
    }
}
