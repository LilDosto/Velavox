//! Shared proxy-aware HTTP connection pool for auxiliary outbound commands.
//!
//! Consolidates the per-module `reqwest::Client` statics into two shared pools
//! (redirects enabled / redirects disabled) so Velavox keeps only one set of
//! TLS root stores and idle HTTP/2 pools while preserving per-request timeouts,
//! User-Agents, `Policy::none()`, and dynamic Tor/WARP/SOCKS5 proxy changes.

use once_cell::sync::Lazy;
use std::sync::RwLock;
use std::time::Duration;

use crate::error::{VeilError, VeilResult};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const NO_REDIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const POOL_MAX_IDLE_PER_HOST: usize = 2;

struct HttpPool {
    default_client: reqwest::Client,
    no_redirect_client: reqwest::Client,
    active_proxy: Option<String>,
}

fn build_client(
    proxy_url: Option<&str>,
    connect_timeout: Duration,
    follow_redirects: bool,
) -> VeilResult<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST);

    if !follow_redirects {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }

    if let Some(proxy_str) = proxy_url {
        let trimmed = proxy_str.trim();
        if !trimmed.is_empty() {
            let proxy = reqwest::Proxy::all(trimmed).map_err(VeilError::NetworkError)?;
            builder = builder.proxy(proxy);
        }
    }

    builder.build().map_err(VeilError::NetworkError)
}

static POOL: Lazy<RwLock<HttpPool>> = Lazy::new(|| {
    let default_client = build_client(None, DEFAULT_CONNECT_TIMEOUT, true)
        .unwrap_or_else(|_| reqwest::Client::new());
    let no_redirect_client = build_client(None, NO_REDIRECT_CONNECT_TIMEOUT, false)
        .unwrap_or_else(|_| reqwest::Client::new());
    RwLock::new(HttpPool {
        default_client,
        no_redirect_client,
        active_proxy: None,
    })
});

/// Shared client with default redirect following and idle pool eviction.
pub fn client_default() -> reqwest::Client {
    POOL.read()
        .unwrap_or_else(|e| e.into_inner())
        .default_client
        .clone()
}

/// Shared client with `reqwest::redirect::Policy::none()` enforced.
pub fn client_no_redirect() -> reqwest::Client {
    POOL.read()
        .unwrap_or_else(|e| e.into_inner())
        .no_redirect_client
        .clone()
}

/// Rebuild both shared clients when the user's proxy configuration changes.
pub fn apply_proxy(proxy_url: Option<&str>) -> VeilResult<()> {
    let normalized = proxy_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let default_client = build_client(normalized.as_deref(), DEFAULT_CONNECT_TIMEOUT, true)?;
    let no_redirect_client =
        build_client(normalized.as_deref(), NO_REDIRECT_CONNECT_TIMEOUT, false)?;

    let mut guard = POOL.write().unwrap_or_else(|e| e.into_inner());
    guard.default_client = default_client;
    guard.no_redirect_client = no_redirect_client;
    guard.active_proxy = normalized;
    Ok(())
}

#[cfg(test)]
pub(crate) fn active_proxy() -> Option<String> {
    POOL.read()
        .unwrap_or_else(|e| e.into_inner())
        .active_proxy
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn apply_proxy_rebuilds_both_clients_and_resets() {
        let prev = active_proxy();
        apply_proxy(Some("socks5h://127.0.0.1:9050")).expect("apply socks5 proxy");
        assert_eq!(active_proxy().as_deref(), Some("socks5h://127.0.0.1:9050"));

        // Invalid scheme fails without corrupting the active pool.
        assert!(apply_proxy(Some("://bad-url")).is_err());
        assert_eq!(active_proxy().as_deref(), Some("socks5h://127.0.0.1:9050"));

        // Restore previous state so other tests stay isolated.
        apply_proxy(prev.as_deref()).expect("restore proxy");
        assert_eq!(active_proxy(), prev);
    }

    #[tokio::test]
    async fn client_no_redirect_preserves_policy_none() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf).await;
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = build_client(None, NO_REDIRECT_CONNECT_TIMEOUT, false).expect("build");
        let resp = client
            .get(format!("http://{addr}/start"))
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status().as_u16(), 302);
        let _ = server.await;
    }
}
