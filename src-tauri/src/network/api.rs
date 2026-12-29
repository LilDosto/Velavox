//! Supabase REST API client
//! 
//! SECURITY INVARIANTS:
//! - Authorization header uses anon key + user JWT — never exposes service role key
//! - Request bodies contain only ciphertext, never plaintext message content
//! - Logs NEVER include request bodies, tokens, or any ciphertext

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, warn};
use crate::error::{VeilError, VeilResult};
use crate::config;

#[derive(Clone)]
pub struct ApiClient {
    client: Client,
    base_url: String,
    anon_key: String,
    access_token: Option<String>,
    active_proxy: Option<String>,
}

/// Upper bound for one control-plane REST/auth request. A send must fail fast
/// with a typed error instead of hanging for the old 30 s (and two sequential
/// calls then looked like a ~60 s freeze in the UI).
pub const API_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// TCP/TLS connect budget — a dead network path fails before any request body
/// is even sent.
pub const API_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Storage object transfers (encrypted file upload/download) legitimately take
/// longer than a JSON control-plane call; they opt into this per request.
pub const STORAGE_TRANSFER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Per-attempt timeout for probing storage download endpoints so fallback chains
/// never block the UI for multiple 120s windows.
pub const STORAGE_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Content type for a storage object path. `avatars`/`banners` buckets only
/// accept image MIME types, so uploads that are stored as images must declare
/// the real one; anything else stays a generic binary blob.
fn content_type_for_path(path: &str) -> &'static str {
    match std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AuthResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub user: SupabaseUser,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SupabaseUser {
    pub id: String,
    pub email: Option<String>,
    pub created_at: String,
}

impl ApiClient {
    pub fn build_http_client(proxy_url: Option<&str>) -> VeilResult<Client> {
        let mut builder = Client::builder()
            // No single request may silently consume a minute of the UI's time.
            // connect_timeout covers a black-holed TCP/TLS handshake; timeout
            // covers a server that accepted the request but never answers.
            .connect_timeout(API_CONNECT_TIMEOUT)
            .timeout(API_REQUEST_TIMEOUT)
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .connection_verbose(false); // No verbose logging — prevents token leakage

        if let Some(proxy_str) = proxy_url {
            let trimmed = proxy_str.trim();
            if !trimmed.is_empty() {
                let proxy = reqwest::Proxy::all(trimmed).map_err(VeilError::NetworkError)?;
                builder = builder.proxy(proxy);
            }
        }

        builder.build().map_err(VeilError::NetworkError)
    }

    pub fn new() -> Self {
        let base_url = config::var("VEILANON_SUPABASE_URL").unwrap_or_default();
        let anon_key = config::var("VEILANON_SUPABASE_ANON_KEY")
            .unwrap_or_default();

        let client = Self::build_http_client(None)
            .expect("Failed to build HTTP client");

        Self {
            client,
            base_url,
            anon_key,
            access_token: None,
            active_proxy: None,
        }
    }

    pub fn apply_proxy(&mut self, proxy_url: Option<&str>) -> VeilResult<()> {
        let client = Self::build_http_client(proxy_url)?;
        self.client = client;
        self.active_proxy = proxy_url.map(|s| s.to_string());
        Ok(())
    }

    #[allow(dead_code)]
    pub fn get_active_proxy(&self) -> Option<&str> {
        self.active_proxy.as_deref()
    }

    pub fn set_access_token(&mut self, token: String) {
        self.access_token = Some(token);
    }

    pub fn clear_token(&mut self) {
        self.access_token = None;
    }

    pub fn has_access_token(&self) -> bool {
        self.access_token.is_some()
    }

    pub fn current_access_token(&self) -> Option<String> {
        self.access_token.clone()
    }

    fn auth_header(&self) -> String {
        if let Some(token) = &self.access_token {
            format!("Bearer {}", token)
        } else {
            format!("Bearer {}", self.anon_key)
        }
    }

