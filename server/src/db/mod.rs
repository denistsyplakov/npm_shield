//! SQLite storage. All SQL of the project lives in this module.

mod stats;
#[cfg(test)]
mod tests;

pub use stats::{Period, SeriesPoint, Stats, TopBlocked};

use std::{
    collections::HashSet,
    fs,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, bail};
use chrono::{DateTime, Local, NaiveDate, TimeDelta, Utc};
use rusqlite::{Connection, OptionalExtension, Result, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::packument::{Filtered, VersionRef};

const DB_FILE: &str = "npm-shield.db";
const SCHEMA_VERSION: i64 = 1;
/// A hidden version leaves the list when it has not been requested for this long.
const HIDDEN_RETENTION: TimeDelta = TimeDelta::days(7);
const EVICTION_BATCH: i64 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub min_age_days: u32,
    pub cache_limit_gb: u32,
    pub downloads_filter_enabled: bool,
    pub min_downloads: u64,
}

impl Settings {
    /// 1 GB is 10⁹ bytes.
    pub fn cache_limit_bytes(&self) -> u64 {
        u64::from(self.cache_limit_gb) * 1_000_000_000
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub package: String,
    pub version: String,
    pub published_at: Option<DateTime<Utc>>,
    pub approved_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproveOutcome {
    Approved,
    /// The version is not in the list of hidden versions.
    NotHidden,
    AlreadyApproved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenVersion {
    pub package: String,
    pub version: String,
    pub published_at: Option<DateTime<Utc>>,
    pub last_requested_at: DateTime<Utc>,
    pub approved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditAction {
    Approve,
    Revoke,
}

impl AuditAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Revoke => "revoke",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub action: AuditAction,
    pub package: String,
    pub version: String,
    pub username: String,
}

#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Part of the package name, case-insensitive.
    pub package: Option<String>,
    pub action: Option<AuditAction>,
    /// Only entries older than the one with this id.
    pub before: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadCount {
    pub count: u64,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    Packument,
    Tarball,
}

impl CacheKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Packument => "packument",
            Self::Tarball => "tarball",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub kind: CacheKind,
    pub key: String,
    pub file: String,
    pub size: u64,
    pub last_access_at: DateTime<Utc>,
    pub etag: Option<String>,
    pub validated_at: Option<DateTime<Utc>>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Opens the database in `data_dir`, creating the directory and the schema on first use.
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("не удалось создать каталог данных {}", data_dir.display()))?;
        let path = data_dir.join(DB_FILE);
        let mut conn = Connection::open(&path)
            .with_context(|| format!("не удалось открыть базу данных {}", path.display()))?;
        init(&mut conn)
            .with_context(|| format!("не удалось подготовить базу данных {}", path.display()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    // A panic cannot leave a half-applied change (transactions roll back), so poisoning is ignored.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn transaction<T>(&self, run: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let value = run(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    // --- settings ---

    pub fn settings(&self) -> Result<Settings> {
        self.conn().query_row(
            "SELECT min_age_days, cache_limit_gb, downloads_filter_enabled, min_downloads
             FROM settings WHERE id = 1",
            [],
            |row| {
                Ok(Settings {
                    min_age_days: row.get(0)?,
                    cache_limit_gb: row.get(1)?,
                    downloads_filter_enabled: row.get(2)?,
                    min_downloads: get_u64(row, 3)?,
                })
            },
        )
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        self.conn().execute(
            "UPDATE settings SET min_age_days = ?1, cache_limit_gb = ?2,
                 downloads_filter_enabled = ?3, min_downloads = ?4
             WHERE id = 1",
            params![
                settings.min_age_days,
                settings.cache_limit_gb,
                settings.downloads_filter_enabled,
                settings.min_downloads as i64,
            ],
        )?;
        Ok(())
    }

    // --- approvals and audit log ---

    /// Approves a version from the hidden list and logs it in the same transaction.
    pub fn approve(
        &self,
        package: &str,
        version: &str,
        username: &str,
        now: DateTime<Utc>,
    ) -> Result<ApproveOutcome> {
        self.transaction(|tx| {
            let approved: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM approvals WHERE package = ?1 AND version = ?2)",
                [package, version],
                |row| row.get(0),
            )?;
            if approved {
                return Ok(ApproveOutcome::AlreadyApproved);
            }
            let inserted = tx.execute(
                "INSERT INTO approvals (package, version, published_at, approved_at)
                 SELECT package, version, published_at, ?3 FROM hidden_versions
                 WHERE package = ?1 AND version = ?2 AND last_requested_at >= ?4",
                params![package, version, to_ms(now), to_ms(now - HIDDEN_RETENTION)],
            )?;
            if inserted == 0 {
                return Ok(ApproveOutcome::NotHidden);
            }
            log_action(tx, AuditAction::Approve, package, version, username, now)?;
            Ok(ApproveOutcome::Approved)
        })
    }

    /// Revokes an approval and logs it in the same transaction. `false` if there was none.
    pub fn revoke(
        &self,
        package: &str,
        version: &str,
        username: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.transaction(|tx| {
            let deleted = tx.execute(
                "DELETE FROM approvals WHERE package = ?1 AND version = ?2",
                [package, version],
            )?;
            if deleted == 0 {
                return Ok(false);
            }
            log_action(tx, AuditAction::Revoke, package, version, username, now)?;
            Ok(true)
        })
    }

    /// All approvals, newest first.
    pub fn approvals(&self) -> Result<Vec<Approval>> {
        self.conn()
            .prepare_cached(
                "SELECT package, version, published_at, approved_at FROM approvals
                 ORDER BY approved_at DESC, package, version",
            )?
            .query_map([], |row| {
                Ok(Approval {
                    package: row.get(0)?,
                    version: row.get(1)?,
                    published_at: get_opt_time(row, 2)?,
                    approved_at: get_time(row, 3)?,
                })
            })?
            .collect()
    }

    pub fn approved_versions(&self, package: &str) -> Result<HashSet<String>> {
        self.conn()
            .prepare_cached("SELECT version FROM approvals WHERE package = ?1")?
            .query_map([package], |row| row.get(0))?
            .collect()
    }

    /// Up to `limit` log entries, newest first, and whether there are more.
    pub fn audit_log(&self, filter: &AuditFilter, limit: u32) -> Result<(Vec<AuditEntry>, bool)> {
        let limit = limit as usize;
        let mut entries = self
            .conn()
            .prepare_cached(
                "SELECT id, at, action, package, version, username FROM audit_log
                 WHERE (?1 IS NULL OR instr(lower(package), lower(?1)) > 0)
                   AND (?2 IS NULL OR action = ?2)
                   AND (?3 IS NULL OR id < ?3)
                 ORDER BY id DESC LIMIT ?4",
            )?
            .query_map(
                params![
                    filter.package,
                    filter.action.map(AuditAction::as_str),
                    filter.before,
                    limit as i64 + 1,
                ],
                |row| {
                    Ok(AuditEntry {
                        id: row.get(0)?,
                        at: get_time(row, 1)?,
                        action: match row.get_ref(2)?.as_str()? {
                            "approve" => AuditAction::Approve,
                            _ => AuditAction::Revoke,
                        },
                        package: row.get(3)?,
                        version: row.get(4)?,
                        username: row.get(5)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>>>()?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        Ok((entries, has_more))
    }

    // --- hidden versions ---

    /// Versions hidden from npm requests in the last 7 days, approved ones included.
    /// Versions of one package are adjacent, newest first; the most recently requested package
    /// comes first. Versions that have since come to pass the filters are not removed here.
    pub fn hidden_versions(&self, now: DateTime<Utc>) -> Result<Vec<HiddenVersion>> {
        self.conn()
            .prepare_cached(
                "SELECT h.package, h.version, h.published_at, h.last_requested_at,
                        a.package IS NOT NULL
                 FROM hidden_versions h
                 LEFT JOIN approvals a ON a.package = h.package AND a.version = h.version
                 WHERE h.last_requested_at >= ?1
                 ORDER BY MAX(h.last_requested_at) OVER (PARTITION BY h.package) DESC,
                          h.package, h.published_at DESC NULLS LAST, h.version DESC",
            )?
            .query_map([to_ms(now - HIDDEN_RETENTION)], |row| {
                Ok(HiddenVersion {
                    package: row.get(0)?,
                    version: row.get(1)?,
                    published_at: get_opt_time(row, 2)?,
                    last_requested_at: get_time(row, 3)?,
                    approved: row.get(4)?,
                })
            })?
            .collect()
    }

    /// Updates the hidden list and statistics after a package's metadata was served.
    pub fn record_metadata(
        &self,
        package: &str,
        filtered: &Filtered,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let day = day(now);
        self.transaction(|tx| {
            let mut add_stats = tx.prepare_cached(
                "INSERT INTO stats_hidden (package, version, last_day) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET last_day = excluded.last_day",
            )?;
            for version in &filtered.hidden {
                upsert_hidden(tx, package, version, now)?;
                add_stats.execute([package, &version.version, &day])?;
            }

            let mut touch = tx.prepare_cached(
                "UPDATE hidden_versions SET last_requested_at = ?3
                 WHERE package = ?1 AND version = ?2",
            )?;
            for version in &filtered.approved {
                touch.execute(params![package, version.version, to_ms(now)])?;
            }

            let mut delete = tx.prepare_cached(
                "DELETE FROM hidden_versions WHERE package = ?1 AND version = ?2",
            )?;
            for version in &filtered.passing {
                delete.execute([package, version])?;
            }
            tx.execute(
                "DELETE FROM hidden_versions WHERE last_requested_at < ?1",
                [to_ms(now - HIDDEN_RETENTION)],
            )?;
            Ok(())
        })
    }

    /// Records a refused direct request for the tarball of a hidden version.
    pub fn record_blocked(
        &self,
        package: &str,
        version: &VersionRef,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.transaction(|tx| {
            upsert_hidden(tx, package, version, now)?;
            tx.execute(
                "INSERT INTO stats_blocked_daily (day, package, count) VALUES (?1, ?2, 1)
                 ON CONFLICT DO UPDATE SET count = count + 1",
                [&day(now), package],
            )?;
            Ok(())
        })
    }

    // --- download counts ---

    pub fn download_count(&self, package: &str) -> Result<Option<DownloadCount>> {
        self.conn()
            .prepare_cached("SELECT count, fetched_at FROM download_counts WHERE package = ?1")?
            .query_row([package], |row| {
                Ok(DownloadCount {
                    count: get_u64(row, 0)?,
                    fetched_at: get_time(row, 1)?,
                })
            })
            .optional()
    }

    pub fn save_download_counts(&self, counts: &[(String, u64)], now: DateTime<Utc>) -> Result<()> {
        self.transaction(|tx| {
            let mut save = tx.prepare_cached(
                "INSERT INTO download_counts (package, count, fetched_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET count = excluded.count, fetched_at = excluded.fetched_at",
            )?;
            for (package, count) in counts {
                save.execute(params![package, *count as i64, to_ms(now)])?;
            }
            Ok(())
        })
    }

    // --- cache entries ---

    pub fn cache_entry(&self, kind: CacheKind, key: &str) -> Result<Option<CacheEntry>> {
        self.conn()
            .prepare_cached(
                "SELECT kind, key, file, size, last_access_at, etag, validated_at
                 FROM cache_entries WHERE kind = ?1 AND key = ?2",
            )?
            .query_row([kind.as_str(), key], cache_entry)
            .optional()
    }

    /// Adds an entry or replaces the one with the same kind and key.
    pub fn save_cache_entry(&self, entry: &CacheEntry) -> Result<()> {
        self.conn()
            .prepare_cached(
                "INSERT OR REPLACE INTO cache_entries
                     (kind, key, file, size, last_access_at, etag, validated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                entry.kind.as_str(),
                entry.key,
                entry.file,
                entry.size as i64,
                to_ms(entry.last_access_at),
                entry.etag,
                entry.validated_at.map(to_ms),
            ])?;
        Ok(())
    }

    pub fn touch_cache_entry(&self, kind: CacheKind, key: &str, now: DateTime<Utc>) -> Result<()> {
        self.conn()
            .prepare_cached(
                "UPDATE cache_entries SET last_access_at = ?3 WHERE kind = ?1 AND key = ?2",
            )?
            .execute(params![kind.as_str(), key, to_ms(now)])?;
        Ok(())
    }

    /// Marks an entry as confirmed by the upstream registry.
    pub fn mark_cache_entry_validated(
        &self,
        kind: CacheKind,
        key: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn()
            .prepare_cached(
                "UPDATE cache_entries SET validated_at = ?3 WHERE kind = ?1 AND key = ?2",
            )?
            .execute(params![kind.as_str(), key, to_ms(now)])?;
        Ok(())
    }

    pub fn delete_cache_entry(&self, kind: CacheKind, key: &str) -> Result<()> {
        self.conn()
            .prepare_cached("DELETE FROM cache_entries WHERE kind = ?1 AND key = ?2")?
            .execute([kind.as_str(), key])?;
        Ok(())
    }

    /// The next batch of eviction candidates, least recently used first.
    pub fn oldest_cache_entries(&self) -> Result<Vec<CacheEntry>> {
        self.conn()
            .prepare_cached(
                "SELECT kind, key, file, size, last_access_at, etag, validated_at
                 FROM cache_entries ORDER BY last_access_at LIMIT ?1",
            )?
            .query_map([EVICTION_BATCH], cache_entry)?
            .collect()
    }

    /// Total size of all cache entries in bytes.
    pub fn cache_size(&self) -> Result<u64> {
        cache_size(&self.conn())
    }

    /// Files of all cache entries; any other file in the cache directory is a leftover.
    pub fn cache_files(&self) -> Result<HashSet<String>> {
        self.conn()
            .prepare_cached("SELECT file FROM cache_entries")?
            .query_map([], |row| row.get(0))?
            .collect()
    }

    /// Deletes the entries whose files are not among `existing`.
    pub fn delete_cache_entries_without_files(&self, existing: &HashSet<String>) -> Result<()> {
        self.transaction(|tx| {
            let missing = tx
                .prepare("SELECT rowid, file FROM cache_entries")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .filter(|row| !matches!(row, Ok((_, file)) if existing.contains(file)))
                .map(|row| row.map(|(id, _): (i64, String)| id))
                .collect::<Result<Vec<_>>>()?;
            let mut delete = tx.prepare("DELETE FROM cache_entries WHERE rowid = ?1")?;
            for id in missing {
                delete.execute([id])?;
            }
            Ok(())
        })
    }

    // --- statistics (see also `stats`) ---

    /// Records a tarball sent to a client. Not from cache means it was fetched from npm.
    pub fn record_served(&self, size: u64, from_cache: bool, now: DateTime<Utc>) -> Result<()> {
        let size = size as i64;
        let (hit, fetched, fetched_bytes) = if from_cache { (1, 0, 0) } else { (0, 1, size) };
        self.conn()
            .prepare_cached(
                "INSERT INTO stats_daily
                     (day, served_count, served_bytes, cache_hit_count, fetched_count, fetched_bytes)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET
                     served_count = served_count + excluded.served_count,
                     served_bytes = served_bytes + excluded.served_bytes,
                     cache_hit_count = cache_hit_count + excluded.cache_hit_count,
                     fetched_count = fetched_count + excluded.fetched_count,
                     fetched_bytes = fetched_bytes + excluded.fetched_bytes",
            )?
            .execute(params![day(now), size, hit, fetched, fetched_bytes])?;
        Ok(())
    }
}

fn init(conn: &mut Connection) -> anyhow::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        0 => {
            let tx = conn.transaction()?;
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        SCHEMA_VERSION => {}
        _ => bail!("версия схемы {version} не поддерживается, ожидается {SCHEMA_VERSION}"),
    }
    Ok(())
}

fn log_action(
    tx: &Transaction,
    action: AuditAction,
    package: &str,
    version: &str,
    username: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit_log (at, action, package, version, username)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![to_ms(now), action.as_str(), package, version, username],
    )?;
    Ok(())
}

fn upsert_hidden(
    tx: &Transaction,
    package: &str,
    version: &VersionRef,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO hidden_versions (package, version, published_at, last_requested_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT DO UPDATE SET published_at = excluded.published_at,
             last_requested_at = excluded.last_requested_at",
    )?
    .execute(params![
        package,
        version.version,
        version.published_at.map(to_ms),
        to_ms(now),
    ])?;
    Ok(())
}

fn cache_entry(row: &Row) -> Result<CacheEntry> {
    Ok(CacheEntry {
        kind: match row.get_ref(0)?.as_str()? {
            "packument" => CacheKind::Packument,
            _ => CacheKind::Tarball,
        },
        key: row.get(1)?,
        file: row.get(2)?,
        size: get_u64(row, 3)?,
        last_access_at: get_time(row, 4)?,
        etag: row.get(5)?,
        validated_at: get_opt_time(row, 6)?,
    })
}

fn cache_size(conn: &Connection) -> Result<u64> {
    conn.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM cache_entries",
        [],
        |row| get_u64(row, 0),
    )
}

/// Statistics day in the server's local time.
fn local_date(now: DateTime<Utc>) -> NaiveDate {
    now.with_timezone(&Local).date_naive()
}

fn day(now: DateTime<Utc>) -> String {
    local_date(now).to_string()
}

fn to_ms(time: DateTime<Utc>) -> i64 {
    time.timestamp_millis()
}

fn get_time(row: &Row, index: usize) -> Result<DateTime<Utc>> {
    let ms = row.get(index)?;
    DateTime::from_timestamp_millis(ms).ok_or(rusqlite::Error::IntegralValueOutOfRange(index, ms))
}

fn get_opt_time(row: &Row, index: usize) -> Result<Option<DateTime<Utc>>> {
    match row.get::<_, Option<i64>>(index)? {
        Some(_) => get_time(row, index).map(Some),
        None => Ok(None),
    }
}

fn get_u64(row: &Row, index: usize) -> Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}
