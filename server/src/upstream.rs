//! Access to the upstream npm registry through the cache.

use std::{fmt, io::Read, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{
    Client, Response, StatusCode, Url,
    header::{
        ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, ETAG, HeaderMap, IF_NONE_MATCH,
    },
};
use serde_json::value::RawValue;
use tokio::{
    fs::File,
    io::{AsyncWriteExt, BufWriter},
};

use crate::{
    cache::{Cache, Hit, NewEntry, StoredFile},
    config::{Clock, Config},
    db::{CacheEntry, CacheKind},
    flights::Flights,
    packument::TarballRef,
};

/// Metadata younger than this is served without asking the registry.
const PACKUMENT_TTL: TimeDelta = TimeDelta::minutes(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for the next portion of data; a slow but live download is not interrupted.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const OPEN_ATTEMPTS: usize = 3;
/// The only client headers an audit request needs; the rest may contain credentials.
const AUDIT_HEADERS: [reqwest::header::HeaderName; 4] =
    [ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamError {
    /// The registry has no such object.
    NotFound,
    /// The registry did not give a usable answer and the cache cannot replace it.
    Unavailable,
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "не найдено в реестре npm",
            Self::Unavailable => "реестр npm недоступен",
        })
    }
}

impl std::error::Error for UpstreamError {}

/// A complete tarball, positioned at the start.
#[derive(Debug)]
pub struct CachedFile {
    pub file: File,
    pub size: u64,
    /// `false` for exactly one of the requests that shared a download.
    pub from_cache: bool,
}

#[derive(Clone)]
pub struct Upstream {
    inner: Arc<Inner>,
}

struct Inner {
    /// Address of the registry, without a trailing slash.
    url: String,
    /// Decompresses responses.
    metadata_client: Client,
    /// Passes responses through as they are.
    raw_client: Client,
    cache: Cache,
    clock: Clock,
    packuments: Flights<Result<Bytes, UpstreamError>>,
    tarballs: Flights<Result<Arc<Tarball>, UpstreamError>>,
}

struct Tarball {
    stored: StoredFile,
    size: u64,
    from_cache: bool,
}

enum Fetched {
    NotModified,
    New { body: Bytes, etag: Option<String> },
}

