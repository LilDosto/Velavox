//! Offline link safety engine.
//!
//! Everything in `static_scan` is local, deterministic and performs no network
//! I/O. The only network step is the existing URLhaus lookup, which is invoked
//! explicitly by the link-guard modal after the user presses "Linki Tara".

use serde::{Deserialize, Serialize};

use crate::error::VeilError;
use crate::state::AppState;
use super::link_cache;
use tauri::State;
use std::net::IpAddr;
use url::{Host, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreatLevel {
    Safe,
    Unknown,
    Dangerous,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkVerdict {
    pub level: ThreatLevel,
    pub reasons: Vec<String>,
    pub normalized_url: String,
    pub display_domain: String,
    pub registrable_domain: Option<String>,
    pub is_punycode: bool,
    pub is_http: bool,
}

const BRANDS: &[&str] = &[
    "discord", "steam", "google", "youtube", "github", "paypal", "instagram", "facebook",
    "twitter", "netflix", "spotify", "whatsapp", "telegram", "microsoft", "apple", "amazon",
    "steamcommunity", "playstation", "roblox", "epicgames", "riotgames", "battlenet",
    "twitch", "tiktok", "binance", "coinbase",
];

const SHORTENERS: &[&str] = &[
    "bit.ly", "t.co", "tinyurl.com", "goo.gl", "is.gd", "buff.ly", "ow.ly", "cutt.ly",
    "shorturl.at", "rebrand.ly", "rb.gy", "s.id",
];

const GRABBERS: &[&str] = &[
    "grabify.link", "grabify.org", "iplogger.org", "iplogger.com", "iplogger.ru",
    "2no.co", "yip.su", "iplis.ru", "02ip.ru", "iplogger.co", "ipgrabber.ru",
    "blasze.com", "blasze.tk", "whatstheirip.com", "ps3cfw.com", "trackip.net",
];

const DANGEROUS_EXTENSIONS: &[&str] = &[
    "exe", "msi", "scr", "bat", "cmd", "ps1", "lnk", "jar", "vbs", "vbe", "hta", "com",
    "pif", "reg", "dll", "apk", "dmg", "iso", "img",
];

fn normalize_raw(raw: &str) -> String {
    let mut value = raw.trim().to_string();
    while value
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | ')' | ']' | '}'))
    {
        value.pop();
    }
    if value.to_ascii_lowercase().starts_with("www.") {
        value = format!("https://{value}");
    }
    value
}

fn registrable(host: &str) -> Option<String> {
    psl::domain_str(host).map(|d| d.trim_end_matches('.').to_ascii_lowercase())
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            row.push((prev[j + 1] + 1).min(row[j] + 1).min(prev[j] + cost));
        }
        prev = row;
    }
    prev[b.len()]
}

fn has_dangerous_extension(url: &Url) -> bool {
    let path = url.path().trim_end_matches('/').to_ascii_lowercase();
    let last = path.rsplit('/').next().unwrap_or("");
    let ext = last.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    DANGEROUS_EXTENSIONS.contains(&ext)
}

