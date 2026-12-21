//! Operaciones Git locales usadas para anclar miembros de sets a ramas.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

pub fn local_branches(repo: &Path) -> anyhow::Result<Vec<String>> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(repo)
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .output()
        .with_context(|| format!("no se pudo ejecutar git en {}", repo.display()))?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let mut branches: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    branches.sort_by_key(|s| s.to_lowercase());
    Ok(branches)
}

pub fn current_branch(cwd: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(cwd)
        .args(["branch", "--show-current"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Salida corta de `git status --short --branch` acotada a 16 000 caracteres.
/// `None` si la carpeta no es un repositorio, git falla o no hay nada que contar.
pub fn status_short(repo: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(repo)
        .args(["status", "--short", "--branch"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let status: String = String::from_utf8_lossy(&output.stdout)
        .chars()
        .take(16_000)
        .collect();
    (!status.trim().is_empty()).then_some(status)
}

/// Busca una rama ya checkout en un worktree local. No cambia ningún checkout.
pub fn worktree_for_branch(repo: &Path, branch: &str) -> anyhow::Result<Option<PathBuf>> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .with_context(|| format!("no se pudo consultar worktrees en {}", repo.display()))?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let target = format!("refs/heads/{branch}");
    let mut path: Option<PathBuf> = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if line == format!("branch {target}") {
            if let Some(path) = path.take() {
                return Ok(Some(path));
            }
        } else if line.is_empty() {
            path = None;
        }
    }
    Ok(None)
}

/// Crea un worktree estable para la rama, conservando intacto el checkout del usuario.
pub fn ensure_branch_worktree(repo: &Path, branch: &str) -> anyhow::Result<PathBuf> {
    if let Some(path) = worktree_for_branch(repo, branch)? {
        return Ok(path);
    }
    if !local_branches(repo)?.iter().any(|b| b == branch) {
        bail!(
            "la rama local «{branch}» ya no existe en {}",
            repo.display()
        );
    }
    let canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let key = canonical.to_string_lossy();
    let path_hash = stable_hash(key.as_bytes());
    let branch_hash = stable_hash(branch.as_bytes());
    let slug: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let path = crate::paths::data_dir()
        .join("worktrees")
        .join(format!("{path_hash:016x}"))
        .join(format!("{}-{branch_hash:016x}", slug.trim_matches('-')));
    if path.exists() {
        bail!(
            "ya existe la ruta de worktree {}, pero Git no la reconoce",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let output = Command::new("git")
        .args(["-C"])
        .arg(repo)
        .arg("worktree")
        .arg("add")
        .arg("--")
        .arg(&path)
        .arg(branch)
        .output()
        .with_context(|| format!("no se pudo crear el worktree para «{branch}»"))?;
    if !output.status.success() {
        bail!(
            "no se pudo preparar «{branch}»: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(path)
}

fn stable_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
