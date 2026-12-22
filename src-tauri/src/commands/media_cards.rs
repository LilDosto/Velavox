//! Steam ve AniList bağlantıları için zengin medya kartı (tek çağrı, tek kart).
//!
//! Üçüncü taraf HTML sayfası kazınmaz: Steam'in resmî `appdetails` uç noktası
//! ve AniList GraphQL API'si kullanılır. Sonuçlar 10 dakika bellek içi
//! önbelleğe alınır — aynı bağlantı için tekrar ağ isteği atılmaz.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

use crate::error::VeilError;

const TIMEOUT: Duration = Duration::from_secs(8);
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_MAX: usize = 200;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const MAX_SUMMARY_CHARS: usize = 400;
const MAX_GENRES: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaCard {
    pub kind: String,
    pub title: String,
    pub cover_url: Option<String>,
    pub url: String,
    pub score: Option<f64>,
    pub badge: Option<String>,
    pub genres: Vec<String>,
    pub summary: Option<String>,
}

static CACHE: Lazy<Mutex<HashMap<String, (Instant, MediaCard)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn cache_get(key: &str) -> Option<MediaCard> {
    let guard = CACHE.lock().ok()?;
    let (stored_at, card) = guard.get(key)?;
    if stored_at.elapsed() < CACHE_TTL {
        Some(card.clone())
    } else {
        None
    }
}

fn cache_put(key: String, card: &MediaCard) {
    let Ok(mut guard) = CACHE.lock() else {
        return;
    };
    if guard.len() >= CACHE_MAX {
        guard.retain(|_, (stored_at, _)| stored_at.elapsed() < CACHE_TTL);
    }
    guard.insert(key, (Instant::now(), card.clone()));
}

#[tauri::command]
pub async fn fetch_media_card(url: String) -> Result<MediaCard, VeilError> {
    let raw = url.trim();
    if raw.is_empty() {
        return Err(VeilError::InvalidInput("Geçersiz bağlantı.".into()));
    }

    if let Some(app_id) = steam_app_id(raw) {
        let key = format!("steam:{app_id}");
        if let Some(card) = cache_get(&key) {
            return Ok(card);
        }
        let card = fetch_steam(&app_id, raw).await?;
        cache_put(key, &card);
        return Ok(card);
    }

    if let Some((kind, id)) = anilist_ref(raw) {
        let key = format!("anilist:{kind}:{id}");
        if let Some(card) = cache_get(&key) {
            return Ok(card);
        }
        let card = fetch_anilist(&kind, id, raw).await?;
        cache_put(key, &card);
        return Ok(card);
    }

    Err(VeilError::InvalidInput(
        "Bu bağlantı için medya kartı desteklenmiyor.".into(),
    ))
}

// ── Bağlantı çözümleme ─────────────────────────────────────────────────────

fn is_app_id(segment: &str) -> bool {
    !segment.is_empty() && segment.len() <= 10 && segment.chars().all(|c| c.is_ascii_digit())
}

/// `store.steampowered.com/app/{id}`, `.../agecheck/app/{id}`,
/// `steam://store/{id}` / `steam://run/{id}`.
fn steam_app_id(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    match parsed.scheme() {
        "steam" => parsed
            .path_segments()?
            .find(|segment| is_app_id(segment))
            .map(str::to_string),
        "http" | "https" => {
            let host = parsed.host_str()?.to_ascii_lowercase();
            if host != "store.steampowered.com" && host != "steampowered.com" {
                return None;
            }
            let segments: Vec<&str> = parsed.path_segments()?.collect();
            segments
                .windows(2)
                .find(|pair| pair[0] == "app" && is_app_id(pair[1]))
                .map(|pair| pair[1].to_string())
        }
        _ => None,
    }
}

