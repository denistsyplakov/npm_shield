use tempfile::TempDir;

use super::*;

/// Noon local time, so that shifting by whole days never crosses a day boundary.
fn at(date: &str) -> DateTime<Utc> {
    date.parse::<NaiveDate>()
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .earliest()
        .unwrap()
        .to_utc()
}

fn now() -> DateTime<Utc> {
    at("2026-03-10")
}

fn open() -> (TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path()).unwrap();
    (dir, db)
}

fn version(version: &str) -> VersionRef {
    VersionRef {
        version: version.into(),
        published_at: Some(at("2026-03-01")),
    }
}

fn hidden(versions: &[&str]) -> Filtered {
    Filtered {
        hidden: versions.iter().map(|v| version(v)).collect(),
        ..Filtered::default()
    }
}

fn hidden_list(db: &Db, now: DateTime<Utc>) -> Vec<(String, String, bool)> {
    db.hidden_versions(now)
        .unwrap()
        .into_iter()
        .map(|h| (h.package, h.version, h.approved))
        .collect()
}

fn entry(kind: CacheKind, key: &str, size: u64, last_access_at: DateTime<Utc>) -> CacheEntry {
    CacheEntry {
        kind,
        key: key.into(),
        file: format!("{key}.bin"),
        size,
        last_access_at,
        etag: Some("\"e\"".into()),
        validated_at: None,
    }
}

#[test]
fn creates_data_dir_and_schema_and_keeps_data_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("nested/data");
    let saved = Settings {
        min_age_days: 3,
        cache_limit_gb: 5,
        downloads_filter_enabled: true,
        min_downloads: 1_000_000_000,
    };
    {
        let db = Db::open(&data_dir).unwrap();
        assert_eq!(
            db.settings().unwrap(),
            Settings {
                min_age_days: 14,
                cache_limit_gb: 200,
                downloads_filter_enabled: false,
                min_downloads: 100,
            }
        );
        let mode: String = db
            .conn()
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        db.save_settings(&saved).unwrap();
        db.record_metadata("a", &hidden(&["1.0.0"]), now()).unwrap();
        db.approve("a", "1.0.0", "admin", now()).unwrap();
        db.record_served(10, false, now()).unwrap();
    }

    let db = Db::open(&data_dir).unwrap();
    assert_eq!(db.settings().unwrap(), saved);
    assert_eq!(db.approvals().unwrap().len(), 1);
    assert_eq!(
        db.audit_log(&AuditFilter::default(), 50).unwrap().0.len(),
        1
    );
    assert_eq!(db.stats(Period::All, now()).unwrap().served_bytes, 10);
}

#[test]
fn rejects_a_newer_schema() {
    let (dir, db) = open();
    db.conn().pragma_update(None, "user_version", 99).unwrap();
    drop(db);
    assert!(Db::open(dir.path()).is_err());
}

#[test]
fn approves_and_revokes_with_audit_entries() {
    let (_dir, db) = open();
    db.record_metadata("a", &hidden(&["1.0.0"]), now()).unwrap();

    assert_eq!(
        db.approve("a", "2.0.0", "admin", now()).unwrap(),
        ApproveOutcome::NotHidden
    );
    assert!(!db.revoke("a", "1.0.0", "admin", now()).unwrap());
    assert_eq!(
        db.approve("a", "1.0.0", "admin", now()).unwrap(),
        ApproveOutcome::Approved
    );
    assert_eq!(
        db.approve("a", "1.0.0", "admin", now()).unwrap(),
        ApproveOutcome::AlreadyApproved
    );
    assert_eq!(
        db.approvals().unwrap(),
        [Approval {
            package: "a".into(),
            version: "1.0.0".into(),
            published_at: Some(at("2026-03-01")),
            approved_at: now(),
        }]
    );
    assert!(db.approved_versions("a").unwrap().contains("1.0.0"));
    assert_eq!(
        hidden_list(&db, now()),
        [("a".into(), "1.0.0".into(), true)]
    );

    assert!(db.revoke("a", "1.0.0", "admin", now()).unwrap());
    assert!(db.approvals().unwrap().is_empty());

    let (log, _) = db.audit_log(&AuditFilter::default(), 50).unwrap();
    let actions: Vec<_> = log.iter().map(|e| e.action).collect();
    assert_eq!(actions, [AuditAction::Revoke, AuditAction::Approve]);
    assert_eq!((log[0].at, log[0].username.as_str()), (now(), "admin"));
}

