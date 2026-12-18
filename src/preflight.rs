//! Aislamiento y comprobaciones previas a instalar un binario candidato.

use serde::Serialize;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

#[derive(Serialize)]
struct Check {
    id: String,
    category: String,
    state: String,
    detail: String,
    duration_ms: u128,
}

struct CapturedOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[cfg(unix)]
fn isolate_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
fn isolate_process_group(_cmd: &mut Command) {}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

fn output_with_timeout(cmd: &mut Command, timeout: Duration) -> std::io::Result<CapturedOutput> {
    isolate_process_group(cmd);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = child.id();
    let stdout = child.stdout.take().expect("stdout fue conectado");
    let stderr = child.stderr.take().expect("stderr fue conectado");
    let (tx, rx) = mpsc::channel();
    let stdout_tx = tx.clone();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(stdout)
            .take(2 * 1024 * 1024)
            .read_to_end(&mut bytes);
        let _ = stdout_tx.send((true, bytes));
    });
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(stderr)
            .take(256 * 1024)
            .read_to_end(&mut bytes);
        let _ = tx.send((false, bytes));
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            kill_process_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("excedió el tiempo límite de {} s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    kill_process_group(pid);
    // No esperar descriptores heredados por descendientes después de que el
    // proceso principal termine.
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for _ in 0..2 {
        if let Ok((is_stdout, bytes)) = rx.recv_timeout(Duration::from_millis(300)) {
            if is_stdout {
                stdout = bytes;
            } else {
                stderr = bytes;
            }
        }
    }
    Ok(CapturedOutput {
        status,
        stdout,
        stderr,
    })
}

pub fn cli(args: &[String]) -> ExitCode {
    let mut binary = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--binary" if i + 1 < args.len() => {
                i += 1;
                binary = Some(PathBuf::from(&args[i]));
            }
            "--json" => json = true,
            other => {
                eprintln!(
                    "claunch preflight: argumento no reconocido: {other}\nuso: claunch preflight [--binary RUTA] [--json]"
                );
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let binary = binary
        .unwrap_or_else(|| std::env::current_exe().unwrap_or_else(|_| PathBuf::from("claunch")));
    let mut checks = Vec::new();
    let temp = std::env::temp_dir().join(format!(
        "claunch-preflight-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    if let Err(e) = std::fs::create_dir_all(&temp) {
        eprintln!("claunch preflight: no se pudo crear el sandbox: {e}");
        return ExitCode::from(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700));
    }
    let env = SandboxEnv::new(&temp);
    check_command(
        &mut checks,
        "candidate.version",
        "binario",
        &binary,
        &["--version"],
        &env,
    );
    check_command(
        &mut checks,
        "candidate.help",
        "binario",
        &binary,
        &["--help"],
        &env,
    );
    for (id, sub) in [
        ("cli.agents", "agents"),
        ("cli.sessions", "sessions"),
        ("cli.sets", "sets"),
    ] {
        check_command(&mut checks, id, "cli", &binary, &[sub, "--json"], &env);
    }
    check_mcp(&mut checks, &binary, &env);
    check_supervisor(&mut checks, &binary, &env);
    for harness in crate::harness::Harness::ALL {
        check_harness_cli(&mut checks, harness.info().id, harness.info().program, &env);
    }
    checks.push(Check { id:"external.live-services".into(), category:"externo".into(), state:"SKIP".into(), detail:"No se hicieron llamadas autenticadas ni operaciones remotas; requieren un modo live con alcance y autorización explícitos.".into(), duration_ms:0 });
    checks.push(Check { id:"external.harness-sessions".into(), category:"externo".into(), state:"SKIP".into(), detail:"No se enviaron prompts ni se abrieron sesiones de Claude, Codex, OpenCode, Antigravity o Pi.".into(), duration_ms:0 });
    let failed = checks.iter().any(|c| c.state == "FAIL");
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"candidate":binary,"sandbox":"temporal y aislado","checks":checks,"summary":{"passed":checks.iter().filter(|c|c.state=="PASS").count(),"failed":checks.iter().filter(|c|c.state=="FAIL").count(),"skipped":checks.iter().filter(|c|c.state=="SKIP").count(),"install_approved":false}})).unwrap_or_default());
    } else {
        println!(
            "Preflight de {} · sandbox temporal · no instala",
            binary.display()
        );
        for c in &checks {
            println!("{:<5} {:<27} {}", c.state, c.id, c.detail);
        }
        println!("\nAprobación/instalación: acción separada del preflight.");
    }
    let _ = std::fs::remove_dir_all(&temp);
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

