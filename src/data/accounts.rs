//! Identidad de cuenta disponible en metadatos locales de algunos arneses.
//! Solo devuelve direcciones; nunca conserva ni registra credenciales.

use std::path::Path;

use base64::Engine;
use serde_json::Value;

use crate::config::Config;
use crate::harness::Harness;
use crate::paths;

pub fn email(cfg: &Config, harness: Harness) -> Option<String> {
    let value = match harness {
        Harness::Claude => {
            let path = paths::home().join(".claude.json");
            read_json(&path)?
                .pointer("/oauthAccount/emailAddress")?
                .as_str()?
                .to_owned()
        }
        Harness::Codex => codex_email(&cfg.harness_home(Harness::Codex))?,
        // Estos arneses no tienen una fuente local de identidad estable.
        Harness::Opencode | Harness::Antigravity | Harness::Pi => return None,
    };
    valid_email(&value).then_some(value)
}

fn read_json(path: &Path) -> Option<Value> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > 1_048_576 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn codex_email(home: &Path) -> Option<String> {
    let auth = read_json(&home.join("auth.json"))?;
    let jwt = auth.pointer("/tokens/id_token")?.as_str()?;
    let payload = jwt.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| {
            claims
                .pointer("/https://api.openai.com/profile/email")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            claims
                .pointer("/https://api.openai.com/profile")
                .and_then(|profile| profile.get("email"))
                .and_then(Value::as_str)
        })
        .map(str::to_owned)
}

fn valid_email(email: &str) -> bool {
    let email = email.trim();
    email.len() <= 254
        && !email.is_empty()
        && !email.chars().any(char::is_control)
        && email.contains('@')
}
