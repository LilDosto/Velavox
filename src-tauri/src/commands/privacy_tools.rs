//! Privacy Tools & Security Diagnostics (active IPC surface)
//!
//! - k-Anonymity password leak verification (HaveIBeenPwned API)
//! - Malicious link scanner (Abuse.ch URLhaus)
//! - Privacy-preserving link previews with SSRF filtering
//! - Local proxy port probe

use ring::digest;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::error::{VeilError, VeilResult};

// ── Models ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PwnedCheckResponse {
    pub is_pwned: bool,
    pub breach_count: u32,
    #[serde(alias = "prefix")]
    pub hash_prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UrlScanResult {
    pub query_status: String,
    pub is_malicious: bool,
    pub url_status: Option<String>,
    pub threat: Option<String>,
    pub tags: Vec<String>,
    pub urlhaus_reference: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkPreviewResult {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub site_name: Option<String>,
    pub favicon: Option<String>,
    pub is_safe: bool,
}

// ── HTTP Client Helper ───────────────────────────────────────────────────────

static SHARED_PRIVACY_CLIENT: once_cell::sync::Lazy<reqwest::Client> =
    once_cell::sync::Lazy::new(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36 LDChat/1.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });

pub fn build_privacy_client(_timeout_secs: u64) -> VeilResult<reqwest::Client> {
    Ok(SHARED_PRIVACY_CLIENT.clone())
}

// ── Helpers ──────────────────────────────────────────────────────────────────

pub(crate) fn compute_sha1_prefix_suffix(password: &str) -> (String, String) {
    let digest = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, password.as_bytes());
    let hex_full = hex::encode(digest.as_ref()).to_uppercase();
    if hex_full.len() < 5 {
        return (hex_full, String::new());
    }
    let prefix = hex_full[0..5].to_string();
    let suffix = hex_full[5..].to_string();
    (prefix, suffix)
}

pub(crate) fn parse_pwned_response(body: &str, target_suffix: &str) -> (bool, u32) {
    for line in body.lines() {
        let line = line.trim();
        if let Some((suffix, count_str)) = line.split_once(':') {
            if suffix.eq_ignore_ascii_case(target_suffix) {
                let count = count_str.trim().parse::<u32>().unwrap_or(0);
                return (count > 0, count);
            }
        }
    }
    (false, 0)
}

pub(crate) fn is_private_or_loopback_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ipv4) => {
            ipv4.is_loopback()
                || ipv4.is_private()
                || ipv4.is_link_local()
                || ipv4.is_broadcast()
                || ipv4.is_unspecified()
        }
        std::net::IpAddr::V6(ipv6) => ipv6.is_loopback() || ipv6.is_unspecified(),
    }
}

pub(crate) fn is_ssrf_safe_url(url_str: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !is_private_or_loopback_ip(&ip);
    }
    true
}

fn unescape_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&#8211;", "–")
        .replace("&#8212;", "—")
        .replace("&#8216;", "‘")
        .replace("&#8217;", "’")
        .replace("&#8220;", "“")
        .replace("&#8221;", "”")
}

