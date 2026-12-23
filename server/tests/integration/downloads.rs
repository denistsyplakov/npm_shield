use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::join_all;
use npm_shield::{
    config::Config,
    db::{Db, Settings},
    downloads::{DownloadCounts, Limits},
    filter::Downloads::{self, Known, NotChecked, Unavailable},
};
use tempfile::TempDir;

use crate::{downloads_api::FakeDownloadsApi, registry::Failure};

/// Allowed inaccuracy of the times measured by the fake API.
const JITTER: Duration = Duration::from_millis(50);

/// No visible delays.
const FAST: Limits = Limits {
    burst: 1000,
    interval: Duration::from_millis(1),
    pause: Duration::from_millis(1),
    wait: Duration::from_secs(30),
};

struct Fixture {
    api: FakeDownloadsApi,
    _dir: TempDir,
    db: Arc<Db>,
    now: Arc<Mutex<DateTime<Utc>>>,
    downloads: DownloadCounts,
}

impl Fixture {
    /// Starts with the downloads filter turned on.
    async fn new(limits: Limits) -> Self {
        let api = FakeDownloadsApi::start().await;
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(dir.path()).unwrap());
        let now = Arc::new(Mutex::new("2026-03-20T12:00:00Z".parse().unwrap()));
        let config = Config {
            username: "u".into(),
            password: "p".into(),
            listen: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir.path().into(),
            upstream_url: String::new(),
            downloads_url: api.url.clone(),
        };
        let clock = now.clone();
        let clock = Arc::new(move || *clock.lock().unwrap());
        let downloads = DownloadCounts::with_limits(&config, db.clone(), clock, limits).unwrap();
        let fixture = Self {
            api,
            _dir: dir,
            db,
            now,
            downloads,
        };
        fixture.enable_filter(true);
        fixture
    }

    fn enable_filter(&self, downloads_filter_enabled: bool) {
        let settings = self.db.settings().unwrap();
        self.db
            .save_settings(&Settings {
                downloads_filter_enabled,
                ..settings
            })
            .unwrap();
    }

    fn advance(&self, delta: TimeDelta) {
        *self.now.lock().unwrap() += delta;
    }

    async fn get(&self, package: &str) -> Downloads {
        self.downloads.get(package).await
    }

    /// Waits until the API has received this many requests.
    async fn wait_for_calls(&self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.api.calls().len() < count {
            assert!(Instant::now() < deadline, "too few requests");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Time between consecutive requests.
    fn gaps(&self) -> Vec<Duration> {
        let calls = self.api.calls();
        calls.windows(2).map(|w| w[1].at - w[0].at).collect()
    }
}

#[tokio::test]
async fn keeps_a_count_for_24_hours() {
    let f = Fixture::new(FAST).await;
    for package in ["a", "@s/a"] {
        f.api.set(package, 5);
        assert_eq!(f.get(package).await, Known(5));
        f.api.set(package, 7);
    }
    f.advance(TimeDelta::hours(24) - TimeDelta::milliseconds(1));
    for package in ["a", "@s/a"] {
        assert_eq!(f.get(package).await, Known(5));
    }
    assert_eq!(f.api.calls().len(), 2);

    f.advance(TimeDelta::milliseconds(1));
    for package in ["a", "@s/a"] {
        assert_eq!(f.get(package).await, Known(7));
        assert_eq!(f.downloads.stored(package), Known(7));
    }
    assert_eq!(f.api.calls().len(), 4);
}

#[tokio::test]
async fn uses_the_last_known_count_while_the_api_fails() {
    let f = Fixture::new(FAST).await;
    for package in ["a", "@s/a"] {
        f.api.set(package, 5);
        f.get(package).await;
        f.api.set(package, 7);
    }
    f.advance(TimeDelta::days(30));

    let unavailable = Failure::Status(StatusCode::SERVICE_UNAVAILABLE);
    for failure in [unavailable, Failure::BrokenBody, Failure::HtmlPage] {
        f.api.fail(Some(failure));
        for package in ["a", "@s/a"] {
            assert_eq!(f.get(package).await, Known(5));
        }
        for package in ["b", "@s/b"] {
            assert_eq!(f.get(package).await, Unavailable);
        }
    }

    f.api.fail(None);
    assert_eq!(f.get("a").await, Known(7));
}

#[tokio::test]
async fn no_data_means_zero() {
    let limits = Limits {
        burst: 1,
        // Long enough for the group to gather in the queue even on a busy machine.
        interval: Duration::from_secs(1),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    f.api.set("known", 5);
    for package in ["missing", "@s/missing"] {
        assert_eq!(f.get(package).await, Known(0));
        assert_eq!(f.downloads.stored(package), Known(0));
    }

    // The same in a group request.
    let packages = ["known", "missing-1", "missing-2"];
    let counts = join_all(packages.map(|package| f.get(package))).await;
    assert_eq!(counts, [Known(5), Known(0), Known(0)]);
    assert_eq!(f.api.calls().last().unwrap().packages.len(), 3);
}

#[tokio::test]
async fn stored_counts_never_ask_the_api() {
    let f = Fixture::new(FAST).await;
    assert_eq!(f.downloads.stored("a"), Unavailable);
    assert!(f.api.calls().is_empty());

    f.api.set("a", 5);
    f.get("a").await;
    f.advance(TimeDelta::days(30));
    assert_eq!(f.downloads.stored("a"), Known(5));
    assert_eq!(f.api.calls().len(), 1);
}

#[tokio::test]
async fn asks_nothing_when_the_filter_is_off() {
    let limits = Limits {
        burst: 1,
        interval: Duration::from_millis(300),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    f.enable_filter(false);
    assert_eq!(f.get("a").await, NotChecked);
    assert_eq!(f.downloads.stored("a"), NotChecked);
    assert!(f.api.calls().is_empty());

    // Packages already in the queue are dropped too.
    f.enable_filter(true);
    f.get("a").await;
    let turn_off = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.enable_filter(false);
    };
    let (queued, ()) = tokio::join!(f.get("b"), turn_off);
    assert_eq!(queued, NotChecked);
    assert_eq!(f.api.calls().len(), 1);
}

#[tokio::test]
async fn simultaneous_requests_for_a_package_share_one_call() {
    let f = Fixture::new(FAST).await;
    f.api.set("a", 5);
    let counts = join_all((0..20).map(|_| f.get("a"))).await;
    assert_eq!(counts, [Known(5); 20]);
    assert_eq!(f.api.calls().len(), 1);
}

#[tokio::test]
async fn groups_packages_and_keeps_the_pace() {
    let limits = Limits {
        burst: 2,
        interval: Duration::from_millis(400),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    let mut packages: Vec<String> = (0..300).map(|i| format!("p{i}")).collect();
    packages.extend((0..3).map(|i| format!("@s/p{i}")));
    for (count, package) in (0..).zip(&packages) {
        f.api.set(package, count);
    }

    let counts = join_all(packages.iter().map(|package| f.get(package))).await;
    let expected: Vec<_> = (0..303).map(Known).collect();
    assert_eq!(counts, expected);

    let calls = f.api.calls();
    let asked: usize = calls.iter().map(|call| call.packages.len()).sum();
    assert_eq!(asked, packages.len());
    assert!(calls.iter().any(|call| call.packages.len() == 128));
    // At most: the burst, three groups and three scoped packages.
    assert!((6..=8).contains(&calls.len()), "{} requests", calls.len());

    // Every request after the burst waits for its turn.
    let elapsed = calls.last().unwrap().at - calls[0].at;
    let paced = calls.len() as u32 - limits.burst;
    assert!(
        elapsed + JITTER >= limits.interval * paced,
        "{} requests in {elapsed:?}",
        calls.len()
    );
}

#[tokio::test]
async fn retries_after_429_with_growing_pauses() {
    let limits = Limits {
        pause: Duration::from_millis(200),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    f.api.set("a", 5);
    f.api.set("@s/a", 6);

    f.api.throttle(2, None);
    assert_eq!(f.get("@s/a").await, Known(6));
    let gaps = f.gaps();
    assert_eq!(gaps.len(), 2);
    assert!(gaps[0] + JITTER >= limits.pause, "{gaps:?}");
    assert!(gaps[1] + JITTER >= limits.pause * 2, "{gaps:?}");

    // The API may ask for a longer pause.
    f.api.throttle(1, Some(1));
    assert_eq!(f.get("a").await, Known(5));
    let gap = *f.gaps().last().unwrap();
    assert!(gap + JITTER >= Duration::from_secs(1), "{gap:?}");
}

#[tokio::test]
async fn a_429_pauses_the_whole_queue() {
    let limits = Limits {
        pause: Duration::from_millis(500),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    f.api.set("a", 5);
    f.api.set("@s/b", 6);
    f.api.throttle(1, None);
    let later = async {
        f.wait_for_calls(1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.get("@s/b").await
    };
    let counts = tokio::join!(f.get("a"), later);
    assert_eq!(counts, (Known(5), Known(6)));
    let gaps = f.gaps();
    assert_eq!(gaps.len(), 2);
    assert!(gaps[0] + JITTER >= limits.pause, "{gaps:?}");
}

#[tokio::test]
async fn a_long_wait_ends_without_a_new_count() {
    let limits = Limits {
        pause: Duration::from_millis(1500),
        wait: Duration::from_millis(500),
        ..FAST
    };
    let f = Fixture::new(limits).await;
    f.api.set("known", 5);
    f.get("known").await;
    f.advance(TimeDelta::days(2));
    f.api.set("known", 7);
    f.api.set("new", 8);

    // Two, because the packages may go in separate requests.
    f.api.throttle(2, None);
    let started = Instant::now();
    let counts = tokio::join!(f.get("known"), f.get("new"));
    assert_eq!(counts, (Known(5), Unavailable));
    assert!(started.elapsed() < limits.pause);

    // The queue still gets the counts after the pause.
    let deadline = Instant::now() + Duration::from_secs(20);
    while f.downloads.stored("new") != Known(8) || f.downloads.stored("known") != Known(7) {
        assert!(Instant::now() < deadline, "the counts were not fetched");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
