//! Último dato bueno de las consultas caras, en `<datos>/usage/<agente>.json`:
//! sobrevive a los reinicios de claunch (agy solo se consulta a petición).
//! El `usage.json` de Claude es otro archivo y no cambia (lo comparten las
//! ventanas de la 0.4).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::AgentUsage;
use crate::harness::Harness;

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    saved_ms: i64,
    usage: AgentUsage,
}

fn path(dir: &Path, h: Harness) -> PathBuf {
    dir.join(format!("{}.json", h.id()))
}

/// Guarda el dato del agente. El llamador decide qué guarda: nunca credenciales,
/// argv ni datos de la cuenta (el workspace de opencode no llega aquí).
pub(super) fn save(dir: &Path, u: &AgentUsage, now: i64) {
    let file = Saved {
        version: VERSION,
        saved_ms: now,
        usage: u.clone(),
    };
    let r = serde_json::to_vec(&file)
        .map_err(anyhow::Error::from)
        .and_then(|b| crate::util::write_atomic(&path(dir, u.harness), &b));
    if let Err(e) = r {
        crate::warn_log!(
            "límites de {}: no se pudo guardar el último dato: {e}",
            u.harness.label()
        );
    }
}

/// Olvida el último dato (ya no vale: p. ej. se cerró la sesión de OpenCode Console).
pub(super) fn clear(dir: &Path, h: Harness) {
    let _ = std::fs::remove_file(path(dir, h));
}

/// Último dato guardado del agente. Otra versión del archivo, o uno ilegible, no cuenta.
pub(super) fn load(dir: &Path, h: Harness) -> Option<AgentUsage> {
    let bytes = std::fs::read(path(dir, h)).ok()?;
    let file: Saved = serde_json::from_slice(&bytes).ok()?;
    (file.version == VERSION && file.usage.harness == h).then_some(file.usage)
}

#[cfg(test)]
mod tests {
    use super::super::{Source, Window};
    use super::*;

    #[test]
    fn roundtrips_and_ignores_other_versions() {
        let dir = std::env::temp_dir()
            .join("claunch-tests")
            .join(format!("limites-datos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load(&dir, Harness::Antigravity).is_none());
        let w = Window {
            label: "Modelos · semana".into(),
            short: "semana".into(),
            pct: Some(70.0),
            resets_ms: Some(5),
            active: true,
            limited: false,
            rank: 2,
        };
        let u = AgentUsage {
            windows: vec![w],
            ..AgentUsage::empty(Harness::Antigravity, Source::AgentCli, 1)
        };
        save(&dir, &u, 2);
        assert_eq!(load(&dir, Harness::Antigravity), Some(u.clone()));
        // El archivo de un agente no vale para otro.
        std::fs::copy(
            path(&dir, Harness::Antigravity),
            path(&dir, Harness::Opencode),
        )
        .unwrap();
        assert!(load(&dir, Harness::Opencode).is_none());
        let text = std::fs::read_to_string(path(&dir, Harness::Antigravity)).unwrap();
        std::fs::write(
            path(&dir, Harness::Antigravity),
            text.replace("\"version\":1", "\"version\":2"),
        )
        .unwrap();
        assert!(load(&dir, Harness::Antigravity).is_none());
        std::fs::write(path(&dir, Harness::Antigravity), "basura").unwrap();
        assert!(load(&dir, Harness::Antigravity).is_none());
        save(&dir, &u, 3);
        clear(&dir, Harness::Antigravity);
        assert!(load(&dir, Harness::Antigravity).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
