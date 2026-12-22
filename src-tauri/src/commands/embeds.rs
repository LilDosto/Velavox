//! Unified rich-embed resolver.
//!
//! Every resolver is gated by the offline link scanner: dangerous URLs return
//! `blocked` immediately and never trigger an outbound request. Metadata is
//! cached in memory for 15 minutes.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tauri::State;
use url::Url;

use super::link_security::{static_scan, ThreatLevel};
use crate::error::{VeilError, VeilResult};
use crate::state::AppState;
use super::link_cache;

const MAX_OG_BYTES: usize = 256 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(5);
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const CACHE_MAX: usize = 300;

/// Caps concurrent outbound link preview / embed HTTP requests across both
/// `embeds::resolve_embed` and `privacy_tools::fetch_link_preview`.
pub(crate) static PREVIEW_SEMAPHORE: Lazy<tokio::sync::Semaphore> =
    Lazy::new(|| tokio::sync::Semaphore::new(4));

fn is_forbidden_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_v4(mapped);
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || v6.is_multicast()
        }
    }
}

pub(crate) fn validate_public_url_host(url: &Url) -> VeilResult<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(VeilError::InvalidInput("Yalnızca HTTP/HTTPS desteklenir".into()));
    }
    let Some(host) = url.host_str() else {
        return Err(VeilError::InvalidInput("Geçersiz URL".into()));
    };
    let lower_host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
        || lower_host.ends_with(".internal")
    {
        return Err(VeilError::InvalidInput("Yerel adres engellendi".into()));
    }
    if let Ok(ip) = lower_host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(VeilError::InvalidInput("Özel IP adresi engellendi".into()));
        }
    }
    Ok(())
}

pub(crate) fn validate_public_url(url: &Url) -> VeilResult<()> {
    validate_public_url_host(url)?;
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_matches(|c| c == '[' || c == ']');
    if host.parse::<IpAddr>().is_err() {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| VeilError::InvalidInput("Geçersiz port".into()))?;
        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|_| VeilError::InvalidInput("URL DNS çözümlemesi başarısız".into()))?
            .collect();
        if addrs.is_empty() {
            return Err(VeilError::InvalidInput("URL DNS çözümlemesi boş döndü".into()));
        }
        for addr in addrs {
            if is_forbidden_ip(addr.ip()) {
                return Err(VeilError::InvalidInput("Özel ağa çözümlenen URL engellendi".into()));
            }
        }
    }
    Ok(())
}

/// Resolve and validate every IP for `url`, failing closed on DNS lookup error
/// or any private/loopback/link-local/metadata address. Returns `(host, addrs)`
/// suitable for pinning via `reqwest::ClientBuilder::resolve_to_addrs`.
pub(crate) async fn resolve_and_validate_public_socket_addrs(
    url: &Url,
) -> VeilResult<(String, Vec<SocketAddr>)> {
    validate_public_url_host(url)?;
    let host = url
        .host_str()
        .ok_or_else(|| VeilError::InvalidInput("Geçersiz URL".into()))?
        .trim_matches(|c| c == '[' || c == ']');
    let port = url
        .port_or_known_default()
        .ok_or_else(|| VeilError::InvalidInput("Geçersiz port".into()))?;

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(VeilError::InvalidInput("Özel IP adresi engellendi".into()));
        }
        return Ok((host.to_string(), vec![SocketAddr::new(ip, port)]));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| VeilError::InvalidInput("URL DNS çözümlemesi başarısız".into()))?
        .collect();
    if addrs.is_empty() {
        return Err(VeilError::InvalidInput("URL DNS çözümlemesi boş döndü".into()));
    }
    for addr in &addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err(VeilError::InvalidInput("Özel ağa çözümlenen URL engellendi".into()));
        }
    }
    Ok((host.to_string(), addrs))
}

const MAX_PUBLIC_REDIRECTS: usize = 5;

