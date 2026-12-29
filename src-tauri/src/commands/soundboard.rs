//! Soundboard usage stats — persisted in the local SQLite database.

use serde::Serialize;
use tauri::State;

use crate::error::VeilResult;
use crate::state::AppState;

fn ensure_table(db: &crate::db::Database) -> VeilResult<()> {
    db.execute(
        "CREATE TABLE IF NOT EXISTS soundboard_stats (
            id         TEXT PRIMARY KEY,
            play_count INTEGER NOT NULL DEFAULT 0,
            favorite   INTEGER NOT NULL DEFAULT 0
        )",
        [],
    )?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS soundboard_favorites (
            id   TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            url  TEXT NOT NULL
        )",
        [],
    )?;
    Ok(())
}

#[tauri::command]
pub async fn soundboard_register_play(
    id: String,
    state: State<'_, AppState>,
) -> Result<u32, crate::error::VeilError> {
    let db = state.db.read().await;
    ensure_table(&db)?;
    db.execute(
        "INSERT INTO soundboard_stats (id, play_count, favorite) VALUES (?1, 1, 0)
         ON CONFLICT(id) DO UPDATE SET play_count = soundboard_stats.play_count + 1",
        rusqlite::params![id],
    )?;
    let count: i64 = db.query_row(
        "SELECT play_count FROM soundboard_stats WHERE id = ?1",
        rusqlite::params![id],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as u32)
}

#[tauri::command]
pub async fn soundboard_toggle_favorite(
    id: String,
    name: Option<String>,
    url: Option<String>,
    state: State<'_, AppState>,
) -> Result<bool, crate::error::VeilError> {
    let db = state.db.read().await;
    ensure_table(&db)?;
    let is_custom = url.as_deref().map_or(true, |u| u.trim().is_empty());
    let favorite = if is_custom {
        let cur: i64 = db
            .query_row(
                "SELECT favorite FROM soundboard_stats WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        cur == 0
    } else {
        let exists: i64 = db.query_row(
            "SELECT COUNT(*) FROM soundboard_favorites WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        )?;
        if exists > 0 {
            db.execute("DELETE FROM soundboard_favorites WHERE id = ?1", rusqlite::params![id])?;
            false
        } else {
            if let (Some(name), Some(url)) = (name, url) {
                if !url.trim().is_empty() {
                    db.execute(
                        "INSERT OR REPLACE INTO soundboard_favorites (id, name, url) VALUES (?1, ?2, ?3)",
                        rusqlite::params![id, name, url],
                    )?;
                }
            }
            true
        }
    };
    db.execute(
        "INSERT INTO soundboard_stats (id, play_count, favorite) VALUES (?1, 0, ?2)
         ON CONFLICT(id) DO UPDATE SET favorite = ?2",
        rusqlite::params![id, favorite as i32],
    )?;
    Ok(favorite)
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MyInstantsSound {
    pub id: String,
    pub name: String,
    pub url: String,
}

fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn decode_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#x27;", "'")
}

fn scrape_myinstants(html: &str) -> Vec<MyInstantsSound> {
    static PLAY_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"onclick="play\('([^']+)'\s*,\s*'[^']*'\s*,\s*'([^']+)'\)"#).ok()
    });
    static NAME_RE: once_cell::sync::Lazy<Option<regex::Regex>> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"instant-link[^>]*>([^<]+)<"#).ok()
    });
    let (Some(play_re), Some(name_re)) = (PLAY_RE.as_ref(), NAME_RE.as_ref()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for chunk in html.split("<div class=\"instant\">").skip(1) {
        let (Some(play), Some(name)) = (play_re.captures(chunk), name_re.captures(chunk)) else { continue };
        let path = play.get(1).map(|m| m.as_str()).unwrap_or("");
        let slug = play.get(2).map(|m| m.as_str()).unwrap_or("");
        if slug.is_empty() || !seen.insert(slug.to_string()) { continue; }
        out.push(MyInstantsSound {
            id: slug.to_string(),
            name: decode_entities(name.get(1).map(|m| m.as_str()).unwrap_or("Ses").trim()),
            url: format!("https://www.myinstants.com{}", if path.starts_with('/') { path.to_string() } else { format!("/{path}") }),
        });
        if out.len() >= 42 { break; }
    }
    out
}

#[tauri::command]
pub async fn fetch_myinstants(
    endpoint: String,
    query: String,
    page: u32,
) -> Result<Vec<MyInstantsSound>, crate::error::VeilError> {
    let endpoint = match endpoint.as_str() {
        "trending" | "best" | "search" => endpoint,
        _ => return Err(crate::error::VeilError::InvalidInput("Geçersiz MyInstants ucu".into())),
    };
    let page = page.max(1);
    let client = crate::network::http_pool::client_default();

    // 1) Our cached VPS proxy.
    let proxy_url = format!(
        "https://ttmadethat.shop/api/myinstants/{}?q={}&page={}",
        endpoint,
        enc(&query),
        page
    );
    if let Ok(res) = client
        .get(&proxy_url)
        .timeout(std::time::Duration::from_secs(15))
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) LD-Chat/1.0",
        )
        .send()
        .await
    {
        if res.status().is_success() {
            if let Ok(json) = res.json::<serde_json::Value>().await {
                if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                    let parsed: Vec<MyInstantsSound> = items.iter().filter_map(|item| {
                        Some(MyInstantsSound {
                            id: item.get("id")?.as_str()?.to_string(),
                            name: item.get("name")?.as_str()?.to_string(),
                            url: item.get("url")?.as_str()?.to_string(),
                        })
                    }).collect();
                    if !parsed.is_empty() { return Ok(parsed); }
                }
            }
        }
    }

    // 2) Direct scrape fallback; never surface a "Failed to fetch" to the UI.
    let direct = match endpoint.as_str() {
        "search" => format!("https://www.myinstants.com/search/?name={}&page={}", enc(&query), page),
        "best" => format!("https://www.myinstants.com/index/tr/?sort=best&page={}", page),
        _ => format!("https://www.myinstants.com/index/tr/?page={}", page),
    };
    let html = client
        .get(&direct)
        .timeout(std::time::Duration::from_secs(15))
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) LD-Chat/1.0",
        )
        .send()
        .await
        .map_err(|e| crate::error::VeilError::Network(e.to_string()))?
        .text()
        .await
        .map_err(|e| crate::error::VeilError::Network(e.to_string()))?;
    Ok(scrape_myinstants(&html))
}
