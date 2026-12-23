//! The whole server with fake npm services.

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Method, StatusCode, header};
use chrono::{DateTime, TimeDelta, Utc};
use npm_shield::{
    config::Config,
    db::{ApproveOutcome, Db, Period, Settings, Stats},
    server::{App, router},
};
use reqwest::{Client, redirect::Policy};
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpListener;

use crate::{
    downloads_api::FakeDownloadsApi,
    registry::{FakeRegistry, tarball_path},
};

pub const USERNAME: &str = "u";
pub const PASSWORD: &str = "p";
pub const OLD: &str = "2026-01-01T00:00:00.000Z";
pub const FRESH: &str = "2026-03-19T00:00:00.000Z";

pub struct Fixture {
    pub registry: FakeRegistry,
    pub downloads: FakeDownloadsApi,
    _dir: TempDir,
    config: Config,
    pub db: Arc<Db>,
    now: Arc<Mutex<DateTime<Utc>>>,
    pub url: String,
    pub client: Client,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub fn header(&self, name: header::HeaderName) -> &str {
        self.headers[name].to_str().unwrap()
    }

    /// Checks the status and the format of an error and returns its text.
    pub fn error(&self, status: StatusCode) -> String {
        assert_eq!(self.status, status);
        self.json()["error"].as_str().unwrap().to_owned()
    }

    /// Versions listed in package metadata.
    pub fn versions(&self) -> Vec<String> {
        assert_eq!(self.status, StatusCode::OK);
        let versions = &self.json()["versions"];
        versions.as_object().unwrap().keys().cloned().collect()
    }
}

impl Fixture {
    pub async fn new() -> Self {
        let registry = FakeRegistry::start().await;
        let url = registry.url.clone();
        Self::with_upstream(registry, url).await
    }

    pub async fn with_upstream(registry: FakeRegistry, upstream_url: String) -> Self {
        Self::with_data(registry, upstream_url, tempfile::tempdir().unwrap()).await
    }

    /// Starts the proxy on an existing data directory.
    pub async fn with_data(registry: FakeRegistry, upstream_url: String, dir: TempDir) -> Self {
        let downloads = FakeDownloadsApi::start().await;
        let config = Config {
            username: USERNAME.into(),
            password: PASSWORD.into(),
            listen: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir.path().into(),
            upstream_url,
            downloads_url: downloads.url.clone(),
        };
        let now = Arc::new(Mutex::new("2026-03-20T12:00:00Z".parse().unwrap()));
        let (db, url) = start(&config, now.clone()).await;
        // Responses are checked as they are, without decompression.
        let client = Client::builder().redirect(Policy::none()).no_gzip();
        Self {
            registry,
            downloads,
            _dir: dir,
            config,
            db,
            now,
            url,
            client: client.build().unwrap(),
        }
    }

    /// Replaces the proxy with a new one that uses the same data directory.
    pub async fn restart(&mut self) {
        (self.db, self.url) = start(&self.config, self.now.clone()).await;
    }

    /// Publishes 1.0.0 long ago and 2.0.0 yesterday.
    pub fn publish(&self, package: &str) {
        self.registry.publish(package, "1.0.0", OLD, b"old");
        self.registry.publish(package, "2.0.0", FRESH, b"fresh");
    }

    pub async fn send(&self, method: Method, path: &str, headers: &[(&str, &str)]) -> Reply {
        let mut request = self.client.request(method, format!("{}{path}", self.url));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        read(request).await
    }

    pub async fn get(&self, path: &str) -> Reply {
        self.send(Method::GET, path, &[]).await
    }

    pub async fn get_tarball(&self, package: &str, version: &str) -> Reply {
        self.get(&tarball_path(package, version)).await
    }

    pub fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    pub fn advance(&self, delta: TimeDelta) {
        *self.now.lock().unwrap() += delta;
    }

    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.db.settings().unwrap();
        change(&mut settings);
        self.db.save_settings(&settings).unwrap();
    }

    pub fn approve(&self, package: &str, version: &str) {
        let outcome = self
            .db
            .approve(package, version, USERNAME, self.now())
            .unwrap();
        assert_eq!(outcome, ApproveOutcome::Approved);
    }

    pub fn revoke(&self, package: &str, version: &str) {
        assert!(
            self.db
                .revoke(package, version, USERNAME, self.now())
                .unwrap()
        );
    }

    /// The hidden list as `package@version`, with `+` after approved versions.
    pub fn hidden(&self) -> Vec<String> {
        let list = self.db.hidden_versions(self.now()).unwrap();
        list.iter()
            .map(|item| {
                let mark = if item.approved { "+" } else { "" };
                format!("{}@{}{mark}", item.package, item.version)
            })
            .collect()
    }

    pub fn stats(&self) -> Stats {
        self.db.stats(Period::Days7, self.now()).unwrap()
    }
}

/// Returns the database and the address of a new proxy.
async fn start(config: &Config, now: Arc<Mutex<DateTime<Utc>>>) -> (Arc<Db>, String) {
    let app = App::new(config, Arc::new(move || *now.lock().unwrap())).unwrap();
    let db = app.db.clone();
    let listener = TcpListener::bind(config.listen).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
    (db, url)
}

pub async fn read(request: reqwest::RequestBuilder) -> Reply {
    let response = request.send().await.unwrap();
    Reply {
        status: response.status(),
        headers: response.headers().clone(),
        body: response.bytes().await.unwrap().into(),
    }
}