pub(crate) fn extract_html_meta(
    html: &str,
) -> (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>) {
    static TITLE_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)<title[^>]*>([^<]+)</title>").ok()
    });
    static META_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)<meta\s+[^>]*>").ok()
    });
    static LINK_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)<link\s+[^>]*>"#).ok()
    });
    static ATTR_PROPERTY_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)property\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });
    static ATTR_NAME_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)name\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });
    static ATTR_ITEMPROP_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)itemprop\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });
    static ATTR_CONTENT_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)content\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });
    static ATTR_REL_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)rel\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });
    static ATTR_HREF_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok()
    });

    let mut title = None;
    let mut description = None;
    let mut image = None;
    let mut site_name = None;
    let mut favicon = None;

    let extract_with = |tag: &str, re_opt: Option<&regex::Regex>| -> Option<String> {
        let re = re_opt?;
        if let Some(c) = re.captures(tag) {
            let val = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)).map(|m| m.as_str().trim())?;
            if !val.is_empty() {
                return Some(unescape_html_entities(val));
            }
        }
        None
    };

    if let Some(re) = TITLE_RE.as_ref() {
        if let Some(cap) = re.captures(html) {
            let raw_title = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            if !raw_title.is_empty() {
                title = Some(unescape_html_entities(raw_title));
            }
        }
    }

    if let Some(re) = META_RE.as_ref() {
        for cap in re.find_iter(html) {
            let tag = cap.as_str();
            let prop = extract_with(tag, ATTR_PROPERTY_RE.as_ref())
                .or_else(|| extract_with(tag, ATTR_NAME_RE.as_ref()))
                .or_else(|| extract_with(tag, ATTR_ITEMPROP_RE.as_ref()));
            let content = extract_with(tag, ATTR_CONTENT_RE.as_ref());
            if let (Some(p), Some(c)) = (prop, content) {
                let p_lower = p.to_lowercase();
                if (p_lower == "og:title" || p_lower == "twitter:title")
                    && (title.is_none() || p_lower == "og:title")
                {
                    title = Some(c);
                } else if p_lower == "og:description" || p_lower == "description" || p_lower == "twitter:description" {
                    if description.is_none() || p_lower.starts_with("og:") {
                        description = Some(c);
                    }
                } else if (p_lower == "og:image"
                    || p_lower == "og:image:url"
                    || p_lower == "og:image:secure_url"
                    || p_lower == "twitter:image"
                    || p_lower == "twitter:image:src")
                    && image.is_none()
                {
                    image = Some(c);
                } else if (p_lower == "og:site_name" || p_lower == "application-name") && site_name.is_none() {
                    site_name = Some(c);
                }
            }
        }
    }

    if let Some(re) = LINK_RE.as_ref() {
        for cap in re.find_iter(html) {
            let tag = cap.as_str();
            let rel = extract_with(tag, ATTR_REL_RE.as_ref()).unwrap_or_default().to_lowercase();
            if rel.contains("icon") {
                if let Some(href) = extract_with(tag, ATTR_HREF_RE.as_ref()) {
                    favicon = Some(href);
                    break;
                }
            }
        }
    }

    (title, description, image, site_name, favicon)
}

// ── Active Tauri Commands ────────────────────────────────────────────────────

/// Zero-knowledge credential breach verification using HaveIBeenPwned k-anonymity API
#[tauri::command]
pub async fn check_password_pwned(password: String) -> VeilResult<PwnedCheckResponse> {
    if password.is_empty() {
        return Ok(PwnedCheckResponse {
            is_pwned: false,
            breach_count: 0,
            hash_prefix: String::new(),
        });
    }

    let (prefix, suffix) = compute_sha1_prefix_suffix(&password);

    let client = build_privacy_client(8)?;
    let url = format!("https://api.pwnedpasswords.com/range/{}", prefix);
    let resp = client
        .get(&url)
        .header("Add-Padding", "true")
        .header("Accept", "text/plain")
        .send()
        .await
        .map_err(VeilError::NetworkError)?;

    if !resp.status().is_success() {
        return Err(VeilError::ServerError {
            code: resp.status().as_u16(),
        });
    }

    let body = resp.text().await.map_err(VeilError::NetworkError)?;
    let (is_pwned, breach_count) = parse_pwned_response(&body, &suffix);

    debug!(prefix = %prefix, is_pwned = is_pwned, "HIBP k-anonymity query completed");

    Ok(PwnedCheckResponse {
        is_pwned,
        breach_count,
        hash_prefix: prefix,
    })
}

/// Inspect URL against Abuse.ch URLhaus threat database
#[tauri::command]
pub async fn scan_urlhaus(url: String) -> VeilResult<UrlScanResult> {
    let url_trimmed = url.trim();
    if !url_trimmed.starts_with("http://") && !url_trimmed.starts_with("https://") {
        return Err(VeilError::InvalidInput(
            "Invalid URL protocol (http:// or https:// required)".into(),
        ));
    }

    let client = build_privacy_client(8)?;
    let params = [("url", url_trimmed)];
    let resp = client
        .post("https://urlhaus-api.abuse.ch/v1/url/")
        .form(&params)
        .send()
        .await
        .map_err(VeilError::NetworkError)?;

    if !resp.status().is_success() {
        return Err(VeilError::ServerError {
            code: resp.status().as_u16(),
        });
    }

    #[derive(Deserialize)]
    struct UrlHausApiResp {
        query_status: String,
        url_status: Option<String>,
        threat: Option<String>,
        tags: Option<Vec<String>>,
        urlhaus_reference: Option<String>,
    }

    let parsed = resp
        .json::<UrlHausApiResp>()
        .await
        .map_err(VeilError::NetworkError)?;
    let is_malicious = parsed.query_status == "ok";

    info!(query_status = %parsed.query_status, is_malicious = is_malicious, "URLhaus scan completed");

    Ok(UrlScanResult {
        query_status: parsed.query_status,
        is_malicious,
        url_status: parsed.url_status,
        threat: parsed.threat,
        tags: parsed.tags.unwrap_or_default(),
        urlhaus_reference: parsed.urlhaus_reference,
    })
}