/// Perform an HTTP GET with manual redirect following (`Policy::none()`),
/// per-hop DNS resolution (fail-closed) + private-IP blocking, and socket IP
/// pinning (`resolve_to_addrs`) to defeat DNS rebinding / redirect SSRF.
pub(crate) async fn send_public_get_pinned(
    initial_url: &str,
    timeout: Duration,
    extra_headers: &[(&str, &str)],
) -> VeilResult<reqwest::Response> {
    let mut current_url = Url::parse(initial_url)
        .map_err(|_| VeilError::InvalidInput("Geçersiz URL".into()))?;

    for hop in 0..=MAX_PUBLIC_REDIRECTS {
        let (host, addrs) = resolve_and_validate_public_socket_addrs(&current_url).await?;
        let hop_client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addrs)
            .build()
            .map_err(VeilError::NetworkError)?;

        let mut req = hop_client.get(current_url.as_str());
        for (name, val) in extra_headers {
            req = req.header(*name, *val);
        }
        let resp = req.send().await.map_err(VeilError::NetworkError)?;

        if resp.status().is_redirection() {
            if hop >= MAX_PUBLIC_REDIRECTS {
                return Err(VeilError::InvalidInput("Çok fazla yönlendirme".into()));
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| VeilError::InvalidInput("Geçersiz yönlendirme başlığı".into()))?;
            current_url = current_url
                .join(loc)
                .map_err(|_| VeilError::InvalidInput("Geçersiz yönlendirme adresi".into()))?;
            continue;
        }
        return Ok(resp);
    }

    Err(VeilError::InvalidInput("Çok fazla yönlendirme".into()))
}

pub(crate) fn append_bounded_head_chunk(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> bool {
    let remaining = max_bytes.saturating_sub(buf.len());
    if remaining == 0 {
        return false;
    }
    let take = chunk.len().min(remaining);
    buf.extend_from_slice(&chunk[..take]);
    if buf.len() >= max_bytes {
        return false;
    }
    // Stop streaming as soon as `</head>` is present — all OG/meta/title tags live in `<head>`.
    let window_start = buf.len().saturating_sub(take + 16);
    if buf[window_start..]
        .windows(7)
        .any(|w| w.eq_ignore_ascii_case(b"</head>"))
    {
        return false;
    }
    true
}

fn append_bounded_chunk(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> bool {
    append_bounded_head_chunk(buf, chunk, max_bytes)
}

async fn read_bounded_utf8(response: &mut reqwest::Response, max_bytes: usize) -> Option<String> {
    let mut buf = Vec::with_capacity(max_bytes.min(16 * 1024));
    while let Ok(Some(chunk)) = response.chunk().await {
        if !append_bounded_head_chunk(&mut buf, &chunk, max_bytes) {
            break;
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

const SCAN_KEY: &str = "24d57f36b01a6139c9ae95c70ec22346395a64238ba096b1";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EmbedResult {
    pub kind: String,
    pub url: String,
    pub title: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub avatar: Option<String>,
    pub image: Option<String>,
    pub site_name: Option<String>,
    pub video_id: Option<String>,
    pub video_url: Option<String>,
    pub audio_url: Option<String>,
    pub embed_url: Option<String>,
    pub start: u32,
    pub badge: Option<String>,
    pub blocked: bool,
    pub empty: bool,
}

static CACHE: Lazy<Mutex<HashMap<String, (Instant, EmbedResult)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn cache_get(url: &str) -> Option<EmbedResult> {
    let guard = CACHE.lock().ok()?;
    let (at, value) = guard.get(url)?;
    let ttl = if value.empty { NEGATIVE_CACHE_TTL } else { CACHE_TTL };
    (at.elapsed() < ttl).then(|| value.clone())
}

fn cache_put(url: &str, value: &EmbedResult) {
    let Ok(mut guard) = CACHE.lock() else { return };
    if guard.len() >= CACHE_MAX {
        guard.retain(|_, (at, v)| {
            let ttl = if v.empty { NEGATIVE_CACHE_TTL } else { CACHE_TTL };
            at.elapsed() < ttl
        });
    }
    guard.insert(url.to_string(), (Instant::now(), value.clone()));
}

fn client() -> Result<reqwest::Client, VeilError> {
    static SHARED_EMBED_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });
    Ok(SHARED_EMBED_CLIENT.clone())
}

fn empty(url: &str, kind: &str) -> EmbedResult {
    EmbedResult { url: url.into(), kind: kind.into(), empty: true, ..Default::default() }
}

fn parse_youtube(url: &Url) -> Option<(String, u32)> {
    let host = url.host_str()?.to_ascii_lowercase();
    let id = if host == "youtu.be" {
        url.path_segments()?.next()?.to_string()
    } else if host.ends_with("youtube.com") {
        if url.path() == "/watch" {
            url.query_pairs().find(|(k, _)| k == "v")?.1.to_string()
        } else if url.path().starts_with("/shorts/") || url.path().starts_with("/embed/") || url.path().starts_with("/live/") {
            url.path_segments()?.nth(1)?.to_string()
        } else {
            return None;
        }
    } else {
        return None;
    };
    if id.len() != 11 {
        return None;
    }
    let mut start = 0u32;
    for (k, v) in url.query_pairs() {
        if k == "t" || k == "start" {
            start = v.trim_end_matches('s').parse().unwrap_or(0);
        }
    }
    Some((id, start))
}

fn direct_media(url: &Url) -> Option<&'static str> {
    let ext = url.path().rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "webm" | "mov" => Some("video"),
        "mp3" | "wav" | "ogg" => Some("audio"),
        "gif" => Some("image"),
        _ => None,
    }
}

async fn get_json(_client: &reqwest::Client, url: &str) -> Option<serde_json::Value> {
    let response = send_public_get_pinned(url, TIMEOUT, &[]).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

fn html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let key = format!("{name}=");
    let mut at = 0;
    while let Some(pos) = lower[at..].find(&key) {
        let start = at + pos + key.len();
        let rest = tag[start..].trim_start();
        if let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
            let body = &rest[1..];
            if let Some(end) = body.find(quote) { return Some(body[..end].to_string()); }
        }
        at = start;
    }
    None
}

