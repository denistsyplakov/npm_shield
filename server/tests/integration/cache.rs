use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::join_all;
use npm_shield::{
    cache::Cache,
    config::Config,
    db::{CacheEntry, CacheKind, Db, Settings},
    packument::{TarballRef, find_tarball},
    upstream::{CachedFile, Upstream, UpstreamError},
};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;

use crate::registry::{Failure, FakeRegistry, tarball_path};

const PUBLISHED: &str = "2026-01-01T00:00:00.000Z";
const UNAVAILABLE: Failure = Failure::Status(StatusCode::SERVICE_UNAVAILABLE);
const GB: u64 = 1_000_000_000;

struct Fixture {
    registry: FakeRegistry,
    dir: TempDir,
    db: Arc<Db>,
    now: Arc<Mutex<DateTime<Utc>>>,
    cache: Cache,
    upstream: Upstream,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_data(tempfile::tempdir().unwrap()).await
    }

    /// Starts the proxy on an existing data directory.
    async fn with_data(dir: TempDir) -> Self {
        let registry = FakeRegistry::start().await;
        let db = Arc::new(Db::open(dir.path()).unwrap());
        let cache = Cache::open(dir.path(), db.clone()).unwrap();
        let now = Arc::new(Mutex::new(start()));
        let config = Config {
            username: "u".into(),
            password: "p".into(),
            listen: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir.path().into(),
            upstream_url: registry.url.clone(),
            downloads_url: String::new(),
        };
        let clock = now.clone();
        let clock = Arc::new(move || *clock.lock().unwrap());
        let upstream = Upstream::new(&config, cache.clone(), clock).unwrap();
        Self {
            registry,
            dir,
            db,
            now,
            cache,
            upstream,
        }
    }

    fn advance(&self, delta: TimeDelta) {
        *self.now.lock().unwrap() += delta;
    }

    async fn tarball(&self, package: &str) -> Result<(Vec<u8>, bool), UpstreamError> {
        let tarball = tarball_ref(package, "1.0.0");
        read(self.upstream.tarball(package, &tarball).await?).await
    }

    fn set_limit_gb(&self, cache_limit_gb: u32) {
        let settings = self.db.settings().unwrap();
        self.db
            .save_settings(&Settings {
                cache_limit_gb,
                ..settings
            })
            .unwrap();
    }

    fn is_cached(&self, package: &str) -> bool {
        let key = tarball_path(package, "1.0.0");
        let entry = self.db.cache_entry(CacheKind::Tarball, &key).unwrap();
        entry.is_some()
    }

    fn files(&self) -> Vec<PathBuf> {
        fs::read_dir(self.dir.path().join("cache"))
            .unwrap()
            .map(|item| item.unwrap().path())
            .collect()
    }
}

fn start() -> DateTime<Utc> {
    "2026-03-20T12:00:00Z".parse().unwrap()
}

fn tarball_ref(package: &str, version: &str) -> TarballRef {
    TarballRef {
        version: version.into(),
        published_at: None,
        path: tarball_path(package, version),
    }
}

async fn read(mut tarball: CachedFile) -> Result<(Vec<u8>, bool), UpstreamError> {
    let mut content = Vec::new();
    tarball.file.read_to_end(&mut content).await.unwrap();
    assert_eq!(content.len() as u64, tarball.size);
    Ok((content, tarball.from_cache))
}

/// Puts a tarball into the data directory that takes `size` bytes according to the database.
fn seed(dir: &TempDir, package: &str, size: u64, last_access_at: DateTime<Utc>) {
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join(package), b"").unwrap();
    let entry = CacheEntry {
        kind: CacheKind::Tarball,
        key: tarball_path(package, "1.0.0"),
        file: package.into(),
        size,
        last_access_at,
        etag: None,
        validated_at: None,
    };
    let db = Db::open(dir.path()).unwrap();
    db.save_cache_entry(&entry).unwrap();
}

