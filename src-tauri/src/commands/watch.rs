//! Watch Together media resolver (yt-dlp bridge).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::Serialize;
use serde_json::Value;

use crate::error::{VeilError, VeilResult};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchMedia {
    pub stream_url: String,
    pub audio_url: Option<String>,
    pub title: String,
    pub is_live: bool,
    pub duration: Option<f64>,
    pub webpage_url: String,
}

struct CacheEntry {
    at: Instant,
    value: WatchMedia,
}

static CACHE: Lazy<Mutex<HashMap<String, CacheEntry>>> = Lazy::new(|| Mutex::new(HashMap::new()));
static INFLIGHT: Lazy<Mutex<HashSet<String>>> = Lazy::new(|| Mutex::new(HashSet::new()));
const TTL: Duration = Duration::from_secs(15 * 60);
const YTDLP_TIMEOUT: Duration = Duration::from_secs(20);

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct InflightGuard(String);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut inflight) = INFLIGHT.lock() {
            inflight.remove(&self.0);
        }
    }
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
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || v6.is_multicast()
        }
    }
}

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

fn validate_watch_url(raw: &str) -> VeilResult<url::Url> {
    let parsed = url::Url::parse(raw)
        .map_err(|_| VeilError::InvalidInput("Geçerli bir http/https bağlantısı gir.".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(VeilError::InvalidInput("Yalnızca http veya https bağlantıları desteklenir.".into()));
    }
    let Some(host) = parsed.host_str() else {
        return Err(VeilError::InvalidInput("Geçersiz video bağlantısı.".into()));
    };
    let lower_host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
        || lower_host.ends_with(".internal")
    {
        return Err(VeilError::InvalidInput("Yerel ağ bağlantıları Birlikte İzle için engellendi.".into()));
    }
    if let Ok(ip) = lower_host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(VeilError::InvalidInput("Özel IP adresleri Birlikte İzle için engellendi.".into()));
        }
    } else if let Some(port) = parsed.port_or_known_default() {
        let addrs: Vec<_> = (lower_host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| {
                VeilError::InvalidInput(
                    "Video sunucusunun DNS adresi çözümlenemedi.".into(),
                )
            })?
            .collect();
        if addrs.is_empty() {
            return Err(VeilError::InvalidInput(
                "Video sunucusunun DNS adresi çözümlenemedi.".into(),
            ));
        }
        for addr in addrs {
            if is_forbidden_ip(addr.ip()) {
                return Err(VeilError::InvalidInput(
                    "Yerel veya özel ağ adresine çözümlenen bağlantılar engellendi.".into(),
                ));
            }
        }
    } else {
        return Err(VeilError::InvalidInput("Geçersiz video bağlantısı.".into()));
    }
    Ok(parsed)
}