    /// Authenticate anonymously (username + passphrase, no email required)
    #[allow(dead_code)]
    pub async fn sign_in_anonymous(&self) -> VeilResult<AuthResponse> {
        let url = format!("{}/auth/v1/signup", self.base_url);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Content-Type", "application/json")
            // GoTrue anonymous sign-up: no email/password, empty data payload.
            .json(&serde_json::json!({
                "data": {},
                "gotrue_meta_security": {}
            }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        let auth: AuthResponse = resp.json().await?;
        debug!("Authentication successful"); // No token in log
        Ok(auth)
    }

    /// Sign in with deterministic internal email + password
    pub async fn sign_in_with_password(&self, email: &str, password: &str) -> VeilResult<AuthResponse> {
        let url = format!("{}/auth/v1/token?grant_type=password", self.base_url);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "email": email,
                "password": password,
                "gotrue_meta_security": {}
            }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        let auth: AuthResponse = resp.json().await?;
        debug!("GoTrue password sign-in successful");
        Ok(auth)
    }

    /// Sign up with deterministic internal email + password
    pub async fn sign_up_with_password(&self, email: &str, password: &str) -> VeilResult<AuthResponse> {
        self.sign_up_with_metadata(email, password, serde_json::json!({})).await
    }

    /// Sign up with deterministic internal email, password, and raw_user_meta_data
    /// (ensures Postgres handle_new_user() trigger seeds public.users with the real username/display_name).
    pub async fn sign_up_with_metadata(
        &self,
        email: &str,
        password: &str,
        metadata: serde_json::Value,
    ) -> VeilResult<AuthResponse> {
        let url = format!("{}/auth/v1/signup", self.base_url);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "email": email,
                "password": password,
                "data": metadata,
                "gotrue_meta_security": {}
            }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        let auth: AuthResponse = resp.json().await?;
        debug!("GoTrue password sign-up successful");
        Ok(auth)
    }

    /// Sign in with password or fall back to sign up if account doesn't exist yet
    #[allow(dead_code)]
    pub async fn sign_in_or_sign_up(&self, email: &str, password: &str) -> VeilResult<AuthResponse> {
        match self.sign_in_with_password(email, password).await {
            Ok(auth) => Ok(auth),
            Err(_) => self.sign_up_with_password(email, password).await,
        }
    }

