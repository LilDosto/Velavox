//! YouTube stream resolver for in-chat playback.
//!
//! The resolver talks to YouTube's public Innertube player endpoint. When a
//! directly playable combined MP4 is not available (or the player is
//! restricted), it falls back to the privacy-enhanced embed URL.

use serde::{Deserialize, Serialize};

use crate::error::VeilError;

const INNERTUBE_KEY: &str = "AIzaSyAO_FJ2SlqU8Q4STEHLGCilw_Y9_11qcW8";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YouTubeStreamResult {
    /// "direct" or "embed"
    pub mode: String,
    pub stream_url: Option<String>,
    pub embed_url: String,
    pub mime_type: Option<String>,
    pub title: String,
    pub author: String,
}

fn valid_video_id(id: &str) -> bool {
    id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn embed_url(video_id: &str) -> String {
    format!(
        "https://www.youtube-nocookie.com/embed/{video_id}?autoplay=1&rel=0&modestbranding=1"
    )
}

fn fallback(video_id: &str, title: String, author: String) -> YouTubeStreamResult {
    YouTubeStreamResult {
        mode: "embed".into(),
        stream_url: None,
        embed_url: embed_url(video_id),
        mime_type: None,
        title,
        author,
    }
}

fn parse_player(video_id: &str, body: &serde_json::Value) -> YouTubeStreamResult {
    let title = body
        .pointer("/videoDetails/title")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube videosu")
        .to_string();
    let author = body
        .pointer("/videoDetails/author")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube")
        .to_string();
    let playable = body
        .pointer("/playabilityStatus/status")
        .and_then(|v| v.as_str())
        .map(|s| s == "OK")
        .unwrap_or(false);
    if !playable {
        return fallback(video_id, title, author);
    }

    let formats = body
        .pointer("/streamingData/formats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let chosen = formats.iter().find(|format| {
        let url = format.get("url").and_then(|v| v.as_str());
        let mime = format.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
        let has_audio = format.get("audioQuality").is_some()
            || matches!(format.get("itag").and_then(|v| v.as_u64()), Some(18 | 22));
        url.is_some() && mime.starts_with("video/mp4") && has_audio
    });
    match chosen {
        Some(format) => YouTubeStreamResult {
            mode: "direct".into(),
            stream_url: format.get("url").and_then(|v| v.as_str()).map(str::to_string),
            embed_url: embed_url(video_id),
            mime_type: format.get("mimeType").and_then(|v| v.as_str()).map(str::to_string),
            title,
            author,
        },
        None => fallback(video_id, title, author),
    }
}

#[tauri::command]
pub async fn resolve_youtube_stream(video_id: String) -> Result<YouTubeStreamResult, VeilError> {
    let id = video_id.trim();
    if !valid_video_id(id) {
        return Err(VeilError::InvalidInput("Geçersiz YouTube video kimliği".into()));
    }
    static SHARED_YOUTUBE_CLIENT: once_cell::sync::Lazy<reqwest::Client> =
        once_cell::sync::Lazy::new(|| {
            reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36")
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        });
    let client = &*SHARED_YOUTUBE_CLIENT;
    let payload = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20240101.00.00",
                "hl": "tr",
                "gl": "TR"
            }
        },
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });
    let response = client
        .post(format!(
            "https://www.youtube.com/youtubei/v1/player?key={INNERTUBE_KEY}"
        ))
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("YouTube resolver request failed: {e}");
            VeilError::Network("YouTube akışı çözülemedi.".into())
        });
    let response = match response {
        Ok(response) => response,
        Err(_) => return Ok(fallback(id, "YouTube videosu".into(), "YouTube".into())),
    };
    if !response.status().is_success() {
        tracing::warn!("YouTube resolver HTTP {}", response.status());
        return Ok(fallback(id, "YouTube videosu".into(), "YouTube".into()));
    }
    let body: serde_json::Value = match response.json().await {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!("YouTube resolver parse failed: {e}");
            return Ok(fallback(id, "YouTube videosu".into(), "YouTube".into()));
        }
    };
    Ok(parse_player(id, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_video_ids() {
        assert!(valid_video_id("PpojKEO9RU0"));
        assert!(!valid_video_id("short"));
        assert!(!valid_video_id("PpojKEO9RU!"));
    }

    #[tokio::test]
    #[ignore]
    async fn live_sample_resolves_public_video() {
        let result = resolve_youtube_stream("PpojKEO9RU0".into()).await.expect("live resolver");
        println!("live mode={} title={} author={}", result.mode, result.title, result.author);
        assert!(result.mode == "direct" || result.mode == "embed");
    }

    #[test]
    fn parses_direct_mp4_format() {
        let body = serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Test", "author": "Kanal" },
            "streamingData": { "formats": [{
                "itag": 18,
                "url": "https://rr1---sn.googlevideo.com/videoplayback?x=1",
                "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                "audioQuality": "AUDIO_QUALITY_MEDIUM"
            }] }
        });
        let result = parse_player("PpojKEO9RU0", &body);
        assert_eq!(result.mode, "direct");
        assert_eq!(result.title, "Test");
        assert!(result.stream_url.unwrap().contains("googlevideo.com"));
    }

    #[test]
    fn falls_back_to_embed_when_restricted_or_audio_missing() {
        let restricted = serde_json::json!({
            "playabilityStatus": { "status": "LOGIN_REQUIRED" },
            "videoDetails": { "title": "Kısıtlı", "author": "Kanal" }
        });
        let result = parse_player("PpojKEO9RU0", &restricted);
        assert_eq!(result.mode, "embed");
        assert!(result.embed_url.contains("youtube-nocookie.com/embed/PpojKEO9RU0"));

        let video_only = serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Video", "author": "Kanal" },
            "streamingData": { "formats": [{
                "itag": 137,
                "url": "https://rr1---sn.googlevideo.com/videoplayback",
                "mimeType": "video/mp4; codecs=\"avc1.640028\""
            }] }
        });
        assert_eq!(parse_player("PpojKEO9RU0", &video_only).mode, "embed");
    }
}