fn ytdlp_command(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn tokio_ytdlp_command(bin: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(bin);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn find_ytdlp() -> Option<String> {
    for candidate in ["yt-dlp", "yt-dlp.exe"] {
        if ytdlp_command(candidate).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(candidate.to_string());
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let bundled = format!("{}\\Programs\\Python\\Python312\\Scripts\\yt-dlp.exe", local);
        if std::path::Path::new(&bundled).exists() {
            return Some(bundled);
        }
    }
    None
}

fn direct_media_from_url(parsed: &url::Url, raw: &str) -> Option<WatchMedia> {
    let path_lower = parsed.path().to_ascii_lowercase();
    if path_lower.ends_with(".mp4")
        || path_lower.ends_with(".webm")
        || path_lower.ends_with(".m3u8")
        || path_lower.ends_with(".ogg")
    {
        let title = parsed
            .path_segments()
            .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
            .filter(|s| !s.is_empty())
            .unwrap_or("Video")
            .to_string();
        return Some(WatchMedia {
            stream_url: raw.to_string(),
            audio_url: None,
            title,
            is_live: path_lower.ends_with(".m3u8"),
            duration: None,
            webpage_url: raw.to_string(),
        });
    }
    None
}

fn parse_ytdlp_output(stdout: &[u8], webpage_url: &str, max_height: Option<u32>) -> VeilResult<WatchMedia> {
    let json: Value = serde_json::from_slice(stdout).map_err(|_| VeilError::SerializationError)?;
    let url_of = |f: &Value| {
        f.get("url")
            .and_then(|v| v.as_str())
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(str::to_string)
    };
    let height_of = |f: &Value| f.get("height").and_then(|v| v.as_i64()).unwrap_or(0);
    let formats = json.get("formats").and_then(|v| v.as_array()).cloned().unwrap_or_default();

    let mut audio_url: Option<String> = None;
    let stream_url = if let Some(cap) = max_height.map(|h| h as i64) {
        let best_combined = formats
            .iter()
            .filter(|f| {
                f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                    && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                    && height_of(f) > 0
                    && height_of(f) <= cap
                    && url_of(f).is_some()
            })
            .max_by_key(|f| height_of(f));
        let best_video = formats
            .iter()
            .filter(|f| {
                f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                    && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") == "none"
                    && height_of(f) > 0
                    && height_of(f) <= cap
                    && url_of(f).is_some()
            })
            .max_by_key(|f| height_of(f));
        let best_audio = formats
            .iter()
            .filter(|f| {
                f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") == "none"
                    && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                    && url_of(f).is_some()
            })
            .max_by_key(|f| f.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64);

        let combined_hit = best_combined.and_then(url_of);
        let video_hit = best_video.and_then(url_of);
        if let Some(u) = combined_hit {
            u
        } else if let Some(u) = video_hit {
            audio_url = best_audio.and_then(url_of);
            u
        } else {
            // Fallback to default best stream when requested cap matches no format height.
            let combined_url = formats
                .iter()
                .filter(|f| {
                    f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                        && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                })
                .find_map(url_of);
            let manifest = json
                .get("manifest_url")
                .and_then(|v| v.as_str())
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
            if let Some(u) = json
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            {
                u.to_string()
            } else if let Some(u) = combined_url {
                u
            } else if let Some(m) = manifest {
                m.to_string()
            } else {
                return Err(VeilError::Network("Oynatılabilir video akışı bulunamadı.".into()));
            }
        }
    } else {
        let combined_url = formats
            .iter()
            .filter(|f| {
                f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                    && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
            })
            .find_map(url_of);
        let manifest = json
            .get("manifest_url")
            .and_then(|v| v.as_str())
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
        if let Some(u) = json
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        {
            u.to_string()
        } else if let Some(u) = combined_url {
            u
        } else if let Some(m) = manifest {
            m.to_string()
        } else {
            let video = formats
                .iter()
                .filter(|f| {
                    f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                        && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") == "none"
                })
                .max_by_key(|f| height_of(f));
            let audio = formats
                .iter()
                .filter(|f| {
                    f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none") == "none"
                        && f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none") != "none"
                })
                .max_by_key(|f| f.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64);
            let Some(video_url) = video.and_then(url_of) else {
                return Err(VeilError::Network("Oynatılabilir video akışı bulunamadı.".into()));
            };
            audio_url = audio.and_then(url_of);
            video_url
        }
    };
    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Birlikte İzle")
        .to_string();
    let is_live = json.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false);
    let duration = json.get("duration").and_then(|v| v.as_f64());

    // Re-validate yt-dlp resolved media URLs to block redirect-based SSRF to loopback/private IPs.
    validate_watch_url(&stream_url)?;
    if let Some(ref audio) = audio_url {
        validate_watch_url(audio)?;
    }

    Ok(WatchMedia {
        stream_url,
        audio_url,
        title,
        is_live,
        duration,
        webpage_url: webpage_url.to_string(),
    })
}

async fn resolve_async(parsed: &url::Url, url: &str, max_height: Option<u32>) -> VeilResult<WatchMedia> {
    if let Some(direct) = direct_media_from_url(parsed, url) {
        return Ok(direct);
    }

    let bin = tauri::async_runtime::spawn_blocking(find_ytdlp)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            VeilError::NotConfigured(
                "yt-dlp bulunamadı. Birlikte İzle için yt-dlp kurun veya doğrudan .mp4/.m3u8 bağlantısı kullanın.".into(),
            )
        })?;

    let child = tokio_ytdlp_command(&bin)
        .args([
            "--no-warnings",
            "--no-playlist",
            "--extractor-args",
            "youtube:player_client=tv,ios,mweb",
            "-J",
            "--",
            url,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| VeilError::Network(format!("yt-dlp çalıştırılamadı: {e}")))?;

    let output = tokio::time::timeout(YTDLP_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| VeilError::Network("Video çözümleme zaman aşımına uğradı (20 sn).".into()))?
        .map_err(|e| VeilError::Network(format!("yt-dlp çalıştırılamadı: {e}")))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(VeilError::Network(format!(
            "Video çözümlenemedi: {}",
            err.lines().last().unwrap_or("bilinmeyen hata").chars().take(180).collect::<String>()
        )));
    }

    let stdout = output.stdout;
    let webpage = url.to_string();
    tauri::async_runtime::spawn_blocking(move || parse_ytdlp_output(&stdout, &webpage, max_height))
        .await
        .map_err(|_| VeilError::Network("Video çözümleme iptal edildi.".into()))?
}

