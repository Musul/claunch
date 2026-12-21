//! Estimación local del contexto compartido por una entrada de un set.
//!
//! No inicia agentes ni servidores MCP. Cuenta instrucciones y metadatos de
//! skills conocidos; MCP se aproxima por servidor porque sus herramientas solo
//! se conocen consultando el servidor, que aquí permanece apagado.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::{SessionSet, SetEntry};
use crate::harness::Harness;
use crate::paths;

const MAX_FILE: u64 = 512 * 1024;
const MAX_SKILLS: usize = 500;
const APPROX_MCP_SERVER_TOKENS: usize = 500;

#[derive(Debug, Clone, Default)]
pub struct EntryEstimate {
    pub label: String,
    pub harness: Harness,
    pub instruction_tokens: usize,
    pub instruction_files: usize,
    pub skills: usize,
    pub skill_catalog_tokens: usize,
    pub skill_full_tokens: usize,
    pub mcp_servers: usize,
    pub mcp_tokens: usize,
}

impl EntryEstimate {
    pub fn current_total(&self) -> usize {
        self.instruction_tokens + self.skill_catalog_tokens + self.mcp_tokens
    }
}

#[derive(Debug, Clone, Default)]
pub struct SetEstimate {
    pub entries: Vec<EntryEstimate>,
}

impl SetEstimate {
    pub fn current_total(&self) -> usize {
        self.entries.iter().map(EntryEstimate::current_total).sum()
    }

    pub fn skills_full_total(&self) -> usize {
        self.entries.iter().map(|e| e.skill_full_tokens).sum()
    }
}

pub fn estimate(set: &SessionSet) -> SetEstimate {
    SetEstimate {
        entries: set.entries.iter().map(estimate_entry).collect(),
    }
}

fn estimate_entry(entry: &SetEntry) -> EntryEstimate {
    let cwd = entry.launch_dir();
    let label = entry.title.clone().unwrap_or_else(|| {
        cwd.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| cwd.display().to_string())
    });
    let mut result = EntryEstimate {
        label,
        harness: entry.harness,
        ..Default::default()
    };
    let roots = project_roots(&cwd);
    result.instruction_tokens = instruction_files(entry.harness, &roots)
        .into_iter()
        .filter_map(|p| read_text(&p))
        .map(|text| estimate_tokens(&text))
        .sum();
    result.instruction_files = instruction_files(entry.harness, &roots).len();
    let (count, catalog, full) = skills(entry.harness, &roots);
    result.skills = count;
    result.skill_catalog_tokens = catalog;
    result.skill_full_tokens = full;
    let (servers, config_tokens) = mcp(entry.harness, &roots);
    result.mcp_servers = servers;
    result.mcp_tokens = config_tokens.saturating_add(servers * APPROX_MCP_SERVER_TOKENS);
    result
}

fn project_roots(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let home = paths::home();
    for dir in cwd.ancestors() {
        out.push(dir.to_path_buf());
        if dir.join(".git").exists() || dir == home {
            break;
        }
    }
    out
}

fn instruction_names(h: Harness) -> &'static [&'static str] {
    match h {
        Harness::Claude => &[
            "CLAUDE.md",
            "CLAUDE.local.md",
            ".claude/CLAUDE.md",
            ".claude/CLAUDE.local.md",
        ],
        Harness::Codex => &["AGENTS.md", ".agents/AGENTS.md"],
        Harness::Opencode => &[
            "AGENTS.md",
            "CLAUDE.md",
            "opencode.md",
            ".opencode/AGENTS.md",
        ],
        Harness::Antigravity => &["GEMINI.md", "AGENTS.md", ".gemini/GEMINI.md"],
        Harness::Pi => &["AGENTS.md", "CLAUDE.md", "SYSTEM.md", ".pi/AGENTS.md"],
    }
}

fn instruction_files(h: Harness, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        for name in instruction_names(h) {
            let path = root.join(name);
            if path.is_file() && seen.insert(paths::key(&path)) {
                out.push(path);
            }
        }
    }
    out
}

fn skill_roots(h: Harness, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![paths::home().join(".agents/skills")];
    match h {
        Harness::Claude => out.push(paths::claude_home().join("skills")),
        Harness::Codex => out.push(crate::harness::codex::home().join("skills")),
        Harness::Opencode => out.push(paths::home().join(".config/opencode/skills")),
        Harness::Antigravity => out.push(paths::home().join(".gemini/antigravity/skills")),
        Harness::Pi => out.push(paths::home().join(".pi/agent/skills")),
    }
    for root in roots {
        out.extend([
            root.join(".agents/skills"),
            root.join(".claude/skills"),
            root.join(".opencode/skills"),
            root.join(".pi/skills"),
        ]);
    }
    out
}

