//! Persistent SQLite cache for link verdicts and rich embeds.
//!
//! Both tables are intentionally generic JSON payload caches so the command
//! layer owns serialization and TTL policy.

use crate::db::Database;
use crate::error::VeilResult;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

pub const VERDICT_TABLE: &str = "link_security_cache";
pub const EMBED_TABLE: &str = "embed_preview_cache";
const MAX_ROWS: i64 = 5000;
const PRUNE_WRITE_INTERVAL: u64 = 50;
const PRUNE_TIME_INTERVAL_SECS: i64 = 600;

static LINK_CACHE_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_PRUNE_AT: AtomicI64 = AtomicI64::new(0);

pub fn ensure_tables(db: &Database) -> VeilResult<()> {
    if db.is_link_cache_ready() {
        return Ok(());
    }
    db.execute(
        "CREATE TABLE IF NOT EXISTS link_security_cache (
            url TEXT PRIMARY KEY,
            verdict TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            cached_at INTEGER NOT NULL
        )",
        [],
    )?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS embed_preview_cache (
            url TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            cached_at INTEGER NOT NULL
        )",
        [],
    )?;
    db.mark_link_cache_ready();
    Ok(())
}

fn table_for(name: &str) -> &'static str {
    if name == VERDICT_TABLE { VERDICT_TABLE } else { EMBED_TABLE }
}

/// Returns `(payload_json, cached_at)` without TTL filtering.
pub fn read(db: &Database, table: &str, url: &str) -> Option<(String, i64)> {
    ensure_tables(db).ok()?;
    let table = table_for(table);
    db.query_row(
        &format!("SELECT payload_json, cached_at FROM {table} WHERE url = ?1"),
        [url],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .ok()
}

pub fn write(db: &Database, table: &str, url: &str, payload: &str, verdict: &str) -> VeilResult<()> {
    ensure_tables(db)?;
    let now = unix_now();
    if table == VERDICT_TABLE {
        db.execute(
            "INSERT OR REPLACE INTO link_security_cache (url, verdict, payload_json, cached_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![url, verdict, payload, now],
        )?;
    } else {
        db.execute(
            "INSERT OR REPLACE INTO embed_preview_cache (url, payload_json, cached_at)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![url, payload, now],
        )?;
    }
    let writes = LINK_CACHE_WRITE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let last_prune = LAST_PRUNE_AT.load(Ordering::Relaxed);
    if writes % PRUNE_WRITE_INTERVAL == 0 || now.saturating_sub(last_prune) >= PRUNE_TIME_INTERVAL_SECS {
        LAST_PRUNE_AT.store(now, Ordering::Relaxed);
        prune(db, table);
    }
    Ok(())
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Removes expired rows and caps the table at 5000 newest rows.
pub fn prune(db: &Database, table: &str) {
    let table = table_for(table);
    let _ = db.execute(
        &format!("DELETE FROM {table} WHERE cached_at < ?1"),
        [unix_now() - 30 * 24 * 60 * 60],
    );
    let _ = db.execute(
        &format!("DELETE FROM {table} WHERE url NOT IN (SELECT url FROM {table} ORDER BY cached_at DESC LIMIT {MAX_ROWS})"),
        [],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_db() -> (Database, PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!("ldchat-link-cache-{}.db", uuid::Uuid::new_v4()));
        (Database::open(&path).unwrap(), path)
    }

    #[test]
    fn verdict_survives_reopen() {
        let (db, path) = test_db();
        write(&db, VERDICT_TABLE, "https://example.com", r#"{"level":"safe"}"#, "safe").unwrap();
        drop(db);
        let reopened = Database::open(&path).unwrap();
        assert_eq!(read(&reopened, VERDICT_TABLE, "https://example.com").unwrap().0, r#"{"level":"safe"}"#);
        drop(reopened); let _ = std::fs::remove_file(path);
    }

    #[test]
    fn embed_survives_reopen() {
        let (db, path) = test_db();
        write(&db, EMBED_TABLE, "https://example.com", r#"{"kind":"web","title":"Example"}"#, "web").unwrap();
        drop(db);
        let reopened = Database::open(&path).unwrap();
        assert_eq!(read(&reopened, EMBED_TABLE, "https://example.com").unwrap().0, r#"{"kind":"web","title":"Example"}"#);
        drop(reopened); let _ = std::fs::remove_file(path);
    }

    #[test]
    fn expired_rows_are_ignored_by_ttl_check() {
        let (db, path) = test_db();
        write(&db, EMBED_TABLE, "https://old.example", r#"{"kind":"web"}"#, "web").unwrap();
        db.execute("UPDATE embed_preview_cache SET cached_at = cached_at - 1209601", []).unwrap();
        let (_, at) = read(&db, EMBED_TABLE, "https://old.example").unwrap();
        assert!(unix_now() - at > 14 * 24 * 60 * 60);
        drop(db); let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ensure_tables_marks_ready_once_per_database_open() {
        let (mut db, path) = test_db();
        assert!(!db.is_link_cache_ready());
        ensure_tables(&db).unwrap();
        assert!(db.is_link_cache_ready());
        db.force_close().unwrap();
        assert!(!db.is_link_cache_ready());
        ensure_tables(&db).unwrap();
        assert!(db.is_link_cache_ready());
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
