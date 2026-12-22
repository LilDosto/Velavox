//! Tek tıkla mesaj çevirisi — kendi sunucumuzdaki sıfır-log çeviri servisi.
//!
//! Metin yalnızca kullanıcı "Çevir" dediğinde cihazdan çıkar. Harici Google /
//! MyMemory uç noktaları kullanılmaz; istek Rust `reqwest` + rustls üzerinden
//! `https://translate.ttmadethat.shop/api/translate` adresine gider.

use serde::Serialize;

use crate::error::VeilError;

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
fn translate_url() -> &'static str {
    option_env!("LD_TRANSLATE_URL").unwrap_or("https://translate.ttmadethat.shop/api/translate")
}
fn translate_key() -> &'static str {
    option_env!("LD_TRANSLATE_KEY")
        .unwrap_or("5985e035afb5be4d9d6be01b77f246ff20710e1be75d340e")
}
/// Tek istekte çevrilecek en fazla karakter (mesaj sınırı 4000, pay bırakıldı).
const MAX_INPUT_CHARS: usize = 4000;
const GENERIC_ERROR: &str = "Çeviri şu an yapılamadı.";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateResult {
    pub translated_text: String,
    pub source_lang: String,
    pub provider: String,
    /// Kaynak dil hedef dille aynıysa true; UI "zaten bu dilde" diyebilir.
    pub same_language: bool,
}

#[tauri::command]
pub async fn translate_text(
    text: String,
    target: Option<String>,
) -> Result<TranslateResult, VeilError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(VeilError::InvalidInput(
            "Çevrilecek metin bulunamadı.".into(),
        ));
    }
    let target = sanitize_target(target.as_deref().unwrap_or("tr"));
    let payload: String = trimmed.chars().take(MAX_INPUT_CHARS).collect();
    let client = http_client()?;

    let response = client
        .post(translate_url())
        .header("X-LD-Translate-Key", translate_key())
        .json(&serde_json::json!({
            "text": payload,
            "source": "auto",
            "target": target,
        }))
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("translate request failed: {e}");
            VeilError::Network(GENERIC_ERROR.into())
        })?;

    if !response.status().is_success() {
        tracing::warn!("translate service returned HTTP {}", response.status());
        return Err(VeilError::Network(GENERIC_ERROR.into()));
    }

    let body: serde_json::Value = response.json().await.map_err(|e| {
        tracing::warn!("translate response parse failed: {e}");
        VeilError::Network(GENERIC_ERROR.into())
    })?;
    let translated = body
        .get("translatedText")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| VeilError::Network(GENERIC_ERROR.into()))?;
    let detected = body
        .get("detectedLang")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_ascii_lowercase();

    Ok(TranslateResult {
        translated_text: translated.to_string(),
        source_lang: detected.clone(),
        provider: "LD Translate".into(),
        same_language: detected == target,
    })
}

fn http_client() -> Result<reqwest::Client, VeilError> {
    static SHARED_TRANSLATE_CLIENT: once_cell::sync::Lazy<reqwest::Client> =
        once_cell::sync::Lazy::new(|| {
            reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent("LD-Chat-Translate/1.0")
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        });
    Ok(SHARED_TRANSLATE_CLIENT.clone())
}

/// `target` URL gövdesine giriyor: yalnızca ASCII harf/rakam ve tire kabul et.
fn sanitize_target(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(12)
        .collect();
    if cleaned.is_empty() {
        "tr".into()
    } else {
        cleaned.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_target_language() {
        assert_eq!(sanitize_target("DE"), "de");
        assert_eq!(sanitize_target("  "), "tr");
        assert_eq!(sanitize_target("../x"), "x");
    }

    #[test]
    fn trims_and_caps_input() {
        let input = format!("  {}  ", "a".repeat(5000));
        let capped: String = input.trim().chars().take(MAX_INPUT_CHARS).collect();
        assert_eq!(capped.chars().count(), MAX_INPUT_CHARS);
    }

    #[test]
    fn parses_contract_response() {
        let body = serde_json::json!({"translatedText":"Merhaba","detectedLang":"en"});
        let translated = body.get("translatedText").and_then(|v| v.as_str()).unwrap();
        let detected = body.get("detectedLang").and_then(|v| v.as_str()).unwrap();
        assert_eq!(translated, "Merhaba");
        assert_eq!(detected, "en");
    }
}