#[tokio::test]
async fn revalidates_metadata_after_five_minutes() {
    let f = Fixture::new().await;
    f.registry.publish("@s/a", "1.0.0", PUBLISHED, b"1");
    let first = f.upstream.packument("@s/a").await.unwrap();

    f.advance(TimeDelta::minutes(5) - TimeDelta::milliseconds(1));
    assert_eq!(f.upstream.packument("@s/a").await.unwrap(), first);
    assert_eq!(f.registry.hits().packuments, 1);

    f.advance(TimeDelta::milliseconds(1));
    assert_eq!(f.upstream.packument("@s/a").await.unwrap(), first);
    let hits = f.registry.hits();
    assert_eq!((hits.packuments, hits.not_modified), (2, 1));

    // The confirmation starts a new period.
    f.advance(TimeDelta::minutes(4));
    f.upstream.packument("@s/a").await.unwrap();
    assert_eq!(f.registry.hits().packuments, 2);

    f.registry
        .publish("@s/a", "1.1.0", "2026-03-20T11:00:00.000Z", b"2");
    f.advance(TimeDelta::minutes(1));
    let updated = f.upstream.packument("@s/a").await.unwrap();
    let tarball = find_tarball(&updated, "a-1.1.0.tgz").unwrap().unwrap();
    assert_eq!(tarball.path, "/@s/a/-/a-1.1.0.tgz");
    assert_eq!(tarball.published_at, "2026-03-20T11:00:00Z".parse().ok());
    // The previous copy is gone.
    assert_eq!(f.files().len(), 1);
}

#[tokio::test]
async fn serves_outdated_metadata_while_the_registry_fails() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"1");
    let first = f.upstream.packument("a").await.unwrap();
    f.registry.publish("a", "1.1.0", PUBLISHED, b"2");
    f.advance(TimeDelta::days(30));

    for failure in [UNAVAILABLE, Failure::BrokenBody, Failure::HtmlPage] {
        f.registry.fail(Some(failure));
        assert_eq!(f.upstream.packument("a").await.unwrap(), first);
        assert_eq!(
            f.upstream.packument("b").await,
            Err(UpstreamError::Unavailable)
        );
    }

    f.registry.fail(None);
    assert_ne!(f.upstream.packument("a").await.unwrap(), first);
}

#[tokio::test]
async fn forgets_a_package_removed_from_the_registry() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"1");
    f.upstream.packument("a").await.unwrap();
    f.registry.unpublish("a");
    f.advance(TimeDelta::hours(1));
    assert_eq!(
        f.upstream.packument("a").await,
        Err(UpstreamError::NotFound)
    );
    f.registry.fail(Some(UNAVAILABLE));
    assert_eq!(
        f.upstream.packument("a").await,
        Err(UpstreamError::Unavailable)
    );
    assert!(f.files().is_empty());
}

#[tokio::test]
async fn downloads_a_tarball_once() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"content");
    assert_eq!(f.tarball("a").await, Ok((b"content".into(), false)));

    f.registry.fail(Some(UNAVAILABLE));
    f.advance(TimeDelta::days(365));
    assert_eq!(f.tarball("a").await, Ok((b"content".into(), true)));
    assert_eq!(f.registry.hits().tarballs, 1);

    f.registry.fail(None);
    assert_eq!(f.tarball("missing").await, Err(UpstreamError::NotFound));
}

#[tokio::test]
async fn simultaneous_requests_share_a_download() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"content");

    // With a zero limit nothing is cached, but the download is still shared.
    for limit in [1, 0] {
        f.set_limit_gb(limit);
        f.cache.enforce_limit().await;
        let before = f.registry.hits();

        let packuments = join_all((0..20).map(|_| f.upstream.packument("a"))).await;
        assert!(packuments.iter().all(|p| p.is_ok() && *p == packuments[0]));

        let tarballs = join_all((0..20).map(|_| f.tarball("a"))).await;
        let mut downloaded = 0;
        for tarball in tarballs {
            let (content, from_cache) = tarball.unwrap();
            assert_eq!(content, b"content");
            downloaded += usize::from(!from_cache);
        }
        assert_eq!(downloaded, 1);

        let after = f.registry.hits();
        assert_eq!(after.packuments - before.packuments, 1);
        assert_eq!(after.tarballs - before.tarballs, 1);
    }
    assert!(f.files().is_empty());
}