#[test]
fn failed_audit_write_rolls_back_approval_and_revocation() {
    let (_dir, db) = open();
    db.record_metadata("a", &hidden(&["1.0.0", "2.0.0"]), now())
        .unwrap();
    db.approve("a", "1.0.0", "admin", now()).unwrap();
    db.conn()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON audit_log
             BEGIN SELECT RAISE(ABORT, 'no log'); END",
        )
        .unwrap();

    assert!(db.approve("a", "2.0.0", "admin", now()).is_err());
    assert!(db.revoke("a", "1.0.0", "admin", now()).is_err());
    let approved = db.approved_versions("a").unwrap();
    assert_eq!(approved, HashSet::from(["1.0.0".to_string()]));
}

#[test]
fn filters_and_pages_the_audit_log() {
    let (_dir, db) = open();
    for package in ["@Scope/lib", "other_lib", "third"] {
        db.record_metadata(package, &hidden(&["1.0.0"]), now())
            .unwrap();
        db.approve(package, "1.0.0", "admin", now()).unwrap();
    }
    db.revoke("third", "1.0.0", "admin", now()).unwrap();
    let packages = |filter: AuditFilter, limit| {
        let (entries, more) = db.audit_log(&filter, limit).unwrap();
        let packages: Vec<_> = entries.into_iter().map(|e| e.package).collect();
        (packages, more)
    };
    let by_package = |text: &str| AuditFilter {
        package: Some(text.into()),
        ..AuditFilter::default()
    };

    assert_eq!(
        packages(by_package("sCOPE/"), 50),
        (vec!["@Scope/lib".into()], false)
    );
    // `_` and `%` are not wildcards.
    assert_eq!(
        packages(by_package("_"), 50),
        (vec!["other_lib".into()], false)
    );
    assert_eq!(
        packages(
            AuditFilter {
                action: Some(AuditAction::Revoke),
                ..AuditFilter::default()
            },
            50
        ),
        (vec!["third".into()], false)
    );

    let (first, more) = db.audit_log(&AuditFilter::default(), 2).unwrap();
    assert!(more && first.len() == 2);
    let rest = AuditFilter {
        before: Some(first[1].id),
        ..AuditFilter::default()
    };
    assert_eq!(
        packages(rest, 2),
        (vec!["other_lib".into(), "@Scope/lib".into()], false)
    );
}

#[test]
fn maintains_the_hidden_list() {
    let (_dir, db) = open();
    let day = TimeDelta::days(1);
    db.record_metadata("a", &hidden(&["1.0.0", "2.0.0"]), now())
        .unwrap();
    db.record_metadata("b", &hidden(&["1.0.0"]), now() + day)
        .unwrap();
    db.approve("a", "1.0.0", "admin", now()).unwrap();
    assert_eq!(hidden_list(&db, now() + day)[0].0, "b");

    // An approved version stays and is refreshed; a passing one leaves the list.
    let update = Filtered {
        approved: vec![version("1.0.0")],
        passing: vec!["2.0.0".into()],
        ..Filtered::default()
    };
    db.record_metadata("a", &update, now() + day * 5).unwrap();
    let expected = [
        ("a".to_string(), "1.0.0".to_string(), true),
        ("b".to_string(), "1.0.0".to_string(), false),
    ];
    assert_eq!(hidden_list(&db, now() + day * 5), expected);

    // Not requested for more than 7 days: gone from the list and cannot be approved.
    let later = now() + day * 9;
    assert_eq!(hidden_list(&db, later), expected[..1]);
    assert_eq!(
        db.approve("b", "1.0.0", "admin", later).unwrap(),
        ApproveOutcome::NotHidden
    );

    // A blocked tarball request adds the version, even without a publication date.
    let undated = VersionRef {
        version: "3.0.0".into(),
        published_at: None,
    };
    db.record_blocked("c", &undated, later).unwrap();
    let list = db.hidden_versions(later).unwrap();
    assert_eq!(
        (list[0].package.as_str(), list[0].published_at),
        ("c", None)
    );
}

#[test]
fn stores_download_counts() {
    let (_dir, db) = open();
    assert_eq!(db.download_count("a").unwrap(), None);
    db.save_download_counts(&[("a".into(), 5), ("b".into(), 0)], now())
        .unwrap();
    let later = now() + TimeDelta::hours(1);
    db.save_download_counts(&[("a".into(), 7)], later).unwrap();
    let count = |count, fetched_at| Some(DownloadCount { count, fetched_at });
    assert_eq!(db.download_count("a").unwrap(), count(7, later));
    assert_eq!(db.download_count("b").unwrap(), count(0, now()));
}

