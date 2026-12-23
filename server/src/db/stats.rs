use std::collections::HashMap;

use chrono::{DateTime, Datelike, Days, Months, NaiveDate, Utc};
use rusqlite::Result;
use serde::{Deserialize, Serialize};

use super::{Db, cache_size, get_u64, local_date};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Period {
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
    #[serde(rename = "all")]
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub served_count: u64,
    pub served_bytes: u64,
    pub served_from_cache: u64,
    pub fetched_count: u64,
    pub fetched_bytes: u64,
    pub hidden_versions: u64,
    pub hidden_packages: u64,
    pub blocked_count: u64,
    pub cache_used_bytes: u64,
    /// By day, or by month for `Period::All`; without gaps, up to today.
    pub series: Vec<SeriesPoint>,
    pub top_blocked: Vec<TopBlocked>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeriesPoint {
    /// `YYYY-MM-DD` or `YYYY-MM`.
    pub bucket: String,
    pub served: u64,
    pub blocked: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopBlocked {
    pub package: String,
    pub hidden_versions: u64,
    pub blocked_downloads: u64,
}

impl Db {
    pub fn stats(&self, period: Period, now: DateTime<Utc>) -> Result<Stats> {
        let today = local_date(now);
        let first_day = match period {
            Period::Days7 => Some(today - Days::new(6)),
            Period::Days30 => Some(today - Days::new(29)),
            Period::All => None,
        };
        // Any day compares greater than an empty string.
        let since = first_day.map_or_else(String::new, |day| day.to_string());

        // One transaction, so that all numbers describe the same moment.
        self.transaction(|tx| {
            let mut stats = tx.query_row(
                "SELECT COALESCE(SUM(served_count), 0), COALESCE(SUM(served_bytes), 0),
                        COALESCE(SUM(cache_hit_count), 0), COALESCE(SUM(fetched_count), 0),
                        COALESCE(SUM(fetched_bytes), 0)
                 FROM stats_daily WHERE day >= ?1",
                [&since],
                |row| {
                    Ok(Stats {
                        served_count: get_u64(row, 0)?,
                        served_bytes: get_u64(row, 1)?,
                        served_from_cache: get_u64(row, 2)?,
                        fetched_count: get_u64(row, 3)?,
                        fetched_bytes: get_u64(row, 4)?,
                        hidden_versions: 0,
                        hidden_packages: 0,
                        blocked_count: 0,
                        cache_used_bytes: 0,
                        series: Vec::new(),
                        top_blocked: Vec::new(),
                    })
                },
            )?;
            (stats.hidden_versions, stats.hidden_packages) = tx.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT package) FROM stats_hidden WHERE last_day >= ?1",
                [&since],
                |row| Ok((get_u64(row, 0)?, get_u64(row, 1)?)),
            )?;
            stats.blocked_count = tx.query_row(
                "SELECT COALESCE(SUM(count), 0) FROM stats_blocked_daily WHERE day >= ?1",
                [&since],
                |row| get_u64(row, 0),
            )?;
            stats.cache_used_bytes = cache_size(tx)?;

            stats.top_blocked = tx
                .prepare_cached(
                    "SELECT package, SUM(hidden) AS hidden, SUM(blocked) AS blocked FROM (
                         SELECT package, 1 AS hidden, 0 AS blocked
                         FROM stats_hidden WHERE last_day >= ?1
                         UNION ALL
                         SELECT package, 0, count FROM stats_blocked_daily WHERE day >= ?1
                     )
                     GROUP BY package
                     ORDER BY 3 DESC, 2 DESC, package LIMIT 10",
                )?
                .query_map([&since], |row| {
                    Ok(TopBlocked {
                        package: row.get(0)?,
                        hidden_versions: get_u64(row, 1)?,
                        blocked_downloads: get_u64(row, 2)?,
                    })
                })?
                .collect::<Result<_>>()?;

            let bucket_length = if first_day.is_some() { 10 } else { 7 };
            let counts: HashMap<String, (u64, u64)> = tx
                .prepare_cached(
                    "SELECT substr(day, 1, ?2), SUM(served), SUM(blocked) FROM (
                         SELECT day, served_count AS served, 0 AS blocked FROM stats_daily
                         UNION ALL
                         SELECT day, 0, count FROM stats_blocked_daily
                     )
                     WHERE day >= ?1 GROUP BY 1",
                )?
                .query_map((&since, bucket_length), |row| {
                    Ok((row.get(0)?, (get_u64(row, 1)?, get_u64(row, 2)?)))
                })?
                .collect::<Result<_>>()?;
            let buckets = match first_day {
                Some(first) => days(first, today),
                None => months(counts.keys().min(), today),
            };
            stats.series = buckets
                .into_iter()
                .map(|bucket| {
                    let (served, blocked) = counts.get(&bucket).copied().unwrap_or_default();
                    SeriesPoint {
                        bucket,
                        served,
                        blocked,
                    }
                })
                .collect();
            Ok(stats)
        })
    }
}

fn days(first: NaiveDate, last: NaiveDate) -> Vec<String> {
    first
        .iter_days()
        .take_while(|day| *day <= last)
        .map(|day| day.to_string())
        .collect()
}

/// Months from `first` (`YYYY-MM`) to the month of `today`; only the latter without `first`.
fn months(first: Option<&String>, today: NaiveDate) -> Vec<String> {
    let current = today - Days::new(u64::from(today.day0()));
    let mut month = first
        .and_then(|first| format!("{first}-01").parse().ok())
        .unwrap_or(current);
    let mut months = Vec::new();
    while month <= current {
        months.push(month.format("%Y-%m").to_string());
        month = month + Months::new(1);
    }
    months
}
