//! Weekly download counts of packages.
//!
//! The downloads API blocks the IP address after a burst of requests, so all requests go through
//! a queue that groups packages and limits the rate.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{Client, Response, StatusCode, Url, header::RETRY_AFTER};
use serde::Deserialize;
use tokio::{
    sync::oneshot,
    time::{Instant, sleep_until, timeout},
};

use crate::{
    config::{Clock, Config},
    db::{Db, DownloadCount},
    filter::Downloads,
    flights::Flights,
};

/// A count younger than this is used without asking the API.
const COUNT_TTL: TimeDelta = TimeDelta::hours(24);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The most packages the API accepts in one request.
const MAX_BATCH: usize = 128;
/// Pauses after consecutive 429 responses grow up to this length.
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// Protects from an absurd `Retry-After`.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// Pace of requests to the API; tests substitute shorter times.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How many requests may be sent at once after an idle period.
    pub burst: u32,
    /// Time between requests when the burst is used up.
    pub interval: Duration,
    /// Pause after a 429 response; doubles while such responses continue.
    pub pause: Duration,
    /// How long a caller waits for a count.
    pub wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            burst: 20,
            // Not more than 1.5 requests per second.
            interval: Duration::from_millis(667),
            pause: Duration::from_secs(10),
            wait: Duration::from_secs(60),
        }
    }
}

#[derive(Clone)]
pub struct DownloadCounts {
    inner: Arc<Inner>,
}

struct Inner {
    /// Address of the API, without a trailing slash.
    url: String,
    client: Client,
    db: Arc<Db>,
    clock: Clock,
    limits: Limits,
    /// `None` if the count could not be fetched.
    flights: Flights<Option<u64>>,
    queue: Mutex<Queue>,
}

struct Queue {
    waiting: VecDeque<Item>,
    /// Whether a task is sending the waiting items.
    running: bool,
    pace: Pace,
}

/// A package to ask about. Dropping it reports a failure.
struct Item {
    package: String,
    result: oneshot::Sender<u64>,
}

enum Reply {
    /// Counts in the order of the requested packages; `None` if the API skipped the package.
    Counts(Vec<Option<u64>>),
    TooManyRequests {
        retry_after: Option<Duration>,
    },
}

#[derive(Deserialize)]
struct Point {
    downloads: u64,
}

impl DownloadCounts {
    pub fn new(config: &Config, db: Arc<Db>, clock: Clock) -> Result<Self> {
        Self::with_limits(config, db, clock, Limits::default())
    }

    pub fn with_limits(config: &Config, db: Arc<Db>, clock: Clock, limits: Limits) -> Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("npm-shield/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                url: config.downloads_url.clone(),
                client,
                db,
                clock,
                limits,
                flights: Flights::default(),
                queue: Mutex::new(Queue {
                    waiting: VecDeque::new(),
                    running: false,
                    pace: Pace::new(limits, Instant::now()),
                }),
            }),
        })
    }

    /// Downloads of a package, `NotChecked` if the filter is off. May wait for the queue; if the
    /// API does not answer in time, the last known count is returned. The package stays in the
    /// queue then, so that a later call finds its count.
    pub async fn get(&self, package: &str) -> Downloads {
        if !self.inner.is_enabled().await {
            return Downloads::NotChecked;
        }
        let inner = self.inner.clone();
        let name = package.to_owned();
        let flight = self
            .inner
            .flights
            .run(package, async move { inner.count(name).await });
        if let Ok((Some(Some(count)), _)) = timeout(self.inner.limits.wait, flight).await {
            return Downloads::Known(count);
        }
        let this = self.clone();
        let name = package.to_owned();
        tokio::task::spawn_blocking(move || this.stored(&name))
            .await
            .unwrap_or(Downloads::Unavailable)
    }

    /// The last known downloads of a package, however old; `NotChecked` if the filter is off.
    /// Never asks the API.
    pub fn stored(&self, package: &str) -> Downloads {
        let db = &self.inner.db;
        let found = db.settings().and_then(|settings| {
            if !settings.downloads_filter_enabled {
                return Ok(Downloads::NotChecked);
            }
            let stored = db.download_count(package)?;
            Ok(stored.map_or(Downloads::Unavailable, |s| Downloads::Known(s.count)))
        });
        found.unwrap_or_else(|error| {
            log(package, &error.into());
            Downloads::Unavailable
        })
    }
}

