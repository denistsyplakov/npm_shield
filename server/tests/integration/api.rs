//! The API of the web UI.

use std::{fs, time::Duration};

use axum::http::{Method, StatusCode, header};
use chrono::{DateTime, TimeDelta, Utc};
use npm_shield::db::{CacheEntry, CacheKind, Db};
use serde_json::{Value, json};

use crate::{
    fixture::{FRESH, Fixture, OLD, PASSWORD, Reply, USERNAME, read},
    registry::FakeRegistry,
};

/// A signed-in user of the web UI.
struct Ui {
    f: Fixture,
    cookie: String,
}

impl Ui {
    async fn new() -> Self {
        Self::sign_in(Fixture::new().await).await
    }

    async fn sign_in(f: Fixture) -> Self {
        let reply = post_session(&f, USERNAME, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
        let cookie = cookie(&reply);
        Self { f, cookie }
    }

    /// Restarts the proxy and signs in again.
    async fn restart(self) -> Self {
        let mut f = self.f;
        f.restart().await;
        Self::sign_in(f).await
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let url = format!("{}/-/api{path}", self.f.url);
        let mut request = self.f.client.request(method, url);
        request = request.header(header::COOKIE, &self.cookie);
        if let Some(body) = body {
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        read(request).await
    }

    async fn get(&self, path: &str) -> Value {
        let reply = self.send(Method::GET, path, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        reply.json()
    }

    async fn approve(&self, package: &str, version: &str) -> Reply {
        let body = json!({ "package": package, "version": version });
        self.send(Method::POST, "/approvals", Some(body)).await
    }

    async fn approve_ok(&self, package: &str, version: &str) {
        let reply = self.approve(package, version).await;
        assert_eq!(reply.status, StatusCode::CREATED);
    }

    async fn revoke(&self, package: &str, version: &str) -> Reply {
        let path = format!("/approvals?package={package}&version={version}");
        self.send(Method::DELETE, &path, None).await
    }

    async fn revoke_ok(&self, package: &str, version: &str) {
        let reply = self.revoke(package, version).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    }

    /// Changes one field of the settings.
    async fn set(&self, field: &str, value: Value) -> Reply {
        let mut settings = self.get("/settings").await;
        settings[field] = value;
        self.send(Method::PUT, "/settings", Some(settings)).await
    }

    async fn set_ok(&self, field: &str, value: Value) {
        assert_eq!(self.set(field, value).await.status, StatusCode::OK);
    }

    /// The hidden list as `package: version, version+`, with `+` after approved versions.
    async fn hidden(&self, query: &str) -> (Vec<String>, bool) {
        let list = self.get(&format!("/hidden-versions{query}")).await;
        let package = |item: &Value| {
            let versions = item["versions"].as_array().unwrap().iter();
            let versions: Vec<_> = versions
                .map(|version| {
                    let mark = match version["status"].as_str().unwrap() {
                        "hidden" => "",
                        "approved" => "+",
                        other => panic!("{other}"),
                    };
                    format!("{}{mark}", version["version"].as_str().unwrap())
                })
                .collect();
            format!(
                "{}: {}",
                item["package"].as_str().unwrap(),
                versions.join(", ")
            )
        };
        let packages = list["packages"].as_array().unwrap();
        let has_more = list["hasMore"].as_bool().unwrap();
        (packages.iter().map(package).collect(), has_more)
    }

    /// Log entries as `id action package@version`.
    async fn log(&self, query: &str) -> (Vec<String>, bool) {
        let log = self.get(&format!("/audit-log{query}")).await;
        let entry = |entry: &Value| {
            let text = |name: &str| entry[name].as_str().unwrap();
            let (action, package) = (text("action"), text("package"));
            format!("{} {action} {package}@{}", entry["id"], text("version"))
        };
        let entries = log["entries"].as_array().unwrap();
        let has_more = log["hasMore"].as_bool().unwrap();
        (entries.iter().map(entry).collect(), has_more)
    }
}

async fn post_session(f: &Fixture, username: &str, password: &str) -> Reply {
    let body = json!({ "username": username, "password": password });
    let request = f
        .client
        .post(format!("{}/-/api/session", f.url))
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(body.to_string());
    read(request).await
}

/// The `name=value` part of the cookie set by a response.
fn cookie(reply: &Reply) -> String {
    let cookie = reply.header(header::SET_COOKIE);
    cookie.split(';').next().unwrap().to_owned()
}

fn time(value: &Value) -> DateTime<Utc> {
    let text = value.as_str().unwrap();
    assert!(text.ends_with('Z'), "{text}");
    text.parse().unwrap()
}

#[tokio::test]
async fn signs_in_and_out() {
    let f = Fixture::new().await;
    for (username, password) in [("u", "x"), ("x", "p"), ("", ""), ("u", "pp")] {
        let reply = post_session(&f, username, password).await;
        assert!(!reply.headers.contains_key(header::SET_COOKIE));
        reply.error(StatusCode::UNAUTHORIZED);
    }

    let reply = post_session(&f, USERNAME, PASSWORD).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let set_cookie = reply.header(header::SET_COOKIE);
    let (pair, attributes) = set_cookie.split_once("; ").unwrap();
    assert!(pair.starts_with("npm_shield_session="));
    assert_eq!(attributes, "HttpOnly; SameSite=Strict; Path=/-/");

    let ui = Ui::sign_in(f).await;
    assert_ne!(ui.cookie, pair);
    assert_eq!(ui.get("/session").await, json!({ "username": "u" }));
    let reply = ui.send(Method::DELETE, "/session", None).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(reply.header(header::SET_COOKIE).contains("Max-Age=0"));
    ui.send(Method::GET, "/session", None)
        .await
        .error(StatusCode::UNAUTHORIZED);

    // The other session goes on until a restart.
    let mut other = Ui {
        f: ui.f,
        cookie: format!("theme=dark; {pair}"),
    };
    other.get("/session").await;
    other.f.restart().await;
    other
        .send(Method::GET, "/session", None)
        .await
        .error(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn requires_a_session_everywhere_except_sign_in() {
    let mut ui = Ui::new().await;
    ui.f.publish("a");
    // npm does not need a session.
    assert_eq!(ui.f.get("/a").await.versions(), ["1.0.0"]);
    let settings = ui.get("/settings").await;

    for cookie in ["", "npm_shield_session=", "npm_shield_session=x"] {
        ui.cookie = cookie.into();
        for path in [
            "/session",
            "/hidden-versions",
            "/approvals",
            "/settings",
            "/stats?period=7d",
            "/audit-log",
        ] {
            ui.send(Method::GET, path, None)
                .await
                .error(StatusCode::UNAUTHORIZED);
        }
        let body = json!({ "minAgeDays": 0, "cacheLimitGb": 1,
            "downloadsFilterEnabled": false, "minDownloads": 1 });
        for reply in [
            ui.approve("a", "2.0.0").await,
            ui.revoke("a", "2.0.0").await,
            ui.send(Method::PUT, "/settings", Some(body)).await,
            ui.send(Method::DELETE, "/session", None).await,
        ] {
            reply.error(StatusCode::UNAUTHORIZED);
        }
    }

    let ui = Ui::sign_in(ui.f).await;
    assert_eq!(ui.get("/settings").await, settings);
    assert_eq!(ui.get("/approvals").await, json!({ "approvals": [] }));
}

#[tokio::test]
async fn accepts_only_json_bodies() {
    let ui = Ui::new().await;
    ui.f.publish("a");
    ui.f.get("/a").await;
    let approval = json!({ "package": "a", "version": "2.0.0" }).to_string();
    let session = json!({ "username": USERNAME, "password": PASSWORD }).to_string();
    let settings = ui.get("/settings").await.to_string();
    for (method, path, body) in [
        (Method::POST, "/approvals", &approval),
        (Method::POST, "/session", &session),
        (Method::PUT, "/settings", &settings),
        (Method::DELETE, "/approvals?package=a&version=1", &approval),
    ] {
        for content_type in [
            None,
            Some("text/plain"),
            Some("application/x-www-form-urlencoded"),
            Some("text/plain; application/json"),
        ] {
            let url = format!("{}/-/api{path}", ui.f.url);
            let mut request = ui.f.client.request(method.clone(), url);
            request = request.header(header::COOKIE, &ui.cookie);
            if let Some(content_type) = content_type {
                request = request.header(header::CONTENT_TYPE, content_type);
            }
            read(request.body(body.clone()))
                .await
                .error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
    }
    assert_eq!(ui.hidden("").await.0, ["a: 2.0.0"]);
}

#[tokio::test]
async fn rejects_invalid_requests() {
    let ui = Ui::new().await;
    for path in [
        "/stats",
        "/stats?period=1d",
        "/hidden-versions?offset=-1",
        "/hidden-versions?limit=0",
        "/audit-log?action=delete",
        "/audit-log?before=x",
    ] {
        ui.send(Method::GET, path, None)
            .await
            .error(StatusCode::BAD_REQUEST);
    }
    ui.send(Method::DELETE, "/approvals?package=a", None)
        .await
        .error(StatusCode::BAD_REQUEST);
    for path in ["/approvals", "/session"] {
        for body in [None, Some(json!({ "package": "a" })), Some(json!([]))] {
            ui.send(Method::POST, path, body)
                .await
                .error(StatusCode::BAD_REQUEST);
        }
    }

    for (method, path) in [
        (Method::GET, "/other"),
        (Method::GET, ""),
        // The log cannot be changed.
        (Method::DELETE, "/audit-log"),
        (Method::DELETE, "/audit-log/1"),
        (Method::PUT, "/audit-log"),
        (Method::POST, "/audit-log"),
    ] {
        ui.send(method, path, None)
            .await
            .error(StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn approves_and_revokes_a_hidden_version() {
    let ui = Ui::new().await;
    ui.f.publish("@s/a");
    ui.f.registry.publish("@s/a", "3.0.0", FRESH, b"3");
    assert_eq!(ui.f.get("/@s/a").await.versions(), ["1.0.0"]);

    let list = ui.get("/hidden-versions").await;
    let versions = &list["packages"][0]["versions"];
    assert_eq!(time(&versions[0]["publishedAt"]), time(&json!(FRESH)));
    assert_eq!(
        ui.hidden("").await,
        (vec!["@s/a: 3.0.0, 2.0.0".into()], false)
    );

    ui.approve_ok("@s/a", "2.0.0").await;
    ui.approve("@s/a", "2.0.0")
        .await
        .error(StatusCode::CONFLICT);
    for (package, version) in [("@s/a", "1.0.0"), ("@s/a", "9.0.0"), ("b", "1.0.0")] {
        ui.approve(package, version)
            .await
            .error(StatusCode::NOT_FOUND);
    }
    assert_eq!(ui.f.get("/@s/a").await.versions(), ["1.0.0", "2.0.0"]);
    assert_eq!(ui.hidden("").await.0, ["@s/a: 3.0.0, 2.0.0+"]);

    let approvals = ui.get("/approvals").await;
    let [approval] = &approvals["approvals"].as_array().unwrap()[..] else {
        panic!("{approvals}");
    };
    assert_eq!(
        (&approval["package"], &approval["version"]),
        (&json!("@s/a"), &json!("2.0.0"))
    );
    assert_eq!(time(&approval["publishedAt"]), time(&json!(FRESH)));
    assert_eq!(time(&approval["approvedAt"]), ui.f.now());

    ui.revoke_ok("@s%2Fa", "2.0.0").await;
    ui.revoke("@s/a", "2.0.0")
        .await
        .error(StatusCode::NOT_FOUND);
    assert_eq!(ui.f.get("/@s/a").await.versions(), ["1.0.0"]);
    assert_eq!(ui.hidden("").await.0, ["@s/a: 3.0.0, 2.0.0"]);
    assert_eq!(ui.get("/approvals").await, json!({ "approvals": [] }));
}

#[tokio::test]
async fn approves_a_version_blocked_by_a_direct_request() {
    let ui = Ui::new().await;
    ui.f.publish("a");
    ui.f.get_tarball("a", "2.0.0")
        .await
        .error(StatusCode::FORBIDDEN);
    assert_eq!(ui.hidden("").await.0, ["a: 2.0.0"]);
    ui.approve_ok("a", "2.0.0").await;
    assert_eq!(ui.f.get_tarball("a", "2.0.0").await.body, b"fresh");
}

#[tokio::test]
async fn groups_and_sorts_hidden_versions() {
    let ui = Ui::new().await;
    // Not in the order of publication, and one date is unusable.
    for (version, published_at) in [
        ("1.0.0", "2026-03-15T00:00:00.000Z"),
        ("0.9.0", "2026-03-17T00:00:00.000Z"),
        ("1.1.0", "unknown"),
        ("2.0.0", "2026-03-16T00:00:00.000Z"),
    ] {
        ui.f.registry.publish("b", version, published_at, b"");
    }
    ui.f.publish("a");
    ui.f.publish("c");
    for package in ["/b", "/a", "/c"] {
        ui.f.get(package).await;
        ui.f.advance(TimeDelta::seconds(1));
    }
    let b = "b: 0.9.0, 2.0.0, 1.0.0, 1.1.0";
    assert_eq!(ui.hidden("").await.0, ["c: 2.0.0", "a: 2.0.0", b]);
    let list = ui.get("/hidden-versions?offset=2").await;
    assert!(list["packages"][0]["versions"][3]["publishedAt"].is_null());

    // Another request makes the package the latest one.
    ui.f.get("/b").await;
    let page = async |query| ui.hidden(query).await;
    assert_eq!(page("?limit=1").await, (vec![b.into()], true));
    assert_eq!(
        page("?offset=1&limit=2").await,
        (vec!["c: 2.0.0".into(), "a: 2.0.0".into()], false)
    );
    assert_eq!(page("?offset=3&limit=2").await, (vec![], false));
}

#[tokio::test]
async fn does_not_list_versions_that_pass_the_filters() {
    let ui = Ui::new().await;
    ui.f.publish("a");
    ui.f.registry
        .publish("a", "3.0.0", "2026-03-20T00:00:00.000Z", b"");
    ui.f.get("/a").await;
    ui.approve_ok("a", "2.0.0").await;
    assert_eq!(ui.hidden("").await.0, ["a: 3.0.0, 2.0.0+"]);

    // One day old is enough for the approved 2.0.0, but not for 3.0.0.
    ui.set_ok("minAgeDays", json!(1)).await;
    assert_eq!(ui.hidden("").await.0, ["a: 3.0.0"]);
    ui.revoke_ok("a", "2.0.0").await;
    ui.approve("a", "2.0.0").await.error(StatusCode::NOT_FOUND);

    ui.set_ok("minAgeDays", json!(0)).await;
    assert_eq!(ui.hidden("").await, (vec![], false));
    ui.set_ok("minAgeDays", json!(14)).await;
    assert_eq!(ui.hidden("").await.0, ["a: 3.0.0, 2.0.0"]);

    // Nothing is listed if it has not been requested for 7 days.
    ui.f.advance(TimeDelta::days(8));
    assert_eq!(ui.hidden("").await, (vec![], false));
}

#[tokio::test]
async fn lists_hidden_versions_without_asking_the_downloads_api() {
    let ui = Ui::new().await;
    ui.set_ok("downloadsFilterEnabled", json!(true)).await;
    for package in ["rare", "popular", "unknown"] {
        ui.f.registry.publish(package, "1.0.0", OLD, b"1");
    }
    ui.f.downloads.set("rare", 5);
    ui.f.downloads.set("popular", 100);
    ui.f.get("/rare").await.error(StatusCode::NOT_FOUND);
    ui.f.get("/popular").await.versions();
    let failure = crate::registry::Failure::Status(StatusCode::SERVICE_UNAVAILABLE);
    ui.f.downloads.fail(Some(failure));
    ui.f.advance(TimeDelta::seconds(1));
    ui.f.get("/unknown").await.error(StatusCode::NOT_FOUND);
    let calls = ui.f.downloads.calls().len();

    // The stored counts are used even when they are outdated.
    ui.f.advance(TimeDelta::days(2));
    let all = ["unknown: 1.0.0", "rare: 1.0.0"];
    assert_eq!(ui.hidden("").await.0, all);
    ui.set_ok("minDownloads", json!(5)).await;
    assert_eq!(ui.hidden("").await.0, ["unknown: 1.0.0"]);
    ui.approve("rare", "1.0.0")
        .await
        .error(StatusCode::NOT_FOUND);
    ui.set_ok("minDownloads", json!(100)).await;
    assert_eq!(ui.hidden("").await.0, all);
    ui.approve_ok("rare", "1.0.0").await;
    assert_eq!(ui.f.downloads.calls().len(), calls);

    // An approval turns off the downloads filter too.
    assert_eq!(ui.f.get("/rare").await.versions(), ["1.0.0"]);
}

#[tokio::test]
async fn changes_settings() {
    let ui = Ui::new().await;
    let defaults = json!({ "minAgeDays": 14, "cacheLimitGb": 200,
        "downloadsFilterEnabled": false, "minDownloads": 100 });
    assert_eq!(ui.get("/settings").await, defaults);

    for (field, values) in [
        ("minAgeDays", [json!(-1), json!(3651), json!(1.5)]),
        ("cacheLimitGb", [json!(0), json!(100_001), json!("5")]),
        ("minDownloads", [json!(0), json!(1_000_000_001), json!(-1)]),
        ("downloadsFilterEnabled", [json!(1), json!("on"), json!([])]),
    ] {
        for value in values.into_iter().chain([Value::Null]) {
            ui.set(field, value).await.error(StatusCode::BAD_REQUEST);
        }
    }
    ui.send(Method::PUT, "/settings", Some(json!({ "minAgeDays": 1 })))
        .await
        .error(StatusCode::BAD_REQUEST);
    assert_eq!(ui.get("/settings").await, defaults);

    for settings in [
        json!({ "minAgeDays": 3650, "cacheLimitGb": 100_000,
            "downloadsFilterEnabled": true, "minDownloads": 1_000_000_000 }),
        json!({ "minAgeDays": 0, "cacheLimitGb": 1,
            "downloadsFilterEnabled": false, "minDownloads": 1 }),
    ] {
        let body = Some(settings.clone());
        let reply = ui.send(Method::PUT, "/settings", body).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.json(), settings);
        assert_eq!(ui.get("/settings").await, settings);
    }

    // The new age limit applies at once and after a restart.
    ui.f.publish("a");
    assert_eq!(ui.f.get("/a").await.versions(), ["1.0.0", "2.0.0"]);
    ui.set_ok("minAgeDays", json!(7)).await;
    assert_eq!(ui.f.get("/a").await.versions(), ["1.0.0"]);
    let ui = ui.restart().await;
    assert_eq!(ui.get("/settings").await["minAgeDays"], 7);
}

#[tokio::test]
async fn lowering_the_cache_limit_evicts_at_once() {
    // The cache trusts the sizes in the database, so the files may be small.
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path()).unwrap();
    let files = dir.path().join("cache");
    fs::create_dir(&files).unwrap();
    for (name, last_access_at) in [("old", OLD), ("recent", FRESH)] {
        fs::write(files.join(name), "").unwrap();
        db.save_cache_entry(&CacheEntry {
            kind: CacheKind::Tarball,
            key: name.into(),
            file: name.into(),
            size: 1_500_000_000,
            last_access_at: last_access_at.parse().unwrap(),
            etag: None,
            validated_at: None,
        })
        .unwrap();
    }
    drop(db);
    let registry = FakeRegistry::start().await;
    let url = registry.url.clone();
    let ui = Ui::sign_in(Fixture::with_data(registry, url, dir).await).await;
    let cache = async || ui.get("/stats?period=7d").await["cache"].clone();
    assert_eq!(
        cache().await,
        json!({ "usedBytes": 3_000_000_000_u64, "limitBytes": 200_000_000_000_u64 })
    );

    ui.set_ok("cacheLimitGb", json!(2)).await;
    let expected = json!({ "usedBytes": 1_500_000_000, "limitBytes": 2_000_000_000 });
    // Eviction runs in the background.
    for _ in 0..500 {
        if cache().await == expected && !files.join("old").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(cache().await, expected);
    assert!(!files.join("old").exists() && files.join("recent").exists());
}

#[tokio::test]
async fn reports_statistics_that_survive_a_restart() {
    let ui = Ui::new().await;
    ui.f.publish("a");
    ui.f.publish("b");
    ui.f.get("/a").await;
    ui.f.get_tarball("a", "1.0.0").await;
    ui.f.get_tarball("a", "1.0.0").await;
    ui.f.get_tarball("a", "2.0.0").await;
    ui.f.advance(TimeDelta::days(10));
    ui.f.get("/b").await;
    ui.f.get_tarball("b", "1.0.0").await;

    let ui = ui.restart().await;
    let week = ui.get("/stats?period=7d").await;
    assert_eq!(week["served"], json!({ "count": 1, "bytes": 3 }));
    assert_eq!(week["servedFromCache"], json!({ "count": 0 }));
    assert_eq!(week["fetched"], json!({ "count": 1, "bytes": 3 }));
    assert_eq!(week["hidden"], json!({ "versions": 1, "packages": 1 }));
    assert_eq!(week["blocked"], json!({ "count": 0 }));
    assert_eq!(
        week["topBlocked"],
        json!([{ "package": "b", "hiddenVersions": 1, "blockedDownloads": 0 }])
    );
    let series = week["series"].as_array().unwrap();
    assert_eq!(series.len(), 7);
    let today = &series[6];
    assert_eq!(today["bucket"].as_str().unwrap().len(), "YYYY-MM-DD".len());
    assert_eq!(
        (&today["served"], &today["blocked"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(series[0]["served"], 0);

    for (period, buckets) in [("30d", 30), ("all", 1)] {
        let stats = ui.get(&format!("/stats?period={period}")).await;
        assert_eq!(stats["served"], json!({ "count": 3, "bytes": 9 }));
        assert_eq!(stats["servedFromCache"], json!({ "count": 1 }));
        assert_eq!(stats["fetched"], json!({ "count": 2, "bytes": 6 }));
        assert_eq!(stats["hidden"], json!({ "versions": 2, "packages": 2 }));
        assert_eq!(stats["blocked"], json!({ "count": 1 }));
        assert_eq!(
            stats["topBlocked"],
            json!([
                { "package": "a", "hiddenVersions": 1, "blockedDownloads": 1 },
                { "package": "b", "hiddenVersions": 1, "blockedDownloads": 0 },
            ])
        );
        assert_eq!(stats["series"].as_array().unwrap().len(), buckets);
    }
    let all = ui.get("/stats?period=all").await;
    assert_eq!(
        all["series"],
        json!([{ "bucket": "2026-03", "served": 3, "blocked": 1 }])
    );
}

#[tokio::test]
async fn logs_approvals_and_revocations() {
    let ui = Ui::new().await;
    for package in ["left-pad", "@s/pad"] {
        ui.f.publish(package);
        ui.f.get(&format!("/{package}")).await;
    }
    ui.approve_ok("left-pad", "2.0.0").await;
    let approved_at = ui.f.now();
    ui.f.advance(TimeDelta::minutes(1));
    ui.approve_ok("@s/pad", "2.0.0").await;
    ui.revoke_ok("left-pad", "2.0.0").await;
    // Failed actions are not logged.
    ui.approve("@s/pad", "2.0.0").await;
    ui.revoke("left-pad", "2.0.0").await;

    let ui = ui.restart().await;
    let (revoked, scoped, first) = (
        "3 revoke left-pad@2.0.0".to_owned(),
        "2 approve @s/pad@2.0.0".to_owned(),
        "1 approve left-pad@2.0.0".to_owned(),
    );
    let all = vec![revoked.clone(), scoped.clone(), first.clone()];
    for (query, expected) in [
        ("", (all.clone(), false)),
        ("?package=PAD", (all, false)),
        (
            "?package=left",
            (vec![revoked.clone(), first.clone()], false),
        ),
        (
            "?action=approve",
            (vec![scoped.clone(), first.clone()], false),
        ),
        ("?package=left&action=approve", (vec![first.clone()], false)),
        ("?limit=2", (vec![revoked, scoped], true)),
        ("?limit=2&before=2", (vec![first], false)),
        ("?package=_", (vec![], false)),
    ] {
        assert_eq!(ui.log(query).await, expected, "{query}");
    }
    let entry = &ui.get("/audit-log?before=2").await["entries"][0];
    assert_eq!(time(&entry["at"]), approved_at);
    assert_eq!(entry["username"], USERNAME);
}

#[tokio::test]
async fn the_ui_is_open_without_a_session() {
    let f = Fixture::new().await;
    let redirect = f.get("/-/ui").await;
    assert!(redirect.status.is_redirection());
    assert_eq!(redirect.header(header::LOCATION), "/-/ui/");
    // Whether the UI is built or not, these addresses do not belong to packages.
    for path in ["/-/ui/", "/-/ui/settings"] {
        let reply = f.get(path).await;
        if reply.status == StatusCode::OK {
            assert_eq!(reply.header(header::CONTENT_TYPE), "text/html");
        } else {
            let message = reply.error(StatusCode::NOT_FOUND);
            assert!(message.contains("не включён"), "{message}");
        }
    }
    f.get("/-/ui/missing.js").await.error(StatusCode::NOT_FOUND);
}