struct SandboxEnv {
    root: PathBuf,
}
impl SandboxEnv {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }
    fn apply(&self, cmd: &mut Command) {
        let home = self.root.join("home");
        let config = self.root.join("config");
        let data = self.root.join("data");
        for p in [&home, &config, &data] {
            let _ = std::fs::create_dir_all(p);
        }
        cmd.env("HOME", home)
            .env("USERPROFILE", self.root.join("home"))
            .env("XDG_CONFIG_HOME", config)
            .env("XDG_DATA_HOME", data.join("xdg"))
            .env("APPDATA", self.root.join("appdata"))
            .env("LOCALAPPDATA", data)
            .env("CLAUNCH_DATA_DIR", self.root.join("data/claunch"))
            .env("CLAUNCH_CONFIG", self.root.join("config/claunch.toml"))
            .env("CODEX_HOME", self.root.join("home/.codex"))
            .env("GEMINI_CLI_HOME", self.root.join("home/.gemini"))
            .env("OPENCODE_DB", self.root.join("home/opencode.db"))
            .env("PI_CODING_AGENT_DIR", self.root.join("home/.pi"))
            .env(
                "PI_CODING_AGENT_SESSION_DIR",
                self.root.join("home/.pi/agent/sessions"),
            );
        for key in [
            "CLAUDE_CONFIG_DIR",
            "CLAUNCH_COORDINATION_TOKEN",
            "CLAUNCH_SET_RUN_ID",
            "CLAUNCH_SET_MEMBER_ID",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AZURE_CLIENT_SECRET",
            "AZURE_TENANT_ID",
            "AZURE_CLIENT_ID",
        ] {
            cmd.env_remove(key);
        }
    }
}

fn check_command(
    out: &mut Vec<Check>,
    id: &str,
    category: &str,
    binary: &Path,
    args: &[&str],
    env: &SandboxEnv,
) {
    let start = Instant::now();
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply(&mut cmd);
    let result = output_with_timeout(&mut cmd, Duration::from_secs(5));
    let (state, detail) = match result {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let summary = serde_json::from_str::<Value>(&stdout)
                .ok()
                .map(|v| match v {
                    Value::Array(a) => format!("respuesta JSON válida · {} elementos", a.len()),
                    Value::Object(o) => format!("respuesta JSON válida · {} campos", o.len()),
                    _ => "respuesta JSON válida".into(),
                })
                .unwrap_or_else(|| {
                    stdout
                        .lines()
                        .next()
                        .unwrap_or("comando respondió correctamente")
                        .into()
                });
            ("PASS".into(), summary.chars().take(180).collect())
        }
        Ok(o) => (
            "FAIL".into(),
            format!(
                "exit {:?}: {}",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr)
                    .trim()
                    .chars()
                    .take(240)
                    .collect::<String>()
            ),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => ("FAIL".into(), e.to_string()),
        Err(e) => (
            "FAIL".into(),
            format!("no se pudo ejecutar el candidato: {e}"),
        ),
    };
    out.push(Check {
        id: id.into(),
        category: category.into(),
        state,
        detail,
        duration_ms: start.elapsed().as_millis(),
    });
}

fn check_harness_cli(out: &mut Vec<Check>, id: &str, program: &str, env: &SandboxEnv) {
    let start = Instant::now();
    let mut cmd = Command::new(program);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply(&mut cmd);
    let (state, detail) = match output_with_timeout(&mut cmd, Duration::from_secs(5)) {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let stderr = String::from_utf8_lossy(&o.stderr);
            let detail = stdout
                .lines()
                .next()
                .or_else(|| stderr.lines().next())
                .unwrap_or("CLI respondió a --version")
                .chars()
                .take(180)
                .collect();
            ("PASS".into(), detail)
        }
        Ok(o) => (
            "FAIL".into(),
            format!(
                "--version salió con {:?}: {}",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr)
                    .trim()
                    .chars()
                    .take(180)
                    .collect::<String>()
            ),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            "SKIP".into(),
            "CLI no instalado o no disponible en PATH".into(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => ("FAIL".into(), e.to_string()),
        Err(e) => ("FAIL".into(), format!("no se pudo ejecutar --version: {e}")),
    };
    out.push(Check {
        id: format!("harness.{id}.version"),
        category: "arnés local".into(),
        state,
        detail,
        duration_ms: start.elapsed().as_millis(),
    });
}

