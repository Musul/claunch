//! `claunch update`: comprueba la última versión publicada en GitHub, descarga
//! el binario de esta plataforma, verifica su SHA-256 y sustituye la copia
//! instalada en `~/.local/bin`.
//!
//! `--check` solo informa de si hay una versión nueva; `--force` reinstala
//! aunque sea la misma o una versión anterior; `--version vX.Y.Z` (o
//! `CLAUNCH_VERSION`) instala una release concreta. `CLAUNCH_REPO` y
//! `CLAUNCH_DOWNLOAD_URL` funcionan igual que en los instaladores.

use std::cmp::Ordering;
use std::io::Read;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::paths;
use crate::setup;

const DEFAULT_REPO: &str = "Musul/claunch";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: u64 = 64 * 1024;
const MAX_JSON_BYTES: u64 = 1024 * 1024;

const USAGE: &str = "\
uso: claunch update [--check] [--force] [--version <etiqueta>]

  --check            solo comprueba si hay una versión nueva publicada
  --force            instala aunque sea la misma o una versión anterior
  --version <tag>    instala una release concreta (p. ej. v0.5.0)

variables: CLAUNCH_REPO=owner/repo, CLAUNCH_VERSION=vX.Y.Z,
           CLAUNCH_DOWNLOAD_URL=https://... (espejo con el binario y su .sha256)
";

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    check: bool,
    force: bool,
    version: Option<String>,
    help: bool,
}

impl Options {
    fn parse(args: &[String]) -> anyhow::Result<Self> {
        let mut opts = Self::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--check" => opts.check = true,
                "--force" | "-f" => opts.force = true,
                "-h" | "--help" => opts.help = true,
                "--version" => {
                    i += 1;
                    let value = args.get(i).context("falta la etiqueta después de --version")?;
                    opts.version = Some(value.clone());
                }
                arg if arg.starts_with("--version=") => {
                    opts.version = Some(arg["--version=".len()..].to_string());
                }
                other => bail!("opción desconocida «{other}»\n{USAGE}"),
            }
            i += 1;
        }
        if opts.version.is_none() {
            if let Some(raw) = std::env::var_os("CLAUNCH_VERSION") {
                let value = raw.to_string_lossy().trim().to_string();
                if !value.is_empty() {
                    opts.version = Some(value);
                }
            }
        }
        Ok(opts)
    }
}

/// `0.5.0` / `v0.5.0` → `v0.5.0`; se admite también `V0.5.0`.
fn normalize_tag(raw: &str) -> anyhow::Result<String> {
    let tag = raw.trim();
    if tag.is_empty() {
        bail!("la etiqueta de versión está vacía");
    }
    if tag.starts_with(|c: char| c.is_ascii_digit()) {
        Ok(format!("v{tag}"))
    } else if let Some(rest) = tag.strip_prefix('V') {
        Ok(format!("v{rest}"))
    } else if tag.starts_with('v') {
        Ok(tag.to_string())
    } else {
        bail!("etiqueta de versión no válida «{raw}» (se espera algo como v0.6.0)");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    nums: [u64; 3],
    /// Vacío en una versión estable; con texto en una pre-release (`0.6.0-rc1`).
    pre: String,
}

impl Version {
    fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((core, pre)) => (core.split('+').next().unwrap_or(core), pre.split('+').next().unwrap_or(pre)),
            None => (s.split('+').next().unwrap_or(s), ""),
        };
        let mut nums = [0u64; 3];
        let mut count = 0;
        for part in core.split('.') {
            if count == 3 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            nums[count] = part.parse().ok()?;
            count += 1;
        }
        if count == 0 {
            return None;
        }
        Some(Self { nums, pre: pre.to_string() })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.nums.cmp(&other.nums).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&other.pre),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct Platform {
    asset: &'static str,
}