impl Inner {
    /// If the settings cannot be read, the filter counts as on: a package must not become
    /// visible because of an error.
    async fn is_enabled(&self) -> bool {
        match self.with_db(|db| db.settings()).await {
            Ok(settings) => settings.downloads_filter_enabled,
            Err(error) => {
                log("настроек", &error);
                true
            }
        }
    }

    /// The stored count if it is fresh, otherwise a new one from the API.
    async fn count(self: Arc<Self>, package: String) -> Option<u64> {
        let name = package.clone();
        match self.with_db(move |db| db.download_count(&name)).await {
            Ok(Some(stored)) if is_fresh(&stored, (self.clock)()) => return Some(stored.count),
            Ok(_) => {}
            Err(error) => log(&package, &error),
        }
        let (result, count) = oneshot::channel();
        self.enqueue([Item { package, result }]);
        count.await.ok()
    }

    /// Puts items at the end of the queue, starting the sending task if there is none.
    fn enqueue(self: &Arc<Self>, items: impl IntoIterator<Item = Item>) {
        let mut queue = self.queue();
        queue.waiting.extend(items);
        if !queue.running && !queue.waiting.is_empty() {
            queue.running = true;
            tokio::spawn(self.clone().send_waiting());
        }
    }

    /// Sends requests at the allowed pace until the queue is empty.
    async fn send_waiting(self: Arc<Self>) {
        loop {
            let ready_at = {
                let mut queue = self.queue();
                if queue.waiting.is_empty() {
                    queue.running = false;
                    return;
                }
                let now = Instant::now();
                let ready_at = queue.pace.ready_at(now);
                if ready_at <= now {
                    queue.pace.sent(now);
                    let batch = take_batch(&mut queue.waiting);
                    tokio::spawn(self.clone().process(batch));
                    continue;
                }
                ready_at
            };
            // The pace may change during the sleep, so it is checked again.
            sleep_until(ready_at).await;
        }
    }

    async fn process(self: Arc<Self>, batch: Vec<Item>) {
        // The filter may have been turned off while the packages were waiting.
        if !self.is_enabled().await {
            return;
        }
        let packages: Vec<&str> = batch.iter().map(|item| item.package.as_str()).collect();
        let counts = match self.request(&packages).await {
            Ok(Reply::Counts(counts)) => counts,
            Ok(Reply::TooManyRequests { retry_after }) => {
                self.queue()
                    .pace
                    .too_many_requests(Instant::now(), retry_after);
                eprintln!("API скачиваний npm ограничил частоту запросов, очередь приостановлена");
                self.enqueue(batch);
                return;
            }
            Err(error) => {
                log(&packages.join(", "), &error);
                return;
            }
        };
        self.queue().pace.succeeded(Instant::now());

        let known: Vec<(Item, u64)> = batch
            .into_iter()
            .zip(counts)
            .filter_map(|(item, count)| Some((item, count?)))
            .collect();
        let rows: Vec<_> = known
            .iter()
            .map(|(item, count)| (item.package.clone(), *count))
            .collect();
        let now = (self.clock)();
        // The counts are good even if they could not be saved.
        if let Err(error) = self
            .with_db(move |db| db.save_download_counts(&rows, now))
            .await
        {
            log("сохраняемых пакетов", &error);
        }
        for (item, count) in known {
            // Nobody may be waiting any more.
            let _ = item.result.send(count);
        }
    }