#[tauri::command]
pub async fn resolve_watch_media(url: String, max_height: Option<u32>) -> Result<WatchMedia, VeilError> {
    let trimmed = url.trim().to_string();
    let cache_key = format!("{}#{}", trimmed, max_height.unwrap_or(0));
    let key_for_validate = trimmed.clone();
    let parsed = tauri::async_runtime::spawn_blocking(move || validate_watch_url(&key_for_validate))
        .await
        .map_err(|_| VeilError::Network("URL doğrulama iptal edildi.".into()))??;

    if let Ok(cache) = CACHE.lock() {
        if let Some(hit) = cache.get(&cache_key) {
            if hit.at.elapsed() < TTL {
                return Ok(hit.value.clone());
            }
        }
    }

    // Deduplicate concurrent resolves for the same URL + quality cap.
    let already_inflight = {
        let mut inflight = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        !inflight.insert(cache_key.clone())
    };
    if already_inflight {
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Ok(cache) = CACHE.lock() {
                if let Some(hit) = cache.get(&cache_key) {
                    if hit.at.elapsed() < TTL {
                        return Ok(hit.value.clone());
                    }
                }
            }
            let still_running = INFLIGHT.lock().map(|g| g.contains(&cache_key)).unwrap_or(false);
            if !still_running {
                break;
            }
        }
        if !INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).insert(cache_key.clone()) {
            return Err(VeilError::Network("Video şu anda başka bir istek tarafından çözümleniyor.".into()));
        }
    }

    // Always clean up INFLIGHT even on error or cancellation.
    let _guard = InflightGuard(cache_key.clone());
    let resolved = resolve_async(&parsed, &trimmed, max_height).await?;

    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() > 100 {
            cache.clear();
        }
        cache.insert(cache_key, CacheEntry { at: Instant::now(), value: resolved.clone() });
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_watch_url_rejects_private_loopback_and_unresolvable() {
        assert!(validate_watch_url("http://127.0.0.1:8080/video.mp4").is_err());
        assert!(validate_watch_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_watch_url("http://10.0.0.5/stream.m3u8").is_err());
        assert!(validate_watch_url("http://localhost:3000/a.mp4").is_err());
        assert!(validate_watch_url("file:///etc/passwd").is_err());
        // Fail-closed when DNS cannot resolve the host
        assert!(validate_watch_url("https://nonexistent.invalid/video.mp4").is_err());
        // Public literal IP is allowed without relying on external DNS
        assert!(validate_watch_url("https://93.184.216.34/video.mp4").is_ok());
    }

    #[test]
    fn parse_ytdlp_output_rejects_ssrf_stream_and_audio_urls() {
        let bad_stream = serde_json::json!({
            "title": "SSRF test",
            "url": "http://127.0.0.1:9000/internal.mp4"
        })
        .to_string();
        assert!(parse_ytdlp_output(bad_stream.as_bytes(), "https://example.com/watch", None).is_err());

        let bad_audio = serde_json::json!({
            "title": "SSRF audio test",
            "formats": [
                { "url": "https://93.184.216.34/video.mp4", "vcodec": "avc1", "acodec": "none", "height": 720 },
                { "url": "http://169.254.169.254/audio.m4a", "vcodec": "none", "acodec": "mp4a", "abr": 128 }
            ]
        })
        .to_string();
        assert!(parse_ytdlp_output(bad_audio.as_bytes(), "https://example.com/watch", None).is_err());

        let ok_media = serde_json::json!({
            "title": "Valid public stream",
            "url": "https://93.184.216.34/public.mp4"
        })
        .to_string();
        let parsed = parse_ytdlp_output(ok_media.as_bytes(), "https://example.com/watch", None)
            .expect("public literal IP stream should pass");
        assert_eq!(parsed.stream_url, "https://93.184.216.34/public.mp4");
    }
}