fn check_mcp(out: &mut Vec<Check>, binary: &Path, env: &SandboxEnv) {
    let start = Instant::now();
    let mut cmd = Command::new(binary);
    cmd.args(["mcp", "serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    env.apply(&mut cmd);
    isolate_process_group(&mut cmd);
    let result = match cmd.spawn() {
        Err(e) => Err(anyhow::anyhow!(e)),
        Ok(mut child) => {
            let pid = child.id();
            let result = (|| -> anyhow::Result<usize> {
                let mut input = child
                    .stdin
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("stdin MCP no disponible"))?;
                let output = child
                    .stdout
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("stdout MCP no disponible"))?;
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    for line in BufReader::new(output).lines() {
                        match line {
                            Ok(line) => {
                                if tx.send(line).is_err() {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                });
                writeln!(
                    input,
                    "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"claunch-preflight\",\"version\":\"1\"}}}}}}"
                )?;
                input.flush()?;
                let mut line = rx.recv_timeout(Duration::from_secs(5))?;
                let init: Value = serde_json::from_str(&line)?;
                anyhow::ensure!(
                    init["result"]["protocolVersion"].is_string(),
                    "initialize MCP inválido"
                );
                writeln!(
                    input,
                    "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}"
                )?;
                writeln!(
                    input,
                    "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
                )?;
                input.flush()?;
                line = rx.recv_timeout(Duration::from_secs(5))?;
                let tools: Value = serde_json::from_str(&line)?;
                let list = tools["result"]["tools"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("tools/list MCP inválido"))?;
                anyhow::ensure!(
                    list.iter().any(|t| t["name"] == "coordination_context"),
                    "falta coordination_context en tools/list"
                );
                Ok(list.len())
            })();
            kill_process_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            result
        }
    };
    let (state, detail) = match result {
        Ok(n) => (
            "PASS".into(),
            format!("initialize + tools/list correctos; {n} herramientas"),
        ),
        Err(e) => ("FAIL".into(), format!("handshake MCP: {e:#}")),
    };
    out.push(Check {
        id: "mcp.initialize-tools-list".into(),
        category: "interno".into(),
        state,
        detail,
        duration_ms: start.elapsed().as_millis(),
    });
}

fn check_supervisor(out: &mut Vec<Check>, binary: &Path, env: &SandboxEnv) {
    #[cfg(unix)]
    {
        let start = Instant::now();
        let mut cmd = Command::new(binary);
        cmd.args(["supervisor", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        env.apply(&mut cmd);
        let started = output_with_timeout(&mut cmd, Duration::from_secs(8));
        let state = match started {
            Ok(o) if o.status.success() => {
                let mut status = Command::new(binary);
                status
                    .args(["supervisor", "status"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                env.apply(&mut status);
                let ok = output_with_timeout(&mut status, Duration::from_secs(5)).is_ok_and(|s| {
                    s.status.success() && String::from_utf8_lossy(&s.stdout).contains("activo")
                });
                let mut stop = Command::new(binary);
                stop.args(["supervisor", "stop"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                env.apply(&mut stop);
                let _ = output_with_timeout(&mut stop, Duration::from_secs(5));
                if ok {
                    (
                        "PASS".into(),
                        "start/status/stop IPC local correctos".into(),
                    )
                } else {
                    (
                        "FAIL".into(),
                        "el supervisor arrancó, pero status no confirmó que estuviera activo"
                            .into(),
                    )
                }
            }
            Ok(o) => (
                "FAIL".into(),
                format!(
                    "start: {}",
                    String::from_utf8_lossy(&o.stderr)
                        .trim()
                        .chars()
                        .take(220)
                        .collect::<String>()
                ),
            ),
            Err(e) => ("FAIL".into(), format!("no se pudo ejecutar: {e}")),
        };
        out.push(Check {
            id: "supervisor.isolated-ipc".into(),
            category: "interno".into(),
            state: state.0,
            detail: state.1,
            duration_ms: start.elapsed().as_millis(),
        });
    }
    #[cfg(not(unix))]
    out.push(Check {
        id: "supervisor.isolated-ipc".into(),
        category: "interno".into(),
        state: "SKIP".into(),
        detail: "IPC persistente no está disponible en esta plataforma.".into(),
        duration_ms: 0,
    });
}