    /// Exchange a stored refresh token for a fresh access token — reuses the
    /// SAME anonymous Supabase user instead of creating a new one on every
    /// app start (prevents MAU bloat and orphaned control-plane rows).
    pub async fn refresh_access_token(&self, refresh_token: &str) -> VeilResult<AuthResponse> {
        let url = format!("{}/auth/v1/token?grant_type=refresh_token", self.base_url);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "refresh_token": refresh_token,
                "gotrue_meta_security": {}
            }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        let auth: AuthResponse = resp.json().await?;
        debug!("Token refreshed"); // No token in log
        Ok(auth)
    }

    /// Update user password in Supabase GoTrue (authenticated session required)
    pub async fn update_user_password(&self, new_password: &str) -> VeilResult<()> {
        let url = format!("{}/auth/v1/user", self.base_url);
        let resp = self.client
            .put(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "password": new_password
            }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        debug!("GoTrue user password updated");
        Ok(())
    }

    /// Insert a row (ciphertext message, etc.)
    pub async fn insert<T: Serialize>(&self, table: &str, row: &T) -> VeilResult<()> {
        let url = format!("{}/rest/v1/{}", self.base_url, table);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .header("Prefer", "return=minimal")
            .json(row)
            .send()
            .await?;

        self.check_status(resp.status())?;
        Ok(())
    }

    /// Insert a row and require proof that it was written.
    ///
    /// Unlike [`insert`], this asks PostgREST for `return=representation`, so a
    /// 2xx response with zero rows (row filtered by an RLS `WITH CHECK`, or
    /// swallowed by a trigger) is distinguishable from a real write. Callers
    /// get the number of rows the server actually wrote.
    pub async fn insert_checked<T: Serialize>(
        &self,
        table: &str,
        row: &T,
    ) -> VeilResult<usize> {
        let url = format!("{}/rest/v1/{}", self.base_url, table);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .header("Prefer", "return=representation")
            .json(row)
            .send()
            .await?;

        // Read the body even on failure: PostgREST's `message`/`details` name
        // the real cause (e.g. `new row violates check constraint
        // "messages_iv_check"`), which the generic status mapping hides.
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            let reason = postgrest_reason(&body);
            warn!("POST {} rejected with {}: {}", table, status, reason);
            return Err(status_error(status.as_u16(), &reason));
        }
        let rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap_or_default();
        Ok(rows.len())
    }

    /// Upsert a row (merge-duplicates on conflict) — used for profiles,
    /// presence and memberships where the id is the natural key.
    pub async fn upsert<T: Serialize>(&self, table: &str, row: &T, on_conflict: &str) -> VeilResult<()> {
        let url = format!("{}/rest/v1/{}?on_conflict={}", self.base_url, table, on_conflict);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .header("Prefer", "resolution=merge-duplicates,return=minimal")
            .json(row)
            .send()
            .await?;

        self.check_status(resp.status())?;
        Ok(())
    }

    /// Query rows with filter
    pub async fn select<T: for<'de> Deserialize<'de>>(
        &self,
        table: &str,
        filter: &str,
        order: Option<&str>,
        limit: Option<u32>,
    ) -> VeilResult<Vec<T>> {
        let mut url = format!("{}/rest/v1/{}?{}", self.base_url, table, filter);
        if let Some(ord) = order {
            url.push_str(&format!("&order={}", ord));
        }
        if let Some(lim) = limit {
            url.push_str(&format!("&limit={}", lim.min(500)));
        }

        let resp = self.client
            .get(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Accept", "application/json")
            .send()
            .await?;

        // Deliberately no 401→anon-key retry here: the restrictive-RLS migration
        // (20260820210000) revoked all table grants from `anon`, so an anon
        // retry can never succeed for reads and would silently mask expired
        // tokens as "no rows". Without a token, auth_header() already sends
        // the anon key on the first attempt, keeping offline preview working.

        self.check_status(resp.status())?;
        let items: Vec<T> = resp.json().await?;
        Ok(items)
    }

    /// Soft delete — sets deleted_at
    #[allow(dead_code)] // delete sync lands next
    pub async fn soft_delete(&self, table: &str, id: &str) -> VeilResult<()> {
        let url = format!("{}/rest/v1/{}?id=eq.{}", self.base_url, table, id);
        let resp = self.client
            .patch(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "deleted_at": chrono::Utc::now() }))
            .send()
            .await?;

        self.check_status(resp.status())?;
        Ok(())
    }

    /// Update rows matching a filter (tombstones, statuses, friendship accept).
    pub async fn update(
        &self,
        table: &str,
        filter: &str,
        patch: &serde_json::Value,
    ) -> VeilResult<()> {
        let url = format!("{}/rest/v1/{}?{}", self.base_url, table, filter);
        let resp = self.client
            .patch(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .header("Prefer", "return=minimal")
            .json(patch)
            .send()
            .await?;
        self.check_status(resp.status())?;
        Ok(())
    }

    /// Upload an opaque (already encrypted) blob to Supabase Storage.
    /// Paths are namespaced: `files/{channel}/{fileId}` — plaintext filenames
    /// never reach the server.
    ///
    /// Retry policy (deliberately narrow):
    /// * `401` — the JWT is expired. Re-sending the *same* token (as POST or as a
    ///   PUT fallback) can never succeed, so this fails fast with
    ///   [`VeilError::Unauthenticated`] and logs the real status; the caller is
    ///   expected to refresh the Supabase session and retry. (The refresh itself
    ///   lives in `commands::auth` because it needs the persisted refresh token —
    ///   this client only holds an access token.)
    /// * `403` — bucket/policy denial. Never retried, never downgraded to a PUT
    ///   fallback: the same headers would be rejected again.
    /// * `404` / `405` / `501` — the deployment does not accept `POST` for this
    ///   object route, so one `PUT` fallback is attempted.
    /// * anything else — final (the real status is logged).
    ///
    /// All storage requests keep the long [`STORAGE_TRANSFER_TIMEOUT`] (an
    /// encrypted file upload is not a control-plane call).
    pub async fn upload_blob(&self, path: &str, bytes: impl Into<bytes::Bytes>) -> VeilResult<()> {
        let url = format!("{}/storage/v1/object/{}", self.base_url, path);
        // The `avatars`/`banners` buckets only accept image/* MIME types, so the
        // content type must match the file, not the generic octet-stream.
        let content_type = content_type_for_path(path);
        // Ref-counted zero-copy buffer shared across POST and optional PUT fallback.
        let payload: bytes::Bytes = bytes.into();

        let resp = self
            .storage_write(reqwest::Method::POST, &url, content_type, payload.clone())
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }

        if storage_write_fallback(status.as_u16()) {
            let put_resp = self
                .storage_write(reqwest::Method::PUT, &url, content_type, payload)
                .await?;
            let put_status = put_resp.status();
            if put_status.is_success() {
                return Ok(());
            }
            let reason = postgrest_reason(&put_resp.text().await.unwrap_or_default());
            warn!(
                "Storage upload failed for {}: POST {} then PUT {} ({})",
                path, status, put_status, reason
            );
            return Err(status_error(put_status.as_u16(), &reason));
        }

        // Never retried here (see the retry policy above); just report the truth.
        let reason = postgrest_reason(&resp.text().await.unwrap_or_default());
        warn!(
            "Storage upload failed for {} with status {} ({})",
            path, status, reason
        );
        Err(status_error(status.as_u16(), &reason))
    }

    /// One storage write attempt. Every call carries the long transfer timeout.
    /// Uses `bytes::Bytes` directly (zero-copy `reqwest::Body`) to avoid duplicating
    /// multi-megabyte encrypted attachments in RAM.
    async fn storage_write(
        &self,
        method: reqwest::Method,
        url: &str,
        content_type: &str,
        bytes: bytes::Bytes,
    ) -> VeilResult<reqwest::Response> {
        let request = if method == reqwest::Method::PUT {
            self.client.put(url)
        } else {
            self.client.post(url)
        };
        let resp = request
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", content_type)
            .header("x-upsert", "true")
            .body(bytes)
            .timeout(STORAGE_TRANSFER_TIMEOUT)
            .send()
            .await?;
        Ok(resp)
    }

    /// Download an opaque blob from Supabase Storage.
    /// Supports public buckets (avatars, banners, space icons) and authenticated buckets.
    pub async fn download_blob(&self, path: &str) -> VeilResult<Vec<u8>> {
        let clean_path = path.trim_start_matches('/');
        let has_token = self.access_token.as_deref().is_some_and(|t| !t.is_empty());

        let mut endpoints: Vec<String> = Vec::with_capacity(3);
        if has_token {
            endpoints.push(format!("{}/storage/v1/object/authenticated/{}", self.base_url, clean_path));
        }
        endpoints.push(format!("{}/storage/v1/object/public/{}", self.base_url, clean_path));
        endpoints.push(format!("{}/storage/v1/object/{}", self.base_url, clean_path));

        let mut last_err: Option<VeilError> = None;
        for (idx, url) in endpoints.iter().enumerate() {
            let timeout = if idx == 0 { STORAGE_TRANSFER_TIMEOUT } else { STORAGE_PROBE_TIMEOUT };
            let resp = self.client
                .get(url)
                .header("apikey", &self.anon_key)
                .header("Authorization", self.auth_header())
                .timeout(timeout)
                .send()
                .await;

            match resp {
                Ok(r) if r.status().is_success() => {
                    return Ok(r.bytes().await?.to_vec());
                }
                Ok(r) if matches!(r.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                    // Propagate auth failures immediately so the caller can refresh the JWT.
                    if idx == 0 || !has_token {
                        return Err(VeilError::Unauthenticated);
                    }
                    last_err = Some(VeilError::Unauthenticated);
                }
                Ok(r) => {
                    last_err = self.check_status(r.status()).err();
                }
                Err(e) => {
                    last_err = Some(VeilError::NetworkError(e));
                }
            }
        }

        Err(last_err.unwrap_or_else(|| VeilError::InvalidInput("file not found".into())))
    }

    /// Delete a blob from Supabase Storage.
    pub async fn delete_blob(&self, path: &str) -> VeilResult<()> {
        let clean_path = path.trim_start_matches('/');
        let url = format!("{}/storage/v1/object/{}", self.base_url, clean_path);
        let resp = self.client
            .delete(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .send()
            .await?;
        self.check_status(resp.status())?;
        Ok(())
    }

    /// Call a Supabase Edge Function / PostgRPC function (RPC).
    /// Used for SECURITY DEFINER functions that bypass RLS (e.g. create_dm_channel).
    #[allow(dead_code)]
    pub async fn rpc<T: for<'de> Deserialize<'de>>(
        &self,
        function_name: &str,
        params: &serde_json::Value,
    ) -> VeilResult<T> {
        let url = format!("{}/rest/v1/rpc/{}", self.base_url, function_name);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .json(params)
            .send()
            .await?;

        self.check_status(resp.status())?;
        let result: T = resp.json().await?;
        Ok(result)
    }

    /// Call a Supabase RPC that returns no value (void).
    pub async fn rpc_void(
        &self,
        function_name: &str,
        params: &serde_json::Value,
    ) -> VeilResult<()> {
        let url = format!("{}/rest/v1/rpc/{}", self.base_url, function_name);
        let resp = self.client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .header("Content-Type", "application/json")
            .header("Prefer", "return=minimal")
            .json(params)
            .send()
            .await?;

        self.check_status(resp.status())?;
        Ok(())
    }

    /// Invoke a Supabase Edge Function (`POST {base_url}/functions/v1/{function_name}`)
    /// authenticated with the current user's Bearer JWT + `apikey`.
    /// Never falls back to the anon key; requires an active user session.
    pub async fn invoke_function<T: for<'de> Deserialize<'de>>(
        &self,
        function_name: &str,
        body: &serde_json::Value,
    ) -> VeilResult<T> {
        let token = self
            .access_token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or(VeilError::Unauthenticated)?;
        if self.base_url.is_empty() || self.anon_key.is_empty() {
            return Err(VeilError::NotConfigured(
                "Sunucu bağlantısı yapılandırılmamış.".into(),
            ));
        }

        let url = format!(
            "{}/functions/v1/{}",
            self.base_url.trim_end_matches('/'),
            function_name.trim_start_matches('/')
        );
        let resp = self
            .client
            .post(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await?;

        self.check_status(resp.status())?;
        let result: T = resp.json().await?;
        Ok(result)
    }

    /// Generic authenticated Edge Function call with an arbitrary method/path
    /// (used by the bot platform UI: `/bots`, `/servers/:id/commands`, …).
    pub async fn invoke_function_request(
        &self,
        function_name: &str,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> VeilResult<serde_json::Value> {
        let token = self
            .access_token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or(VeilError::Unauthenticated)?;
        if self.base_url.is_empty() || self.anon_key.is_empty() {
            return Err(VeilError::NotConfigured(
                "Sunucu bağlantısı yapılandırılmamış.".into(),
            ));
        }

        let base_trimmed = self.base_url.trim_end_matches('/');
        let base_parsed = url::Url::parse(base_trimmed)
            .map_err(|_| VeilError::NotConfigured("Geçersiz sunucu adresi.".into()))?;
        let clean_fn = function_name.trim().trim_matches('/');
        if clean_fn.is_empty() || clean_fn.contains('/') || clean_fn.contains("..") {
            return Err(VeilError::InvalidInput("Geçersiz fonksiyon adı.".into()));
        }
        let normalized_path = if path.starts_with('/') { path.to_string() } else { format!("/{}", path) };
        let url_str = format!("{}/functions/v1/{}{}", base_trimmed, clean_fn, normalized_path);
        let parsed_url = url::Url::parse(&url_str)
            .map_err(|_| VeilError::InvalidInput("Geçersiz fonksiyon URL'si.".into()))?;
        let expected_prefix = format!("/functions/v1/{clean_fn}");
        if parsed_url.origin() != base_parsed.origin()
            || !(parsed_url.path() == expected_prefix
                || parsed_url.path().starts_with(&format!("{expected_prefix}/")))
        {
            return Err(VeilError::InvalidInput("Fonksiyon yolu sınırı aşıldı.".into()));
        }
        let url = parsed_url.to_string();
        let http_method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())
            .map_err(|_| VeilError::InvalidInput("Geçersiz HTTP metodu".into()))?;

        let mut request = self
            .client
            .request(http_method, &url)
            .header("apikey", &self.anon_key)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json");
        if let Some(payload) = body {
            request = request.json(payload);
        }

        let resp = request.send().await?;
        self.check_status(resp.status())?;
        if resp.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(serde_json::Value::Null);
        }
        let text = resp.text().await.unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&text).map_err(|_| VeilError::SerializationError)
    }

    /// Delete rows matching a filter (device revocation, account cleanup).
    pub async fn delete(&self, table: &str, filter: &str) -> VeilResult<()> {
        let url = format!("{}/rest/v1/{}?{}", self.base_url, table, filter);
        let resp = self.client
            .delete(&url)
            .header("apikey", &self.anon_key)
            .header("Authorization", self.auth_header())
            .send()
            .await?;
        self.check_status(resp.status())?;
        Ok(())
    }

    fn check_status(&self, status: StatusCode) -> VeilResult<()> {
        match status.as_u16() {
            200..=299 => Ok(()),
            400 => Err(VeilError::InvalidInput("Geçersiz istek veya hatalı giriş bilgileri.".into())),
            401 => Err(VeilError::Unauthenticated),
            403 => Err(VeilError::PermissionDenied),
            429 => Err(VeilError::RateLimitError),
            s => {
                error!("Server returned status {}", s);
                Err(VeilError::ServerError { code: s })
            }
        }
    }
}