fn decode_entities(value: &str) -> String {
    let basic = value.replace("&amp;", "&").replace("&#39;", "'").replace("&apos;", "'")
        .replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">");
    let mut out = String::with_capacity(basic.len());
    let mut chars = basic.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '&' && basic[i..].starts_with("&#") {
            if let Some(end) = basic[i..].find(';') {
                let body = &basic[i + 2..i + end];
                let parsed = if let Some(hex) = body.strip_prefix('x').or_else(|| body.strip_prefix('X')) {
                    u32::from_str_radix(hex, 16).ok()
                } else { body.parse::<u32>().ok() };
                if let Some(code) = parsed.and_then(char::from_u32) {
                    out.push(code);
                    for _ in 0..end { chars.next(); }
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

fn meta_content(html: &str, key: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = key.to_ascii_lowercase();
    let mut at = 0;
    while let Some(pos) = lower[at..].find("<meta") {
        let start = at + pos;
        let end = lower[start..].find('>').map(|e| start + e + 1).unwrap_or(html.len());
        let tag = &html[start..end];
        let matches = html_attr(tag, "property").map(|v| v.eq_ignore_ascii_case(key)).unwrap_or(false)
            || html_attr(tag, "name").map(|v| v.eq_ignore_ascii_case(key)).unwrap_or(false);
        if matches {
            if let Some(content) = html_attr(tag, "content") {
                return Some(decode_entities(content.trim()));
            }
        }
        at = end;
    }
    let _ = needle;
    None
}

/// Byte limit without splitting a UTF-8 codepoint.
fn utf8_prefix(value: &str, max: usize) -> &str {
    let mut end = value.len().min(max);
    while end > 0 && !value.is_char_boundary(end) { end -= 1; }
    &value[..end]
}

const OG_CHAIN_TIMEOUT: Duration = Duration::from_secs(7);

async fn og_direct(_client: &reqwest::Client, url: &str) -> Option<EmbedResult> {
    let mut response = send_public_get_pinned(
        url,
        Duration::from_secs(4),
        &[
            ("Accept-Language", "tr-TR,tr;q=0.9,en;q=0.8"),
            ("Accept", "text/html,application/xhtml+xml"),
            ("User-Agent", "Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com)"),
        ],
    )
    .await
    .ok()?;
    if !response.status().is_success() { return None; }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.contains("text/html") && !content_type.contains("application/xhtml+xml") {
        return None;
    }
    let html_owned = read_bounded_utf8(&mut response, MAX_OG_BYTES).await?;
    let html = html_owned.as_str();
    let title = meta_content(html, "og:title")
        .or_else(|| meta_content(html, "twitter:title"))
        .or_else(|| {
            let lower = html.to_ascii_lowercase();
            let start = lower.find("<title")?;
            let open = html[start..].find('>')? + start + 1;
            let end = lower[open..].find("</title>")? + open;
            Some(decode_entities(html[open..end].trim()))
        })
        .unwrap_or_default();
    if title.is_empty() || title.to_ascii_lowercase().contains("login • instagram") { return None; }
    let description = meta_content(html, "og:description")
        .or_else(|| meta_content(html, "twitter:description"))
        .or_else(|| meta_content(html, "description"));
    let image = meta_content(html, "og:image")
        .or_else(|| meta_content(html, "twitter:image"))
        .and_then(|src| Url::parse(url).ok()?.join(&src).ok().map(|u| u.to_string()));
    let site_name = meta_content(html, "og:site_name");
    Some(EmbedResult {
        kind: "web".into(), url: url.into(), title, description,
        image, site_name, author: Some("og".into()), ..Default::default()
    })
}

async fn og_fetch(client: &reqwest::Client, url: &str) -> Option<EmbedResult> {
    tokio::time::timeout(OG_CHAIN_TIMEOUT, async {
        if let Some(card) = og_direct(client, url).await {
            return Some(card);
        }
        preview_server(client, url).await
    })
    .await
    .ok()
    .flatten()
}

async fn preview_server(client: &reqwest::Client, url: &str) -> Option<EmbedResult> {
    let response = client
        .post("https://translate.ttmadethat.shop/api/preview-og")
        .header("X-LD-Scan-Key", SCAN_KEY)
        .timeout(Duration::from_secs(5))
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    if body.get("empty").and_then(|v| v.as_bool()).unwrap_or(false) {
        return None;
    }
    Some(EmbedResult {
        kind: "web".into(),
        url: body.get("url").and_then(|v| v.as_str()).unwrap_or(url).into(),
        title: body.get("title").and_then(|v| v.as_str()).unwrap_or("").into(),
        description: body.get("description").and_then(|v| v.as_str()).map(str::to_string),
        image: body.get("image").and_then(|v| v.as_str()).map(str::to_string),
        site_name: body.get("siteName").and_then(|v| v.as_str()).map(str::to_string),
        ..Default::default()
    })
}

async fn fetch_spotify(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let target = url.as_str();
    let body = get_json(client, &format!("https://open.spotify.com/oembed?url={}", urlencoding(target))).await?;
    let embed = format!(
        "https://open.spotify.com/embed/{}",
        url.path().trim_start_matches('/')
    );
    Some(EmbedResult {
        kind: "spotify".into(),
        url: target.into(),
        title: body.get("title").and_then(|v| v.as_str()).unwrap_or("Spotify").into(),
        author: body.get("author_name").and_then(|v| v.as_str()).map(str::to_string),
        image: body.get("thumbnail_url").and_then(|v| v.as_str()).map(str::to_string),
        embed_url: Some(embed),
        site_name: Some("Spotify".into()),
        ..Default::default()
    })
}

async fn fetch_soundcloud(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let target = url.as_str();
    let body = get_json(
        client,
        &format!("https://soundcloud.com/oembed?format=json&url={}", urlencoding(target)),
    )
    .await?;
    let html = body.get("html").and_then(|v| v.as_str()).unwrap_or("");
    let src = extract_attr(html, "src");
    Some(EmbedResult {
        kind: "soundcloud".into(),
        url: target.into(),
        title: body.get("title").and_then(|v| v.as_str()).unwrap_or("SoundCloud").into(),
        author: body.get("author_name").and_then(|v| v.as_str()).map(str::to_string),
        image: body.get("thumbnail_url").and_then(|v| v.as_str()).map(str::to_string),
        embed_url: src,
        site_name: Some("SoundCloud".into()),
        ..Default::default()
    })
}

fn urlencoding(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn extract_attr(html: &str, name: &str) -> Option<String> {
    let marker = format!("{name}=\"");
    let start = html.find(&marker)? + marker.len();
    let end = html[start..].find('"')? + start;
    Some(html[start..end].to_string())
}

async fn fetch_x(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let segments: Vec<&str> = url.path_segments()?.collect();
    let user = *segments.first()?;
    let status_pos = segments.iter().position(|s| *s == "status")?;
    let id = *segments.get(status_pos + 1)?;
    let body = get_json(client, &format!("https://api.fxtwitter.com/{user}/status/{id}")).await?;
    let tweet = body.get("tweet")?;
    let media = tweet.get("media").and_then(|m| m.get("all")).and_then(|v| v.as_array());
    let mut image = None;
    let mut video = None;
    if let Some(items) = media {
        for item in items {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "photo" && image.is_none() {
                image = item.get("url").and_then(|v| v.as_str()).map(str::to_string);
            } else if (kind == "video" || kind == "gif") && video.is_none() {
                video = item.get("url").and_then(|v| v.as_str()).map(str::to_string);
                if video.is_none() {
                    video = item.pointer("/variants/0/url").and_then(|v| v.as_str()).map(str::to_string);
                }
            }
        }
    }
    Some(EmbedResult {
        kind: "x".into(),
        url: url.as_str().into(),
        title: tweet.get("text").and_then(|v| v.as_str()).unwrap_or("").into(),
        author: tweet.pointer("/author/name").and_then(|v| v.as_str()).map(str::to_string),
        avatar: tweet.pointer("/author/avatar_url").and_then(|v| v.as_str()).map(str::to_string),
        image,
        video_url: video,
        site_name: Some("X".into()),
        ..Default::default()
    })
}

async fn fetch_reddit(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let mut target = url.clone();
    target.set_query(None);
    let path = target.path().trim_end_matches('/');
    target.set_path(&format!("{path}.json"));
    let body = get_json(client, target.as_str()).await?;
    let data = body.pointer("/0/data/children/0/data")?;
    let video = data
        .pointer("/secure_media/reddit_video/fallback_url")
        .or_else(|| data.pointer("/media/reddit_video/fallback_url"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let image = data.get("url_overridden_by_dest").and_then(|v| v.as_str()).filter(|s| s.starts_with("http")).map(str::to_string);
    Some(EmbedResult {
        kind: "reddit".into(),
        url: url.as_str().into(),
        title: data.get("title").and_then(|v| v.as_str()).unwrap_or("Reddit").into(),
        author: data.get("author").and_then(|v| v.as_str()).map(str::to_string),
        description: data.get("subreddit_name_prefixed").and_then(|v| v.as_str()).map(str::to_string),
        image,
        video_url: video,
        site_name: Some("Reddit".into()),
        ..Default::default()
    })
}

async fn fetch_github(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 { return None; }
    let api = format!("https://api.github.com/repos/{}/{}", segments[0], segments[1]);
    let body = get_json(client, &api).await?;
    Some(EmbedResult {
        kind: "github".into(),
        url: url.as_str().into(),
        title: body.get("full_name").and_then(|v| v.as_str()).unwrap_or("GitHub").into(),
        description: body.get("description").and_then(|v| v.as_str()).map(str::to_string),
        image: body.pointer("/owner/avatar_url").and_then(|v| v.as_str()).map(str::to_string),
        badge: body.get("stargazers_count").and_then(|v| v.as_u64()).map(|n| format!("★ {n}")),
        site_name: Some("GitHub".into()),
        ..Default::default()
    })
}

async fn fetch_steam(url: &str) -> Option<EmbedResult> {
    let card = super::media_cards::fetch_media_card(url.to_string()).await.ok()?;
    Some(EmbedResult {
        kind: "steam".into(),
        url: card.url,
        title: card.title,
        description: card.summary,
        image: card.cover_url,
        badge: card.badge,
        site_name: Some("Steam".into()),
        ..Default::default()
    })
}

async fn fetch_tiktok(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let body = get_json(client, &format!("https://www.tiktok.com/oembed?url={}", urlencoding(url.as_str()))).await?;
    Some(EmbedResult {
        kind: "tiktok".into(),
        url: url.as_str().into(),
        title: body.get("title").and_then(|v| v.as_str()).unwrap_or("TikTok").into(),
        author: body.get("author_name").and_then(|v| v.as_str()).map(str::to_string),
        image: body.get("thumbnail_url").and_then(|v| v.as_str()).map(str::to_string),
        embed_url: Some(format!("https://www.tiktok.com/embed/v2/{}", url.path_segments()?.last()?)),
        site_name: Some("TikTok".into()),
        ..Default::default()
    })
}

async fn fetch_kick(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.len() != 1 { return og_fetch(client, url.as_str()).await; }
    let reserved = ["categories","browse","search","following","terms","privacy","about","community-guidelines","dmca","help","login","register"];
    if reserved.contains(&segments[0].to_ascii_lowercase().as_str()) || segments.is_empty() {
        return og_fetch(client, url.as_str()).await;
    }
    let slug = segments[0];
    let api_url = format!("https://kick.com/api/v2/channels/{slug}");
    let response = send_public_get_pinned(
        &api_url,
        Duration::from_secs(5),
        &[
            ("Accept", "application/json"),
            ("User-Agent", USER_AGENT),
        ],
    )
    .await
    .ok()?;
    if !response.status().is_success() { return None; }
    let body: serde_json::Value = response.json().await.ok()?;
    let user = body.get("user");
    let name = body.get("slug").and_then(|v| v.as_str()).unwrap_or(slug);
    let avatar = user.and_then(|u| u.get("profile_pic")).and_then(|v| v.as_str()).map(str::to_string);
    if let Some(live) = body.get("livestream").filter(|v| !v.is_null()) {
        let title = live.get("session_title").and_then(|v| v.as_str()).unwrap_or(name);
        let category = live.get("categories").and_then(|v| v.as_array()).and_then(|a| a.first()).and_then(|c| c.get("name")).and_then(|v| v.as_str());
        let viewers = live.get("viewer_count").and_then(|v| v.as_u64());
        let image = live.get("thumbnail").and_then(|v| v.get("url")).and_then(|v| v.as_str()).map(str::to_string).or_else(|| avatar.clone());
        return Some(EmbedResult {
            kind: "kick".into(), url: url.as_str().into(), title: title.into(),
            description: category.map(|c| format!("{c} • {}{}", viewers.unwrap_or(0), " izleyici")),
            image, avatar, badge: Some("CANLI".into()),
            embed_url: Some(format!("https://player.kick.com/{slug}")),
            site_name: Some("Kick".into()), ..Default::default()
        });
    }
    let bio = user.and_then(|u| u.get("bio")).and_then(|v| v.as_str()).map(str::to_string);
    let followers = body.get("followers_count").and_then(|v| v.as_u64());
    if bio.as_deref().unwrap_or("").is_empty() && avatar.is_none() {
        return og_fetch(client, url.as_str()).await;
    }
    Some(EmbedResult {
        kind: "kick".into(), url: url.as_str().into(), title: name.into(),
        description: bio, image: avatar.clone(), avatar,
        badge: followers.map(|n| format!("{n} takipçi")),
        site_name: Some("Kick".into()), ..Default::default()
    })
}

async fn try_known(client: &reqwest::Client, url: &Url) -> Option<EmbedResult> {
    let host = url.host_str()?.to_ascii_lowercase();
    if let Some((id, start)) = parse_youtube(url) {
        let oembed = get_json(
            client,
            &format!("https://www.youtube.com/oembed?format=json&url={}", urlencoding(url.as_str())),
        )
        .await;
        return Some(EmbedResult {
            kind: "youtube".into(),
            url: url.as_str().into(),
            title: oembed.as_ref().and_then(|v| v.get("title")).and_then(|v| v.as_str()).unwrap_or("YouTube videosu").into(),
            author: oembed.as_ref().and_then(|v| v.get("author_name")).and_then(|v| v.as_str()).map(str::to_string),
            image: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            video_id: Some(id.clone()),
            embed_url: Some(format!("https://www.youtube-nocookie.com/embed/{id}?autoplay=1&rel=0")),
            start,
            site_name: Some("YouTube".into()),
            ..Default::default()
        });
    }
    if host.ends_with("youtube.com") {
        if let Some(og) = og_fetch(client, url.as_str()).await { return Some(og); }
        let label = url.path_segments().and_then(|mut s| s.next()).unwrap_or("YouTube");
        return Some(EmbedResult {
            kind: "web".into(), url: url.as_str().into(),
            title: if label.starts_with('@') { label.to_string() } else { format!("YouTube · {label}") },
            description: Some("YouTube kanalı".into()), site_name: Some("YouTube".into()), ..Default::default()
        });
    }
    if host == "x.com" || host.ends_with("twitter.com") { return fetch_x(client, url).await; }
    if host.ends_with("tiktok.com") { return fetch_tiktok(client, url).await; }
    if host.ends_with("instagram.com") {
        return tokio::time::timeout(OG_CHAIN_TIMEOUT, async {
            if let Some(og) = og_fetch(client, url.as_str()).await {
                return Some(og);
            }
            for mirror in ["https://ddinstagram.com", "https://kkinstagram.com"] {
                let alt = format!("{mirror}{}", url.path());
                if let Some(og) = og_fetch(client, &alt).await {
                    return Some(og);
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
    }
    if host.ends_with("reddit.com") || host == "redd.it" || host.ends_with("v.redd.it") { return fetch_reddit(client, url).await; }
    if host == "github.com" || host == "gitlab.com" { return fetch_github(client, url).await; }
    if host.ends_with("open.spotify.com") { return fetch_spotify(client, url).await; }
    if host.ends_with("soundcloud.com") { return fetch_soundcloud(client, url).await; }
    if host == "store.steampowered.com" || host == "steampowered.com" { return fetch_steam(url.as_str()).await; }
    if host.ends_with("twitch.tv") {
        let channel = url.path_segments()?.find(|s| !s.is_empty())?;
        let embed = if host.starts_with("clips.") {
            format!("https://clips.twitch.tv/embed?clip={channel}&parent=tauri.localhost&parent=localhost&parent=ttmadethat.shop")
        } else {
            format!("https://player.twitch.tv/?channel={channel}&parent=tauri.localhost&parent=localhost&parent=ttmadethat.shop&autoplay=false")
        };
        return Some(EmbedResult {
            kind: "twitch".into(), url: url.as_str().into(), title: format!("Twitch · {channel}"),
            embed_url: Some(embed), site_name: Some("Twitch".into()), ..Default::default()
        });
    }
    if host.ends_with("kick.com") {
        if let Some(card) = fetch_kick(client, url).await { return Some(card); }
        return og_fetch(client, url.as_str()).await;
    }
    None
}

#[tauri::command]
pub async fn resolve_embed(url: String, state: State<'_, AppState>) -> Result<EmbedResult, VeilError> {
    let raw = url.trim();
    {
        let db = state.db.read().await;
        if let Some((payload, cached_at)) = link_cache::read(&db, link_cache::EMBED_TABLE, raw) {
            if let Ok(card) = serde_json::from_str::<EmbedResult>(&payload) {
                let ttl = if card.empty {
                    10 * 60
                } else if card.kind == "kick" || card.kind == "twitch" {
                    300
                } else {
                    14 * 24 * 60 * 60
                };
                if link_cache::unix_now() - cached_at <= ttl {
                    return Ok(card);
                }
            }
        }
    }
    let verdict = static_scan(raw);
    if verdict.level == ThreatLevel::Dangerous {
        return Ok(EmbedResult { kind: "blocked".into(), url: raw.into(), blocked: true, ..Default::default() });
    }
    let Ok(parsed) = Url::parse(raw) else {
        return Ok(empty(raw, "web"));
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Ok(empty(raw, "web"));
    }
    let url_for_ssrf = parsed.clone();
    let ssrf_ok = tauri::async_runtime::spawn_blocking(move || validate_public_url(&url_for_ssrf))
        .await
        .map_err(|_| VeilError::Network("URL doğrulama iptal edildi.".into()))?;
    if ssrf_ok.is_err() {
        return Ok(EmbedResult { kind: "blocked".into(), url: raw.into(), blocked: true, ..Default::default() });
    }
    if let Some(kind) = direct_media(&parsed) {
        return Ok(EmbedResult {
            kind: kind.into(),
            url: raw.into(),
            video_url: (kind == "video").then(|| raw.to_string()),
            audio_url: (kind == "audio").then(|| raw.to_string()),
            image: (kind == "image").then(|| raw.to_string()),
            ..Default::default()
        });
    }
    if let Some(cached) = cache_get(raw) {
        return Ok(cached);
    }
    let _permit = PREVIEW_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| VeilError::Network("Önizleme kuyruğu kapalı.".into()))?;
    // Re-check in-memory cache after waiting for a semaphore slot.
    if let Some(cached) = cache_get(raw) {
        return Ok(cached);
    }
    let client = client()?;
    let result = if let Some(known) = try_known(&client, &parsed).await {
        known
    } else if let Some(og) = og_fetch(&client, raw).await {
        og
    } else {
        empty(raw, "web")
    };
    cache_put(raw, &result);
    if !result.blocked {
        let db = state.db.read().await;
        let _ = link_cache::write(&db, link_cache::EMBED_TABLE, raw, &serde_json::to_string(&result).unwrap_or_default(), &result.kind);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_prefix_never_splits_multibyte() {
        let value = format!("{}ş", "a".repeat(262143));
        let prefix = utf8_prefix(&value, 256 * 1024);
        assert_eq!(prefix.len(), 262143);
        assert!(prefix.is_char_boundary(prefix.len()));
    }

    #[test]
    fn detects_youtube_and_start() {
        let url = Url::parse("https://youtu.be/PpojKEO9RU0?t=42").unwrap();
        assert_eq!(parse_youtube(&url), Some(("PpojKEO9RU0".into(), 42)));
    }

    #[test]
    fn detects_direct_media() {
        let url = Url::parse("https://example.com/a.mp4").unwrap();
        assert_eq!(direct_media(&url), Some("video"));
        let url = Url::parse("https://example.com/a.mp3").unwrap();
        assert_eq!(direct_media(&url), Some("audio"));
    }

    #[test]
    fn validate_public_url_host_blocks_private_loopback_and_metadata() {
        for bad in [
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://localhost:8080/",
            "http://api.internal/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "file:///etc/passwd",
        ] {
            let u = Url::parse(bad).unwrap();
            assert!(
                validate_public_url_host(&u).is_err(),
                "expected forbidden URL `{bad}` to be blocked"
            );
        }
        let ok = Url::parse("https://example.com/post/1").unwrap();
        assert!(validate_public_url_host(&ok).is_ok());
    }

    #[test]
    fn append_bounded_chunk_stops_at_256_kb_limit() {
        let mut buf = Vec::new();
        let chunk = vec![b'a'; 100 * 1024];
        assert!(append_bounded_chunk(&mut buf, &chunk, MAX_OG_BYTES));
        assert!(append_bounded_chunk(&mut buf, &chunk, MAX_OG_BYTES));
        assert!(!append_bounded_chunk(&mut buf, &chunk, MAX_OG_BYTES));
        assert_eq!(buf.len(), MAX_OG_BYTES);
    }

    #[test]
    fn append_bounded_head_chunk_stops_early_after_closing_head_tag() {
        let mut buf = Vec::new();
        assert!(append_bounded_head_chunk(
            &mut buf,
            b"<html><head><title>Drive</title>",
            MAX_OG_BYTES
        ));
        // Closing </HEAD> (case-insensitive) stops reading immediately before body
        assert!(!append_bounded_head_chunk(
            &mut buf,
            b"<meta property=\"og:title\" content=\"Test\"></HEAD><body>huge...",
            MAX_OG_BYTES
        ));
        assert!(buf.len() < 1024);
    }

    #[test]
    fn validate_public_url_fails_closed_on_unresolvable_host() {
        let u = Url::parse("https://nonexistent.invalid/path").unwrap();
        assert!(
            validate_public_url(&u).is_err(),
            "DNS lookup failures must fail closed instead of allowing outbound requests"
        );
    }

    #[tokio::test]
    async fn resolve_and_validate_public_socket_addrs_blocks_private_and_dns_fail() {
        let private = Url::parse("http://127.0.0.1:8080/secret").unwrap();
        assert!(resolve_and_validate_public_socket_addrs(&private).await.is_err());

        let meta = Url::parse("http://169.254.169.254/latest/meta-data/").unwrap();
        assert!(resolve_and_validate_public_socket_addrs(&meta).await.is_err());

        let unresolvable = Url::parse("https://does-not-exist.invalid/").unwrap();
        assert!(resolve_and_validate_public_socket_addrs(&unresolvable).await.is_err());
    }
}