/// `anilist.co/anime/{id}` veya `anilist.co/manga/{id}`.
fn anilist_ref(raw: &str) -> Option<(String, u64)> {
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(host.as_str());
    if host != "anilist.co" {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.collect();
    let kind = match segments.first().copied()? {
        "anime" => "anime",
        "manga" => "manga",
        _ => return None,
    };
    let id = segments.get(1)?.parse::<u64>().ok()?;
    Some((kind.to_string(), id))
}

// ── Steam ──────────────────────────────────────────────────────────────────

async fn fetch_steam(app_id: &str, original_url: &str) -> Result<MediaCard, VeilError> {
    let api = format!(
        "https://store.steampowered.com/api/appdetails?appids={app_id}&cc=tr&l=turkish"
    );
    let body = get_json(&api, "Steam").await?;
    let data = body
        .get(app_id)
        .and_then(|entry| entry.get("data"))
        .filter(|data| !data.is_null())
        .ok_or_else(|| {
            VeilError::Network("Steam'de bu uygulama bulunamadı — bağlantıyı kontrol et.".into())
        })?;

    let title = data
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Steam")
        .to_string();
    let cover_url = data
        .get("header_image")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let summary = data
        .get("short_description")
        .and_then(|v| v.as_str())
        .map(strip_html)
        .filter(|s| !s.is_empty())
        .map(|s| truncate(&s, MAX_SUMMARY_CHARS));
    let genres: Vec<String> = data
        .get("genres")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|g| g.get("description").and_then(|v| v.as_str()))
                .take(MAX_GENRES)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    Ok(MediaCard {
        kind: "steam".into(),
        title,
        cover_url,
        url: original_url.to_string(),
        score: None,
        badge: steam_badge(data),
        genres,
        summary,
    })
}

/// Fiyat rozeti: "199,00 TL" ya da indirimliyse "39,99 TL · %80 indirim".
fn steam_badge(data: &serde_json::Value) -> Option<String> {
    if data.get("is_free").and_then(|v| v.as_bool()) == Some(true) {
        return Some("Ücretsiz".into());
    }
    let price = data.get("price_overview")?;
    let final_price = price.get("final_formatted").and_then(|v| v.as_str())?;
    let discount = price
        .get("discount_percent")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Some(if discount > 0 {
        format!("{final_price} · %{discount} indirim")
    } else {
        final_price.to_string()
    })
}

// ── AniList ────────────────────────────────────────────────────────────────