    async fn request(&self, packages: &[&str]) -> Result<Reply> {
        let mut url = Url::parse(&self.url)?;
        url.path_segments_mut()
            .map_err(|()| anyhow!("некорректный адрес API {}", self.url))?
            .push(&packages.join(","));
        let response = self.client.get(url).send().await?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::TOO_MANY_REQUESTS => {
                return Ok(Reply::TooManyRequests {
                    retry_after: retry_after(&response),
                });
            }
            // This is how the API reports that it has no data about a single package.
            StatusCode::NOT_FOUND if packages.len() == 1 => {
                return Ok(Reply::Counts(vec![Some(0)]));
            }
            status => return Err(anyhow!("API ответил {status}")),
        }
        let body = response.bytes().await?;
        let counts = if packages.len() == 1 {
            let point: Point = serde_json::from_slice(&body).context("неожиданный ответ API")?;
            vec![Some(point.downloads)]
        } else {
            // `null` means no data.
            let points: HashMap<String, Option<Point>> =
                serde_json::from_slice(&body).context("неожиданный ответ API")?;
            packages
                .iter()
                .map(|package| {
                    let point = points.get(*package)?;
                    Some(point.as_ref().map_or(0, |point| point.downloads))
                })
                .collect()
        };
        Ok(Reply::Counts(counts))
    }

    async fn with_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Db) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.db.clone();
        Ok(tokio::task::spawn_blocking(move || work(&db)).await??)
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Decides when the next request may be sent.
struct Pace {
    limits: Limits,
    /// When the whole burst is available again.
    full_at: Instant,
    paused_until: Instant,
    /// Length of the next pause.
    pause: Duration,
}

impl Pace {
    fn new(limits: Limits, now: Instant) -> Self {
        Self {
            limits,
            full_at: now,
            paused_until: now,
            pause: limits.pause,
        }
    }

    fn ready_at(&self, now: Instant) -> Instant {
        self.full_at.checked_sub(self.tolerance()).unwrap_or(now)
    }

    fn sent(&mut self, now: Instant) {
        self.full_at = self.full_at.max(now) + self.limits.interval;
    }

    /// After the pause requests go one by one, without a new burst.
    fn too_many_requests(&mut self, now: Instant, retry_after: Option<Duration>) {
        // Requests sent before the pause may also fail; they do not make the next one longer.
        let pause = if now < self.paused_until {
            Duration::ZERO
        } else {
            let pause = self.pause;
            self.pause = (pause * 2).min(MAX_PAUSE);
            pause
        };
        let pause = pause.max(retry_after.unwrap_or_default().min(MAX_RETRY_AFTER));
        self.paused_until = self.paused_until.max(now + pause);
        self.full_at = self.full_at.max(self.paused_until + self.tolerance());
    }

    fn succeeded(&mut self, now: Instant) {
        if now >= self.paused_until {
            self.pause = self.limits.pause;
        }
    }

    fn tolerance(&self) -> Duration {
        self.limits.interval * self.limits.burst.saturating_sub(1)
    }
}

/// Takes the first item and, unless it is scoped, other unscoped ones: the API does not accept
/// scoped packages in group requests.
fn take_batch(waiting: &mut VecDeque<Item>) -> Vec<Item> {
    let is_scoped = |item: &Item| item.package.starts_with('@');
    if waiting.front().is_some_and(is_scoped) {
        return waiting.pop_front().into_iter().collect();
    }
    let mut batch = Vec::new();
    let mut rest = VecDeque::new();
    for item in waiting.drain(..) {
        if batch.len() < MAX_BATCH && !is_scoped(&item) {
            batch.push(item);
        } else {
            rest.push_back(item);
        }
    }
    *waiting = rest;
    batch
}

/// A count "from the future" (the clock was set back) is not fresh.
fn is_fresh(stored: &DownloadCount, now: DateTime<Utc>) -> bool {
    (TimeDelta::zero()..COUNT_TTL).contains(&(now - stored.fetched_at))
}

/// Only the form in seconds is supported; otherwise the usual pause applies.
fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse().ok().map(Duration::from_secs)
}

fn log(object: &str, error: &anyhow::Error) {
    eprintln!("Ошибка при получении числа скачиваний ({object}): {error:#}");
}