/// Short reason extracted from a PostgREST error body
/// (`{"code":"23514","message":"...","details":"..."}`).
///
/// `details` is deliberately dropped: for a check violation PostgREST echoes
/// the whole failing row, which contains ciphertext — logs must never carry it.
pub(crate) fn postgrest_reason(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return String::new();
    };
    let part = |key: &str| value.get(key).and_then(|v| v.as_str()).unwrap_or("").trim();
    let (code, message) = (part("code"), part("message"));
    let mut out = String::new();
    if !code.is_empty() {
        out.push_str(code);
        out.push_str(": ");
    }
    out.push_str(message);
    out.chars().take(200).collect()
}

/// Storage verb fallback policy: only when the server says the `POST` route or
/// method itself is unsupported. `401` (expired JWT) and `403` (bucket policy)
/// must never be retried — repeating the same request cannot change the answer,
/// and a blind `PUT` retry just doubled the failed transfer.
fn storage_write_fallback(status: u16) -> bool {
    matches!(status, 404 | 405 | 501)
}

/// Same mapping as [`ApiClient::check_status`], but carries the server's own
/// explanation into the 400 (validation/constraint) case.
pub(crate) fn status_error(status: u16, reason: &str) -> VeilError {
    match status {
        400 if !reason.is_empty() => {
            VeilError::InvalidInput(format!("Sunucu isteği reddetti (400): {reason}"))
        }
        400 => VeilError::InvalidInput("Geçersiz istek veya hatalı giriş bilgileri.".into()),
        401 => VeilError::Unauthenticated,
        403 => VeilError::PermissionDenied,
        409 if reason.starts_with("23505") => VeilError::DuplicateConflict,
        409 if reason.starts_with("23503") => VeilError::ForeignKeyViolation,
        429 => VeilError::RateLimitError,
        s => VeilError::ServerError { code: s },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_upload_never_retries_auth_failures() {
        // 401 (expired JWT) and 403 (bucket policy) must fail fast: a blind
        // POST→PUT retry used to burn a second 120 s transfer and log a useless
        // "400" instead of the real status.
        assert!(!storage_write_fallback(401));
        assert!(!storage_write_fallback(403));
    }

    #[test]
    fn storage_upload_falls_back_only_when_the_verb_is_unsupported() {
        for status in [404u16, 405, 501] {
            assert!(storage_write_fallback(status), "status {status} should retry");
        }
        for status in [200u16, 201, 400, 409, 413, 415, 429, 500, 502, 503] {
            assert!(!storage_write_fallback(status), "status {status} should not retry");
        }
    }

    #[test]
    fn timeouts_keep_control_plane_fast_and_storage_transfers_long() {
        // Control-plane calls fail fast; storage transfers keep their own budget.
        assert_eq!(API_REQUEST_TIMEOUT, std::time::Duration::from_secs(10));
        assert_eq!(API_CONNECT_TIMEOUT, std::time::Duration::from_secs(5));
        assert_eq!(STORAGE_TRANSFER_TIMEOUT, std::time::Duration::from_secs(120));
    }

    #[test]
    fn status_409_distinguishes_23505_duplicate_from_23503_fk() {
        let dup_reason = postgrest_reason(
            r#"{"code":"23505","message":"duplicate key value violates unique constraint"}"#,
        );
        assert!(matches!(
            status_error(409, &dup_reason),
            VeilError::DuplicateConflict
        ));

        let fk_reason = postgrest_reason(
            r#"{"code":"23503","message":"insert or update on table \"messages\" violates foreign key constraint"}"#,
        );
        assert!(matches!(
            status_error(409, &fk_reason),
            VeilError::ForeignKeyViolation
        ));

        assert!(matches!(
            status_error(409, ""),
            VeilError::ServerError { code: 409 }
        ));
    }
}