#[test]
fn stores_cache_entries() {
    let (_dir, db) = open();
    let minute = TimeDelta::minutes(1);
    let packument = entry(CacheKind::Packument, "a", 10, now());
    let tarball = entry(CacheKind::Tarball, "b", 20, now() + minute);
    db.save_cache_entry(&packument).unwrap();
    db.save_cache_entry(&tarball).unwrap();
    assert_eq!(db.cache_size().unwrap(), 30);
    assert_eq!(
        db.oldest_cache_entries().unwrap(),
        [packument.clone(), tarball.clone()]
    );
    assert_eq!(db.cache_entry(CacheKind::Tarball, "a").unwrap(), None);

    db.touch_cache_entry(CacheKind::Packument, "a", now() + minute * 2)
        .unwrap();
    db.mark_cache_entry_validated(CacheKind::Packument, "a", now() + minute * 3)
        .unwrap();
    let updated = CacheEntry {
        last_access_at: now() + minute * 2,
        validated_at: Some(now() + minute * 3),
        ..packument
    };
    assert_eq!(
        db.oldest_cache_entries().unwrap(),
        [tarball, updated.clone()]
    );

    let replaced = CacheEntry {
        size: 1,
        file: "new.bin".into(),
        ..updated
    };
    db.save_cache_entry(&replaced).unwrap();
    db.delete_cache_entry(CacheKind::Tarball, "b").unwrap();
    assert_eq!(
        db.cache_entry(CacheKind::Packument, "a").unwrap(),
        Some(replaced)
    );
    assert_eq!(
        db.cache_files().unwrap(),
        HashSet::from(["new.bin".to_string()])
    );
    assert_eq!(db.cache_size().unwrap(), 1);

    db.save_cache_entry(&entry(CacheKind::Tarball, "lost", 5, now()))
        .unwrap();
    db.delete_cache_entries_without_files(&HashSet::from(["new.bin".to_string()]))
        .unwrap();
    assert_eq!(db.cache_size().unwrap(), 1);
}

#[test]
fn reports_statistics_by_period() {
    let (_dir, db) = open();
    db.save_cache_entry(&entry(CacheKind::Tarball, "a", 42, now()))
        .unwrap();
    // Today and the first day of the 7-day period.
    db.record_served(100, false, now()).unwrap();
    db.record_served(100, true, at("2026-03-04")).unwrap();
    // Just outside the 7-day period.
    db.record_served(5, false, at("2026-03-03")).unwrap();
    db.record_blocked("a", &version("1.0.0"), at("2026-03-03"))
        .unwrap();
    // Two months ago.
    db.record_blocked("b", &version("1.0.0"), at("2026-01-15"))
        .unwrap();
    db.record_blocked("b", &version("1.0.0"), at("2026-01-15"))
        .unwrap();
    // The same versions hidden twice are counted once.
    db.record_metadata("c", &hidden(&["1.0.0", "2.0.0"]), at("2026-01-15"))
        .unwrap();
    db.record_metadata("c", &hidden(&["1.0.0"]), now()).unwrap();

    let week = db.stats(Period::Days7, now()).unwrap();
    assert_eq!((week.served_count, week.served_bytes), (2, 200));
    assert_eq!(week.served_from_cache, 1);
    assert_eq!((week.fetched_count, week.fetched_bytes), (1, 100));
    assert_eq!((week.hidden_versions, week.hidden_packages), (1, 1));
    assert_eq!((week.blocked_count, week.cache_used_bytes), (0, 42));
    assert_eq!(week.series.len(), 7);
    assert_eq!(week.series[0].bucket, "2026-03-04");
    assert_eq!((week.series[0].served, week.series[1].served), (1, 0));
    assert_eq!(week.series[6].bucket, "2026-03-10");

    let month = db.stats(Period::Days30, now()).unwrap();
    assert_eq!(month.series.len(), 30);
    assert_eq!((month.served_count, month.blocked_count), (3, 1));

    let all = db.stats(Period::All, now()).unwrap();
    assert_eq!((all.hidden_versions, all.hidden_packages), (2, 1));
    let series: Vec<_> = all
        .series
        .iter()
        .map(|p| (p.bucket.as_str(), p.served, p.blocked))
        .collect();
    assert_eq!(
        series,
        [("2026-01", 0, 2), ("2026-02", 0, 0), ("2026-03", 3, 1)]
    );
    let top: Vec<_> = all
        .top_blocked
        .iter()
        .map(|t| (t.package.as_str(), t.hidden_versions, t.blocked_downloads))
        .collect();
    assert_eq!(top, [("b", 0, 2), ("a", 0, 1), ("c", 2, 0)]);
}

#[test]
fn empty_statistics_have_a_zero_series() {
    let (_dir, db) = open();
    let all = db.stats(Period::All, now()).unwrap();
    assert_eq!(all.series.len(), 1);
    assert_eq!(all.series[0].bucket, "2026-03");
    assert!(all.top_blocked.is_empty());
}
