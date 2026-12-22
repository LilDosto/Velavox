//! Bot platform IPC bridge — forwards strictly validated Edge Function
//! requests from the webview (which has no Supabase credentials of its own).

use tauri::State;

use crate::error::{VeilError, VeilResult};
use crate::state::AppState;

const ALLOWED_BOT_FUNCTIONS: &[&str] = &["bot-api"];
const ALLOWED_HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE"];

pub(crate) fn validate_bot_function_name(function_name: Option<&str>) -> VeilResult<&'static str> {
    let raw = function_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("bot-api");
    ALLOWED_BOT_FUNCTIONS
        .iter()
        .copied()
        .find(|allowed| *allowed == raw)
        .ok_or_else(|| VeilError::InvalidInput("İzin verilmeyen fonksiyon adı.".into()))
}

pub(crate) fn validate_bot_http_method(method: &str) -> VeilResult<String> {
    let upper = method.trim().to_ascii_uppercase();
    if ALLOWED_HTTP_METHODS.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(VeilError::InvalidInput("İzin verilmeyen HTTP metodu.".into()))
    }
}

pub(crate) fn validate_bot_api_path(path: &str) -> VeilResult<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return Err(VeilError::InvalidInput("Geçersiz bot API yolu.".into()));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(VeilError::InvalidInput("Geçersiz kontrol karakteri.".into()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains('\\')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.contains("..")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || trimmed.starts_with("//")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return Err(VeilError::InvalidInput("Geçersiz bot API yolu.".into()));
    }
    let normalized = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    if normalized.starts_with("//") {
        return Err(VeilError::InvalidInput("Geçersiz bot API yolu.".into()));
    }
    Ok(normalized)
}

/// Flat arguments so the webview can call
/// `invoke('bot_api_request', { functionName, method, path, body })`.
#[tauri::command]
pub async fn bot_api_request(
    function_name: Option<String>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
    state: State<'_, AppState>,
) -> VeilResult<serde_json::Value> {
    let name = validate_bot_function_name(function_name.as_deref())?;
    let http_method = validate_bot_http_method(&method)?;
    let safe_path = validate_bot_api_path(&path)?;
    let api = state.network.read().await.api_snapshot();
    api.invoke_function_request(name, &http_method, &safe_path, body.as_ref())
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_api_rejects_disallowed_functions_methods_and_traversal() {
        assert_eq!(validate_bot_function_name(None).unwrap(), "bot-api");
        assert_eq!(validate_bot_function_name(Some("bot-api")).unwrap(), "bot-api");
        assert!(validate_bot_function_name(Some("livekit-token")).is_err());
        assert!(validate_bot_function_name(Some("../rest/v1")).is_err());

        assert_eq!(validate_bot_http_method("post").unwrap(), "POST");
        assert!(validate_bot_http_method("TRACE").is_err());
        assert!(validate_bot_http_method("CONNECT").is_err());

        assert_eq!(validate_bot_api_path("/bots").unwrap(), "/bots");
        assert_eq!(validate_bot_api_path("servers/123/commands?limit=10").unwrap(), "/servers/123/commands?limit=10");
        assert!(validate_bot_api_path("/../../rest/v1/users").is_err());
        assert!(validate_bot_api_path("/%2e%2e/rest/v1/users").is_err());
        assert!(validate_bot_api_path("//evil.com/x").is_err());
        assert!(validate_bot_api_path("https://evil.com/x").is_err());
        assert!(validate_bot_api_path("/bots\\..\\rest").is_err());
        assert!(validate_bot_api_path("/bots#frag").is_err());
    }
}