/// Fetch privacy-preserving link rich preview with SSRF protection
#[tauri::command]
pub async fn fetch_link_preview(url: String) -> VeilResult<LinkPreviewResult> {
    let trimmed = url.trim();
    if !is_ssrf_safe_url(trimmed) {
        return Ok(LinkPreviewResult {
            url: trimmed.into(),
            title: None,
            description: None,
            image: None,
            site_name: None,
            favicon: None,
            is_safe: false,
        });
    }

    let Ok(parsed_url) = url::Url::parse(trimmed) else {
        return Ok(LinkPreviewResult {
            url: trimmed.into(),
            title: None,
            description: None,
            image: None,
            site_name: None,
            favicon: None,
            is_safe: false,
        });
    };
    let url_for_ssrf = parsed_url.clone();
    let ssrf_ok = tauri::async_runtime::spawn_blocking(move || {
        super::embeds::validate_public_url(&url_for_ssrf)
    })
    .await
    .map_err(|_| VeilError::Network("URL doğrulama iptal edildi.".into()))?;
    if ssrf_ok.is_err() {
        return Ok(LinkPreviewResult {
            url: trimmed.into(),
            title: None,
            description: None,
            image: None,
            site_name: None,
            favicon: None,
            is_safe: false,
        });
    }

    let _permit = super::embeds::PREVIEW_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| VeilError::Network("Önizleme kuyruğu kapalı.".into()))?;

    let resp = match super::embeds::send_public_get_pinned(
        trimmed,
        std::time::Duration::from_secs(5),
        &[],
    )
    .await
    {
        Ok(r) => r,
        Err(VeilError::InvalidInput(_)) => {
            return Ok(LinkPreviewResult {
                url: trimmed.into(),
                title: None,
                description: None,
                image: None,
                site_name: None,
                favicon: None,
                is_safe: false,
            });
        }
        Err(e) => return Err(e),
    };
    if !resp.status().is_success() {
        return Ok(LinkPreviewResult {
            url: trimmed.into(),
            title: None,
            description: None,
            image: None,
            site_name: None,
            favicon: None,
            is_safe: true,
        });
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.contains("text/html") && !content_type.contains("application/xhtml+xml") {
        return Ok(LinkPreviewResult {
            url: trimmed.into(), title: None, description: None, image: None,
            site_name: None, favicon: None, is_safe: true,
        });
    }
    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    let mut raw_bytes: Vec<u8> = Vec::with_capacity(32 * 1024);
    let mut resp = resp;
    while let Some(chunk) = resp.chunk().await.map_err(VeilError::NetworkError)? {
        if !super::embeds::append_bounded_head_chunk(&mut raw_bytes, &chunk, MAX_PREVIEW_BYTES) {
            break;
        }
    }
    let body = String::from_utf8_lossy(&raw_bytes);
    let sample = body.as_ref();
    let (title, description, mut image, mut site_name, mut favicon) = extract_html_meta(sample);

    if let Ok(base_url) = url::Url::parse(trimmed) {
        if site_name.is_none() {
            if let Some(host) = base_url.host_str() {
                site_name = Some(host.trim_start_matches("www.").to_string());
            }
        }
        if let Some(ref img_str) = image {
            if !img_str.starts_with("http://") && !img_str.starts_with("https://") && !img_str.starts_with("data:") {
                if let Ok(joined) = base_url.join(img_str) {
                    image = Some(joined.to_string());
                }
            }
        }
        if let Some(ref fav_str) = favicon {
            if !fav_str.starts_with("http://") && !fav_str.starts_with("https://") && !fav_str.starts_with("data:") {
                if let Ok(joined) = base_url.join(fav_str) {
                    favicon = Some(joined.to_string());
                }
            }
        }
        if image.is_none() {
            if base_url.host_str() == Some("youtu.be") {
                let id = base_url.path().trim_start_matches('/');
                if !id.is_empty() {
                    image = Some(format!("https://img.youtube.com/vi/{}/hqdefault.jpg", id));
                }
            } else if base_url.host_str().map(|h| h.contains("youtube.com")).unwrap_or(false) {
                if let Some((_, id)) = base_url.query_pairs().find(|(k, _)| k == "v") {
                    image = Some(format!("https://img.youtube.com/vi/{}/hqdefault.jpg", id));
                }
            }
        }
    }

    Ok(LinkPreviewResult {
        url: trimmed.into(),
        title,
        description,
        image,
        site_name,
        favicon,
        is_safe: true,
    })
}