fn skills(h: Harness, roots: &[PathBuf]) -> (usize, usize, usize) {
    let mut files = HashSet::new();
    for root in skill_roots(h, roots) {
        collect_skill_files(&root, 0, &mut files);
        if files.len() >= MAX_SKILLS {
            break;
        }
    }
    let mut catalog_tokens = 0;
    let mut full_tokens = 0;
    for path in &files {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if meta.len() > MAX_FILE {
            continue;
        }
        full_tokens += estimate_tokens_chars(meta.len() as usize);
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut head = Vec::new();
        use std::io::Read;
        if file.take(4096).read_to_end(&mut head).is_ok() {
            let text = String::from_utf8_lossy(&head);
            catalog_tokens += estimate_tokens(&skill_metadata(&text));
        }
    }
    (files.len(), catalog_tokens, full_tokens)
}

fn collect_skill_files(dir: &Path, depth: usize, files: &mut HashSet<PathBuf>) {
    if depth > 5 || files.len() >= MAX_SKILLS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_file() && path.file_name().is_some_and(|n| n == "SKILL.md") {
            files.insert(path);
        } else if kind.is_dir() {
            collect_skill_files(&path, depth + 1, files);
        }
        if files.len() >= MAX_SKILLS {
            break;
        }
    }
}

fn skill_metadata(text: &str) -> String {
    let Some(frontmatter) = text.strip_prefix("---") else {
        return String::new();
    };
    let Some((frontmatter, _)) = frontmatter.split_once("\n---") else {
        return String::new();
    };
    frontmatter
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("name:") || line.starts_with("description:") || line.starts_with("  ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_roots(h: Harness, roots: &[PathBuf]) -> Vec<PathBuf> {
    let home = paths::home();
    let mut out = match h {
        Harness::Claude => vec![home.join(".claude/settings.json")],
        Harness::Codex => vec![crate::harness::codex::home().join("config.toml")],
        Harness::Opencode => vec![home.join(".config/opencode/opencode.json")],
        Harness::Antigravity => vec![
            home.join(".gemini/settings.json"),
            home.join(".gemini/antigravity/mcp_config.json"),
        ],
        Harness::Pi => vec![home.join(".pi/agent/settings.json")],
    };
    for root in roots {
        out.extend([
            root.join(".mcp.json"),
            root.join(".claude/settings.json"),
            root.join(".claude/settings.local.json"),
            root.join("opencode.json"),
            root.join(".opencode/opencode.json"),
            root.join(".gemini/settings.json"),
            root.join(".pi/agent/settings.json"),
        ]);
    }
    out
}

fn mcp(h: Harness, roots: &[PathBuf]) -> (usize, usize) {
    let mut seen = HashSet::new();
    let mut servers = HashSet::new();
    let mut tokens = 0;
    for path in mcp_roots(h, roots) {
        if !path.is_file() || !seen.insert(paths::key(&path)) {
            continue;
        }
        let Some(text) = read_text(&path) else {
            continue;
        };
        let names = if path.extension().is_some_and(|e| e == "toml") {
            toml::from_str::<toml::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("mcp_servers")
                        .or_else(|| v.get("mcpServers"))
                        .and_then(toml::Value::as_table)
                        .map(|t| t.keys().cloned().collect::<Vec<_>>())
                })
                .unwrap_or_default()
        } else {
            serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("mcpServers")
                        .or_else(|| v.get("mcp"))
                        .and_then(serde_json::Value::as_object)
                        .map(|o| o.keys().cloned().collect::<Vec<_>>())
                })
                .unwrap_or_default()
        };
        tokens += estimate_tokens(&names.join(" "));
        servers.extend(names);
    }
    (servers.len(), tokens)
}

fn read_text(path: &Path) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Regla rápida de producto: aproximadamente un token por cada 3.5 caracteres.
pub fn estimate_tokens(text: &str) -> usize {
    estimate_tokens_chars(text.chars().count())
}

fn estimate_tokens_chars(chars: usize) -> usize {
    chars.div_ceil(7).saturating_mul(2)
}