/// Scan a URL using only local rules. Never performs network I/O.
pub fn static_scan(raw: &str) -> LinkVerdict {
    let normalized = normalize_raw(raw);
    let parsed = Url::parse(&normalized);
    let Ok(url) = parsed else {
        return LinkVerdict {
            level: ThreatLevel::Dangerous,
            reasons: vec!["Geçersiz veya ayrıştırılamayan URL".into()],
            normalized_url: normalized,
            display_domain: String::new(),
            registrable_domain: None,
            is_punycode: false,
            is_http: false,
        };
    };

    let mut reasons: Vec<String> = Vec::new();
    let is_http = url.scheme() == "http";
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let is_punycode = host.contains("xn--");
    let reg = registrable(&host);
    let display_domain = host.strip_prefix("www.").unwrap_or(&host).to_string();

    if url.scheme() != "http" && url.scheme() != "https" {
        reasons.push("Yalnızca HTTP/HTTPS bağlantılarına izin verilir".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        reasons.push("URL içinde kullanıcı bilgisi (@) var — gerçek hedef gizleniyor".into());
    }
    if is_punycode {
        reasons.push("Punycode (xn--) alan adı — homograph saldırısı olabilir".into());
    }
    if host.chars().any(|c| !c.is_ascii()) {
        reasons.push("ASCII dışı karakter içeren alan adı".into());
    }

    match url.host() {
        Some(Host::Ipv4(_)) | Some(Host::Ipv6(_)) => {
            reasons.push("Ham IP adresi kullanılıyor".into());
        }
        _ => {}
    }
    if host.parse::<IpAddr>().is_ok() {
        reasons.push("Ham IP adresi kullanılıyor".into());
    }

    if let Some(port) = url.port() {
        if port != 80 && port != 443 {
            reasons.push(format!("Standart dışı port: {port}"));
        }
    }
    if host.split('.').filter(|p| !p.is_empty()).count() > 4 {
        reasons.push("Aşırı sayıda alt alan adı".into());
    }
    if is_http {
        reasons.push("Şifrelenmemiş HTTP bağlantısı (HTTPS değil)".into());
    }
    if has_dangerous_extension(&url) {
        reasons.push("Doğrudan çalıştırılabilir/tehlikeli dosya uzantısı".into());
    }

    let host_no_port = host.split(':').next().unwrap_or(&host);
    if GRABBERS.iter().any(|g| host_no_port == *g || host_no_port.ends_with(&format!(".{g}"))) {
        reasons.push("Bilinen IP logger / bağlantı izleyici alan adı".into());
    }
    if SHORTENERS.iter().any(|s| host_no_port == *s || host_no_port.ends_with(&format!(".{s}"))) {
        reasons.push("Kısaltılmış bağlantı — gerçek hedef gizli".into());
    }

    if let Some(reg_domain) = &reg {
        let base = reg_domain.split('.').next().unwrap_or("");
        const KNOWN_BRAND_INFRA: &[&str] = &[
            "githubusercontent", "githubassets", "googleapis", "googleusercontent",
            "discordapp", "discordassets", "steamstatic", "twitchassets",
        ];
        let typo = BRANDS.iter().any(|brand| {
            let brand = *brand;
            if base == brand {
                return false;
            }
            if KNOWN_BRAND_INFRA.contains(&base) {
                return false;
            }
            levenshtein(base, brand) <= 1
                || (base.starts_with(brand)
                    && base.len() > brand.len()
                    && base.len() <= brand.len() + 6)
        });
        if typo {
            reasons.push(format!("Marka taklidi olabilecek alan adı: {reg_domain}"));
        }
        // Brand used as a decoy subdomain, e.g. discord.com.evil.example.
        let labels: Vec<&str> = host.split('.').collect();
        if labels.len() > 2 {
            let decoy = labels[..labels.len() - 2]
                .iter()
                .any(|label| BRANDS.contains(label));
            if decoy && !BRANDS.contains(&base) {
                reasons.push("Popüler marka alt alan adında taklit ediliyor".into());
            }
        }
    }

    reasons.sort();
    reasons.dedup();
    let level = if reasons.iter().any(|r| {
        r.contains("Punycode")
            || r.contains("IP adresi")
            || r.contains("kullanıcı bilgisi")
            || r.contains("tehlikeli dosya")
            || r.contains("IP logger")
            || r.contains("Marka taklidi")
            || r.contains("marka alt alan")
            || r.contains("Geçersiz")
            || r.contains("HTTP/HTTPS")
            || r.contains("ASCII dışı")
    }) {
        ThreatLevel::Dangerous
    } else if reasons.is_empty() {
        ThreatLevel::Safe
    } else {
        ThreatLevel::Unknown
    };

    LinkVerdict {
        level,
        reasons,
        normalized_url: url.to_string(),
        display_domain,
        registrable_domain: reg,
        is_punycode,
        is_http,
    }
}

/// Open a URL in the OS default browser from Rust. This is the single
/// fallback path used by the webview when the JS opener scope rejects a URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineScanResult {
    pub status: String,
    pub final_url: String,
    pub redirects: u32,
    pub content_type: String,
    pub matches: Vec<String>,
    pub warnings: Vec<String>,
}

fn scan_key() -> &'static str {
    option_env!("LD_SCAN_KEY").unwrap_or("24d57f36b01a6139c9ae95c70ec22346395a64238ba096b1")
}

/// Phase 2: ask the Turkey-hosted zero-log scanner to resolve redirects and
/// check live threat feeds. No URL is ever logged by the service.
#[tauri::command]
pub async fn scan_link_online(url: String, state: State<'_, AppState>) -> Result<OnlineScanResult, VeilError> {
    {
        let db = state.db.read().await;
        if let Some((payload, at)) = link_cache::read(&db, link_cache::VERDICT_TABLE, &url) {
            if let Ok(cached) = serde_json::from_str::<OnlineScanResult>(&payload) {
                let ttl = if cached.status == "clean" || cached.status == "malicious" { 30 * 86400 } else { 3600 };
                if link_cache::unix_now() - at <= ttl { return Ok(cached); }
            }
        }
    }
    static SHARED_SCAN_CLIENT: once_cell::sync::Lazy<reqwest::Client> =
        once_cell::sync::Lazy::new(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .user_agent("LD-Chat-LinkScan/1.0")
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        });
    let response = SHARED_SCAN_CLIENT
        .post("https://translate.ttmadethat.shop/api/scan-link")
        .header("X-LD-Scan-Key", scan_key())
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("online link scan failed: {e}");
            VeilError::Network("Çevrimiçi tarama servisine şu an ulaşılamadı.".into())
        })?;
    if !response.status().is_success() {
        return Err(VeilError::Network(
            "Çevrimiçi tarama servisine şu an ulaşılamadı.".into(),
        ));
    }
    response.json::<OnlineScanResult>().await.map_err(|e| {
        tracing::warn!("online link scan response invalid: {e}");
        VeilError::Network("Çevrimiçi tarama servisine şu an ulaşılamadı.".into())
    })
}