#[tokio::test]
async fn a_write_evicts_the_least_recently_requested() {
    let dir = tempfile::tempdir().unwrap();
    seed(&dir, "old", GB / 2 - 5, start() - TimeDelta::hours(2));
    seed(&dir, "older", GB / 2 - 5, start() - TimeDelta::hours(3));
    let f = Fixture::with_data(dir).await;
    f.set_limit_gb(1);

    f.registry.publish("small", "1.0.0", PUBLISHED, &[1; 10]);
    f.tarball("small").await.unwrap();
    assert_eq!(f.db.cache_size().unwrap(), GB);
    assert!(f.is_cached("older"));

    f.advance(TimeDelta::hours(1));
    f.registry.publish("one-more", "1.0.0", PUBLISHED, &[1; 1]);
    f.tarball("one-more").await.unwrap();
    assert!(f.db.cache_size().unwrap() <= GB);
    assert!(!f.is_cached("older"));
    assert!(f.is_cached("old") && f.is_cached("small") && f.is_cached("one-more"));
    assert_eq!(f.files().len(), 3);
}

#[tokio::test]
async fn a_request_protects_from_eviction() {
    let f = Fixture::new().await;
    for package in ["a", "b"] {
        f.registry.publish(package, "1.0.0", PUBLISHED, b"1");
        f.tarball(package).await.unwrap();
        f.advance(TimeDelta::minutes(1));
    }
    f.tarball("a").await.unwrap();
    let oldest = f.db.oldest_cache_entries().unwrap();
    assert_eq!(oldest[0].key, tarball_path("b", "1.0.0"));
}

#[tokio::test]
async fn a_lowered_limit_applies_at_once() {
    let dir = tempfile::tempdir().unwrap();
    // More entries than one eviction batch.
    for i in 0..250 {
        let last_access_at = start() - TimeDelta::minutes(i);
        seed(&dir, &format!("p{i}"), GB / 50, last_access_at);
    }
    let f = Fixture::with_data(dir).await;
    assert_eq!(f.db.cache_size().unwrap(), 5 * GB);

    f.set_limit_gb(1);
    f.cache.enforce_limit().await;
    assert_eq!(f.db.cache_size().unwrap(), GB);
    assert!(f.is_cached("p49") && !f.is_cached("p50"));
    assert_eq!(f.files().len(), 50);
}

#[tokio::test]
async fn an_object_over_the_limit_is_served_but_not_stored() {
    let f = Fixture::new().await;
    f.set_limit_gb(0);
    f.registry.publish("a", "1.0.0", PUBLISHED, b"content");
    f.upstream.packument("a").await.unwrap();
    for _ in 0..2 {
        assert_eq!(f.tarball("a").await, Ok((b"content".into(), false)));
    }
    assert_eq!(f.registry.hits().tarballs, 2);
    assert_eq!(f.db.cache_size().unwrap(), 0);
    assert!(f.files().is_empty());
}

#[tokio::test]
async fn an_interrupted_download_leaves_nothing() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"content");
    f.registry.fail(Some(Failure::BrokenBody));
    assert_eq!(f.tarball("a").await, Err(UpstreamError::Unavailable));
    assert!(!f.is_cached("a") && f.files().is_empty());

    f.registry.fail(None);
    assert_eq!(f.tarball("a").await, Ok((b"content".into(), false)));
}

#[tokio::test]
async fn a_lost_or_truncated_file_is_a_miss() {
    let f = Fixture::new().await;
    f.registry.publish("a", "1.0.0", PUBLISHED, b"content");
    f.tarball("a").await.unwrap();

    fs::remove_file(&f.files()[0]).unwrap();
    assert_eq!(f.tarball("a").await, Ok((b"content".into(), false)));

    fs::write(&f.files()[0], b"con").unwrap();
    assert_eq!(f.tarball("a").await, Ok((b"content".into(), false)));

    assert_eq!(f.files().len(), 1);
    assert_eq!(f.db.cache_size().unwrap(), 7);
}

#[tokio::test]
async fn start_removes_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    seed(&dir, "kept", 0, start());
    seed(&dir, "lost", 10, start());
    let cache = dir.path().join("cache");
    fs::remove_file(cache.join("lost")).unwrap();
    fs::write(cache.join(".tmp123"), b"half").unwrap();

    let f = Fixture::with_data(dir).await;
    assert_eq!(f.files(), [cache.join("kept")]);
    assert!(f.is_cached("kept") && !f.is_cached("lost"));
}

#[tokio::test]
async fn passes_an_audit_request_through() {
    let f = Fixture::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    // Not real gzip: any attempt to decompress it would fail.
    let body = b"compressed";
    let response = f
        .upstream
        .audit("/-/npm/v1/security/audits", headers, body[..].into())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(response.bytes().await.unwrap(), &body[..]);
}