/// Strictly allow probing ONLY loopback addresses so a compromised WebView
/// cannot use `probe_local_port` as a LAN/internal TCP port scanner.
pub(crate) fn normalize_loopback_probe_host(host: &str) -> Option<&'static str> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed == "127.0.0.1" || trimmed.eq_ignore_ascii_case("localhost") {
        Some("127.0.0.1")
    } else if trimmed == "::1" || trimmed == "[::1]" {
        Some("[::1]")
    } else {
        None
    }
}

/// Pre-flight probe: is a local proxy/tunnel port accepting connections?
#[tauri::command]
pub async fn probe_local_port(host: String, port: u16) -> bool {
    use tokio::net::TcpStream;
    use tokio::time::{timeout, Duration};

    let Some(target) = normalize_loopback_probe_host(&host) else {
        return false;
    };
    let addr = format!("{}:{}", target, port);
    matches!(timeout(Duration::from_millis(1500), TcpStream::connect(&addr)).await, Ok(Ok(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_password_hash_and_k_anonymity_prefix() {
        let (prefix, suffix) = compute_sha1_prefix_suffix("password");
        assert_eq!(prefix, "5BAA6");
        assert_eq!(suffix, "1E4C9B93F3F0682250B6CF8331B7EE68FD8");
        assert_eq!(prefix.len(), 5);
        assert_eq!(suffix.len(), 35);
    }

    #[test]
    fn test_pwned_range_response_parsing() {
        let mock_body = "0018A45C4D1DEF81644B54AB7F969B88D65:1\r\n\
                         1E4C9B93F3F0682250B6CF8331B7EE68FD8:9646394\r\n";

        let (is_pwned, count) =
            parse_pwned_response(mock_body, "1E4C9B93F3F0682250B6CF8331B7EE68FD8");
        assert!(is_pwned);
        assert_eq!(count, 9646394);
    }

    #[test]
    fn test_ssrf_safety_checks() {
        assert!(!is_ssrf_safe_url("http://localhost:8080"));
        assert!(!is_ssrf_safe_url("http://127.0.0.1/admin"));
        assert!(!is_ssrf_safe_url("http://192.168.1.1/router"));
        assert!(!is_ssrf_safe_url("ftp://example.com/file"));
        assert!(is_ssrf_safe_url("https://example.com/page"));
    }

    #[test]
    fn test_extract_html_meta() {
        let html = r#"
            <!DOCTYPE html>
            <html>
            <head>
                <title>LD Chat</title>
                <meta property="og:title" content="LD Chat Messenger" />
                <meta property="og:description" content="Encrypted communication" />
            </head>
            <body></body>
            </html>
        "#;
        let (title, desc, _, _, _) = extract_html_meta(html);
        assert_eq!(title.as_deref(), Some("LD Chat Messenger"));
        assert_eq!(desc.as_deref(), Some("Encrypted communication"));
    }

    #[test]
    fn probe_local_port_allows_only_loopback_hosts() {
        assert_eq!(normalize_loopback_probe_host(""), Some("127.0.0.1"));
        assert_eq!(normalize_loopback_probe_host("127.0.0.1"), Some("127.0.0.1"));
        assert_eq!(normalize_loopback_probe_host("LOCALHOST"), Some("127.0.0.1"));
        assert_eq!(normalize_loopback_probe_host("::1"), Some("[::1]"));
        assert_eq!(normalize_loopback_probe_host("[::1]"), Some("[::1]"));

        for forbidden in [
            "0.0.0.0",
            "192.168.1.1",
            "10.0.0.1",
            "169.254.169.254",
            "127.0.0.2",
            "example.com",
            "127.0.0.1:8080",
        ] {
            assert_eq!(
                normalize_loopback_probe_host(forbidden),
                None,
                "expected non-loopback host `{forbidden}` to be rejected"
            );
        }
    }
}