async fn fetch_anilist(kind: &str, id: u64, original_url: &str) -> Result<MediaCard, VeilError> {
    let media_type = if kind == "manga" { "MANGA" } else { "ANIME" };
    let query = format!(
        "query($id:Int){{Media(id:$id,type:{media_type}){{title{{romaji english}} \
         coverImage{{large}} averageScore episodes chapters genres description(asHtml:false)}}}}"
    );
    let payload = serde_json::json!({ "query": query, "variables": { "id": id } });

    let resp = http_client()?
        .post("https://graphql.anilist.co")
        .json(&payload)
        .send()
        .await
        .map_err(|_| {
            VeilError::Network("AniList'e ulaşılamadı — internet bağlantını kontrol et.".into())
        })?;
    if !resp.status().is_success() {
        return Err(VeilError::Network(format!(
            "AniList hata döndürdü ({}).",
            resp.status().as_u16()
        )));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|_| VeilError::Network("AniList yanıtı okunamadı.".into()))?;

    let media = body
        .get("data")
        .and_then(|d| d.get("Media"))
        .filter(|m| !m.is_null())
        .ok_or_else(|| VeilError::Network("AniList'te bu başlık bulunamadı.".into()))?;

    let title = media
        .get("title")
        .and_then(|t| {
            t.get("romaji")
                .and_then(|v| v.as_str())
                .or_else(|| t.get("english").and_then(|v| v.as_str()))
        })
        .unwrap_or("AniList")
        .to_string();
    let cover_url = media
        .get("coverImage")
        .and_then(|c| c.get("large"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let score = media.get("averageScore").and_then(|v| v.as_f64());
    let genres: Vec<String> = media
        .get("genres")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|g| g.as_str())
                .take(MAX_GENRES)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let summary = media
        .get("description")
        .and_then(|v| v.as_str())
        .map(strip_html)
        .filter(|s| !s.is_empty())
        .map(|s| truncate(&s, MAX_SUMMARY_CHARS));

    Ok(MediaCard {
        kind: kind.to_string(),
        title,
        cover_url,
        url: original_url.to_string(),
        score,
        badge: anilist_badge(media, kind, score),
        genres,
        summary,
    })
}

/// "24 bölüm · 85 puan" / "12 cilt · 78 puan" (parça yoksa atlanır).
fn anilist_badge(media: &serde_json::Value, kind: &str, score: Option<f64>) -> Option<String> {
    let (field, unit) = if kind == "manga" {
        ("chapters", "cilt")
    } else {
        ("episodes", "bölüm")
    };
    let mut parts = Vec::new();
    if let Some(count) = media.get(field).and_then(|v| v.as_u64()) {
        parts.push(format!("{count} {unit}"));
    }
    if let Some(score) = score {
        parts.push(format!("{} puan", score.round() as u64));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

// ── Yardımcılar ────────────────────────────────────────────────────────────

fn http_client() -> Result<reqwest::Client, VeilError> {
    static SHARED_MEDIA_CARD_CLIENT: once_cell::sync::Lazy<reqwest::Client> =
        once_cell::sync::Lazy::new(|| {
            reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent(USER_AGENT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        });
    Ok(SHARED_MEDIA_CARD_CLIENT.clone())
}

async fn get_json(url: &str, service: &str) -> Result<serde_json::Value, VeilError> {
    let resp = http_client()?
        .get(url)
        .send()
        .await
        .map_err(|_| {
            VeilError::Network(format!(
                "{service}'e ulaşılamadı — internet bağlantını kontrol et."
            ))
        })?;
    if !resp.status().is_success() {
        return Err(VeilError::Network(format!(
            "{service} hata döndürdü ({}).",
            resp.status().as_u16()
        )));
    }
    resp.json()
        .await
        .map_err(|_| VeilError::Network(format!("{service} yanıtı okunamadı.")))
}

/// Etiketleri atar, temel HTML varlıklarını çözer, boşlukları tekilleştirir.
fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                // Satır içi etiketler bitişik kelimeleri birleştirmesin.
                if !out.ends_with(char::is_whitespace) && !out.is_empty() {
                    out.push(' ');
                }
            }
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            _ => out.push(ch),
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Karakter sınırında keser (çok baytlı UTF-8'i bozmaz).
fn truncate(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut truncated: String = input.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_steam_html() {
        assert_eq!(
            strip_html("<b>Half-Life</b> &amp; <i>friends</i>"),
            "Half-Life & friends"
        );
        assert_eq!(strip_html("a<br>b"), "a b");
        assert_eq!(strip_html("  çok   boşluk  "), "çok boşluk");
    }

    #[test]
    fn detects_steam_app_links() {
        let cases = [
            ("https://store.steampowered.com/app/730/CSGO/", Some("730")),
            ("https://store.steampowered.com/agecheck/app/570/", Some("570")),
            ("steam://store/440", Some("440")),
            ("https://store.steampowered.com/bundle/10", None),
            ("https://example.com/app/730", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                steam_app_id(input).as_deref(),
                expected,
                "input: {input}"
            );
        }
    }

    #[test]
    fn detects_anilist_links() {
        assert_eq!(
            anilist_ref("https://anilist.co/anime/1"),
            Some(("anime".to_string(), 1))
        );
        assert_eq!(
            anilist_ref("https://www.anilist.co/manga/30002/Berserk/"),
            Some(("manga".to_string(), 30002))
        );
        assert_eq!(anilist_ref("https://anilist.co/user/1"), None);
    }

    #[test]
    fn builds_anilist_badges() {
        let anime = serde_json::json!({ "episodes": 24, "chapters": null });
        assert_eq!(
            anilist_badge(&anime, "anime", Some(85.4)).as_deref(),
            Some("24 bölüm · 85 puan")
        );
        let manga = serde_json::json!({ "episodes": null, "chapters": 12 });
        assert_eq!(
            anilist_badge(&manga, "manga", None).as_deref(),
            Some("12 cilt")
        );
        assert_eq!(anilist_badge(&serde_json::json!({}), "anime", None), None);
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("kısa", 10), "kısa");
        assert_eq!(truncate("çok uzun bir metin", 3), "çok…");
    }
}