#[tauri::command]
pub async fn open_external_url(url: String, app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let parsed = Url::parse(&normalize_raw(&url)).map_err(|e| format!("Geçersiz URL: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("Yalnızca HTTP/HTTPS bağlantıları açılabilir".into());
    }
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|e| format!("Bağlantı açılamadı: {e}"))
}

#[tauri::command]
pub fn scan_link(url: String, state: State<'_, AppState>) -> LinkVerdict {
    let verify = || {
        let db = state.db.try_read().ok()?;
        let (payload, at) = link_cache::read(&db, link_cache::VERDICT_TABLE, &url)?;
        let verdict: LinkVerdict = serde_json::from_str(&payload).ok()?;
        let ttl = if verdict.level == ThreatLevel::Unknown { 3600 } else { 30 * 86400 };
        (link_cache::unix_now() - at <= ttl).then_some(verdict)
    };
    if let Some(hit) = verify() { return hit; }
    let verdict = static_scan(&url);
    let level = match verdict.level { ThreatLevel::Safe => "safe", ThreatLevel::Unknown => "unknown", ThreatLevel::Dangerous => "dangerous" };
    if let Ok(db) = state.db.try_read() {
        let _ = link_cache::write(&db, link_cache::VERDICT_TABLE, &url, &serde_json::to_string(&verdict).unwrap_or_default(), level);
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(url: &str) -> ThreatLevel {
        static_scan(url).level
    }

    #[test]
    fn clean_https_is_safe() {
        let v = static_scan("https://example.com/path?q=1");
        assert_eq!(v.level, ThreatLevel::Safe);
        assert_eq!(v.display_domain, "example.com");
        assert_eq!(v.registrable_domain.as_deref(), Some("example.com"));
    }

    #[test]
    fn http_is_unknown() {
        let v = static_scan("http://example.com/");
        assert_eq!(v.level, ThreatLevel::Unknown);
        assert!(v.reasons.iter().any(|r| r.contains("HTTP")));
    }

    #[test]
    fn userinfo_is_dangerous() {
        let v = static_scan("https://discord.com@evil.example/login");
        assert_eq!(v.level, ThreatLevel::Dangerous);
        assert!(v.reasons.iter().any(|r| r.contains("@")));
    }

    #[test]
    fn raw_ip_is_dangerous() {
        assert_eq!(level("http://192.168.1.10/login"), ThreatLevel::Dangerous);
        assert_eq!(level("https://[2001:db8::1]/"), ThreatLevel::Dangerous);
    }

    #[test]
    fn punycode_is_dangerous() {
        assert_eq!(level("https://xn--80ak6aa92e.com/"), ThreatLevel::Dangerous);
    }

    #[test]
    fn dangerous_extension_is_dangerous() {
        assert_eq!(level("https://example.com/setup.exe"), ThreatLevel::Dangerous);
        assert_eq!(level("https://example.com/a/b/script.ps1?x=1"), ThreatLevel::Dangerous);
    }

    #[test]
    fn grabber_is_dangerous() {
        assert_eq!(level("https://grabify.link/abc"), ThreatLevel::Dangerous);
        assert_eq!(level("https://iplogger.org/xyz"), ThreatLevel::Dangerous);
    }

    #[test]
    fn typosquat_is_dangerous() {
        assert_eq!(level("https://dlscord.gift/"), ThreatLevel::Dangerous);
        assert_eq!(level("https://steamcommnunity.com/"), ThreatLevel::Dangerous);
        assert_eq!(level("https://discord.com/"), ThreatLevel::Safe);
    }

    #[test]
    fn shortener_is_unknown() {
        assert_eq!(level("https://bit.ly/abc"), ThreatLevel::Unknown);
    }

    #[test]
    fn nonstandard_port_is_unknown() {
        assert_eq!(level("https://example.com:8443/"), ThreatLevel::Unknown);
    }

    #[test]
    fn excessive_subdomains_is_unknown() {
        assert_eq!(level("https://a.b.c.d.example.com/"), ThreatLevel::Unknown);
    }

    #[test]
    fn www_is_normalized_to_https() {
        let v = static_scan("www.example.com");
        assert_eq!(v.normalized_url, "https://www.example.com/");
        assert_eq!(v.level, ThreatLevel::Safe);
    }

    #[test]
    fn invalid_scheme_is_dangerous() {
        assert_eq!(level("javascript:alert(1)"), ThreatLevel::Dangerous);
    }
}