impl Upstream {
    pub fn new(config: &Config, cache: Cache, clock: Clock) -> Result<Self> {
        let client = || {
            Client::builder()
                .user_agent(concat!("npm-shield/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
        };
        Ok(Self {
            inner: Arc::new(Inner {
                url: config.upstream_url.clone(),
                metadata_client: client().build()?,
                raw_client: client().no_gzip().build()?,
                cache,
                clock,
                packuments: Flights::default(),
                tarballs: Flights::default(),
            }),
        })
    }

    /// Full unfiltered metadata of a package. Outdated metadata is returned
    /// if the registry is unavailable.
    pub async fn packument(&self, package: &str) -> Result<Bytes, UpstreamError> {
        let inner = self.inner.clone();
        let name = package.to_owned();
        let (result, _) = self
            .inner
            .packuments
            .run(package, async move { inner.packument(&name).await })
            .await;
        result.unwrap_or(Err(UpstreamError::Unavailable))
    }

    /// The tarball of a package version, downloaded on the first request.
    pub async fn tarball(
        &self,
        package: &str,
        tarball: &TarballRef,
    ) -> Result<CachedFile, UpstreamError> {
        let object = format!("{package}@{}", tarball.version);
        for _ in 0..OPEN_ATTEMPTS {
            let inner = self.inner.clone();
            let path = tarball.path.clone();
            let name = object.clone();
            let (result, started) = self
                .inner
                .tarballs
                .run(&tarball.path, async move {
                    inner.tarball(&path).await.map_err(|e| log(&name, e))
                })
                .await;
            let found = result.unwrap_or(Err(UpstreamError::Unavailable))?;
            match File::open(&found.stored.path).await {
                Ok(file) => {
                    return Ok(CachedFile {
                        file,
                        size: found.size,
                        from_cache: found.from_cache || !started,
                    });
                }
                // The file may have been evicted just now; then it is downloaded again.
                Err(error) => {
                    log(&object, error.into());
                }
            }
        }
        Err(UpstreamError::Unavailable)
    }

    /// Passes an audit request to the registry. The response is returned as it is,
    /// whatever its status.
    pub async fn audit(
        &self,
        path: &str,
        mut headers: HeaderMap,
        body: Bytes,
    ) -> Result<Response, UpstreamError> {
        let mut forwarded = HeaderMap::new();
        for name in AUDIT_HEADERS {
            if let Some(value) = headers.remove(&name) {
                forwarded.insert(name, value);
            }
        }
        self.inner
            .raw_client
            .post(format!("{}{path}", self.inner.url))
            .headers(forwarded)
            .body(body)
            .send()
            .await
            .map_err(|error| log(path, error.into()))
    }
}

impl Inner {
    async fn packument(&self, package: &str) -> Result<Bytes, UpstreamError> {
        let now = (self.clock)();
        // Without the cache the registry can still answer.
        let cached = self
            .cached_packument(package, now)
            .await
            .unwrap_or_else(|error| {
                log(package, error);
                None
            });
        if let Some((body, entry)) = &cached
            && is_fresh(entry, now)
        {
            return Ok(body.clone());
        }

        let etag = cached.as_ref().and_then(|(_, entry)| entry.etag.as_deref());
        match self.fetch_packument(package, etag).await {
            Ok(Fetched::New { body, etag }) => {
                let saved = self.save_packument(package, body.clone(), etag, now).await;
                // The answer is good even if it could not be saved.
                if let Err(error) = saved {
                    log(package, error);
                }
                Ok(body)
            }
            Ok(Fetched::NotModified) => {
                let marked = self
                    .cache
                    .mark_validated(CacheKind::Packument, package, now)
                    .await;
                if let Err(error) = marked {
                    log(package, error);
                }
                cached
                    .map(|(body, _)| body)
                    .ok_or(UpstreamError::Unavailable)
            }
            Err(error) => match (log(package, error), cached) {
                (UpstreamError::Unavailable, Some((body, _))) => Ok(body),
                (UpstreamError::Unavailable, None) => Err(UpstreamError::Unavailable),
                (UpstreamError::NotFound, _) => {
                    let removed = self.cache.remove(CacheKind::Packument, package).await;
                    if let Err(error) = removed {
                        log(package, error);
                    }
                    Err(UpstreamError::NotFound)
                }
            },
        }
    }

    async fn cached_packument(
        &self,
        package: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<(Bytes, CacheEntry)>> {
        let hit = self
            .cache
            .lookup(CacheKind::Packument, package, now)
            .await?;
        let Some(Hit { entry, mut file }) = hit else {
            return Ok(None);
        };
        let body = tokio::task::spawn_blocking(move || {
            let mut body = Vec::new();
            file.read_to_end(&mut body).map(|_| body)
        })
        .await??;
        Ok(Some((body.into(), entry)))
    }

    async fn fetch_packument(&self, package: &str, etag: Option<&str>) -> Result<Fetched> {
        let mut request = self
            .metadata_client
            .get(self.packument_url(package)?)
            .header(ACCEPT, "application/json");
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        let response = request.send().await?;
        if etag.is_some() && response.status() == StatusCode::NOT_MODIFIED {
            return Ok(Fetched::NotModified);
        }
        let response = expect_ok(response)?;
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.bytes().await?;
        // An error page sent with the status 200 must not replace good metadata.
        serde_json::from_slice::<&RawValue>(&body).context("ответ реестра — не JSON")?;
        Ok(Fetched::New { body, etag })
    }

    async fn save_packument(
        &self,
        package: &str,
        body: Bytes,
        etag: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let file = self.cache.temp_file().await?;
        let mut writer = File::from_std(file.as_file().try_clone()?);
        writer.write_all(&body).await?;
        writer.flush().await?;
        let new = NewEntry {
            kind: CacheKind::Packument,
            key: package.into(),
            file,
            size: body.len() as u64,
            etag,
        };
        self.cache.store(new, now).await?;
        Ok(())
    }

    async fn tarball(&self, path: &str) -> Result<Arc<Tarball>> {
        let now = (self.clock)();
        if let Some(hit) = self.cache.lookup(CacheKind::Tarball, path, now).await? {
            return Ok(Arc::new(Tarball {
                stored: StoredFile::cached(self.cache.path(&hit.entry)),
                size: hit.entry.size,
                from_cache: true,
            }));
        }

        let response = self
            .raw_client
            .get(format!("{}{path}", self.url))
            .send()
            .await?;
        let mut response = expect_ok(response)?;
        let file = self.cache.temp_file().await?;
        let mut writer = BufWriter::new(File::from_std(file.as_file().try_clone()?));
        let mut size = 0;
        while let Some(chunk) = response.chunk().await? {
            writer.write_all(&chunk).await?;
            size += chunk.len() as u64;
        }
        writer.flush().await?;

        let new = NewEntry {
            kind: CacheKind::Tarball,
            key: path.into(),
            file,
            size,
            etag: None,
        };
        Ok(Arc::new(Tarball {
            stored: self.cache.store(new, now).await?,
            size,
            from_cache: false,
        }))
    }

    /// The slash of a scoped name is encoded, as the registry requires.
    fn packument_url(&self, package: &str) -> Result<Url> {
        let mut url = Url::parse(&self.url)?;
        url.path_segments_mut()
            .map_err(|()| anyhow!("некорректный адрес реестра {}", self.url))?
            .pop_if_empty()
            .push(package);
        Ok(url)
    }
}

/// An entry "from the future" (the clock was set back) is not fresh.
fn is_fresh(entry: &CacheEntry, now: DateTime<Utc>) -> bool {
    entry
        .validated_at
        .is_some_and(|at| (TimeDelta::zero()..PACKUMENT_TTL).contains(&(now - at)))
}

fn expect_ok(response: Response) -> Result<Response> {
    match response.status() {
        StatusCode::OK => Ok(response),
        StatusCode::NOT_FOUND => Err(UpstreamError::NotFound.into()),
        status => Err(anyhow!("реестр ответил {status}")),
    }
}

fn is_not_found(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref(), Some(UpstreamError::NotFound))
}

/// Reduces an error to what callers need and logs the cause that would be lost.
fn log(object: &str, error: anyhow::Error) -> UpstreamError {
    if is_not_found(&error) {
        return UpstreamError::NotFound;
    }
    eprintln!("Ошибка при получении {object} из реестра npm: {error:#}");
    UpstreamError::Unavailable
}
