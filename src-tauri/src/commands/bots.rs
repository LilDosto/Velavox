//! Bot platform IPC bridge — forwards authenticated Edge Function requests
//! from the webview (which has no Supabase credentials of its own).

use tauri::State;

use crate::error::VeilResult;
use crate::state::AppState;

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
    let name = function_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "bot-api".to_string());
    let network = state.network.read().await;
    network
        .api
        .invoke_function_request(&name, &method, &path, body.as_ref())
        .await
}