fn platform() -> anyhow::Result<Platform> {
    #[cfg(windows)]
    {
        Ok(Platform { asset: "claunch-windows-x64.zip" })
    }
    #[cfg(all(unix, target_arch = "x86_64"))]
    {
        Ok(Platform { asset: "claunch-linux-x64.tar.gz" })
    }
    #[cfg(all(unix, not(target_arch = "x86_64")))]
    {
        bail!(
            "no hay binario publicado para Linux {}; usa el instalador con CLAUNCH_FROM_SOURCE=1",
            std::env::consts::ARCH
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        bail!("no hay binario publicado para esta plataforma; usa el instalador")
    }
}

fn repo() -> String {
    std::env::var("CLAUNCH_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

fn download_base() -> Option<String> {
    std::env::var("CLAUNCH_DOWNLOAD_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

fn github_token() -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig};
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("claunch/", env!("CARGO_PKG_VERSION")))
        // Almacén de certificados del sistema: funciona tras proxies corporativos.
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

#[derive(Debug, PartialEq, Eq)]
struct ReleaseInfo {
    /// Etiqueta normalizada, con `v` delante (`v0.5.0`).
    tag: String,
    asset_url: String,
    sha_url: String,
}

fn parse_latest_release(body: &str, repo: &str, asset: &str, download_base: Option<&str>) -> anyhow::Result<ReleaseInfo> {
    let json: serde_json::Value = serde_json::from_str(body).context("respuesta de GitHub ilegible")?;
    let raw_tag = json
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("la release de GitHub no trae tag_name")?;
    let tag = normalize_tag(raw_tag)?;
    let find_url = |name: &str| -> Option<String> {
        json.get("assets")?
            .as_array()?
            .iter()
            .find(|a| a.get("name").and_then(serde_json::Value::as_str) == Some(name))
            .and_then(|a| a.get("browser_download_url"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let (asset_url, sha_url) = if let Some(base) = download_base {
        (format!("{base}/{asset}"), format!("{base}/{asset}.sha256"))
    } else {
        let fallback = format!("https://github.com/{repo}/releases/download/{raw_tag}/{asset}");
        let asset_url = find_url(asset).unwrap_or_else(|| fallback.clone());
        let sha_url = find_url(&format!("{asset}.sha256")).unwrap_or_else(|| format!("{fallback}.sha256"));
        (asset_url, sha_url)
    };
    Ok(ReleaseInfo { tag, asset_url, sha_url })
}

fn fetch_latest_release(agent: &ureq::Agent, repo: &str, platform: &Platform) -> anyhow::Result<ReleaseInfo> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut request = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = github_token() {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    let mut response = request.call().map_err(|e| anyhow!("no se pudo consultar GitHub: {e}"))?;
    let status = response.status().as_u16();
    let body = response.body_mut().with_config().limit(MAX_JSON_BYTES).read_to_string().unwrap_or_default();
    if status != 200 {
        let hint = match status {
            404 => format!("no hay ninguna release publicada en https://github.com/{repo}"),
            403 | 429 => "GitHub limitó las peticiones o rechazó el acceso (si es por límite de IP, exporta GITHUB_TOKEN)".to_string(),
            _ => format!("GitHub respondió HTTP {status} al consultar la última release"),
        };
        bail!("{hint}");
    }
    let base = download_base();
    parse_latest_release(&body, repo, platform.asset, base.as_deref())
}

struct Target {
    tag: String,
    version: Version,
    asset_url: String,
    sha_url: String,
}

fn target_for_version(raw: &str, platform: &Platform) -> anyhow::Result<Target> {
    let tag = normalize_tag(raw)?;
    let version = Version::parse(&tag).with_context(|| format!("etiqueta de versión no válida «{raw}» (se espera vX.Y.Z)"))?;
    let base = download_base().unwrap_or_else(|| format!("https://github.com/{}/releases/download/{tag}", repo()));
    Ok(Target {
        asset_url: format!("{base}/{}", platform.asset),
        sha_url: format!("{base}/{}.sha256", platform.asset),
        tag,
        version,
    })
}

fn resolve_target(opts: &Options, platform: &Platform) -> anyhow::Result<Target> {
    if let Some(raw) = &opts.version {
        return target_for_version(raw, platform);
    }
    let repo = repo();
    let agent = http_agent(Duration::from_secs(20));
    let info = fetch_latest_release(&agent, &repo, platform)?;
    let version = Version::parse(&info.tag).with_context(|| format!("no entiendo la versión publicada «{}»", info.tag))?;
    Ok(Target { tag: info.tag, version, asset_url: info.asset_url, sha_url: info.sha_url })
}

fn download(agent: &ureq::Agent, url: &str, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/octet-stream")
        .call()
        .map_err(|e| anyhow!("no se pudo descargar {url}: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        bail!("{url} respondió HTTP {status}");
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| anyhow!("descarga interrumpida o demasiado grande ({url}): {e}"))
}

fn parse_checksum(text: &str) -> anyhow::Result<String> {
    let hash = text.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("el .sha256 no tiene un SHA-256 válido: «{}»", crate::util::truncate(text.trim(), 80));
    }
    Ok(hash)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(windows)]
fn extract_binary(archive: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(|e| anyhow!("el zip descargado no es válido: {e}"))?;
    let mut file = zip.by_name(setup::EXE).map_err(|_| anyhow!("el zip no contiene {}", setup::EXE))?;
    let mut binary = Vec::new();
    file.read_to_end(&mut binary).context("no se pudo extraer el binario del zip")?;
    Ok(binary)
}

#[cfg(unix)]
fn extract_binary(archive: &[u8]) -> anyhow::Result<Vec<u8>> {
    use flate2::read::GzDecoder;
    let mut tar = tar::Archive::new(GzDecoder::new(std::io::Cursor::new(archive)));
    for entry in tar.entries().context("el tar.gz descargado no es válido")? {
        let mut entry = entry.context("entrada del tar.gz ilegible")?;
        let path = entry.path().context("ruta del tar.gz ilegible")?;
        if path.file_name().and_then(|n| n.to_str()) != Some(setup::EXE) || !entry.header().entry_type().is_file() {
            continue;
        }
        if entry.size() > MAX_ARCHIVE_BYTES {
            bail!("el binario del tar.gz es demasiado grande");
        }
        let mut binary = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut binary).context("no se pudo extraer el binario del tar.gz")?;
        return Ok(binary);
    }
    bail!("el tar.gz no contiene {}", setup::EXE);
}

#[cfg(not(any(windows, unix)))]
fn extract_binary(_archive: &[u8]) -> anyhow::Result<Vec<u8>> {
    bail!("no hay binario publicado para esta plataforma")
}

fn validate_binary(binary: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(!binary.is_empty(), "el binario descargado está vacío");
    #[cfg(windows)]
    anyhow::ensure!(binary.starts_with(b"MZ"), "el archivo descargado no es un ejecutable de Windows");
    #[cfg(unix)]
    anyhow::ensure!(binary.starts_with(b"\x7fELF"), "el archivo descargado no es un ejecutable de Linux");
    Ok(())
}

pub fn main(args: &[String]) -> ExitCode {
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("claunch update: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn run(args: &[String]) -> anyhow::Result<()> {
    let opts = Options::parse(args)?;
    if opts.help {
        print!("{USAGE}");
        return Ok(());
    }
    let platform = platform()?;
    let target = resolve_target(&opts, &platform)?;
    let current = Version::parse(CURRENT).with_context(|| format!("versión actual no válida «{CURRENT}»"))?;
    let relation = target.version.cmp(&current);
    let explicit = opts.version.is_some();

    match relation {
        Ordering::Greater => println!("Hay una versión nueva: claunch {CURRENT} → {}.", target.tag),
        Ordering::Equal => println!("claunch {CURRENT} ya es la última versión publicada ({}).", target.tag),
        Ordering::Less if explicit => println!("La versión {} es anterior a tu claunch {CURRENT}.", target.tag),
        Ordering::Less => println!(
            "Tu claunch {CURRENT} es más nuevo que la última versión publicada ({}); no hay nada que actualizar.",
            target.tag
        ),
    }
    if opts.check {
        return Ok(());
    }
    if !explicit && !opts.force && relation != Ordering::Greater {
        return Ok(());
    }
    if relation != Ordering::Greater {
        println!("Instalando {}…", target.tag);
    }

    let agent = http_agent(Duration::from_secs(180));
    println!("  descargando {}", target.asset_url);
    let archive = download(&agent, &target.asset_url, MAX_ARCHIVE_BYTES)?;
    let checksum_bytes = download(&agent, &target.sha_url, MAX_CHECKSUM_BYTES)?;
    let expected = parse_checksum(&String::from_utf8_lossy(&checksum_bytes))?;
    let actual = sha256_hex(&archive);
    if expected != actual {
        bail!("SHA-256 no coincide (esperado {expected}, obtenido {actual}). No instalo nada.");
    }
    println!("  ✓ SHA-256 verificado ({} KB)", archive.len() / 1024);

    let binary = extract_binary(&archive)?;
    validate_binary(&binary)?;
    let tmp_dir = std::env::temp_dir().join(format!("claunch-update-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("no se pudo crear {}", tmp_dir.display()))?;
    let installed = (|| -> anyhow::Result<std::path::PathBuf> {
        let tmp_bin = tmp_dir.join(setup::EXE);
        std::fs::write(&tmp_bin, &binary).with_context(|| format!("no se pudo escribir {}", tmp_bin.display()))?;
        setup::install_file(&tmp_bin)
    })();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let dst = installed?;

    println!("  ✓ {} instalado en {} ({} KB)", target.tag, dst.display(), binary.len() / 1024);
    setup::warn_if_not_in_path(&dst);
    match std::env::current_exe() {
        Ok(running) if paths::key(&running) != paths::key(&dst) => {
            println!(
                "  · este proceso se ejecuta desde {}; se ha actualizado la copia instalada {}",
                running.display(),
                dst.display()
            );
        }
        _ => println!("  Cierra y vuelve a abrir claunch para usar la versión nueva."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versiones_se_comparan_como_semver() {
        let v = |s| Version::parse(s).unwrap();
        assert_eq!(v("v0.5.0"), v("0.5.0"));
        assert!(v("v0.6.0") > v("v0.5.0"));
        assert!(v("v0.10.0") > v("v0.9.9"));
        assert!(v("v1.0.0") > v("v0.99.99"));
        assert!(v("v0.6.0") > v("v0.6.0-rc1"));
        assert!(v("v0.6.0-rc1") < v("v0.6.0"));
        assert!(v("v0.5.0") < v("v0.5.1"));
        assert_eq!(v("v0.5.0"), v("V0.5"));
        assert_eq!(Version::parse("no-es-version"), None);
        assert_eq!(Version::parse("v1.2.3.4"), None);
        assert_eq!(Version::parse("v1.x.0"), None);
    }

    #[test]
    fn etiquetas_y_opciones() {
        assert_eq!(normalize_tag("0.5.0").unwrap(), "v0.5.0");
        assert_eq!(normalize_tag(" v0.5.0 ").unwrap(), "v0.5.0");
        assert_eq!(normalize_tag("V0.5.0").unwrap(), "v0.5.0");
        assert!(normalize_tag("").is_err());
        assert!(normalize_tag("main").is_err());

        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            Options::parse(&args(&["--check", "--force", "--version", "v0.4.0"])).unwrap(),
            Options { check: true, force: true, version: Some("v0.4.0".into()), help: false }
        );
        assert_eq!(Options::parse(&args(&["--version=0.4.0"])).unwrap().version.as_deref(), Some("0.4.0"));
        assert!(Options::parse(&args(&["--otra"])).is_err());
        assert!(Options::parse(&args(&["--version"])).is_err());
    }

    #[test]
    fn sha256_y_checksum() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let good = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  claunch-windows-x64.zip\n";
        assert_eq!(parse_checksum(good).unwrap(), sha256_hex(b"abc"));
        assert_eq!(parse_checksum("  ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(parse_checksum("").is_err());
        assert!(parse_checksum("no-es-un-hash").is_err());
        assert!(parse_checksum("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());
    }

    #[test]
    fn release_json_usa_los_assets_y_cae_a_la_url_por_defecto() {
        let body = r#"{
            "tag_name": "v0.6.0",
            "assets": [
                {"name": "claunch-windows-x64.zip", "browser_download_url": "https://example.test/win.zip"},
                {"name": "claunch-windows-x64.zip.sha256", "browser_download_url": "https://example.test/win.zip.sha256"}
            ]
        }"#;
        let info = parse_latest_release(body, "Musul/claunch", "claunch-windows-x64.zip", None).unwrap();
        assert_eq!(info.tag, "v0.6.0");
        assert_eq!(info.asset_url, "https://example.test/win.zip");
        assert_eq!(info.sha_url, "https://example.test/win.zip.sha256");

        // Sin assets (o con otro nombre): se construye la URL de la release.
        let info = parse_latest_release(r#"{"tag_name":"v0.6.0"}"#, "Musul/claunch", "claunch-linux-x64.tar.gz", None).unwrap();
        assert_eq!(info.asset_url, "https://github.com/Musul/claunch/releases/download/v0.6.0/claunch-linux-x64.tar.gz");
        assert_eq!(info.sha_url, "https://github.com/Musul/claunch/releases/download/v0.6.0/claunch-linux-x64.tar.gz.sha256");

        // Un espejo manda sobre las URLs de GitHub.
        let info = parse_latest_release(body, "Musul/claunch", "claunch-windows-x64.zip", Some("https://mirror.test/v0.6.0")).unwrap();
        assert_eq!(info.asset_url, "https://mirror.test/v0.6.0/claunch-windows-x64.zip");
        assert_eq!(info.sha_url, "https://mirror.test/v0.6.0/claunch-windows-x64.zip.sha256");

        assert!(parse_latest_release("{}", "Musul/claunch", "x", None).is_err());
        assert!(parse_latest_release("no json", "Musul/claunch", "x", None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn extrae_el_binario_del_zip() {
        use std::io::{Cursor, Write};
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            writer.start_file("claunch.exe", options).unwrap();
            writer.write_all(b"MZ-binario-de-prueba").unwrap();
            writer.finish().unwrap();
        }
        let archive = buf.into_inner();
        assert_eq!(extract_binary(&archive).unwrap(), b"MZ-binario-de-prueba");
        assert!(extract_binary(b"no es un zip").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn extrae_el_binario_del_tar_gz() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            let data = b"\x7fELF-binario-de-prueba";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, "claunch", &data[..]).unwrap();
            builder.finish().unwrap();
        }
        let archive = gz.finish().unwrap();
        assert_eq!(extract_binary(&archive).unwrap(), b"\x7fELF-binario-de-prueba");
        assert!(extract_binary(b"no es un tar.gz").is_err());
    }

    #[test]
    fn descarga_el_archivo_y_su_checksum_por_http() {
        use std::io::Write;
        use std::net::TcpListener;
        let body: &[u8] = b"contenido-de-prueba";
        let hash = sha256_hex(body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hash_for_server = hash.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let n = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..n]);
                let (status, payload): (&str, &[u8]) = if request.contains("/bin.sha256") {
                    ("200 OK", hash_for_server.as_bytes())
                } else if request.contains("/bin ") {
                    ("200 OK", body)
                } else {
                    ("404 Not Found", b"no")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(payload).unwrap();
            }
        });
        let base = format!("http://{addr}");
        let agent = http_agent(Duration::from_secs(5));
        let archive = download(&agent, &format!("{base}/bin"), 1024).unwrap();
        let checksum = download(&agent, &format!("{base}/bin.sha256"), 1024).unwrap();
        assert_eq!(parse_checksum(&String::from_utf8_lossy(&checksum)).unwrap(), hash);
        assert_eq!(sha256_hex(&archive), hash);
        assert!(download(&agent, &format!("{base}/missing"), 1024).is_err());
        server.join().unwrap();
    }

    #[test]
    fn valida_el_ejecutable_descargado() {
        assert!(validate_binary(b"").is_err());
        #[cfg(windows)]
        {
            assert!(validate_binary(b"MZ algo").is_ok());
            assert!(validate_binary(b"\x7fELF").is_err());
        }
        #[cfg(unix)]
        {
            assert!(validate_binary(b"\x7fELF algo").is_ok());
            assert!(validate_binary(b"MZ").is_err());
        }
    }
}
