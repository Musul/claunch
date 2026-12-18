//! Traducción de presentación optativa para respuestas completas del chat.
//! Las credenciales se leen del entorno y nunca se guardan en la configuración.

use anyhow::{Context, bail};
use serde_json::Value;
use std::time::Duration;

const GOOGLE_KEY_ENV: &str = "CLAUNCH_GOOGLE_TRANSLATE_API_KEY";
const MAX_TRANSLATION_BYTES: usize = 24 * 1024;

pub fn translate_response(
    provider: Option<&str>,
    locale: &str,
    text: &str,
) -> anyhow::Result<String> {
    if text.trim().is_empty() {
        bail!("la respuesta está vacía");
    }
    if text.len() > MAX_TRANSLATION_BYTES {
        bail!("la respuesta supera el límite local de traducción (24 KiB)");
    }
    let target = google_target_locale(locale)?;
    match provider.unwrap_or("google") {
        "google" => google_translate(&target, text),
        other => bail!("proveedor de traducción no compatible: {other}"),
    }
}

/// Conserva los subcódigos regionales/script que el proveedor pueda soportar
/// (por ejemplo, `zh-TW`) en vez de reducir silenciosamente `es-VE` a `es`.
fn google_target_locale(locale: &str) -> anyhow::Result<String> {
    let locale = locale.trim();
    if locale.len() > 35 {
        bail!("la etiqueta de idioma destino supera 35 caracteres");
    }
    let parts: Vec<_> = locale.split(['-', '_']).collect();
    let Some(language) = parts.first().copied() else {
        bail!("configura un idioma destino válido");
    };
    if !(2..=3).contains(&language.len())
        || !language.bytes().all(|byte| byte.is_ascii_alphabetic())
        || parts.iter().skip(1).any(|part| {
            !(2..=8).contains(&part.len()) || !part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    {
        bail!("la etiqueta de idioma destino no es válida");
    }
    let mut normalized = vec![language.to_ascii_lowercase()];
    for part in parts.iter().skip(1) {
        let value = if part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            let first = chars.next().unwrap_or_default().to_ascii_uppercase();
            format!("{first}{}", chars.as_str().to_ascii_lowercase())
        } else if (part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_alphabetic()))
            || (part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            part.to_ascii_uppercase()
        } else {
            part.to_ascii_lowercase()
        };
        normalized.push(value);
    }
    Ok(normalized.join("-"))
}

fn google_translate(target: &str, text: &str) -> anyhow::Result<String> {
    let key = std::env::var(GOOGLE_KEY_ENV)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .context(format!("falta la variable {GOOGLE_KEY_ENV}"))?;
    let (protected, parts) = protect_code_and_urls(text);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent(concat!("claunch/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    // Google recomienda enviar la clave en el header para no exponerla en URLs.
    let body = serde_json::to_vec(&serde_json::json!({
        "q": protected,
        "target": target,
        "format": "text"
    }))?;
    let response = agent
        .post("https://translation.googleapis.com/language/translate/v2")
        .header("x-goog-api-key", &key)
        .header("Content-Type", "application/json; charset=utf-8")
        .send(body)
        .map_err(|_| anyhow::anyhow!("no se pudo conectar con Google Cloud Translation"))?;
    if response.status().as_u16() != 200 {
        bail!(
            "Google Cloud Translation respondió HTTP {}",
            response.status().as_u16()
        );
    }
    let mut response = response;
    let body = response
        .body_mut()
        .with_config()
        .limit(128 * 1024)
        .read_to_string()
        .context("respuesta ilegible de Google Cloud Translation")?;
    let value: Value = serde_json::from_str(&body).context("JSON de traducción ilegible")?;
    let translated = value
        .pointer("/data/translations/0/translatedText")
        .and_then(Value::as_str)
        .context("Google no devolvió translatedText")?;
    let translated = decode_basic_html_entities(translated);
    restore_protected(&translated, &parts)
}

fn decode_basic_html_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}

/// Sustituye bloques/código en línea y URLs antes de llamar al traductor.
/// Solo restaura marcadores generados por esta llamada.
fn protect_code_and_urls(input: &str) -> (String, Vec<(String, String)>) {
    let mut output = String::with_capacity(input.len());
    let mut parts = Vec::new();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut i = 0;
    let mut next = 0usize;
    while i < input.len() {
        let rest = &input[i..];
        let span = if rest.starts_with("```") {
            rest[3..].find("```").map(|end| (3 + end + 3, true))
        } else if rest.starts_with('`') {
            rest[1..].find('`').map(|end| (1 + end + 1, true))
        } else if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let mut end = end;
            while end > 0 && matches!(rest.as_bytes()[end - 1], b'.' | b',' | b')' | b']' | b'}') {
                end -= 1;
            }
            (end > 0).then_some((end, true))
        } else if rest.starts_with("~/")
            || rest.starts_with("./")
            || rest.starts_with("../")
            || (rest.starts_with('/')
                && input[..i]
                    .chars()
                    .next_back()
                    .is_none_or(|c| c.is_whitespace() || "([\"'".contains(c)))
            || (rest.len() > 3
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':'
                && matches!(rest.as_bytes()[2], b'\\' | b'/'))
        {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let mut end = end;
            while end > 0 && matches!(rest.as_bytes()[end - 1], b'.' | b',' | b')' | b']' | b'}') {
                end -= 1;
            }
            (end > 0).then_some((end, true))
        } else {
            None
        };
        if let Some((end, _)) = span {
            if end > 0 {
                let token = format!("CLAUNCHKEEP{nonce}{next:04}TOKEN");
                parts.push((token.clone(), rest[..end].to_string()));
                output.push_str(&token);
                i += end;
                next += 1;
                continue;
            }
        }
        let ch = rest
            .chars()
            .next()
            .expect("i siempre está en un límite UTF-8");
        output.push(ch);
        i += ch.len_utf8();
    }
    (output, parts)
}

fn restore_protected(text: &str, parts: &[(String, String)]) -> anyhow::Result<String> {
    let mut restored = text.to_string();
    for (token, original) in parts {
        if restored.matches(token).count() != 1 {
            bail!("Google modificó un segmento protegido; se conserva el original");
        }
        restored = restored.replace(token, original);
    }
    Ok(restored)
}
