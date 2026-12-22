//! Crypto IPC commands — public key operations only
//! Private keys NEVER cross the IPC boundary.

use tauri::State;
use crate::state::AppState;
use crate::error::VeilError;

/// Get fingerprint for verification UI
#[tauri::command]
pub async fn fingerprint(key_hex: Option<String>, state: State<'_, AppState>) -> Result<String, VeilError> {
    let key_hex = match key_hex {
        Some(key) => key,
        None => {
            let identity = state.get_or_restore_identity().await;
            let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
            identity.identity_key_public.clone()
        }
    };
    let key_bytes = hex::decode(&key_hex).map_err(|_| VeilError::InvalidInput("Invalid key".into()))?;
    use ring::digest;
    let hash = digest::digest(&digest::SHA256, &key_bytes);
    // Format as groups of 8 hex chars for readability
    let hex_str = hex::encode(hash.as_ref());
    let formatted = hex_str
        .chars()
        .collect::<Vec<char>>()
        .chunks(8)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(formatted)
}
